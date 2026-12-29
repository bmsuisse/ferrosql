"""What a package written against sqlglot passes in: it must be taken as sqlglot takes it."""

import enum
import pickle
import subprocess
import sys

import pytest

from ferrosql import exp, parse_one, select
from ferrosql.dialects import DuckDB, Postgres


class Items(list):
    pass


class Text(str):
    pass


class Bound(str, enum.Enum):
    ROW = "CURRENT ROW"


def column(name="a"):
    return exp.column(name)


@pytest.mark.parametrize(
    "items",
    [
        lambda: (column(),),
        lambda: Items([column()]),
        lambda: (column() for _ in range(1)),
        lambda: {1: column()}.values(),
    ],
    ids=["tuple", "list subclass", "generator", "dict view"],
)
def test_iterables_are_rendered(items):
    assert exp.Order(expressions=items()).sql() == "ORDER BY a"
    order = exp.Order()
    order.set("expressions", items())
    assert order.sql() == "ORDER BY a"
    assert exp.Anonymous(this="f", expressions=items()).sql() == "F(a)"
    assert exp.Select(expressions=items()).sql() == "SELECT a"
    assert exp.Window(this=exp.Sum(this=column("x")), partition_by=items(), over="OVER").sql() == (
        "SUM(x) OVER (PARTITION BY a)"
    )


def test_subclasses_of_str_and_int_are_their_value():
    assert exp.Column(this=exp.Identifier(this=Text("a"))).sql() == "a"
    assert exp.Var(this=Bound.ROW).sql() == "CURRENT ROW"
    assert exp.WindowSpec(kind=Text("ROWS"), start=Bound.ROW).sql() == "ROWS BETWEEN CURRENT ROW AND CURRENT ROW"
    number = enum.IntEnum("Number", {"TWO": 2}).TWO
    assert type(exp.Literal(this=number, is_string=False).this) is int
    # `meta` keeps the object itself
    node = column()
    node.meta["bound"] = Bound.ROW
    assert node.meta["bound"] is Bound.ROW


def test_a_tuple_gives_its_nodes_no_parent():
    order = exp.Order(expressions=(column(),))
    item = order.expressions[0]
    assert type(order.args["expressions"]) is tuple and type(order.expressions) is tuple
    assert item is order.expressions[0]
    assert item.parent is None and item.arg_key is None
    assert [type(node) for node in order.walk()] == [exp.Order]
    assert list(order.find_all(exp.Column)) == []
    assert repr(order) == "Order(expressions=(Column(\n      this=Identifier(this=a, quoted=False)),))"


def test_a_tuple_is_shared_by_copies_and_hashed():
    order = exp.Order(expressions=(column(),))
    copy = order.copy()
    assert copy.expressions[0] is order.expressions[0]
    assert order == exp.Order(expressions=(column(),))
    assert order != exp.Order(expressions=(column("b"),))
    assert order != exp.Order(expressions=[column()])
    assert pickle.loads(pickle.dumps(order)).sql() == "ORDER BY a"
    # A tree joined to another one, and a collection of unused nodes, keep the tuple's nodes
    query = select("x").from_("t")
    for _ in range(3000):
        query = query.copy()
    query.set("order", order)
    assert query.sql() == "SELECT x FROM t ORDER BY a"
    assert query.sql("duckdb") == "SELECT x FROM t ORDER BY a"


def test_list_methods_on_a_tuple_as_sqlglot():
    order = exp.Order(expressions=(column(),))
    with pytest.raises(TypeError):
        order.set("expressions", column("b"), index=0)
    order.append("expressions", column("b"))
    assert order.sql() == "ORDER BY b"
    with pytest.raises(ValueError, match="Unsupported expression type"):
        exp.Alias(this=(column(),), alias="x").sql()


def test_null_ordering_of_a_window_built_with_tuples():
    # ibis: sqlglot finds no window above an `Ordered` in a tuple, so it emulates the null order
    ordered = exp.Ordered(this=column("l"), desc=False, nulls_first=False)
    window = exp.Window(
        this=exp.Sum(this=column("l")), order=exp.Order(expressions=(ordered,)), over="OVER"
    )
    assert window.sql("mysql") == "SUM(l) OVER (ORDER BY CASE WHEN l IS NULL THEN 1 ELSE 0 END, l ASC)"
    assert parse_one("SELECT SUM(l) OVER (ORDER BY l) FROM t").sql("mysql") == (
        "SELECT SUM(l) OVER (ORDER BY l) FROM t"
    )


