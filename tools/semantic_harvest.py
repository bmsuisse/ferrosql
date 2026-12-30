"""Translate the engines' own examples and compare what the other engine returns.

    uv run --group semantics python tools/semantic_harvest.py             fail on a new failure
    uv run --group semantics python tools/semantic_harvest.py --update    accept what fails now
    uv run --group semantics python tools/semantic_harvest.py --show N    print N failures with their SQL

Sources                                                      Expected result
  databricks  `> SELECT ...;` on the function reference pages   the one printed there
  spark       the same from `DESCRIBE FUNCTION EXTENDED`        the one printed there
  spark-columns  those calls with columns and a NULL row        what Spark returns
  duckdb      `duckdb_functions()` examples                     what DuckDB returns
  duckdb-tests  `test/sql/function` of DuckDB, at the pin       what DuckDB returns (its tests assert it)

Downloads are data: only a single SELECT without tables or calls that reach outside runs, DuckDB
with external access off. An order dependent aggregate without\n`ORDER BY` is left out: its result varies. Nothing downloaded is committed: `harvest_known.jsonl` holds a hash, the
source and the function of each failure. Downloads are kept in target/semantics-docs; delete a
page there, or the directory, to read it again.
"""

import collections
import concurrent.futures
import hashlib
import html
import json
import logging
import math
import re
import subprocess
import sys

import ferrosql
import semantic_catalogue
import semantics
from ferrosql import expressions as exp
from semantic_runner import Engines, outcome

KNOWN = semantics.DATA / "harvest_known.jsonl"
CACHE = semantics.ROOT / "target/semantics-docs"
# Reaches outside the engine, or differs from run to run.
UNSAFE = re.compile(
    r"\b(reflect|java_method|try_reflect|read_\w+|\w+_scan|glob|getenv|http_\w+|load\w*|install|attach|copy|secret\w*"
    r"|ai_\w+|remote_query|rand\w*|uuid\w*|shuffle|uniform|now|today|current_\w+|cur(date|time)|localtime\w*"
    r"|get_current\w*|transaction_timestamp|gen_random\w*|nextval|monotonically\w*|spark_partition_id|input_file\w*"
    r"|version|user|session_user|setseed|sleep\w*|error|raise_error)\b",
    re.I,
)
# Their result depends on the order the engine happens to read rows in.
UNORDERED = re.compile(
    r"\b(collect_list|collect_set|array_agg|list|string_agg|listagg|group_concat|first|first_value|last|last_value"
    r"|any_value|arbitrary|mode|approx_top_k)\s*\(",
    re.I,
)
ORDERED = re.compile(r"\bORDER\s+BY\b", re.I)


def safe(sql, dialect):
    """The single read-only SELECT in `sql`, parsed, else None."""
    if len(sql) > 2000 or UNSAFE.search(sql) or UNORDERED.search(sql) and not ORDERED.search(sql):
        return None
    try:
        statements = ferrosql.parse(sql, read=dialect)
    except Exception:
        return None
    if len(statements) != 1 or not isinstance(statements[0], (exp.Select, exp.SetOperation)):
        return None
    tree = statements[0]
    ctes = {cte.alias_or_name for cte in tree.find_all(exp.CTE)}
    for table in tree.find_all(exp.Table):
        if isinstance(table.this, exp.Identifier) and table.name not in ctes:
            return None
    if tree.find(exp.Into, exp.Command):
        return None
    return tree


def printed(text):
    """(query, result lines) for every `> SELECT ...;` of an example block."""
    for block in re.split(r"^\s*> ", text, flags=re.M)[1:]:
        query, end, rest = block.partition(";\n")
        if not end or not query.lstrip().upper().startswith(("SELECT", "WITH", "VALUES")):
            continue
        lines = []
        for line in rest.split("\n"):
            if not line.strip() or line.lstrip().startswith(("--", "Examples", "Since", "Note")):
                break
            lines.append(line)
        if lines:
            yield query.strip(), lines


