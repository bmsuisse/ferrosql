"""Lineage of nested brackets against known sources: a table may never be missing where the answer is complete.

For a long run, over other seeds: `python tests/hardening/test_hardening_brackets.py 100000 [first seed]`.
"""

import os
import sys
import time
from concurrent.futures import ProcessPoolExecutor

import pytest
from bracketgen import Brackets, Column, From, collided

import ferrosql

SPELLINGS = {
    "as is": {},
    "brackets": {"brackets": True},
    "aliases": {"prefix": "zz"},
    "ctes": {"as_ctes": True},
    "generators": {"generators": True},
    "collided": {"generators": True},
}


def schemas(query):
    """All columns, those of every second table, and none."""
    full = {table: {column: "STRING" for column in columns} for table, columns in query.schema.items()}
    return [full, dict(list(full.items())[::2]), {}]


def names(sources):
    return {f"{source.table}.{source.column}" for source in sources}


def wrong_blocks(query, schema, plain):
    """What `query_blocks` gets wrong, and the tables of each relation, by the number in its alias.

    `plain` is the query in which each alias is unique."""
    found = ferrosql.query_blocks(query.sql, schema, "databricks")
    called = [[relation.alias for relation in block.relations] for block in found.blocks]
    if query is not plain:
        blocks = ferrosql.query_blocks(plain.sql, schema, "databricks").blocks
        lengths = [len(aliases) for aliases in called]
        called = [[relation.alias for relation in block.relations] for block in blocks]
        if lengths != [len(aliases) for aliases in called]:
            yield f"{lengths} relations instead of {called}"
            return None
    tables = {}
    everywhere = set()
    for block, aliases in zip(found.blocks, called):
        for relation, alias in zip(block.relations, aliases):
            got = {table[-1] for table in relation.tables}
            everywhere |= got
            if alias not in query.reads:
                continue
            true = query.reads[alias]
            tables[alias.lstrip("az")] = got if relation.complete else None
            if not true <= got or relation.complete and got != true:
                yield f"{alias} reads {sorted(got)} instead of {sorted(true)}"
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


def wrong_columns(query, schema, _):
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
        query = plain = Brackets(seed, **options).build()
        if spelling == "collided":
            query = collided(plain, seed)
        for i, schema in enumerate(schemas(query)):
            results = []
            for part in (wrong_blocks, wrong_columns):
                found = part(query, schema, plain)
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
    found = [check(seed) for seed in range(250)]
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


PIVOTED = "PIVOT (sum(p) FOR q IN ('u' AS x)) v"
SCHEMA = {"s.a": ["i", "p", "q"], "s.b": ["j"], "s.c": ["p", "k"]}


@pytest.mark.parametrize(
    "sql, reads, complete",
    [
        # `p` is that of `s.a`, not that of the relation beside it
        ("(s.a a JOIN s.b b ON a.i = b.j) {} JOIN (s.c c JOIN s.b d ON c.k = d.j) z ON true", {"a", "b"}, True),
        ("s.a {} JOIN s.c ON true", {"a"}, True),
        ("s.b JOIN (s.a a) {} ON true", {"a"}, True),
        # Spark pivots both sides here
        ("s.b CROSS JOIN (s.a a) {}", {"a", "b"}, True),
        ("s.b, (s.a a) {}", {"a", "b"}, True),
        ("s.b JOIN s.a ON true {}", {"a", "b"}, True),
        # `s.a` is not the CTE of that name
        ("VALUES (1) AS b(j) JOIN s.a ON b.j = a.i {}", {"a"}, True),
        ("LATERAL (SELECT j FROM s.b) b JOIN s.a ON b.j = a.i {}", {"a", "b"}, False),
    ],
)
def test_a_pivot_reads_what_it_is_of(sql, reads, complete):
    for schema in (SCHEMA, None):
        block = ferrosql.query_blocks(f"WITH a AS (SELECT 1 AS i FROM s.c) SELECT v.x FROM {sql.format(PIVOTED)}", schema, "databricks").blocks[0]
        pivot = next(relation for relation in block.relations if relation.alias not in ("b", "c", "z"))
        assert ({table[-1] for table in pivot.tables}, pivot.complete) == (reads, complete)


