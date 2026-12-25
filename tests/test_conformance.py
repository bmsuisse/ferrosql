"""The recorded-case ratchet, replayed in Rust."""

import pathlib
import subprocess

import pytest

ROOT = pathlib.Path(__file__).resolve().parents[1]


def test_replay():
    if not (ROOT / "tests/conformance/cases.jsonl").exists():
        pytest.skip("cases are not recorded: run `python3 tools/upstream.py record`")
    command = ["cargo", "run", "--release", "-q", "-p", "ferrosql-conformance"]
    run = subprocess.run(command, cwd=ROOT, capture_output=True, text=True)
    assert run.returncode == 0, run.stdout[-5000:] + run.stderr[-5000:]
