"""The test supplies an empty home. Only the private Tracker can see its files."""

import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time

HANG_GUARD = 75
root = Path(os.environ["TSESSION_DIR"])
home = root / "home"
runtime = root / "run"
desk = root / "desks/t"
tracker = Path(sys.argv[1])
tool = Path(__file__).resolve().parents[3] / "tools/dev/tsession"
trash = home / ".local/share/Trash"
files = trash / "files"
assert root == Path(os.environ["TMPDIR"]) and home == Path.home()
home.mkdir()


def session(action, *args):
    subprocess.run([sys.executable, "-I", tool, action, "t", *map(str, args)],
                   check=True, timeout=HANG_GUARD)


def start():
    session("start", "1280x800", "--scale", 1, "--owner", os.getpid(), "--home", home)
    info = json.loads((desk / "env.json").read_text())
    assert Path(info["HOME"]) == home
    assert Path(info["XDG_DATA_HOME"]) == trash.parent
    assert Path(info["XDG_RUNTIME_DIR"]) == runtime
    assert Path(info["OLO_SOCKET"]).resolve().parent == runtime
    assert (runtime / info["WAYLAND_DISPLAY"]).resolve().parent == runtime
    assert info["DBUS_SESSION_BUS_ADDRESS"] == f"unix:path={desk}/bus"
    return dict(os.environ, **{k: v for k, v in info.items() if isinstance(v, str)})


def wait(what, read):
    deadline = time.monotonic() + HANG_GUARD
    while time.monotonic() < deadline:
        if result := read():
            return result
        time.sleep(0.02)
    raise AssertionError(f"waiting for {what}")


def run(*args, refused=False):
    result = subprocess.run([tracker, *args], env=env, timeout=HANG_GUARD, capture_output=True)
    assert (result.returncode > 0 if refused else result.returncode == 0), (args, result.stderr)


def request(path, **msg):
    assert path.resolve().parent == runtime
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(HANG_GUARD)
        stream.connect(str(path))
        stream.sendall(json.dumps(msg).encode() + b"\n")
        return json.loads(stream.makefile().readline())


def server(**msg):
    return request(Path(env["OLO_SOCKET"]), **msg)


def window(title):
    return next((w for w in server(type="list_windows")["windows"]
                 if w["title"] == title and w.get("content") and not w.get("settling")), None)


def menu(w, **msg):
    return request(runtime / f"olo-menus-{w['pid']}.sock", **msg)


def answer(title, choice):
    w = wait(title, lambda: window(title))
    if choice == "close":
        server(type="close", id=w["id"])
    elif choice == "Escape":
        session("key", 1)
    else:
        def button():
            return next((n for t in menu(w, tree=True) if t["active"] for n in t["nodes"]
                         if n["role"] == "Button" and n.get("name") == choice), None)
        b = wait(choice, button)
        session("click", *(w["content"][k] + b[k] + b[size] / 2 for k, size in (("x", "width"), ("y", "height"))))
    wait(f"{title} to close", lambda: not window(title))


def undo(w):
    surface = w["surface"]
    wait("Undo Move to Trash", lambda: any(e["command"] == "undo" and e["enabled"] and e["label"].startswith("Undo Move to Trash")
                                          for e in menu(w, menus_in=surface)["entries"]))
    assert menu(w, invoke_in={"surface": surface, "command": "undo"})["ok"]


def moves():
    folder = home / "Pictures"
    folder.mkdir()
    first, second, link = home / "notes", folder / "notes", home / "link"
    first.write_bytes(b"one\x00")
    second.write_bytes(b"two\xff")
    link.symlink_to("Pictures/notes")
    inode = link.lstat().st_ino
    run("--trash", first, second, link)
    wait("three files", lambda: files.is_dir() and len(list(files.iterdir())) == 3)
    assert not first.exists() and not second.exists() and not link.is_symlink()
    assert (files / "link").lstat().st_ino == inode
    assert {p.read_bytes() for p in files.iterdir() if not p.is_symlink()} == {b"one\x00", b"two\xff"}

    run(folder)
    w = wait("folder window", lambda: window("Pictures"))
    item = folder / "sam"
    item.write_bytes(b"three")
    run("--trash", item)
    wait("fourth file", lambda: (files / "sam").exists())
    undo(w)
    wait("second call undone", item.exists)
    assert item.read_bytes() == b"three" and len(list(files.iterdir())) == 3
    undo(w)
    wait("first call undone", lambda: first.exists() and second.exists() and link.is_symlink())
    assert first.read_bytes() == b"one\x00" and second.read_bytes() == b"two\xff"
    assert link.lstat().st_ino == inode and link.readlink() == Path("Pictures/notes")

    for args in [(), ("relative",), (b"/bad\xff",), (folder / "../notes",), ("--empty-trash",), (first, "--find")]:
        run("--trash", *args, refused=True)
    run("--find", "--trash", first, refused=True)
    run("--trash=", first, refused=True)
    run("--empty-trash", first, refused=True)
    alias = home / "alias"
    alias.symlink_to(files)
    kept = files / "kept"
    kept.write_bytes(b"kept")
    for paths in [(trash,), (home,), (trash.parent,), (kept,), (alias / "kept",), (folder, second), (first,)]:
        run("--trash", first, *paths)
        answer("Tracker", "OK")
        assert first.read_bytes() == b"one\x00" and second.read_bytes() == b"two\xff"
        assert kept.read_bytes() == b"kept"


def empty():
    for choice in ["Cancel", "Escape", "close", "Empty Trash"]:
        run("--empty-trash")
        wait("Trash window", lambda: window("Trash"))
        wait("question", lambda: window("Empty Trash"))
        assert (files / "kept").read_bytes() == b"kept"
        answer("Empty Trash", choice)
    wait("explicit removal", lambda: files.exists() and not list(files.iterdir()))


for check in (moves, empty):
    try:
        env = start()
        check()
    finally:
        session("stop")