def test_a_name_inside_a_relation_may_be_used_again():
    sql = "SELECT h.i FROM s.b z JOIN (((s.a x) z) h JOIN s.c c ON true) ON true"
    block = ferrosql.query_blocks(sql, None, "databricks").blocks[0]
    assert [(r.alias, r.tables[0][-1]) for r in block.relations] == [("z", "b"), ("h", "a"), ("c", "c")]
    column = ferrosql.partial_lineage(sql, None, "databricks").columns[0]
    assert column.complete and names(column.sources) == {"a.i"}


KEYED = {"s.a": ["id", "k"], "s.d": ["x"], "s.b": ["id"], "s.c": ["x"], "s1.x": ["id"], "s1.v": ["v"], "s2.k": ["k"], "s.h": ["pay", "y"]}
X = "WITH x AS (SELECT k AS id FROM s.a) "


@pytest.mark.parametrize(
    "sql, sources",
    [
        # What a `SEMI` join filters by has no place among the columns
        (
            """SELECT t.c2 FROM (SELECT * FROM s.a JOIN s.d ON a.k = d.x
               NATURAL JOIN (s.b LEFT SEMI JOIN s.c ON b.id = c.x)) t(c1, c2, c3)""",
            [{"a.k"}],
        ),
        # The column list inside is that of the relation, unless it has its own
        ("SELECT v FROM ((SELECT id FROM s.a) i(v)) o FULL JOIN s1.v b USING (v)", [{"a.id", "v.v"}]),
        ("SELECT o.id FROM ((SELECT id, k FROM s.a) i(k, id)) o", [{"a.k"}]),
        ("SELECT o.id FROM (((SELECT id, k FROM s.a) i(k, id))) o", [{"a.k"}]),
        ("SELECT o.id FROM ((SELECT id, k FROM s.a) i(k, id)) o(id, k)", [{"a.id"}]),
        # Two relations of one name
        (X + "SELECT * FROM s1.x JOIN x ON true LEFT SEMI JOIN s.b ON true", [{"x.id"}, {"a.k"}]),
        (X + "SELECT * FROM s1.x JOIN x ON true", [{"x.id"}, {"a.k"}]),
        (X + "SELECT x.id FROM s1.x JOIN x ON true", [None]),
        (X + "SELECT x.id FROM x JOIN x ON true", [None]),
        # `r.*` starts with the keys which a join hides
        ("SELECT t.c1 FROM (SELECT b.* FROM s.c JOIN s.a b ON true JOIN s2.k USING (k)) t(c1, c2)", [{"a.k"}]),
        ("SELECT t.c1 FROM (SELECT r.* FROM s2.k JOIN s.a r USING (k)) t(c1, c2)", [{"a.k"}]),
        ("SELECT t.c1 FROM (SELECT r.* FROM s2.k JOIN s.a r USING (k) JOIN s.b USING (id)) t(c1, c2)", [{"a.k"}]),
        ("SELECT t.c1 FROM (SELECT r.* FROM s2.k JOIN s.a r USING (k) FULL JOIN s.b USING (id)) t(c1, c2)", [{"a.id"}]),
        ("SELECT id AS c FROM s.b UNION ALL SELECT r.* FROM s.b b JOIN s.b r USING (id)", [{"b.id"}]),
        # The join hides the `id` of `s.b`; `s.z` may have another
        ("SELECT y.id FROM s.a a JOIN (SELECT b.id, z.* FROM s.b b JOIN s.z z ON true) y USING (id)", [None]),
        ("SELECT y.id FROM (SELECT b.id, z.* FROM s.b b JOIN s.z z ON true) y JOIN s.a a USING (id)", [{"b.id"}]),
        # A `PIVOT` behind a join is of the whole join
        ("SELECT k FROM s.a a JOIN s.h h ON true PIVOT (max(pay) FOR k IN ('1' AS k))", [{"a.k", "h.pay"}]),
        ("SELECT k FROM (SELECT k FROM s.a a JOIN s.h h ON true PIVOT (max(pay) FOR k IN ('1' AS k)))", [{"a.k", "h.pay"}]),
        ("SELECT * FROM s.a JOIN s.h ON true UNPIVOT (v FOR n IN (pay, y))", [{"a.id"}, {"a.k"}, set(), {"h.pay", "h.y"}]),
        ("SELECT a.k FROM s.a a CROSS JOIN s.h h UNPIVOT (v FOR n IN (pay, y))", [None]),
        # A column of the inner query comes before an outer relation
        ("SELECT (SELECT max(h.pay) FROM (SELECT id AS h FROM s.b) i) FROM s.h h", [{"b.id"}]),
    ],
)
def test_the_table_behind_a_position_or_a_name(sql, sources):
    columns = ferrosql.partial_lineage(sql, KEYED, "databricks").columns
    assert [names(c.sources) if c.complete else None for c in columns] == sources


