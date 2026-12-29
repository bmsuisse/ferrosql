"""Pipe syntax: every operator reads the result of the one before it. DuckDB decides."""

import random
import time

import duckdb
import pytest

import ferrosql
from ferrosql.errors import ErrorLevel, ParseError, UnsupportedError


@pytest.fixture(scope="module")
def con():
    con = duckdb.connect()
    con.execute("CREATE TABLE t (a INT, b INT, c INT)")
    con.execute("INSERT INTO t VALUES (1,10,3),(2,20,1),(1,30,4),(3,40,1),(2,50,5),(3,10,9),(4,20,2),(1,10,3)")
    con.execute("CREATE TABLE u (k INT, w INT)")
    con.execute("INSERT INTO u VALUES (1,100),(1,101),(3,300),(5,500)")
    return con


def translate(sql: str) -> str:
    return ferrosql.transpile(sql, read="bigquery", write="duckdb")[0]


@pytest.mark.parametrize(
    ("pipe", "plain"),
    [
        ("FROM t |> LIMIT 2 |> WHERE a > 1", "SELECT * FROM (SELECT * FROM t LIMIT 2) AS s WHERE a > 1"),
        ("FROM t |> ORDER BY b DESC |> LIMIT 2 |> ORDER BY b",
         "SELECT * FROM (SELECT * FROM t ORDER BY b DESC LIMIT 2) AS s ORDER BY b"),
        ("FROM t |> LIMIT 3 |> AGGREGATE SUM(c) AS s", "SELECT SUM(c) FROM (SELECT * FROM t LIMIT 3) AS s"),
        ("FROM t |> LIMIT 2 OFFSET 2 |> LIMIT 4 OFFSET 2", "SELECT * FROM t LIMIT 0"),
        ("FROM t |> LIMIT 5 |> LIMIT 4 OFFSET 2", "SELECT * FROM t LIMIT 3 OFFSET 2"),
        ("FROM t |> SELECT a, SUM(b) AS total GROUP BY a |> ORDER BY a",
         "SELECT a, SUM(b) FROM t GROUP BY a ORDER BY a"),
        ("FROM t |> AGGREGATE COUNT(*) GROUP AND ORDER BY a", "SELECT a, COUNT(*) FROM t GROUP BY a ORDER BY a"),
        ("FROM t |> AGGREGATE COUNT(*) GROUP BY ALL", "SELECT COUNT(*) FROM t"),
        ("FROM t |> ORDER BY a |> AGGREGATE SUM(c) AS s", "SELECT SUM(c) FROM t"),
        ("FROM t |> WHERE a > 1 |> UNPIVOT(v FOR n IN (b, c)) |> ORDER BY a, n, v",
         "SELECT * FROM (SELECT * FROM t WHERE a > 1) AS s UNPIVOT(v FOR n IN (b, c)) ORDER BY a, n, v"),
        ("FROM t |> WHERE c > 1 |> SELECT a, b |> PIVOT(SUM(b) FOR a IN (1, 2))",
         "SELECT * FROM (SELECT a, b FROM t WHERE c > 1) AS s PIVOT(SUM(b) FOR a IN (1, 2))"),
        ("SELECT a + 1 AS a FROM t |> WHERE a > 2 |> ORDER BY a",
         "SELECT * FROM (SELECT a + 1 AS a FROM t) AS s WHERE a > 2 ORDER BY a"),
        ("FROM t |> WHERE a > 1 |> RIGHT JOIN u ON a = k |> ORDER BY k, w, a, b",
         "SELECT * FROM (SELECT * FROM t WHERE a > 1) AS s RIGHT JOIN u ON a = k ORDER BY k, w, a, b"),
        ("FROM t |> SELECT c |> UNION ALL (SELECT w FROM u ORDER BY w DESC LIMIT 1) |> ORDER BY c",
         "SELECT c FROM t UNION ALL (SELECT w FROM u ORDER BY w DESC LIMIT 1) ORDER BY c"),
    ],
)
def test_operators_apply_in_turn(con, pipe: str, plain: str) -> None:
    assert con.execute(translate(pipe)).fetchall() == con.execute(plain).fetchall()


def test_table_name_survives_the_cut(con) -> None:
    sql = translate("FROM t |> LIMIT 3 |> WHERE t.a > 1")
    assert con.execute(sql).fetchall() == [(2, 20, 1)]


