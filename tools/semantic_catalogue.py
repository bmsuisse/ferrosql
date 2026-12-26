"""The functions each engine has, from the engine itself or the Databricks documentation index.

    python tools/semantic_catalogue.py build [duckdb] [spark] [databricks]
    python tools/semantic_catalogue.py check              DuckDB and Spark match the files
    python tools/semantic_catalogue.py missing NAME ...   which dialects lack NAME

`databricks` reads the web, so it is not part of `check`; its date changes only with its content.
"""

import datetime
import html
import json
import re
import sys
import urllib.request

from semantics import DATA

FILES = DATA / "catalogues"
DOCS = "https://docs.databricks.com"
INDEX = f"{DOCS}/aws/en/sql/language-manual/sql-ref-functions-builtin-alpha"
LINK = re.compile(r"<a [^>]*href=\"?(/aws/en/sql/language-manual/functions/\w+)\"?[^>]*>(.*?)</a>", re.S)


def duckdb_functions():
    from semantic_runner import duckdb_connection

    connection = duckdb_connection()
    rows = connection.execute(
        "SELECT function_name, function_type, alias_of, parameter_types, varargs FROM duckdb_functions()"
        " WHERE function_type <> 'pragma' AND NOT starts_with(function_name, '__') ORDER BY ALL"
    ).fetchall()
    functions = {}
    for name, kind, alias, types, varargs in rows:
        entry = functions.setdefault(name.lower(), {"kind": kind, "aliases": [], "signatures": []})
        signature = list(types) + ([f"{varargs}..."] if varargs else [])
        if signature not in entry["signatures"]:
            entry["signatures"].append(signature)
        if alias and alias.lower() != name.lower():
            entry["aliases"] = sorted({*entry["aliases"], alias.lower()})
    return {"version": connection.execute("SELECT version()").fetchone()[0].lstrip("v"), "functions": functions}


def spark_functions():
    from semantic_runner import spark_session

    spark = spark_session()
    functions, classes = {}, {}
    for (name,) in spark.sql("SHOW SYSTEM FUNCTIONS").collect():
        quoted = name if re.fullmatch(r"\w+", name) else f"`{name}`"
        try:
            text = "\n".join(row[0] for row in spark.sql(f"DESCRIBE FUNCTION {quoted}").collect())
        except Exception:
            text = ""
        cls = match[1] if (match := re.search(r"Class: (\S+)", text)) else ""
        kind = next((k for k in ("aggregate", "window", "generator") if f".{k}" in cls.lower()), "scalar")
        functions[name.lower()] = {"kind": kind, "aliases": []}
        if cls:
            classes.setdefault(cls, []).append(name.lower())
    for names in classes.values():
        for name in names:
            functions[name]["aliases"] = sorted(set(names) - {name})
    return {"version": spark.version, "functions": functions}


def fetch(url):
    request = urllib.request.Request(url, headers={"User-Agent": "ferrosql-semantics"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return response.read().decode("utf-8", "replace")


def databricks_index():
    """name -> (kind, page) for every function page the index links."""
    functions = {}
    for path, label in LINK.findall(fetch(INDEX)):
        names = re.findall(r"<code[^>]*>(.*?)</code>", label)
        kind = re.sub(r"<[^>]+>|\(.*?\)", " ", re.sub(r"<code[^>]*>.*?</code>", " ", label))
        for name in names:
            name = html.unescape(re.sub(r"<[^>]+>", "", name)).lower()
            functions.setdefault(name, {"kind": " ".join(kind.split()) or "function", "url": DOCS + path})
    if len(functions) < 500:
        sys.exit(f"only {len(functions)} names at {INDEX}: has the page changed?")
    return {"source": INDEX, "functions": functions}


BUILD = {"duckdb": duckdb_functions, "spark": spark_functions, "databricks": databricks_index}


def load(engine):
    path = FILES / f"{engine}.json"
    return json.loads(path.read_text(encoding="utf-8")) if path.exists() else None


def text(catalogue):
    """One function per line, so that a change reads as a change."""
    head = {key: value for key, value in catalogue.items() if key != "functions"}
    lines = [
        f"{json.dumps(name)}: {json.dumps(entry, sort_keys=True)}"
        for name, entry in sorted(catalogue["functions"].items())
    ]
    body = ",\n".join(lines)
    return f'{json.dumps(head)[:-1]}, "functions": {{\n{body}\n}}}}\n'


def build(engine):
    catalogue = BUILD[engine]()
    if engine == "databricks":
        old = load(engine)
        same = old and old["functions"] == catalogue["functions"]
        catalogue["date"] = old["date"] if same else datetime.date.today().isoformat()
    return text(catalogue)


def missing(name):
    """The engines whose catalogue does not have `name`."""
    return [engine for engine in BUILD if name.lower() not in load(engine)["functions"]]


def main():
    command, names = (sys.argv[1:2] or [""])[0], sys.argv[2:]
    if command == "build":
        FILES.mkdir(exist_ok=True)
        for engine in names or BUILD:
            (FILES / f"{engine}.json").write_text(build(engine), encoding="utf-8")
    elif command == "check":
        stale = [e for e in ("duckdb", "spark") if build(e) != (FILES / f"{e}.json").read_text(encoding="utf-8")]
        if stale:
            sys.exit(f"catalogues differ from the engines, run build: {', '.join(stale)}")
    elif command == "missing":
        for name in names:
            print(f"{name}: missing in {', '.join(missing(name)) or 'none'}")
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
