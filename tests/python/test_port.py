"""ferrosql against the real sqlglot, on inputs sqlglot's own tests may not have.

Needs `ferrosql` importable and SQLGLOT_CHECKOUT naming a sqlglot checkout at the pinned commit.

Every expected value comes from sqlglot at run time. A `NotImplementedError` marks Python
that has no port yet; anything else must be identical, errors included.
"""

import abc
import importlib
import json
import os
import random
import sys
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from unittest import mock

sys.path.insert(0, os.environ["SQLGLOT_CHECKOUT"])

import ferrosql as port
import sqlglot
from ferrosql import expressions as port_exp
from sqlglot import exp

ROOT = Path(__file__).resolve().parents[2]

SQL = [
    "SELECT 1",
    "SELECT a, b AS c, t.d, db.t.e FROM t",
    "SELECT * FROM a JOIN b ON a.x = b.x LEFT JOIN c USING (y, z)",
    "SELECT * FROM a, b CROSS JOIN c NATURAL JOIN d",
    "left join x",
    "SELECT * FROM (SELECT 1) AS s",
    "WITH a AS (SELECT 1), b(x) AS (SELECT 2) SELECT * FROM a UNION ALL SELECT * FROM b",
    "SELECT 1 UNION SELECT 2 INTERSECT SELECT 3 ORDER BY 1 LIMIT 2 OFFSET 1",
    "SELECT a FROM t WHERE a > 1 AND b < 2 OR NOT c GROUP BY a HAVING SUM(b) > 1",
    "SELECT a FROM t GROUP BY GROUPING SETS ((a, b), a), ROLLUP (c), CUBE (d)",
    "SELECT a FROM t ORDER BY a DESC NULLS LAST, b ASC LIMIT 10",
    "SELECT CAST(a AS INT), TRY_CAST(b AS DECIMAL(10, 2)), CAST(c AS VARCHAR(MAX))",
    "SELECT CAST(x AS STRUCT<a INT, b ARRAY<TEXT>>), CAST(y AS TIMESTAMP WITH TIME ZONE)",
    "SELECT CASE a WHEN 1 THEN 'x' ELSE 'y' END, IF(a, 1, 2)",
    "SELECT a BETWEEN 1 AND 2, b IN (1, 2), c LIKE 'x%' ESCAPE '!', d IS NOT NULL",
    "SELECT -1, +2, ~3, 1 + 2 * 3 - 4 / 5 % 6, 'a' || 'b', 1 & 2 | 3 ^ 4",
    "SELECT COUNT(*), COUNT(DISTINCT a), SUM(b) OVER (PARTITION BY c ORDER BY d)",
    "SELECT AVG(a) OVER (ORDER BY b ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t",
    "SELECT EXTRACT(YEAR FROM d), TRIM(LEADING 'x' FROM y), SUBSTRING(z FROM 1 FOR 2)",
    "SELECT INTERVAL '1' DAY, INTERVAL '2 weeks', CURRENT_DATE, CURRENT_TIMESTAMP",
    'SELECT "Quoted", `x`, [1, 2], x[1], a.b.c, f(x) AS "Y"',
    "SELECT /* c1 */ a, -- c2\n b FROM t /* c3 */",
    "SELECT my_func(a, b), a -> b, x::INT FROM t",
    "SELECT * FROM UNNEST([1, 2]) AS u(x), LATERAL (SELECT 1) AS l",
    "SELECT * FROM t TABLESAMPLE (10 PERCENT) FOR UPDATE",
    "SELECT EXISTS (SELECT 1), x = ANY (SELECT y FROM z), :name, ?, @p",
    "SELECT X'0A', B'01', N'x', 'it''s'",
    "VALUES (1, 'a'), (2, 'b')",
    "SELECT COALESCE(a, b), CONCAT(a, b), GREATEST(1, 2), LOG(2, x), LOWER(HEX(y))",
    "SELECT COUNTD(a), STRPOS(a, b)",
    "SELECT",
    "SELECT (1",
    "SELECT 'abc",
    "SELECT a FROM t WHERE",
    "SELECT CAST(a AS)",
]