def test_tablesample_after_limit_samples_the_limited_rows() -> None:
    sql = translate("FROM t |> LIMIT 2 |> TABLESAMPLE SYSTEM (50 PERCENT)")
    assert sql.index("LIMIT 2") < sql.index("SAMPLE")


def test_misplaced_clause_is_not_dropped() -> None:
    with pytest.raises(ParseError):
        translate("FROM t |> SELECT a WHERE a > 1")


@pytest.mark.parametrize(
    ("read", "pipe", "plain"),
    [
        ("bigquery", "FROM t |> SET a = b, b = a", "SELECT b, a, c FROM t"),
        ("databricks", "FROM t |> SET a = b, b = a", "SELECT b, b, c FROM t"),
        ("databricks", "FROM t |> ORDER BY ALL |> LIMIT 2 |> DROP a", "SELECT b, c FROM (SELECT * FROM t ORDER BY ALL LIMIT 2)"),
        ("databricks", "FROM t |> ORDER BY 1, 2 |> SELECT b |> LIMIT 1", "SELECT b FROM t ORDER BY a, b LIMIT 1"),
        ("databricks", "FROM t |> WHERE a > 1 |> WITH v AS (SELECT 1 AS k) |> JOIN v ON TRUE",
         "SELECT *, 1 FROM t WHERE a > 1"),
        ("databricks", "FROM t |> WITH t AS (SELECT 100 AS a) |> UNION ALL (SELECT a, a, a FROM t)",
         "SELECT * FROM t UNION ALL SELECT 100, 100, 100"),
        ("bigquery", "FROM t |> WINDOW SUM(a) OVER () AS s", "SELECT *, SUM(a) OVER () FROM t"),
        ("databricks", "FROM t |> UNION ALL TABLE u_wide", "SELECT * FROM t UNION ALL SELECT * FROM u_wide"),
        ("databricks", "VALUES (1), (2) |> AGGREGATE COUNT(*)", "SELECT 2"),
    ],
)
def test_more_operators(con, read: str, pipe: str, plain: str) -> None:
    con.execute("CREATE OR REPLACE VIEW u_wide AS SELECT k, w, k AS x FROM u")
    out = ferrosql.transpile(pipe, read=read, write="duckdb")[0]
    assert sorted(con.execute(out).fetchall()) == sorted(con.execute(plain).fetchall())


@pytest.mark.parametrize("pipe", ["FROM t |> SET a = 1", "FROM t |> RENAME a AS b"])
def test_star_modifiers_which_databricks_lacks_are_reported(pipe: str) -> None:
    with pytest.raises(UnsupportedError):
        ferrosql.transpile(pipe, read="databricks", write="databricks", unsupported_level=ErrorLevel.RAISE)


@pytest.mark.parametrize(
    "pipe", ["FROM t |> SET s.a = 1", "FROM t |> DROP", "FROM t |> RENAME a", "FROM t |> OFFSET -1 |> OFFSET 1"]
)
def test_incomplete_operators_raise(pipe: str) -> None:
    with pytest.raises(ParseError):
        translate(pipe)


@pytest.mark.parametrize(
    ("bar", "plain"),
    [
        ("FROM t | WHERE a > 1 | SELECT b", "SELECT b FROM t WHERE a > 1"),
        ("TABLE t | WHERE a | 4 > 5 | LIMIT 10", "SELECT * FROM t WHERE (a | 4) > 5"),
        ("FROM t AS x | AGGREGATE SUM(a | b) AS s", "SELECT SUM(a | b) FROM t"),
        ("WITH c AS (FROM t | WHERE a = 1) FROM c | SELECT b", "SELECT b FROM t WHERE a = 1"),
        ("FROM t SELECT a | b AS o", "SELECT a | b FROM t"),
    ],
)
def test_databricks_bar_pipes(con, bar: str, plain: str) -> None:
    out = ferrosql.transpile(bar, read="databricks", write="duckdb")[0]
    assert sorted(con.execute(out).fetchall()) == sorted(con.execute(plain).fetchall())


def test_call_passes_the_input_to_the_table_function() -> None:
    sql = "FROM t |> WHERE a > 1 |> CALL ds.f(2) AS r |> SELECT r.x"
    assert ferrosql.transpile(sql, read="bigquery", write="bigquery")[0] == (
        "WITH __tmp1 AS (SELECT * FROM t WHERE a > 1), __tmp2 AS (SELECT * FROM ds.f(TABLE __tmp1, 2) AS r), "
        "__tmp3 AS (SELECT r.x FROM __tmp2) SELECT * FROM __tmp3"
    )