K = "PIVOT (max(pay) FOR k IN ('K' AS p)) x"


@pytest.mark.parametrize(
    "sql, source, reads",
    [
        # The alias of a `PIVOT` is the name of the relation, not a column of another
        (f"SELECT x.p FROM hr.sal {K} JOIN (SELECT a AS x FROM s.c) c ON true", {"sal.k", "sal.pay"}, {"x": {"sal"}, "c": {"c"}}),
        (f"SELECT x.p FROM hr.sal NATURAL JOIN s.d {K} JOIN (SELECT a AS x FROM s.c) c ON true", None, {"x": {"sal", "d"}, "c": {"c"}}),
        (f"SELECT h.pay FROM hr.sal h {K} JOIN s.p h ON true", {"p.pay"}, {"x": {"sal"}, "h": {"p"}}),
        # A generator does not read its own columns, nor those after it
        ("SELECT t.pay FROM s.c c JOIN hr.sal h ON true LATERAL VIEW explode(split(pay, ',')) t AS pay", None, {"c": {"c"}, "h": {"sal"}, "t": None}),
        ("SELECT t.pay FROM hr.sal h, LATERAL explode(split(pay, ',')) t(pay)", {"sal.pay"}, {"h": {"sal"}, "t": {"sal"}}),
        ("SELECT t.y FROM hr.sal h, LATERAL explode(split(pay, ',')) t(y), LATERAL explode(split(y, ',')) u(pay)", {"sal.pay"}, {"h": {"sal"}, "t": {"sal"}, "u": {"sal"}}),
        # A `PIVOT` uses up `pay`, also where a column list names it
        (f"SELECT l.v FROM hr.sal x JOIN LATERAL (SELECT x.pay AS v FROM s.c c(id, k, pay) {K}) l ON true", None, {"x": {"sal"}, "l": None}),
        (f"SELECT l.v FROM hr.sal x JOIN LATERAL (SELECT x.pay AS v FROM (SELECT * FROM s.c) c(id, k, pay) {K}) l ON true", None, {"x": {"sal"}, "l": None}),
        # A table without a schema may lack what an outer one of its name has
        ("SELECT l.v FROM hr.sal t JOIN LATERAL (SELECT t.pay AS v FROM s.t t) l ON true", None, {"t": {"sal"}, "l": None}),
        ("SELECT (SELECT max(t.pay) FROM s.t t) FROM hr.sal t", None, {"t": {"sal"}}),
        ("SELECT (SELECT max(t.pay) FROM hr.sal t) FROM hr.sal t", {"sal.pay"}, {"t": {"sal"}}),
        # An open inner relation may shadow an outer qualifier with a struct column
        ("SELECT l.v AS o FROM pub.t t JOIN LATERAL (SELECT t.k AS v FROM hr.sal) l ON true", None, {"t": {"t"}, "l": None}),
        ("SELECT (SELECT t.k FROM hr.sal) AS o FROM pub.t t", None, {"t": {"t"}}),
        # A column comes before a key which a join hides
        ("SELECT t.id FROM (SELECT id, a AS t FROM s.c) c JOIN hr.sal t USING (id)", None, {"c": {"c"}, "t": {"sal"}}),
    ],
)
def test_names_which_mean_two_things(sql, source, reads):
    column = ferrosql.partial_lineage(sql, None, "databricks").columns[0]
    assert (names(column.sources) if column.complete else None) == source
    relations = ferrosql.query_blocks(sql, None, "databricks").blocks[0].relations
    assert {r.alias: {t[-1] for t in r.tables} if r.complete else None for r in relations} == reads