PRESTO_SQL = [
    'SELECT approx_percentile(a, 0.5)',
    'SELECT approx_percentile(a, 1, 0.5)',
    'SELECT approx_percentile(a, 1, 0.5, 0.1)',
    'SELECT approx_percentile(a)',
    'SELECT array_sort(x)',
    'SELECT array_sort(x, f)',
    "SELECT at_timezone(t, 'UTC')",
    'SELECT bitwise_and(a, 1)',
    'SELECT bitwise_not(a)',
    'SELECT bitwise_xor(a, b)',
    "SELECT date_add('day', 1, d)",
    "SELECT date_add('week', '1', d)",
    "SELECT date_add('day', -x, d)",
    "SELECT date_diff('month', a, b)",
    "SELECT date_format(d, '%Y-%m-%d %H:%i:%s')",
    "SELECT date_parse(s, '%Y')",
    "SELECT date_trunc('month', d)",
    "SELECT date_trunc('day', CAST(d AS DATE))",
    'SELECT element_at(x, 1)',
    "SELECT format_datetime(d, 'yyyy-MM-dd')",
    "SELECT format_datetime(d, 'ss.SSSS')",
    "SELECT format_datetime(d, 'd')",
    "SELECT format_datetime(d, 'yyyy''T''')",
    'SELECT from_unixtime(a)',
    "SELECT from_unixtime(a, 'UTC')",
    'SELECT from_unixtime(a, 1, 2)',
    'SELECT from_utf8(x)',
    "SELECT from_utf8(x, '?')",
    'SELECT json_format(CAST(x AS JSON))',
    'SELECT json_format(x)',
    "SELECT regexp_extract(a, 'b')",
    "SELECT regexp_extract(a, '(b)', 1)",
    "SELECT regexp_extract_all(a, 'b')",
    "SELECT regexp_replace(a, 'b')",
    "SELECT replace(a, 'b')",
    "SELECT strpos(a, 'b', 2)",
    'SELECT slice(x, 1, 2)',
    "SELECT to_char(d, 'yyyy-mm-dd')",
    'SELECT to_utf8(x)',
    'SELECT sha256(x)',
    'SELECT sha512(x)',
    'SELECT md5(x)',
    "SELECT sha1(to_utf8('a'))",
    "SELECT with_timezone('2020-01-01 00:00:00', 'UTC')",
    'SELECT from_hex(x)',
    'SELECT levenshtein_distance(a, b)',
    'SELECT strpos(a, b)',
    "SELECT row(1, 'a')",
    'SELECT cardinality(x)',
    'SELECT greatest(a, b)',
    'SELECT least(a)',
    'SELECT sequence(1, 10, 2)',
    'SELECT day_of_week(d)',
    'SELECT last_day_of_month(d)',
    'SELECT set_agg(x)',
    'SELECT arbitrary(x)',
    'SELECT contains(x, 1)',
    'SELECT to_unixtime(d)',
    "SELECT listagg(a, ',')",
    "SELECT trim('a' from b)",
    'SHOW CATALOGS',
    "SHOW SCHEMAS FROM c LIKE 'a%' ESCAPE '!'",
    'SHOW TABLES FROM a.b',
    'SHOW TABLES IN a.b.c',
    'SHOW COLUMNS',
    'SHOW COLUMNS FROM a.b.c',
    'SHOW STATS FOR t',
    'SHOW STATS t',
    'SHOW FUNCTIONS -- c\\n;SELECT 1',
    'SHOW TABLES /* ; */ extra /* x */; SELECT 1',
    'SHOW TABLES LIKE',
    'START TRANSACTION',
    'START TRANSACTION READ ONLY, ISOLATION LEVEL SERIALIZABLE',
    "SELECT INTERVAL -'1' DAY, INTERVAL - /* c */ '+1.5' DAY, INTERVAL -' 1' DAY, INTERVAL '2' WEEK, INTERVAL a WEEK",
    "SELECT TIMESTAMP '2020-01-01 10:00:00.123', TIME '10:00:00 +01:00', TIMESTAMP '2020-01-01 UTC'",
    'DELETE FROM t AS a WHERE a.x = 1',
    'CREATE VIEW v (a, b) AS SELECT 1, 2',
    "EXECUTE s USING 1, 'a'",
    "EXECUTE IMMEDIATE 'SELECT ?' USING 1",
    'EXECUTE IMMEDIATE',
    'EXECUTE s USING',
    "SELECT JSON_QUERY(a, 'lax $.x' WITH CONDITIONAL ARRAY WRAPPER OMIT QUOTES ON SCALAR STRING NULL ON ERROR)",
    'WITH FUNCTION f(x INT) RETURNS INT RETURN x + 1 SELECT f(1)',
    'WITH FUNCTION f(x INT) RETURNS INT BEGIN IF x > 0 THEN RETURN 1; ELSEIF x < 0 THEN RETURN 2; ELSE RETURN 0; END IF; END SELECT f(1)',
    'WITH FUNCTION f(x INT) RETURNS INT BEGIN CASE x WHEN 1 THEN RETURN 1; ELSE RETURN 0; END CASE; a: WHILE x > 0 DO LEAVE a; END WHILE; END SELECT 1',
    'WITH FUNCTION f(x INT) RETURNS INT BEGIN b: LOOP ITERATE b; END LOOP; REPEAT RETURN 1; UNTIL x END REPEAT; END SELECT 1',
    'SELECT a EXCEPT ALL SELECT b INTERSECT SELECT c',
    'SELECT * FROM a UNION ALL CORRESPONDING SELECT * FROM b',
    'SELECT * FROM UNNEST(x) WITH ORDINALITY AS t(a, b)',
    'SELECT EXTRACT(EPOCH_MILLISECOND FROM a), EXTRACT(dow FROM a)',
    "SELECT X'0A', U&'a\\\\0062'",
    'SELECT CAST(a AS TIMESTAMP(6)), CAST(b AS TIME(3) WITH TIME ZONE)',
    "CREATE TABLE t (a INT) WITH (format='ORC', partitioned_by=ARRAY['a'])",
    'ALTER TABLE t ADD COLUMN a INT',
    "CREATE EXTERNAL TABLE t (a STRING) LOCATION 's3://x'",
    "CREATE TABLE t WITH (table_type='iceberg', location='s3://x', partitioning=ARRAY['a']) AS SELECT 1",
    'DROP VIEW v',
    'DROP TABLE t',
    'DESCRIBE t',
    'MSCK REPAIR TABLE t',
    'CREATE SCHEMA s',
    "UNLOAD (SELECT 1) TO 's3://x'",
    'SELECT * FROM t WHERE a = 1 LIMIT 1 OFFSET 2',
    'SELECT * FROM t QUALIFY ROW_NUMBER() OVER (ORDER BY a) = 1',
    'SELECT DISTINCT ON (a) a, b FROM t ORDER BY a, b',
    'SELECT UNNEST([1, 2]) FROM t',
    'SELECT EXPLODE(x), POSEXPLODE(y) FROM t',
]

