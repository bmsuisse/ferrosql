"""Writes the seed corpora from tests/: the recorded sqlglot cases and the SQL fixtures."""

import hashlib
import json
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).parent.parent
# The order of `dialects::DIALECTS`
NAMES = re.findall(r'DialectData \{ name: "(\w*)"', (ROOT / "crates/ferrosql-sql/src/dialects/data.rs").read_text())


def cases():
    recorded = ROOT / "tests/conformance/cases.jsonl"
    if recorded.exists():
        for line in recorded.open():
            case = json.loads(line)
            if isinstance(case.get("input"), str):
                yield case.get("read"), case.get("write"), case["input"]
    for path in sorted(ROOT.glob("tests/**/*.sql")):
        for sql in path.read_text().split(";"):
            yield "duckdb", "duckdb", sql.strip()


def main():
    out = [ROOT / "fuzz/corpus" / name for name in ("parse", "optimize", "lineage")]
    for folder in out:
        folder.mkdir(parents=True, exist_ok=True)
    for read, write, sql in cases():
        read, write = (NAMES.index(d) if d in NAMES else 0 for d in (read, write))
        data = bytes([read, write]) + sql.encode()
        if 2 < len(data) <= 4096:
            for folder in out:
                (folder / hashlib.sha1(data).hexdigest()).write_bytes(data)
    print(len(list(out[0].iterdir())), "seeds per target", file=sys.stderr)


if __name__ == "__main__":
    main()
