# src/pclink/core/system_tray.py
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2025 AZHAR ZOUHIR / BYTEDz

import logging
import os
import sys
import threading

from .notifier import get_system_notifier
from .utils import resource_path

TRAY_AVAILABLE = False
IMPORT_ERROR = ""
try:
    import pystray

    TRAY_AVAILABLE = True
except (ImportError, Exception) as e:
    IMPORT_ERROR = str(e)

LINUX_NATIVE_TRAY_AVAILABLE = False
LINUX_TRAY_ERROR = ""
AppIndicator3 = None

try:
    if sys.platform.startswith("linux"):
        has_display = os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY")
        if has_display:
            import gi

            gi.require_version("Gtk", "3.0")
            from gi.repository import GLib, Gtk

            try:
                gi.require_version("AppIndicator3", "0.1")
                from gi.repository import AppIndicator3 as _AppIndicator

                AppIndicator3 = _AppIndicator
                LINUX_NATIVE_TRAY_AVAILABLE = True
            except (ImportError, ValueError):
                try:
                    gi.require_version("AyatanaAppIndicator3", "0.1")
                    from gi.repository import AyatanaAppIndicator3 as _AppIndicator

                    AppIndicator3 = _AppIndicator
                    LINUX_NATIVE_TRAY_AVAILABLE = True
                except (ImportError, ValueError) as e:
                    LINUX_TRAY_ERROR = f"{e} - Try: sudo dnf install libayatana-appindicator-gtk3 (Fedora) or sudo apt install gir1.2-ayatanaappindicator3-0.1 (Debian/Ubuntu)"
        else:
            LINUX_TRAY_ERROR = "No display detected (DISPLAY or WAYLAND_DISPLAY not set). Headless mode."
except (ImportError, ValueError, Exception) as e:
    LINUX_TRAY_ERROR = f"{e} - Try: sudo dnf install python3-gobject gtk3 (Fedora) or sudo apt install python3-gi gir1.2-gtk-3.0 (Ubuntu)"

log = logging.getLogger(__name__)


