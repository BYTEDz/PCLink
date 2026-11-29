# src/pclink/api_server/routers/phone_files.py
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2025 AZHAR ZOUHIR / BYTEDz

import asyncio
import logging
import os
import posixpath
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import uuid
import xml.etree.ElementTree as ET
import zipfile
from typing import Dict, List, Optional, Tuple
from urllib.parse import quote, unquote, urlparse

import anyio
import requests
from requests.adapters import HTTPAdapter
import uvicorn
from fastapi import APIRouter, FastAPI, HTTPException, Request, Response
from fastapi.responses import FileResponse, StreamingResponse
from starlette.background import BackgroundTask

from ...core.config import config_manager
from ...core.device_manager import device_manager

log = logging.getLogger(__name__)
router = APIRouter()
dav_router = APIRouter()

_mounted_drives: Dict[str, dict] = {}
_dav_loopback_lock = threading.Lock()
_dav_loopback_port: Optional[int] = None

_MAX_ZIP_ENTRIES = 5000
_MAX_ZIP_SOURCES = 500

_http_session = requests.Session()
_http_adapter = HTTPAdapter(pool_connections=16, pool_maxsize=32)
_http_session.mount("http://", _http_adapter)
_http_session.mount("https://", _http_adapter)


def _webdav_url(phone_ip: str, path: str) -> str:
    return f"http://{phone_ip}:38081/{quote(path.lstrip('/'), safe='/')}"


def get_active_phone_details(
    target_device_id: Optional[str] = None,
) -> Tuple[Optional[str], Optional[str], Optional[str]]:
    """
    Finds the IP, ID, and API Key of the target device or the first active ONLINE approved device.
    """
    try:
        from ..ws_manager import mobile_manager

        devices = device_manager.get_all_devices()
        approved = [d for d in devices if d.is_approved and d.current_ip]

        # 1. Target device explicitly requested
        if target_device_id:
            for d in approved:
                dev_id = getattr(d, "device_id", None) or getattr(d, "id", None)
                if dev_id == target_device_id:
                    return d.current_ip, dev_id, getattr(d, "api_key", None)

        # 2. Prioritize devices currently connected online via WebSocket
        for d in approved:
            dev_id = getattr(d, "device_id", None) or getattr(d, "id", None)
            if dev_id and dev_id in mobile_manager.device_connections:
                return d.current_ip, dev_id, getattr(d, "api_key", None)

        # 3. Fallback to first approved device if none are active
        if approved:
            d = approved[0]
            dev_id = getattr(d, "device_id", None) or getattr(d, "id", None)
            return d.current_ip, dev_id, getattr(d, "api_key", None)

        return None, None, None
    except Exception as e:
        log.error(f"Error getting phone details: {e}")
        return None, None, None


def _webdav_auth(device_id: Optional[str]) -> Tuple[str, str]:
    return ("pclink", device_id or "")


def _webdav_headers(api_key: Optional[str], depth: Optional[str] = None) -> dict:
    headers = {}
    if api_key:
        headers["x-pclink-token"] = api_key
    if depth:
        headers["Depth"] = depth
    return headers


def _clean_phone_path(path: str) -> str:
    """Normalize a WebDAV path and reject traversal attempts."""
    path = path.strip()
    if not path.startswith("/"):
        path = "/" + path
    parts = [part for part in path.split("/") if part not in ("", ".")]
    if any(part == ".." for part in parts):
        raise HTTPException(status_code=400, detail="Invalid file path")
    return "/" + "/".join(parts)


def _safe_archive_name(name: str) -> str:
    """Strip traversal components from a name before using it inside a zip."""
    parts = [
        part
        for part in str(name).replace("\\", "/").split("/")
        if part not in ("", ".", "..")
    ]
    return "/".join(parts)


def _phone_propfind(
    phone_ip: str,
    device_id: Optional[str],
    api_key: Optional[str],
    path: str,
) -> List[dict]:
    """Return the direct children of a WebDAV collection."""
    url = _webdav_url(phone_ip, path)
    try:
        resp = requests.request(
            "PROPFIND",
            url,
            headers=_webdav_headers(api_key, "1"),
            auth=_webdav_auth(device_id),
            timeout=20,
        )
    except requests.RequestException as exc:
        raise HTTPException(
            status_code=502, detail=f"Could not reach phone storage: {exc}"
        )

    if resp.status_code != 207:
        raise HTTPException(
            status_code=502,
            detail=f"Phone storage returned HTTP {resp.status_code}",
        )

    try:
        root = ET.fromstring(resp.content)
    except ET.ParseError as exc:
        raise HTTPException(status_code=502, detail=f"Invalid WebDAV response: {exc}")

    ns = {"D": "DAV:"}
    normalized_dir = path.rstrip("/") or "/"
    items: List[dict] = []

    for response in root.findall("D:response", ns):
        href_el = response.find("D:href", ns)
        prop = response.find("D:propstat/D:prop", ns)
        if href_el is None or prop is None:
            continue

        href = unquote(href_el.text or "")
        displayname_el = prop.find("D:displayname", ns)
        name = (
            displayname_el.text
            if displayname_el is not None and displayname_el.text
            else href.rstrip("/").split("/")[-1]
        )
        resourcetype = prop.find("D:resourcetype", ns)
        is_dir = (
            resourcetype is not None
            and resourcetype.find("D:collection", ns) is not None
        )

        clean_path = href
        if not clean_path.endswith("/") and is_dir:
            clean_path += "/"
        if (clean_path.rstrip("/") or "/") == normalized_dir:
            continue

        items.append(
            {
                "name": unquote(name),
                "path": clean_path if is_dir else clean_path.rstrip("/"),
                "isDir": is_dir,
            }
        )

    return items


