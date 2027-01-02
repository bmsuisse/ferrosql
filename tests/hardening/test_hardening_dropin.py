"""What a package written against sqlglot passes in: it must be taken as sqlglot takes it."""

import enum
import gc
import itertools
import json
import pickle
import re
import subprocess
import sys
import weakref
from pathlib import Path

import pytest

from ferrosql import exp, from_, parse_one, select
from ferrosql.dialects import BigQuery, Dialect, Dialects, DuckDB, MySQL, Postgres, Snowflake
from ferrosql.dialects.dialect import rename_func
from ferrosql.errors import OptimizeError
from ferrosql.optimizer.qualify_columns import Resolver
from ferrosql.optimizer.scope import build_scope
from ferrosql.planner import Aggregate, Join, Plan, Scan, SetOperation, Sort
from ferrosql.schema import MappingSchema
from ferrosql.transforms import eliminate_qualify, preprocess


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
        lambda: {1: column()}.values(),
    ],
    ids=["tuple", "list subclass", "dict view"],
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
    run_python(code)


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


def test_rename_func_and_preprocess():
    class Renamed(DuckDB):
        class Generator(DuckDB.Generator):
            TRANSFORMS = {
                **DuckDB.Generator.TRANSFORMS,
                exp.ArraySize: rename_func("length"),
                exp.Select: preprocess([eliminate_qualify]),
                exp.Lower: preprocess([lambda e: exp.Upper(this=e.this)]),
            }

    sql = "select array_size(a), lower(b) from t qualify row_number() over () = 1"
    assert parse_one(sql, read="duckdb").sql(Renamed) == (
        "SELECT _c, _c_2 FROM (SELECT LENGTH(a) AS _c, UPPER(b) AS _c_2, ROW_NUMBER() OVER () AS _w FROM t) AS _t "
        "WHERE _w = 1"
    )


def test_resolver():
    schema = MappingSchema({"t": {"a": "int", "b": "int"}, "u": {"c": "int"}})
    scope = build_scope(parse_one("select b, c from t join u on a = c"))
    resolver = Resolver(scope, schema)
    assert list(resolver.get_source_columns("t")) == ["a", "b"]
    assert resolver.all_columns == {"a", "b", "c"}
    assert not resolver.has_unknown_sources
    column = scope.expression.selects[1]
    assert resolver.get_table(column) == exp.to_identifier("u")
    assert resolver.get_table(column, source_columns={"other": ["c"]}) == exp.to_identifier("other")
    with pytest.raises(OptimizeError, match="Unknown table"):
        resolver.get_source_columns("nope")


def test_the_steps_of_a_plan_have_their_classes_and_fields():
    plan = Plan(parse_one("select a, sum(b) as s from t join u on t.k = u.k group by a order by s"))
    steps, seen = [plan.root], {}
    while steps:
        step = steps.pop()
        seen[type(step)] = step
        steps.extend(step.dependencies)
    assert set(seen) == {Aggregate, Join, Scan, Sort}
    assert seen[Join].joins["u"]["side"] == ""
    assert [key.sql() for key in seen[Join].joins["u"]["join_key"]] == ["u.k"]
    assert isinstance(seen[Sort].key, list)
    assert seen[Scan].source.alias_or_name in {"t", "u"}
    union = Plan(parse_one("select 1 union select 2")).root
    assert isinstance(union, SetOperation) and union.op is exp.Union and union.distinct


