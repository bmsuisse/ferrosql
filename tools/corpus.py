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

# name (also the sqlglot dialect): repository, commit, test files
SOURCES = {
    "clickhouse": ("ClickHouse/ClickHouse", "d51af03dc58dae38188e6fdde860180a3c403aad", ["tests/queries/0_stateless/*.sql"]),
    "postgres": ("postgres/postgres", "1e03d6cf85d296bfad1a2d2c11334aa51b6071f9", ["src/test/regress/sql/*.sql", "contrib/*/sql/*.sql"]),
    "duckdb": ("duckdb/duckdb", "2161b12f980ac529891d87f33a34dba8895fec4e", ["test/**/*.test"]),
    "spark": ("apache/spark", "f5285dc01923ec5b6260b20c39e8f066825e0c20", ["sql/core/src/test/resources/sql-tests/inputs/**/*.sql"]),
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


def sqllogictest(text):
    """Yields (line, statement) from the `statement` and `query` records of a .test file."""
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
        for line, statement in split(block, "duckdb"):
            # `${i}` is a loop variable of the test runner, not SQL.
            if "${" not in statement:
                yield first + line, statement
        # Expected results run to the next blank line.
        while number < len(lines) and lines[number].strip():
            number += 1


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
            found = sqllogictest(text) if path.suffix == ".test" else split(text, dialect)
            for line, statement in found:
                if "\ufffd" in statement:
                    undecodable += 1
                elif statement not in seen:
                    seen.add(statement)
                    case = {"dialect": dialect, "sql": statement, "source": f"{name}:{line}"}
                    out.write(json.dumps(case, ensure_ascii=False) + "\n")
    print(f"{dialect}: {len(seen)} statements from {files} files, {undecodable} not UTF-8 skipped -> {output}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("output", type=pathlib.Path)
    parser.add_argument("--sources", default=",".join(SOURCES))
    args = parser.parse_args()
    output = args.output.resolve()
    if any((parent / ".git").exists() for parent in (output, *output.parents)):
        sys.exit("the output directory must be outside any repository")
    for name in args.sources.split(","):
        repository, commit, patterns = SOURCES[name]
        directory = output / "src" / name
        fetch(directory, repository, commit, patterns)
        extract(directory, name, patterns, output / f"{name}.jsonl")


if __name__ == "__main__":
    main()
