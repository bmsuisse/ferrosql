"""Lineage against queries built with their true sources: an answer marked complete is never wrong."""

import duckdb
import pytest
from lineagegen import TABLES, Lineage

import ferrosql

SCHEMA = {table: {column: "INT" for column in columns} for table, columns in TABLES.items()}
# DuckDB takes a `USING` column unqualified even after a later join repeats the name; see the xfail below.
OMIT = ["using then join"]


@pytest.fixture(scope="module")
def connection():
    connection = duckdb.connect()
    for table, columns in SCHEMA.items():
        connection.execute(f"CREATE TABLE {table} ({', '.join(f'{c} INT' for c in columns)})")
    return connection


def sources(column):
    return {f"{source.table}.{source.column}".lower() for source in column.sources}


@pytest.mark.parametrize("known", [SCHEMA, {"t": SCHEMA["t"]}, {}], ids=["schema", "one table", "no schema"])
def test_complete_answers_are_true(connection, known):
    total = complete = 0
    wrong = []
    for seed in range(4000):
        sql, truth = Lineage(seed, omit=OMIT).query()
        try:
            connection.execute("EXPLAIN " + sql)
        except duckdb.Error:
            continue
        columns = ferrosql.partial_lineage(sql, known, "duckdb").columns
        total += len(truth)
        if [c.name.lower() for c in columns] != [name for name, _, _ in truth]:
            # Unexpanded stars: fewer columns, which must say so.
            assert not all(c.complete for c in columns), f"seed {seed}: columns of {sql}"
            continue
        for column, (name, must, may) in zip(columns, truth):
            if not column.complete:
                continue
            complete += 1
            got = sources(column)
            # Without the columns of every table a source may be named that the schema would have ruled out.
            if not must <= got <= may:
                wrong.append(f"seed {seed}: {name} {sorted(got)} instead of {sorted(must)}..{sorted(may)}: {sql}")
    assert not wrong, f"{len(wrong)} wrong\n" + "\n".join(sorted(wrong, key=len)[:3])
    assert total > 4000 and complete > (0.95 if known is SCHEMA else 0.2) * total


@pytest.mark.xfail(reason="lineage: unqualified USING column after a later join adds that table's column", strict=True)
def test_using_column_then_join():
    column = ferrosql.partial_lineage("SELECT c FROM v AS a JOIN v AS b USING (c) CROSS JOIN u", SCHEMA, "duckdb")
    assert not column.columns[0].complete or sources(column.columns[0]) == {"v.c"}
