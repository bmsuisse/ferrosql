"""Batches, result caches and awaitables give what the serial functions give: values, errors,
logs and order."""

import asyncio
import logging
import pathlib
import re
import sys

import pytest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "tools"))

import ferrosql
from bench import cases, table_schema
from ferrosql.optimizer import optimize

SCHEMA = table_schema()
PAIRS = [("duckdb", "databricks"), ("databricks", "duckdb"), ("", "bigquery"), ("tsql", "snowflake")]
BROKEN = ["SELECT (", "SELECT 'a", "", "SELECT APPROX_DISTINCT(a, 0.1) FROM t; SELECT 1", "FROM ("]


def checkout():
    import os

    return pathlib.Path(os.environ["SQLGLOT_CHECKOUT"])


def varied(sql, step):
    """The query with other numbers and dates."""
    sql = re.sub(r"(\d{4})-(\d\d)-(\d\d)", lambda m: f"{int(m[1]) + step}-{m[2]}-{m[3]}", sql)
    return re.sub(r"(?<![\w.'-])\d+(?![\w.'-])", lambda m: str(int(m[0]) + step), sql)


@pytest.fixture(scope="module")
def queries():
    tpch = cases("ferrosql", checkout())["parse duckdb"][1]
    lines = (checkout() / "tests/fixtures/identity.sql").read_text().splitlines()
    return [varied(sql, step) for sql in tpch for step in (0, 1, 7)] + lines[::4] + BROKEN


class Logs(logging.Handler):
    def __init__(self):
        super().__init__()
        self.found = []

    def emit(self, record):
        self.found.append((record.levelname, record.getMessage()))


def observed(run):
    """What `run()` returns or raises, and what it logs."""
    logger, handler = logging.getLogger("sqlglot"), Logs()
    # other test modules leave the logger quietened or disabled
    saved = logger.level, logger.disabled, logging.root.manager.disable
    logger.setLevel(logging.DEBUG)
    logger.disabled = False
    logging.disable(logging.NOTSET)
    logger.addHandler(handler)
    try:
        return plain(run()), handler.found
    except Exception as error:
        return plain(error), handler.found
    finally:
        logger.removeHandler(handler)
        logger.setLevel(saved[0])
        logger.disabled = saved[1]
        logging.disable(saved[2])


def plain(value):
    if isinstance(value, list):
        return [plain(item) for item in value]
    if isinstance(value, Exception):
        return type(value).__name__, str(value), getattr(value, "errors", None)
    return repr(value)


def one_by_one(one, items):
    found = []
    for item in items:
        try:
            found.append(one(item))
        except Exception as error:
            found.append(error)
    return found


@pytest.mark.parametrize("read,write", PAIRS)
def test_transpile(queries, read, write):
    expected = observed(lambda: one_by_one(lambda s: ferrosql.transpile(s, read, write), queries))
    assert any(expected[1]), "the corpus should log something"
    batch = lambda: ferrosql.transpile_many(queries, read, write, threads=4, return_errors=True)
    assert observed(batch) == expected

    cached = ferrosql.Transpiler(read, write, cache=len(queries))
    for _ in range(2):  # cold, then warm
        assert observed(lambda: one_by_one(cached.transpile, queries)) == expected
        warm = lambda: cached.transpile_many(queries, threads=4, return_errors=True)
        assert observed(warm) == expected
    small = ferrosql.Transpiler(read, write, cache=3)
    assert observed(lambda: one_by_one(small.transpile, queries)) == expected


def test_options_and_first_error():
    sqls = ["SELECT a, b FROM t", "SELECT (", "SELECT 1"]
    batch = ferrosql.transpile_many(sqls[::2], "tsql", pretty=True, identify=True)
    assert batch == [ferrosql.transpile(s, "tsql", pretty=True, identify=True) for s in sqls[::2]]
    with pytest.raises(ferrosql.ParseError) as raised:
        ferrosql.transpile(sqls[1])
    with pytest.raises(ferrosql.ParseError) as batched:
        ferrosql.transpile_many(sqls)
    assert plain(batched.value) == plain(raised.value)
    assert ferrosql.transpile_many([]) == []