@pytest.mark.parametrize("schema", [KEYED, None])
@pytest.mark.parametrize("star", ["*", "c.*", "* FROM (SELECT *"])
@pytest.mark.parametrize("second, complete", [("h.pay", False), ("b.id", True)])
def test_two_columns_of_one_name_are_compared_in_each_query(second, complete, star, schema):
    union = f"SELECT b.id, b.id FROM s.b b UNION ALL SELECT b.id, {second} FROM s.b b JOIN s.h h ON true"
    sql = f"WITH c AS ({union}) SELECT t.c1 FROM (SELECT {star} FROM c{')' * star.count('(')}) t(c0, c1)"
    column = ferrosql.partial_lineage(sql, schema, "databricks").columns[0]
    assert column.complete == complete
    assert not complete or names(column.sources) == {"b.id"}
    # Spark takes the first by name, and the second where a join hides the first
    column = ferrosql.partial_lineage(f"SELECT id FROM (SELECT * FROM ({union}))", schema, "databricks").columns[0]
    assert column.complete and names(column.sources) == {"b.id"}
    for join in ("NATURAL JOIN ({}) u", "JOIN ({}) u USING (id)"):
        sql = f"SELECT u.id FROM (SELECT id FROM s.b) a {join.format(union)}"
        assert ferrosql.partial_lineage(sql, schema, "databricks").columns[0].complete == complete


@pytest.mark.parametrize(
    "sql, tables",
    [
        ("SELECT c.pay FROM (hr.sal c JOIN (SELECT id FROM pub.a) t ON true) JOIN s.t ON true", ["sal", "a", "t"]),
        ("SELECT k2 AS pay FROM (SELECT pay AS k2 FROM hr.sal) t JOIN (SELECT a FROM s.t) t ON true", ["sal", "t"]),
    ],
)
def test_two_relations_of_one_alias_are_listed(sql, tables):
    sql += " UNION ALL SELECT v FROM s.c"
    block = ferrosql.query_blocks(sql, None, "databricks").blocks[0]
    assert [table[-1] for relation in block.relations for table in relation.tables] == tables
    column = ferrosql.partial_lineage(sql, None, "databricks").columns[0]
    assert column.complete and names(column.sources) == {"sal.pay", "c.v"}


@pytest.mark.parametrize(
    "joins",
    [
        # Spark merges the first `id` of a side and keeps the other
        "s.a JOIN s.b ON true NATURAL JOIN s1.x",
        "s.a JOIN s.b ON true JOIN s1.x USING (id)",
        "s.a NATURAL JOIN s.b JOIN s1.x ON true NATURAL JOIN (SELECT 1 AS id) y",
        "(SELECT 1 AS id) y NATURAL JOIN (s1.x JOIN (s.a NATURAL JOIN s.b) ON true)",
    ],
)
def test_a_star_whose_columns_are_not_known_is_not_complete(joins):
    sql = f"SELECT * FROM {joins}"
    assert not any(c.complete for c in ferrosql.partial_lineage(sql, KEYED, "databricks").columns)