# Every input of `SQL` in every pair of these; the classes' own inputs are below.
DIALECTS = ["", "tableau"]


def outcome(module, call):
    """The result, or the error as sqlglot would show it."""
    try:
        return ("ok", call(module))
    except NotImplementedError:
        raise
    except Exception as error:  # noqa: BLE001 - every error must match
        return (type(error).__name__, str(error), getattr(error, "errors", None))


class Compare(unittest.TestCase):
    def check(self, call, context):
        """False when the port lacks the code."""
        try:
            got = outcome(port, call)
        except NotImplementedError:
            return False
        self.assertEqual(got, outcome(sqlglot, call), context)
        return True

    def test_qualify_builds_the_schema_once(self):
        from ferrosql.optimizer.qualify import qualify
        from ferrosql.schema import MappingSchema

        built = mock.Mock(wraps=MappingSchema)
        with mock.patch.dict(qualify.__globals__, {"MappingSchema": built}):
            qualify(port.parse_one("SELECT a FROM t"), schema={"t": {"a": "int"}})
        self.assertEqual(built.call_count, 1)

    def test_parse_into_a_list_types_dax_from_the_schema(self):
        schema = {"Sales": {"Region": "text"}}
        into = [port_exp.Select]
        one = port.parse_one("EVALUATE Sales", read="dax", schema=schema)
        listed = port.parse_one("EVALUATE Sales", read="dax", schema=schema, into=into)
        self.assertEqual(listed, one)

    def test_unknown_write_dialect_is_reported_before_parsing(self):
        with self.assertRaisesRegex(ValueError, "Unknown dialect"):
            port.transpile("SELECT (", write="nope")

    def test_transpile(self):
        compared = 0
        for sql in SQL:
            for read in DIALECTS:
                for write in DIALECTS:
                    for options in ({}, {"pretty": True}, {"identify": True}):
                        compared += self.check(
                            lambda m: m.transpile(sql, read=read, write=write, **options),
                            (sql, read, write, options),
                        )
        self.assertGreater(compared, len(SQL) * 6)

    def test_trees(self):
        compared = 0
        for sql in SQL:
            for read in DIALECTS:
                compared += self.check(
                    lambda m: repr(m.parse_one(sql, read=read)), (sql, read)
                )
        self.assertGreater(compared, len(SQL))

    def test_type_of_a_bracketed_cast_target(self):
        """Hive rewrites VARCHAR after the inner cast is built: its type follows."""
        sql = "SELECT CAST(a AS STRUCT<b VARCHAR(3)>[1])"
        for read in ("hive", "spark", "databricks"):
            self.assertTrue(
                self.check(lambda m: repr(m.parse_one(sql, read=read)), read)
            )

    def test_escape_sequences(self):
        """Every dialect's escape tables, which `dialects/data.rs` is generated with."""
        texts = ["\a\b\f\n\r\t\v\\", "\\a\\b\\f\\n\\r\\t\\v\\\\", "\x00\x01\x1f\x7f"]
        compared = 0
        for name in sorted(sqlglot.dialects.DIALECTS):
            name = name.lower()
            for body in texts:
                for read, write in ((name, name), ("", name), (name, "")):
                    compared += self.check(
                        lambda m: m.transpile(f"SELECT '{body}'", read=read, write=write),
                        (body, read, write),
                    )
        self.assertGreater(compared, 100)

    def test_presto_family(self):
        """Inputs for the code of the Presto, Trino, Athena and Dune classes."""
        dialects = ["presto", "trino", "athena", "dune"]
        compared = 0
        for sql in PRESTO_SQL:
            # docs/fixes.md 9129: ORDER BY stays outside the emulation (test_hardening_wrong_results.py)
            if "DISTINCT ON (a) a, b FROM t ORDER BY a, b" in sql:
                continue
            # docs/fixes.md 9700: ferrosql reads this EXTRACT as Presto's DAY_OF_WEEK
            theirs = sql.replace("EXTRACT(dow FROM a)", "DAY_OF_WEEK(a)")
            for read in dialects:
                for write in dialects + ["", "hive", "spark"]:
                    # docs/fixes.md: the day of a date is the date, which sqlglot writes as a NULL `TRUNC`
                    day = write == "spark" and sql == "SELECT date_trunc('day', CAST(d AS DATE))"
                    expected = "SELECT CAST(d AS DATE)" if day else theirs
                    for options in ({}, {"pretty": True}):
                        compared += self.check(
                            lambda m: m.transpile(expected if m is sqlglot else sql, read=read, write=write, **options),
                            (sql, read, write, options),
                        )
        self.assertGreater(compared, len(PRESTO_SQL) * 20)

    def test_error_levels(self):
        for sql in SQL[-5:] + ["SELECT CASE END", "SELECT 1 FROM t WHERE ) ("]:
            for level in ("IGNORE", "RAISE", "IMMEDIATE"):
                self.check(
                    lambda m: m.transpile(sql, error_level=m.ErrorLevel[level]),
                    (sql, level),
                )

    def test_random_expressions(self):
        chance = random.Random(0)
        atoms = ["a", "t.b", "1", "1.5", "'x'", "NULL", "TRUE", "COUNT(*)", "f()"]
        binary = ["+", "-", "*", "/", "%", "=", "<>", "<", ">=", "AND", "OR", "||", "IS", "LIKE"]

        def expression(depth):
            if depth > 3 or chance.random() < 0.4:
                return chance.choice(atoms)
            return chance.choice(
                [
                    lambda: f"{expression(depth + 1)} {chance.choice(binary)} {expression(depth + 1)}",
                    lambda: f"({expression(depth + 1)})",
                    lambda: f"NOT {expression(depth + 1)}",
                    # a space: `--` starts a comment
                    lambda: f"- {expression(depth + 1)}",
                    lambda: f"CAST({expression(depth + 1)} AS TEXT)",
                    lambda: f"CASE WHEN {expression(depth + 1)} THEN {expression(depth + 1)} END",
                    lambda: f"{expression(depth + 1)} IN ({expression(depth + 1)}, 2)",
                    lambda: f"g({expression(depth + 1)}, {expression(depth + 1)}) /* c */",
                ]
            )()

        compared = 0
        for _ in range(1500):
            sql = f"SELECT {expression(0)}, {expression(0)} FROM t WHERE {expression(0)}"
            compared += self.check(lambda m: m.transpile(sql, pretty=True), sql)
            compared += self.check(lambda m: m.transpile(sql), sql)
        self.assertGreater(compared, 1500)

    def test_recorded_base_cases(self):
        """Every recorded case of the base dialect that is ported."""
        cases = ROOT / "tests" / "conformance" / "cases.jsonl"
        if not cases.exists():
            self.skipTest("tests/conformance/cases.jsonl is not there")
        compared = 0
        listed = json.loads((ROOT / "tests" / "conformance" / "deviations.json").read_text(encoding="utf-8"))
        ours = {entry["id"]: entry["ferrosql"] for entry in listed if "ferrosql" in entry}
        for line in cases.read_text(encoding="utf-8").splitlines():
            case = json.loads(line)
            if case["op"] not in ("validate_identity", "validate_all", "transpile"):
                continue
            if case["read"] or case["write"] or case.get("env"):
                continue
            expect = case["expect"]
            if "sql" not in expect or "logs" in expect or "warning" in expect:
                continue
            options = {k: v for k, v in case["opts"].items() if k == "pretty"}
            if set(case["opts"]) - {"pretty", "direction", "unsupported_level"}:
                continue
            try:
                got = port.transpile(case["input"], **options)
            except NotImplementedError:
                continue
            want = ours.get(case["id"], expect["sql"])
            self.assertEqual(got, want if isinstance(want, list) else [want], case["id"])
            compared += 1
        self.assertGreater(compared, 700)


