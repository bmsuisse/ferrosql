"""The semantic harness must fail on broken input."""

import pathlib
import sys

import pytest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1] / "tools"))

import semantic_ablation  # noqa: E402
import semantic_catalogue  # noqa: E402
import semantic_compare  # noqa: E402
import semantic_runner  # noqa: E402
import semantics  # noqa: E402

GOOD = {"direction": "duckdb->databricks", "sql": "SELECT 1", "function": "x", "status": "refused", "reason": "r"}


def test_ledger_names_the_bad_line(tmp_path):
    path = tmp_path / "ledger.jsonl"
    semantics.dump([GOOD], path)
    assert len(semantics.load(path)) == 1
    line = path.read_text()
    for bad, message in (
        (line, "duplicate of line 1"),
        ("{", "Expecting"),
        (line.replace("refused", "fine"), "status must be"),
        (line.replace("SELECT 1", "SELECT 2"), "id must be"),
    ):
        path.write_text(line + bad)
        with pytest.raises(semantics.Invalid, match=f":2: .*{message}"):
            semantics.load(path)


def test_committed_ledgers_are_valid():
    for path in semantics.DATA.glob("*.jsonl"):
        if not path.name.startswith("harvest"):
            semantics.load(path)


def test_catalogues_know_what_databricks_lacks():
    assert "databricks" in semantic_catalogue.missing("LIST_SUM")
    assert "databricks" not in semantic_catalogue.missing("h3_kring")


def test_ablation_finds_a_lost_order_by():
    sql = "SELECT array_agg(x ORDER BY y) FROM t"
    assert ("ArrayAgg.Order", "expressions", "delete") in semantic_ablation.losses("duckdb->databricks", [sql])


def test_duckdb_structs_are_not_arrays_or_maps():
    status, rows = semantic_runner.Engines().run("duckdb", "SELECT [(1, 2)], MAP {1: 2}")
    assert status == "ok"
    assert semantic_compare.normal(rows[0][0])[1][0][0] == "struct"
    assert semantic_compare.normal(rows[0][1])[0] == "map"
