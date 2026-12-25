"""What the Python comparisons read: a sqlglot checkout at the pinned commit, cloned if missing."""

import json
import os
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]


def pytest_configure():
    if "SQLGLOT_CHECKOUT" not in os.environ:
        commit = json.loads((ROOT / "upstream.json").read_text())["commit"]
        command = [sys.executable, ROOT / "tools/upstream.py", "--no-fetch", "checkout", commit]
        found = subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True)
        os.environ["SQLGLOT_CHECKOUT"] = found.stdout.strip()
    os.environ.setdefault("SQLGLOT_DIR", os.environ["SQLGLOT_CHECKOUT"])
