"""Compare the port (ferrosql) with the real sqlglot on corpus and random SQL, per dialect, and shrink failures.

    python3 tools/differential.py <sqlglot checkout> [--count 50] [--seed 0] [--dialects duckdb,tsql]

    python3 tools/differential.py <sqlglot checkout> --private <directory outside this repository>

Builds the package first. Each dialect is read from its own test strings and from random SQL:
the parse tree is compared, and the SQL is written back (plain and pretty) and into one other
dialect. Errors must match too. Exits 1 if anything differs.
ferrosql runs in a worker process, so a segfault or a hang is one finding, not the end of the run.

`--private` (or FERROSQL_PRIVATE_CORPUS) compares each statement of your own .sql files instead. The
dialect is the first subfolder (tsql/x.sql) or the file name prefix (tsql_x.sql). Such SQL must never
reach this repository: only counts are printed, the findings are written beside the corpus, and the
run refuses a corpus or --out inside the repository, or running in CI.
"""

import argparse
import ast
import collections
import json
import logging
import os
import pathlib
import random
import re
import select
import subprocess
import sys

from build import build

ROOT = pathlib.Path(__file__).resolve().parents[1]

TOKEN = re.compile(r"\s+|\w+|'[^']*'|\"[^\"]*\"|.", re.S)
STARTS = re.compile(r"\s*(SELECT|WITH|INSERT|UPDATE|DELETE|CREATE|ALTER|DROP|MERGE|CAST|\()", re.I)
PRIVATE_DIALECTS = ("tsql", "databricks", "postgres", "duckdb")
WORDS = "a b t x1 _y SELECT FROM WHERE GROUP BY ORDER LIMIT AS ON JOIN LEFT UNION ALL CASE WHEN THEN END".split()
ATOMS = ["1", "0.5", "1e3", "'s'", "'it''s'", '"Q"', "`q`", "[q]", "NULL", "TRUE", "a", "t.b", "@p", ":p", "?", "$1"]
ODD = ["(", ")", ",", ".", "::", "->", "->>", "=>", "||", "!=", "<=>", "--c\n", "/*c*/", ";", "*", "é", "'", '"', "\\"]
BINARY = "+ - * / % = <> < >= AND OR LIKE || IS".split()
FUNCTIONS = "COUNT SUM COALESCE IF CONCAT SUBSTRING DATE_ADD DATEDIFF STRFTIME ARRAY STRUCT ROUND TRIM foo".split()
TYPES = "INT BIGINT TEXT VARCHAR(10) DECIMAL(10,2) TIMESTAMP DATE BOOLEAN ARRAY<INT>".split()


# Cases. A case is [operation, sql, read, write, pretty].


def expression(rng, depth=0):
    if depth > 2 or rng.random() < 0.4:
        return rng.choice(ATOMS)
    inner = lambda: expression(rng, depth + 1)
    return rng.choice(
        [
            lambda: f"{inner()} {rng.choice(BINARY)} {inner()}",
            lambda: f"{rng.choice(FUNCTIONS)}({', '.join(inner() for _ in range(rng.randint(0, 3)))})",
            lambda: f"CAST({inner()} AS {rng.choice(TYPES)})",
            lambda: f"CASE WHEN {inner()} THEN {inner()} ELSE {inner()} END",
            lambda: f"{inner()} IN ({inner()}, {inner()})",
            lambda: f"(SELECT {inner()} FROM t)",
            lambda: f"{rng.choice(['NOT ', '-', ''])}({inner()})",
        ]
    )()


def statement(rng):
    sql = f"SELECT {rng.choice(['', 'DISTINCT '])}{', '.join(expression(rng) for _ in range(rng.randint(1, 3)))}"
    for clause, chance in (
        ("FROM t AS u", 0.7),
        ("LEFT JOIN v ON {}", 0.2),
        ("WHERE {}", 0.4),
        ("GROUP BY {}", 0.2),
        ("ORDER BY {} DESC NULLS LAST", 0.2),
        ("LIMIT 10 OFFSET 2", 0.2),
        ("UNION ALL SELECT {}", 0.1),
    ):
        if rng.random() < chance:
            sql += " " + clause.format(expression(rng))
    return sql


def mutate(rng, sql, other):
    """One to three token edits, including a splice with `other`."""
    tokens = TOKEN.findall(sql)
    for _ in range(rng.randint(1, 3)):
        i = rng.randrange(len(tokens) + 1)
        kind = rng.randrange(5)
        if kind == 0:
            del tokens[i : i + rng.randint(1, 3)]
        elif kind == 1:
            tokens[i:i] = tokens[i : i + 2]
        elif kind == 2:
            tokens.insert(i, f" {rng.choice(WORDS + ATOMS + ODD)} ")
        elif kind == 3:
            tokens[i:] = TOKEN.findall(other)[-rng.randint(1, 8) :]
        else:
            tokens[i:i] = [" ", expression(rng), " "]
    return "".join(tokens)


