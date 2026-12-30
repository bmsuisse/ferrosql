"""The ledger of semantic cases: one JSON line per query checked on real engines.

    python tools/semantics.py check [FILE ...]   validate (default: tests/semantics/*.jsonl)

A case passing verifies that case only. `sql` is read in the source dialect, after `fixture`
(a WITH clause) if given. `id` is derived from direction, fixture and sql.

status  same             both engines give the same rows
        known-different  they do not: a wrong result; `reason` says why
        target-error     the target engine rejects ferrosql's output, which is loud
        refused          ferrosql rejects the query
        not-testable     no engine result to compare with; `reason` says why
"""

import hashlib
import json
import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
DATA = ROOT / "tests/semantics"
LEDGER = DATA / "ledger.jsonl"

DIALECTS = ("duckdb", "databricks")
DIRECTIONS = tuple(f"{read}->{write}" for read in DIALECTS for write in DIALECTS)
STATUSES = ("same", "known-different", "target-error", "refused", "not-testable")
# Spark is not Databricks: its runs are never called Databricks-verified.
ENGINES = ("duckdb", "spark-verified")
FIELDS = {
    "id": str,
    "direction": str,
    "fixture": str,
    "sql": str,
    "function": str,
    "signature": str,
    "args": str,  # "literal" or "column"
    "modifiers": list,
    "edge": list,  # edge data the fixture holds: "null", "empty", "ties", "time-zone"
    "compare": dict,  # "ordered": bool, "tolerance": float
    "status": str,
    "reason": str,
    "evidence": list,  # [{"engine": ..., "version": ...}]
}
REQUIRED = ("id", "direction", "sql", "function", "status")


class Invalid(ValueError):
    pass


def case_id(case):
    text = "\n".join((case["direction"], case.get("fixture", ""), case["sql"]))
    return hashlib.sha256(text.encode()).hexdigest()[:12]


def validate(case):
    if not isinstance(case, dict):
        raise Invalid("not an object")
    if unknown := case.keys() - FIELDS.keys():
        raise Invalid(f"unknown fields {sorted(unknown)}")
    if missing := [name for name in REQUIRED if name not in case]:
        raise Invalid(f"missing fields {missing}")
    if wrong := [name for name, value in case.items() if not isinstance(value, FIELDS[name])]:
        raise Invalid(f"wrong type for {wrong}")
    for name, allowed in (("direction", DIRECTIONS), ("status", STATUSES), ("args", ("literal", "column"))):
        if name in case and case[name] not in allowed:
            raise Invalid(f"{name} must be one of {allowed}")
    if case["id"] != case_id(case):
        raise Invalid(f"id must be {case_id(case)}")
    if case["status"] != "same" and not case.get("reason"):
        raise Invalid(f"{case['status']} needs a reason")
    if case.get("compare", {}).keys() - {"ordered", "tolerance"}:
        raise Invalid("compare takes ordered and tolerance")
    evidence = case.get("evidence", [])
    if any(set(item) != {"engine", "version"} or item["engine"] not in ENGINES for item in evidence):
        raise Invalid(f"evidence is a list of engine ({', '.join(ENGINES)}) and version")
    if case["status"] == "same" and not evidence:
        raise Invalid("same needs evidence")


def load(path=LEDGER):
    cases, seen = [], {}
    for number, line in enumerate(pathlib.Path(path).read_text(encoding="utf-8").splitlines(), 1):
        try:
            case = json.loads(line)
            validate(case)
            if case["id"] in seen:
                raise Invalid(f"duplicate of line {seen[case['id']]}")
        except (ValueError, TypeError) as error:
            raise Invalid(f"{path}:{number}: {error}") from None
        seen[case["id"]] = number
        cases.append(case)
    return cases


def dump(cases, path=LEDGER):
    """Writes `cases` with their ids, in the field order above."""
    lines = []
    for case in cases:
        case = case | {"id": case_id(case)}
        lines.append(json.dumps({name: case[name] for name in FIELDS if name in case}, ensure_ascii=False))
    pathlib.Path(path).write_text("".join(line + "\n" for line in lines), encoding="utf-8")


def main():
    if sys.argv[1:2] != ["check"]:
        sys.exit(__doc__)
    for path in sys.argv[2:] or sorted(DATA.glob("*.jsonl")):
        if pathlib.Path(path).name.startswith("harvest"):
            continue
        try:
            print(f"{path}: {len(load(path))} cases")
        except Invalid as error:
            sys.exit(str(error))


if __name__ == "__main__":
    main()