@pytest.mark.parametrize(
    ("pipe", "plain"),
    [
        ("FROM t |> AGGREGATE COUNT(*) AS n GROUP BY 1", "SELECT a, COUNT(*) FROM t GROUP BY a"),
        ("FROM t | AGGREGATE COUNT(*) AS n GROUP BY 1", "SELECT a, COUNT(*) FROM t GROUP BY a"),
        ("FROM t |> AGGREGATE SUM(a) AS s GROUP BY 2 AS k |> WHERE k > 10",
         "SELECT b, SUM(a) FROM t WHERE b > 10 GROUP BY b"),
        ("FROM t |> WHERE a > 1 |> AGGREGATE COUNT(*) GROUP AND ORDER BY 3 DESC",
         "SELECT c, COUNT(*) FROM t WHERE a > 1 GROUP BY c ORDER BY c DESC"),
        ("FROM t |> JOIN u ON a = k |> AGGREGATE COUNT(*) GROUP BY 4, 1 |> WHERE k > 0",
         "SELECT k, a, COUNT(*) FROM t JOIN u ON a = k GROUP BY k, a"),
    ],
)
def test_an_ordinal_of_a_pipe_aggregate_counts_input_columns(con, pipe: str, plain: str) -> None:
    out = ferrosql.transpile(pipe, read="databricks", write="duckdb")[0]
    assert sorted(con.execute(out).fetchall()) == sorted(con.execute(plain).fetchall())
    with pytest.raises(UnsupportedError):
        ferrosql.transpile(pipe, read="databricks", write="databricks", unsupported_level=ErrorLevel.RAISE)


@pytest.mark.parametrize(
    "operator", ["PIVOT (SUM(c) FOR b IN (10, 20))", "UNPIVOT (v FOR n IN (b, c))"]
)
def test_a_pivot_after_as_stays(con, operator: str) -> None:
    out = translate(f"FROM t |> AS z |> {operator}")
    want = con.execute(f"SELECT * FROM t {operator}").fetchall()
    assert sorted(con.execute(out).fetchall(), key=repr) == sorted(want, key=repr)


@pytest.mark.parametrize(
    ("sql", "plain"),
    [
        ("VALUES (0), (1) tab(col) |> WHERE col = 1", "SELECT 1"),
        ("FROM t JOIN u ON t.a = u.k | WHERE t.a > 1 | SELECT b, w", "SELECT b, w FROM t JOIN u ON a = k WHERE a > 1"),
        ("FROM t JOIN u ON t.a | u.k = t.a | SELECT b, w", "SELECT b, w FROM t JOIN u ON (a | k) = a"),
    ],
)
def test_values_alias_and_bar_after_a_join_condition(con, sql: str, plain: str) -> None:
    out = ferrosql.transpile(sql, read="databricks", write="duckdb")[0]
    assert sorted(con.execute(out).fetchall()) == sorted(con.execute(plain).fetchall())


@pytest.mark.parametrize(
    ("sql", "plain"),
    [
        (
            "FROM t |> JOIN u ON t.a = u.k |> PIVOT (SUM(b) FOR c IN (1 AS x, 3 AS y))",
            "SELECT * FROM (SELECT * FROM t JOIN u ON a = k) PIVOT (SUM(b) FOR c IN (1 AS x, 3 AS y))",
        ),
        (
            "FROM t |> FULL JOIN u ON t.a = u.k |> UNPIVOT (v FOR n IN (b, c))",
            "SELECT * FROM (SELECT * FROM t FULL JOIN u ON a = k) UNPIVOT (v FOR n IN (b, c))",
        ),
    ],
)
def test_a_pivot_after_a_join_takes_the_joined_rows(con, sql: str, plain: str) -> None:
    out = ferrosql.transpile(sql, read="databricks", write="duckdb")[0]
    key = lambda row: [str(v) for v in row]
    assert sorted(con.execute(out).fetchall(), key=key) == sorted(con.execute(plain).fetchall(), key=key)


