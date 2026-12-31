"""Tests for `style="sqlfmt"` (Issue #20) and comparison against `shandy-sqlfmt` when installed."""

from __future__ import annotations

import subprocess
import sys

import pytest

import ferrosql


def test_sqlfmt_preset_and_overrides() -> None:
    sql = "SELECT COUNT(*), CAST(x AS VARCHAR(10)), \"MixedCase\" FROM MyTable  -- end"
    found = ferrosql.format_sql(sql, "duckdb", style="sqlfmt")
    assert found.sql == 'select count(*), cast(x as varchar(10)), "MixedCase" from MyTable  -- end'
    assert not found.unchanged
    assert ferrosql.format_sql(found.sql, "duckdb", style="sqlfmt").sql == found.sql

    upper = ferrosql.format_sql("select a from t", "duckdb", style="sqlfmt", keyword_case="upper")
    assert upper.sql == "SELECT a FROM t"

    indented = ferrosql.format_sql(
        "select very_long_col_one, very_long_col_two, very_long_col_three, very_long_col_four, very_long_col_five from t",
        "duckdb",
        style="sqlfmt",
        indent=2,
    )
    assert "\n  very_long_col_one," in indented.sql


def test_sqlfmt_case_setops_cte_comments_and_directives() -> None:
    assert (
        ferrosql.format_sql("select case when a = 1 then 'x' else 'y' end from t", "duckdb", style="sqlfmt").sql
        == "select case when a = 1 then 'x' else 'y' end from t"
    )
    long_case = (
        "select case when very_long_condition_one = 1 then 'first_branch' "
        "when very_long_condition_two = 2 then 'second_branch' else 'fallback' end from t"
    )
    assert ferrosql.format_sql(long_case, "duckdb", style="sqlfmt").sql == (
        "select\n"
        "    case\n"
        "        when very_long_condition_one = 1\n"
        "        then 'first_branch'\n"
        "        when very_long_condition_two = 2\n"
        "        then 'second_branch'\n"
        "        else 'fallback'\n"
        "    end\n"
        "from t"
    )
    assert (
        ferrosql.format_sql("select a from t union all select b from u", "duckdb", style="sqlfmt").sql
        == "select a\nfrom t\nunion all\nselect b\nfrom u"
    )
    assert (
        ferrosql.format_sql("with a as (select 1 as x) select x from a", "duckdb", style="sqlfmt").sql
        == "with a as (select 1 as x)\nselect x\nfrom a"
    )
    assert (
        ferrosql.format_sql("select a, -- first\n b from t -- end", "duckdb", style="sqlfmt").sql
        == "select\n    a,  -- first\n    b\nfrom t  -- end"
    )
    script = "-- fmt: off\nSELECT   1,   2   FROM   t;\n-- fmt: on\nSELECT   3,   4   FROM   u;"
    assert (
        ferrosql.format_sql(script, "duckdb", style="sqlfmt").sql
        == "-- fmt: off\nSELECT   1,   2   FROM   t;\n-- fmt: on\nselect 3, 4 from u;"
    )
    mid = "SELECT   a\n-- fmt: off\n,   b\n-- fmt: on\nFROM   t"
    mid_out = ferrosql.format_sql(mid, "duckdb", style="sqlfmt").sql
    assert ",   b" in mid_out and "from t" in mid_out
    fake = "-- fmt: off\nSELECT   '-- fmt: on',   a   FROM   t;\nSELECT   1,   2   FROM   u;"
    assert ferrosql.format_sql(fake, "duckdb", style="sqlfmt").sql == fake


def test_sqlfmt_invalid_style_raises() -> None:
    with pytest.raises(ValueError, match="style"):
        ferrosql.format_sql("select 1", "duckdb", style="unknown")


def test_fmt_off_preserves_leading_indentation() -> None:
    sql = """select
    case
            -- fmt: off
            when a = 1 or b = 2
            -- fmt: on
        then 1
        else 0
    end as x
from t
"""
    for style in ("sqlfmt", "default"):
        found = ferrosql.format_sql(sql, dialect="databricks", style=style)
        assert "            -- fmt: off\n            when a = 1 or b = 2\n            -- fmt: on" in found.sql
        assert ferrosql.format_sql(found.sql, dialect="databricks", style=style).sql == found.sql

    top_indented = "    -- fmt: off\nSELECT   1,   2   FROM   t;\n    -- fmt: on\nSELECT   3,   4   FROM   u;"
    got = ferrosql.format_sql(top_indented, dialect="databricks", style="sqlfmt").sql
    assert got == "    -- fmt: off\nSELECT   1,   2   FROM   t;\n    -- fmt: on\nselect 3, 4 from u;"
    assert ferrosql.format_sql(got, dialect="databricks", style="sqlfmt").sql == got


def test_sqlfmt_cli() -> None:
    done = subprocess.run(
        [sys.executable, "-m", "ferrosql", "format", "-", "--dialect", "duckdb", "--style", "sqlfmt"],
        input="SELECT   COUNT(*)   FROM   t  -- total",
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert done.returncode == 0, done.stderr
    assert done.stdout == "select count(*) from t  -- total"


@pytest.mark.parametrize(
    "sql",
    [
        "select a, b from t",
        "select a from t union all select b from u",
        "select case when a = 1 then 'x' else 'y' end from t",
        "select count(*), cast(x as varchar(10)) from t",
        "select a, -- first\nb from t -- end",
    ],
)
def test_matches_shandy_sqlfmt(sql: str) -> None:
    sqlfmt_api = pytest.importorskip("sqlfmt.api")
    mode = sqlfmt_api.Mode()
    expected = sqlfmt_api.format_string(sql, mode).rstrip("\n")
    got = ferrosql.format_sql(sql, "duckdb", style="sqlfmt").sql
    assert got == expected
