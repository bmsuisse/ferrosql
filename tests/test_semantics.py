"""The semantic harness must fail on broken input."""

import pathlib
import sys

import pytest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1] / "tools"))

import semantic_ablation  # noqa: E402
import semantic_catalogue  # noqa: E402
import semantic_compare  # noqa: E402
import semantic_harvest  # noqa: E402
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


@pytest.mark.parametrize(
    "sql",
    [
        "DROP TABLE t",
        "SELECT 1; SELECT 2",
        "SELECT * FROM read_csv('/etc/passwd')",
        "SELECT * FROM '/etc/passwd'",
        "SELECT * FROM text.`/etc/passwd`",
        "SELECT java_method('java.lang.System', 'getenv', 'HOME')",
    ],
)
def test_harvest_runs_only_contained_selects(sql):
    assert semantic_harvest.safe(sql, "databricks") is None
    assert semantic_harvest.safe(sql, "duckdb") is None


def test_harvest_reads_printed_results():
    block = "> SELECT abs(-1);\n 1\n> SELECT array(1, 2);\n [1,2]\n"
    found = list(semantic_harvest.printed(block))
    assert [query for query, _ in found] == ["SELECT abs(-1)", "SELECT array(1, 2)"]
    assert semantic_harvest.matches([(1,)], found[0][1])
    assert semantic_harvest.matches([([1, 2],)], found[1][1])
    assert not semantic_harvest.matches([([2, 1],)], found[1][1])


def test_harvest_leaves_out_results_that_depend_on_row_order():
    sql = "SELECT string_agg(x) FROM VALUES ('a'), ('b') AS t(x)"
    assert semantic_harvest.safe(sql, "databricks") is None
    assert semantic_harvest.safe(sql.replace("(x)", "(x ORDER BY x)", 1), "databricks") is not None
