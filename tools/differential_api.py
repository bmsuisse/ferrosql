"""Compare the API of the port with the real sqlglot, beyond SQL text.

    python3 tools/differential_api.py <sqlglot checkout> [--seed 0] [--count 100] [--areas diff,serde]

Optimizer passes (alone and as a pipeline), schema, subclass overrides, AST metadata and mutation,
serde, diff, lineage, numeric boundaries, deep trees, errors and warnings. The cases are seeded and
the expected values come from sqlglot at run time. Each library runs in its own worker process and
executes the same code against `import sqlglot`; the port through the stand-in its tests use.
Where sqlglot itself crashes (an internal Python error or its recursion limit), the port only must
not crash too (AGENTS.md): these are counted, not reported. Exits 1 if anything differs.
"""

import argparse
import collections
import json
import logging
import os
import pathlib
import pickle
import random
import re
import sys
import warnings

from build import build
from differential import Worker

ROOT = pathlib.Path(__file__).resolve().parents[1]
STAND_IN = ROOT / "tests/compat"
# What sqlglot raises only when it breaks, not to reject input.
CRASHES = ("AttributeError", "KeyError", "IndexError", "TypeError", "AssertionError", "RecursionError",
           "UnboundLocalError")  # fmt: skip
BROKEN = ("Crash", "Timeout", "PanicException")
DIALECTS = ["", "duckdb", "tsql", "postgres", "bigquery", "snowflake", "spark", "mysql", "clickhouse"]
SCHEMA = {
    "x": {"a": "INT", "b": "INT", "s": "TEXT", "d": "DATE"},
    "y": {"b": "INT", "c": "BIGINT", "t": "VARCHAR", "ts": "TIMESTAMP"},
    "z": {"a": "DECIMAL(10, 2)", "c": "DOUBLE", "f": "BOOLEAN"},
}
PASSES = """qualify pushdown_projections normalize unnest_subqueries pushdown_predicates optimize_joins
eliminate_subqueries merge_subqueries eliminate_joins eliminate_ctes quote_identifiers annotate_types
canonicalize simplify isolate_table_selects normalize_identifiers qualify_tables qualify_columns""".split()


# Random input. Queries are over SCHEMA, so that the optimizer has something to resolve.

NUMBERS = ["0", "1", "2", "-1", "0.5", "1.0", "1e3", "1e-7", "100.00", "0.1", "9223372036854775807",
           "-9223372036854775808", "18446744073709551616", "340282366920938463463374607431768211456",
           "99999999999999999999999999999.999999999999999999", "1e400", "1E-400", "007"]  # fmt: skip
STRINGS = ["'s'", "''", "'2024-01-31'", "'2024-13-01'", "'a%'", "'é'", "'1'"]


def scalar(rng, columns, depth=0):
    if depth > 2 or rng.random() < 0.45:
        return rng.choice([rng.choice(columns)] * 5 + [rng.choice(NUMBERS[:9]), rng.choice(STRINGS), "NULL", "TRUE"])
    inner = lambda: scalar(rng, columns, depth + 1)
    return rng.choice(
        [
            lambda: f"{inner()} {rng.choice('+ - * / %'.split())} {inner()}",
            lambda: f"({predicate(rng, columns, depth + 1)})",
            lambda: f"CAST({inner()} AS {rng.choice(['INT', 'TEXT', 'DATE', 'DECIMAL(10, 2)', 'BOOLEAN'])})",
            lambda: f"COALESCE({inner()}, {inner()})",
            lambda: f"CASE WHEN {predicate(rng, columns, depth + 1)} THEN {inner()} ELSE {inner()} END",
            lambda: f"IF({predicate(rng, columns, depth + 1)}, {inner()}, {inner()})",
            lambda: f"CONCAT({inner()}, {inner()})",
            lambda: f"DATE_ADD({inner()}, INTERVAL {rng.randint(-2, 40)} {rng.choice(['DAY', 'MONTH', 'WEEK'])})",
            lambda: f"{rng.choice(['ABS', 'LOWER', 'LENGTH', 'ROUND', 'FLOOR', 'MAX'])}({inner()})",
        ]
    )()


