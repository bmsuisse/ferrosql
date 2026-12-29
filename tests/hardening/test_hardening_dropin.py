"""What a package written against sqlglot passes in: it must be taken as sqlglot takes it."""

import enum
import pickle

import pytest

from ferrosql import exp, parse_one, select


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