def test_the_names_that_packages_import():
    from ferrosql.dialects.dialect import DialectType, UNESCAPED_SEQUENCES  # noqa: F401
    from ferrosql.helper import AutoName, ensure_collection, ensure_list, first, subclasses
    from ferrosql.lineage import SqlglotError, exp as lineage_exp, maybe_parse

    assert UNESCAPED_SEQUENCES["\\n"] == "\n"
    with pytest.raises(TypeError):
        UNESCAPED_SEQUENCES["\\x"] = "x"
    assert ensure_list(None) == [] and ensure_list((1,)) == [1] and ensure_list("a") == ["a"]
    assert ensure_collection("a") == ["a"] and ensure_collection({1}) == {1}
    assert first({7}) == 7
    assert AutoName("Kind", {"A": enum.auto()}).A.value == "A"
    assert subclasses("ferrosql.exp", exp.SetOperation, {exp.SetOperation}) == [exp.Except, exp.Intersect, exp.Union]
    assert lineage_exp is exp and maybe_parse("a").name == "a" and issubclass(SqlglotError, Exception)
    assert exp.UNWRAPPED_QUERIES == (exp.Select, exp.SetOperation)
    assert exp.ExpOrStr and exp.IntoType and exp.DATA_TYPE
    for dialect in (Postgres, DuckDB):
        assert dialect.Generator.TYPE_MAPPING[exp.DataType.Type.MEDIUMTEXT] == "TEXT"


@pytest.mark.parametrize(
    "call",
    [
        lambda node: select(node),
        lambda node: from_(node),
        lambda node: select("1").from_(node),
        lambda node: select("1").order_by(node),
        lambda node: select("1").limit(node),
        lambda node: select("1").from_("t").join(node),
        lambda node: parse_one("select 1 union select 2").select(node),
        lambda node: select("1").offset(node),
        lambda node: exp.delete("t", node),
    ],
)
def test_a_builder_keeps_the_callers_argument(call):
    node = exp.column("z")
    built = call(node)
    node.this.set("this", "y")
    assert "y" in built.sql() and "z" not in built.sql()


def test_a_later_change_of_the_argument_is_seen():
    sub = parse_one("SELECT col1 FROM t ORDER BY col1").subquery("q")
    outer = select("col1").from_(sub)
    sub.this.set("order", None)
    assert outer.sql() == "SELECT col1 FROM (SELECT col1 FROM t) AS q"


@pytest.mark.parametrize(
    "call",
    [
        lambda node: select("1").where(node),
        lambda node: select("1").from_("t").join("u", on=node),
        lambda node: select("1").distinct(node),
        lambda node: select("1").union(node),
        lambda node: select("1").with_("c", node),
        lambda node: select("1").from_("t").join(node, join_alias="j"),
    ],
)
def test_the_builders_that_copy_their_argument(call):
    node = parse_one("select z")
    assert not any(found is node for found in call(node).walk())


@pytest.mark.parametrize(
    "sql",
    [
        "select A from t union all select B from t",
        "(select A from t union select B from t) except select C from t",
        "select * from (select A from t) as s",
        "create table x as select A from t",
    ],
)
def test_assigning_into_selects_changes_the_tree(sql):
    query = parse_one(sql)
    if isinstance(query, exp.Create):
        selects = query.selects
    else:
        selects = query.find(exp.Subquery).selects if "* from (" in sql else query.selects
    selects[0] = exp.alias_(exp.column("A"), "a", quoted=True)
    assert 'SELECT A AS "a"' in query.sql()


def run_python(code):
    # A process of its own: `sys.modules` of this one must stay as it is
    subprocess.run([sys.executable, "-c", code], check=True)


def test_install_as_sqlglot():
    run_python("""
import importlib.util, sys
import ferrosql
assert "sqlglot" not in sys.modules
ferrosql.install_as_sqlglot()
ferrosql.install_as_sqlglot()

import sqlglot
import sqlglot.expressions.query
from sqlglot import *
from sqlglot import exp as short, parse_one, transpile
from sqlglot.dialects.duckdb import DuckDB
from sqlglot.errors import ParseError
from sqlglot.expressions import Select
from sqlglot.lineage import lineage
from sqlglot.optimizer.qualify import qualify
from sqlglot.optimizer import resolver
from sqlglot.optimizer.resolver import Resolver
assert resolver.Resolver is Resolver

assert short is sqlglot.expressions is ferrosql.expressions
assert DuckDB is ferrosql.dialects.DuckDB and ParseError is ferrosql.ParseError
assert importlib.util.find_spec("sqlglot").name == "sqlglot"
assert qualify(parse_one("select a from t"), schema={"t": {"a": "int"}}).sql()
assert list(lineage("a", "select a from t", schema={}).walk())
sqlglot.pretty = True
assert ferrosql.pretty and "\\n" in parse_one("select 1 from t").sql()
for missing in ("sqlglot._typing", "sqlglot.generators.python", "sqlglot.executor.context"):
    try:
        importlib.import_module(missing)
    except ModuleNotFoundError:
        pass
    else:
        raise AssertionError(missing)
""")


