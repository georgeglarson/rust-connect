"""Rust Connect in the file manager: "Send to <device>" for files.

One file for Nautilus, Nemo and Caja, whose extensions differ in name only.
"""

import gettext
import os
import shutil
import subprocess
import time
from importlib import import_module

from gi.repository import GObject

MANAGER = next(
    (name for name in ("Nemo", "Caja") if name.lower() + "-python" in __file__), "Nautilus"
)
Manager = import_module("gi.repository." + MANAGER)

# Next to the other data this was installed with.
SHARE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..")
_ = gettext.translation("rust-connect", os.path.join(SHARE, "locale"), fallback=True).gettext

PROGRAM = shutil.which("rust-connect") or os.path.expanduser("~/.local/bin/rust-connect")


class RustConnectSend(GObject.GObject, Manager.MenuProvider):
    # The menu is asked for at every change of the selection.
    KEEP_SECONDS = 3
    # Each time the file manager waits for a daemon that does not answer.
    AGAIN_SECONDS = 60

    def __init__(self):
        super().__init__()
        self.known = []
        self.ask_at = 0

    def devices(self):
        """The devices that are there, each an id and a name."""
        if time.monotonic() >= self.ask_at:
            keep = self.KEEP_SECONDS
            command = [PROGRAM, "devices", "--available", "--ids", "--names"]
            try:
                # A daemon that hangs must not hang the file manager.
                answer = subprocess.run(
                    command, capture_output=True, text=True, timeout=1, check=True
                )
                lines = answer.stdout.splitlines()
                self.known = [tuple(line.split(" ", 1)) for line in lines if " " in line]
            except subprocess.TimeoutExpired:
                self.known = []
                keep = self.AGAIN_SECONDS
            except (OSError, ValueError, subprocess.SubprocessError):
                self.known = []
            self.ask_at = time.monotonic() + keep
        return self.known

    def item(self, name, label):
        return Manager.MenuItem(name="RustConnectSend::" + name, label=label)

    def send(self, _item, device, uris):
        subprocess.Popen(
            [PROGRAM, "open", "--device", device, "--", *uris],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            start_new_session=True,
        )

    def get_file_items(self, *args):
        # Nautilus 4 has no window before the files.
        files = args[-1]
        if not files or any(f.get_uri_scheme() != "file" or f.is_directory() for f in files):
            return []
        uris = [f.get_uri() for f in files]
        devices = self.devices()
        if not devices:
            return []
        if len(devices) == 1:
            device, name = devices[0]
            item = self.item("one", _("Send to {device}").format(device=name))
            item.connect("activate", self.send, device, uris)
            return [item]
        parent = self.item("all", _("Send to device"))
        menu = Manager.Menu()
        parent.set_submenu(menu)
        for device, name in devices:
            item = self.item(device, name)
            item.connect("activate", self.send, device, uris)
            menu.append_item(item)
        return [parent]

    def get_background_items(self, *_args):
        return []
