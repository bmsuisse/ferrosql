"""The generator searches for `With` and `Any` only if the arena may hold one: every way in counts."""

import copy
import pickle

import pytest

import ferrosql
from ferrosql import exp

NESTED = "SELECT * FROM (WITH c AS (SELECT 1 AS a) SELECT a FROM c) AS t"
HOISTED = "WITH c AS (SELECT 1 AS a) SELECT * FROM (SELECT a FROM c) AS t"
ANY = "SELECT a FROM t WHERE a > ANY(b)"
EXISTS = "SELECT a FROM t WHERE EXISTS(b, x -> a > x)"


def spark(tree):
    return tree.sql("spark")


@pytest.mark.parametrize("sql, out", [(NESTED, HOISTED), (ANY, EXISTS)])
@pytest.mark.parametrize(
    "move", [lambda tree: tree, lambda tree: tree.copy(), copy.deepcopy, lambda tree: pickle.loads(pickle.dumps(tree))]
)
def test_parsed_and_copied(sql, out, move):
    assert spark(move(ferrosql.parse_one(sql))) == out


def test_merged_from_another_parse():
    # The larger arena takes the smaller one in: both directions
    plain = "SELECT * FROM (SELECT 0) AS t WHERE " + " AND ".join(f"c{i} = {i}" for i in range(50))
    for host_sql in ("SELECT * FROM (SELECT 0) AS t", plain):
        host = ferrosql.parse_one(host_sql)
        assert spark(host) == host.sql()
        host.args["from_"].this.set("this", ferrosql.parse_one("WITH c AS (SELECT 1 AS a) SELECT a FROM c"))
        assert spark(host).startswith("WITH c AS (SELECT 1 AS a) SELECT * FROM (SELECT a FROM c) AS t")


def test_edited_in_place():
    tree = ferrosql.parse_one("SELECT a FROM t")
    assert spark(tree) == "SELECT a FROM t"
    tree = tree.where(exp.GT(this=exp.column("a"), expression=exp.Any(this=exp.column("b"))))
    assert spark(tree) == EXISTS

    inner = ferrosql.parse_one("SELECT a FROM c")
    outer = exp.select("*").from_(inner.subquery("t", copy=False), copy=False)
    assert spark(outer) == "SELECT * FROM (SELECT a FROM c) AS t"
    inner.set("with_", exp.With(expressions=[exp.CTE(this=exp.select("1 AS a"), alias=exp.to_identifier("c"))]))
    assert spark(outer.copy()).startswith("WITH c AS (SELECT 1 AS a) SELECT")