def test_install_as_sqlglot_refuses_when_sqlglot_is_imported():
    run_python("""
import sys, types
import ferrosql
sys.modules["sqlglot"] = types.ModuleType("sqlglot")
try:
    ferrosql.install_as_sqlglot()
except ImportError:
    pass
else:
    raise AssertionError
""")


def test_the_version_of_the_stand_in_is_the_ported_one():
    release = json.loads((Path(__file__).parents[2] / "upstream.json").read_text())["release"]
    run_python(f"""
import ferrosql
ferrosql.install_as_sqlglot()
import sqlglot
assert sqlglot.__version__ == "{release.removeprefix("v")}"
assert ferrosql.__version__ != sqlglot.__version__
""")


def test_a_node_used_again_does_not_keep_the_later_trees():
    column = exp.column("a")
    first = select(column)
    second = select(column)
    assert first.selects[0] is column
    assert second.selects[0] is not column and second.sql() == first.sql()
    gone = weakref.ref(second)
    del second
    gc.collect()
    assert gone() is None


def test_a_custom_dialect_changes_no_other_dialect():
    run_python("""
from ferrosql import exp, transpile
from ferrosql.dialects import BigQuery, Dialect, Dialects, Hive
from ferrosql.generator import Generator

SQL = "select cast(b as text), cast(c as int), cast(d as varbinary), cast(e as date), cast(f as double) from t limit 2"
names = [d.value for d in Dialects if d.value]
def written():
    return {name: transpile(SQL, write=name)[0] for name in names}

before = written()
mappings = [Dialect.get_or_raise(name).generator_class.TYPE_MAPPING for name in names]
base = Generator.TYPE_MAPPING

class Mine(Dialect):
    class Generator(Generator):
        TYPE_MAPPING = {**Generator.TYPE_MAPPING, exp.DType.INT: "INT64"}
        LIMIT_FETCH = "FETCH"

class Other(BigQuery):
    class Generator(BigQuery.Generator):
        TYPE_MAPPING = {**BigQuery.Generator.TYPE_MAPPING, exp.DType.TEXT: "T"}

assert written() == before
assert "INT64" in transpile(SQL, write=Mine)[0]
assert "AS T)" in transpile(SQL, write=Other)[0]

# A change of the base class's own dict reaches the dialects which have it from there, as with sqlglot
base[exp.DType.DATE] = "DAY"
after = written()
assert sorted(name for name in names if "AS DAY)" in after[name]) == ["dax", "prql", "solr", "tableau"]
assert "AS STRING)" in after["bigquery"] and "AS INT64)" in after["bigquery"]
""")


def test_a_custom_dialect_costs_the_built_in_ones_nothing():
    run_python("""
import ferrosql
from ferrosql import transpile
from ferrosql.dialects import Dialect, DuckDB

class Mine(DuckDB):
    NULL_ORDERING = "nulls_are_large"

class Other(Dialect):
    pass

def python_dispatch(*_):
    raise AssertionError("a built in dialect went through Python")

ferrosql.dialects._flags = python_dispatch
assert transpile("select 1", read="duckdb", write="bigquery") == ["SELECT 1"]
try:
    transpile("select 1", read="mine")
except AssertionError:
    pass
else:
    raise SystemExit("the custom dialect was not used")
""")


