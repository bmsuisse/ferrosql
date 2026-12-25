"""Hand built trees and statements for the generator branches that parsed SQL seldom reaches."""

import importlib
import unittest

from parity import Differences, ferrosql, outcome, sqlglot

DIALECTS = sorted(d.value for d in sqlglot.dialects.Dialects)


def number(e, value):
    literal = e.Literal.number(str(abs(value)))
    return e.Neg(this=literal) if value < 0 else literal


def select(e, *projections, **args):
    return e.Select(expressions=list(projections), from_=e.From(this=e.table_("t")), **args)


def bracket(e, index, **args):
    return e.Bracket(this=e.column("a"), expressions=[index], **args)


def pivot(e, values, columns, aggregations, **args):
    field = e.In(this=e.column("k"), expressions=values(e))
    table = e.table_("t")
    pivot = e.Pivot(expressions=aggregations(e), fields=[field], columns=[e.to_identifier(c) for c in columns], **args)
    table.set("pivots", [pivot])
    return e.Select(expressions=[e.Star()], from_=e.From(this=table))


def letters(e):
    return [e.Literal.string("a"), e.Literal.string("b")]


def two_sums(e):
    return [e.alias_(e.Sum(this=e.column("v")), "s"), e.Max(this=e.column("v"))]


def one_sum(e):
    return [e.Sum(this=e.column("v"))]


def typed(e, dtype):
    column = e.column("m")
    column.type = dtype
    return column


def connect(e, *projections, prior=None):
    condition = e.EQ(this=e.Prior(this=prior) if prior is not None else e.Prior(), expression=e.column("p"))
    return select(e, *projections, connect=e.Connect(connect=condition, start=e.column("s")))


def update(e, source):
    return e.Update(
        this=e.table_("t"),
        expressions=[e.EQ(this=e.column("a", "t"), expression=e.column("b")), e.EQ(this=e.Var(this="c"), expression=e.column("d"))],
        from_=source,
    )


def joined(e):
    table = e.table_("u")
    table.set("joins", [e.Join(this=e.table_("v"), on=e.column("x")), e.Join(this=e.table_("w"), using=[e.to_identifier("y")])])
    return e.From(this=table)


def decimal(e, *params):
    return e.DataType(this=e.DType.BIGDECIMAL, expressions=list(params))


TREES = {
    # an array offset which does not fit a machine word, or whose sum does not
    "huge index": lambda e: bracket(e, number(e, 10**40), offset=0),
    "huge negative index": lambda e: bracket(e, number(e, -(10**40)), offset=0),
    "carried index": lambda e: bracket(e, number(e, 10**40 - 1), offset=0),
    "borrowed index": lambda e: bracket(e, number(e, 10**40), offset=1),
    "bracket of nothing": lambda e: e.Bracket(this=e.Bracket(expressions=[number(e, 1)]), expressions=[number(e, 2)]),
    "bracket of an empty paren": lambda e: e.Bracket(this=e.Paren(), expressions=[number(e, 1)]),
    "typed map": lambda e: e.Bracket(this=typed(e, "map<text, int>"), expressions=[e.Literal.string("k")]),
    "update of a column": lambda e: e.Update(this=e.column("t"), expressions=[e.EQ(this=e.column("a"), expression=e.column("b"))], from_=e.From(this=e.table_("u"))),
    "interval in a refresh": lambda e: e.AutoRefreshProperty(this=e.Interval(this=e.Literal.string("1"), unit=e.var("DAY"))),
    "function specification": lambda e: e.FunctionSpecification(),
    "model attribute": lambda e: e.ModelAttribute(),
    "teradata title": lambda e: e.TeradataTitle(this=e.column("a")),
    "teradata named": lambda e: e.TeradataNamed(this=e.column("a")),
    "array size": lambda e: e.ArraySize(this=e.column("a")),
    "set operation with cte and limit": lambda e: e.Union(
        this=select(e, e.column("a"), with_=e.With(expressions=[e.CTE(this=select(e, e.column("b")), alias=e.TableAlias(this=e.to_identifier("c")))])),
        expression=select(e, e.column("a")),
        limit=e.Limit(expression=number(e, 1)),
    ),
    "pivot, identified strings": lambda e: pivot(e, letters, ["a_s", "a_m", "b_s", "b_m"], two_sums, identify_pivot_strings=True),
    "pivot, prefixed": lambda e: pivot(e, letters, ["a_s", "a_m", "b_s", "b_m"], two_sums, prefixed_pivot_columns=True),
    "pivot, other prefix": lambda e: pivot(e, letters, ["x_s", "x_m"], two_sums, identify_pivot_strings=True),
    "pivot, no values": lambda e: pivot(e, lambda e: [], ["a"], one_sum, prefixed_pivot_columns=True),
    "pivot, naming": lambda e: pivot(e, letters, ["a", "b"], one_sum, pivot_column_naming="agg_name_if_multiple"),
    "connect by": lambda e: connect(e, e.Star(), e.column("level"), prior=e.column("id")),
    "connect by root of nothing": lambda e: connect(e, e.ConnectByRoot(), prior=e.column("id")),
    "prior of nothing": lambda e: connect(e, e.column("a")),
    "update joined": lambda e: update(e, joined(e)),
    "update from nothing": lambda e: update(e, e.From()),
    "decimal of words": lambda e: decimal(e, e.DataTypeParam(this=e.Literal.string("x")), e.DataTypeParam()),
    "decimal of a plain string": lambda e: decimal(e, "38", e.var("MAX")),
    "decimal of nothing": lambda e: decimal(e),
    "timestamp of nothing": lambda e: e.DataType(this=e.DType.TIMESTAMP),
    "binary pad to an int": lambda e: e.Pad(this=e.cast("a", "binary"), expression=e.cast("n", "int"), is_left=True),
    "posexplode of three names": lambda e: e.Aliases(this=e.Posexplode(this=e.column("a")), expressions=[e.to_identifier(c) for c in "xyz"]),
    "bad unicode escape": lambda e: e.UnicodeString(this="\\+FFFFFF"),
    "bytes": lambda e: e.ByteString(this="a", is_bytes=True),
    "text as bytes": lambda e: e.ByteString(this="a"),
    "window of nothing": lambda e: e.Window(this=e.Filter(), partition_by=[e.column("a")]),
    "count window of nothing": lambda e: e.Window(this=e.ArgMax(this=e.Window(), count=number(e, 2), include_nulls=True)),
    "properties without parent": lambda e: e.Create(this=e.table_("t"), kind="TABLE", properties=e.Properties(expressions=[e.EngineProperty(this=e.var("x"))])),
}