def howmany(self, expression):
    this = expression.this
    if this is not None and this.key == "distinct":
        return self.func("HOWMANY_DISTINCT", *this.expressions)
    return f"HOWMANY({self.sql(this)})"


def real_builder(args):
    return exp.Count(this=args[0])


def port_builder(args):
    return port_exp.Count(this=args[0])


class RealDialect(sqlglot.Dialect):
    class Parser(sqlglot.parser.Parser):
        FUNCTIONS = {**sqlglot.parser.Parser.FUNCTIONS, "HOWMANY": real_builder}

    class Generator(sqlglot.generator.Generator):
        count_sql = howmany


class PortDialect(port.Dialect):
    class Parser(port.Dialect.Parser):
        FUNCTIONS = {**port.Dialect.Parser.FUNCTIONS, "HOWMANY": port_builder}

    class Generator(port.Dialect.Generator):
        count_sql = howmany


class Overrides(unittest.TestCase):
    INPUTS = [
        "SELECT COUNT(x) FROM t",
        "SELECT HOWMANY(x), HOWMANY(a + 1) FROM t",
        "SELECT COUNT(DISTINCT a, b), COUNT(COUNT(y)) FROM t",
        "SELECT howmany(x) OVER (PARTITION BY y) FROM t",
    ]

    def test_method_and_function(self):
        for sql in self.INPUTS:
            want = sqlglot.transpile(sql, read=RealDialect, write=RealDialect)
            self.assertEqual(port.transpile(sql, read=PortDialect, write=PortDialect), want)
            self.assertEqual(
                repr(port.parse_one(sql, read=PortDialect)),
                repr(sqlglot.parse_one(sql, read=RealDialect)),
            )

    def test_without_the_override_nothing_changes(self):
        sql = "SELECT HOWMANY(x), COUNT(y) FROM t"
        self.assertEqual(port.transpile(sql), sqlglot.transpile(sql))

    def test_transforms(self):
        class Shout(port.Dialect):
            class Generator(port.Dialect.Generator):
                TRANSFORMS = {
                    **port.Dialect.Generator.TRANSFORMS,
                    port_exp.Column: lambda self, e: self.sql(e.this).upper(),
                }

                def select_sql(self, expression):
                    # a helper of the subclass is reachable
                    return "SELECT " + self.listed(expression.expressions)

                def listed(self, expressions):
                    return self.expressions(sqls=expressions, flat=True)

        self.assertEqual(port.transpile("SELECT a, t.b FROM t", write=Shout), ["SELECT A, B"])

    def test_the_python_error_surfaces(self):
        class Broken(port.Dialect):
            class Generator(port.Dialect.Generator):
                def column_sql(self, expression):
                    raise KeyError("boom")

        class BrokenParser(port.Dialect):
            class Parser(port.Dialect.Parser):
                FUNCTIONS = {"F": lambda args: 1 / 0}

        with self.assertRaises(KeyError):
            port.transpile("SELECT a", write=Broken)
        with self.assertRaises(ZeroDivisionError):
            port.transpile("SELECT F(1)", read=BrokenParser)

    def test_errors_of_the_glue(self):
        with self.assertRaises(ValueError):
            port.transpile("SELECT 1", read="nope")

    def test_nodes(self):
        sql = "SELECT f(a, 1) AS b FROM t"
        node, real = port.parse_one(sql), sqlglot.parse_one(sql)
        self.assertEqual(node.key, "select")
        alias, real_alias = node.expressions[0], real.expressions[0]
        self.assertEqual(alias.this.this, real_alias.this.this)
        self.assertIsNone(alias.args.get("expression"))
        build = lambda m, a: repr(
            m.Anonymous(this="g", expressions=[a.this.expressions[0].copy(), m.convert(2)])
        )
        self.assertEqual(build(port_exp, alias), build(exp, real_alias))