@pytest.mark.parametrize(
    ("sql", "plain"),
    [
        (
            "FROM t |> CROSS JOIN u |> ORDER BY t.c |> SELECT DISTINCT t.a",
            "SELECT DISTINCT t.a FROM t CROSS JOIN u",
        ),
        (
            "FROM t |> JOIN u ON a = k |> ORDER BY t.c |> JOIN u AS v ON t.a = v.k |> SELECT t.b, v.w",
            "SELECT t.b, v.w FROM t JOIN u ON a = k JOIN u AS v ON t.a = v.k",
        ),
        ("FROM t |> ORDER BY a, b, c |> LIMIT 3 |> WHERE t.c > 0 |> SELECT t.a", "SELECT a FROM (SELECT * FROM t ORDER BY a, b, c LIMIT 3) WHERE c > 0"),
        (
            "FROM t |> JOIN u ON a = k |> ORDER BY t.a, b, c, w |> LIMIT 3 |> SELECT t.a, t.c, w",
            "SELECT t.a, c, w FROM t JOIN u ON a = k ORDER BY t.a, b, c, w LIMIT 3",
        ),
        ("FROM t |> EXTEND b + 1 AS n |> SELECT n, t.a", "SELECT b + 1, a FROM t"),
        (
            "FROM t |> WHERE c > 0 |> ORDER BY a |> JOIN t AS n USING (b) |> SELECT b",
            "SELECT b FROM (SELECT * FROM t WHERE c > 0) JOIN t AS n USING (b)",
        ),
        # a column named like its table wins over the table's name
        ("FROM t |> SELECT struct(a AS x) AS t |> SELECT t.x", "SELECT a FROM t"),
        ("FROM t |> SELECT a + 0 AS b, struct(99 AS b) AS t |> SELECT t.b", "SELECT 99 FROM t"),
        ("FROM t |> EXTEND struct(9 AS a) AS t |> WHERE t.a > 0 |> SELECT t.a", "SELECT 9 FROM t"),
        # no CTE is needed, or the CTE lists the column
        (
            "FROM t |> JOIN u ON t.a = u.k |> WHERE t.b > 0 |> ORDER BY t.b |> CROSS JOIN (SELECT 1 AS o) AS x |> SELECT u.w",
            "SELECT u.w FROM t JOIN u ON a = k WHERE b > 0",
        ),
        (
            "SELECT t.a, u.w FROM t JOIN u ON t.a = u.k |> CROSS JOIN (SELECT 1 AS o) AS x |> SELECT u.w",
            "SELECT w FROM t JOIN u ON a = k",
        ),
        (
            "SELECT t.a, u.w FROM t JOIN u ON t.a = u.k |> CROSS JOIN (SELECT 1 AS w) AS x |> WHERE u.w > 0 |> SELECT u.w, t.a",
            "SELECT w, a FROM t JOIN u ON a = k WHERE w > 0",
        ),
    ],
)
def test_a_table_name_reaches_past_a_cte(con, sql: str, plain: str) -> None:
    out = ferrosql.transpile(sql, read="databricks", write="duckdb", unsupported_level=ErrorLevel.RAISE)[0]
    key = lambda row: [str(v) for v in row]
    assert sorted(con.execute(out).fetchall(), key=key) == sorted(con.execute(plain).fetchall(), key=key)


@pytest.mark.parametrize(
    "sql",
    [
        # both tables have the column, or the name is that of a joined table
        "FROM t |> JOIN u ON a = k |> ORDER BY w |> LIMIT 3 |> WHERE w > 0 |> SELECT u.w",
        "FROM t |> JOIN u ON a = k |> ORDER BY w |> LIMIT 3 |> WHERE w > 0 |> SELECT t.*",
        "FROM t |> FULL JOIN u USING (c) |> ORDER BY w |> LIMIT 3 |> WHERE w > 0 |> SELECT t.c",
        # written without the whole generator: an operand of a sum
        "FROM t |> JOIN u ON a = k |> ORDER BY w |> LIMIT 3 |> WHERE w > 0 |> EXTEND u.w + a AS n",
    ],
)
def test_a_table_name_which_cannot_reach_is_reported(sql: str) -> None:
    with pytest.raises(UnsupportedError):
        ferrosql.transpile(sql, read="databricks", write="duckdb", unsupported_level=ErrorLevel.RAISE)