def test_a_key_which_both_sides_have_twice_is_twice_in_a_star():
    # `b.*` is `id, id` in Spark
    # and may be with a relation whose columns are not known
    for last in ("(SELECT 1 AS id) y", "(s.a JOIN s.d ON true) y", "s.z"):
        sql = f"SELECT b.* FROM s.b b JOIN s.a a ON true NATURAL FULL JOIN (s1.x x JOIN {last} ON true)"
        assert not any(c.complete for c in ferrosql.partial_lineage(sql, KEYED, "databricks").columns)


@pytest.mark.parametrize(
    "left",
    ["s.z CROSS JOIN s.a", "(s.z CROSS JOIN s.a) t", "s.z CROSS JOIN (s.y JOIN s.w USING (id))", "s.b CROSS JOIN s.a"],
)
def test_a_key_which_two_of_a_side_may_have_is_not_sure(left):
    # Spark takes the first one
    sql = f"SELECT 1 FROM {left} JOIN s1.x USING (id)"
    keys = [key for join in ferrosql.query_blocks(sql, KEYED, "databricks").blocks[0].joins for key in join.using]
    assert keys[-1].unresolved


def test_a_merged_key_which_a_join_around_it_may_merge_again_is_not_sure():
    # Spark: the `id` of `s.z` and `s.a`
    tables = "s.z JOIN (s.a JOIN s.c USING (id) JOIN s.y y(k, id) ON true) USING (id)"
    column = ferrosql.partial_lineage(f"SELECT r.id AS o FROM ({tables}) r", KEYED, "databricks").columns[0]
    assert not column.complete


def test_a_key_behind_a_star_which_a_side_has_twice_is_not_sure():
    tables = "(SELECT id FROM s.a) a CROSS JOIN s.b b(k, id) JOIN s.c c(z, id) USING (id)"
    sql = f"SELECT 1 FROM (SELECT * FROM {tables}) w JOIN s.d d USING (id)"
    assert ferrosql.query_blocks(sql, None, "databricks").blocks[0].joins[0].using[0].unresolved


def test_a_lateral_view_reads_all_an_unsure_key_may_be_of():
    sql = "SELECT u.e FROM s.b NATURAL FULL JOIN s.z LATERAL VIEW explode(array(id)) u AS e"
    view = ferrosql.query_blocks(sql, KEYED, "databricks").blocks[0].relations[2]
    assert ({table[-1] for table in view.tables}, view.complete) == ({"b", "z"}, False)


@pytest.mark.parametrize("known", [True, False])
def test_a_pivot_has_the_names_of_spark(known):
    # Without a schema where a query names the columns
    for seed in range(300):
        make = Brackets(seed)
        found = [Column(name, frozenset({f"w.{name}"})) for name in ["id", "k", "p", "q", "r", "s"]]
        sql = f"(SELECT {'*' if known else 'id, k, p, q, r, s'} FROM s.w)"
        for kind in make.r.choices(["pivot", "unpivot"], k=2):
            pivoted = make.pivot(sql, kind, From(sql, frozenset(), found, frozenset()))
            sql, found = f"(SELECT * FROM {pivoted.sql})", pivoted.columns
        alias = pivoted.sql.split()[-1]
        for query in (f"SELECT * FROM {pivoted.sql}", f"SELECT {alias}.* FROM {pivoted.sql}", f"WITH c AS {sql} SELECT * FROM c"):
            columns = ferrosql.partial_lineage(query, {"s.w": ["id", "k", "p", "q", "r", "s"]} if known else None, "databricks").columns
            assert [c.name for c in columns] == [c.name for c in found], query
            assert [names(c.sources) for c in columns if c.complete] == [set(c.sources) for c in found], query


