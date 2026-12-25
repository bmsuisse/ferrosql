"""Compare the port with sqlglot on SQL from other projects. No SQL enters this repository.

    python3 -I tools/corpus_differential.py <pinned sqlglot checkout> [--jsonl FILE_OR_DIR ...]

Fetches sqlfluff's dialect fixtures and SQLAlchemy's `assert_compile` strings at pinned commits into
--cache (outside the repository; nothing from them is run), and reads --jsonl files of
{"dialect", "sql", "source"} lines. Every statement's parse tree, its round trip and its
transpilation to the priority dialects, errors included, must be identical. Exits 1 otherwise.
"""

import argparse
import ast
import collections
import json
import logging
import multiprocessing
import os
import pathlib
import re
import signal
import subprocess
import sys
import tempfile

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import differential  # noqa: E402

# name: (repository, commit, sparse checkout patterns)
PINS = {
    "sqlfluff": (
        "https://github.com/sqlfluff/sqlfluff",
        "3be6a77d55bbe0e0f5edc12510e1ec5a859351c6",
        ["/test/fixtures/dialects/", "/LICENSE.md"],
    ),
    "sqlalchemy": (
        "https://github.com/sqlalchemy/sqlalchemy",
        "ee6b3f96209770b7f491e0d87604255829d666c9",
        ["/test/dialect/", "/test/sql/", "/LICENSE"],
    ),
}
# Names that are not sqlglot's. sqlglot has no db2, flink, soql or vertica: those use the base dialect.
DIALECT_NAMES = {
    "ansi": "",
    "base": "",
    "db2": "",
    "flink": "",
    "soql": "",
    "vertica": "",
    "greenplum": "postgres",
    "postgresql": "postgres",
    "impala": "hive",
    "mariadb": "mysql",
    "mssql": "tsql",
    "sparksql": "spark",
}
SQLALCHEMY_DIRECTORIES = {
    "dialect/postgresql": "postgres",
    "dialect/mssql": "tsql",
    "dialect/mysql": "mysql",
    "dialect/oracle": "oracle",
    "dialect/sqlite": "sqlite",
    "sql": "",
}
# Bind placeholders, rewritten only in SQL that sqlglot rejects as written.
PLACEHOLDERS = (
    (re.compile(r"__\[POSTCOMPILE_(\w+?)(~~.*?~~)?\]"), r"(:\1)"),
    (re.compile(r"%\((\w+)\)s"), r":\1"),
    (re.compile(r"(?<!%)%s"), "?"),
)
PRIORITY = ("postgres", "tsql", "databricks", "duckdb")
TIMEOUT = 10
MAX_LENGTH = 100_000
STATUSES = ("identical", "different", "not ported", "crash")


class Hang(BaseException):
    """sqlglot ran too long; not an `Exception`, so that sqlglot cannot swallow it."""


