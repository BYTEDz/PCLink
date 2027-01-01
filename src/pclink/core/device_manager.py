# src/pclink/core/device_manager.py
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2025 AZHAR ZOUHIR / BYTEDz

import gettext
import logging
import os
import shutil
import sqlite3
import threading
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path
from typing import Dict, List, Optional, Union

from . import constants
from .validators import ValidationError

log = logging.getLogger(__name__)
_ = gettext.gettext

# `last_seen` is persisted at most once per device per interval. The auth path
# runs on every authenticated request, and a read-modify-write there costs two
# SQLite connections plus the global manager lock per call.
LAST_SEEN_PERSIST_INTERVAL_SECONDS = 60.0

CANONICAL_PERMISSIONS = {
    "files_read",
    "files_write",
    "processes",
    "power",
    "info",
    "input",
    "media",
    "terminal",
    "macros",
    "extensions",
    "apps",
    "screenshot",
    "desktop_streaming",
}

LEGACY_ROUTE_MAP = {
    "/files/upload": "files_write",
    "/files/delete": "files_write",
    "/files/compress": "files_write",
    "/files/extract": "files_write",
    "/files/create-folder": "files_write",
    "/files/rename": "files_write",
    "/files/batch-rename": "files_write",
    "/files/paste": "files_write",
    "/files/browse": "files_read",
    "/files/thumbnail": "files_read",
    "/files/download": "files_read",
    "/files/media-info": "files_read",
    "/files/stream": "files_read",
    "/files": "files_read",
    "/phone/files": "files_read",
    "/system/processes": "processes",
    "/system/power": "power",
    "/system/volume": "media",
    "/system": "power",
    "/info": "info",
    "/input": "input",
    "/media": "media",
    "/terminal": "terminal",
    "/macro": "macros",
    "/applications": "apps",
    "/utils/clipboard": "input",
    "/utils/screenshot": "screenshot",
    "/utils/command": "terminal",
    "/utils": "input",
    "/api/extensions": "extensions",
    "/extensions": "extensions",
    "/desktop-streaming": "desktop_streaming",
}


def normalize_permissions(
    raw_permissions: Union[List[str], str, set, tuple],
) -> List[str]:
    """Converts legacy route paths or duplicate permission strings into unique canonical permissions."""
    if isinstance(raw_permissions, str):
        items = [p.strip() for p in raw_permissions.split(",") if p.strip()]
    elif isinstance(raw_permissions, (list, set, tuple)):
        items = [str(p).strip() for p in raw_permissions if str(p).strip()]
    else:
        items = []

    normalized = []
    for item in items:
        target = LEGACY_ROUTE_MAP.get(item, item)
        if target in CANONICAL_PERMISSIONS and target not in normalized:
            normalized.append(target)

    return normalized


class Device:
    """Represents a paired device with specific permissions."""

    def __init__(
        self,
        device_id: str,
        device_name: str,
        api_key: str,
        device_fingerprint: str = "",
        platform: str = "",
        client_version: str = "",
        current_ip: str = "",
        is_approved: bool = False,
        created_at: datetime = None,
        last_seen: datetime = None,
        hardware_id: str = "",
        permissions: List[str] = None,
    ):
        self.device_id = device_id
        self.device_name = device_name
        self.api_key = api_key
        self.device_fingerprint = device_fingerprint
        self.platform = platform
        self.client_version = client_version
        self.current_ip = current_ip
        self.is_approved = is_approved
        self.created_at = created_at or datetime.now(timezone.utc)
        self.last_seen = last_seen or datetime.now(timezone.utc)
        self.hardware_id = hardware_id
        self.permissions = normalize_permissions(permissions or [])

    def to_dict(self) -> Dict:
        return {
            "device_id": self.device_id,
            "device_name": self.device_name,
            "api_key": self.api_key,
            "device_fingerprint": self.device_fingerprint,
            "platform": self.platform,
            "client_version": self.client_version,
            "current_ip": self.current_ip,
            "is_approved": self.is_approved,
            "created_at": self.created_at.isoformat(),
            "last_seen": self.last_seen.isoformat(),
            "hardware_id": self.hardware_id,
            "permissions": ",".join(self.permissions),
        }

    @classmethod
    def from_dict(cls, data: Dict) -> "Device":
        created_at_val = data.get("created_at")
        if created_at_val:
            try:
                created_at = datetime.fromisoformat(str(created_at_val))
            except Exception:
                created_at = datetime.now(timezone.utc)
        else:
            created_at = datetime.now(timezone.utc)

        last_seen_val = data.get("last_seen")
        if last_seen_val:
            try:
                last_seen = datetime.fromisoformat(str(last_seen_val))
            except Exception:
                last_seen = datetime.now(timezone.utc)
        else:
            last_seen = datetime.now(timezone.utc)

        perms_raw = data.get("permissions", "")
        permissions = normalize_permissions(perms_raw)

        return cls(
            device_id=str(data.get("device_id") or ""),
            device_name=str(data.get("device_name") or "Unknown Device"),
            api_key=str(data.get("api_key") or ""),
            device_fingerprint=str(data.get("device_fingerprint") or ""),
            platform=str(data.get("platform") or ""),
            client_version=str(data.get("client_version") or ""),
            current_ip=str(data.get("current_ip") or ""),
            is_approved=bool(data.get("is_approved", False)),
            created_at=created_at,
            last_seen=last_seen,
            hardware_id=str(data.get("hardware_id") or ""),
            permissions=permissions,
        )


