import threading

import pytest

import ferrosql
from ferrosql.optimizer.qualify_tables import qualify_tables

TABLES = {"s.a": {"k": "int", "n": "string"}, "s.b": ["a_id"], "s.open": None}


@pytest.fixture(scope="module")
def schema():
    return ferrosql.AnalysisSchema(TABLES, "databricks")


def plain(column):
    return f"{column.table}.{column.column}"


def test_partial_lineage(schema):
    found = schema.partial_lineage("WITH c AS (SELECT k AS id, upper(n) AS u FROM a) SELECT id, u, z FROM c")
    assert [(c.name, [str(s) for s in c.sources], c.complete) for c in found.columns] == [
        ("id", ["a.k"], True),
        ("u", ["a.n"], True),
        ("z", [], False),
    ]
    assert found.columns[2].unresolved[0].kind == "unknown_column"
    assert found.columns[2].unresolved[0].column == "z"
    assert found.nodes[found.columns[0].node].expression.sql == "id"
    once = ferrosql.partial_lineage("SELECT K FROM s.a", TABLES, "databricks")
    assert once.columns[0].sources == (schema.partial_lineage("SELECT k FROM s.a").columns[0].sources[0],)
    parsed = ferrosql.parse_one("SELECT k FROM s.a", read="databricks")
    assert str(schema.partial_lineage(parsed).columns[0].sources[0]) == "s.a.k"
    with pytest.raises(ferrosql.NotPhysical):
        found.nodes[0].expression.render_physical(plain)


def test_query_blocks(schema):
    sql = """WITH c AS (SELECT k AS id, upper(n) AS u FROM s.a)
    SELECT c.id, count(*) FROM c JOIN s.b b ON c.id = b.a_id WHERE c.u = 'x' GROUP BY 1 LIMIT 2"""
    found = schema.query_blocks(sql)
    root = found.blocks[0]
    assert root.is_root and root.joins[0].kind == "inner" and root.joins[0].relation == 1
    assert [r.kind for r in root.relations] == ["cte", "table"]
    assert root.relations[0].tables == ((None, "s", "a"),)
    assert root.joins[0].on[0].expression.render_physical(plain) == "a.k = b.a_id"
    assert root.where[0].columns[0].direct is False
    with pytest.raises(ferrosql.NotPhysical):
        root.where[0].expression.render_physical(plain)
    with pytest.raises(ZeroDivisionError):
        root.joins[0].on[0].expression.render_physical(lambda _: 1 / 0)
    assert root.projections[1].aggregate and root.limit.sql.endswith("2")
    assert [g.sql for g in root.group_by] == [root.projections[0].expression.sql]
    assert found.blocks[1].name == "c"


def test_join_lineage(schema):
    scripts = ["CREATE TABLE t AS SELECT k + 1 AS y FROM s.a", "CREATE VIEW v AS SELECT y AS z FROM t"]
    found = schema.join_lineage(scripts)
    assert found[1].table == (None, None, "v")
    assert (found[1].column, str(found[1].sources[0]), found[1].complete) == ("z", "s.a.k", True)
    assert schema.join_lineage_many([scripts, []])[1] == []


def test_the_loaded_schema_answers_as_the_functions(schema):
    sql = "SELECT *, zz FROM s.a"
    assert repr(schema.check(sql)) == repr(ferrosql.check(sql, TABLES, "databricks"))
    assert schema.output_schema(sql) == ferrosql.output_schema(sql, TABLES, "databricks")
    facts = schema.query_facts("SELECT n FROM a WHERE k = 1")
    assert facts[0]["predicates"][0]["columns"][0]["sources"] == ["a.k"]
    assert len(schema) == 3


def test_batches(schema):
    sqls = [f"SELECT k AS c{i} FROM s.a" for i in range(200)] + ["SELECT ("]
    lineage = schema.partial_lineage_many(sqls, threads=8, return_errors=True)
    assert [r.columns[0].name for r in lineage[:-1]] == [f"c{i}" for i in range(200)]
    assert isinstance(lineage[-1], ferrosql.ParseError)
    blocks = schema.query_blocks_many(sqls, return_errors=True)
    assert len(blocks) == 201 and isinstance(blocks[-1], ferrosql.ParseError)
    typed = schema.output_schema_many(sqls, return_errors=True)
    assert typed[0]["columns"] == [("c0", "INT")] and isinstance(typed[-1], ferrosql.ParseError)
    assert schema.check_many(sqls)[-1][0].kind == "syntax_error"
    for many in (schema.partial_lineage_many, schema.query_blocks_many, schema.output_schema_many):
        with pytest.raises(ferrosql.ParseError):
            many(sqls)