@pytest.mark.parametrize(
    "pivot, columns",
    [
        ("PIVOT (min(txt) FOR id IN ('A' AS t_a, 'B' AS t_b))", ["lang", "n", "t_a", "t_b"]),
        ("PIVOT (min(txt) FOR id IN ('A', 'b')) p", ["lang", "n", "a", "b"]),
        ("PIVOT (min(txt) AS lo, max(txt) AS hi FOR id IN ('A' AS a)) p", ["lang", "n", "a_lo", "a_hi"]),
        ("PIVOT (min(b.txt) FOR id IN ('A' AS a)) p(c1, c2, c3)", ["c1", "c2", "c3"]),
        ("PIVOT (count(1) FOR (id, lang) IN (('A', 'x') AS a))", ["txt", "n", "a"]),
        ("PIVOT (min(txt) FOR n IN (-1, 2))", ["id", "lang", "-1", "2"]),
        # The names of these are not sure
        ("PIVOT (min(txt), max(txt) FOR id IN ('A' AS a))", ["lang", "n", "*", "a_min(txt)", "a_max(txt)"]),
        ("PIVOT (min(s.f) FOR id IN ('A' AS a))", ["*", "lang", "txt", "n", "a"]),
        ("UNPIVOT ((v, w) FOR u IN ((txt, lang) AS q, (n, lang) AS r))", ["id", "u", "v", "w"]),
    ],
)
def test_the_names_of_a_pivot(pivot, columns):
    sql = f"WITH b AS (SELECT id, lang, txt, n FROM s.d) SELECT * FROM b {pivot}"
    assert [c.name for c in ferrosql.partial_lineage(sql, None, "databricks").columns] == columns


@pytest.mark.parametrize("schema", [{"s.b": ["a", "b"], "s.c": ["x", "y"]}, {"s.c": ["x", "y"]}, None])
@pytest.mark.parametrize(
    "of, column",
    [
        ("((SELECT * FROM s.b b CROSS JOIN s.c c) i(l, k, m, n))", "k"),
        # Spark rejects a `PIVOT` by one of two
        ("(SELECT b.m, b.n, c.n FROM s.b b CROSS JOIN s.c c)", "n"),
    ],
)
@pytest.mark.parametrize("pivot", ["PIVOT (max(m) FOR n IN ('u' AS x)) p", "UNPIVOT (v FOR u IN (m, n)) p"])
def test_a_pivot_may_have_a_column_of_what_is_in_its_brackets(pivot, of, column, schema):
    sql = f"SELECT count({column}) AS o FROM s.t t JOIN {of} {pivot} ON true"
    found = ferrosql.partial_lineage(sql, schema, "databricks").columns[0]
    # `k` is `s.b.b` under the alias list where the columns are known; `n` is there twice
    assert not found.complete or (column == "k" and names(found.sources) == {"b.b"})


def test_a_star_whose_order_is_not_known_keeps_its_names():
    tables = "s.b b JOIN s.a a ON true NATURAL FULL JOIN (s1.x x JOIN s.z ON true)"
    columns = ferrosql.partial_lineage(f"SELECT * FROM (SELECT * FROM {tables})", KEYED, "databricks").columns
    assert {"id", "k"} < {c.name for c in columns}
    assert not any(c.complete for c in columns)


def test_stacked_unions_of_double_columns_are_not_too_large():
    layers = [f"q{i} AS (SELECT * FROM q{i - 1} UNION ALL SELECT * FROM q{i - 1})" for i in range(1, 41)]
    sql = f"WITH q0 AS (SELECT a.*, a.* FROM s.a a), {', '.join(layers)} SELECT * FROM q40"
    columns = ferrosql.partial_lineage(sql, KEYED, "databricks").columns
    assert [c.name for c in columns] == ["id", "k", "id", "k"]
    assert all(c.complete for c in columns)


