"""Run the click test on a desktop that belongs to this process."""

import json
import os
from pathlib import Path
import subprocess
import sys

HANG_GUARD = 75
root = Path(os.environ["TSESSION_DIR"])
tool = Path(__file__).resolve().parents[3] / "tools/dev/tsession"


def session(action, *args):
    subprocess.run([sys.executable, "-I", tool, action, "bubble", *map(str, args)],
                   check=True, timeout=HANG_GUARD)


try:
    session("start", "1280x800", "--scale", 1, "--owner", os.getpid(), "--home", root / "home")
    desktop = json.loads((root / "desks/bubble/env.json").read_text())
    env = dict(os.environ, **{k: v for k, v in desktop.items() if isinstance(v, str)})
    env["OLO_BUBBLE_CLICK_CHILD"] = str(root)
    subprocess.run([sys.argv[1], "--ignored", "--exact", sys.argv[2]],
                   env=env, check=True, timeout=HANG_GUARD)
finally:
    session("stop")