def _build_zip_from_phone(
    phone_ip: str,
    device_id: Optional[str],
    api_key: Optional[str],
    selected_paths: List[str],
) -> Tuple[str, int]:
    """Download the selected WebDAV resources and package them into a zip file."""
    target = tempfile.NamedTemporaryFile(
        prefix="pclink-phone-", suffix=".zip", delete=False
    )
    target.close()

    auth = _webdav_auth(device_id)
    count = 0
    used_names = set()

    try:
        with zipfile.ZipFile(
            target.name, "w", zipfile.ZIP_DEFLATED, allowZip64=True
        ) as archive:

            def unique_name(name: str) -> str:
                candidate = name or "file"
                if candidate not in used_names:
                    used_names.add(candidate)
                    return candidate
                base, ext = posixpath.splitext(candidate)
                index = 2
                while f"{base} ({index}){ext}" in used_names:
                    index += 1
                candidate = f"{base} ({index}){ext}"
                used_names.add(candidate)
                return candidate

            def add_file(path: str, arcname: str) -> None:
                nonlocal count
                if count >= _MAX_ZIP_ENTRIES:
                    raise HTTPException(
                        status_code=413,
                        detail=f"Too many files to archive (limit {_MAX_ZIP_ENTRIES})",
                    )
                url = _webdav_url(phone_ip, path)
                try:
                    resp = requests.get(
                        url,
                        headers=_webdav_headers(api_key),
                        auth=auth,
                        stream=True,
                        timeout=60,
                    )
                except requests.RequestException as exc:
                    raise HTTPException(
                        status_code=502, detail=f"Could not download {path}: {exc}"
                    )

                with resp:
                    if resp.status_code >= 400:
                        raise HTTPException(
                            status_code=502,
                            detail=(
                                f"Phone storage returned HTTP {resp.status_code} "
                                f"for {path}"
                            ),
                        )
                    with archive.open(unique_name(arcname), "w") as dest:
                        for chunk in resp.iter_content(chunk_size=65536):
                            if chunk:
                                dest.write(chunk)
                count += 1

            def add_directory(path: str, arc_prefix: str) -> None:
                nonlocal count
                children = _phone_propfind(phone_ip, device_id, api_key, path)
                if not children and arc_prefix:
                    archive.writestr(arc_prefix, b"")
                    count += 1
                    return
                for item in children:
                    safe_child = _safe_archive_name(item["name"])
                    if not safe_child:
                        continue
                    archive_path = posixpath.join(arc_prefix, safe_child)
                    if item["isDir"]:
                        add_directory(item["path"], archive_path + "/")
                    else:
                        add_file(item["path"], archive_path)

            for selected in selected_paths[:_MAX_ZIP_SOURCES]:
                clean = _clean_phone_path(selected)
                base_name = (
                    _safe_archive_name(posixpath.basename(clean.rstrip("/")))
                    or "phone-files"
                )
                # The browser marks collections with a trailing slash.
                is_dir = selected.rstrip().endswith("/")

                if is_dir:
                    add_directory(clean + "/", base_name + "/")
                else:
                    add_file(clean, base_name)

        return target.name, count
    except Exception:
        try:
            os.unlink(target.name)
        except OSError:
            pass
        raise


def _remove_file(path: str) -> None:
    try:
        os.unlink(path)
    except OSError:
        pass


def _ensure_loopback(request: Request) -> None:
    client_host = request.client.host if request.client else None
    if (
        client_host not in ("127.0.0.1", "::1", "localhost")
        or "cf-ray" in request.headers
        or "cf-connecting-ip" in request.headers
    ):
        raise HTTPException(status_code=403, detail="Loopback access only")


def _get_exact_phone_details(
    device_id: str,
) -> Tuple[Optional[str], Optional[str], Optional[str]]:
    devices = device_manager.get_all_devices()
    for d in devices:
        dev_id = getattr(d, "device_id", None) or getattr(d, "id", None)
        if dev_id == device_id and d.is_approved and d.current_ip:
            return d.current_ip, dev_id, getattr(d, "api_key", None)
    return None, None, None


def _rewrite_propfind_xml(xml_bytes: bytes, mount_prefix: str) -> bytes:
    """Prefix every <D:href> in a PROPFIND response with the mount path."""
    ET.register_namespace("D", "DAV:")
    root = ET.fromstring(xml_bytes)
    ns = {"D": "DAV:"}
    prefix = mount_prefix.rstrip("/")
    for href_el in root.findall(".//D:href", ns):
        raw = (href_el.text or "/").strip()
        if not raw.startswith("/"):
            raw = "/" + raw
        href_el.text = f"{prefix}{raw}" if raw != "/" else f"{prefix}/"
    return ET.tostring(root, encoding="utf-8", xml_declaration=True)


def _rewrite_destination_header(dest: str, phone_ip: str, mount_prefix: str) -> str:
    parsed = urlparse(dest)
    path = parsed.path if parsed.scheme else dest
    prefix = mount_prefix.rstrip("/")
    if path.startswith(prefix):
        path = path[len(prefix) :] or "/"
    if not path.startswith("/"):
        path = "/" + path
    return f"http://{phone_ip}:38081{path}"