@pytest.mark.parametrize(
    "sql, schema, dialect, want",
    [
        (
            "SELECT * FROM (SELECT id, k, pay FROM hr.sal) PIVOT (max(pay) AS m FOR k IN (-1, 2))",
            None,
            "bigquery",
            ["id", "m_minus_1", "m_2"],
        ),
        (
            "SELECT * FROM (SELECT id, k, pay FROM hr.sal) PIVOT (max(pay) FOR k IN ('K', 'L'))",
            None,
            "snowflake",
            ["ID", "'K'", "'L'"],
        ),
        (
            "SELECT * FROM (SELECT id, k, pay FROM hr.sal) PIVOT (max(pay) FOR k IN (ANY))",
            None,
            "snowflake",
            ["ID", "*"],
        ),
        (
            "SELECT * FROM (SELECT id, a, b FROM hr.sal) UNPIVOT (val FOR col IN (a, b))",
            None,
            "snowflake",
            ["ID", "COL", "VAL"],
        ),
        (
            "SELECT * FROM hr.sal PIVOT (max(pay) FOR k IN ('K' AS p, 'L' AS q))",
            None,
            "databricks",
            ["*", "p", "q"],
        ),
        (
            "SELECT * FROM hr.sal PIVOT (max(pay) FOR k IN ('K' AS p, 'L' AS q))",
            {"hr.sal": ["id", "k", "pay"]},
            "databricks",
            ["id", "p", "q"],
        ),
        (
            "SELECT * FROM hr.sal UNPIVOT (val FOR col IN (a, b))",
            None,
            "databricks",
            ["*", "col", "val"],
        ),
        (
            "SELECT * FROM hr.sal UNPIVOT (val FOR col IN (a, b))",
            {"hr.sal": ["id", "a", "b"]},
            "databricks",
            ["id", "col", "val"],
        ),
    ],
)
def test_pivot_and_unpivot_dialects_and_bare_tables(sql, schema, dialect, want):
    columns = ferrosql.partial_lineage(sql, schema, dialect).columns
    assert [c.name for c in columns] == want
    expected = {"id": {"id"}, "col": set(), "val": {"a", "b"}, "*": None}
    for column in columns:
        got = {n.split(".")[-1].lower() for n in names(column.sources)} if column.complete else None
        assert got == expected.get(column.name.lower(), {"k", "pay"}), column.name


@pytest.mark.parametrize("depth, fanout", [(6, 5), (3, 20)])
def test_stacked_multi_branch_unions_of_30_double_columns(depth, fanout):
    cols = [f"c{i}" for i in range(30)]
    schema = {"s.a": cols}
    layers = [
        f"q{i} AS ({' UNION ALL '.join(f'SELECT * FROM q{i - 1}' for _ in range(fanout))})"
        for i in range(1, depth + 1)
    ]
    sql = f"WITH q0 AS (SELECT a.*, a.* FROM s.a a), {', '.join(layers)} SELECT * FROM q{depth}"
    columns = ferrosql.partial_lineage(sql, schema, "databricks").columns
    assert [c.name for c in columns] == cols + cols
    assert all(c.complete for c in columns)


def test_r_star_over_natural_join_with_several_shared_columns():
    schema = {"s.a": ["k", "id", "x"], "s.r": ["id", "k", "y"], "s.b": ["x", "z"]}

    cols = ferrosql.partial_lineage(
        "SELECT r.* FROM s.a a NATURAL JOIN s.r r", schema, "databricks"
    ).columns
    assert [c.name for c in cols] == ["k", "id", "y"]
    assert all(c.complete for c in cols)

    listed = ferrosql.partial_lineage(
        "SELECT c1, c2, c3 FROM (SELECT r.* FROM s.a a NATURAL JOIN s.r r) t(c1, c2, c3)",
        schema,
        "databricks",
    ).columns
    assert [(c.name, [str(s) for s in c.sources], c.complete) for c in listed] == [
        ("c1", ["s.r.k"], True),
        ("c2", ["s.r.id"], True),
        ("c3", ["s.r.y"], True),
    ]

    multi = ferrosql.partial_lineage(
        "SELECT r.* FROM s.a a JOIN s.b b ON a.x = b.x NATURAL JOIN s.r r",
        schema,
        "databricks",
    ).columns
    assert [c.name for c in multi] == ["k", "id", "y"]
    assert all(c.complete for c in multi)

    # Without the left side's schema, key order is unknown -> stays incomplete
    unknown = ferrosql.partial_lineage(
        "SELECT r.* FROM s.a a NATURAL JOIN s.r r",
        {"s.r": ["id", "k", "y"]},
        "databricks",
    ).columns
    assert not any(c.complete for c in unknown)

    # Prior NATURAL JOIN on left side -> stays incomplete rather than guessing order
    chained = ferrosql.partial_lineage(
        "SELECT r.* FROM s.a a NATURAL JOIN s.b b NATURAL JOIN s.r r",
        {"s.a": ["x", "k", "id"], "s.b": ["id", "x", "z"], "s.r": ["id", "k", "y"]},
        "databricks",
    ).columns
    assert not any(c.complete for c in chained)