def test_an_override_with_the_value_sqlglot_has_is_accepted():
    from ferrosql import dialects

    for (spec, kind), found in dialects._SCALARS.items():
        base = getattr(dialects.Dialect.get_or_raise(spec).__class__, kind)
        for name, value in found.items():
            type("Same", (base,), {name: value})
    with pytest.raises(NotImplementedError):
        type("Other", (dialects.Postgres.Parser,), {"STRICT_CAST": False})


def test_a_cycle_through_a_tuple_is_refused():
    node = exp.Not(this=exp.column("a"))
    with pytest.raises(RecursionError):
        node.set("this", exp.Tuple(expressions=(node,)))
    assert node.sql() == "NOT a"

    first, second = exp.Not(this=exp.column("a")), exp.Not(this=exp.column("b"))
    first.set("this", exp.Tuple(expressions=(second,)))
    with pytest.raises(RecursionError):
        second.set("this", exp.Tuple(expressions=(first,)))

    # Also below the node in the tuple, and in a copy
    node = exp.Not(this=exp.Not(this=exp.column("a")))
    holder = exp.Tuple(expressions=(node,)).copy()
    held = holder.args["expressions"][0]
    with pytest.raises(RecursionError):
        held.this.set("this", holder)
    assert holder.sql() == "(NOT NOT a)"


def test_a_node_in_a_tuple_keeps_no_tree_alive():
    column = exp.column("a")
    built = exp.Tuple(expressions=(column,))
    edited = exp.select("b")
    edited.set("expressions", (column,))
    gone = [weakref.ref(built), weakref.ref(edited)]
    del built, edited
    gc.collect()
    assert [tree() for tree in gone] == [None, None]


def test_text_as_an_operand_is_written():
    a = exp.column("a")
    assert exp.EQ(this=a, expression="b").sql() == "a = b"
    assert exp.EQ(this="b", expression=a.copy()).sql() == "b = a"
    assert exp.And(this=exp.And(this=a.copy(), expression="b"), expression="c").sql() == "a AND b AND c"
    assert exp.Add(this=exp.Add(this=a.copy(), expression="b"), expression="c").sql() == "a + b + c"
    assert exp.Union(this="b", expression=exp.column("a")).sql() == "b UNION a"
    assert exp.Except(this=exp.column("a"), expression="b").sql() == "a EXCEPT b"
    for dialect in ("", "duckdb", "mysql"):
        assert "NULL" not in exp.IntDiv(this="b", expression=a.copy()).sql(dialect)
    assert exp.SafeDivide(this="b", expression=a.copy()).sql() == "CASE WHEN a <> 0 THEN b / a ELSE NULL END"
    assert exp.select("x").limit(1).sql() == "SELECT x LIMIT 1"
    assert exp.Limit(expression="5").sql() == "LIMIT 5"
    assert exp.Offset(expression="5").sql() == "OFFSET 5"
    for node in (exp.EQ(this=a.copy(), expression=1), exp.Limit(expression=5)):
        with pytest.raises(ValueError, match="Unsupported expression type"):
            node.sql()


@pytest.mark.parametrize(
    "node, dialect, expected",
    [
        (exp.DateAdd, "duckdb", "a + INTERVAL 1 month"),
        (exp.DateAdd, "snowflake", "DATEADD(month, 1, a)"),
        (exp.DateSub, "bigquery", "DATE_SUB(a, INTERVAL 1 month)"),
        (exp.DateDiff, "bigquery", "DATE_DIFF(a, 1, month)"),
        (exp.TimestampDiff, "bigquery", "TIMESTAMP_DIFF(a, 1, month)"),
        (exp.TimestampTrunc, "bigquery", "TIMESTAMP_TRUNC(a, month)"),
    ],
)
def test_a_unit_given_as_text_is_written(node, dialect, expected):
    kwargs = {"this": exp.column("a"), "unit": "month"}
    if node is not exp.TimestampTrunc:
        kwargs["expression"] = exp.Literal.number(1)
    assert node(**kwargs).sql(dialect) == expected
    assert node(**kwargs).args["unit"] == "month"