def test_parse(queries):
    for read in ("duckdb", "databricks"):
        expected = observed(
            lambda: one_by_one(lambda s: ferrosql.parse_one(s, read=read), queries)
        )
        batch = lambda: ferrosql.parse_many(queries, read, threads=4, return_errors=True)
        assert observed(batch) == expected


@pytest.mark.parametrize("dialect", ["duckdb", "databricks"])
def test_optimize(queries, dialect):
    fixtures = (checkout() / "tests/fixtures/optimizer/optimizer.sql").read_text().split(";\n")
    sqls = queries[::3] + [re.sub(r"(?m)^(--|#).*\n", "", f).strip() for f in fixtures] + BROKEN

    def serial(sql):
        return optimize(sql, schema=SCHEMA, dialect=dialect)

    expected = observed(lambda: one_by_one(serial, sqls))
    batch = lambda: ferrosql.optimize_many(
        sqls, SCHEMA, dialect, threads=4, return_errors=True
    )
    assert observed(batch) == expected

    written = observed(lambda: one_by_one(lambda s: serial(s).sql(dialect), sqls))
    cached = ferrosql.Optimizer(SCHEMA, dialect, cache=len(sqls))
    for _ in range(2):
        assert observed(lambda: one_by_one(cached.optimize, sqls)) == written
        many = lambda: cached.optimize_many(sqls, threads=4, return_errors=True)
        assert observed(many) == written


def test_batch_trees_keep_one_object_per_node():
    (tree,) = ferrosql.parse_many(["SELECT a + 1 FROM t"])
    column = tree.selects[0].this
    column.meta["seen"] = 1
    assert tree.selects[0].this is column and column.parent is tree.selects[0]


def test_custom_dialects_run_serially_and_are_not_cached():
    class Custom(ferrosql.Dialect):
        class Generator(ferrosql.Dialect.generator_class):
            def select_sql(self, expression):
                return f"custom {expression.expressions[0].this}"

    sqls = ["SELECT 1", "SELECT 2"]
    assert ferrosql.transpile_many(sqls, write=Custom) == [["custom 1"], ["custom 2"]]
    assert asyncio.run(ferrosql.atranspile("SELECT 1", write=Custom)) == ["custom 1"]
    with pytest.raises(ValueError):
        ferrosql.Transpiler(write=Custom, cache=10)


def test_awaitables(queries):
    sqls = queries[:40] + BROKEN

    async def run():
        found = await asyncio.gather(
            *(ferrosql.atranspile(s, "duckdb", "databricks") for s in sqls),
            return_exceptions=True,
        )
        batch = await ferrosql.atranspile_many(sqls, "duckdb", "databricks", return_errors=True)
        parsed = await ferrosql.aparse_one(sqls[0], read="duckdb")
        many = await ferrosql.aparse_many(sqls[:3], "duckdb")
        optimized = await ferrosql.aoptimize(sqls[0], SCHEMA, "duckdb")
        several = await ferrosql.aoptimize_many(sqls[:2], SCHEMA, "duckdb")
        table = await ferrosql.aexecute("SELECT a + 1 AS b FROM t", tables={"t": [{"a": 1}]})
        return found, batch, parsed, many, optimized, several, table

    found, batch, parsed, many, optimized, several, table = asyncio.run(run())
    expected = one_by_one(lambda s: ferrosql.transpile(s, "duckdb", "databricks"), sqls)
    assert plain(found) == plain(batch) == plain(expected)
    assert parsed == ferrosql.parse_one(sqls[0], read="duckdb")
    assert many == [ferrosql.parse_one(s, read="duckdb") for s in sqls[:3]]
    assert [optimized, several[0]] == [optimize(sqls[0], schema=SCHEMA, dialect="duckdb")] * 2
    assert table.rows == [(2,)]


def test_awaitables_log_like_the_functions():
    sql = "SELECT APPROX_DISTINCT(a, 0.1) FROM t"
    expected = observed(lambda: ferrosql.transpile(sql, write="duckdb"))
    assert expected[1]
    assert observed(lambda: asyncio.run(ferrosql.atranspile(sql, write="duckdb"))) == expected