def predicate(rng, columns, depth=0):
    inner = lambda: scalar(rng, columns, depth + 1)
    if depth < 2 and rng.random() < 0.35:
        left, right = predicate(rng, columns, depth + 1), predicate(rng, columns, depth + 1)
        return rng.choice([f"{left} AND {right}", f"{left} OR {right}", f"NOT ({left})"])
    return rng.choice(
        [
            lambda: f"{inner()} {rng.choice('= <> < <= > >='.split())} {inner()}",
            lambda: f"{inner()} IS {rng.choice(['', 'NOT '])}NULL",
            lambda: f"{inner()} {rng.choice(['', 'NOT '])}IN ({inner()}, {inner()})",
            lambda: f"{inner()} BETWEEN {inner()} AND {inner()}",
            lambda: f"{inner()} LIKE {rng.choice(STRINGS)}",
            lambda: rng.choice(["TRUE", "FALSE", "1 = 1", "NULL"]),
        ]
    )()


def query(rng, depth=0):
    """A SELECT over SCHEMA with joins, derived tables, CTEs and subqueries."""
    ctes, sources = [], list(SCHEMA)
    if depth == 0 and rng.random() < 0.3:
        ctes = [f"w AS ({query(rng, 1)})"]
        sources.append("w")
    columns, tables, joins = [], [], []
    for i in range(rng.choice([1, 1, 2, 2, 3])):
        alias = f"q{depth}{i}"
        if depth < 2 and rng.random() < 0.25:
            source, names = f"({query(rng, depth + 1)}) AS {alias}", ["c0", "c1"]
        else:
            table = rng.choice(sources)
            source, names = f"{table} AS {alias}", list(SCHEMA.get(table, {"c0": 0, "c1": 0}))
        own = [f"{alias}.{n}" for n in names] + (names if rng.random() < 0.3 else [])
        columns += own
        if i == 0:
            tables.append(source)
        else:
            kind = rng.choice(["JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN", "CROSS JOIN"])
            on = "" if kind == "CROSS JOIN" else f" ON {predicate(rng, columns, 1)}"
            joins.append(f"{kind} {source}{on}")
    group = rng.random() < 0.2
    projections = [scalar(rng, columns) for _ in range(2)]
    if group:
        projections = [rng.choice(columns), f"{rng.choice(['SUM', 'COUNT', 'MIN', 'AVG'])}({scalar(rng, columns, 2)})"]
    sql = f"SELECT {rng.choice(['', '', 'DISTINCT '])}{projections[0]} AS c0, {projections[1]} AS c1"
    if depth == 0 and rng.random() < 0.2:
        sql = "SELECT *"
    sql += f" FROM {tables[0]} {' '.join(joins)}"
    if rng.random() < 0.5:
        sql += f" WHERE {predicate(rng, columns)}"
    if rng.random() < 0.15:
        inner = rng.choice(["EXISTS (SELECT 1 FROM y WHERE y.b = {0})", "{0} IN (SELECT b FROM y)",
                            "{0} = (SELECT MAX(c) FROM z WHERE z.a = {0})"])  # fmt: skip
        sql += (" AND " if " WHERE " in sql else " WHERE ") + inner.format(rng.choice(columns))
    if group:
        sql += f" GROUP BY {projections[0]}" + (f" HAVING COUNT(*) > {rng.randint(0, 2)}" * (rng.random() < 0.3))
    if rng.random() < 0.15:
        sql += f" ORDER BY c0 {rng.choice(['', 'DESC', 'NULLS LAST'])}"
    if rng.random() < 0.1:
        sql += f" LIMIT {rng.choice(['1', '0', '18446744073709551616'])}"
    if depth == 0 and rng.random() < 0.1:
        sql += f" UNION {rng.choice(['', 'ALL '])}{query(rng, 1)}"
    return f"WITH {', '.join(ctes)} {sql}" if ctes else sql


def case_optimizer(rng):
    name = rng.choice(PASSES + ["optimize"] * 3)
    return [name, query(rng), rng.choice(DIALECTS[:6]), name != "qualify" and rng.random() < 0.8, rng.random() < 0.9]


def case_schema(rng):
    depth = rng.randint(1, 3)
    names = ["t", "T", '"T"', "db", "c", "é", "`q`", "[b]", "a.b"]
    column = lambda: (rng.choice(names), rng.choice(["INT", "text", "DECIMAL(3)", "ARRAY<INT>", "STRUCT<a INT>", "nope"]))

    def nest(level):
        if not level:
            return dict(column() for _ in range(rng.randint(0, 3)))
        return {rng.choice(names): nest(level - 1) for _ in range(rng.randint(1, 2))}

    calls = []
    for _ in range(rng.randint(2, 6)):
        table = ".".join(rng.choice(names[:6]) for _ in range(rng.randint(1, depth + 1)))
        method = rng.choice(["column_names", "get_column_type", "has_column", "add_table", "find", "depth"])
        columns = dict(column() for _ in range(rng.randint(0, 2)))
        calls.append([method, table, rng.choice(names), columns, rng.choice([None, True, False])])
    return [nest(depth), rng.choice(DIALECTS), rng.random() < 0.7, calls]