def _build_lock_xml(token: str, path: str) -> bytes:
    return (
        '<?xml version="1.0" encoding="utf-8" ?>\n'
        '<D:prop xmlns:D="DAV:">\n'
        "  <D:lockdiscovery>\n"
        "    <D:activelock>\n"
        "      <D:locktype><D:write/></D:locktype>\n"
        "      <D:lockscope><D:exclusive/></D:lockscope>\n"
        "      <D:depth>0</D:depth>\n"
        "      <D:timeout>Second-3600</D:timeout>\n"
        f"      <D:locktoken><D:href>{token}</D:href></D:locktoken>\n"
        f"      <D:lockroot><D:href>{path}</D:href></D:lockroot>\n"
        "    </D:activelock>\n"
        "  </D:lockdiscovery>\n"
        "</D:prop>"
    ).encode("utf-8")


def _build_proppatch_xml(href: str) -> bytes:
    return (
        '<?xml version="1.0" encoding="utf-8" ?>\n'
        '<D:multistatus xmlns:D="DAV:">\n'
        "  <D:response>\n"
        f"    <D:href>{href}</D:href>\n"
        "    <D:propstat>\n"
        "      <D:prop/>\n"
        "      <D:status>HTTP/1.1 200 OK</D:status>\n"
        "    </D:propstat>\n"
        "  </D:response>\n"
        "</D:multistatus>"
    ).encode("utf-8")


def _pick_loopback_port(preferred: int = 38082) -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            s.bind(("127.0.0.1", preferred))
            return preferred
        except OSError:
            s.bind(("127.0.0.1", 0))
            return s.getsockname()[1]


def _ensure_loopback_dav_server() -> int:
    """Start a plain-HTTP loopback-only uvicorn server for OS WebDAV clients."""
    global _dav_loopback_port
    with _dav_loopback_lock:
        if _dav_loopback_port is not None:
            try:
                with socket.create_connection(
                    ("127.0.0.1", _dav_loopback_port), timeout=0.5
                ):
                    return _dav_loopback_port
            except OSError:
                _dav_loopback_port = None

        port = _pick_loopback_port(38082)
        dav_app = FastAPI(title="PCLink Loopback WebDAV", docs_url=None, redoc_url=None)
        dav_app.include_router(dav_router, prefix="/phone/dav")

        config = uvicorn.Config(
            app=dav_app,
            host="127.0.0.1",
            port=port,
            log_level="warning",
            loop="asyncio",
        )
        server = uvicorn.Server(config)
        thread = threading.Thread(
            target=server.run, daemon=True, name="pclink-loopback-dav"
        )
        thread.start()

        deadline = time.time() + 3.0
        while time.time() < deadline:
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                    _dav_loopback_port = port
                    log.info(
                        f"Started loopback WebDAV server on http://127.0.0.1:{port}"
                    )
                    return port
            except OSError:
                time.sleep(0.05)

        raise HTTPException(
            status_code=500, detail="Timed out starting loopback WebDAV server"
        )


