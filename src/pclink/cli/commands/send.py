# filepath: src/pclink/cli/commands/send.py

# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2025 AZHAR ZOUHIR / BYTEDz

import gettext
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Dict, List, Optional, Tuple
from urllib.parse import quote
import click
import requests

from ...core.notifier import get_system_notifier
from ..helpers import CONTROL_API_URL, is_server_running

_ = gettext.gettext


_notifier_instance = None


def _notify(title: str, message: str, icon: Optional[str] = None) -> None:
    global _notifier_instance
    try:
        if _notifier_instance is None:
            _notifier_instance = get_system_notifier()
        if _notifier_instance.is_available():
            _notifier_instance.show(title, message, icon=icon)
    except Exception:
        pass


def _report_tray_progress(active: bool, text: str = "", percent: int = 0) -> None:
    try:
        requests.post(
            f"{CONTROL_API_URL}/send-progress",
            json={"active": active, "text": text, "percent": percent},
            timeout=0.3,
        )
    except Exception:
        pass


def _format_size(num_bytes: int) -> str:
    size = float(num_bytes)
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if size < 1024.0 or unit == "TB":
            return f"{size:.0f} {unit}" if unit == "B" else f"{size:.1f} {unit}"
        size /= 1024.0
    return f"{num_bytes} B"


def _collect_transfer_items(
    raw_paths: Tuple[str, ...],
) -> Tuple[List[Tuple[Path, str]], List[str]]:
    items: List[Tuple[Path, str]] = []
    missing: List[str] = []

    for raw in raw_paths:
        p = Path(raw).expanduser().resolve()
        if not p.exists():
            missing.append(raw)
            continue

        if p.is_file():
            items.append((p, p.name))
        elif p.is_dir():
            for root, _, filenames in os.walk(p):
                root_path = Path(root)
                for fname in filenames:
                    full_path = root_path / fname
                    rel_path = str(full_path.relative_to(p.parent)).replace("\\", "/")
                    items.append((full_path, rel_path))

    return items, missing


def _ensure_remote_dir(
    base_url: str, rel_dir: str, auth: Tuple[str, str], headers: dict
) -> None:
    parts = [part for part in rel_dir.strip("/").split("/") if part]
    current = ""
    for part in parts:
        current = f"{current}/{part}"
        url = f"{base_url}/{quote(current.lstrip('/'), safe='/')}"
        try:
            requests.request("MKCOL", url, auth=auth, headers=headers, timeout=10)
        except requests.RequestException:
            pass


def _pick_target_device(devices: List[Dict]) -> Optional[Dict]:
    """Prompt the user to pick a target phone when multiple devices are online."""
    if sys.stdout.isatty():
        try:
            import questionary
            from ..helpers import PCLINK_CLI_STYLE

            choices = [
                questionary.Choice(title=f"{d['device_name']} ({d['ip']})", value=d)
                for d in devices
            ]
            return questionary.select(
                _("Multiple phones connected. Select destination:"),
                choices=choices,
                style=PCLINK_CLI_STYLE,
            ).ask()
        except Exception:
            click.secho(_("Multiple phones connected:"), fg="cyan", bold=True)
            for idx, d in enumerate(devices, 1):
                click.echo(f"  {idx}. {d['device_name']} ({d['ip']})")
            choice = click.prompt(_("Select device number"), type=int, default=1)
            if 1 <= choice <= len(devices):
                return devices[choice - 1]
            return None

    if sys.platform.startswith("linux"):
        if shutil.which("kdialog"):
            cmd = [
                "kdialog",
                "--title",
                "PCLink — Send to Phone",
                "--menu",
                _("Select destination phone:"),
            ]
            for d in devices:
                cmd.extend([d["device_id"], f"{d['device_name']} ({d['ip']})"])
            res = subprocess.run(cmd, capture_output=True, text=True)
            if res.returncode != 0:
                return None
            chosen_id = res.stdout.strip()
            return next((d for d in devices if d["device_id"] == chosen_id), None)

        if shutil.which("zenity"):
            cmd = [
                "zenity",
                "--list",
                "--title=PCLink — Send to Phone",
                f"--text={_('Select destination phone:')}",
                "--column=ID",
                "--column=Phone",
                "--hide-column=1",
            ]
            for d in devices:
                cmd.extend([d["device_id"], f"{d['device_name']} ({d['ip']})"])
            res = subprocess.run(cmd, capture_output=True, text=True)
            if res.returncode != 0:
                return None
            chosen_id = res.stdout.strip()
            return next((d for d in devices if d["device_id"] == chosen_id), None)

    try:
        import tkinter as tk

        selected: Dict[str, Optional[Dict]] = {"device": None}
        root = tk.Tk()
        root.title("PCLink — Send to Phone")
        root.resizable(False, False)

        tk.Label(root, text=_("Select destination phone:"), padx=12, pady=8).pack(
            anchor="w"
        )
        listbox = tk.Listbox(
            root, width=42, height=min(8, len(devices)), activestyle="dotbox"
        )
        for d in devices:
            listbox.insert(tk.END, f"{d['device_name']} ({d['ip']})")
        listbox.selection_set(0)
        listbox.pack(padx=12, pady=4)

        def on_send():
            sel = listbox.curselection()
            if sel:
                selected["device"] = devices[sel[0]]
            root.destroy()

        btn_frame = tk.Frame(root, pady=8)
        btn_frame.pack()
        tk.Button(btn_frame, text=_("Send"), width=10, command=on_send).pack(
            side=tk.LEFT, padx=6
        )
        tk.Button(btn_frame, text=_("Cancel"), width=10, command=root.destroy).pack(
            side=tk.LEFT, padx=6
        )
        root.mainloop()
        return selected["device"]
    except Exception:
        return devices[0]


