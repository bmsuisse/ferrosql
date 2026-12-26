"""Arguments that ferrosql silently loses on the way to the other dialect. No engine needed.

    python tools/semantic_ablation.py           fail on a loss that ablation_allowed.json does not name
    python tools/semantic_ablation.py --list    every loss found, with its shortest example

One argument of one node is deleted, or one value replaced by another. If the SQL written back into
the source dialect changes but the target SQL does not, the target never read that argument.
The queries are sqlglot's own tests (at the pin) and the ledger.
"""

import ast
import json
import logging
import pathlib
import sys

import ferrosql
from ferrosql import expressions as exp
from semantics import DATA, LEDGER, ROOT, load

ALLOWED = DATA / "ablation_allowed.json"
SOURCES = {
    "duckdb->databricks": ("test_duckdb.py",),
    "databricks->duckdb": ("test_databricks.py", "test_spark.py"),
}
# Nodes that say little alone: their parent is part of the name.
WRAPPERS = (exp.Order, exp.Interval, exp.Var)
UNITS = {"YEAR": "MONTH", "MONTH": "DAY", "DAY": "HOUR", "HOUR": "MINUTE", "WEEK": "DAY"}
MAX_NODES = 150


def checkout():
    import subprocess

    commit = json.loads((ROOT / "upstream.json").read_text())["commit"]
    command = [sys.executable, ROOT / "tools/upstream.py", "checkout", commit]
    return pathlib.Path(subprocess.run(command, check=True, capture_output=True, text=True).stdout.strip())


def queries(direction, tests):
    found = set()
    for name in SOURCES[direction]:
        for node in ast.walk(ast.parse((tests / "tests/dialects" / name).read_text(encoding="utf-8"))):
            if isinstance(node, ast.Constant) and isinstance(node.value, str) and "(" in node.value:
                found.add(node.value)
    found |= {case.get("fixture", "") + case["sql"] for case in load(LEDGER) if case["direction"] == direction}
    return sorted(found)


def label(node):
    name = type(node).__name__
    if isinstance(node, exp.Anonymous):
        return f"{name}({node.name.upper()})"
    return f"{type(node.parent).__name__}.{name}" if isinstance(node, WRAPPERS) and node.parent else name


def other_value(node):
    """A different valid value for a leaf, or None."""
    if isinstance(node, exp.Literal):
        if node.is_string:
            return exp.Literal.string("zq" if node.this != "zq" else "qz")
        return exp.Literal.number(int(node.this) + 1) if node.this.isdigit() else None
    if isinstance(node, exp.Var) and node.name.upper() in UNITS:
        return exp.Var(this=UNITS[node.name.upper()])
    if isinstance(node, exp.Boolean):
        return exp.Boolean(this=not node.this)
    return None


def mutations(tree):
    """(key, mutated copy) for every argument that can be deleted and every leaf that can be replaced."""
    for index, node in enumerate(tree.walk()):
        for name, value in node.args.items():
            if value is None or value is False or value == []:
                continue
            copy = tree.copy()
            list(copy.walk())[index].set(name, None)
            yield (label(node), name, "delete"), copy
        if (value := other_value(node)) is not None and node.parent:
            copy = tree.copy()
            list(copy.walk())[index].replace(value)
            yield (label(node.parent), node.arg_key, "substitute"), copy


def losses(direction, sqls):
    """key -> the shortest query that shows it."""
    read, write = direction.split("->")
    quiet = {"unsupported_level": ferrosql.ErrorLevel.IGNORE}
    found = {}
    for sql in sorted(sqls, key=lambda text: (len(text), text)):
        try:
            tree = ferrosql.parse_one(sql, read=read)
            out, same = tree.sql(write, **quiet), tree.sql(read, **quiet)
        except Exception:  # not SQL of this dialect, or one it cannot write
            continue
        if isinstance(tree, exp.Command) or len(list(tree.walk())) > MAX_NODES:
            continue
        for key, mutated in mutations(tree):
            if key in found:
                continue
            try:
                if mutated.sql(write, **quiet) == out and mutated.sql(read, **quiet) != same:
                    found[key] = sql
            # a tree with a required argument gone may not be writable at all: that loses nothing
            except Exception:
                continue
    return found


def allowed():
    entries = json.loads(ALLOWED.read_text(encoding="utf-8")) if ALLOWED.exists() else []
    keys = {}
    for entry in entries:
        key = (entry["direction"], entry["node"], entry["argument"], entry["op"])
        if entry["status"] not in ("harmless", "open") or not entry["reason"] or not entry["example"] or key in keys:
            sys.exit(f"{ALLOWED.name}: bad or repeated entry {key}")
        keys[key] = entry
    return keys


def main():
    logging.disable(logging.CRITICAL)
    listed, new, seen = allowed(), [], set()
    tests = checkout()
    for direction in SOURCES:
        found = losses(direction, queries(direction, tests))
        for (node, argument, op), sql in sorted(found.items()):
            key = (direction, node, argument, op)
            seen.add(key)
            entry = dict(direction=direction, node=node, argument=argument, op=op, example=sql)
            if "--list" in sys.argv:
                print(json.dumps(entry | {"status": listed.get(key, {}).get("status", "new")}))
            if key not in listed:
                new.append(entry)
        print(f"{direction}: {len(found)} kinds of loss", file=sys.stderr)
    for key in listed.keys() - seen:
        print(f"no longer found, remove from {ALLOWED.name}: {key}", file=sys.stderr)
    for entry in new:
        print(f"NEW LOSS {json.dumps(entry)}", file=sys.stderr)
    opened = sum(listed[key]["status"] == "open" for key in seen & listed.keys())
    print(f"{opened} open, {len(seen & listed.keys()) - opened} harmless, {len(new)} new", file=sys.stderr)
    sys.exit(bool(new or listed.keys() - seen))


if __name__ == "__main__":
    main()