def _is_windows_drive_mounted(drive: str, expected_url: str) -> bool:
    if not drive:
        return False
    try:
        res = subprocess.run(
            ["net", "use", drive],
            capture_output=True,
            text=True,
            timeout=5,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        if res.returncode != 0:
            return False
        parsed = urlparse(expected_url)
        unc_path = parsed.path.rstrip("/").replace("/", "\\")
        unc_suffix = f"@{parsed.port}\\DavWWWRoot{unc_path}"
        out = res.stdout.lower()
        return expected_url.rstrip("/").lower() in out or unc_suffix.lower() in out
    except Exception:
        return os.path.exists(f"{drive}\\")


def _ensure_windows_webclient() -> Optional[str]:
    """Ensure the Windows WebClient service is running. Returns an error string or None."""
    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    try:
        q = subprocess.run(
            ["sc", "query", "WebClient"],
            capture_output=True,
            text=True,
            timeout=5,
            creationflags=flags,
        )
        if "RUNNING" in q.stdout:
            return None
        start = subprocess.run(
            ["net", "start", "WebClient"],
            capture_output=True,
            text=True,
            timeout=10,
            creationflags=flags,
        )
        if (
            start.returncode == 0
            or "already been started" in (start.stdout + start.stderr).lower()
        ):
            return None
        return (
            "Windows 'WebClient' service is stopped and could not be started "
            "automatically. Start it from Services (services.msc) or run PCLink as Administrator."
        )
    except Exception as exc:
        return f"Could not check Windows WebClient service: {exc}"


def _mount_windows_drive(device_id: str, url: str, open_window: bool = True) -> dict:
    existing = _mounted_drives.get(device_id)
    if existing and existing.get("platform") == "win32":
        drive = existing.get("drive", "")
        if _is_windows_drive_mounted(drive, url):
            if open_window:
                subprocess.Popen(["explorer.exe", f"{drive}\\"])
            return {"mounted": True, "drive": drive, "url": url, "platform": "win32"}

    webclient_err = _ensure_windows_webclient()

    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    res = subprocess.run(
        ["net", "use", "*", url.rstrip("/"), "/persistent:no"],
        capture_output=True,
        text=True,
        timeout=15,
        creationflags=flags,
    )
    if res.returncode != 0:
        detail = (res.stderr or res.stdout or "net use failed").strip()
        if webclient_err:
            detail = f"{detail} ({webclient_err})"
        raise HTTPException(status_code=502, detail=f"Failed to mount drive: {detail}")

    match = re.search(r"\b([A-Z]:)\b", res.stdout)
    drive = match.group(1) if match else ""
    info = {"mounted": True, "drive": drive, "url": url, "platform": "win32"}
    _mounted_drives[device_id] = info
    if open_window and drive:
        subprocess.Popen(["explorer.exe", f"{drive}\\"])
    return info


def _unmount_windows_drive(device_id: str) -> dict:
    existing = _mounted_drives.pop(device_id, None)
    drive = existing.get("drive") if existing else None
    if drive:
        subprocess.run(
            ["net", "use", drive, "/delete", "/y"],
            capture_output=True,
            text=True,
            timeout=10,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
    return {"mounted": False, "drive": None, "platform": "win32"}


def _is_kde_desktop() -> bool:
    desktop = os.environ.get("XDG_CURRENT_DESKTOP", "").upper()
    session = os.environ.get("DESKTOP_SESSION", "").upper()
    return (
        "KDE" in desktop
        or "PLASMA" in desktop
        or "KDE" in session
        or "PLASMA" in session
        or bool(os.environ.get("KDE_FULL_SESSION"))
    )


def _update_kde_places(
    url: str, label: str, add: bool, device_id: Optional[str] = None
) -> None:
    """Add or remove a WebDAV bookmark in KDE Dolphin's Places sidebar."""
    places_file = os.path.expanduser("~/.local/share/user-places.xbel")
    if not os.path.exists(places_file):
        return
    try:
        ET.register_namespace(
            "bookmark", "http://www.freedesktop.org/standards/desktop-bookmarks"
        )
        ET.register_namespace(
            "mime", "http://www.freedesktop.org/standards/shared-mime-info"
        )
        ET.register_namespace("kdepriv", "http://www.kde.org/kdepriv")
        tree = ET.parse(places_file)
        root = tree.getroot()

        device_suffix = f"/phone/dav/{device_id}/" if device_id else None
        matching = [
            b
            for b in root.findall("bookmark")
            if b.get("href") == url
            or (
                device_suffix
                and (b.get("href") or "").startswith("webdav://127.0.0.1:")
                and (b.get("href") or "").endswith(device_suffix)
            )
        ]

        if add:
            exact = [b for b in matching if b.get("href") == url]
            stale = [b for b in matching if b not in exact]
            for b in stale:
                root.remove(b)
            if len(exact) > 1:
                for b in exact[1:]:
                    root.remove(b)
            if exact:
                if stale or len(exact) > 1:
                    tree.write(places_file, encoding="utf-8", xml_declaration=True)
                return

            bm = ET.SubElement(root, "bookmark", {"href": url})
            title = ET.SubElement(bm, "title")
            title.text = label
            info = ET.SubElement(bm, "info")
            meta_fd = ET.SubElement(
                info, "metadata", {"owner": "http://freedesktop.org"}
            )
            ET.SubElement(
                meta_fd,
                "{http://www.freedesktop.org/standards/desktop-bookmarks}icon",
                {"name": "smartphone"},
            )
            meta_kde = ET.SubElement(info, "metadata", {"owner": "http://www.kde.org"})
            sys_item = ET.SubElement(meta_kde, "isSystemItem")
            sys_item.text = "false"
        else:
            if not matching:
                return
            for b in matching:
                root.remove(b)

        tree.write(places_file, encoding="utf-8", xml_declaration=True)
    except Exception as exc:
        log.debug(f"Could not update KDE Places: {exc}")


def _get_device_label(device_id: str) -> str:
    try:
        for d in device_manager.get_all_devices():
            dev_id = getattr(d, "device_id", None) or getattr(d, "id", None)
            if dev_id == device_id:
                name = getattr(d, "device_name", None) or getattr(d, "name", None)
                if name:
                    return f"{name} (PCLink)"
    except Exception:
        pass
    return "PCLink Phone"


def _open_linux_url(url: str) -> None:
    if url.startswith("webdav://"):
        if shutil.which("dolphin"):
            subprocess.Popen(["dolphin", url])
        elif shutil.which("kioclient"):
            subprocess.Popen(["kioclient", "exec", url])
        elif shutil.which("kioclient5"):
            subprocess.Popen(["kioclient5", "exec", url])
        elif shutil.which("xdg-open"):
            subprocess.Popen(["xdg-open", url])
        else:
            raise HTTPException(
                status_code=501,
                detail="No supported KDE file manager (dolphin/kioclient/xdg-open) found.",
            )
    elif shutil.which("xdg-open"):
        subprocess.Popen(["xdg-open", url])
    else:
        raise HTTPException(
            status_code=501,
            detail="No supported file manager opener (xdg-open) found.",
        )


def _mount_linux_dav(device_id: str, port: int, open_window: bool = True) -> dict:
    label = _get_device_label(device_id)
    if _is_kde_desktop():
        webdav_url = f"webdav://127.0.0.1:{port}/phone/dav/{device_id}/"
        _update_kde_places(webdav_url, label, add=True, device_id=device_id)
        if open_window:
            _open_linux_url(webdav_url)
        info = {
            "mounted": True,
            "drive": None,
            "url": webdav_url,
            "label": label,
            "platform": "linux",
        }
        _mounted_drives[device_id] = info
        return info

    dav_url = f"dav://127.0.0.1:{port}/phone/dav/{device_id}/"
    if shutil.which("gio"):
        subprocess.run(
            ["gio", "mount", dav_url], capture_output=True, text=True, timeout=10
        )
        if open_window and shutil.which("xdg-open"):
            subprocess.Popen(["xdg-open", dav_url])
    elif open_window and shutil.which("xdg-open"):
        subprocess.Popen(["xdg-open", dav_url])
    elif not shutil.which("gio") and not shutil.which("xdg-open"):
        raise HTTPException(
            status_code=501,
            detail="No supported file manager mount tool (gio/xdg-open) found.",
        )

    info = {
        "mounted": True,
        "drive": None,
        "url": dav_url,
        "label": label,
        "platform": "linux",
    }
    _mounted_drives[device_id] = info
    return info


def _unmount_linux_dav(device_id: str, port: int) -> dict:
    existing = _mounted_drives.pop(device_id, None)
    url = (existing or {}).get(
        "url"
    ) or f"dav://127.0.0.1:{port}/phone/dav/{device_id}/"
    if url.startswith("webdav://"):
        _update_kde_places(url, "PCLink Phone", add=False, device_id=device_id)
    elif url.startswith("dav://") and shutil.which("gio"):
        subprocess.run(
            ["gio", "mount", "-u", url], capture_output=True, text=True, timeout=10
        )
    return {"mounted": False, "drive": None, "platform": "linux"}


async def _mount_phone_storage_internal(
    device_id: Optional[str] = None, open_window: bool = True
) -> dict:
    phone_ip, resolved_id, api_key = get_active_phone_details(device_id)
    if not phone_ip or not resolved_id:
        raise HTTPException(status_code=404, detail="No active phone connected")

    # Quick probe to ensure the phone's WebDAV server is reachable
    try:
        probe = await anyio.to_thread.run_sync(
            lambda: requests.request(
                "OPTIONS",
                _webdav_url(phone_ip, "/"),
                headers=_webdav_headers(api_key),
                auth=_webdav_auth(resolved_id),
                timeout=5,
            )
        )
        if probe.status_code >= 500:
            raise HTTPException(status_code=502, detail="Phone WebDAV server error")
    except requests.RequestException as exc:
        raise HTTPException(
            status_code=502,
            detail=f"Phone WebDAV server is unreachable: {exc}",
        )

    port = await anyio.to_thread.run_sync(_ensure_loopback_dav_server)
    http_url = f"http://127.0.0.1:{port}/phone/dav/{resolved_id}/"
    auto_mount = bool(config_manager.get("auto_mount_phone_files", False))

    if sys.platform == "win32":
        res = await anyio.to_thread.run_sync(
            _mount_windows_drive, resolved_id, http_url, open_window
        )
        return {**res, "auto_mount": auto_mount}
    if sys.platform.startswith("linux"):
        res = await anyio.to_thread.run_sync(
            _mount_linux_dav, resolved_id, port, open_window
        )
        return {**res, "auto_mount": auto_mount}
    if sys.platform == "darwin":
        if open_window:
            await anyio.to_thread.run_sync(lambda: subprocess.Popen(["open", http_url]))
        info = {"mounted": True, "drive": None, "url": http_url, "platform": "darwin"}
        _mounted_drives[resolved_id] = info
        return {**info, "auto_mount": auto_mount}

    raise HTTPException(status_code=501, detail=f"Unsupported OS: {sys.platform}")


async def auto_mount_device_if_enabled(device_id: str) -> None:
    """Silently mount phone storage in the background when a device connects."""
    try:
        if not config_manager.get("auto_mount_phone_files", False):
            return
        if not config_manager.get("services", {}).get("files_read", True):
            return
        if device_id in _mounted_drives:
            return

        # Allow the phone's WebDAV server to start after SYNC_STATE
        await asyncio.sleep(1.5)
        if device_id in _mounted_drives:
            return

        await _mount_phone_storage_internal(device_id=device_id, open_window=False)
        log.info(f"Auto-mounted phone storage silently for device {device_id}")
    except Exception as exc:
        log.debug(f"Auto-mount skipped for {device_id}: {exc}")


@router.get("/.mount-status")
async def get_mount_status(request: Request, device_id: Optional[str] = None):
    auto_mount = bool(config_manager.get("auto_mount_phone_files", False))
    _, resolved_id, _ = get_active_phone_details(device_id)
    if not resolved_id:
        return {
            "mounted": False,
            "drive": None,
            "platform": sys.platform,
            "auto_mount": auto_mount,
        }

    entry = _mounted_drives.get(resolved_id)
    if not entry:
        return {
            "mounted": False,
            "drive": None,
            "platform": sys.platform,
            "auto_mount": auto_mount,
        }

    if sys.platform == "win32":
        drive = entry.get("drive", "")
        url = entry.get("url", "")
        if not await anyio.to_thread.run_sync(_is_windows_drive_mounted, drive, url):
            _mounted_drives.pop(resolved_id, None)
            return {
                "mounted": False,
                "drive": None,
                "platform": "win32",
                "auto_mount": auto_mount,
            }

    return {**entry, "auto_mount": auto_mount}


@router.post("/.auto-mount")
async def set_auto_mount(request: Request, device_id: Optional[str] = None):
    data = await request.json()
    enabled = bool(data.get("enabled", False))
    config_manager.set("auto_mount_phone_files", enabled)

    if enabled:
        try:
            return await _mount_phone_storage_internal(
                device_id=device_id, open_window=False
            )
        except Exception:
            pass

    status = await get_mount_status(request, device_id=device_id)
    return {**status, "auto_mount": enabled}


@router.post("/.mount")
async def mount_phone_storage(request: Request, device_id: Optional[str] = None):
    return await _mount_phone_storage_internal(device_id=device_id, open_window=True)


@router.post("/.open")
async def open_mounted_phone_storage(request: Request, device_id: Optional[str] = None):
    _, resolved_id, _ = get_active_phone_details(device_id)
    if not resolved_id:
        raise HTTPException(status_code=404, detail="No active phone connected")

    entry = _mounted_drives.get(resolved_id)
    if not entry:
        return await mount_phone_storage(request, device_id=resolved_id)

    if sys.platform == "win32":
        drive = entry.get("drive", "")
        url = entry.get("url", "")
        if await anyio.to_thread.run_sync(_is_windows_drive_mounted, drive, url):
            await anyio.to_thread.run_sync(
                lambda: subprocess.Popen(["explorer.exe", f"{drive}\\"])
            )
            return entry
        return await mount_phone_storage(request, device_id=resolved_id)

    if sys.platform.startswith("linux"):
        url = entry.get("url")
        if url:
            await anyio.to_thread.run_sync(_open_linux_url, url)
            return entry
        return await mount_phone_storage(request, device_id=resolved_id)

    if sys.platform == "darwin":
        url = entry.get("url")
        if url:
            await anyio.to_thread.run_sync(lambda: subprocess.Popen(["open", url]))
            return entry

    return await mount_phone_storage(request, device_id=resolved_id)


@router.post("/.unmount")
async def unmount_phone_storage(request: Request, device_id: Optional[str] = None):
    _, resolved_id, _ = get_active_phone_details(device_id)
    if not resolved_id:
        return {"mounted": False, "drive": None, "platform": sys.platform}

    port = _dav_loopback_port or 38082
    if sys.platform == "win32":
        return await anyio.to_thread.run_sync(_unmount_windows_drive, resolved_id)
    if sys.platform.startswith("linux"):
        return await anyio.to_thread.run_sync(_unmount_linux_dav, resolved_id, port)
    _mounted_drives.pop(resolved_id, None)
    return {"mounted": False, "drive": None, "platform": sys.platform}


async def _forward_streaming_put(
    request: Request,
    url: str,
    headers: dict,
    auth: Tuple[str, str],
    timeout: float,
    params: Optional[dict] = None,
    stream: bool = False,
):
    """Stream an incoming PUT request body to the phone using bounded memory."""
    content_length = request.headers.get("content-length")
    if content_length:
        headers["Content-Length"] = content_length

    _EOF = object()
    chunk_queue: asyncio.Queue = asyncio.Queue(maxsize=16)
    loop = asyncio.get_running_loop()
    abort_event = threading.Event()

    async def _feed_stream():
        try:
            async for chunk in request.stream():
                if abort_event.is_set():
                    break
                if chunk:
                    while not abort_event.is_set():
                        try:
                            await asyncio.wait_for(chunk_queue.put(chunk), timeout=0.5)
                            break
                        except asyncio.TimeoutError:
                            continue
        except Exception as exc:
            if not abort_event.is_set():
                await chunk_queue.put(exc)
        finally:
            if not abort_event.is_set():
                try:
                    await asyncio.wait_for(chunk_queue.put(_EOF), timeout=1.0)
                except Exception:
                    pass

    def _body_iter():
        try:
            while True:
                item = asyncio.run_coroutine_threadsafe(
                    chunk_queue.get(), loop
                ).result()
                if item is _EOF:
                    break
                if isinstance(item, Exception):
                    raise item
                yield item
        finally:
            abort_event.set()

    feeder_task = asyncio.create_task(_feed_stream())
    try:
        return await anyio.to_thread.run_sync(
            lambda: _http_session.request(
                method="PUT",
                url=url,
                headers=headers,
                data=_body_iter(),
                params=params,
                auth=auth,
                stream=stream,
                timeout=timeout,
            )
        )
    except requests.RequestException:
        abort_event.set()
        raise
    finally:
        abort_event.set()
        if not feeder_task.done():
            feeder_task.cancel()


@dav_router.api_route(
    "/{device_id}",
    methods=[
        "GET",
        "HEAD",
        "PUT",
        "DELETE",
        "PROPFIND",
        "PROPPATCH",
        "OPTIONS",
        "MKCOL",
        "MOVE",
        "COPY",
        "LOCK",
        "UNLOCK",
    ],
)
@dav_router.api_route(
    "/{device_id}/{path:path}",
    methods=[
        "GET",
        "HEAD",
        "PUT",
        "DELETE",
        "PROPFIND",
        "PROPPATCH",
        "OPTIONS",
        "MKCOL",
        "MOVE",
        "COPY",
        "LOCK",
        "UNLOCK",
    ],
)
async def native_webdav_mount(request: Request, device_id: str, path: str = ""):
    """Loopback-only WebDAV endpoint for native OS file managers (Explorer, gio, Dolphin)."""
    _ensure_loopback(request)

    if not config_manager.get("services", {}).get("files_read", True):
        raise HTTPException(status_code=403, detail="Phone files service is disabled")

    phone_ip, resolved_id, api_key = _get_exact_phone_details(device_id)
    if not phone_ip or not resolved_id:
        raise HTTPException(status_code=404, detail="Device not connected")

    method = request.method
    mount_prefix = f"/phone/dav/{device_id}"
    full_href = f"{mount_prefix}/{path.lstrip('/')}" if path else f"{mount_prefix}/"

    if method == "LOCK":
        token = f"urn:uuid:{uuid.uuid4()}"
        return Response(
            content=_build_lock_xml(token, full_href),
            status_code=200,
            media_type="application/xml; charset=utf-8",
            headers={"Lock-Token": f"<{token}>"},
        )
    if method == "UNLOCK":
        return Response(status_code=204)
    if method == "PROPPATCH":
        return Response(
            content=_build_proppatch_xml(full_href),
            status_code=207,
            media_type="application/xml; charset=utf-8",
        )

    url = _webdav_url(phone_ip, path)
    excluded_req = {"host", "content-length", "authorization", "connection"}
    headers = {
        k: v for k, v in request.headers.items() if k.lower() not in excluded_req
    }
    if api_key:
        headers["x-pclink-token"] = api_key

    if method == "PROPFIND" and headers.get("Depth", "").lower() == "infinity":
        headers["Depth"] = "1"

    if method in ("MOVE", "COPY"):
        dest = headers.pop("destination", None) or headers.pop("Destination", None)
        if dest:
            headers["Destination"] = _rewrite_destination_header(
                dest, phone_ip, mount_prefix
            )
        headers["Overwrite"] = headers.pop("overwrite", headers.pop("Overwrite", "T"))

    timeout = 120.0 if method == "PUT" else 20.0
    content_length = request.headers.get("content-length")

    if method == "PUT" and content_length != "0":
        try:
            resp = await _forward_streaming_put(
                request=request,
                url=url,
                headers=headers,
                auth=_webdav_auth(resolved_id),
                timeout=timeout,
            )
        except requests.RequestException as exc:
            raise HTTPException(status_code=502, detail=f"Phone unreachable: {exc}")
    else:
        body = b"" if content_length == "0" else await request.body()
        try:
            resp = await anyio.to_thread.run_sync(
                lambda: _http_session.request(
                    method=method,
                    url=url,
                    headers=headers,
                    data=body,
                    auth=_webdav_auth(resolved_id),
                    stream=(method == "GET"),
                    timeout=timeout,
                )
            )
        except requests.RequestException as exc:
            raise HTTPException(status_code=502, detail=f"Phone unreachable: {exc}")

    excluded_resp = {
        "content-encoding",
        "content-length",
        "transfer-encoding",
        "connection",
    }
    resp_headers = {
        k: v for k, v in resp.headers.items() if k.lower() not in excluded_resp
    }

    if method == "OPTIONS":
        resp_headers["DAV"] = "1, 2"
        resp_headers["MS-Author-Via"] = "DAV"
        allow = resp_headers.get("Allow", "")
        if "PUT" in allow:
            for extra in ("MOVE", "COPY", "LOCK", "UNLOCK", "PROPPATCH"):
                if extra not in allow:
                    allow = f"{allow}, {extra}" if allow else extra
            resp_headers["Allow"] = allow
        resp.close()
        return Response(status_code=resp.status_code, headers=resp_headers)

    if method == "PROPFIND" and resp.status_code == 207:
        try:
            rewritten = _rewrite_propfind_xml(resp.content, mount_prefix)
            return Response(
                content=rewritten,
                status_code=207,
                media_type="application/xml; charset=utf-8",
                headers=resp_headers,
            )
        finally:
            resp.close()

    if method == "GET" and resp.status_code < 400:

        def generate():
            try:
                for chunk in resp.iter_content(chunk_size=65536):
                    yield chunk
            finally:
                resp.close()

        return StreamingResponse(
            generate(), status_code=resp.status_code, headers=resp_headers
        )

    try:
        return Response(
            content=resp.content, status_code=resp.status_code, headers=resp_headers
        )
    finally:
        resp.close()


@router.api_route("/.zip-download", methods=["GET", "POST"])
async def download_phone_zip(request: Request):
    """Proxy a multi-file selection from the phone and return it as one zip."""
    device_id: Optional[str] = None
    name: Optional[str] = None
    paths: List[str] = []

    if request.method == "POST":
        try:
            form = await request.form()
            paths = [str(value) for value in form.getlist("paths")]
            device_id = str(form.get("device_id") or "") or None
            name = str(form.get("name") or "") or None
        except Exception as exc:
            raise HTTPException(status_code=400, detail=f"Invalid form data: {exc}")
    else:
        paths = request.query_params.getlist("paths")
        device_id = request.query_params.get("device_id")
        name = request.query_params.get("name")

    if not paths:
        raise HTTPException(status_code=400, detail="No files were selected")
    if len(paths) > _MAX_ZIP_SOURCES:
        raise HTTPException(
            status_code=413,
            detail=f"Too many selected items (limit {_MAX_ZIP_SOURCES})",
        )

    phone_ip, resolved_device_id, api_key = get_active_phone_details(device_id)
    if not phone_ip:
        raise HTTPException(status_code=404, detail="No active phone connected")

    safe_name = re.sub(r"[^\w.\- ]+", "_", (name or "phone-files").strip())
    safe_name = (safe_name or "phone-files").strip(". ") or "phone-files"
    if not safe_name.lower().endswith(".zip"):
        safe_name += ".zip"

    try:
        zip_path, file_count = await anyio.to_thread.run_sync(
            _build_zip_from_phone,
            phone_ip,
            resolved_device_id,
            api_key,
            paths,
        )
    except HTTPException:
        raise
    except Exception as exc:
        log.error(f"Failed to build phone zip: {exc}", exc_info=True)
        raise HTTPException(status_code=500, detail="Failed to build archive")

    if file_count == 0:
        _remove_file(zip_path)
        raise HTTPException(
            status_code=404, detail="No downloadable files found in the selection"
        )

    log.info(
        f"Streaming zip archive with {file_count} file(s) from device {resolved_device_id}"
    )
    return FileResponse(
        zip_path,
        filename=safe_name,
        media_type="application/zip",
        background=BackgroundTask(_remove_file, zip_path),
    )


@router.api_route(
    "/{path:path}",
    methods=[
        "GET",
        "POST",
        "PUT",
        "DELETE",
        "PROPFIND",
        "OPTIONS",
        "MKCOL",
        "MOVE",
        "COPY",
    ],
)
async def proxy_webdav(request: Request, path: str):
    """Proxies WebDAV requests to the phone's WebDAV server."""
    target_device_id = request.query_params.get("device_id")
    phone_ip, device_id, api_key = get_active_phone_details(target_device_id)

    if not phone_ip:
        log.warning("Proxy failed: No active phone connected")
        raise HTTPException(status_code=404, detail="No active phone connected")

    is_browse = False
    actual_path = path
    method = request.method

    if path.startswith(".browse"):
        is_browse = True
        actual_path = path[7:]
        if not actual_path.startswith("/"):
            actual_path = "/" + actual_path
        method = "PROPFIND"

    url = _webdav_url(phone_ip, actual_path)
    log.info(f"Proxying WebDAV: {method} {url} (DeviceID={device_id})")

    auth = ("pclink", device_id)

    excluded_request_headers = {"host", "content-length", "authorization", "connection"}
    headers = {
        k: v
        for k, v in request.headers.items()
        if k.lower() not in excluded_request_headers
    }

    if is_browse:
        headers["Depth"] = request.headers.get("Depth", "1")

    if api_key:
        headers["x-pclink-token"] = api_key

    if method in ("MOVE", "COPY"):
        destination = headers.pop("destination", None)
        if destination and destination.startswith("/"):
            headers["Destination"] = f"http://{phone_ip}:38081{destination}"
        headers["Overwrite"] = headers.pop("overwrite", "F")

    try:
        current_timeout = 60.0 if method == "PUT" else 20.0
        forwarded_params = {
            k: v for k, v in request.query_params.items() if k != "device_id"
        }
        content_length = request.headers.get("content-length")

        if method == "PUT" and content_length != "0":
            resp = await _forward_streaming_put(
                request=request,
                url=url,
                headers=headers,
                auth=auth,
                timeout=current_timeout,
                params=forwarded_params,
                stream=True,
            )
        else:
            body = b"" if content_length == "0" else await request.body()
            max_retries = 3

            def make_request():
                return _http_session.request(
                    method=method,
                    url=url,
                    headers=headers,
                    data=body,
                    params=forwarded_params,
                    auth=auth,
                    stream=True,
                    timeout=current_timeout,
                )

            resp = None
            for attempt in range(max_retries):
                try:
                    resp = await anyio.to_thread.run_sync(make_request)
                    break
                except (requests.ConnectionError, requests.Timeout) as e:
                    log.warning(f"WebDAV proxy attempt {attempt + 1} failed ({e})")
                    if attempt < max_retries - 1:
                        await asyncio.sleep(1.0)
                        continue
                    raise

        if resp is None:
            raise HTTPException(
                status_code=502, detail="No response received from phone"
            )

        if is_browse and resp.status_code == 207:
            try:
                items = []
                root = ET.fromstring(resp.content)
                ns = {"D": "DAV:"}

                for response in root.findall("D:response", ns):
                    href_el = response.find("D:href", ns)
                    if href_el is None:
                        continue
                    href = href_el.text

                    prop = response.find("D:propstat/D:prop", ns)
                    if prop is None:
                        continue

                    displayname_el = prop.find("D:displayname", ns)
                    name = (
                        displayname_el.text
                        if (displayname_el is not None and displayname_el.text)
                        else href.rstrip("/").split("/")[-1]
                    )

                    resourcetype = prop.find("D:resourcetype", ns)
                    is_dir = (
                        resourcetype is not None
                        and resourcetype.find("D:collection", ns) is not None
                    )

                    size_el = prop.find("D:getcontentlength", ns)
                    size = int(size_el.text) if size_el is not None else 0

                    modified_el = prop.find("D:getlastmodified", ns)
                    modified = modified_el.text if modified_el is not None else ""

                    clean_path = unquote(href)

                    items.append(
                        {
                            "name": unquote(name),
                            "path": clean_path,
                            "isDir": is_dir,
                            "size": size,
                            "modified": modified,
                        }
                    )

                normalized_actual = actual_path.rstrip("/")
                if not normalized_actual:
                    normalized_actual = "/"

                final_items = [
                    it
                    for it in items
                    if unquote(it["path"]).rstrip("/") != normalized_actual
                ]

                return {"items": final_items, "path": actual_path}
            except Exception as e:
                log.error(f"Failed to parse WebDAV XML: {e}")

        excluded_response_headers = {
            "content-encoding",
            "content-length",
            "transfer-encoding",
            "connection",
        }
        resp_headers = {
            k: v
            for k, v in resp.headers.items()
            if k.lower() not in excluded_response_headers
        }

        if resp.status_code >= 400:
            log.warning(
                f"Phone responded with error {resp.status_code}: {resp.text[:200]}"
            )

        if method == "GET" and resp.status_code < 400:

            def generate():
                try:
                    for chunk in resp.iter_content(chunk_size=65536):
                        yield chunk
                finally:
                    resp.close()

            return StreamingResponse(
                generate(), status_code=resp.status_code, headers=resp_headers
            )

        try:
            return Response(
                content=resp.content, status_code=resp.status_code, headers=resp_headers
            )
        finally:
            resp.close()

    except HTTPException:
        raise
    except requests.RequestException as e:
        log.error(f"Failed to proxy WebDAV request to {url}: {e}")
        raise HTTPException(
            status_code=502, detail=f"Failed to communicate with phone: {str(e)}"
        )
    except Exception as e:
        log.error(f"Unexpected error in proxy_webdav: {e}", exc_info=True)
        raise HTTPException(status_code=500, detail=f"Internal Server Error: {str(e)}")
