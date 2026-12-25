"""The training run of `maturin build --release --pgo` (`[tool.maturin] pgo-command`).

Ordinary warehouse SQL through parse, transpile and optimize. It is deliberately not the TPC-H
set tools/bench.py measures, so that the benchmark is not what the build was tuned on.
"""

import ferrosql
from ferrosql.optimizer import optimize

SCHEMA = {
    "shop": {
        "id": "bigint",
        "region": "string",
        "opened": "date",
    },
    "sale": {
        "id": "bigint",
        "shop_id": "bigint",
        "at": "timestamp",
        "amount": "decimal(18, 2)",
        "note": "string",
    },
}

QUERIES = [
    "SELECT s.region, COUNT(*) AS n, SUM(f.amount) AS total FROM sale AS f"
    " JOIN shop AS s ON s.id = f.shop_id WHERE f.at >= CAST('2024-01-01' AS DATE)"
    " GROUP BY s.region HAVING SUM(f.amount) > 100 ORDER BY total DESC LIMIT 10",
    "WITH ranked AS (SELECT shop_id, amount, ROW_NUMBER() OVER (PARTITION BY shop_id"
    " ORDER BY at DESC) AS rn FROM sale) SELECT * FROM ranked WHERE rn = 1",
    "SELECT id, CASE WHEN amount > 10 THEN 'big' WHEN amount IS NULL THEN 'none' ELSE 'small'"
    " END AS size, COALESCE(note, '') || '!' AS note, DATE_TRUNC('month', at) AS month FROM sale",
    "SELECT * FROM shop WHERE id IN (SELECT shop_id FROM sale WHERE amount BETWEEN 1 AND 5)"
    " AND EXISTS (SELECT 1 FROM sale WHERE sale.shop_id = shop.id) AND region LIKE 'n%'",
    "SELECT shop_id, EXTRACT(YEAR FROM at) AS y, AVG(amount), MAX(at) - INTERVAL '7' DAY"
    " FROM sale GROUP BY 1, 2 UNION ALL SELECT id, 0, 0, opened FROM shop",
]

OTHER = [
    "CREATE TABLE IF NOT EXISTS t (a INT PRIMARY KEY, b VARCHAR(10) NOT NULL, c DECIMAL(10, 2))",
    "INSERT INTO t (a, b) VALUES (1, 'x'), (2, 'y')",
    "UPDATE t SET b = 'z' WHERE a = 1",
    "DELETE FROM t WHERE a IN (1, 2)",
    "SELECT TRY_CAST(x AS INT), STRUCT(a, b), ARRAY(1, 2, 3)[1], y:z.w FROM t",
    "SELECT a FROM t LATERAL VIEW EXPLODE(b) e AS a QUALIFY RANK() OVER (ORDER BY a) = 1",
]

DIALECTS = ["", "duckdb", "databricks", "spark", "snowflake", "bigquery", "postgres", "tsql"]


def main():
    for _ in range(20):
        for read in DIALECTS:
            for sql in QUERIES + OTHER:
                try:
                    written = ferrosql.transpile(sql, write=read)[0]
                    ferrosql.parse_one(written, read=read)
                    ferrosql.transpile(written, read=read, write="duckdb")
                except ferrosql.SqlglotError:
                    pass
        for sql in QUERIES:
            optimize(sql, schema=SCHEMA).sql("duckdb")


if __name__ == "__main__":
    main()
