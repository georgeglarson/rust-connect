"""Run by desktop_entries.rs: the menu of one file manager, given its name and
the directory the extension was installed to."""

import os
import sys
import tempfile
import time
import types

manager, directory = sys.argv[1:]


class MenuItem:
    def __init__(self, name, label):
        self.name, self.label, self.menu = name, label, None

    def connect(self, _signal, call, *args):
        self.press = lambda: call(self, *args)

    def set_submenu(self, menu):
        self.menu = menu


class Menu:
    def __init__(self):
        self.items = []

    def append_item(self, item):
        self.items.append(item)


class File:
    def __init__(self, uri, directory=False):
        self.uri, self.directory = uri, directory

    def get_uri(self):
        return self.uri

    def get_uri_scheme(self):
        return self.uri.split(":")[0]

    def is_directory(self):
        return self.directory


repository = types.ModuleType("gi.repository")
repository.GObject = types.SimpleNamespace(GObject=type("GObject", (), {}))
kinds = types.ModuleType("gi.repository." + manager)
kinds.MenuProvider = type("MenuProvider", (), {})
kinds.MenuItem, kinds.Menu = MenuItem, Menu
sys.modules.update({"gi": types.ModuleType("gi"), "gi.repository": repository, kinds.__name__: kinds})

with tempfile.TemporaryDirectory() as bin:
    program = os.path.join(bin, "rust-connect")
    asked, there = os.path.join(bin, "asked"), os.path.join(bin, "there")
    with open(program, "w") as f:
        f.write(f'#!/bin/sh\necho "$@" >> {asked}\n[ "$1" = open ] || cat {there}\n')
    os.chmod(program, 0o755)
    os.environ["PATH"] = bin + os.pathsep + os.environ["PATH"]
    sys.path.insert(0, directory)
    import rust_connect_send as extension

    def devices(text):
        with open(there, "w") as f:
            f.write(text)
        menu = extension.RustConnectSend()
        return lambda *files: menu.get_file_items(*files)

    file = File("file:///tmp/a%20b")
    one = devices("a1 My phone\n")
    (item,) = one([file])
    assert item.label == "Send to My phone"
    assert one("a window", [file])[0].label == item.label, "as older versions ask"
    assert open(asked).read() == "devices --available --ids --names\n", "not asked each time"
    for no in ([], [file, File("file:///tmp", True)], [File("sftp://host/a")]):
        assert one(no) == []

    item.press()
    sent = "open --device a1 -- file:///tmp/a%20b\n"
    while sent not in open(asked).read():
        time.sleep(0.01)

    (parent,) = devices("a1 My phone\nb2 Desk\n")([file])
    assert [(i.name, i.label) for i in parent.menu.items] == [
        ("RustConnectSend::a1", "My phone"),
        ("RustConnectSend::b2", "Desk"),
    ]
    assert devices("")([file]) == []
    extension.PROGRAM = "/no/such/program"
    assert devices("a1 My phone\n")([file]) == []