def case_override(rng):
    kinds = ["transform", "type", "method", "function", "keyword", "tokens", "flag", "parser", "inherit", "errors"]
    return [rng.sample(kinds, rng.randint(1, 3)), query(rng), rng.choice(DIALECTS)]


def case_ast(rng):
    steps = [
        [rng.choice("set append pop replace meta comments copy transform builder flatten arg unnest".split()),
         rng.randrange(1000), scalar(rng, ["a", "t.b"], 1)]  # fmt: skip
        for _ in range(rng.randint(1, 4))
    ]
    return [query(rng), steps]


def case_serde(rng):
    return [query(rng), rng.choice(DIALECTS), rng.choice(["plain", "qualify", "annotate", "meta"])]


def case_diff(rng):
    source = query(rng)
    kind = rng.randrange(4)
    if kind == 0:
        target = query(rng)
    elif kind == 1:
        target = source
    else:
        tokens = re.findall(r"\w+|'[^']*'|.", source)
        for _ in range(rng.randint(1, 3)):
            i = rng.randrange(len(tokens))
            if re.fullmatch(r"q\d\d", tokens[i]):
                continue
            tokens[i] = rng.choice(["a", "b", "1", "2", "+", "-", "AND", "OR", "x", tokens[i]])
        target = "".join(tokens)
    return [source, target, rng.random() < 0.5, rng.random() < 0.2]


def case_lineage(rng):
    sql = query(rng)
    column = rng.choice(["c0", "c1", "a", "b", "nope", None, "C0"])
    sources = {"w": query(rng, 1)} if rng.random() < 0.2 else {}
    return [column, sql, rng.choice(DIALECTS[:6]), sources, rng.random() < 0.8, rng.random() < 0.8]


def case_numeric(rng):
    a, b = rng.choice(NUMBERS), rng.choice(NUMBERS)
    op = rng.choice("+ - * / % = < >".split() + [">="])
    form = rng.choice(["SELECT {a} {op} {b}", "SELECT -({a}) {op} {b}", "SELECT x {op} {a} {op} {b} FROM t",
                       "SELECT CAST({a} AS DECIMAL(38, 10)) {op} {b}", "SELECT x + {a} > {b} FROM t",
                       "SELECT INTERVAL '{a}' DAY, DATE '2024-01-01' + INTERVAL {b} DAY",
                       "SELECT SUBSTRING('abc', {a}, {b})", "SELECT ARRAY(1, 2)[{a}]"])  # fmt: skip
    return [form.format(a=a, b=b, op=op), a.lstrip("-"), rng.choice(DIALECTS)]


def case_deep(rng):
    shape = rng.choice(["paren", "and", "add", "union", "case", "subquery", "function", "not", "in", "cte", "dot"])
    return [shape, rng.choice([10, 60, 150, 199, 250, 600, 2500]), rng.choice(["sql", "copy", "optimize", "walk"])]


def case_errors(rng):
    sql = query(rng) if rng.random() < 0.5 else rng.choice(
        ["SELECT APPROX_QUANTILE(a, 0.5) FROM t", "SELECT ARRAY_AGG(a ORDER BY b LIMIT 2) FROM t",
         "SELECT * FROM t TABLESAMPLE (10 ROWS)", "SELECT a FROM t QUALIFY ROW_NUMBER() OVER () = 1",
         "SELECT TRY_CAST(a AS GEOGRAPHY) FROM t", "SELECT 1 FROM t LATERAL VIEW EXPLODE(a) u AS v",
         "CREATE TABLE t (a INT) PARTITION BY RANGE (a)", "SELECT a FROM t FOR UPDATE", "SELECT 'x", "/*"])  # fmt: skip
    if rng.random() < 0.6:
        tokens = re.findall(r"\s+|\w+|'[^']*'|.", sql)
        del tokens[rng.randrange(len(tokens))]
        tokens.insert(rng.randrange(len(tokens) + 1), rng.choice(["(", ")", " SELECT ", " FROM ", ",", "'", '"', ";"]))
        sql = "".join(tokens)
    level = rng.choice(["IGNORE", "WARN", "RAISE", "IMMEDIATE"])
    return [sql, rng.choice(DIALECTS), rng.choice(DIALECTS), level, rng.choice([None, 1, 3])]