def corpus(checkout, dialect):
    """SQL strings from sqlglot's tests of one dialect; the base dialect uses the fixtures."""
    if not dialect:
        found = []
        for name in ("identity.sql", "pretty.sql"):
            text = (checkout / "tests/fixtures" / name).read_text(encoding="utf-8")
            found += [part.strip() for part in re.split(r";?\n", text) if STARTS.match(part)]
        return found
    path = checkout / "tests/dialects" / f"test_{dialect}.py"
    if not path.exists():
        return []
    nodes = ast.walk(ast.parse(path.read_text(encoding="utf-8")))
    texts = (node.value for node in nodes if isinstance(node, ast.Constant) and isinstance(node.value, str))
    return sorted({text for text in texts if STARTS.match(text)})


def cases(checkout, dialect, dialects, count, seed):
    rng = random.Random(f"{seed}:{dialect}")
    known = corpus(checkout, dialect) or corpus(checkout, "")
    base = rng.sample(known, min(count, len(known)))
    fuzzed = [statement(rng) for _ in range(count)]
    fuzzed += [mutate(rng, rng.choice(known), rng.choice(known)) for _ in range(count)]
    for sql in base + fuzzed:
        other = rng.choice(dialects)
        yield ["tree", sql, dialect, dialect, False]
        yield ["identity", sql, dialect, dialect, False]
        yield ["pretty", sql, dialect, dialect, True]
        yield ["transpile", sql, dialect, other, False]


# The private corpus. Nothing here may print SQL.


def git_dir(path):
    """The git directory that all worktrees of the repository holding `path` share, or None."""
    while not path.is_dir():
        path = path.parent
    command = ["git", "-C", path, "rev-parse", "--path-format=absolute", "--git-common-dir"]
    run = subprocess.run(command, capture_output=True, text=True)
    return pathlib.Path(run.stdout.strip()).resolve() if run.returncode == 0 else None


def outside_repository(path):
    path = path.resolve()
    ours = git_dir(ROOT)
    if path.is_relative_to(ROOT) or ours and (path.is_relative_to(ours.parent) or git_dir(path) == ours):
        sys.exit(f"{path} is inside this repository, which is public: keep private SQL and results elsewhere")
    return path


def statements(tokenize, text):
    """`text` cut at the semicolons the dialect's tokenizer sees; whole if it cannot be tokenized."""
    try:
        tokens = tokenize(text)
    except Exception:
        return [text]
    parts, start = [], 0
    for token in tokens:
        if token.token_type.name == "SEMICOLON":
            parts.append(text[start : token.start])
            start = token.end + 1
    return [part.strip() for part in [*parts, text[start:]] if part.strip()]


def private_cases(directory, dialects, tokenizers):
    """(source, case) for every statement; `tokenizers` maps a dialect to its tokenize function."""
    for path in sorted(directory.rglob("*.sql")):
        name = path.relative_to(directory)
        dialect = (name.parts[0] if len(name.parts) > 1 else re.split(r"[_.-]", name.name)[0]).lower()
        if dialect not in PRIVATE_DIALECTS:
            sys.exit(f"{path}: the subfolder or file name prefix must be one of {', '.join(PRIVATE_DIALECTS)}")
        if dialect not in dialects:
            continue
        text = outside_repository(path).read_text(encoding="utf-8-sig", errors="replace")
        for number, sql in enumerate(statements(tokenizers[dialect], text), 1):
            source = f"{name}#{number}"
            yield source, ["identity", sql, dialect, dialect, False]
            yield source, ["pretty", sql, dialect, dialect, True]
            for other in PRIVATE_DIALECTS:
                if other != dialect:
                    yield source, ["transpile", sql, dialect, other, False]


# Deliberate differences, docs/fixes.md. Each entry says which cases its issue changes and maps
# both outputs to one form, so anything else that differs still shows.

PRESTO = ("presto", "trino", "athena", "dune")


def unparenthesized(sql):
    return sql.replace("(", "").replace(")", "")


def percentiles(sql):
    plain = r"(?:[^()]|\([^()]*\))*"
    theirs = rf"PERCENTILE_(?:CONT|DISC)\({plain}\)(?: WITHIN GROUP \(ORDER BY {plain}\))?"
    ours = rf"quantileExact(?:Inclusive|Weighted)\({plain}\)\({plain}\)"
    return re.sub(f"{theirs}|{ours}", "PERCENTILE", sql)


