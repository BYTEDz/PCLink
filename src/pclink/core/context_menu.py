# src/pclink/core/context_menu.py
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2025 AZHAR ZOUHIR / BYTEDz

import logging
import os
import shutil
import sys
from pathlib import Path
from typing import Tuple

from .utils import resource_path

log = logging.getLogger(__name__)


def _is_linux_dark_theme() -> bool:
    """Detect whether the current Linux desktop theme is dark."""
    kdeglobals = Path.home() / ".config" / "kdeglobals"
    if kdeglobals.exists():
        try:
            import configparser

            cp = configparser.ConfigParser(interpolation=None)
            cp.read(kdeglobals, encoding="utf-8")
            bg = cp.get("Colors:Window", "BackgroundNormal", fallback="").strip()
            if bg:
                parts = [int(x.strip()) for x in bg.split(",")[:3]]
                if len(parts) == 3:
                    luma = 0.299 * parts[0] + 0.587 * parts[1] + 0.114 * parts[2]
                    return luma < 128
            scheme = cp.get("General", "ColorScheme", fallback="").lower()
            if scheme:
                return "dark" in scheme
        except Exception:
            pass

    try:
        import subprocess

        for schema, key in (
            ("org.gnome.desktop.interface", "color-scheme"),
            ("org.gnome.desktop.interface", "gtk-theme"),
        ):
            res = subprocess.run(
                ["gsettings", "get", schema, key],
                capture_output=True,
                text=True,
                timeout=1,
            )
            if res.returncode == 0:
                val = res.stdout.strip().lower().replace("'", "")
                if "dark" in val or "black" in val:
                    return True
                if "light" in val and key == "color-scheme":
                    return False
    except Exception:
        pass

    return False


def _build_symbolic_svg(is_dark: bool) -> str:
    fallback_color = "#eff0f1" if is_dark else "#232629"
    return f"""<?xml version="1.0" encoding="UTF-8" standalone="no"?>
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">
  <style id="current-color-scheme" type="text/css">
    .ColorScheme-Text {{ color: {fallback_color}; }}
  </style>
  <g transform="translate(304.3027,-10.441391)">
    <g transform="matrix(1.389059,0,0,1.389059,18.792596,-103.66142)" class="ColorScheme-Text" fill="currentColor">
      <g transform="matrix(0.39560609,0,0,0.39560609,-238.19362,456.33231)">
        <path class="ColorScheme-Text" fill="currentColor" d="M 80,-120 Q 63,-120 51.5,-131.5 40,-143 40,-160 40,-177 51.5,-188.5 63,-200 80,-200 h 800 q 17,0 28.5,11.5 11.5,11.5 11.5,28.5 0,17 -11.5,28.5 Q 897,-120 880,-120 Z m 80,-120 q -33,0 -56.5,-23.5 Q 80,-287 80,-320 v -440 q 0,-33 23.5,-56.5 Q 127,-840 160,-840 h 640 q 33,0 56.5,23.5 23.5,23.5 23.5,56.5 v 440 q 0,33 -23.5,56.5 Q 833,-240 800,-240 Z m 0,-80 H 800 V -760 H 160 Z m 0,0 v -440 z"/>
      </g>
      <g transform="matrix(-0.23888889,0,0,0.23888889,67.65985,357.10806)">
        <path class="ColorScheme-Text" fill="currentColor" d="m 590.69767,-136.74419 c -11.33333,0 -20.83333,-4 -28.5,-12 -7.66667,-8 -10.83333,-17.66667 -9.5,-29 10,-106 52.83333,-196.66667 128.5,-272 75.66667,-75.33333 166.83333,-117.33333 273.5,-126 10,-1.33333 18.5,2 25.5,10 7,8 10.5,17.66667 10.5,29 0,10.66667 -3.16667,20 -9.5,28 -6.33333,8 -14.83333,12.66667 -25.5,14 -85.33333,8.66667 -158.16667,42.83333 -218.5,102.5 -60.33333,59.66667 -95.16667,131.83333 -104.5,216.5 -1.33333,11.33333 -5.83333,20.66667 -13.5,28 -7.66667,7.33333 -17.16667,11 -28.5,11 z m 160,0 c -11.33333,0 -20.66667,-3.66667 -28,-11 -7.33333,-7.33333 -10.33333,-16.33333 -9,-27 8.66667,-62.66667 35.33333,-116.33333 80,-161 44.66667,-44.66667 98.33333,-71 161,-79 10,-1.33333 18.5,1.83333 25.5,9.5 7,7.66667 10.5,17.16667 10.5,28.5 0,10.66667 -2.83333,20.16667 -8.5,28.5 -5.66667,8.33333 -13.5,13.16667 -23.5,14.5 -42,7.33333 -78.16667,25.66667 -108.5,55 -30.33333,29.33333 -49.16667,65 -56.5,107 -2,10.66667 -7,19.16667 -15,25.5 -8,6.33333 -17.33333,9.5 -28,9.5 z m 240,-50 c 0,14 -4.83333,25.83333 -14.5,35.5 -9.66667,9.66667 -21.5,14.5 -35.5,14.5 -14,0 -25.83333,-4.83333 -35.5,-14.5 -9.66667,-9.66667 -14.5,-21.5 -14.5,-35.5 0,-14 4.83333,-25.83333 14.5,-35.5 9.66667,-9.66667 21.5,-14.5 35.5,-14.5 14,0 25.83333,4.83333 35.5,14.5 9.66667,9.66667 14.5,21.5 14.5,35.5 z"/>
      </g>
    </g>
  </g>
</svg>
"""


