"""Extract SQL statements from other engines' test suites, to compare the port with sqlglot.

    python3 -I tools/corpus.py <output directory outside this repository> [--sources spark,duckdb]

Each source is a shallow sparse clone of one pinned commit under <output>/src. It is read as data;
nothing in it is run. <output>/<source>.jsonl gets one line per distinct statement:
{"dialect": <sqlglot dialect>, "sql": <one statement>, "source": <path in the repository:line>}

The splitter knows quotes, comments, dollar quoting, psql commands and inline data, not procedural
blocks: a `BEGIN ... END` body is cut at its semicolons. Both parsers get the same pieces.
"""

import argparse
import json
import os
import pathlib
import re
import subprocess
import sys

# name: repository, commit, test files[, sqlglot dialect if it is not the name]. Licences checked: Apache-2.0,
# except sqllogictest (the user picks BSD, MIT, CC0 or GPL; we pick MIT).
SOURCES = {
    "clickhouse": ("ClickHouse/ClickHouse", "d51af03dc58dae38188e6fdde860180a3c403aad", ["tests/queries/0_stateless/*.sql"]),
    "postgres": ("postgres/postgres", "1e03d6cf85d296bfad1a2d2c11334aa51b6071f9", ["src/test/regress/sql/*.sql", "contrib/*/sql/*.sql"]),
    "duckdb": ("duckdb/duckdb", "2161b12f980ac529891d87f33a34dba8895fec4e", ["test/**/*.test"]),
    "spark": ("apache/spark", "f5285dc01923ec5b6260b20c39e8f066825e0c20", ["sql/core/src/test/resources/sql-tests/inputs/**/*.sql"]),
    "sqlparser-rs": ("apache/datafusion-sqlparser-rs", "0238f5fe6215e80e00afca51994b565d2d805f0c", ["tests/**/*.rs"], ""),
    "trino": ("trinodb/trino", "d80450b78c84d18e8392016c3c49addee034a6e0",
              ["**/src/test/**/*.java", "**/src/test/**/*.sql", "testing/**/*.java", "testing/**/*.sql"]),
    "presto": ("prestodb/presto", "77b99652ca47781c748311ddebb5386fd608850c",
               ["**/src/test/**/*.java", "**/src/test/**/*.sql", "presto-tests/**/*.java"]),
    # The random and index directories are gigabytes of generated repeats: one file of each kind is enough.
    "sqlite-slt": ("gregrahn/sqllogictest", "c93ac416f05635ff5cc490009add936d9753d01d",
                   ["test/*.test", "test/evidence/**/*.test", "test/random/*/slt_good_0.test",
                    "test/index/*/*/slt_good_0.test"], "sqlite"),
    "datafusion": ("apache/datafusion", "3a99ec215857ed0657bd5ad551ca1e653a790785",
                   ["datafusion/sqllogictest/test_files/**/*.slt"], ""),
    "risingwave": ("risingwavelabs/risingwave", "397d48bdcbb1646162f45c6a860f8a371a081e3e",
                   ["e2e_test/**/*.slt", "e2e_test/**/*.slt.part"], "postgres"),
    "hive": ("apache/hive", "8abf4667e4e8d597c842ddd67b7906104d9551aa", ["ql/src/test/queries/**/*.q"]),
    "starrocks": ("StarRocks/starrocks", "d19a56bbfca6e06dc6d1198a05bce54e4df83a30", ["test/sql/*/T/*"]),
    "tidb": ("pingcap/tidb", "e25fbf9afd3737bff169c03e574b180b753108d9", ["tests/integrationtest/t/**/*.test"], "mysql"),
}

ESCAPED = r"""'(?:[^'\\]|\\.|'')*'|"(?:[^"\\]|\\.|"")*\""""
PLAIN = r"""(?<![\w$])[eE]'(?:[^'\\]|\\.|'')*'|'[^']*'|"[^"]*\""""
DOLLAR = r"(?<![\w$])(?P<tag>\$(?:[A-Za-z_]\w*)?\$).*?(?P=tag)"
INLINE_DATA = r"(?<![.\w])(?<!INTO )(?P<data>FORMAT[ \t]+(?!Values\b)\w+)"