@pytest.mark.parametrize("identify", [False, True])
def test_a_unit_given_as_text_is_quoted_by_no_dialect(identify):
    for node in (exp.DateAdd, exp.DateSub, exp.DateDiff, exp.TimestampAdd, exp.TimestampTrunc, exp.TimeSub):
        rest = {} if node is exp.TimestampTrunc else {"expression": exp.Literal.number(1)}
        for dialect in sorted({d.value for d in Dialects}):
            try:
                sql = node(this=exp.column("a"), unit="DAY", **rest).sql(dialect, identify=identify)
            except NotImplementedError:
                continue
            # As sqlglot, which writes text as it is
            assert not re.search(r"""['"`\[]DAY['"`\]]""", sql), (node, dialect, sql)


def test_the_part_of_an_extract_given_as_text_is_written():
    node = exp.Extract(this="month", expression=exp.column("a"))
    assert node.sql() == "EXTRACT(month FROM a)"
    assert node.sql("snowflake") == "DATE_PART(month, a)"


def test_set_with_an_index_a_tuple_lacks_changes_nothing():
    node = exp.Tuple(expressions=(exp.column("a"),))
    for index in (1, -2):
        node.set("expressions", exp.column("z"), index=index)
    assert node.sql() == "(a)"
    with pytest.raises(TypeError):
        node.set("expressions", exp.column("z"), index=0)


def test_install_as_sqlglot_from_many_threads():
    run_python("""
import importlib.util, sys, threading
import ferrosql

sys.setswitchinterval(1e-6)
errors, barrier = [], threading.Barrier(16)

def start():
    barrier.wait()
    try:
        ferrosql.install_as_sqlglot()
        from sqlglot.optimizer.qualify import qualify
        import sqlglot.optimizer.scope
    except BaseException as error:
        errors.append(error)

threads = [threading.Thread(target=start) for _ in range(16)]
[t.start() for t in threads]
[t.join() for t in threads]
assert not errors, errors[:3]
for name in ("sqlglot", "sqlglot.expressions", "sqlglot.optimizer.scope", "sqlglot.optimizer.resolver"):
    assert importlib.util.find_spec(name)
""")


@pytest.mark.parametrize("items", [itertools.count(), (column() for _ in range(1))], ids=["endless", "generator"])
def test_an_iterator_as_an_arg_is_refused_and_not_read(items):
    with pytest.raises(TypeError, match=r"list\(\.\.\)"):
        exp.Tuple(expressions=items)
    with pytest.raises(TypeError, match=r"list\(\.\.\)"):
        exp.Tuple().set("expressions", items)
    assert next(items) is not None


def test_a_method_of_a_mixin_is_honoured():
    class Seven:
        def literal_sql(self, expression):
            return "7"

    class Before(Postgres):
        class Generator(Seven, Postgres.Generator):
            pass

    class After(Postgres):
        class Generator(Postgres.Generator, Seven):
            pass

    assert parse_one("SELECT 1").sql(Before) == "SELECT 7"
    # As in Python, the class before the mixin has the method already
    assert parse_one("SELECT 1").sql(After) == "SELECT 1"


@pytest.mark.parametrize("overrides", [False, True], ids=["alone", "with a method"])
def test_a_flag_set_in_init_is_applied(overrides):
    def __init__(self, *args, **kwargs):
        super(generator, self).__init__(*args, **kwargs)
        self.LIMIT_FETCH = "FETCH"

    members = {"__init__": __init__}
    if overrides:
        members["literal_sql"] = lambda self, e: self.LIMIT_FETCH if e.this == "1" else str(e.this)
    generator = type("Generator", (Postgres.Generator,), members)
    dialect = type(f"Init{int(overrides)}", (Postgres,), {"Generator": generator})
    first = "FETCH" if overrides else "1"
    assert parse_one("SELECT 1 LIMIT 5").sql(dialect) == f"SELECT {first} FETCH FIRST 5 ROWS ONLY"
    assert parse_one("SELECT 1 LIMIT 5").sql("postgres") == "SELECT 1 LIMIT 5"