def page(url):
    path = CACHE / "pages" / url.rsplit("/", 1)[1]
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(semantic_catalogue.fetch(url), encoding="utf-8")
    text = path.read_text(encoding="utf-8")
    blocks = []
    for block in re.findall(r"<pre[^>]*>(.*?)</pre>", text, re.S):
        block = re.sub(r"<br\s*/?>", "\n", block)
        blocks.append(html.unescape(re.sub(r"<[^>]+>", "", block)))
    return blocks


def databricks_examples():
    urls = sorted({entry["url"] for entry in semantic_catalogue.load("databricks")["functions"].values()})
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        for url, blocks in zip(urls, pool.map(page, urls)):
            for block in blocks:
                for query, expected in printed(block + "\n"):
                    yield url, url.rsplit("/", 1)[1], query, expected


def spark_examples(spark):
    for name in sorted(semantic_catalogue.load("spark")["functions"]):
        if re.fullmatch(r"\w+", name):
            rows = spark.sql(f"DESCRIBE FUNCTION EXTENDED {name}").collect()
            for query, expected in printed("\n".join(row[0] for row in rows) + "\n"):
                yield f"DESCRIBE FUNCTION EXTENDED {name}", name, query, expected


def duckdb_examples():
    from semantic_sweep import signatures

    for name, (_, _, _, examples) in signatures().items():
        for example in examples:
            yield "duckdb_functions()", name, f"SELECT {example}"


def duckdb_tests(version):
    """The `query` blocks of DuckDB's function tests that need no table."""
    checkout = CACHE / f"duckdb-{version}"
    if not checkout.exists():
        git = ["git", "clone", "-q", "--depth", "1", "--filter=blob:none", "--sparse", "--branch", f"v{version}"]
        subprocess.run([*git, "https://github.com/duckdb/duckdb", checkout], check=True)
        subprocess.run(["git", "-C", checkout, "sparse-checkout", "set", "test/sql/function"], check=True)
    for path in sorted((checkout / "test/sql/function").rglob("*.test")):
        relative = path.relative_to(checkout).as_posix()
        source = f"https://github.com/duckdb/duckdb/blob/v{version}/{relative}"
        for sql in re.findall(r"^query [^\n]*\n(.*?)^----$", path.read_text(errors="replace"), re.M | re.S):
            sql = sql.strip().rstrip(";")
            # "${...}" and friends are the test runner's variables
            if "${" not in sql:
                yield source, path.stem, sql


def text(value, nested=False):
    """A DuckDB value as Spark prints it."""
    if value is None:
        return "NULL" if not nested else "null"
    if isinstance(value, bool):
        return str(value).lower()
    if isinstance(value, list):
        return "[" + ",".join(text(item, True) for item in value) + "]"
    if isinstance(value, dict):
        return "{" + ",".join(f"{text(k, True)}:{text(v, True)}" for k, v in value.items()) + "}"
    if isinstance(value, tuple):
        return "{" + ",".join(text(item, True) for item in value) + "}"
    if isinstance(value, float) and not math.isfinite(value):
        return "NaN" if math.isnan(value) else "Infinity" if value > 0 else "-Infinity"
    return str(value)


def squeezed(line):
    """Spaces, the case of NULL, the quotes around a nested string and the arrow of a map are spelling."""
    return re.sub(r'["\s]+', "", line).replace("->", ":").replace("NULL", "null")


def matches(rows, expected):
    got = [squeezed("".join(map(text, row))) for row in rows]
    want = [squeezed(line) for line in expected]
    # a struct may be printed with or without its field names
    if sorted(got) in (sorted(want), sorted(re.sub(r"(?<=[{,])\w+:", "", line) for line in want)):
        return True
    try:
        pairs = zip(got, want, strict=True)
        return all(math.isclose(float(a), float(b), rel_tol=1e-12) for a, b in pairs)
    except ValueError:
        return False