@click.command(name="send", help=_("Send file(s) to the currently connected phone."))
@click.argument("files", nargs=-1, required=True)
@click.option(
    "--device",
    "-d",
    default=None,
    help=_("Target device ID or name (defaults to the active connected phone)."),
)
def send_command(files: Tuple[str, ...], device: Optional[str]) -> None:
    if not is_server_running():
        msg = _("PCLink Server is not running. Start PCLink to send files.")
        _notify(_("PCLink Server Offline"), msg, icon="dialog-warning")
        click.secho(msg, fg="red", err=True)
        sys.exit(1)

    try:
        params = {"device_id": device} if device else None
        res = requests.get(f"{CONTROL_API_URL}/active-phone", params=params, timeout=3)
        res.raise_for_status()
        phone_info = res.json()
    except Exception as e:
        msg = _("Failed to query active phone from PCLink Server: {}").format(e)
        _notify(_("PCLink Connection Error"), msg, icon="dialog-error")
        click.secho(msg, fg="red", err=True)
        sys.exit(1)

    if not phone_info.get("connected"):
        msg = _("No active phone connected. Please connect your phone first.")
        _notify(_("No Phone Connected"), msg, icon="dialog-warning")
        click.secho(msg, fg="red", err=True)
        sys.exit(1)

    online_devices = phone_info.get("devices") or []
    if not device and len(online_devices) > 1:
        chosen = _pick_target_device(online_devices)
        if not chosen:
            sys.exit(0)
        phone_ip = chosen["ip"]
        device_id = chosen["device_id"]
        device_name = chosen.get("device_name") or device_id
        api_key = chosen.get("api_key")
    else:
        phone_ip = phone_info["ip"]
        device_id = phone_info["device_id"]
        device_name = phone_info.get("device_name") or device_id
        api_key = phone_info.get("api_key")

    transfer_items, missing = _collect_transfer_items(files)
    if not transfer_items:
        msg = _("No valid files found to send.")
        if missing:
            msg = _("File not found: {}").format(missing[0])
        _notify(_("Transfer Failed"), msg, icon="dialog-error")
        click.secho(msg, fg="red", err=True)
        sys.exit(1)

    total = len(transfer_items)
    total_bytes = sum(p.stat().st_size for p, _ in transfer_items)
    size_str = _format_size(total_bytes)

    if total == 1:
        fname = transfer_items[0][1]
        cli_msg = _("Sending {} ({}) to {}...").format(fname, size_str, device_name)
    else:
        cli_msg = _("Sending {} files ({}) to {}...").format(
            total, size_str, device_name
        )
    click.secho(cli_msg, fg="cyan")
    _report_tray_progress(True, f"Sending to {device_name} (0%)", 0)

    base_url = f"http://{phone_ip}:38081"
    auth = ("pclink", device_id)
    headers = {"x-pclink-token": api_key} if api_key else {}

    _ensure_remote_dir(base_url, "Download/PCLink", auth, headers)

    sent_count = 0
    bytes_sent_total = 0
    transfer_start = time.monotonic()
    last_notify_time = transfer_start
    errors: List[str] = []

    class _ProgressFile:
        def __init__(self, file_obj, size: int, display_name: str):
            self._f = file_obj
            self._size = size
            self._display_name = display_name

        def __len__(self) -> int:
            return self._size

        def read(self, size: int = -1) -> bytes:
            nonlocal bytes_sent_total, last_notify_time
            chunk = self._f.read(size)
            if chunk:
                bytes_sent_total += len(chunk)
                now = time.monotonic()
                if total_bytes > 0 and (now - last_notify_time) >= 0.4:
                    last_notify_time = now
                    pct = min(99, int((bytes_sent_total * 100) / total_bytes))
                    elapsed = max(0.1, now - transfer_start)
                    speed_mb = (bytes_sent_total / (1024 * 1024)) / elapsed
                    _report_tray_progress(
                        True,
                        f"Sending {self._display_name} ({pct}% • {speed_mb:.1f} MB/s)",
                        pct,
                    )
            return chunk

    try:
        for local_path, rel_path in transfer_items:
            target_rel = f"Download/PCLink/{rel_path.lstrip('/')}"
            target_url = f"{base_url}/{quote(target_rel, safe='/')}"
            file_size = local_path.stat().st_size
            baseline_bytes = bytes_sent_total
            max_attempts = 3

            for attempt in range(1, max_attempts + 1):
                bytes_sent_total = baseline_bytes
                try:
                    if file_size == 0:
                        resp = requests.put(
                            target_url,
                            data=b"",
                            auth=auth,
                            headers=headers,
                            timeout=120,
                        )
                    else:
                        with open(local_path, "rb") as f:
                            resp = requests.put(
                                target_url,
                                data=_ProgressFile(f, file_size, rel_path),
                                auth=auth,
                                headers=headers,
                                timeout=120,
                            )
                    if 200 <= resp.status_code < 300:
                        sent_count += 1
                        break
                    elif resp.status_code == 403:
                        errors.append(
                            f"{rel_path}: {_('Phone storage is in Read-Only mode')}"
                        )
                        break
                    elif resp.status_code >= 500 and attempt < max_attempts:
                        time.sleep(2)
                        continue
                    else:
                        errors.append(f"{rel_path}: HTTP {resp.status_code}")
                        break
                except requests.RequestException as e:
                    if attempt < max_attempts:
                        _report_tray_progress(
                            True,
                            f"Retrying {rel_path} ({attempt}/{max_attempts - 1})...",
                            min(99, int((baseline_bytes * 100) / total_bytes))
                            if total_bytes > 0
                            else 0,
                        )
                        time.sleep(2)
                        continue
                    errors.append(f"{rel_path}: {e}")
    finally:
        _report_tray_progress(False)
    if not errors and not missing:
        if total == 1:
            fname = transfer_items[0][1]
            done_title = _("Sent to {}").format(device_name)
            done_body = f"\u2068{fname}\u2069 ({size_str})\n" + _(
                "Saved in Download/PCLink"
            )
            cli_done = _("Sent {} ({}) to {}.").format(fname, size_str, device_name)
        else:
            done_title = _("Sent {} files to {}").format(sent_count, device_name)
            done_body = _("{} total\nSaved in Download/PCLink").format(size_str)
            cli_done = _("Sent {} files ({}) to {}.").format(
                sent_count, size_str, device_name
            )
        _notify(done_title, done_body, icon="emblem-default")
        click.secho(f"✓ {cli_done}", fg="green", bold=True)
    else:
        if missing:
            errors.extend([f"{m}: {_('Not found')}" for m in missing])
        first_err = errors[0]
        if sent_count > 0:
            err_title = _("Sent {}/{} files to {}").format(
                sent_count, total, device_name
            )
            err_body = first_err
            cli_err = _("Sent {}/{} files to {}. Failed: {}").format(
                sent_count, total, device_name, first_err
            )
        elif total == 1:
            err_title = _("Failed to send to {}").format(device_name)
            err_body = f"{transfer_items[0][1]}\n{first_err}"
            cli_err = _("Failed to send {}: {}").format(transfer_items[0][1], first_err)
        else:
            err_title = _("Failed to send to {}").format(device_name)
            err_body = first_err
            cli_err = _("Failed to send files to {}: {}").format(device_name, first_err)

        _notify(err_title, err_body, icon="dialog-error")
        click.secho(f"✗ {cli_err}", fg="red", bold=True, err=True)
        sys.exit(1)
