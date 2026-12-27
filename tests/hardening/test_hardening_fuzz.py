"""What fuzzing and the DuckDB differential found (long runs: `just fuzz`), and a seeded smoke test of expressions."""

import random

import duckdb
import pytest
from querygen import bag
from test_hardening_engine import optimized, transpiled
from test_hardening_robustness import survive

import ferrosql
from ferrosql.executor import execute
from ferrosql.optimizer.qualify import qualify

SCHEMA = {"t": {"a": "INT", "b": "INT", "s": "VARCHAR"}, "u": {"a": "INT", "c": "INT", "s": "VARCHAR"}}
ROWS = {
    "t": [(1, 1, "x"), (2, None, "y"), (None, -7, ""), (3, 3, None), (5, 0, "A%")],
    "u": [(1, 1, "x"), (2, -3, None), (2, 9, "zz"), (None, 0, "")],
}


@pytest.fixture(scope="module")
def connection():
    connection = duckdb.connect()
    for table, rows in ROWS.items():
        connection.execute(f"CREATE TABLE {table} ({', '.join(f'{k} {v}' for k, v in SCHEMA[table].items())})")
        connection.executemany(f"INSERT INTO {table} VALUES (?, ?, ?)", [list(row) for row in rows])
    # `querygen.SCHEMA` has one table more, which `optimized` does not need
    return connection


def rows(connection, sql):
    return bag(connection.execute(sql).fetchall())


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT - ~a, ~ -b, ~ ~a, -(-b) FROM t",
        "SELECT a FROM t WHERE (b IS NULL) = a BETWEEN 2 AND 3",
        "SELECT a FROM t WHERE (b IS NULL) = DATE_TRUNC('year', DATE '2024-05-05' + a) IN (DATE '2024-01-01')",
        "SELECT a, CAST(a AS DOUBLE) / 10 + 0.2 = 0.3, CAST(a AS DOUBLE) / 10 - 0.1 >= 0.2 FROM t",
        "SELECT * FROM t ASOF JOIN u USING (a, s)",
        "SELECT t.a, u.c FROM t ASOF LEFT JOIN u USING (a)",
    ],
)
def test_same_rows(connection, sql):
    assert rows(connection, transpiled(sql)) == rows(connection, sql)
    assert rows(connection, optimized(sql)) == rows(connection, sql)


TABLES = {table: [dict(zip(SCHEMA[table], row)) for row in values] for table, values in ROWS.items()}


@pytest.mark.parametrize("sql", ["SELECT 1 AS x FROM t HAVING COUNT(*) > 100", "SELECT 1 AS x FROM t HAVING COUNT(*) > 1"])
def test_executor_having_without_group(connection, sql):
    assert bag(execute(sql, tables=TABLES, dialect="duckdb").rows) == rows(connection, sql)


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT a FROM t QUALIFY ROW_NUMBER() OVER (ORDER BY a) = 1",
        "SELECT a FROM t TABLESAMPLE (1 ROWS)",
        "SELECT a FROM t USING SAMPLE 1 ROWS",
    ],
)
def test_executor_refuses_what_it_would_ignore(sql):
    with pytest.raises(Exception, match="cannot run"):
        execute(sql, tables=TABLES, dialect="duckdb")


def test_executor_having_reads_a_bare_column():
    with pytest.raises(Exception, match="must be aggregated"):
        execute("SELECT a FROM t HAVING a > 1", tables=TABLES, dialect="duckdb")


@pytest.mark.parametrize("condition, operator", [("", ">="), ("MATCH_CONDITION (t.ts >= q.ts) ", "=")])
def test_asof_using(condition, operator):
    sql = f"SELECT t.v, q.p FROM t ASOF JOIN q {condition}USING (k)"
    schema = {"t": {"v": "int", "ts": "int", "k": "int"}, "q": {"p": "int", "ts": "int", "k": "int"}}
    out = qualify(ferrosql.parse_one(sql, "snowflake"), schema=schema, dialect="snowflake").sql("snowflake")
    assert f'ON "T"."K" {operator} "Q"."K"' in out


def names(n, item, separator=", "):
    return separator.join(item(i) for i in range(n))


# Cubic before: minutes each
BLOWUPS = {
    "ctes": "WITH " + names(2000, lambda i: f"c{i} AS (SELECT x FROM t)") + " SELECT x FROM c0",
    "named windows": "SELECT " + names(2000, lambda i: f"SUM(x) OVER w{i} AS c{i}")
    + " FROM t WINDOW " + names(2000, lambda i: f"w{i} AS (PARTITION BY a)"),
    "doubling forward aliases": "SELECT " + names(40, lambda i: f"a{i + 1} + a{i + 1} AS a{i}") + ", x AS a40 FROM t",
}  # fmt: skip


