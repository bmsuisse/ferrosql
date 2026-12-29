"""API behaviour of dialect subclasses, lenient parsing and odd table names, against sqlglot."""

import importlib
import unittest

from parity import ferrosql, outcome  # noqa: F401


def modules(package):
    names = ("", ".expressions", ".dialects", ".dialects.dialect", ".tokens", ".lineage")
    found = {name: importlib.import_module(package + name) for name in names if name != ".dialects.dialect"}
    dialects = found[".dialects"]
    # ferrosql.dialects is one module; sqlglot keeps `Dialect` in a submodule
    dialect = getattr(dialects, "Dialect", None) or importlib.import_module(package + ".dialects.dialect").Dialect
    return found[""], found[".expressions"], dialects, dialect, found[".tokens"], found[".lineage"]


QUERIES = [
    "SELECT a = 1, b <> 2, c > 1 AND d < 2 OR NOT e, -f, g || h, i + j * k, l IS NULL, m IN (1, 2) FROM t",
    "SELECT n BETWEEN 1 AND 2, o LIKE 'x', CAST(p AS INT), COALESCE(q, 1), CASE WHEN r THEN s END FROM db.t AS v",
    "SELECT SUM(a) OVER (PARTITION BY b ORDER BY c), YEAR(d), x.y, z[0] FROM t JOIN u USING (id) WHERE a = 1",
    "UPDATE t SET a = 1 WHERE b = 2",
    "MERGE INTO t USING s ON t.a = s.a WHEN MATCHED THEN UPDATE SET t.b = s.b",
]


def transforms(package, base):
    """Every query with one TRANSFORMS entry replaced, for each class the queries hold."""
    sg, exp, _, dialect, _, _ = modules(package)
    parent = type(dialect.get_or_raise(base))
    parsed = [sg.parse_one(query, dialect=base) for query in QUERIES]
    written = []
    for name in sorted({type(node).__name__ for tree in parsed for node in tree.walk()}):

        def marked(self, e, name=name):
            return f"<{name} {self.sql(e, 'this')} {self.sql(e, 'expression')}>"

        class Generator(parent.generator_class):
            TRANSFORMS = {**parent.generator_class.TRANSFORMS, getattr(exp, name): marked}

        custom = type("Custom", (parent,), {"Generator": Generator, "__module__": __name__})
        for tree in parsed:
            written.append(outcome(lambda: tree.sql(custom)))
    return written


def tokenizers(package):
    sg, _, dialects, dialect, tokens, _ = modules(package)
    token = tokens.TokenType
    base = dialects.Spark.tokenizer_class

    def custom(**tables):
        tokenizer = type("Tokenizer", (base,), tables)
        return type("Custom", (dialects.Spark,), {"Tokenizer": tokenizer, "__module__": __name__})

    cases = [
        custom(KEYWORDS={**base.KEYWORDS, "FETCHME": token.SELECT, "GIVE ME": token.SELECT}),
        custom(SINGLE_TOKENS={**base.SINGLE_TOKENS, "$": token.PARAMETER}),
        custom(QUOTES=["'", '"', ("<<", ">>")]),
        custom(COMMENTS=["--", "//", ("(*", "*)")]),
        custom(HEX_STRINGS=[*base.HEX_STRINGS, ("h'", "'")]),
        custom(NESTED_COMMENTS=False, COMMANDS=set()),
    ]
    queries = ["fetchme 1", "give me a from t", "select $x", "select <<ab>>", "select 1 // c", "select (* c *) 1"]
    queries += ["select h'1F'", "select /* a /* b */ 1", "show tables"]
    found = [outcome(lambda: sorted(dialect.get_or_raise("tsql").tokenizer_class.KEYWORDS))]
    for case in cases:
        for query in queries:
            found.append(outcome(lambda: sg.parse_one(query, dialect=case).sql(case)))
            found.append(outcome(lambda: [(t.token_type.name, t.text) for t in case().tokenize(query)]))
    return found


