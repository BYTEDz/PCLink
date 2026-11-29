# filepath: src/pclink/cli/commands/send.py

# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2025 AZHAR ZOUHIR / BYTEDz

import gettext
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Dict, List, Optional, Tuple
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
        device_id = chosen["device_id"]
        device_name = chosen.get("device_name") or device_id
    else:
        device_id = phone_info["device_id"]
        device_name = phone_info.get("device_name") or device_id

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

    payload = {
        "device_id": device_id,
        "files": [
            {"path": str(local_path), "name": rel_path}
            for local_path, rel_path in transfer_items
        ],
    }

    errors: List[str] = []
    sent_count = 0
    try:
        push_res = requests.post(
            f"{CONTROL_API_URL}/push-to-phone",
            json=payload,
            timeout=15,
        )
        if not push_res.ok:
            try:
                err_detail = push_res.json().get("detail") or push_res.text
            except Exception:
                err_detail = f"HTTP {push_res.status_code}"
            errors.append(str(err_detail))
        else:
            data = push_res.json()
            sent_count = int(data.get("count", 0))
            errors.extend(data.get("errors") or [])
    except requests.RequestException as e:
        errors.append(str(e))

    if not errors and not missing:
        if total == 1:
            fname = transfer_items[0][1]
            done_title = _("Sending to {}").format(device_name)
            done_body = f"\u2068{fname}\u2069 ({size_str})\n" + _(
                "Downloading to Download/PCLink"
            )
            cli_done = _("Queued {} ({}) on {}.").format(fname, size_str, device_name)
        else:
            done_title = _("Sending {} files to {}").format(sent_count, device_name)
            done_body = _("{} total\nDownloading to Download/PCLink").format(size_str)
            cli_done = _("Queued {} files ({}) on {}.").format(
                sent_count, size_str, device_name
            )
        _notify(done_title, done_body, icon="emblem-default")
        click.secho(f"✓ {cli_done}", fg="green", bold=True)
    else:
        if missing:
            errors.extend([f"{m}: {_('Not found')}" for m in missing])
        first_err = errors[0] if errors else _("Unknown error")
        if sent_count > 0:
            err_title = _("Queued {}/{} files on {}").format(
                sent_count, total, device_name
            )
            err_body = first_err
            cli_err = _("Queued {}/{} files on {}. Failed: {}").format(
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