class SystemTrayManager:
    """Handles the creation and management of the system tray icon."""

    def __init__(self, controller=None):
        self.controller = controller
        if self.controller:
            self.controller.tray_manager = self
        self.icon = None
        self.indicator = None
        self.notifier = get_system_notifier()
        self.running = False
        self.use_linux_native = False

        self.gtk_item_start = None
        self.gtk_item_stop = None
        self.gtk_item_transfer = None
        self._transfer_badge_active = False

        self._check_linux_tray_support()

        if sys.platform.startswith("linux") and LINUX_NATIVE_TRAY_AVAILABLE:
            log.info("Using native Linux AppIndicator for system tray.")
            self.use_linux_native = True
            self.create_linux_indicator()
        elif TRAY_AVAILABLE:
            log.warning(f"Native Linux AppIndicator not available: {LINUX_TRAY_ERROR}")
            log.info("Falling back to pystray for system tray.")
            self.use_linux_native = False
            self.create_pystray_icon()
        else:
            log.warning("No system tray support available (pystray or AppIndicator).")

    def _check_linux_tray_support(self):
        if not sys.platform.startswith("linux"):
            return
        if LINUX_NATIVE_TRAY_AVAILABLE:
            log.info("Native Linux AppIndicator support is available.")
        else:
            log.warning(
                f"Native Linux AppIndicator support not found: {LINUX_TRAY_ERROR}"
            )

    def _get_tray_icon_path(self):
        is_dark_theme = self._is_system_dark_theme()
        if sys.platform == "win32":
            icon_name = "pclink_dark.ico" if is_dark_theme else "pclink_light.ico"
            fallback_name = "icon.ico"
        else:
            icon_name = "pclink_dark.png" if is_dark_theme else "pclink_light.png"
            fallback_name = "icon.png"

        icon_file = resource_path(f"src/pclink/assets/{icon_name}")
        if not icon_file.exists():
            icon_file = resource_path(f"src/pclink/assets/{fallback_name}")
        return icon_file

    def _is_system_dark_theme(self):
        """Detect if the system is using a dark theme."""
        try:
            if sys.platform == "win32":
                import winreg

                try:
                    key = winreg.OpenKey(
                        winreg.HKEY_CURRENT_USER,
                        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
                    )
                    value, _ = winreg.QueryValueEx(key, "SystemUsesLightTheme")
                    winreg.CloseKey(key)
                    return value == 0
                except (FileNotFoundError, OSError):
                    return False
            elif sys.platform.startswith("linux"):
                import subprocess

                def check_gsettings(schema, key):
                    try:
                        res = subprocess.run(
                            ["gsettings", "get", schema, key],
                            capture_output=True,
                            text=True,
                            timeout=1,
                        )
                        if res.returncode == 0:
                            return res.stdout.strip().lower().replace("'", "")
                    except Exception:
                        pass
                    return None

                val = check_gsettings("org.gnome.desktop.interface", "color-scheme")
                if val and "dark" in val:
                    return True

                val = check_gsettings("org.cinnamon.desktop.interface", "gtk-theme")
                if val and ("dark" in val or "black" in val):
                    return True

                val = check_gsettings("org.mate.interface", "gtk-theme")
                if val and ("dark" in val or "black" in val):
                    return True

                val = check_gsettings("org.gnome.desktop.interface", "gtk-theme")
                if val and ("dark" in val or "black" in val):
                    return True

                return True
        except Exception:
            pass

        if sys.platform.startswith("linux"):
            return True
        return False

    def create_pystray_icon(self):
        """Creates the tray icon using the pystray library."""
        if not TRAY_AVAILABLE:
            return
        try:
            from PIL import Image

            image = Image.open(self._get_tray_icon_path())

            menu_items = (
                pystray.MenuItem("Open Web UI", self.open_web_ui, default=True),
                pystray.MenuItem("Mobile API Status", self.show_server_status),
                pystray.Menu.SEPARATOR,
                pystray.MenuItem(
                    "Enable Mobile API",
                    self.start_server,
                    enabled=self.is_server_stopped,
                ),
                pystray.MenuItem(
                    "Disable Mobile API",
                    self.stop_server,
                    enabled=self.is_server_running,
                ),
                pystray.Menu.SEPARATOR,
                pystray.MenuItem("Restart PCLink", self.restart_server),
                pystray.MenuItem("Exit PCLink", self.quit_application),
            )

            menu = pystray.Menu(*menu_items)
            self.icon = pystray.Icon("PCLink", image, "PCLink Server", menu)
        except Exception as e:
            log.error(f"Failed to create pystray icon: {e}", exc_info=True)

    def create_linux_indicator(self):
        """Creates the tray icon using the native AppIndicator3 library."""
        try:
            Gtk.init_check()
            self.indicator = AppIndicator3.Indicator.new(
                "pclink-server",
                "network-server",
                AppIndicator3.IndicatorCategory.APPLICATION_STATUS,
            )
            self.indicator.set_status(AppIndicator3.IndicatorStatus.ACTIVE)
            self.indicator.set_title("PCLink")

            icon_path = str(self._get_tray_icon_path().absolute())
            self.indicator.set_icon_full(icon_path, "PCLink")

            menu = Gtk.Menu()
            self.gtk_item_transfer = Gtk.MenuItem(label="")
            self.gtk_item_transfer.set_sensitive(False)
            self.gtk_item_transfer.set_no_show_all(True)
            menu.append(self.gtk_item_transfer)

            item_webui = Gtk.MenuItem(label="Open Web UI")
            item_webui.connect("activate", self._linux_open_web_ui)
            menu.append(item_webui)

            item_status = Gtk.MenuItem(label="Mobile API Status")
            item_status.connect("activate", self._linux_show_status)
            menu.append(item_status)

            menu.append(Gtk.SeparatorMenuItem())

            self.gtk_item_start = Gtk.MenuItem(label="Enable Mobile API")
            self.gtk_item_start.connect("activate", self._linux_start_server)
            menu.append(self.gtk_item_start)

            self.gtk_item_stop = Gtk.MenuItem(label="Disable Mobile API")
            self.gtk_item_stop.connect("activate", self._linux_stop_server)
            menu.append(self.gtk_item_stop)

            menu.append(Gtk.SeparatorMenuItem())
            item_restart = Gtk.MenuItem(label="Restart PCLink")
            item_restart.connect("activate", self._linux_restart_server)
            menu.append(item_restart)

            item_exit = Gtk.MenuItem(label="Exit PCLink")
            item_exit.connect("activate", self._linux_quit)
            menu.append(item_exit)

            menu.show_all()
            self.indicator.set_menu(menu)
            self._update_linux_menu_sensitivity()
        except Exception as e:
            log.error(f"Failed to create Linux AppIndicator: {e}", exc_info=True)

    def notify_server_crashed(self, error_message: str):
        """Notifies the user via desktop notification and triggers menu update on crash."""
        title = "PCLink Server Crash Detected"
        msg = f"Startup failed: {error_message[:100]}. Click Open Web UI for recovery."
        self.show_notification(title, msg)
        self._update_menu()

    def show(self):
        """Displays the tray icon and starts its event loop in a background thread."""
        if self.use_linux_native and self.indicator:
            self.running = True
            threading.Thread(target=Gtk.main, daemon=True).start()
        elif self.icon:
            self.running = True
            threading.Thread(target=self.icon.run, daemon=True).start()
        else:
            log.warning("System tray not available.")

    def hide(self):
        """Hides the tray icon and stops its event loop."""
        if not self.running:
            return
        try:
            if self.use_linux_native:
                GLib.idle_add(Gtk.main_quit)
            elif self.icon:
                self.icon.stop()
            self.running = False
        except Exception as e:
            log.error(f"Error hiding tray icon: {e}")

    def show_notification(self, title, message):
        if self.notifier and self.notifier.is_available():
            if self.notifier.show(title, message):
                return

        if (
            self.icon
            and self.running
            and getattr(pystray.Icon, "HAS_NOTIFICATION", False)
        ):
            self.icon.notify(message, title)
            return

        log.info(f"NOTIFICATION: {title} - {message}")

    def show_pairing_notification(self, device_name: str, web_ui_url: str):
        title = "PCLink — Pairing Request"
        message = f"{device_name} wants to pair. Click to open Web UI and approve."

        if self.notifier and self.notifier.is_available():
            if self.notifier.show_actionable(title, message, web_ui_url):
                return

        if (
            self.icon
            and self.running
            and getattr(pystray.Icon, "HAS_NOTIFICATION", False)
        ):
            self.icon.notify(message, title)
            return

        log.info(f"PAIRING_NOTIFICATION: {title} — {message}")

    def is_server_running(self, item=None):
        return self.controller and self.controller.mobile_api_enabled

    def is_server_stopped(self, item=None):
        return not self.is_server_running()

    def open_web_ui(self, icon=None, item=None):
        if self.controller:
            self.controller.open_web_ui()

    def show_server_status(self, icon=None, item=None):
        if self.controller and getattr(self.controller, "main_server_crashed", False):
            status = "Crashed (In Recovery Mode)"
        else:
            status = "Enabled" if self.is_server_running() else "Disabled"
        self.show_notification("PCLink Status", f"Mobile API is {status}")

    def start_server(self, icon=None, item=None):
        if self.controller:
            self.controller.start_mobile_api()
            threading.Timer(0.5, self._update_menu).start()

    def stop_server(self, icon=None, item=None):
        if self.controller:
            self.controller.stop_mobile_api()
            threading.Timer(0.5, self._update_menu).start()

    def restart_server(self, icon=None, item=None):
        if self.controller:
            self.controller.restart()

    def _update_menu(self):
        if self.use_linux_native:
            GLib.idle_add(self._update_linux_menu_sensitivity)
        elif self.icon and self.running:
            self.icon.update_menu()

    def quit_application(self, icon=None, item=None):
        self.hide()
        if self.controller:
            self.controller.shutdown()

    def _update_linux_menu_sensitivity(self):
        if not self.use_linux_native:
            return
        is_running = self.is_server_running()
        if self.gtk_item_start:
            self.gtk_item_start.set_sensitive(not is_running)
        if self.gtk_item_stop:
            self.gtk_item_stop.set_sensitive(is_running)

    def _linux_open_web_ui(self, widget):
        self.open_web_ui()

    def _linux_show_status(self, widget):
        self.show_server_status()

    def _linux_start_server(self, widget):
        self.start_server()

    def _linux_stop_server(self, widget):
        self.stop_server()

    def _linux_restart_server(self, widget):
        self.restart_server()

    def _linux_quit(self, widget):
        self.quit_application()

    def _render_transfer_badge_icon(self):
        """Render the tray icon with a crisp corner activity badge."""
        from PIL import Image, ImageDraw

        base = Image.open(self._get_tray_icon_path()).convert("RGBA")
        w, h = base.size
        draw = ImageDraw.Draw(base)

        radius = max(4, w // 6)
        cx = w - radius - max(1, w // 24)
        cy = h - radius - max(1, h // 24)
        border = max(2, w // 32)

        # Outer dark ring for contrast on any theme
        draw.ellipse(
            [
                cx - radius - border,
                cy - radius - border,
                cx + radius + border,
                cy + radius + border,
            ],
            fill=(15, 23, 42, 240),
        )
        # Inner cyan activity dot
        draw.ellipse(
            [cx - radius, cy - radius, cx + radius, cy + radius],
            fill=(0, 215, 255, 255),
        )
        return base

    def update_transfer_progress(self, active: bool, text: str = "", percent: int = 0):
        """Update the tray icon badge, label, and tooltip to show live transfer progress."""
        if self.use_linux_native and self.indicator:

            def _apply():
                if active:
                    self.indicator.set_label(f" {percent}%", " 100%")
                    if self.gtk_item_transfer:
                        self.gtk_item_transfer.set_label(text)
                        self.gtk_item_transfer.show()
                    if not self._transfer_badge_active:
                        self._transfer_badge_active = True
                        try:
                            from . import constants

                            badge_path = (
                                constants.APP_DATA_PATH / ".tray_transfer_badge.png"
                            )
                            self._render_transfer_badge_icon().save(badge_path)
                            self.indicator.set_icon_full(
                                str(badge_path.absolute()), "PCLink"
                            )
                        except Exception as e:
                            log.debug(f"Failed to render tray badge: {e}")
                else:
                    self.indicator.set_label("", "")
                    if self.gtk_item_transfer:
                        self.gtk_item_transfer.hide()
                    if self._transfer_badge_active:
                        self._transfer_badge_active = False
                        try:
                            icon_path = str(self._get_tray_icon_path().absolute())
                            self.indicator.set_icon_full(icon_path, "PCLink")
                        except Exception:
                            pass
                return False

            GLib.idle_add(_apply)
        elif self.icon:
            self.icon.title = f"PCLink — {text}" if active else "PCLink Server"
            try:
                if active and not self._transfer_badge_active:
                    self._transfer_badge_active = True
                    self.icon.icon = self._render_transfer_badge_icon()
                elif not active and self._transfer_badge_active:
                    self._transfer_badge_active = False
                    from PIL import Image

                    self.icon.icon = Image.open(self._get_tray_icon_path())
            except Exception as e:
                log.debug(f"Failed to update pystray badge: {e}")

    def is_tray_available(self):
        return (self.use_linux_native and self.indicator is not None) or (
            not self.use_linux_native and self.icon is not None
        )