class Bindings(unittest.TestCase):
    """Threads and callbacks, which sqlglot, being Python, allows."""

    def both(self, scenario):
        def run(module):
            def load(name):
                return importlib.import_module(f"{module.__name__}.{name}")

            return scenario(module, load)

        self.assertEqual(run(port), run(sqlglot))

    def test_objects_cross_threads(self):
        def scenario(module, load):
            annotate = load("optimizer.annotate_types")
            planner, python = load("planner"), load("executor.python")
            schemas = load("schema")
            schema = schemas.MappingSchema({"t": {"a": "int"}})
            annotator = annotate.TypeAnnotator(schema)
            tables = load("executor.table").ensure_tables({"t": [{"a": 1}]})
            plan = planner.Plan(module.parse_one("SELECT 1 + 1 AS x"))
            runner = python.PythonExecutor(tables=tables)

            def use():
                return (
                    schema.column_names("t"),
                    annotator.annotate(module.parse_one("SELECT 1")).selects[0].type.sql(),
                    tables.find(module.expressions.to_table("t")).rows,
                    plan.root.name,
                    runner.execute(plan).rows,
                )

            with ThreadPoolExecutor(4) as pool:
                return [found.result() for found in [pool.submit(use) for _ in range(20)]][-1]

        # One annotator used by several threads at once is not part of this
        self.both(scenario)

    def test_coercion_uses_its_schema(self):
        def scenario(module, load):
            annotate = load("optimizer.annotate_types")
            schemas, kinds = load("schema"), module.expressions.DType
            schema = schemas.MappingSchema({"t": {"a": "int", "b": "text"}})

            def coerce(left, right):
                schema.column_names("t")
                schema.add_table("u", {"c": "int"})
                return kinds.INT

            annotator = annotate.TypeAnnotator(
                schema, binary_coercions={(kinds.INT, kinds.TEXT): coerce}
            )
            query = annotator.annotate(module.parse_one("SELECT t.a + t.b AS x FROM t AS t"))
            return query.selects[0].type.sql(), schema.column_names("u")

        self.both(scenario)

    def test_annotator_keeps_its_nodes_after_a_bad_argument(self):
        def scenario(module, load):
            annotate = load("optimizer.annotate_types")
            annotator = annotate.TypeAnnotator(load("schema").MappingSchema())
            query = module.parse_one("SELECT 1 + 1")
            annotator.annotate(query)
            with self.assertRaises(Exception):
                annotator.annotate("x")
            return len(annotator._visited)

        self.both(scenario)

    def test_parse_with_a_schema_of_its_own(self):
        def scenario(module, load):
            class Fixed(load("schema").Schema):
                dialect = None
                empty = False
                supported_table_args = ("this",)

                def add_table(self, *args, **kwargs):
                    pass

                def column_names(self, *args, **kwargs):
                    return ["a"]

                def get_column_type(self, *args, **kwargs):
                    return module.expressions.DataType.build("bigint")

                def has_column(self, *args, **kwargs):
                    return True

                def find(self, *args, **kwargs):
                    return None

                def get_udf_type(self, *args, **kwargs):
                    return module.expressions.DataType.build("unknown")

            query = module.parse_one("SELECT t.a + 1 FROM t", schema=Fixed())
            return query.selects[0].type.sql()

        self.both(scenario)