LENIENT = [
    ("duckdb", "clickhouse", "SUM ( 1 ="),
    ("duckdb", "clickhouse", "N ::"),
    ("duckdb", "clickhouse", "= ( time , foo )"),
    ("databricks", "bigquery", "INTERVAL :: DAY * 5"),
    ("oracle", "bigquery", "CAST ("),
    ("duckdb", "starrocks", "SELECT * FROM test LIMIT 1 +"),
    ("postgres", "postgres", "STR_POSITION ("),
    ("hive", "presto", "SELECT * FROM ( ( SELECT 1 { AS a UNION ALL ( SELECT 2 ) AS b )"),
    ("snowflake", "risingwave", "FILTER ("),
    ("", "postgres", "SELECT ROUND ("),
    ("mysql", "presto", "SELECT a FROM t LATERAL VIEW { OUTER EXPLODE ( s ) x AS a"),
    ("spark", "singlestore", "DESCRIBE t"),
]


def lenient(package):
    sg = modules(package)[0]
    return [
        outcome(sg.transpile, query, read=read or None, write=write, error_level=level)
        for read, write, query in LENIENT
        for level in (sg.ErrorLevel.IGNORE, sg.ErrorLevel.WARN)
    ]


def names(package):
    sg, exp, _, _, _, lineage = modules(package)
    found = [outcome(exp.normalize_table_name, name) for name in ("(select 1)", "-", "a b c", "`A-B`.c", "", "a.")]
    found.append(outcome(lineage.lineage, "a", "select a from t", schema=None, sources={"": "select 1 as a"}))
    # the pinned sqlglot requires `schema`
    found.append(outcome(lineage.lineage, "a", "select a from t"))
    join = "select percentile_approx(prior.x, 0.5) from a join b as prior on a.id = prior.id"
    for read in ("databricks", "spark", "oracle"):
        found.append(outcome(sg.transpile, join, read=read, write="duckdb"))
    return found


def optimized(package):
    sg, exp, dialects, _, _, _ = modules(package)
    optimizer = importlib.import_module(package + ".optimizer")
    parent = dialects.Databricks

    class Generator(parent.generator_class):
        TRANSFORMS = {**parent.generator_class.TRANSFORMS, exp.EQ: lambda s, e: s.binary(e, "==")}

    custom = type("Custom", (parent,), {"Generator": Generator, "__module__": __name__})
    schema = {"t": {"x": "int", "a": "int"}}
    query = "select x from t where a = 1"
    return [
        outcome(lambda: optimizer.optimize(query, schema=schema, dialect=custom).sql(custom)),
        outcome(lambda: (custom.SUPPORTS_FORWARD_ALIAS_REFS, parent.PREFER_PROJECTION_ALIASES_IN_DOT_PATHS)),
    ]


def ancestors(package):
    """What `TRANSFORMS` and method overrides see above their node, also in nested callbacks."""
    sg, exp, dialects, _, _, _ = modules(package)
    optimizer = importlib.import_module(package + ".optimizer")
    parent = dialects.Databricks
    seen = []

    def chain(node):
        links = []
        while node.parent is not None:
            links.append(f"{node.arg_key}.{node.index}<{type(node.parent).__name__}")
            node = node.parent
        return "/".join(links) + f" of {len(list(node.walk()))}"

    def eq(self, e):
        seen.append(chain(e))
        rebuilt = exp.Paren(this=e.this.copy())
        return f"{self.sql(e, 'this')} == {self.sql(e, 'expression')} {self.sql(rebuilt)}"

    class Generator(parent.generator_class):
        TRANSFORMS = {**parent.generator_class.TRANSFORMS, exp.EQ: eq}

        def column_sql(self, e):
            seen.append(chain(e))
            return super().column_sql(e)

    custom = type("Custom", (parent,), {"Generator": Generator, "__module__": __name__})
    queries = [
        "select a = 1 as x from t where b = 2 qualify c = 3",
        "with c as (select a from t where a = 1) select * from (select x = 1 from c) as s "
        "where exists (select 1 from v where v.a = s.x)",
        "select case when a = 1 then b = 2 end, f(c = 3, g(d = 4)) from t group by 1 having count(a = 1) > 1",
        "merge into t using s on t.a = s.a when matched and s.b = 1 then update set t.c = 2",
    ]
    schema = {"t": {"a": "int", "b": "int", "c": "int"}, "v": {"a": "int"}}
    runs = [lambda q: sg.parse_one(q, dialect=custom).sql(custom), lambda q: sg.transpile(q, write=custom)]
    runs.append(lambda q: optimizer.optimize(q, schema=schema, dialect=custom).sql(custom))
    found = []
    for query in queries:
        for run in runs:
            seen.clear()
            found.append((outcome(run, query), sorted(seen)))
    return found