class IPChangeLog:
    """Represents an IP change event."""

    def __init__(
        self, device_id: str, old_ip: str, new_ip: str, timestamp: datetime = None
    ):
        self.device_id = device_id
        self.old_ip = old_ip
        self.new_ip = new_ip
        self.timestamp = timestamp or datetime.now(timezone.utc)

    def to_dict(self) -> Dict:
        return {
            "device_id": self.device_id,
            "old_ip": self.old_ip,
            "new_ip": self.new_ip,
            "timestamp": self.timestamp.isoformat(),
        }


class DeviceManager:
    """Manages device registration, authentication, permission tracking, and auto-migrations with WAL-optimized SQLite backend."""

    def __init__(self, db_path: Optional[Path] = None):
        self.db_path = db_path or (constants.APP_DATA_PATH / "devices.db")
        self._lock = threading.RLock()
        self._is_recovering: bool = False
        self._last_seen_persisted: Dict[str, float] = {}
        self._cache_by_id: Dict[str, Device] = {}
        self._cache_by_key: Dict[str, Device] = {}
        self._init_database()

    def _recover_corrupted_db(self, exc: Exception):
        """Quarantine corrupted database files and re-create a clean database schema."""
        if self._is_recovering:
            return
        self._is_recovering = True
        try:
            log.critical(
                f"SQLite database corruption detected ({exc}). Initiating auto-recovery on {self.db_path}..."
            )
            timestamp = int(time.time())
            for suffix in ["", "-wal", "-shm"]:
                p = Path(f"{self.db_path}{suffix}")
                if p.exists():
                    try:
                        backup = Path(f"{self.db_path}.corrupt.{timestamp}{suffix}")
                        shutil.move(str(p), str(backup))
                        log.warning(
                            f"Quarantined corrupted DB component: {p} -> {backup}"
                        )
                    except Exception as move_err:
                        log.error(f"Failed to quarantine file {p}: {move_err}")

            self._create_tables()
            log.info("Database auto-recovery completed successfully.")
        finally:
            self._is_recovering = False

    def _get_connection(self) -> sqlite3.Connection:
        """Helper to create SQLite connections with WAL mode and row factory configured."""
        try:
            conn = sqlite3.connect(self.db_path, timeout=30.0)
            conn.row_factory = sqlite3.Row
            conn.execute("PRAGMA journal_mode=WAL;")
            conn.execute("PRAGMA synchronous=NORMAL;")
            return conn
        except sqlite3.DatabaseError as e:
            err_msg = str(e).lower()
            if any(k in err_msg for k in ("not a database", "malformed", "corrupt")):
                self._recover_corrupted_db(e)
                conn = sqlite3.connect(self.db_path, timeout=30.0)
                conn.row_factory = sqlite3.Row
                conn.execute("PRAGMA journal_mode=WAL;")
                conn.execute("PRAGMA synchronous=NORMAL;")
                return conn
            raise

    def _init_database(self):
        """Init sqlite, create tables, and perform automatic column migration for version updates."""
        self.db_path.parent.mkdir(parents=True, exist_ok=True)
        self._create_tables()

    def _create_tables(self):
        """Ensures all requisite schema tables and indexes exist."""
        with self._get_connection() as conn:
            conn.execute(
                """
                CREATE TABLE IF NOT EXISTS devices (
                    device_id TEXT PRIMARY KEY,
                    device_name TEXT NOT NULL,
                    api_key TEXT UNIQUE NOT NULL,
                    device_fingerprint TEXT,
                    platform TEXT,
                    client_version TEXT,
                    current_ip TEXT,
                    is_approved BOOLEAN DEFAULT FALSE,
                    created_at TEXT NOT NULL,
                    last_seen TEXT NOT NULL,
                    hardware_id TEXT DEFAULT '',
                    permissions TEXT DEFAULT ''
                )
            """
            )

            conn.execute(
                """
                CREATE TABLE IF NOT EXISTS ip_change_log (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    device_id TEXT NOT NULL,
                    old_ip TEXT NOT NULL,
                    new_ip TEXT NOT NULL,
                    timestamp TEXT NOT NULL,
                    FOREIGN KEY (device_id) REFERENCES devices(device_id)
                )
            """
            )

            conn.execute(
                "CREATE INDEX IF NOT EXISTS idx_devices_api_key ON devices(api_key)"
            )
            conn.execute(
                "CREATE INDEX IF NOT EXISTS idx_ip_change_device_id ON ip_change_log(device_id)"
            )

            conn.execute(
                """
                CREATE TABLE IF NOT EXISTS blacklist (
                    hardware_id TEXT PRIMARY KEY,
                    reason TEXT,
                    banned_at TEXT NOT NULL
                )
            """
            )

            # Auto-Migrate missing columns if updating from an older database schema
            self._migrate_schema(conn)
            conn.commit()

    def _migrate_schema(self, conn: sqlite3.Connection):
        """Inspects table schema and runs non-destructive ALTER TABLE migrations if missing columns are detected."""
        try:
            cursor = conn.execute("PRAGMA table_info(devices)")
            existing_columns = {row["name"] for row in cursor.fetchall()}

            expected_columns = {
                "hardware_id": "TEXT DEFAULT ''",
                "permissions": "TEXT DEFAULT ''",
                "device_fingerprint": "TEXT DEFAULT ''",
                "platform": "TEXT DEFAULT ''",
                "client_version": "TEXT DEFAULT ''",
                "current_ip": "TEXT DEFAULT ''",
            }

            for col_name, col_type in expected_columns.items():
                if col_name not in existing_columns:
                    log.info(
                        f"Database Migration: Adding missing column '{col_name}' to 'devices' table."
                    )
                    conn.execute(
                        f"ALTER TABLE devices ADD COLUMN {col_name} {col_type};"
                    )
        except Exception as e:
            log.error(f"Failed to auto-migrate database schema: {e}", exc_info=True)

    def register_device(
        self,
        device_id: str,
        device_name: str,
        device_fingerprint: str = "",
        platform: str = "",
        client_version: str = "",
        current_ip: str = "",
        hardware_id: str = "",
    ) -> Device:
        """Register a new device and assign the default permission set."""
        with self._lock:
            if hardware_id and self.is_hardware_banned(hardware_id):
                log.warning(
                    f"Registration attempt from banned hardware ID: {hardware_id}"
                )
                raise ValidationError(
                    _(
                        "This device ({hardware_id}) has been permanently banned from this server."
                    ).format(hardware_id=hardware_id)
                )

            existing = self.get_device_by_id(device_id)
            if existing:
                existing.device_name = device_name
                existing.device_fingerprint = device_fingerprint
                existing.platform = platform
                existing.client_version = client_version
                existing.current_ip = current_ip
                existing.last_seen = datetime.now(timezone.utc)
                if hardware_id:
                    existing.hardware_id = hardware_id
                self._save_device(existing)
                return existing

            from .config import config_manager

            defaults = normalize_permissions(
                config_manager.get("default_device_permissions", [])
            )

            api_key = str(uuid.uuid4())
            device = Device(
                device_id=device_id,
                device_name=device_name,
                api_key=api_key,
                device_fingerprint=device_fingerprint,
                platform=platform,
                client_version=client_version,
                current_ip=current_ip,
                is_approved=False,
                hardware_id=hardware_id,
                permissions=defaults,
            )

            self._save_device(device)
            log.info(f"Registered new device: {device_name}")
            return device

    def approve_device(self, device_id: str) -> bool:
        with self._lock:
            device = self.get_device_by_id(device_id)
            if not device:
                return False
            device.is_approved = True
            self._save_device(device)
            log.info(f"Approved device: {device.device_name}")
            return True

    def rotate_api_key(self, device_id: str) -> Optional[str]:
        """Generate and persist a new API key for a device, invalidating the old key."""
        with self._lock:
            device = self.get_device_by_id(device_id)
            if not device:
                return None
            old_key = device.api_key
            new_key = str(uuid.uuid4())
            device.api_key = new_key
            device.last_seen = datetime.now(timezone.utc)
            try:
                self._save_device(device)
            except Exception:
                device.api_key = old_key
                raise
            if old_key and old_key != new_key:
                self._cache_by_key.pop(old_key, None)
            log.info(f"Rotated API key for device: {device.device_name} ({device_id})")
            return new_key

    def revoke_device(self, device_id: str) -> bool:
        with self._lock, self._get_connection() as conn:
            cursor = conn.execute(
                "DELETE FROM devices WHERE device_id = ?", (device_id,)
            )
            deleted = cursor.rowcount > 0
            conn.commit()
            self._last_seen_persisted.pop(device_id, None)

        if deleted:
            with self._lock:
                dev = self._cache_by_id.pop(device_id, None)
                if dev and dev.api_key:
                    self._cache_by_key.pop(dev.api_key, None)
            log.info(f"Revoked device: {device_id}")
        return deleted

    def ban_hardware(self, hardware_id: str, reason: str = "Manual ban") -> bool:
        """Add a hardware ID to the blacklist and revoke any associated devices."""
        if not hardware_id:
            return False
        with self._lock:
            with self._get_connection() as conn:
                conn.execute(
                    """
                    INSERT OR REPLACE INTO blacklist (hardware_id, reason, banned_at)
                    VALUES (?, ?, ?)
                """,
                    (hardware_id, reason, datetime.now(timezone.utc).isoformat()),
                )
                conn.commit()

            for device in self.get_all_devices():
                if device.hardware_id == hardware_id:
                    self.revoke_device(device.device_id)

            log.info(f"Banned hardware ID: {hardware_id} (Reason: {reason})")
            return True

    def unban_hardware(self, hardware_id: str) -> bool:
        """Remove a hardware ID from the blacklist."""
        with self._lock, self._get_connection() as conn:
            cursor = conn.execute(
                "DELETE FROM blacklist WHERE hardware_id = ?", (hardware_id,)
            )
            deleted = cursor.rowcount > 0
            conn.commit()

        if deleted:
            log.info(f"Unbanned hardware ID: {hardware_id}")
        return deleted

    def is_hardware_banned(self, hardware_id: str) -> bool:
        """Check if a hardware ID is in the blacklist."""
        if not hardware_id:
            return False
        with self._lock, self._get_connection() as conn:
            cursor = conn.execute(
                "SELECT 1 FROM blacklist WHERE hardware_id = ?", (hardware_id,)
            )
            return cursor.fetchone() is not None

    def get_blacklist(self) -> List[Dict]:
        """Get all banned hardware IDs."""
        with self._lock, self._get_connection() as conn:
            cursor = conn.execute("SELECT * FROM blacklist ORDER BY banned_at DESC")
            return [dict(row) for row in cursor.fetchall()]

    def touch_device(self, device: Device) -> bool:
        """Refresh ``last_seen`` in memory and report whether a write is due.

        This is called on every authenticated request, so it must stay O(1) and
        must never touch SQLite. Persistence is debounced by
        ``LAST_SEEN_PERSIST_INTERVAL_SECONDS``.
        """
        device.last_seen = datetime.now(timezone.utc)
        now = time.monotonic()
        with self._lock:
            last = self._last_seen_persisted.get(device.device_id, 0.0)
            if now - last < LAST_SEEN_PERSIST_INTERVAL_SECONDS:
                return False
            self._last_seen_persisted[device.device_id] = now
            return True

    def update_device_last_seen(self, device_id: str) -> bool:
        """Persist ``last_seen`` with a single targeted UPDATE.

        Deliberately not a read-modify-write: replacing the whole row could
        resurrect a device that was revoked between the read and the write.
        Blocking; call it through ``asyncio.to_thread`` from async code.
        """
        now = datetime.now(timezone.utc).isoformat()
        with self._lock, self._get_connection() as conn:
            cursor = conn.execute(
                "UPDATE devices SET last_seen = ? WHERE device_id = ?",
                (now, device_id),
            )
            conn.commit()
            return cursor.rowcount > 0

    def get_device_by_id(self, device_id: str) -> Optional[Device]:
        use_cache = os.environ.get("PCLINK_HOST_MANAGED") != "1"
        with self._lock:
            if use_cache:
                cached = self._cache_by_id.get(device_id)
                if cached is not None:
                    return cached
            with self._get_connection() as conn:
                cursor = conn.execute(
                    "SELECT * FROM devices WHERE device_id = ?", (device_id,)
                )
                row = cursor.fetchone()
                if not row:
                    self._cache_by_id.pop(device_id, None)
                    return None
                dev = Device.from_dict(dict(row))
                if use_cache:
                    self._cache_by_id[dev.device_id] = dev
                    if dev.api_key:
                        self._cache_by_key[dev.api_key] = dev
                return dev

    def get_device_by_api_key(self, api_key: str) -> Optional[Device]:
        use_cache = os.environ.get("PCLINK_HOST_MANAGED") != "1"
        with self._lock:
            if use_cache:
                cached = self._cache_by_key.get(api_key)
                if cached is not None:
                    return cached
            with self._get_connection() as conn:
                cursor = conn.execute(
                    "SELECT * FROM devices WHERE api_key = ?", (api_key,)
                )
                row = cursor.fetchone()
                if not row:
                    self._cache_by_key.pop(api_key, None)
                    return None
                dev = Device.from_dict(dict(row))
                if use_cache:
                    self._cache_by_id[dev.device_id] = dev
                    if dev.api_key:
                        self._cache_by_key[dev.api_key] = dev
                return dev

    def update_device_ip(self, device_id: str, new_ip: str) -> bool:
        with self._lock:
            device = self.get_device_by_id(device_id)
            if not device:
                return False
            if device.current_ip != new_ip:
                self._log_ip_change(device_id, device.current_ip, new_ip)
                device.current_ip = new_ip
                device.last_seen = datetime.now(timezone.utc)
                self._save_device(device)
            return True

    def get_all_devices(self) -> List[Device]:
        with self._lock, self._get_connection() as conn:
            cursor = conn.execute("SELECT * FROM devices ORDER BY last_seen DESC")
            return [Device.from_dict(dict(row)) for row in cursor.fetchall()]

    def get_approved_devices(self) -> List[Device]:
        with self._lock, self._get_connection() as conn:
            cursor = conn.execute(
                "SELECT * FROM devices WHERE is_approved = 1 ORDER BY last_seen DESC"
            )
            return [Device.from_dict(dict(row)) for row in cursor.fetchall()]

    def get_ip_change_history(
        self, device_id: str, limit: int = 50
    ) -> List[IPChangeLog]:
        with self._lock, self._get_connection() as conn:
            cursor = conn.execute(
                "SELECT * FROM ip_change_log WHERE device_id = ? ORDER BY timestamp DESC LIMIT ?",
                (device_id, limit),
            )
            return [
                IPChangeLog(
                    row["device_id"],
                    row["old_ip"],
                    row["new_ip"],
                    datetime.fromisoformat(row["timestamp"]),
                )
                for row in cursor.fetchall()
            ]

    def cleanup_old_devices(self, days: int = 30) -> int:
        cutoff = datetime.now(timezone.utc).timestamp() - (days * 24 * 60 * 60)
        cutoff_iso = datetime.fromtimestamp(cutoff, timezone.utc).isoformat()
        with self._lock, self._get_connection() as conn:
            cursor = conn.execute(
                "DELETE FROM devices WHERE last_seen < ?", (cutoff_iso,)
            )
            deleted = cursor.rowcount
            conn.commit()

        if deleted > 0:
            with self._lock:
                self._cache_by_id.clear()
                self._cache_by_key.clear()
            log.info(f"Cleaned up {deleted} old device records")
        return deleted

    def _save_device(self, device: Device):
        device.permissions = normalize_permissions(device.permissions)
        data = device.to_dict()
        with self._get_connection() as conn:
            conn.execute(
                """
                INSERT OR REPLACE INTO devices
                (device_id, device_name, api_key, device_fingerprint, platform,
                 client_version, current_ip, is_approved, created_at, last_seen,
                 hardware_id, permissions)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
                (
                    data["device_id"],
                    data["device_name"],
                    data["api_key"],
                    data["device_fingerprint"],
                    data["platform"],
                    data["client_version"],
                    data["current_ip"],
                    data["is_approved"],
                    data["created_at"],
                    data["last_seen"],
                    data["hardware_id"],
                    data["permissions"],
                ),
            )
            conn.commit()
        with self._lock:
            self._cache_by_id[device.device_id] = device
            if device.api_key:
                self._cache_by_key[device.api_key] = device

    def _log_ip_change(self, device_id: str, old_ip: str, new_ip: str):
        with self._get_connection() as conn:
            conn.execute(
                """
                INSERT INTO ip_change_log (device_id, old_ip, new_ip, timestamp)
                VALUES (?, ?, ?, ?)
            """,
                (device_id, old_ip, new_ip, datetime.now(timezone.utc).isoformat()),
            )
            conn.commit()


device_manager = DeviceManager()