def _resolve_cli_command() -> Tuple[str, bool]:
    """
    Resolve the executable and whether '-m pclink' is required to invoke the CLI.
    Returns (executable_path, needs_module_flag).
    """
    if getattr(sys, "frozen", False):
        return sys.executable, False

    if sys.platform == "win32":
        pythonw = Path(sys.executable).parent / "pythonw.exe"
        if pythonw.exists():
            return str(pythonw), True
        return sys.executable, True

    pclink_bin = shutil.which("pclink")
    if pclink_bin:
        return pclink_bin, False

    return sys.executable, True


def _install_linux_symbolic_icon() -> str:
    """Install a theme-adaptive monochrome SVG icon with no background."""
    icon_name = "pclink-symbolic"
    icon_dir = (
        Path.home() / ".local" / "share" / "icons" / "hicolor" / "scalable" / "actions"
    )
    icon_dir.mkdir(parents=True, exist_ok=True)
    icon_file = icon_dir / f"{icon_name}.svg"
    svg_content = _build_symbolic_svg(_is_linux_dark_theme())

    if not icon_file.exists() or icon_file.read_text(encoding="utf-8") != svg_content:
        icon_file.write_text(svg_content, encoding="utf-8")
    os.chmod(icon_file, 0o644)
    return icon_name


def _install_kde_servicemenu(exec_cmd: str, icon: str) -> None:
    servicemenus_dir = Path.home() / ".local" / "share" / "kio" / "servicemenus"
    servicemenus_dir.mkdir(parents=True, exist_ok=True)
    desktop_file = servicemenus_dir / "pclink_send.desktop"

    content = f"""[Desktop Entry]
Type=Service
X-KDE-ServiceTypes=KonqPopupMenu/Plugin
MimeType=all/allfiles;
Actions=sendToPhone;

[Desktop Action sendToPhone]
Name=Send to Phone (PCLink)
Icon={icon}
Exec={exec_cmd} send %F
"""
    if not desktop_file.exists() or desktop_file.read_text(encoding="utf-8") != content:
        desktop_file.write_text(content, encoding="utf-8")
    os.chmod(desktop_file, 0o755)


def _install_nautilus_script(exe: str, needs_module: bool) -> None:
    scripts_dir = Path.home() / ".local" / "share" / "nautilus" / "scripts"
    scripts_dir.mkdir(parents=True, exist_ok=True)
    script_file = scripts_dir / "Send to Phone (PCLink)"

    cmd_prefix = f'"{exe}" -m pclink' if needs_module else f'"{exe}"'
    content = f"""#!/usr/bin/env bash
if [ "$#" -gt 0 ]; then
    exec {cmd_prefix} send "$@"
elif [ -n "$NAUTILUS_SCRIPT_SELECTED_FILE_PATHS" ]; then
    args=()
    while IFS= read -r line; do
        [ -n "$line" ] && args+=("$line")
    done <<< "$NAUTILUS_SCRIPT_SELECTED_FILE_PATHS"
    [ "${{#args[@]}}" -gt 0 ] && exec {cmd_prefix} send "${{args[@]}}"
fi
"""
    if not script_file.exists() or script_file.read_text(encoding="utf-8") != content:
        script_file.write_text(content, encoding="utf-8")
    os.chmod(script_file, 0o755)


def _get_windows_theme_icon() -> Path:
    is_dark = False
    try:
        import winreg

        key = winreg.OpenKey(
            winreg.HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        )
        value, _ = winreg.QueryValueEx(key, "AppsUseLightTheme")
        winreg.CloseKey(key)
        is_dark = value == 0
    except Exception:
        pass

    candidate = resource_path(
        f"src/pclink/assets/{'pclink_dark.ico' if is_dark else 'pclink_light.ico'}"
    )
    if candidate.exists():
        return candidate
    return resource_path("src/pclink/assets/icon.ico")


def _install_windows_sendto(exe: str, needs_module: bool) -> None:
    appdata = os.environ.get("APPDATA")
    if not appdata:
        return

    sendto_dir = Path(appdata) / "Microsoft" / "Windows" / "SendTo"
    sendto_dir.mkdir(parents=True, exist_ok=True)
    shortcut_path = sendto_dir / "Send to Phone (PCLink).lnk"

    import win32com.client

    shell = win32com.client.Dispatch("WScript.Shell")
    shortcut = shell.CreateShortCut(str(shortcut_path))
    shortcut.Targetpath = exe
    shortcut.Arguments = "-m pclink send" if needs_module else "send"
    shortcut.Description = "Send selected files to your connected phone via PCLink"
    shortcut.WindowStyle = 7  # Minimized

    icon_path = _get_windows_theme_icon()
    if icon_path.exists():
        shortcut.IconLocation = str(icon_path)

    shortcut.save()


def install_context_menus() -> bool:
    """Install or refresh OS right-click 'Send to Phone' context menu entries."""
    try:
        exe, needs_module = _resolve_cli_command()

        if sys.platform.startswith("linux"):
            icon = _install_linux_symbolic_icon()
            exec_cmd = f'"{exe}" -m pclink' if needs_module else f'"{exe}"'
            _install_kde_servicemenu(exec_cmd, icon)
            _install_nautilus_script(exe, needs_module)
            log.debug("Installed/refreshed Linux context menu entries.")
            return True

        if sys.platform == "win32":
            _install_windows_sendto(exe, needs_module)
            log.debug("Installed/refreshed Windows SendTo shortcut.")
            return True

        return False
    except Exception as e:
        log.warning(f"Failed to install context menus: {e}")
        return False
