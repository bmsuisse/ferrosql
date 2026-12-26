from ferrosql import transpile

# Databricks to DuckDB
assert transpile(
    "SELECT DATE_ADD(d, 7) AS due, COLLECT_LIST(x) AS xs, CAST(y AS STRING) AS y FROM t",
    read="databricks",
    write="duckdb",
) == [
    "SELECT CAST(d AS DATE) + INTERVAL 7 DAY AS due, "
    "ARRAY_AGG(x) FILTER(WHERE x IS NOT NULL) AS xs, CAST(y AS TEXT) AS y FROM t"
]

# DuckDB to Databricks
assert transpile(
    "SELECT EPOCH_MS(ts), LIST(x), STRFTIME(d, '%Y-%m'), a // 2 FROM t",
    read="duckdb",
    write="databricks",
) == [""
    "SELECT TIMESTAMP_MILLIS(ts), TRANSFORM(COLLECT_LIST(STRUCT(x AS v)), s -> s.v), "
    "DATE_FORMAT(d, 'yyyy-MM'), a DIV 2 FROM t"
]

# Any other pair works the same way
assert transpile("SELECT IFF(a > 1, 'x', 'y') FROM t", read="snowflake", write="duckdb") == [
    "SELECT CASE WHEN a > 1 THEN 'x' ELSE 'y' END FROM t"
]