def fetch(cache, name):
    repository, commit, patterns = PINS[name]
    root = cache / name
    git = ["git", "-C", str(root), "-c", "core.hooksPath=/dev/null", "-c", "core.symlinks=false"]
    head = subprocess.run([*git, "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
    if not (root / ".git").is_dir() or head != commit:
        root.mkdir(parents=True, exist_ok=True)
        for command in (
            ["init", "-q"],
            ["sparse-checkout", "set", "--no-cone", *patterns],
            ["fetch", "-q", "--depth", "1", "--filter=blob:none", repository, commit],
            ["checkout", "-q", commit],
        ):
            subprocess.run([*git, *command], check=True)
    return root


def read(path):
    return "" if path.is_symlink() else path.read_text(encoding="utf-8-sig", errors="replace")


# Sources. Each yields (dialect, sql, source).


def sqlfluff(root, tokenize):
    base = root / "test/fixtures/dialects"
    for path in sorted(base.rglob("*.sql")):
        name = path.relative_to(base)
        dialect = DIALECT_NAMES.get(name.parts[0], name.parts[0])
        text = read(path)
        # T-SQL fixtures separate batches with GO instead of semicolons.
        batches = re.split(r"(?im)^[ \t]*GO[ \t]*;?[ \t]*$", text) if dialect == "tsql" else [text]
        parts = [part for batch in batches for part in differential.statements(tokenize(dialect), batch)]
        for number, sql in enumerate(parts, 1):
            yield dialect, sql, f"{name}#{number}"


def constant(node):
    """The string a literal or a `+` of literals spells, else None."""
    if isinstance(node, ast.Constant):
        return node.value if isinstance(node.value, str) else None
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        left, right = constant(node.left), constant(node.right)
        return None if left is None or right is None else left + right
    return None


def sqlalchemy(root, parses, skipped):
    base = root / "test"
    for directory, dialect in SQLALCHEMY_DIRECTORIES.items():
        for path in sorted((base / directory).rglob("*.py")):
            try:
                tree = ast.parse(read(path))
            except SyntaxError:  # syntax newer than this interpreter
                skipped[f"SQLAlchemy file this Python cannot parse: {path.name}"] += 1
                continue
            for node in ast.walk(tree):
                if not (isinstance(node, ast.Call) and getattr(node.func, "attr", "") == "assert_compile"):
                    continue
                results = node.args[1:2] + [k.value for k in node.keywords if k.arg == "result"]
                sql = constant(results[0]) if results else None
                if sql is None:
                    skipped["assert_compile without a literal string"] += 1
                    continue
                if not parses(sql, dialect):
                    rewritten = sql
                    for pattern, replacement in PLACEHOLDERS:
                        rewritten = pattern.sub(replacement, rewritten)
                    if rewritten != sql:
                        skipped["placeholders rewritten (kept, not skipped)"] += 1
                        sql = rewritten
                yield dialect, sql, f"{path.relative_to(base)}:{node.lineno}"


def jsonl(path, skipped):
    with path.open(encoding="utf-8", errors="replace") as lines:
        for number, line in enumerate(lines, 1):
            try:
                row = json.loads(line)
                dialect, sql = row["dialect"].lower(), row["sql"]
                source = str(row.get("source", f"{path.name}:{number}"))
            except (ValueError, KeyError, TypeError, AttributeError):
                skipped["bad JSONL line"] += 1
                continue
            yield DIALECT_NAMES.get(dialect, dialect), sql, source


# Comparison, in a pool of processes. sqlglot runs here, the port in a child of its own.


def alarm(*_):
    raise Hang


def start(checkout, python, env, flags):
    global library, worker, pretty, targets
    pretty, targets = flags
    sys.path.insert(0, checkout)
    logging.disable(logging.CRITICAL)
    import sqlglot

    library, worker = sqlglot, differential.Worker(python, env, TIMEOUT)
    signal.signal(signal.SIGALRM, alarm)


def clip(value, start):
    """`value` as text from shortly before `start`, short enough to store."""
    text = value if isinstance(value, str) else json.dumps(value)
    return text[max(start - 100, 0) : start + 400]


def compare(item):
    suite, dialect, sql, source = item
    writes = [dialect] + [other for other in targets if other != dialect]
    cases = [] if pretty else [["tree", sql, dialect, dialect, False]]
    cases += [["identity" if w == dialect else "transpile", sql, dialect, w, pretty] for w in writes]
    found = []
    for case in cases:
        signal.alarm(TIMEOUT)
        try:
            expected = differential.outcome(library, case)
        except Hang:
            expected = ["error", "Hang", ""]
        finally:
            signal.alarm(0)
        if expected[1] == "Hang":
            break
        got = worker(case)
        kind = differential.category(expected, got)
        if kind and differential.tolerated(library, case, expected, got):
            kind = None
        if kind:
            a, b = json.dumps(expected[1:]), json.dumps(got[1:])
            first = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
            found.append(dict(op=case[0], write=case[3], kind=kind, sqlglot=clip(a, first), ferrosql=clip(b, first)))
        if got[1] in ("Crash", "Timeout"):
            break  # the other operations would most likely repeat it
    kinds = {f["kind"] for f in found}
    if kinds & {"crash", "panicexception", "timeout"}:
        status = "crash"
    elif kinds - {"unsupported"}:
        status = "different"
    else:
        status = "not ported" if kinds else "identical"
    if not found and expected[1] == "Hang":
        status = "sqlglot hang"
    return suite, dialect, sql, source, status, found


def table(title, counts):
    print(f"\n{title:<24}{'statements':>11}" + "".join(f"{s:>12}" for s in STATUSES))
    total = collections.Counter()
    for name, found in sorted(counts.items()):
        total.update(found)
        print(f"{name:<24}{found.total():>11}" + "".join(f"{found[s]:>12}" for s in STATUSES))
    print(f"{'total':<24}{total.total():>11}" + "".join(f"{total[s]:>12}" for s in STATUSES))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("checkout", type=pathlib.Path, help="sqlglot at the commit of upstream.json")
    parser.add_argument("--cache", type=pathlib.Path, default=pathlib.Path(tempfile.gettempdir()) / "ferrosql-corpus")
    parser.add_argument("--sources", default="sqlfluff,sqlalchemy", help="comma separated; may be empty")
    parser.add_argument("--jsonl", type=pathlib.Path, nargs="*", default=[], help="files, or directories of them")
    parser.add_argument("--out", type=pathlib.Path, help="findings JSONL; default: beside the fetched sources")
    parser.add_argument("--pretty", action="store_true", help="compare pretty=True output instead")
    parser.add_argument("--targets", help=f"comma separated write dialects, or all; default: {','.join(PRIORITY)}")
    parser.add_argument("--jobs", type=int, default=os.cpu_count())
    parser.add_argument("--debug", action="store_true", help="debug build: overflow checks, deeper stack frames")
    args = parser.parse_args()

    cache = differential.outside_repository(args.cache)
    cache.mkdir(parents=True, exist_ok=True)
    out = differential.outside_repository(args.out or cache / "findings.jsonl")
    checkout = str(args.checkout.resolve())
    pinned = json.loads((differential.ROOT / "upstream.json").read_text())["commit"]
    head = subprocess.run(["git", "-C", checkout, "rev-parse", "HEAD"], capture_output=True, text=True, check=True)
    if head.stdout.strip() != pinned:
        sys.exit(f"{checkout} is not sqlglot at {pinned}")
    python, env = differential.build(release=not args.debug)
    env["PYTHONHASHSEED"] = "0"

    sys.path.insert(0, checkout)
    logging.disable(logging.CRITICAL)
    import sqlglot
    from sqlglot.dialects.dialect import Dialect, Dialects

    def parses(sql, dialect):
        try:
            sqlglot.parse_one(sql, read=dialect)
            return True
        except Exception:
            return False

    names = [d.value for d in Dialects] if args.targets == "all" else (args.targets or ",".join(PRIORITY)).split(",")
    flags = (args.pretty, names)

    skipped = collections.Counter()
    suites = {}
    for name in filter(None, args.sources.split(",")):
        root = fetch(cache, name)
        if name == "sqlfluff":
            suites[name] = sqlfluff(root, lambda d: Dialect.get_or_raise(d).tokenize)
        else:
            suites[name] = sqlalchemy(root, parses, skipped)
    for path in args.jsonl:
        for file in sorted(path.rglob("*.jsonl")) if path.is_dir() else [path]:
            suites[file.stem] = jsonl(file, skipped)

    def work():
        known = {d.value for d in Dialects}
        for suite, rows in suites.items():
            seen = set()
            for dialect, sql, source in rows:
                if dialect not in known:
                    skipped[f"unknown dialect {dialect}"] += 1
                elif len(sql) > MAX_LENGTH:
                    skipped[f"longer than {MAX_LENGTH} characters"] += 1
                elif (dialect, sql) in seen:
                    skipped["duplicate"] += 1
                else:
                    seen.add((dialect, sql))
                    yield suite, dialect, sql, source

    # Read everything first: the pool's feeder thread must not parse with sqlglot concurrently.
    items = list(work())
    print(f"{len(items)} statements, {args.jobs} processes")
    by_suite = collections.defaultdict(collections.Counter)
    by_dialect = collections.defaultdict(lambda: collections.defaultdict(collections.Counter))
    context = multiprocessing.get_context("spawn")
    with out.open("w", encoding="utf-8") as findings, context.Pool(args.jobs, start, (checkout, python, env, flags)) as pool:
        for done, result in enumerate(pool.imap_unordered(compare, items, chunksize=8), 1):
            suite, dialect, sql, source, status, found = result
            by_suite[suite][status] += 1
            by_dialect[suite][dialect or "(base)"][status] += 1
            if found:
                row = dict(suite=suite, dialect=dialect, source=source, status=status, sql=sql, found=found)
                findings.write(json.dumps(row) + "\n")
            if done % 10_000 == 0:
                print(f"  {done} done", flush=True)

    for suite, counts in by_dialect.items():
        table(suite, counts)
    table("source", by_suite)
    for reason, count in sorted(skipped.items()):
        print(f"{reason}: {count}")
    print(f"findings written to {out}")
    sys.exit(any(c[s] for c in by_suite.values() for s in STATUSES[1:]))


if __name__ == "__main__":
    # -I drops PYTHONHASHSEED, so start again with a clean environment that only sets it.
    if sys.flags.hash_randomization:
        env = {k: v for k, v in os.environ.items() if not k.startswith("PYTHON")}
        env |= {"PYTHONHASHSEED": "0", "PYTHONDONTWRITEBYTECODE": "1"}
        os.execve(sys.executable, [sys.executable, "-P", "-s", __file__, *sys.argv[1:]], env)
    main()
