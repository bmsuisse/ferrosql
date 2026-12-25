"""One Python object per node while its tree lives, as in sqlglot: every scenario runs on both.

Needs `ferrosql` importable and SQLGLOT_DIR naming a sqlglot checkout at the pinned commit.
"""

import gc
import importlib
import os
import pickle
import sys
import threading
import weakref

import pytest

sys.path.insert(0, os.environ["SQLGLOT_DIR"])

import ferrosql
import sqlglot


def inserted(lib, exp):
    tree = lib.parse_one("insert into s.target select a from s.source", dialect="databricks")
    written = {id(n.this) for n in tree.find_all(exp.Insert)}
    return [t.sql() for t in tree.find_all(exp.Table) if id(t) not in written]


def attributes_and_weakrefs(lib, exp):
    tree = lib.parse_one("select a from b where c = 1")
    tree.find(exp.Column).mark = 5
    ref = weakref.ref(tree.find(exp.Column))
    gc.collect()
    column = tree.find(exp.Column)
    return column.mark, ref() is column, column.parent.this is column, tree.selects[0] is column


def replace_and_pop(lib, exp):
    tree = lib.parse_one("select a, b from t where c")
    old, popped = tree.selects[0], tree.selects[1]
    old.mark, popped.mark = 1, 2
    new = exp.column("z")
    new.mark = 3
    old.replace(new)
    popped.pop()
    del new
    gc.collect()
    return tree.sql(), tree.selects[0].mark, old.mark, popped.mark, old.parent, popped.parent


def copies(lib, exp):
    tree = lib.parse_one("select a from t")
    tree.selects[0].mark = 1
    copy = tree.copy()
    return copy is tree, copy.selects[0] is tree.selects[0], hasattr(copy.selects[0], "mark")


def moved(lib, exp):
    def column(mark):
        found = lib.parse_one("select q").selects[0]
        found.mark = mark
        return found

    target = lib.parse_one("select 1 from t")
    target.set("expressions", [column(1)])
    target = target.select(column(2), copy=False)
    target.append("expressions", column(3))
    gc.collect()
    wrapped = column(4).as_("x", copy=False)
    gc.collect()
    return [e.mark for e in target.selects], wrapped.this.mark


def built_and_typed(lib, exp):
    condition = exp.column("a")
    condition.mark = 1
    both = exp.and_(condition, "b", copy=False)
    del condition
    typed = exp.column("c")
    typed.type = "int"
    typed.type.mark = 2
    gc.collect()
    return both.this.mark, typed.type.mark


def transformed(lib, exp):
    tree = lib.parse_one("select a from t")
    tree.selects[0].mark = 1
    result = tree.transform(lambda n: exp.Paren(this=n) if type(n) is exp.Select else n, copy=False)
    del tree
    gc.collect()
    return result.this.selects[0].mark


def pickled(lib, exp):
    tree = lib.parse_one("select a from t")
    tree.selects[0].mark = 1
    loaded = pickle.loads(pickle.dumps(tree))
    loaded.selects[0].mark = 2
    gc.collect()
    return loaded.selects[0] is tree.selects[0], tree.selects[0].mark, loaded.selects[0].mark


def optimized(lib, exp):
    tree = lib.parse_one("select x.a from (select a from t) as x where 1 = 1")
    column = tree.find(exp.Column)
    column.mark = 1
    qualify = importlib.import_module(f"{lib.__name__}.optimizer.qualify").qualify
    result = qualify(tree, schema={"t": {"a": "int"}})
    del tree, column
    gc.collect()
    return [getattr(c, "mark", None) for c in result.find_all(exp.Column)]


SCENARIOS = [
    inserted, attributes_and_weakrefs, replace_and_pop, copies, moved, built_and_typed, transformed,
    pickled, optimized,
]


@pytest.mark.parametrize("scenario", SCENARIOS, ids=lambda f: f.__name__)
def test_same_as_sqlglot(scenario):
    assert scenario(ferrosql, ferrosql.expressions) == scenario(sqlglot, sqlglot.exp)


def live():
    gc.collect()
    return sum(isinstance(o, ferrosql.expressions.Expr) for o in gc.get_objects())


def test_dropped_trees_are_freed():
    template = ferrosql.parse_one("select a from b")
    list(template.walk())
    before = live()
    for _ in range(20):
        tree = ferrosql.parse_one("select a, b from c where d")
        tree.mine = list(tree.walk())  # a cycle through `__dict__`
        list(tree.copy().walk())
        list(tree.where("e").walk())
        list(template.copy().walk())
        list(template.where("x = 1").walk())
        del tree
    assert live() == before


def test_a_long_chain_is_freed():
    node = ferrosql.expressions.column("a")
    for _ in range(100_000):
        node = ferrosql.expressions.Paren(this=node)
    assert sum(1 for _ in node.walk()) == 100_002
    ref = weakref.ref(node)
    del node
    gc.collect()
    assert ref() is None


def test_threads_get_the_same_objects():
    tree = ferrosql.parse_one("select " + ", ".join(f"c{i}" for i in range(500)))
    found = []
    threads = [threading.Thread(target=lambda: found.append([id(n) for n in tree.walk()])) for _ in range(8)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    assert len(found) == 8 and all(ids == found[0] for ids in found)


def test_import_paths():
    from ferrosql import errors, exp, tokens
    from ferrosql.dialects.postgres import Postgres

    assert exp is ferrosql.expressions
    assert errors.ParseError is ferrosql.ParseError
    assert tokens.Tokenizer().tokenize("select")[0].token_type == tokens.TokenType.SELECT
    assert Postgres is ferrosql.dialects.Postgres
