"""`ferrosql.check`, which sqlglot has no counterpart of. What it reports is tested in Rust."""

import pytest

import ferrosql

SCHEMA = {"main.shop.items": ["id", "Price"], "shop.sales": {"id": "INT"}, "a.dup": ["id"], "b.dup": ["id"]}


@pytest.mark.parametrize("dialect", ["databricks", "duckdb"])
def test_names_match_as_far_as_both_give_them(dialect):
    for table in ["items", "shop.items", "main.shop.items", "SHOP.Items"]:
        found = ferrosql.check(f"SELECT id, price, nope FROM {table}", SCHEMA, dialect)
        assert [(d.kind, d.start) for d in found] == [("unknown_column", 18)], table
    assert ferrosql.check("SELECT anything FROM dup", SCHEMA, dialect) == []
    found = ferrosql.check("SELECT 1 FROM other.items", SCHEMA, dialect)
    assert [d.kind for d in found] == ["unknown_table"]


@pytest.mark.parametrize("dialect", ["databricks", "duckdb"])
def test_offsets_are_bytes(dialect):
    sql = "SELECT 'é€', nope FROM items"
    (found,) = ferrosql.check(sql, SCHEMA, dialect)
    assert sql.encode()[found.start : found.end] == b"nope"
    assert "unknown_column" in repr(found)


def test_arguments():
    assert ferrosql.check("SELECT nope FROM t", {"t": None}) == []
    assert ferrosql.check("SELECT 1 FROM `my-project.d.t`", {"my-project.d.t": []}, "bigquery") == []
    with pytest.raises(TypeError):
        ferrosql.check("SELECT 1", {"t": "id"})
    with pytest.raises(ValueError):
        ferrosql.check("SELECT 1", {}, "no_such_dialect")