@pytest.mark.parametrize(
    ("sql", "plain"),
    [
        (
            "FROM t JOIN u ON a = k |> PIVOT (SUM(b) FOR c IN (1 AS x, 3 AS y))",
            "SELECT * FROM (SELECT * FROM t JOIN u ON a = k) PIVOT (SUM(b) FOR c IN (1 AS x, 3 AS y))",
        ),
        (
            "FROM t FULL JOIN u ON a = k |> UNPIVOT (v FOR n IN (b, c))",
            "SELECT * FROM (SELECT * FROM t FULL JOIN u ON a = k) UNPIVOT (v FOR n IN (b, c))",
        ),
        (
            "FROM t, u |> PIVOT (SUM(b) FOR c IN (1 AS x, 3 AS y))",
            "SELECT * FROM (SELECT * FROM t, u) PIVOT (SUM(b) FOR c IN (1 AS x, 3 AS y))",
        ),
        (
            "FROM t JOIN u ON a = k |> ORDER BY a, b, c, w |> LIMIT 3 |> WHERE w > 0 |> SELECT t.a, t.b",
            "SELECT a, b FROM t JOIN u ON a = k ORDER BY a, b, c, w LIMIT 3",
        ),
    ],
)
def test_a_join_of_a_leading_from_is_one_input(con, sql: str, plain: str) -> None:
    out = ferrosql.transpile(sql, read="databricks", write="duckdb", unsupported_level=ErrorLevel.RAISE)[0]
    key = lambda row: [str(v) for v in row]
    assert sorted(con.execute(out).fetchall(), key=key) == sorted(con.execute(plain).fetchall(), key=key)


def test_all_columns_of_one_table_after_a_cte_are_reported() -> None:
    sql = "FROM t JOIN u ON a = k |> ORDER BY w |> LIMIT 3 |> WHERE w > 0 |> SELECT t.*"
    with pytest.raises(UnsupportedError):
        ferrosql.transpile(sql, read="databricks", write="duckdb", unsupported_level=ErrorLevel.RAISE)


def test_many_leading_froms_parse_in_linear_time() -> None:
    def best(arms: int) -> float:
        sql = " UNION ALL ".join(["FROM t SELECT a"] * arms)
        times = []
        for _ in range(3):
            start = time.perf_counter()
            ferrosql.parse_one(sql, read="databricks")
            times.append(time.perf_counter() - start)
        return min(times)

    # eight times the arms: 64 times as long if quadratic
    assert best(8000) < 24 * best(1000)