def test_shared_between_threads(schema):
    found = []

    def run():
        found.append(str(schema.partial_lineage("SELECT k FROM s.a").columns[0].sources[0]))

    threads = [threading.Thread(target=run) for _ in range(8)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    assert found == ["s.a.k"] * 8


@pytest.mark.parametrize("source", ["STREAM(s.a) h", "STREAM s.a h", "(s.a) h"])
def test_wrapped_tables_keep_their_sources(source):
    tables = {"s.a": ["id", "x"], "s.b": ["id", "y"]}
    sql = f"SELECT h.x FROM {source} JOIN s.b d ON h.id = d.id"
    (column,) = ferrosql.partial_lineage(sql, tables, "databricks").columns
    assert [str(s) for s in column.sources] == ["s.a.x"] and column.complete
    block = ferrosql.query_blocks(sql, tables, "databricks").blocks[0]
    assert block.relations[0].tables == ((None, "s", "a"),)


def test_union_by_name():
    sql = "SELECT x, id FROM s.a UNION ALL BY NAME SELECT id, y FROM s.b"
    found = ferrosql.partial_lineage(sql, {"s.a": ["id", "x"], "s.b": ["id", "y"]}, "databricks")
    assert {c.name: [str(s) for s in c.sources] for c in found.columns} == {
        "x": ["s.a.x"],
        "id": ["s.a.id", "s.b.id"],
        "y": ["s.b.y"],
    }


def test_a_join_in_parentheses_and_a_star_in_a_condition():
    sql = "SELECT a.x FROM s.c c JOIN (s.a a JOIN s.b b ON a.i = b.i) ON c.i = a.i WHERE hash(*) = 1"
    block = ferrosql.query_blocks(sql, {}, "databricks").blocks[0]
    assert [r.tables for r in block.relations] == [((None, "s", t),) for t in "cab"]
    assert len(block.joins) == 2
    assert [str(s) for s in block.where[0].columns[0].sources] == ["s.c.*", "s.a.*", "s.b.*"]
    with pytest.raises(ferrosql.NotPhysical):
        block.where[0].expression.render_physical(plain)


def test_a_bracketed_pivot_stays_valid():
    sql = "SELECT k.a FROM (((t) PIVOT(SUM(a) FOR b IN ('x'))) AS k)"
    found = qualify_tables(ferrosql.parse_one(sql, read="databricks"), dialect="databricks")
    assert "FROM SELECT" not in found.sql("databricks")


def test_shadowed_condition_includes_shadowing_relations():
    sql = "SELECT 1 FROM pub.t t JOIN (SELECT pay AS t FROM hr.sal) c ON true WHERE t.k > 5"
    cond = ferrosql.query_blocks(sql, None, "databricks").blocks[0].where[0]
    assert not cond.complete
    assert cond.relations == (0, 1)


def test_strict_shadowing_option():
    sql = "SELECT t.k AS o FROM pub.t, hr.sal WHERE t.k > 5"
    # Default leaves schema-less same-scope join sharp
    default_col = ferrosql.partial_lineage(sql, None, "databricks").columns[0]
    assert default_col.complete and [str(s) for s in default_col.sources] == ["pub.t.k"]
    default_cond = ferrosql.query_blocks(sql, None, "databricks").blocks[0].where[0]
    assert default_cond.complete and default_cond.relations == (0,)

    # strict_shadowing=True reports ambiguity and includes shadowing sibling relation
    strict_col = ferrosql.partial_lineage(sql, None, "databricks", strict_shadowing=True).columns[0]
    assert not strict_col.complete and strict_col.sources == ()
    assert strict_col.unresolved[0].kind == "ambiguous"
    assert set(strict_col.unresolved[0].candidates) >= {"pub.t", "hr.sal"}

    strict_cond = ferrosql.query_blocks(sql, None, "databricks", strict_shadowing=True).blocks[0].where[0]
    assert not strict_cond.complete and strict_cond.relations == (0, 1)

    # AnalysisSchema methods and *_many
    open_schema = ferrosql.AnalysisSchema({}, "databricks")
    assert not open_schema.partial_lineage(sql, strict_shadowing=True).columns[0].complete
    assert open_schema.query_blocks(sql, strict_shadowing=True).blocks[0].where[0].relations == (0, 1)
    assert not open_schema.partial_lineage_many([sql], strict_shadowing=True)[0].columns[0].complete
    assert open_schema.query_blocks_many([sql], strict_shadowing=True)[0].blocks[0].where[0].relations == (0, 1)

    # Negative controls: closed sibling without `t`, and DuckDB dialect
    closed = ferrosql.partial_lineage(sql, {"hr.sal": ["a", "b"]}, "databricks", strict_shadowing=True).columns[0]
    assert closed.complete and [str(s) for s in closed.sources] == ["pub.t.k"]
    duck = ferrosql.partial_lineage(sql, None, "duckdb", strict_shadowing=True).columns[0]
    assert duck.complete and [str(s) for s in duck.sources] == ["pub.t.k"]