def test_cancellation_and_a_free_event_loop():
    big = "SELECT " + ", ".join(f"c{i} + {i}" for i in range(2000)) + " FROM t"

    async def run():
        tasks = [asyncio.create_task(ferrosql.atranspile(big)) for _ in range(200)]
        ticks = 0
        for _ in range(5):
            await asyncio.sleep(0.001)
            ticks += 1
        for task in tasks:
            task.cancel()
        results = await asyncio.gather(*tasks, return_exceptions=True)
        assert any(isinstance(r, asyncio.CancelledError) for r in results)
        # the pool still works
        assert await ferrosql.atranspile("SELECT 1") == ["SELECT 1"]
        return ticks

    assert asyncio.run(run()) == 5


@pytest.mark.parametrize("threads", [0, 1, 2, 4, 64])
def test_batch_thread_counts(queries, threads):
    sample = queries[:25] + BROKEN
    expected_t = [plain(x) for x in one_by_one(lambda s: ferrosql.transpile(s, "duckdb", "databricks"), sample)]
    got_t = ferrosql.transpile_many(sample, "duckdb", "databricks", threads=threads, return_errors=True)
    assert [plain(x) for x in got_t] == expected_t

    expected_p = [plain(x) for x in one_by_one(lambda s: ferrosql.parse_one(s, read="duckdb"), sample)]
    got_p = ferrosql.parse_many(sample, "duckdb", threads=threads, return_errors=True)
    assert [plain(x) for x in got_p] == expected_p

    opt_sample = queries[:12] + BROKEN
    expected_o = [
        plain(x) for x in one_by_one(lambda s: optimize(s, schema=SCHEMA, dialect="duckdb"), opt_sample)
    ]
    got_o = ferrosql.optimize_many(opt_sample, SCHEMA, "duckdb", threads=threads, return_errors=True)
    assert [plain(x) for x in got_o] == expected_o


def test_concurrent_shared_pool_and_cache(queries):
    from concurrent.futures import ThreadPoolExecutor

    sqls = queries[:40] + BROKEN
    transpiler = ferrosql.Transpiler("duckdb", "databricks", cache=len(sqls))
    optimizer = ferrosql.Optimizer(SCHEMA, "duckdb", cache=len(sqls))
    expected_t = [plain(x) for x in one_by_one(lambda s: ferrosql.transpile(s, "duckdb", "databricks"), sqls)]
    expected_o = [
        plain(x)
        for x in one_by_one(lambda s: optimize(s, schema=SCHEMA, dialect="duckdb").sql("duckdb"), sqls)
    ]

    def run_t(_):
        got = transpiler.transpile_many(sqls, threads=0, return_errors=True)
        assert [plain(x) for x in got] == expected_t

    def run_o(_):
        got = optimizer.optimize_many(sqls, threads=0, return_errors=True)
        assert [plain(x) for x in got] == expected_o

    with ThreadPoolExecutor(4) as pool:
        futs = [pool.submit(run_t, i) for i in range(4)] + [pool.submit(run_o, i) for i in range(4)]
        for fut in futs:
            fut.result()


@pytest.mark.parametrize("capacity", [0, 1, 2])
def test_transpiler_cache_sizes_and_errors(capacity):
    transpiler = ferrosql.Transpiler("duckdb", "databricks", cache=capacity)
    sqls = ["SELECT 1", "SELECT 2", "SELECT 1", "SELECT 3", "SELECT (", "SELECT 2", "SELECT ("]
    expected = [plain(x) for x in one_by_one(lambda s: ferrosql.transpile(s, "duckdb", "databricks"), sqls)]
    for _ in range(2):
        got = transpiler.transpile_many(sqls, threads=2, return_errors=True)
        assert [plain(x) for x in got] == expected
        assert [plain(x) for x in one_by_one(transpiler.transpile, sqls)] == expected
    with pytest.raises(ferrosql.ParseError):
        transpiler.transpile_many(["SELECT 1", "SELECT ("], threads=2, return_errors=False)