def step(r, cols, ordered, n, join):
    """(pipe text, reference SQL with {p} for the previous query, columns, ordered)"""
    x, y = r.choice(cols), r.choice(cols)
    new = f"n{n}"
    ops = ["where", "select", "extend", "agg", "order", "distinct", "as", "shadow", "window", "selgroup", "union", "set", "rename"]
    if len(cols) > 1:
        ops.append("drop")
    if ordered:
        ops += ["limit"] * 4 + ["offset"]
    if "a" in cols and join:
        ops += ["join"] * 2
    op = r.choice(ops)
    f = "FROM ({p}) AS s"
    if op == "set":
        e = f"{y} + 1 AS {x}"
        return f"SET {x} = {y} + 1", f"SELECT * REPLACE ({e}) {f}", cols, ordered
    if op == "rename":
        return f"RENAME {x} AS {new}", f"SELECT * RENAME ({x} AS {new}) {f}", [new if c == x else c for c in cols], ordered
    if op == "drop":
        return f"DROP {x}", f"SELECT * EXCLUDE ({x}) {f}", [c for c in cols if c != x], ordered
    if op == "offset":
        text = f"OFFSET {r.randint(0, 3)}"
        return text, f"SELECT * {f} {text}", cols, ordered
    if op == "where":
        cond = f"{x} > {r.randint(0, 3)}" + (f" OR {y} < 2" if r.random() < .3 else "")
        return f"WHERE {cond}", f"SELECT * {f} WHERE {cond}", cols, ordered
    if op == "select":
        keep = r.sample(cols, r.randint(1, len(cols)))
        items = [c if r.random() < .6 else f"{c} + 1 AS {new}_{c}" for c in keep]
        d = "DISTINCT " if r.random() < .2 else ""
        out = [i.split(" AS ")[-1] for i in items]
        return f"SELECT {d}{', '.join(items)}", f"SELECT {d}{', '.join(items)} {f}", out, ordered and not d
    if op == "shadow":
        rest = [c for c in cols if c != x]
        items = ", ".join([f"-{x} AS {x}"] + rest)
        return f"SELECT {items}", f"SELECT {items} {f}", [x] + rest, ordered
    if op == "extend":
        e = f"{x} + {y} AS {new}"
        return f"EXTEND {e}", f"SELECT *, {e} {f}", cols + [new], ordered
    if op == "window":
        e = f"SUM({x}) OVER () AS {new}"
        kind = r.choice(["EXTEND", "SELECT"])
        if kind == "EXTEND":
            return f"EXTEND {e}", f"SELECT *, {e} {f}", cols + [new], False
        return f"SELECT {y}, {e}", f"SELECT {y}, {e} {f}", [y, new], False
    if op == "agg":
        agg, s = f"SUM({x})", new
        kind = r.choice(["plain", "group", "groupand", "all", "aggdesc"])
        if kind == "plain":
            return f"AGGREGATE {agg} AS {s}, COUNT(*) AS c{n}", f"SELECT {agg} AS {s}, COUNT(*) AS c{n} {f}", [s, f"c{n}"], False
        if kind == "all":
            return f"AGGREGATE {agg} AS {s} GROUP BY ALL", f"SELECT {agg} AS {s} {f}", [s], False
        if kind == "group":
            return f"AGGREGATE {agg} AS {s} GROUP BY {y}", f"SELECT {y}, {agg} AS {s} {f} GROUP BY {y}", [y, s], False
        if kind == "groupand":
            d = r.choice(["", " DESC", " ASC"])
            return (f"AGGREGATE {agg} AS {s} GROUP AND ORDER BY {y}{d}",
                    f"SELECT {y}, {agg} AS {s} {f} GROUP BY {y} ORDER BY {y}{d or ' ASC'} NULLS {'LAST' if d == ' DESC' else 'FIRST'}", [y, s], True)
        return (f"AGGREGATE {agg} AS {s} DESC GROUP BY {y} ASC",
                f"SELECT {y}, {agg} AS {s} {f} GROUP BY {y} ORDER BY {y} ASC NULLS FIRST, {s} DESC NULLS LAST", [y, s], True)
    if op == "selgroup":
        items = f"{y}, SUM({x}) AS {new} GROUP BY {y}"
        return f"SELECT {items}", f"SELECT {y}, SUM({x}) AS {new} {f} GROUP BY {y}", [y, new], False
    if op == "order":
        keys = r.sample(cols, len(cols))
        keys = [k + r.choice(["", " DESC"]) for k in keys]
        text = ", ".join(keys)
        nulls = ", ".join(k + (" NULLS LAST" if k.endswith("DESC") else " NULLS FIRST") for k in keys)
        if r.random() < .3:  # the same keys by position
            text = ", ".join(str(cols.index(k.split()[0]) + 1) + k[len(k.split()[0]):] for k in keys)
        return f"ORDER BY {text}", f"SELECT * {f} ORDER BY {nulls}", cols, True
    if op == "limit":
        text = f"LIMIT {r.randint(0, 5)}" + (f" OFFSET {r.randint(1, 3)}" if r.random() < .4 else "")
        return text, f"SELECT * {f} {text}", cols, ordered
    if op == "distinct":
        return "DISTINCT", f"SELECT DISTINCT * {f}", cols, False
    if op == "as":
        return f"AS z{n}", "{p}", cols, ordered
    if op == "union":
        arm = f"SELECT {', '.join(str(r.randint(0, 9)) for _ in cols)}"
        if r.random() < .5:
            arm = f"SELECT {', '.join(str(r.randint(0, 9)) for _ in cols)} FROM u ORDER BY 1 LIMIT {r.randint(1, 3)}"
        return f"UNION ALL ({arm})", f"SELECT * {f} UNION ALL ({arm})", cols, False
    side = r.choice(["", "LEFT ", "RIGHT ", "FULL "])
    j = f"{side}JOIN u ON a = k"
    return j, f"SELECT * {f} {j}", cols + ["k", "w"], False

def test_random_chains(con) -> None:
    for seed in range(1500):
        r = random.Random(seed)
        pipe, plain, cols, ordered, join = ["FROM t"], "SELECT * FROM t", ["a", "b", "c"], False, True
        if r.random() < 0.25:
            pipe, plain = ["SELECT a + 1 AS a, b, c FROM t"], "SELECT a + 1 AS a, b, c FROM t"
        for n in range(r.randint(1, 5)):
            text, template, cols, ordered = step(r, cols, ordered, n, join)
            join = join and "JOIN" not in text
            pipe.append(text)
            plain = template.replace("{p}", plain)
        try:
            want = con.execute(plain).fetchall()
        except duckdb.Error:
            continue
        query = " |> ".join(pipe)
        got = con.execute(translate(query)).fetchall()
        if not ordered:
            want, got = sorted(want, key=repr), sorted(got, key=repr)
        assert got == want, query