def test_a_flag_is_read_outside_a_generation():
    assert Dialect().generator().LIMIT_FETCH == "ALL"
    assert DuckDB().generator().STRUCT_DELIMITER == ("(", ")")
    with pytest.raises(AttributeError):
        Dialect().generator().NO_SUCH_FLAG


@pytest.mark.parametrize("name, value", [("pretty", True), ("literal_sql", lambda e: "7")])
def test_what_init_sets_and_the_core_would_not_see_is_refused(name, value):
    class Sets(Postgres):
        class Generator(Postgres.Generator):
            def __init__(self, *args, **kwargs):
                super().__init__(*args, **kwargs)
                setattr(self, name, value)

    with pytest.raises(NotImplementedError, match=name):
        parse_one("SELECT 1").sql(Sets)


def test_a_change_of_the_base_mapping_leaves_a_dialect_with_its_own():
    # As sqlglot once BigQuery is loaded: its `TYPE_MAPPING` is a copy
    run_python("""
from ferrosql import exp, parse_one
from ferrosql.dialects import BigQuery
from ferrosql.generator import Generator
query = parse_one("SELECT CAST(x AS DATE), CAST(y AS NCHAR)")
before = query.sql("bigquery")
Generator.TYPE_MAPPING[exp.DType.DATE] = "TIMESTAMP"
assert query.sql("bigquery") == before
assert "AS TIMESTAMP)" in query.sql()
""")


def test_a_flag_changed_again_and_again():
    class Sizes(Dialect):
        class Generator(Dialect.Generator):
            pass

    size = exp.ArraySize(this=column("x"))
    for i in range(2000):
        Sizes.Generator.ARRAY_SIZE_NAME = f"SIZE_{i}"
        assert size.sql(Sizes).startswith(f"SIZE_{i}(")


def test_preprocess_which_returns_another_node():
    class Days(BigQuery):
        class Generator(BigQuery.Generator):
            TRANSFORMS = {
                **BigQuery.Generator.TRANSFORMS,
                exp.Add: preprocess(
                    [lambda e: exp.TimestampDiff(this=e.this, expression=e.expression, unit=exp.Var(this="DAY"))]
                ),
            }

    assert parse_one("SELECT a + b").sql(Days) == "SELECT TIMESTAMP_DIFF(a, b, DAY)"

    class Years(Snowflake):
        class Generator(Snowflake.Generator):
            TRANSFORMS = {
                **Snowflake.Generator.TRANSFORMS,
                exp.Year: preprocess([lambda e: exp.Extract(this=exp.Var(this="YEAR"), expression=e.this)]),
            }

    # The method of the new node comes before the dialect's transform for it
    assert parse_one("SELECT YEAR(x)").sql(Years) == "SELECT EXTRACT(YEAR FROM x)"


def test_preprocess_of_a_function_without_a_method_of_its_own():
    class Plain(Postgres):
        class Generator(Postgres.Generator):
            TRANSFORMS = {**Postgres.Generator.TRANSFORMS, exp.Lower: preprocess([lambda e: e])}

    assert parse_one("SELECT LOWER(x)").sql(Plain) == "SELECT LOWER(x)"


def test_a_mapping_which_the_generator_does_not_read():
    class Same(MySQL):
        class Generator(MySQL.Generator):
            UNSIGNED_TYPE_MAPPING = {**MySQL.Generator.UNSIGNED_TYPE_MAPPING}

    assert MySQL.Generator.UNSIGNED_TYPE_MAPPING[exp.DType.UINT] == "INT"
    assert parse_one("SELECT 1").sql(Same) == "SELECT 1"
    with pytest.raises(NotImplementedError, match="UNSIGNED_TYPE_MAPPING"):
        type("Generator", (MySQL.Generator,), {"UNSIGNED_TYPE_MAPPING": {}})