# dialect: quoted text, extra comment, extra token
LEXICON = {
    "clickhouse": (f"{ESCAPED}|{DOLLAR}", r"|#[ !][^\n]*", "|" + INLINE_DATA),
    "postgres": (f"{PLAIN}|{DOLLAR}", "", r"|(?P<meta>\\;|\\[^\n]*)"),
    "duckdb": (f"{PLAIN}|{DOLLAR}", "", ""),
    "spark": (ESCAPED, "", ""),
    "trino": (PLAIN, "", ""),
    "presto": (PLAIN, "", ""),
    "sqlite": (PLAIN, "", ""),
    "": (PLAIN, "", ""),
    "hive": (ESCAPED, "", ""),
    "starrocks": (ESCAPED, "", ""),
    "mysql": (ESCAPED, r"|#[^\n]*", ""),
}
TOKENS = {
    dialect: re.compile(
        rf"(?P<comment>--[^\n]*{comment}|/\*)|(?P<quoted>{quoted}|`[^`]*`)|(?P<end>;){extra}|(?P<word>\w+|[^\s\w])",
        re.S | re.I,
    )
    for dialect, (quoted, comment, extra) in LEXICON.items()
}
BLOCK = re.compile(r"/\*|\*/")
COPY_STDIN = re.compile(r"COPY\b.*\bFROM\s+STDIN\b", re.S | re.I)
END_OF_COPY = re.compile(r"^\\\.[ \t]*$", re.M)
BLANK = re.compile(r"\n[ \t\r]*\n")
RECORD = re.compile(r"(statement|query)\b")


SQLPARSER_DIALECTS = {
    d: d for d in ("bigquery", "clickhouse", "databricks", "duckdb", "hive", "mysql", "oracle", "postgres",
                   "redshift", "snowflake", "sqlite", "teradata")
} | {"mssql": "tsql", "spark": "spark"}


def after_block_comment(text, pos):
    """The position after the block comment opened just before `pos`; comments nest."""
    depth = 1
    for mark in BLOCK.finditer(text, pos):
        depth += 1 if mark[0] == "/*" else -1
        if not depth:
            return mark.end()
    return len(text)


def split(text, dialect):
    """Yields (line, statement), without the comments around it and without its semicolon."""
    pos, start, end = 0, None, 0
    while True:
        token = TOKENS[dialect].search(text, pos)
        kind = token.lastgroup if token else None
        if kind == "comment":
            pos = after_block_comment(text, token.end()) if token[0] == "/*" else token.end()
            continue
        if kind in ("quoted", "word"):
            start = token.start() if start is None else start
            pos = end = token.end()
            continue
        resume = token.end() if token else len(text)
        if kind == "data" and start is not None and text[start : start + 6].upper() == "INSERT":
            end = resume
            if not text[resume:].lstrip(" \t").startswith(";"):
                blank = BLANK.search(text, resume)
                resume = blank.end() if blank else len(text)
        elif kind == "data":
            start = token.start() if start is None else start
            pos = end = resume
            continue
        if start is not None:
            statement = text[start:end]
            yield text.count("\n", 0, start) + 1, statement
            if dialect == "postgres" and COPY_STDIN.match(statement):
                done = END_OF_COPY.search(text, resume)
                resume = done.end() if done else len(text)
        if kind == "meta" and COPY_STDIN.match(token[0], 1):
            done = END_OF_COPY.search(text, resume)
            resume = done.end() if done else len(text)
        if not token:
            return
        pos, start = resume, None


def sqllogictest(text, dialect="duckdb"):
    """Yields (line, statement) from the `statement` and `query` records of a .test or .slt file."""
    lines = text.split("\n")
    number = 0
    while number < len(lines):
        record = RECORD.match(lines[number])
        number += 1
        if not record:
            continue
        first = number
        while number < len(lines) and lines[number].strip() and lines[number].rstrip() != "----":
            number += 1
        block = "\n".join("" if line.startswith("#") else line for line in lines[first:number])
        for line, statement in split(block, dialect):
            # `${i}` is a loop variable of the test runner, not SQL.
            if "${" not in statement:
                yield first + line, statement
        # Expected results run to the next blank line.
        while number < len(lines) and lines[number].strip():
            number += 1


# SQL embedded in the string literals of Rust and Java tests.
HOST_TOKENS = {
    ".rs": re.compile(
        r'(?P<skip>//[^\n]*|/\*.*?\*/|\'(?:[^\'\\\n]|\\[^\n\']+)\')|(?<![\w])b?r(?P<h>#*)"(?P<raw>.*?)"(?P=h)'
        r'|"(?P<str>(?:[^"\\]|\\.)*)"|(?P<other>\w+|\S)',
        re.S,
    ),
    ".java": re.compile(
        r'(?P<skip>//[^\n]*|/\*.*?\*/|\'(?:[^\'\\\n]|\\[^\n\']+)\')|"""[ \t]*\n(?P<raw>(?:[^\\]|\\.)*?)"""'
        r'|"(?P<str>(?:[^"\\\n]|\\.)*)"|(?P<other>\w+|\S)',
        re.S,
    ),
}
HOST_ESCAPE = re.compile(r"\\(?:\r?\n[ \t\r\n]*|u\{?([0-9a-fA-F]{1,6})\}?|(.))", re.S)
ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "0": "\0", "b": "\b", "f": "\f", "s": " "}
STARTS_LIKE_SQL = re.compile(
    r"[\s(]*(SELECT|WITH|INSERT|UPDATE|DELETE|MERGE|CREATE|ALTER|DROP|TRUNCATE|GRANT|REVOKE|DENY|EXPLAIN|ANALYZE|"
    r"SHOW|DESCRIBE|DESC|USE|SET|RESET|VALUES|TABLE|CALL|COMMIT|ROLLBACK|BEGIN|START|PREPARE|EXECUTE|DEALLOCATE|"
    r"COPY|COMMENT|REFRESH|DECLARE|FETCH|OPEN|CLOSE|PRAGMA|ATTACH|DETACH|LOAD|CACHE|UNCACHE|OPTIMIZE|VACUUM|LOCK|"
    r"UNLOAD|REPLACE|KILL|FLUSH|PRINT|IF|WHILE|RAISERROR|THROW|LISTEN|NOTIFY|FROM|PIVOT|UNPIVOT|SUMMARIZE)\b[\s(*]+\S",
    re.I,
)


