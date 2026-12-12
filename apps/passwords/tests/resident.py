"""Run by resident.rs with an empty home and no inherited display, bus or agent."""

import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time

HANG_GUARD = 75
root = Path(os.environ["TSESSION_DIR"])
desk = root / "desks/p"
home = Path.home()
runtime = root / "run"
keychain = runtime / "keychain"
binary = Path(sys.argv[1])
tool = Path(__file__).resolve().parents[3] / "tools/dev/tsession"


def session(action, *args):
    subprocess.run([sys.executable, "-I", tool, action, "p", *map(str, args)],
                   check=True, timeout=HANG_GUARD, stdout=subprocess.DEVNULL)


def wait_for(what, read):
    until = time.monotonic() + HANG_GUARD
    while time.monotonic() < until:
        if result := read():
            return result
        assert app.poll() is None, f"Passwords exited while waiting for {what}"
        time.sleep(0.02)
    raise AssertionError(f"waiting for {what}")


def request(path, **msg):
    assert path.resolve().is_relative_to(root)
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(HANG_GUARD)
        stream.connect(str(path))
        stream.sendall(json.dumps(msg).encode() + b"\n")
        return json.loads(stream.makefile().readline())


def windows():
    return [w for w in request(server, type="list_windows")["windows"] if w.get("pid") == app.pid]


def front(title):
    return wait_for(title or "active window", lambda: next((
        w for w in windows() if (not title or w["title"] == title)
        and w["focused"] and not w.get("settling") and w.get("content")
    ), None))


def menu(**msg):
    return request(runtime / f"olo-menus-{app.pid}.sock", **msg)


def invoke(command):
    assert menu(invoke=command)["ok"], command


def node(name):
    return next((n for t in menu(tree=True) if t["active"] for n in t["nodes"] if n.get("name") == name), None)


def click(window, name):
    n = wait_for(name, lambda: node(name))
    c = window["content"]
    session("click", c["x"] + n["x"] + n["width"] / 2, c["y"] + n["y"] + n["height"] / 2)


def start(*args):
    # No client output or widget contents go into the test log.
    child = subprocess.Popen([binary, *args], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    children.append(child)
    return child


def reopen():
    assert start().wait(timeout=HANG_GUARD) == 0
    return front("Passwords")


def agent_enabled(on):
    settings = request(server, type="get_settings")["settings"]
    settings["security"]["passwords"]["ssh_agent"] = on
    assert request(server, type="set_settings", settings=settings)["type"] == "ok"


def identities():
    # Ask only our own empty agent for its list of public keys.
    assert agent.resolve() == agent and agent.parent == runtime and agent.is_socket()
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(HANG_GUARD)
        stream.connect(str(agent))
        stream.sendall(b"\x00\x00\x00\x01\x0b")
        assert stream.makefile("rb").read(9) == b"\x00\x00\x00\x05\x0c\x00\x00\x00\x00"


def closed():
    wait_for("all windows to close", lambda: not windows())
    assert app.poll() is None
    assert all(path.stat().st_ino == inode for path, inode in sockets.items())


def exercise():
    global app, sockets
    app = start("--agent")
    wait_for("agent and keychain", lambda: agent.is_socket() and keychain.is_socket())
    sockets = {path: path.stat().st_ino for path in (agent, keychain)}
    main = reopen()
    click(main, "Keep Only on This Computer")
    wait_for("local store", lambda: (desk / "config/olo/passwords.vault").is_file())
    identities()
    request(server, type="close", id=main["id"])
    closed()
    identities()
    reopen()
    invoke("quit")
    closed()
    reopen()
    invoke("new:Login")
    wait_for("editor", lambda: node("Title"))
    session("type", "dana")
    invoke("new-vault")
    front("New Vault")
    session("key", 125, 16)  # Quit in a dialog
    wait_for("discard prompt", lambda: node("Keep Editing"))
    click(front(None), "Keep Editing")
    front("New Vault")
    session("key", 125, 17)  # Close only this dialog
    front("Passwords")
    assert wait_for("editor", lambda: node("Title"))["value"] == "dana"
    invoke("quit")
    wait_for("discard prompt", lambda: node("Discard"))
    click(front(None), "Discard")
    closed()
    reopen()
    invoke("lock")
    wait_for("locked panel", lambda: node("Unlock"))
    session("type", "x")
    wait_for("field edited", lambda: node("Unlock")["enabled"])
    invoke("close")
    closed()
    reopen()
    assert not wait_for("empty lock panel", lambda: node("Unlock"))["enabled"]
    invoke("quit")
    closed()
    agent_enabled(False)
    assert app.wait(timeout=HANG_GUARD) == 0
    assert not agent.exists() and not keychain.exists()
    assert start("--agent").wait(timeout=HANG_GUARD) == 75
    assert not agent.exists() and not keychain.exists()

    # A checkbox alone is insufficient. Another listener owns this socket.
    agent_enabled(True)
    with socket.socket(socket.AF_UNIX) as other:
        other.bind(str(agent))
        other.listen()
        inode = agent.stat().st_ino
        app = start()
        front("Passwords")
        invoke("quit")
        assert app.wait(timeout=HANG_GUARD) == 0
        assert agent.stat().st_ino == inode


assert root.is_absolute() and root.resolve() == root and home == root / "home"
assert not any(key in os.environ for key in ("KEYRING_TEST_BUS", "OLO_TEST_BUS", "SSH_AUTH_SOCK",
                                            "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS"))
assert all((Path(os.environ["CARGO_TARGET_DIR"]) / "debug" / name).is_file() for name in ("olo-app-server", "olo-bus"))
home.mkdir()
children = []
try:
    session("start", "1440x900", "--scale", 1, "--home", home, "--owner", os.getpid())
    info = json.loads((desk / "env.json").read_text())
    assert info["HOME"] == str(home) and info["XDG_CONFIG_HOME"] == str(desk / "config")
    assert info["DBUS_SESSION_BUS_ADDRESS"] == f"unix:path={desk}/bus"
    assert info["XDG_RUNTIME_DIR"] == str(runtime)
    assert desk.resolve() == desk and runtime.resolve() == runtime
    display = info["WAYLAND_DISPLAY"]
    assert Path(display).name == display and (runtime / display).resolve().parent == runtime
    assert (runtime / display).is_socket()
    agent = runtime / f"olo-ssh-agent-{display}.sock"
    assert agent.resolve().parent == runtime and not agent.exists()
    server = Path(info["OLO_SOCKET"])
    env = {**os.environ, **{k: v for k, v in info.items() if isinstance(v, str)},
           "OLO_KEYCHAIN_SOCKET": str(keychain), "OLO_PASSWORDS_KEYFILE": str(desk / "passwords.key"),
           "OLO_1PASSWORD_DATA": str(home / "empty"), "OLO_LANGUAGE": "en", "PULSE_SERVER": f"unix:{desk}/no-sound"}
    exercise()
finally:
    for child in children:
        if child.poll() is None:
            child.terminate()
            child.wait(timeout=HANG_GUARD)
    session("stop")