class Find(unittest.TestCase):
    """Searches by class, which skip making objects for the nodes that do not match."""

    both = Bindings.both

    def test_find(self):
        sql = (
            "WITH c AS (SELECT x, MY(y) FROM t) SELECT a + 1, COUNT(*) FROM c JOIN (SELECT a FROM u) AS s"
            " ON s.a = c.x WHERE a IN (SELECT b FROM v WHERE b = c.x) AND NOT d"
        )

        def scenario(module, load):
            exp = module.exp

            class MyColumn(exp.Column):
                pass

            class Named(abc.ABC):
                @classmethod
                def __subclasshook__(cls, other):
                    return other.__name__.startswith("T")

            def fresh():
                tree = module.parse_one(sql)
                column = tree.find(exp.Column)
                column.replace(MyColumn(**column.args))
                return tree

            tree = fresh()
            types = [
                (exp.Column,), (MyColumn,), (exp.Condition,), (exp.Func, exp.Query), (exp.Expr,),
                (Named,), (), ((exp.Table, exp.Join),), (exp.Column | exp.Table,),
            ]
            find_in_scope = load("optimizer.scope").find_all_in_scope
            found = [
                [list(map(repr, tree.find_all(*kinds, bfs=bfs))), repr(tree.find(*kinds, bfs=bfs))]
                for kinds in types
                for bfs in (True, False)
            ]
            found += [list(map(repr, find_in_scope(tree, *kinds))) for kinds in types[:-1]]
            for node in list(tree.walk()):
                found += [repr(node.find_ancestor(*kinds)) for kinds in types]
            # The tree is edited while it is searched: pending nodes stay, children are read late
            for edit in (
                lambda node: node.pop(),
                lambda node: node.replace(exp.column("z")),
                lambda node: node.parent and node.parent.pop(),
                lambda node: node.set("this", exp.column("z", table="w")),
            ):
                for bfs in (True, False):
                    tree, seen = fresh(), []
                    for node in tree.find_all(exp.Column, exp.Identifier, exp.Where, bfs=bfs):
                        seen.append(repr(node))
                        if len(seen) < 8:
                            edit(node)
                    found.append((seen, repr(tree)))
            try:
                found.append(tree.find(1))
            except TypeError:
                found.append("TypeError")
            return found

        self.both(scenario)