def against_printed(engines, sql, expected):
    """(status, reason) of the translation to DuckDB, against the documented result."""
    try:
        there = ferrosql.transpile(sql, read="databricks", write="duckdb", unsupported_level=ferrosql.ErrorLevel.IGNORE)
    except Exception as error:
        return "refused", str(error)
    if safe(there[0], "duckdb") is None:
        return "not-testable", "the translation reads a table or calls outside"
    status, value = engines.run("duckdb", there[0])
    if status == "error":
        return "target-error", value
    if matches(value, expected):
        return "same", ""
    return "known-different", f"documented {expected[:2]}, DuckDB gives {value[:2]!r}"[:200]


def with_columns(tree):
    """The call of a one column SELECT with its literal arguments as columns over a row and a NULL row."""
    if not isinstance(tree, exp.Select) or len(tree.selects) != 1 or tree.args.get("from_"):
        return None
    tree = tree.copy()
    call = tree.selects[0].unalias()
    literals = [node for node in call.args.values() if isinstance(node, exp.Literal)]
    literals += [node for node in call.args.get("expressions") or [] if isinstance(node, exp.Literal)]
    if not literals:
        return None
    values = [node.sql("databricks") for node in literals]
    for number, node in enumerate(literals):
        node.replace(exp.column(f"c{number}"))
    names = ", ".join(f"c{number}" for number in range(len(values)))
    return f"{tree.sql('databricks')} FROM VALUES ({', '.join(values)}), ({', '.join('NULL' for _ in values)}) AS t({names})"


def run():
    """(source kind, source, function, sql, expected, status, reason) for every example that could run."""
    engines = Engines()

    def engine_case(kind, direction, source, name, sql):
        status, reason = outcome(engines, {"direction": direction, "sql": sql})
        return kind, source, name, sql, [], status, reason

    for kind, examples in (("databricks", databricks_examples()), ("spark", spark_examples(engines.spark))):
        for source, name, sql, expected in examples:
            tree = safe(sql, "databricks")
            if tree is None:
                continue
            yield kind, source, name, sql, expected, *against_printed(engines, sql, expected)
            if kind == "spark" and (columns := with_columns(tree)) and safe(columns, "databricks"):
                yield engine_case("spark-columns", "databricks->duckdb", source, name, columns)
    for kind, examples in (("duckdb", duckdb_examples()), ("duckdb-tests", duckdb_tests(engines.duck_version))):
        for source, name, sql in examples:
            if safe(sql, "duckdb"):
                yield engine_case(kind, "duckdb->databricks", source, name, sql)


def main():
    logging.disable(logging.CRITICAL)
    totals, failures = collections.defaultdict(collections.Counter), {}
    for kind, source, name, sql, expected, status, reason in run():
        totals[kind][status] += 1
        if status in ("known-different", "target-error", "refused"):
            key = hashlib.sha256(json.dumps([kind, sql, expected]).encode()).hexdigest()[:12]
            entry = {"id": key, "kind": kind, "function": name, "status": status, "source": source}
            failures[key] = entry, sql, reason
    for kind, counts in totals.items():
        print(f"{kind}: {dict(counts)}")
    old = [json.loads(line) for line in KNOWN.read_text().splitlines()] if KNOWN.exists() else []
    known = {entry["id"]: entry["status"] for entry in old}
    if "--show" in sys.argv:
        for entry, sql, reason in list(failures.values())[: int(sys.argv[sys.argv.index("--show") + 1])]:
            print(f"{entry['kind']} {entry['function']}: {sql[:120]} | {reason[:160]}")
    if "--update" in sys.argv:
        lines = sorted((entry for entry, _, _ in failures.values()), key=lambda e: (e["kind"], e["function"], e["id"]))
        KNOWN.write_text("".join(json.dumps(entry) + "\n" for entry in lines))
        return
    # a loud failure which became a wrong result is new too
    new = [
        found
        for key, found in failures.items()
        if key not in known or found[0]["status"] == "known-different" != known[key]
    ]
    for entry, sql, reason in new[:50]:
        print(f"NEW {entry['kind']} {entry['function']} ({entry['source']}): {sql[:120]} | {reason[:160]}")
    print(f"{len(failures)} failures, {len(new)} new, {len(known.keys() - failures.keys())} gone")
    sys.exit(bool(new))


if __name__ == "__main__":
    main()
