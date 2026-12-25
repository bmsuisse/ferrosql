"""Callbacks that touch the tree being worked on, and `copy=False`."""

import subprocess
import sys

import pytest

import ferrosql
from ferrosql import expressions as exp

COERCION = """
from ferrosql import exp, parse_one
from ferrosql.optimizer.annotate_types import TypeAnnotator
from ferrosql.schema import MappingSchema

tree = parse_one("SELECT CAST(a AS CHAR) + CAST(b AS BIGINT) FROM t")

def coerce(left, right):
    tree.sql()
    return exp.DType.BIGINT

key = (exp.DType.CHAR, exp.DType.BIGINT)
TypeAnnotator(MappingSchema(), binary_coercions={key: coerce}).annotate(tree)
"""

SCHEMA = """
from ferrosql import parse_one
from ferrosql.optimizer.qualify_columns import qualify_columns
from ferrosql.schema import MappingSchema

tree = parse_one("SELECT * FROM t")

class Schema(MappingSchema):
    def column_names(self, table, *args, **kwargs):
        tree.sql()
        return ["a"]

qualify_columns(tree, Schema({"t": {"a": "int"}}))
"""

OTHER_THREAD = """
import threading, time
from ferrosql import parse_one
from ferrosql.optimizer.qualify_columns import qualify_columns
from ferrosql.schema import MappingSchema

tree = parse_one("SELECT * FROM t")
inside = threading.Event()

class Schema(MappingSchema):
    def column_names(self, table, *args, **kwargs):
        inside.set()
        time.sleep(0.2)
        return ["a"]

def read():
    inside.wait()
    tree.this

reader = threading.Thread(target=read)
reader.start()
qualify_columns(tree, Schema({"t": {"a": "int"}}))
reader.join()
"""


def run(script):
    command = [sys.executable, "-c", script]
    return subprocess.run(command, capture_output=True, text=True, timeout=60)


@pytest.mark.parametrize("script", [COERCION, SCHEMA], ids=["coercion", "schema"])
def test_callback_reading_its_tree_raises(script):
    found = run(script)
    assert "the expression is in use by the running callback" in found.stderr


def test_other_thread_waits_for_a_callback():
    assert run(OTHER_THREAD).returncode == 0


@pytest.mark.parametrize("dialect", ["tsql", "bigquery", "athena"])
def test_sql_copy_false_rewrites_the_tree_as_sqlglot_does(dialect):
    tree = ferrosql.parse_one("SELECT DISTINCT ON (a) a, b FROM x")
    inner = "SELECT a AS a, b AS b, ROW_NUMBER() OVER (PARTITION BY a ORDER BY a) AS _row_number FROM x"
    whole = f"SELECT a, b FROM ({inner}) AS _t WHERE _row_number = 1"
    assert tree.sql(dialect, copy=False) == whole
    assert tree.sql() == inner


def test_athena_statements_written_as_hive_honour_copy_false():
    tree = ferrosql.parse_one("ALTER TABLE t ADD COLUMN a INT")
    before = repr(tree)
    assert tree.sql("athena") == "ALTER TABLE t ADD COLUMNS (a INT)"
    assert repr(tree) == before
    assert tree.sql("athena", copy=False) == "ALTER TABLE t ADD COLUMNS (a INT)"
    assert isinstance(tree.args["actions"][0], exp.Schema)


def test_arg_keys_no_class_declares_behave_as_in_sqlglot():
    var = exp.Var(this="x")
    var.set("undeclared_key", exp.Var(this="y"))
    loaded = exp.Expr.load(var.dump())
    assert loaded == var
    assert loaded.args["undeclared_key"].arg_key == "undeclared_key"
    assert loaded.copy().args["undeclared_key"].arg_key == "undeclared_key"
