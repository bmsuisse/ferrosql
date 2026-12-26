"""Lineage of nested brackets against known sources: a table may never be missing where the answer is complete.

For a long run, over other seeds: `python tests/hardening/test_hardening_brackets.py 100000 [first seed]`.
"""

import os
import sys
from concurrent.futures import ProcessPoolExecutor

import pytest
from bracketgen import Brackets

import ferrosql

SPELLINGS = {
    "as is": {},
    "brackets": {"brackets": True},
    "aliases": {"prefix": "zz"},
    "ctes": {"as_ctes": True},
}


def schemas(query):
    """All columns, those of every second table, and none."""
    full = {table: {column: "STRING" for column in columns} for table, columns in query.schema.items()}
    return [full, dict(list(full.items())[::2]), {}]


def names(sources):
    return {f"{source.table}.{source.column}" for source in sources}


def wrong_blocks(query, schema):
    """What `query_blocks` gets wrong, and the tables of each relation, by the number in its alias."""
    found = ferrosql.query_blocks(query.sql, schema, "databricks")
    tables = {}
    everywhere = set()
    for block in found.blocks:
        for relation in block.relations:
            got = {table[-1] for table in relation.tables}
            everywhere |= got
            if relation.alias not in query.reads:
                continue
            true = query.reads[relation.alias]
            tables[relation.alias.lstrip("az")] = got if relation.complete else None
            if not true <= got or relation.complete and got != true:
                yield f"{relation.alias} reads {sorted(got)} instead of {sorted(true)}"
    unresolved = [str(gap) for block in found.blocks for gap in block.unresolved]
    if not query.tables <= everywhere:
        yield f"all blocks read {sorted(everywhere)} instead of {sorted(query.tables)}"
    keys = [key for block in found.blocks for join in block.joins for key in join.using]
    for key in keys:
        if not key.unresolved and names(key.sources) not in query.keys:
            yield f"USING of {sorted(names(key.sources))}"
    if len(keys) != len(query.keys) and not unresolved:
        yield f"{len(keys)} USING keys instead of {len(query.keys)}"
    return tables


def wrong_columns(query, schema):
    """What `partial_lineage` gets wrong, and the sources of each complete column."""
    columns = ferrosql.partial_lineage(query.sql, schema, "databricks").columns
    if [c.name for c in columns] != [c.name for c in query.columns]:
        # Unexpanded stars, which must say so
        if all(c.complete for c in columns):
            yield f"columns {[c.name for c in columns]} instead of {[c.name for c in query.columns]}"
        return None
    for column, true in zip(columns, query.columns):
        if column.complete and names(column.sources) != true.sources:
            yield f"{column.name} from {sorted(names(column.sources))} instead of {sorted(true.sources)}"
    return [names(c.sources) if c.complete else None for c in columns]


def check(seed):
    """`(number of complete columns, what is wrong)`."""
    wrong, complete = [], 0
    first = []
    for spelling, options in SPELLINGS.items():
        query = Brackets(seed, **options).build()
        for i, schema in enumerate(schemas(query)):
            results = []
            for part in (wrong_blocks, wrong_columns):
                found = part(query, schema)
                while True:
                    try:
                        wrong.append(f"seed {seed}, {spelling}, schema {i}: {next(found)}: {query.sql}")
                    except StopIteration as end:
                        results.append(end.value)
                        break
            complete += sum(sources is not None for sources in results[1] or [])
            if spelling == "as is":
                first.append(results)
            elif spelling == "aliases" and results != first[i]:
                wrong.append(f"seed {seed}, schema {i}: other aliases change the result: {query.sql}")
    return complete, wrong


def test_no_table_is_missing_from_a_complete_answer():
    found = [check(seed) for seed in range(200)]
    wrong = [message for _, messages in found for message in messages]
    assert not wrong, f"{len(wrong)} wrong\n" + "\n".join(sorted(wrong, key=len)[:3])
    assert sum(complete for complete, _ in found) > 1000


H, A, C = "h", "a", "WITH c AS (SELECT i AS id FROM s.a) "


@pytest.mark.parametrize(
    "inner",
    [
        "(s.a a JOIN s.h h ON a.i = h.i) c",
        "(s.a a JOIN s.h h USING (i)) c",
        "(s.a a NATURAL JOIN s.h h) c",
        "(s.a a, s.h h) c",
        "((s.a a JOIN s.h h ON a.i = h.i) d) c",
        "(s.a a JOIN s.h h ON a.i = h.i) PIVOT (sum(h.pay) FOR a.k IN ('u' AS x))",
        "(s.a a JOIN s.h h ON a.i = h.i) UNPIVOT (x FOR k IN (p, q))",
    ],
)
def test_joins_in_named_brackets(inner):
    block = ferrosql.query_blocks(f"SELECT b.x FROM ({inner}) b", None, "databricks").blocks[0]
    assert [table[-1] for table in block.relations[0].tables] == [A, H]
    assert block.unresolved