def unescape(text):
    def one(match):
        if match[1]:
            return chr(int(match[1], 16)) if int(match[1], 16) < 0x110000 else match[0]
        return "" if match[2] is None else ESCAPES.get(match[2], match[2])

    return HOST_ESCAPE.sub(one, text)


def literals(text, suffix):
    """Yields (line, statement) from the string literals that start like SQL; `"a" + "b"` is one literal."""
    parts, start, joining = [], 0, False
    for token in HOST_TOKENS[suffix].finditer(text + "\n;"):
        kind = token.lastgroup
        if kind == "skip":
            continue
        if kind == "other" and token[0] == "+" and parts and suffix == ".java":
            joining = True
            continue
        if parts and not (joining and kind in ("str", "raw")):
            joined = "".join(parts).strip().rstrip(";").rstrip()
            if STARTS_LIKE_SQL.match(joined):
                yield text.count("\n", 0, start) + 1, joined
            parts = []
        joining = False
        if kind in ("str", "raw"):
            start = start if parts else token.start()
            body = token[kind]
            parts.append(unescape(body) if kind == "str" or suffix == ".java" else body)


def git(directory, *args):
    subprocess.run(["git", "-C", str(directory), *args], check=True, env=os.environ | {"GIT_LFS_SKIP_SMUDGE": "1"})


def fetch(directory, repository, commit, patterns):
    if not (directory / ".git").exists():
        directory.mkdir(parents=True, exist_ok=True)
        git(directory, "init", "-q")
        git(directory, "remote", "add", "origin", f"https://github.com/{repository}.git")
    git(directory, "sparse-checkout", "set", "--no-cone", *("/" + p for p in patterns))
    git(directory, "fetch", "-q", "--depth", "1", "--filter=blob:none", "origin", commit)
    git(directory, "checkout", "-q", "--detach", commit)


def extract(directory, dialect, patterns, output):
    seen, files, undecodable = set(), 0, 0
    with output.open("w", encoding="utf-8") as out:
        for path in sorted({p for pattern in patterns for p in directory.glob(pattern)}):
            if path.is_symlink() or not path.is_file():
                continue
            files += 1
            text = path.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n")
            name = path.relative_to(directory).as_posix()
            if path.suffix in HOST_TOKENS:
                found = literals(text, path.suffix)
            elif name.startswith("tests/integrationtest/"):  # mysqltest: `--` lines are runner directives
                found = split(re.sub(r"(?m)^[ \t]*--.*$", "", text), dialect)
            elif path.suffix in (".test", ".slt", ".part"):
                found = sqllogictest(text, dialect)
            else:
                found = split(text, dialect)
            # sqlparser-rs names one test file per dialect.
            file_dialect = SQLPARSER_DIALECTS.get(path.stem.removeprefix("sqlparser_"), dialect)
            if not name.startswith("tests/sqlparser_"):
                file_dialect = dialect
            for line, statement in found:
                if "\ufffd" in statement or re.search("[\ud800-\udfff]", statement):
                    undecodable += 1
                elif (file_dialect, statement) not in seen:
                    seen.add((file_dialect, statement))
                    case = {"dialect": file_dialect, "sql": statement, "source": f"{name}:{line}"}
                    out.write(json.dumps(case, ensure_ascii=False) + "\n")
    print(f"{output.stem}: {len(seen)} statements from {files} files, {undecodable} not UTF-8 skipped -> {output}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("output", type=pathlib.Path)
    parser.add_argument("--sources", default=",".join(SOURCES))
    args = parser.parse_args()
    output = args.output.resolve()
    if any((parent / ".git").exists() for parent in (output, *output.parents)):
        sys.exit("the output directory must be outside any repository")
    for name in args.sources.split(","):
        repository, commit, patterns, *dialect = SOURCES[name]
        directory = output / "src" / name
        fetch(directory, repository, commit, patterns)
        extract(directory, dialect[0] if dialect else name, patterns, output / f"{name}.jsonl")


if __name__ == "__main__":
    main()