def test_the_text_of_a_spent_budget_stays():
    # Callers match it
    joins = " JOIN ".join(f"s.t{i} a{i}" for i in range(1000))
    sql = f"SELECT {', '.join(f'c{i}' for i in range(1000))} FROM {joins}"
    block = ferrosql.query_blocks(sql, None, "databricks").blocks[0]
    assert "not supported: the query is too large" in map(str, block.unresolved)
    with pytest.raises(Exception, match="the query is too large"):
        ferrosql.partial_lineage(sql, None, "databricks")


def test_many_joins_with_keys_are_within_the_budget():
    sql = "s.t0 t0"
    for i in range(1, 300):
        sql = f"({sql} JOIN s.t{i} t{i} USING (id))"
    block = ferrosql.query_blocks(f"SELECT id FROM {sql}", None, "databricks").blocks[0]
    assert len(block.joins[-1].using[0].sources) == 300 and not block.unresolved
    # As many views of the relations as joins would take minutes
    start = time.perf_counter()
    found = ferrosql.query_blocks(f"SELECT t0.id FROM {sql} LEFT SEMI JOIN s.z USING (id)", None, "databricks")
    assert len(found.blocks[0].joins) == 300 and time.perf_counter() - start < 10
    schema = {f"s.t{i}": ["id", *(f"c{i}_{j}" for j in range(49))] for i in range(0, 200, 2)}
    joins = " NATURAL JOIN ".join(f"s.t{i}" for i in range(200))
    assert ferrosql.partial_lineage(f"SELECT * FROM {joins}", schema, "databricks").columns


@pytest.mark.parametrize("dialect", ["postgres", "databricks"])
@pytest.mark.parametrize(
    "over, windows, sources",
    [
        ("w", "w AS (PARTITION BY b.x)", {"a.x", "b.x"}),
        ("(w)", "w AS (ORDER BY b.x)", {"a.x", "b.x"}),
        ("(w ORDER BY c.z)", "w AS (PARTITION BY b.x)", {"a.x", "b.x", "c.z"}),
        ("v", "w AS (PARTITION BY b.x), v AS (w ORDER BY c.z)", {"a.x", "b.x", "c.z"}),
        ("v", "v AS (w ORDER BY c.z), w AS (v PARTITION BY b.x)", {"a.x", "b.x", "c.z"}),
        ("v", "w AS (PARTITION BY b.x)", None),
    ],
)
def test_a_named_window_is_read(over, windows, sources, dialect):
    tables = "FROM a CROSS JOIN b CROSS JOIN c"
    sql = f"SELECT lag(a.x) OVER {over} AS l {tables} WINDOW {windows}"
    column = ferrosql.partial_lineage(sql, None, dialect).columns[0]
    fact = ferrosql.query_facts(sql, dialect)[0]["columns"][0]
    assert column.complete == fact["complete"] == (sources is not None)
    sql = f"SELECT 1 {tables} WINDOW {windows} QUALIFY lag(a.x) OVER {over} = 1"
    (condition,) = ferrosql.query_blocks(sql, None, "databricks").blocks[0].qualify
    assert condition.complete == (sources is not None)
    if sources:
        assert names(column.sources) == sources
        assert {table[-1] for table in fact["reads"]} == {source[0] for source in sources}
        assert {name for c in condition.columns for name in names(c.sources)} == sources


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