@pytest.mark.parametrize(
    "sql",
    [
        C + "SELECT id FROM (c FULL JOIN s.h h USING (id))",
        C + "SELECT id FROM (s.h h LEFT JOIN c USING (id))",
        C + "SELECT id FROM s.z z JOIN (c FULL JOIN s.h h USING (id)) ON true",
        C + "SELECT id FROM (SELECT * FROM (c FULL JOIN s.h h USING (id)))",
    ],
)
def test_a_using_key_in_brackets(sql):
    column = ferrosql.partial_lineage(sql, None, "databricks").columns[0]
    assert column.complete and names(column.sources) == {"a.i", "h.id"}


@pytest.mark.parametrize("side", ["RIGHT", "FULL"])
@pytest.mark.parametrize(
    "sql",
    [
        "SELECT * FROM (SELECT id FROM s.t1) r1 {} JOIN (SELECT id FROM s.t2) r2 USING (id)",
        "SELECT * FROM s.t1 r1 {} JOIN s.t2 r2 USING (id)",
        "SELECT r.id FROM (s.t1 a {} JOIN s.t2 b USING (id)) r",
    ],
)
def test_an_outer_using_key_names_both_sides(side, sql):
    schema = {"s.t1": ["id", "x"], "s.t2": ["id", "y"]}
    column = ferrosql.partial_lineage(sql.format(side), schema, "databricks").columns[0]
    assert column.complete and names(column.sources) == {"t1.id", "t2.id"}


def test_two_pivots_in_brackets_keep_their_names():
    pivot = "({} PIVOT (sum(p) FOR q IN ('u' AS x)) {})"
    sql = f"SELECT 1 FROM ({pivot.format('(s.a)', 'v')} JOIN {pivot.format('(s.b)', 'w')} ON v.x = w.x)"
    block = ferrosql.query_blocks(sql, None, "databricks").blocks[0]
    assert [relation.alias for relation in block.relations] == ["v", "w"]


def test_a_natural_key_behind_a_star():
    sql = C + ", d AS (SELECT * FROM c NATURAL FULL JOIN s.h h) SELECT id FROM d"
    column = ferrosql.partial_lineage(sql, None, "databricks").columns[0]
    assert not column.complete and names(column.sources) == {"a.i"}
    column = ferrosql.partial_lineage(sql, {"s.h": {"id": "INT"}}, "databricks").columns[0]
    assert column.complete and names(column.sources) == {"a.i", "h.id"}


def test_a_using_join_in_brackets_is_listed():
    block = ferrosql.query_blocks("SELECT a.x FROM (s.a a JOIN s.b b USING (id))", None, "databricks").blocks[0]
    key = block.joins[0].using[0]
    assert names(key.sources) == {"a.id", "b.id"} and not key.unresolved


def test_a_lateral_reads_the_one_before_it():
    sql = """SELECT m.w FROM s.a a JOIN LATERAL (SELECT pay AS v FROM s.h) l
             JOIN LATERAL (SELECT concat(l.v, b.x) AS w FROM s.b b) m"""
    relation = ferrosql.query_blocks(sql, None, "databricks").blocks[0].relations[2]
    assert {"b", "h"} <= {table[-1] for table in relation.tables}


def test_spark_puts_the_keys_of_a_star_first():
    # `SELECT *` of Spark 4.3
    schema = {"a": ["x", "id", "k"], "b": ["y", "id", "k"], "c": ["z", "id"]}
    for joins, expected in [
        ("a JOIN b USING (id)", "id x k y k"),
        ("a RIGHT JOIN b USING (k, id)", "k id x y"),
        ("a NATURAL JOIN b", "id k x y"),
        ("a LEFT SEMI JOIN b USING (id)", "id x k"),
        ("c JOIN (a JOIN b USING (id)) ON true", "z id id x k y k"),
        ("(a JOIN b USING (k, id)) JOIN c USING (id)", "id k x y z"),
    ]:
        columns = ferrosql.partial_lineage(f"SELECT * FROM {joins}", schema, "databricks").columns
        assert " ".join(c.name for c in columns) == expected, joins


if __name__ == "__main__":
    count, start = int(sys.argv[1]), int(sys.argv[2]) if len(sys.argv) > 2 else 1000
    with ProcessPoolExecutor(os.cpu_count()) as pool:
        results = pool.map(check, range(start, start + count), chunksize=20)
        messages = [message for _, found in results for message in found]
    print(f"{count} seeds, {len(messages)} wrong", *sorted(messages, key=len)[:10], sep="\n")
    sys.exit(bool(messages))