class DatabricksDuckdb(unittest.TestCase):
    """Differences found on corpora and random queries read and written as these dialects."""

    both = Bindings.both

    def test_transpile(self):
        for sql, write in [
            ("CREATE TABLE t (s STRUCT<a: STRING NOT NULL, b: INT>)", "spark"),
            ("CREATE TABLE t (s STRUCT<a: STRING NOT NULL, b: INT>)", "databricks"),
            ("SELECT DATE_ADD('2011-11-11', 1E1)", "spark"),
            ("SELECT DATE()", "duckdb"),
        ]:
            self.both(lambda m, _: outcome(m, lambda m: m.transpile(sql, "duckdb", write)))

    def test_pretty_partition_by_range(self):
        sql = "ALTER TABLE t PARTITION BY RANGE (b) (PARTITION p0 VALUES LESS THAN (5))"
        self.both(lambda m, _: m.transpile(sql, "mysql", "databricks", pretty=True))

    def test_lineage_shows_inferred_tables(self):
        sql = "SELECT '' AS c0, COALESCE(b, t) AS c1 FROM y AS q00"
        for dialect in ("databricks", "duckdb"):

            def scenario(_, load):
                node = load("lineage").lineage("c1", sql, {}, dialect=dialect)
                return node.source.sql(dialect)

            self.both(scenario)

    def test_lineage_html_highlights_the_column(self):
        def scenario(_, load):
            node = load("lineage").lineage("a", "SELECT a, b FROM y", {}, dialect="duckdb")
            return [(n["label"], n["title"]) for n in node.to_html(dialect="duckdb").nodes.values()]

        self.both(scenario)

    def test_canonicalize_casts_to_the_column_type(self):
        def scenario(module, load):
            query = module.parse_one("SELECT x.d = x.s AS c FROM x AS x", "spark")
            schema = {"x": {"d": "DATE", "s": "STRING"}}
            tree = load("optimizer").optimize(query, schema=schema, dialect="spark")
            return [repr(cast.args["to"]) for cast in tree.find_all(module.expressions.Cast)]

        self.both(scenario)

    def test_canonicalize_parenthesizes_an_int_predicate(self):
        def scenario(module, load):
            query = module.parse_one("SELECT * FROM t WHERE t.a AND (t.a | 1)", "duckdb")
            optimize = load("optimizer").optimize
            return optimize(query, schema={"t": {"a": "INT"}}, dialect="duckdb").sql("duckdb")

        self.both(scenario)

    def test_errors_of_lineage_and_annotate_types(self):
        for sql in [
            "SELECT SUM(a) AS s, COUNT(a) FROM t",
            "SELECT COUNT(*) FROM t",
            "SELECT x FROM (SELECT 1 AS y UNION SELECT 2) AS s",
            "SELECT * FROM t PIVOT (SUM(a) FOR b IN ()) AS p",
            "SELECT * FROM t PIVOT (SUM(a) FOR b IN (1, 1))",
        ]:

            def scenario(module, load):
                schema = {"t": {"a": "INT", "b": "INT"}}

                def names(m):
                    found = load("lineage").lineage(None, sql, schema, dialect="duckdb")
                    return {key: node.name for key, node in found.items()}

                return outcome(module, names)

            self.both(scenario)


if __name__ == "__main__":
    unittest.main(argv=[os.path.basename(__file__), "-v"])