# issue: (SQL it concerns, does it concern this dialect pair and operation, normal form)
FIXES = {
    9691: (r"\bDROP\s+(FUNCTION|PROCEDURE)\b", lambda op, r, w: op != "tree", lambda s, _: s.replace(" ()", "")),
    9698: (r"PERCENTILE_|QUANTILE", lambda op, r, w: op != "tree" and w == "clickhouse", lambda s, _: percentiles(s)),
    9708: (r"BIT_?(AND|OR|XOR|NOT|SHIFT|WISE)|SHIFT(LEFT|RIGHT)", lambda op, r, w: op != "tree", lambda s, _: unparenthesized(s)),
    9709: (r"REGEXP_REPLACE", lambda op, r, w: op != "tree", lambda s, _: re.sub(r"[\\$]", "", s)),
}
# 9700 changes the tree, so sqlglot is asked what it makes of the same SQL with DAY_OF_WEEK.
DOW = re.compile(r"(?i)\bEXTRACT\s*\(\s*(?:DOW|DAY_OF_WEEK)\s+FROM\s+([\w.]+)\s*\)")


def tolerated(library, case, expected, got):
    """Whether the whole difference is a fix this case calls for."""
    operation, sql, read, write, pretty = case
    if expected[0] != "ok" or got[0] != "ok":
        return False
    if read in PRESTO and DOW.search(sql):
        rewritten = outcome(library, [operation, DOW.sub(r"DAY_OF_WEEK(\1)", sql), read, write, pretty])
        if rewritten == got:
            return True
        expected = rewritten
    texts = [value if isinstance(value, list) else [value] for value in (expected[1], got[1])]
    for concerns, applies, normal in FIXES.values():
        if re.search(concerns, sql, re.I) and applies(operation, read, write):
            texts = [[normal(text, sql) for text in side] for side in texts]
    return texts[0] == texts[1]


# Outcomes. Both libraries are asked through the same function.


def outcome(library, case):
    operation, sql, read, write, pretty = case
    try:
        if operation == "tree":
            # a DataType holds its dialect object, whose address differs between processes
            value = re.sub(r"0x[0-9a-f]+>", "0x?>", repr(library.parse_one(sql, read=read)))
        else:
            value = library.transpile(sql, read=read, write=write, **({"pretty": True} if pretty else {}))
        return ["ok", value]
    except BaseException as error:  # pyo3 panics derive from BaseException
        if isinstance(error, KeyboardInterrupt):
            raise
        # ParseError carries structured errors; `into_expression` may be a class.
        details = json.loads(json.dumps(getattr(error, "errors", None), default=lambda v: v.__name__))
        return ["error", type(error).__name__, re.sub(r"0x[0-9a-f]{6,}", "0x?", str(error)), details]


def category(expected, got):
    """None when equal, else what kind of difference this is."""
    if expected == got:
        return None
    if got[0] == "error" and got[1] in ("Crash", "Timeout", "PanicException"):
        return got[1].lower()
    if got[0] == "error" and got[1] == "NotImplementedError":
        return "unsupported"
    if expected[0] == "ok":
        return "output" if got[0] == "ok" else "rejects"
    if got[0] == "ok":
        return "accepts"
    return "error-class" if expected[1] != got[1] else "message"


class Worker:
    def __init__(self, python, env, timeout=20):
        self.command, self.env, self.process = [python, __file__, "--worker"], env, None
        self.timeout = timeout

    def __call__(self, case):
        if self.process is None:
            self.process = subprocess.Popen(
                self.command, env=self.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
            )
        try:
            self.process.stdin.write(json.dumps(case).encode() + b"\n")
            self.process.stdin.flush()
            ready = select.select([self.process.stdout], [], [], self.timeout)[0]
            line = self.process.stdout.readline() if ready else None
        except BrokenPipeError:
            line = b""
        if line:
            return json.loads(line)
        self.process.kill()
        self.process.wait()
        self.process = None
        return ["error", "Timeout" if line is None else "Crash", ""]


def serve():
    import ferrosql

    out = sys.stdout
    sys.stdout = sys.stderr
    for line in sys.stdin:
        out.write(json.dumps(outcome(ferrosql, json.loads(line))) + "\n")
        out.flush()