def test_the_init_of_a_parser_is_refused():
    with pytest.raises(NotImplementedError, match="__init__"):
        type("Parser", (Postgres.Parser,), {"__init__": lambda self, **opts: None})


def test_a_mixin_of_a_tokenizer_is_honoured():
    class Hash:
        COMMENTS = ["#"]

    class Hashed(Postgres):
        class Tokenizer(Hash, Postgres.Tokenizer):
            pass

    assert parse_one("SELECT 1 # one", Hashed).sql() == "SELECT 1 /* one */"


def test_the_resolver_reads_many_sources_at_once():
    names = [f"t{i}" for i in range(300)]
    schema = MappingSchema({name: {f"c{name}": "INT"} for name in names})
    resolver = Resolver(build_scope(parse_one("SELECT 1 FROM " + ", ".join(names))), schema)
    assert len(resolver.all_columns) == 300
    assert resolver.get_source_columns("t7") == ["ct7"]
    query = parse_one("SELECT 1 AS x UNION ALL SELECT 2 AS y")
    assert Resolver(build_scope(query), schema).get_source_columns_from_set_op(query) == ["x"]


def test_error_level_accepts_strings():
    import ferrosql

    assert ferrosql.parse_one("SELECT 1 FROM t", read="databricks", error_level="ignore").sql() == "SELECT 1 FROM t"
    assert len(ferrosql.parse("SELECT 1 FROM t", read="databricks", error_level="IGNORE")) == 1
    assert ferrosql.transpile("SELECT 1 FROM t", read="databricks", write="databricks", error_level="ignore") == [
        "SELECT 1 FROM t"
    ]
    assert ferrosql.transpile_many(["SELECT 1"], read="databricks", write="databricks", error_level="warn") == [
        ["SELECT 1"]
    ]
    with pytest.raises(ValueError, match="unknown error level"):
        ferrosql.parse_one("SELECT 1", error_level="bogus")
    with pytest.raises(ferrosql.UnsupportedError):
        ferrosql.transpile("SELECT APPROX_QUANTILES(x, 0)", read="duckdb", write="duckdb", unsupported_level="raise")


def test_expressions_without_nested_ctes_custom_dialect():
    import ferrosql
    from ferrosql.dialects.databricks import Databricks

    class CustomDatabricks(Databricks):
        class Generator(Databricks.Generator):
            EXPRESSIONS_WITHOUT_NESTED_CTES = {exp.Insert, exp.Union}

    sql = "SELECT 1 AS a UNION ALL (WITH c AS (SELECT 2 AS a) SELECT a FROM c)"
    out = parse_one(sql, read="databricks").sql(dialect=CustomDatabricks)
    assert out == "WITH c AS (SELECT 2 AS a) SELECT 1 AS a UNION ALL (SELECT a FROM c)"
    assert ferrosql.transpile(sql, read="customdatabricks", write="customdatabricks")[0] == out
    ins = "INSERT INTO t WITH c AS (SELECT 1 AS a) SELECT a FROM c"
    assert ferrosql.transpile(ins, read="customdatabricks", write="customdatabricks")[0] == (
        "WITH c AS (SELECT 1 AS a) INSERT INTO t SELECT a FROM c"
    )

    class Extended(Databricks):
        class Generator(Databricks.Generator):
            EXPRESSIONS_WITHOUT_NESTED_CTES = {*Databricks.Generator.EXPRESSIONS_WITHOUT_NESTED_CTES, exp.Union}

    assert parse_one(sql, read="databricks").sql(dialect=Extended) == out

    class Empty(Databricks):
        class Generator(Databricks.Generator):
            EXPRESSIONS_WITHOUT_NESTED_CTES = set()

    assert parse_one(sql, read="databricks").sql(dialect=Empty).startswith("SELECT 1 AS a UNION ALL")
