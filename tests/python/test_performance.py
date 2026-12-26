"""Rewrites of paths that were quadratic keep their output. Sizes are small: timing is not asserted."""

from concurrent.futures import ThreadPoolExecutor

import pytest

import ferrosql
from ferrosql import ErrorLevel, parse_one
from ferrosql.errors import UnsupportedError
from ferrosql.optimizer.simplify import simplify
from ferrosql.tokens import Tokenizer


def to_tsql(sql: str) -> str:
    return ferrosql.transpile(sql, read="duckdb", write="tsql")[0]


def test_connector_chain() -> None:
    sql = "SELECT 1 WHERE a /* x */ AND b AND (c OR d OR e)"
    assert parse_one(sql).sql() == sql


def test_nested_ctes_move_to_the_top_in_order() -> None:
    sql = (
        "SELECT * FROM (WITH b AS (WITH a AS (SELECT 1 AS x) SELECT x FROM a) SELECT x FROM b) AS s "
        "UNION ALL SELECT * FROM (WITH c AS (SELECT 2 AS x) SELECT x FROM c) AS t"
    )
    assert to_tsql(sql) == (
        "WITH a AS (SELECT 1 AS x), b AS (SELECT x AS x FROM a), c AS (SELECT 2 AS x) "
        "SELECT * FROM (SELECT x AS x FROM b) AS s UNION ALL SELECT * FROM (SELECT x AS x FROM c) AS t"
    )


def test_qualify_window_names_skip_taken_ones() -> None:
    sql = (
        "SELECT a AS _w, b FROM t "
        "QUALIFY ROW_NUMBER() OVER (PARTITION BY a) = 1 AND COUNT(*) OVER () > c AND SUM(b) OVER () > 0"
    )
    assert to_tsql(sql) == (
        "SELECT _w, b FROM (SELECT a AS _w, b AS b, SUM(b) OVER () AS _w_2, "
        "ROW_NUMBER() OVER (PARTITION BY a) AS _w_3, COUNT_BIG(*) OVER () AS _w_4, c AS c FROM t) AS _t "
        "WHERE _w_3 = 1 AND _w_4 > c AND _w_2 > 0"
    )


def test_concat_chain_merges_adjacent_strings_only() -> None:
    def simplified(sql: str) -> str:
        return simplify(parse_one(sql)).sql()

    assert simplified("SELECT a || b || 'x' || 'y' || c || 'z' || d") == "SELECT a || b || 'xy' || c || 'z' || d"
    assert simplified("SELECT a || (b || c) || d") == "SELECT a || (b || c) || d"


def test_a_shared_tokenizer_takes_turns_across_threads() -> None:
    # `tokenize` releases the GIL, so two threads can now be inside one tokenizer at once
    sql = "SELECT " + ", ".join(f"c{i}" for i in range(2000))
    tokenizer = Tokenizer()
    expected = len(tokenizer.tokenize(sql))
    with ThreadPoolExecutor(4) as pool:
        found = list(pool.map(lambda _: len(tokenizer.tokenize(sql)), range(32)))
    assert found == [expected] * 32


def test_approx_quantiles_refuses_a_bucket_count_it_cannot_write_out() -> None:
    sql = "SELECT APPROX_QUANTILES(DISTINCT x, 999999999999999999) FROM t"
    tree = parse_one(sql, read="bigquery")
    assert "999999999999999999" in tree.sql("duckdb")
    with pytest.raises(UnsupportedError, match="too large"):
        tree.sql("duckdb", unsupported_level=ErrorLevel.RAISE)