class TestApiGaps(unittest.TestCase):
    def same(self, run, *args):
        expected, got = run("sqlglot", *args), run("ferrosql", *args)
        self.assertEqual(len(got), len(expected))
        for index, (theirs, ours) in enumerate(zip(expected, got)):
            # sqlglot's internal crashes are not copied (AGENTS.md)
            if theirs != ("error", "other"):
                with self.subTest(index=index):
                    self.assertEqual(ours, theirs)

    def test_transforms_overrides(self):
        for base in ("databricks", "duckdb"):
            self.same(transforms, base)

    def test_ancestors_in_callbacks(self):
        expected, got = ancestors("sqlglot"), ancestors("ferrosql")
        for index, (theirs, ours) in enumerate(zip(expected, got, strict=True)):
            with self.subTest(index=index):
                self.assertEqual(ours, theirs)

    def test_get_column_type_override(self):
        def run(package):
            sg, exp, _, _, _, _ = modules(package)
            schema = importlib.import_module(package + ".schema")
            annotate = importlib.import_module(package + ".optimizer.annotate_types")

            class Custom(schema.MappingSchema):
                def get_column_type(self, table, column, *args, **kwargs):
                    if column.name == "a":
                        return exp.DataType.build("text")
                    return super().get_column_type(table, column, *args, **kwargs)

            query = sg.parse_one("select t.a, t.b from t")
            typed = annotate.annotate_types(query, schema=Custom({"t": {"a": "int", "b": "date"}}))
            return [projection.type.sql() for projection in typed.selects]

        self.assertEqual(run("ferrosql"), run("sqlglot"))

    def test_optimize_with_a_subclass(self):
        self.same(optimized)

    def test_tokenizer_subclass(self):
        self.same(tokenizers)

    def test_error_level(self):
        self.same(lenient)

    def test_table_names(self):
        self.same(names)

    def test_what_is_not_ported_says_so(self):
        class Tokenizer(ferrosql.Tokenizer):
            QUOTES = ["|"]

        class Custom(ferrosql.Dialect):
            pass

        Custom.tokenizer_class = Tokenizer
        with self.assertRaisesRegex(Exception, "Tokenizer.QUOTES"):
            ferrosql.parse_one("select 1", dialect=Custom)
        with self.assertRaisesRegex(NotImplementedError, "JSONPathTokenizer"):

            class Paths(ferrosql.Dialect):
                class JSONPathTokenizer:
                    pass

    def test_posexplode_takes_two_names(self):
        # sqlglot fails to unpack them; dropping the third would lose it
        with self.assertRaisesRegex(ValueError, "two column aliases"):
            ferrosql.transpile("SELECT POSEXPLODE(x) AS (p, q, r, s) FROM t", read="spark", write="duckdb")
        # three names are the position, key and value of a map (docs/fixes.md)
        [sql] = ferrosql.transpile("SELECT POSEXPLODE(x) AS (p, q, r) FROM t", read="spark", write="duckdb")
        self.assertIn("UNNEST(MAP_VALUES(x)) AS r", sql)


if __name__ == "__main__":
    unittest.main()