OPTIONS = ("", "pretty", "IMMEDIATE")

STATEMENTS = (
    ("postgres", "SELECT * INTO UNLOGGED t FROM x"),
    ("duckdb", "SELECT x[1] FROM (SELECT [1] AS x, [2] AS x) AS s"),
    ("duckdb", "SELECT SUM(a ORDER BY b DESC NULLS LAST) OVER (ORDER BY c ASC NULLS FIRST) FROM t"),
    ("", "SELECT RANK() OVER (ORDER BY a DESC NULLS LAST, b NULLS FIRST), ARRAY_AGG(c ORDER BY d DESC NULLS LAST)"),
    ("duckdb", "SELECT y.x[1] FROM (SELECT [1] AS x) AS s"),
    ("snowflake", "SELECT ADD_MONTHS(CURRENT_DATE, 1), ADD_MONTHS(CURRENT_TIMESTAMP, 1.5)"),
    ("bigquery", "SELECT CAST(x AS BYTES), b'a', rb'b'"),
    ("redshift", "CREATE MATERIALIZED VIEW v AUTO REFRESH YES AS SELECT INTERVAL '1 day'"),
)


def build(package, name, write, option):
    module = importlib.import_module(package)
    options = {"pretty": {"pretty": True}, "IMMEDIATE": {"unsupported_level": module.ErrorLevel.IMMEDIATE}}.get(option, {})
    return TREES[name](module.expressions).sql(write, **options)


class TestCorners(Differences, unittest.TestCase):
    def test_trees(self):
        for name in TREES:
            for write in DIALECTS:
                for options in OPTIONS:
                    case = (name, write, options)
                    self.check(case, outcome(build, "sqlglot", *case), outcome(build, "ferrosql", *case))

    def test_statements(self):
        for read, sql in STATEMENTS:
            for write in DIALECTS:
                case = (sql, read, write)
                expected = outcome(sqlglot.transpile, sql, read=read, write=write)
                self.check(case, expected, outcome(ferrosql.transpile, sql, read=read, write=write))

    def test_offset_which_is_a_node(self):
        # sqlglot subtracts the node from the dialect's offset; only numbers are ported
        def written(package):
            e = importlib.import_module(package).expressions
            return bracket(e, number(e, 1), offset=e.column("o")).sql()

        self.assertEqual(outcome(written, "sqlglot")[0], "ok")
        self.assertEqual(outcome(written, "ferrosql")[0], "error")

    def test_too_deep(self):
        # sqlglot exhausts Python's stack; ferrosql raises its own error
        tree = ferrosql.expressions.column("a")
        for _ in range(20_000):
            tree = ferrosql.expressions.Paren(this=tree)
        self.assertEqual(outcome(tree.sql)[0], "error")


if __name__ == "__main__":
    unittest.main()