def shrink(sql, fails, budget=300):
    """Delta debugging over tokens: the smallest `sql` found for which `fails` still holds."""
    tokens = TOKEN.findall(sql)
    size = max(len(tokens) // 2, 1)
    while budget > 0:
        i, removed = 0, False
        while i < len(tokens) and budget > 0:
            candidate = tokens[:i] + tokens[i + size :]
            budget -= 1
            if candidate and fails("".join(candidate)):
                tokens, removed = candidate, True
            else:
                i += size
        if size == 1 and not removed:
            break
        size = max(size // 2, 1)
    return "".join(tokens)


def compare(args):
    checkout = args.checkout.resolve()
    private = args.private and outside_repository(args.private)
    if private:
        if os.environ.get("CI"):
            sys.exit("a private corpus must not be used in CI")
        if not private.is_dir():
            sys.exit(f"{private} is not a directory")
        out_path = outside_repository(args.out or private / "differential-findings.jsonl")
    else:
        out_path = args.out or ROOT / "target/differential.jsonl"
    sys.path.insert(0, str(checkout))
    logging.disable(logging.CRITICAL)
    import sqlglot
    from sqlglot.dialects.dialect import Dialect, Dialects

    every = [d.value for d in Dialects]
    chosen = every if args.dialects is None else args.dialects.split(",")
    if private:
        tokenizers = {d: Dialect.get_or_raise(d).tokenize for d in PRIVATE_DIALECTS}
        work = list(private_cases(private, chosen, tokenizers))
        if not work:
            sys.exit(f"no statements for {', '.join(chosen)} in {private}")
        print(f"private corpus: {len({source for source, _ in work})} statements")
    else:
        work = ((None, case) for d in chosen for case in cases(checkout, d, every, args.count, args.seed))
        print(f"seed {args.seed}, {args.count} corpus + {2 * args.count} random inputs per dialect")
    python, env = build(release=True)
    env["PYTHONHASHSEED"] = "0"
    worker = Worker(python, env)

    def difference(case):
        expected, got = outcome(sqlglot, case), worker(case)
        kind = category(expected, got)
        if kind and tolerated(sqlglot, case, expected, got):
            kind = None
        return kind, expected, got

    groups, counts, findings = collections.Counter(), collections.defaultdict(collections.Counter), []
    for source, case in work:
        kind, expected, got = difference(case)
        operation, sql, read, write, pretty = case
        counts[read][kind or "same"] += 1
        if not kind:
            continue
        group = (kind, operation, read)
        groups[group] += 1
        found = dict(kind=kind, operation=operation, read=read, write=write, source=source, sql=sql)
        # Shrinking is the slow part: a few examples per kind of failure are enough.
        if groups[group] <= args.examples:
            found["shrunk"] = shrink(sql, lambda s: difference([operation, s, read, write, pretty])[0] == kind)
            _, expected, got = difference([operation, found["shrunk"], read, write, pretty])
        findings.append(found | {"sqlglot": expected, "ferrosql": got})

    for dialect, found in counts.items():
        total = sum(found.values())
        detail = ", ".join(f"{k} {v}" for k, v in found.most_common() if k != "same")
        print(f"{dialect or '(base)':<12} {found['same']:>5}/{total:<5} same  {detail}")
    with out_path.open("w", encoding="utf-8") as out:
        out.writelines(json.dumps(found) + "\n" for found in findings)
    shrunk = [] if private else [f for f in findings if "shrunk" in f]
    for f in shrunk[: args.show]:
        print(f"\n{f['kind']} {f['operation']} {f['read'] or '(base)'} -> {f['write'] or '(base)'}: {f['shrunk']!r}")
        print(f"  sqlglot : {str(f['sqlglot'][1:])[:200]}\n  ferrosql: {str(f['ferrosql'][1:])[:200]}")
    print(f"\n{len(findings)} differences, written to {out_path}")
    sys.exit(bool(findings))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("checkout", type=pathlib.Path)
    parser.add_argument("--count", type=int, default=50, help="inputs per source and dialect")
    parser.add_argument("--seed", type=int, default=0)
    parser.add_argument("--dialects", help="comma separated; default: all")
    parser.add_argument(
        "--examples", type=int, default=1, help="shrunk examples per failure kind, operation and read dialect"
    )
    parser.add_argument("--show", type=int, default=10)
    parser.add_argument("--out", type=pathlib.Path, help="findings file; default: target/ or beside the corpus")
    corpus_from_env = os.environ.get("FERROSQL_PRIVATE_CORPUS")
    parser.add_argument("--private", type=pathlib.Path, default=corpus_from_env, help="directory of private .sql")
    compare(parser.parse_args())


if __name__ == "__main__":
    if sys.argv[1:] == ["--worker"]:
        serve()
    else:
        # the port iterates sqlglot's sets in the order of hash seed 0
        if os.environ.get("PYTHONHASHSEED") != "0":
            os.execve(sys.executable, [sys.executable, *sys.argv], os.environ | {"PYTHONHASHSEED": "0"})
        main()