# Operations. They run in a worker, where `sqlglot` is one of the two libraries.


# What ferrosql's parser notes for its fixes (docs/fixes.md); sqlglot has none of it.
MARKS = {"from_duckdb", "from_spark", "group_syntax", "grouped"}


def show(value):
    """A value as JSON. Trees become their dump: structure, types, comments and meta."""
    from sqlglot import exp

    if isinstance(value, exp.Expr):
        return ["tree", show(value.dump())]
    if isinstance(value, dict):
        marked = value.get("m")
        if isinstance(marked, dict) and marked.keys() & MARKS:
            value = value | {"m": {k: v for k, v in marked.items() if k not in MARKS}}
            if not value["m"]:
                del value["m"]
        return {str(k): show(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [show(v) for v in value]
    if isinstance(value, str):
        # object ids, and whether a node ever had a comment (`None` or `[]`), are not the port's
        return re.sub(r"_id=\d+", "_id=?", value).replace("_comments=[]", "_comments=None")
    if value is None or isinstance(value, (bool, int)):
        return value
    if isinstance(value, float):
        return ["float", repr(value)]
    return [type(value).__name__, re.sub(r"0x[0-9a-f]+", "0x?", str(value))]


def run_optimizer(name, sql, dialect, qualified, with_schema):
    import importlib

    import sqlglot
    from sqlglot.optimizer import optimize
    from sqlglot.optimizer.qualify import qualify

    schema = SCHEMA if with_schema else None
    tree = sqlglot.parse_one(sql, read=dialect)
    if name == "optimize":
        result = optimize(tree, schema=schema, dialect=dialect)
    else:
        if qualified:
            tree = qualify(tree, schema=schema, dialect=dialect)
        module = "qualify_columns" if name == "quote_identifiers" else name
        rule = getattr(importlib.import_module(f"sqlglot.optimizer.{module}"), name)
        keywords = {}
        if name in ("qualify", "annotate_types"):
            keywords = {"schema": schema, "dialect": dialect}
        elif name == "qualify_columns":
            keywords = {"schema": schema or {}, "dialect": dialect}
        elif name in ("quote_identifiers", "normalize_identifiers", "qualify_tables", "canonicalize", "simplify"):
            keywords = {"dialect": dialect}
        elif name == "isolate_table_selects":
            keywords = {"schema": schema, "dialect": dialect}
        result = rule(tree, **keywords)
    return [result.sql(dialect=dialect), show(result)]


def run_schema(mapping, dialect, normalize, calls):
    from sqlglot.schema import MappingSchema

    schema = MappingSchema(mapping, dialect=dialect or None, normalize=normalize)
    out = []
    for method, table, column, columns, flag in calls:
        try:
            if method == "add_table":
                value = schema.add_table(table, columns, match_depth=bool(flag))
            elif method == "column_names":
                value = schema.column_names(table, only_visible=bool(flag))
            elif method == "find":
                value = schema.find(exp_table(table), raise_on_missing=bool(flag), ensure_data_types=flag is None)
            elif method == "depth":
                value = [schema.depth(), schema.supported_table_args, schema.empty]
            else:
                value = getattr(schema, method)(table, column)
            out.append(show(value))
        except Exception as error:
            out.append(failure(error))
    return [out, show(schema.mapping)]


def exp_table(name):
    from sqlglot import exp

    return exp.to_table(name)


def run_override(kinds, sql, base):
    import sqlglot
    from sqlglot import exp
    from sqlglot.dialects.dialect import Dialect
    from sqlglot.tokens import TokenType

    parent = type(Dialect.get_or_raise(base))
    generator, parser, tokenizer = {}, {}, {}
    body, called = {}, []
    if "transform" in kinds:
        transforms = dict(parent.generator_class.TRANSFORMS)
        transforms[exp.Coalesce] = lambda self, e: f"NVL2({self.sql(e, 'this')}; {self.expressions(e)})"
        transforms[exp.Column] = lambda self, e: f"<{self.column_sql(e)}>"
        generator["TRANSFORMS"] = transforms
    if "type" in kinds:
        types = dict(parent.generator_class.TYPE_MAPPING)
        types[exp.DataType.Type.INT] = "INT4X"
        types[exp.DataType.Type.TEXT] = "STRINGX"
        generator["TYPE_MAPPING"] = types
    if "method" in kinds:

        def where_sql(self, expression):
            called.append("where")
            return f" WHEREVER{super(cls_generator, self).where_sql(expression)}"

        generator["where_sql"] = where_sql
        generator["if_sql"] = lambda self, e: f"IFF({self.sql(e, 'this')})"
    if "function" in kinds:
        parser["FUNCTIONS"] = {**parent.parser_class.FUNCTIONS, "LOWER": lambda args: exp.Upper(this=args[0])}
    if "parser" in kinds:

        def _parse_where(self, skip_where_token=False):
            called.append("parse_where")
            return super(cls_parser, self)._parse_where(skip_where_token)

        parser["_parse_where"] = _parse_where
    if "keyword" in kinds:
        tokenizer["KEYWORDS"] = {**parent.tokenizer_class.KEYWORDS, "DONDE": TokenType.WHERE}
        sql = sql.replace("WHERE", "DONDE")
    if "tokens" in kinds:
        tokenizer["QUOTES"] = ["'", "$$"]
        tokenizer["IDENTIFIERS"] = ['"', "~"]
        sql = sql.replace("q00", "~q00~").replace("'s'", "$$s$$")
    if "flag" in kinds:
        body.update(NULL_ORDERING="nulls_are_last", SAFE_DIVISION=True, TYPED_DIVISION=True, INDEX_OFFSET=1)
        generator.update(LIMIT_FETCH="FETCH", NULL_ORDERING_SUPPORTED=False)

    cls_generator = type("Generator", (parent.generator_class,), generator)
    cls_parser = type("Parser", (parent.parser_class,), parser)
    classes = {"Generator": cls_generator, "Parser": cls_parser}
    if tokenizer:
        classes["Tokenizer"] = type("Tokenizer", (parent.tokenizer_class,), tokenizer)
    custom = type(f"Custom{len(kinds)}{parent.__name__}", (parent,), body | classes)
    if "inherit" in kinds:
        custom = type("Child" + custom.__name__, (custom,), {})
    keywords = {"pretty": "errors" in kinds}
    tree = sqlglot.parse_one(sql, read=custom)
    written = sqlglot.transpile(sql, read=custom, write=custom, **keywords)
    return [show(tree), tree.sql(dialect=custom), written, len(called)]


def nodes(tree):
    return list(tree.walk())


def run_ast(sql, steps):
    import sqlglot
    from sqlglot import exp

    tree = sqlglot.parse_one(sql)
    out = []
    for operation, pick, text in steps:
        every = nodes(tree)
        node = every[pick % len(every)]
        new = sqlglot.parse_one(text)
        out.append([type(node).__name__, node.arg_key, node.index, node.depth, str(node.parent_select is not None)])
        if operation == "set":
            node.set(sorted(node.args)[pick % len(node.args)] if node.args else "this", new if pick % 3 else None)
        elif operation == "append":
            node.append("expressions", new)
        elif operation == "pop" and node is not tree:
            node.pop()
        elif operation == "replace" and node is not tree:
            node.replace(new)
        elif operation == "meta":
            node.meta.update({"k": pick, "f": 1.5, "n": None, "l": [1, "a"]})
            node.type = "DECIMAL(10, 2)" if pick % 2 else exp.DataType.build("ARRAY<INT>")
            out.append([show(node.meta), show(node.type), node.is_type("decimal")])
        elif operation == "comments":
            node.add_comments([text, "sqlglot.meta k=v, flag"])
            out.append([show(node.comments), show(node.meta), show(node.pop_comments())])
        elif operation == "copy":
            copied = node.copy()
            out.append([copied == node, hash(copied) == hash(node), copied.parent is None, show(copied)])
            copied.set("this", new)
            out.append([copied == node, copied != node])
        elif operation == "transform":
            tree = tree.transform(lambda n: new.copy() if isinstance(n, exp.Column) and pick % 2 else n)
        elif operation == "builder" and isinstance(tree, exp.Query):
            tree = tree.limit(pick).order_by(text)
            if isinstance(tree, exp.Select):
                tree = tree.select(text).where(text).group_by("a").join("j", on=text).with_("v", as_="SELECT 1")
        elif operation == "flatten":
            out.append([show(list(node.flatten())), show(node.unnest()), node.name, node.alias_or_name])
        elif operation == "arg":
            found = [type(n).__name__ for n in node.find_all(exp.Column, exp.Literal)]
            ancestor = node.find_ancestor(exp.Select)
            out.append([found, sorted(node.args), show(node.output_name), ancestor is None, node.is_leaf()])
            out.append([show(node.alias), show(node.is_string), show(node.is_number), node.is_star, show(node.to_s())])
        elif operation == "unnest":
            out.append([show(node.unalias()), show(list(node.iter_expressions())), show(node.unnest_operands())])
        out.append([tree.sql(), repr(tree)])
    return [out, show(tree)]


def run_serde(sql, dialect, how):
    import sqlglot
    from sqlglot import exp
    from sqlglot.optimizer.annotate_types import annotate_types
    from sqlglot.optimizer.qualify import qualify
    from sqlglot.serde import dump, load

    tree = sqlglot.parse_one(sql, read=dialect)
    if how in ("qualify", "annotate"):
        tree = qualify(tree, schema=SCHEMA, dialect=dialect)
    if how == "annotate":
        tree = annotate_types(tree, schema=SCHEMA, dialect=dialect)
    if how == "meta":
        for i, node in enumerate(tree.walk()):
            if i % 3 == 0:
                node.meta["m"] = [i, {"x": None}, 2**70, 0.1]
                node.comments = [f"c{i}"]
    payload = dump(tree)
    back = load(json.loads(json.dumps(payload)))
    pickled = pickle.loads(pickle.dumps(tree))
    again = exp.Expr.load(tree.dump())
    same = [back == tree, pickled == tree, hash(back) == hash(tree)]
    return [show(payload), same, show(back), show(pickled), again.sql(dialect=dialect)]


def run_diff(source, target, delta_only, matchings):
    import sqlglot
    from sqlglot import exp
    from sqlglot.diff import diff

    left, right = sqlglot.parse_one(source), sqlglot.parse_one(target)
    pairs = []
    if matchings:
        columns = [list(tree.find_all(exp.Column)) for tree in (left, right)]
        pairs = list(zip(*columns))[:2]
    edits = diff(left, right, matchings=pairs, delta_only=delta_only)
    fields = ("expression", "source", "target")
    return [[type(e).__name__, *[repr(getattr(e, f)) for f in fields if hasattr(e, f)]] for e in edits]


def run_lineage(column, sql, dialect, sources, with_schema, trim):
    from sqlglot.lineage import lineage

    result = lineage(
        column, sql, schema=SCHEMA if with_schema else None, sources=sources, dialect=dialect, trim_selects=trim
    )

    def node(n):
        return [n.name, n.expression.sql(dialect), n.source.sql(dialect), str(n.source_name),
                # sqlglot orders these by the iteration of a set of columns
                str(n.reference_node_name), sorted((node(child) for child in n.downstream), key=repr)]  # fmt: skip

    return {k: node(v) for k, v in result.items()} if isinstance(result, dict) else node(result)


def run_numeric(sql, number, dialect):
    import sqlglot
    from sqlglot import exp
    from sqlglot.optimizer.annotate_types import annotate_types
    from sqlglot.optimizer.simplify import simplify

    tree = sqlglot.parse_one(sql, read=dialect)
    out = [tree.sql(dialect=dialect), show(annotate_types(tree.copy(), dialect=dialect))]
    attempts = {
        "simplify": lambda: [simplify(tree.copy(), dialect=dialect).sql(dialect=dialect)],
        "to_py": lambda: [n.to_py() for n in tree.find_all(exp.Literal, exp.Neg) if n.is_number],
        "number": lambda: exp.Literal.number(number).sql(),
        "int": lambda: exp.Literal.number(int(number)),
        "float": lambda: exp.convert(float(number)),
        "convert": lambda: exp.convert([int(float(number)), -(10**40), float("nan"), float("-inf")]),
        "decimal": lambda: exp.convert(__import__("decimal").Decimal(number)),
        "limit": lambda: sqlglot.select("a").limit(int(number)).offset(-1).sql(),
        "datatype": lambda: exp.DataType.build(f"DECIMAL({number}, 2)", dialect=dialect),
    }
    for name, attempt in attempts.items():
        try:
            out.append([name, show(attempt())])
        except Exception as error:
            out.append([name, failure(error)])
    return out


DEEP = {
    "paren": lambda n: f"SELECT {'(' * n}1{')' * n}",
    "and": lambda n: "SELECT * FROM t WHERE " + " AND ".join(f"a = {i}" for i in range(n)),
    "add": lambda n: "SELECT " + " + ".join(["a"] * n) + " FROM t",
    "union": lambda n: " UNION ALL ".join(["SELECT 1"] * n),
    "case": lambda n: f"SELECT {'CASE WHEN a THEN ' * n}1{' END' * n} FROM t",
    "subquery": lambda n: f"{'SELECT * FROM (' * n}SELECT 1 AS a{')' * n}",
    "function": lambda n: f"SELECT {'ABS(' * n}1{')' * n}",
    "not": lambda n: f"SELECT {'NOT ' * n}TRUE",
    "in": lambda n: f"SELECT a IN ({', '.join(map(str, range(n)))}) FROM t",
    "cte": lambda n: "WITH c0 AS (SELECT 1 AS a), "
    + ", ".join(f"c{i} AS (SELECT a FROM c{i - 1})" for i in range(1, n))
    + f" SELECT a FROM c{n - 1}",
    "dot": lambda n: "SELECT " + ".".join(["a"] * n) + " FROM t",
}


def run_deep(shape, depth, then):
    import sqlglot
    from sqlglot.optimizer import optimize

    tree = sqlglot.parse_one(DEEP[shape](depth))
    if then == "sql":
        return [tree.sql(), tree.sql(pretty=True) == ""]
    if then == "copy":
        copied = tree.copy()
        return [copied == tree, hash(copied) == hash(tree), len(repr(tree)) > 0, len(tree.dump())]
    if then == "walk":
        return [len(list(tree.walk())), len(list(tree.dfs())), tree.find(sqlglot.exp.Null) is None]
    if depth > 250:  # the optimizer is quadratic or worse in the depth
        return "skipped"
    return optimize(tree).sql()


def run_errors(sql, read, write, level, statements):
    import sqlglot
    from sqlglot.errors import ErrorLevel

    level = getattr(ErrorLevel, level)
    out = []
    for call in (
        lambda: sqlglot.transpile(sql, read=read, write=write, unsupported_level=level),
        lambda: show(sqlglot.parse(sql, read=read, error_level=level, max_errors=statements or 3)),
        lambda: sqlglot.parse_one(sql, read=read, error_level=level).sql(dialect=write, unsupported_level=level),
    ):
        try:
            out.append(call())
        except Exception as error:
            out.append(failure(error))
    return out


AREAS = {
    name: (globals()[f"case_{name}"], globals()[f"run_{name}"])
    for name in "optimizer schema override ast serde diff lineage numeric deep errors".split()
}


def failure(error):
    """Class, sqlglot base classes, message and structured fields."""
    bases = [c.__name__ for c in type(error).__mro__[1:-2]]
    details = json.loads(json.dumps(getattr(error, "errors", None), default=lambda v: v.__name__))
    message = re.sub(r"0x[0-9a-f]+", "0x?", str(error))
    return ["error", type(error).__name__, bases, message, details]


class Log(logging.Handler):
    def __init__(self):
        super().__init__(logging.DEBUG)
        self.records = []

    def emit(self, record):
        if record.levelno >= logging.WARNING:
            self.records.append([record.levelname, record.name.split(".")[0], record.getMessage()])


def serve(library):
    """One case per line in, one outcome per line out."""
    sys.path.insert(0, library)
    sys.setrecursionlimit(1000)
    out, sys.stdout = sys.stdout, sys.stderr
    log = Log()
    logging.getLogger().addHandler(log)
    import sqlglot  # noqa: F401

    for line in sys.stdin:
        area, arguments = json.loads(line)
        log.records.clear()
        with warnings.catch_warnings(record=True) as warned:
            warnings.simplefilter("always")
            try:
                result = ["ok", AREAS[area][1](*arguments)]
            except BaseException as error:  # pyo3 panics derive from BaseException
                if isinstance(error, KeyboardInterrupt):
                    raise
                result = failure(error)
        heard = [[w.category.__name__, str(w.message)] for w in warned]
        out.write(json.dumps(result + [log.records, heard]) + "\n")
        out.flush()


def crashed(value):
    """Whether sqlglot broke anywhere in this outcome."""
    if isinstance(value, list):
        if value[:1] == ["error"] and len(value) > 1:
            # its parser reports running out of stack as a ParseError
            if value[1] in CRASHES + ("Crash", "Timeout") or "Maximum recursion depth" in str(value):
                return True
        return any(map(crashed, value))
    return False


def broke(value):
    """Whether the port broke: a panic, a hang, a dead process or a native stack overflow."""
    if isinstance(value, list):
        if value[:1] == ["error"] and len(value) > 1 and value[1] in BROKEN:
            return True
        return any(map(broke, value))
    return False


def category(expected, got):
    """None when nothing is to report, else what kind of difference this is."""
    if expected == got:
        return None
    if broke(got):
        return "port-crash"
    if crashed(expected):
        return None
    if got[0] == "error" and got[1] == "NotImplementedError":
        return "unsupported"
    if expected[0] != got[0]:
        return "rejects" if expected[0] == "ok" else "accepts"
    if expected[0] == "error":
        return "error-class" if expected[1:3] != got[1:3] else "message"
    return "output" if expected[1] != got[1] else "warnings"


def first_difference(expected, got, path=""):
    """Where two outcomes part, for the report."""
    if type(expected) is type(got) and isinstance(expected, (list, dict)) and len(expected) == len(got):
        keys = expected if isinstance(expected, dict) else range(len(expected))
        for key in keys:
            if isinstance(got, dict) and key not in got:
                break
            if expected[key] != got[key]:
                return first_difference(expected[key], got[key], f"{path}/{key}")
    return f"{path}: sqlglot {json.dumps(expected)[:200]} != ferrosql {json.dumps(got)[:200]}"


def compare(checkout, areas, count, seed, python, env):
    """Yields (area, index, case, kind or None, sqlglot outcome, ferrosql outcome)."""
    env = env | {"PYTHONHASHSEED": "0"}
    for area in areas:
        workers = []
        for library in (checkout, STAND_IN):
            worker = Worker(python, env)
            worker.command = [python, str(pathlib.Path(__file__).resolve()), "--worker", str(library)]
            workers.append(worker)
        for index in range(count):
            case = AREAS[area][0](random.Random(f"{seed}:{area}:{index}"))
            expected, got = (worker([area, case]) for worker in workers)
            yield area, index, case, category(expected, got), expected, got
        for worker in workers:
            if worker.process:
                worker.process.kill()
                worker.process.communicate()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("checkout", type=pathlib.Path)
    parser.add_argument("--seed", type=int, default=0)
    parser.add_argument("--count", type=int, default=100, help="cases per area")
    parser.add_argument("--areas", default=",".join(AREAS))
    parser.add_argument("--show", type=int, default=2, help="examples per area and kind")
    parser.add_argument("--out", type=pathlib.Path, default=ROOT / "target/differential_api.jsonl")
    parser.add_argument("--no-build", action="store_true", help="use the package as last built")
    args = parser.parse_args()
    if args.no_build:
        python = str(ROOT / f"target/venv-{sys.version_info.major}.{sys.version_info.minor}/bin/python")
        env = dict(os.environ)
    else:
        python, env = build(release=True)

    totals, shown, findings = collections.defaultdict(collections.Counter), collections.Counter(), []
    cases = compare(args.checkout.resolve(), args.areas.split(","), args.count, args.seed, python, env)
    for area, index, case, kind, expected, got in cases:
        totals[area][kind or ("sqlglot-crash" if expected != got else "same")] += 1
        if not kind:
            continue
        findings.append(dict(area=area, index=index, kind=kind, case=case, sqlglot=expected, ferrosql=got))
        shown[area, kind] += 1
        if shown[area, kind] <= args.show:
            print(f"\n{area}[{index}] {kind}: {json.dumps(case)[:300]}\n  {first_difference(expected, got)}")
    print()
    for area, found in totals.items():
        detail = ", ".join(f"{k} {v}" for k, v in found.most_common() if k != "same")
        print(f"{area:<10} {found['same']:>5}/{sum(found.values()):<5} same  {detail}")
    args.out.parent.mkdir(exist_ok=True)
    args.out.write_text("".join(json.dumps(f) + "\n" for f in findings), encoding="utf-8")
    print(f"\n{len(findings)} differences, written to {args.out}")
    sys.exit(bool(findings))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--worker"]:
        serve(sys.argv[2])
    else:
        main()
