#!/usr/bin/env python3
"""Translate sqlglot with a local python2rust checkout, compile the result, print the score.

usage: p2r_loop.py <python2rust checkout> <sqlglot package dir> <work dir>
"""

import collections
import json
import os
import re
import shutil
import subprocess
import sys
import time

tool, source, work = (os.path.abspath(p) for p in sys.argv[1:4])
out = os.path.join(work, "out")
shutil.rmtree(out, ignore_errors=True)
os.makedirs(work, exist_ok=True)

started = time.time()
translate = subprocess.run(
    ["uv", "run", "--project", tool, "python2rust", "--json", "translate", source, "-o", out, "--project", work],
    capture_output=True,
    text=True,
)
if translate.returncode not in (0, 1):
    sys.exit(f"translate failed ({translate.returncode}):\n{translate.stderr[-3000:]}")
report = json.loads(translate.stdout)

with open(os.path.join(out, "Cargo.toml"), "w") as f:
    f.write(f"""[package]
name = "p2r-out"
version = "0.0.0"
edition = "2024"

[lib]
path = "lib.rs"

[dependencies]
python2rust-rt = {{ path = "{tool}/rt", features = ["regex", "hash", "base64"] }}
serde = {{ version = "1", features = ["derive"] }}
serde_json = {{ version = "1", features = ["preserve_order"] }}
indexmap = {{ version = "2", features = ["serde"] }}
chrono = "0.4"
regex = "1"

[workspace]
""")

check = subprocess.run(
    ["cargo", "check", "--message-format=json", "--manifest-path", os.path.join(out, "Cargo.toml")],
    capture_output=True,
    text=True,
    env={**os.environ, "RUSTC_WRAPPER": "", "CARGO_TARGET_DIR": os.path.join(work, "target")},
)
errors = [
    m["message"]
    for m in map(json.loads, check.stdout.splitlines())
    if m.get("reason") == "compiler-message" and m["message"]["level"] == "error"
]
if check.returncode and not errors:
    sys.exit(f"cargo could not run:\n{check.stderr[-3000:]}")

codes = collections.Counter()
for root, _, files in os.walk(out):
    for name in files:
        if name.endswith(".todo.json"):
            with open(os.path.join(root, name)) as f:
                data = json.load(f)
            items = data if isinstance(data, list) else data.get("todos") or data.get("items") or []
            codes.update(t.get("code") for t in items)

score = {
    "seconds": round(time.time() - started),
    "translation": report.get("summary", {}),
    "compile_errors": len(errors),
    "errors_by_code": collections.Counter((e.get("code") or {}).get("code", "syntax") for e in errors).most_common(8),
    "top_messages": collections.Counter(re.sub(r"\s+", " ", e["message"])[:100] for e in errors).most_common(12),
    "todos_by_code": codes.most_common(8),
}
with open(os.path.join(work, "score.json"), "w") as f:
    json.dump(score, f, indent=1)
print(json.dumps(score, indent=1))