@pytest.mark.parametrize("name", BLOWUPS)
def test_no_blowup(name):
    survive([[name, "duckdb", BLOWUPS[name]]])


def test_long_alias_chain_qualifies():
    chain = names(350, lambda i: f"CASE WHEN a > {i} AND b IN (1, 2) THEN c{i} + a * 2 ELSE COALESCE(b, {i}) END AS c{i + 1}")
    qualify(ferrosql.parse_one(f"SELECT a AS c0, {chain} FROM t", "duckdb"), schema=SCHEMA, dialect="duckdb")


def expression(r, kind, depth=0):
    """A random expression of `kind` over `t`, without parentheses where precedence should do."""

    def sub(other=kind):
        return expression(r, other, depth + 1)

    leaf = depth > 2 or r.random() < 0.3
    if kind == "int":
        if leaf:
            return r.choice(["a", "b", "0", "1", "2", "-1", "NULL", "5"])
        return r.choice(
            [
                lambda: f"({sub()} {r.choice('+-*')} {sub()})",
                lambda: f"{sub()} {r.choice('+-*')} {sub()}",
                lambda: f"COALESCE({sub()}, {sub()})",
                lambda: f"NULLIF({sub()}, {sub()})",
                lambda: f"CASE WHEN {sub('bool')} THEN {sub()} ELSE {sub()} END",
                lambda: f"- {sub()}",
                lambda: f"ABS({sub()})",
                lambda: f"{sub()} % {r.choice([2, 3, -2])}",
                lambda: f"LENGTH({sub('str')})",
                lambda: f"CAST({sub('bool')} AS INT)",
            ]
        )()
    if kind == "str":
        if leaf:
            return r.choice(["s", "'x'", "''", "NULL", "'A%'"])
        return r.choice(
            [
                lambda: f"{sub()} || {sub()}",
                lambda: f"CONCAT({sub()}, {sub()})",
                lambda: f"COALESCE({sub()}, {sub()})",
                lambda: f"UPPER({sub()})",
                lambda: f"SUBSTRING({sub()}, {r.choice([0, 1, 2])}, {r.choice([0, 1, 2])})",
                lambda: f"CASE WHEN {sub('bool')} THEN {sub()} ELSE {sub()} END",
                lambda: f"CAST({sub('int')} AS VARCHAR)",
            ]
        )()
    if leaf:
        return r.choice(["TRUE", "FALSE", "NULL", "a > 0", "s = 'x'", "b IS NULL"])

    def comparison():
        other = r.choice(["int", "int", "str"])
        operator = r.choice(["=", "<>", "<", "<=", ">", ">=", "IS DISTINCT FROM", "IS NOT DISTINCT FROM"])
        return f"{sub(other)} {operator} {sub(other)}"

    negate = r.choice(["", "NOT "])
    return r.choice(
        [
            comparison,
            comparison,
            lambda: f"({sub()} AND {sub()})",
            lambda: f"{sub()} OR {sub()}",
            lambda: f"{sub()} AND {sub()}",
            lambda: f"NOT {sub()}",
            lambda: f"({sub()}) = ({sub()})",
            lambda: f"({sub()}) IS {negate}{r.choice(['TRUE', 'FALSE', 'NULL'])}",
            lambda: f"{sub('int')} {negate}IN ({sub('int')}, {sub('int')})",
            lambda: f"{sub('int')} {negate}BETWEEN {sub('int')} AND {sub('int')}",
            lambda: f"{sub('str')} {negate}LIKE '{r.choice(['x%', '%', '_', ''])}'",
            lambda: f"{sub('int')} {r.choice('+-')} {r.choice([1, 2])} {r.choice('=<>')} {r.choice([0, 1, 5])}",
        ]
    )()


def test_expression_smoke(connection):
    checked, wrong = 0, []
    for seed in range(2500):
        r = random.Random(seed)
        if r.random() < 0.5:
            columns = ", ".join(f"{expression(r, r.choice(['int', 'str', 'bool']))} AS c{i}" for i in range(3))
            sql = f"SELECT {columns} FROM t"
        else:
            sql = f"SELECT a, b FROM t WHERE {expression(r, 'bool')}"
        try:
            want = rows(connection, sql)
        except duckdb.Error:
            continue
        checked += 1
        for step in (transpiled, optimized):
            try:
                if rows(connection, step(sql)) != want:
                    wrong.append(f"seed {seed} {step.__name__}: other rows for {sql}")
            except Exception as error:
                wrong.append(f"seed {seed} {step.__name__}: {type(error).__name__} {str(error)[:200]} for {sql}")
    assert checked > 1500
    assert not wrong, "\n".join(wrong[:5])