def test_generator_class_attributes_are_applied():
    class Fetch(Postgres):
        class Generator(Postgres.Generator):
            LIMIT_FETCH = "FETCH"
            TYPE_MAPPING = {**Postgres.Generator.TYPE_MAPPING, exp.DataType.Type.TEXT: "MYTEXT"}

    class Below(Fetch):
        class Generator(Fetch.Generator):
            JOIN_HINTS = False

    for dialect in (Fetch, Below):
        sql = parse_one("select cast(a as text) from t limit 1").sql(dialect)
        assert sql == "SELECT CAST(a AS MYTEXT) FROM t FETCH FIRST 1 ROWS ONLY"
    assert Below.Generator.LIMIT_FETCH == "FETCH"
    assert parse_one("select cast(a as text)").sql("postgres") == "SELECT CAST(a AS TEXT)"


def test_a_built_in_generator_changed_in_place():
    # In a process of its own: the change holds for good, as with sqlglot
    code = """
from ferrosql import exp, parse_one
from ferrosql.dialects import SQLite, Oracle
SQLite.Generator.TYPE_MAPPING |= {exp.DataType.Type.BOOLEAN: "BOOLEAN"}
Oracle.Generator.TYPE_MAPPING[exp.DataType.Type.TEXT] = "LONGTEXT"
Oracle.Generator.TZ_TO_WITH_TIME_ZONE = True
assert parse_one("select cast(a as boolean)").sql("sqlite") == "SELECT CAST(a AS BOOLEAN)"
assert parse_one("select cast(a as text)").sql("oracle") == "SELECT CAST(a AS LONGTEXT)"
assert "TIME ZONE" in parse_one("select cast(a as timestamptz)").sql("oracle")
"""
    subprocess.run([sys.executable, "-c", code], check=True)


def test_an_attribute_set_inside_a_method():
    class Braces(Postgres):
        class Generator(Postgres.Generator):
            def datatype_sql(self, expression):
                before = self.STRUCT_DELIMITER
                self.STRUCT_DELIMITER = ("{", "}")
                sql = super().datatype_sql(expression)
                self.STRUCT_DELIMITER = before
                return sql + (str(before) if expression.is_type("struct") else "")

    sql = exp.Cast(this=exp.column("a"), to=exp.DataType.build("struct<x int>", dialect="duckdb")).sql(Braces)
    assert sql == "CAST(a AS STRUCT{x INT}('<', '>'))"


@pytest.mark.parametrize(
    "holder, name, value",
    [
        ("Parser", "MODIFIERS_ATTACHED_TO_SET_OP", False),
        ("Parser", "NO_PAREN_FUNCTIONS", {}),
        ("Parser", "_parse_select", lambda self: None),
        ("Generator", "TOKEN_MAPPING", {}),
        ("Generator", "RESERVED_KEYWORDS", {"a"}),
        ("Generator", "query_modifiers", lambda self, expression: ""),
        ("Generator", "_replace_line_breaks", lambda self, sql: sql),
    ],
)
def test_an_override_the_core_would_ignore_is_refused(holder, name, value):
    base = getattr(DuckDB, holder)
    with pytest.raises(NotImplementedError, match=name):
        type(holder, (base,), {name: value})
    mixin = type("Mixin", (), {name: value})
    with pytest.raises(NotImplementedError, match=name):
        type(holder, (mixin, base), {})
    with pytest.raises(NotImplementedError, match=name):
        setattr(base, name, value)


def test_own_names_of_a_parser_or_generator_are_kept():
    class Own(DuckDB):
        class Parser(DuckDB.Parser):
            MY_FUNCTIONS = ("x",)
            FUNCTIONS = {**DuckDB.Parser.FUNCTIONS, "DOUBLE_IT": lambda args: exp.Add(this=args[0], expression=args[0].copy())}

            def _build_mine(self):
                return None

        class Generator(DuckDB.Generator):
            MY_PREFIX = "x"

            def my_helper(self):
                return self.MY_PREFIX

            def column_sql(self, expression):
                return self.my_helper() + super().column_sql(expression)

    assert parse_one("select double_it(a)", read=Own).sql(Own) == "SELECT xa + xa"


@pytest.mark.parametrize(
    "sql, method, expected",
    [
        ("select a from t", "from_", "SELECT a FROM u"),
        ("select a from t", "limit", "SELECT a FROM t LIMIT 1"),
        ("select a from t", "offset", "SELECT a FROM t OFFSET 1"),
        ("select a union select b", "limit", "SELECT a UNION SELECT b LIMIT 1"),
        ("select a union select b", "offset", "SELECT a UNION SELECT b OFFSET 1"),
        ("update t set a = 1", "from_", "UPDATE t SET a = 1 FROM u"),
        ("update t set a = 1", "returning", "UPDATE t SET a = 1 RETURNING a"),
        ("delete from t", "returning", "DELETE FROM t RETURNING a"),
        ("insert into t select 1", "returning", "INSERT INTO t SELECT 1 RETURNING a"),
    ],
)
def test_builders_take_expression_by_name(sql, method, expected):
    value = {"from_": "u", "returning": "a"}.get(method, 1)
    assert getattr(parse_one(sql), method)(expression=value).sql() == expected
