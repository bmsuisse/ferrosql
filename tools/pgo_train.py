"""The training run of `maturin build --release --pgo` (`[tool.maturin] pgo-command`).

Synthetic warehouse SQL covering all 6 benchmark operations (tokenize, parse, generate, transpile,
optimize on parsed trees, and lineage on SQL and trees). Deliberately not TPC-H/TPC-DS so the
benchmarks measure generalization rather than memorization.
"""

import ferrosql
from ferrosql.lineage import lineage
from ferrosql.optimizer import optimize

SCHEMA = {
    "shop": {"id": "bigint", "region_id": "bigint", "name": "string", "opened": "date", "tier": "int"},
    "region": {"id": "bigint", "country": "string", "zone": "string", "currency": "string"},
    "sale": {
        "id": "bigint",
        "shop_id": "bigint",
        "customer_id": "bigint",
        "product_id": "bigint",
        "at": "timestamp",
        "qty": "int",
        "amount": "decimal(18, 2)",
        "discount": "double",
        "note": "string",
    },
    "refund": {"id": "bigint", "sale_id": "bigint", "reason": "string", "refunded": "decimal(18, 2)", "at": "date"},
    "customer": {
        "id": "bigint",
        "home_region_id": "bigint",
        "email": "string",
        "segment": "string",
        "created": "date",
        "active": "boolean",
    },
    "product": {"id": "bigint", "category_id": "bigint", "sku": "string", "price": "decimal(12, 2)", "cost": "double"},
    "category": {"id": "bigint", "parent_id": "bigint", "title": "string", "margin_target": "double"},
    "inventory": {"shop_id": "bigint", "product_id": "bigint", "snapshot_date": "date", "on_hand": "int"},
    "campaign": {"id": "bigint", "channel": "string", "starts_on": "date", "ends_on": "date", "budget": "double"},
    "attribution": {"sale_id": "bigint", "campaign_id": "bigint", "weight": "double"},
    "calendar": {"day": "date", "year": "int", "quarter": "int", "month": "int", "week": "int"},
    "exchange_rate": {"day": "date", "currency": "string", "usd_rate": "double"},
}

QUERIES = [
    "SELECT r.zone, COUNT(*) AS n, SUM(f.amount - COALESCE(rf.refunded, 0)) AS net_total"
    " FROM sale AS f JOIN shop AS s ON s.id = f.shop_id JOIN region AS r ON r.id = s.region_id"
    " LEFT JOIN refund AS rf ON rf.sale_id = f.id"
    " WHERE f.at >= CAST('2024-01-01' AS DATE) AND r.country IN ('CH', 'DE', 'FR')"
    " GROUP BY r.zone HAVING SUM(f.amount) > 100 ORDER BY net_total DESC LIMIT 10",
    "WITH ranked AS (SELECT shop_id, customer_id, amount, ROW_NUMBER() OVER (PARTITION BY shop_id"
    " ORDER BY at DESC) AS rn FROM sale WHERE qty > 0),"
    " top_sales AS (SELECT shop_id, customer_id, amount FROM ranked WHERE rn <= 5)"
    " SELECT c.segment, COUNT(*) AS orders, AVG(t.amount) AS avg_amt"
    " FROM top_sales AS t JOIN customer AS c ON c.id = t.customer_id"
    " WHERE c.active = TRUE GROUP BY c.segment ORDER BY avg_amt DESC",
    "SELECT f.id, CASE WHEN f.amount > 100 THEN 'big' WHEN f.amount IS NULL THEN 'none' ELSE 'small'"
    " END AS size, COALESCE(f.note, '') || '!' AS note, DATE_TRUNC('month', f.at) AS month,"
    " f.amount * e.usd_rate AS usd_amount"
    " FROM sale AS f JOIN shop AS s ON s.id = f.shop_id JOIN region AS r ON r.id = s.region_id"
    " JOIN exchange_rate AS e ON e.currency = r.currency AND e.day = CAST(f.at AS DATE)",
    "SELECT s.id, s.name FROM shop AS s WHERE s.id IN (SELECT shop_id FROM sale WHERE amount BETWEEN 1 AND 50)"
    " AND EXISTS (SELECT 1 FROM inventory AS i WHERE i.shop_id = s.id AND i.on_hand > 0)"
    " AND s.name LIKE 'north%'",
    "SELECT c.year, c.quarter, p.category_id, SUM(f.amount) AS rev, SUM(f.qty * p.cost) AS cogs"
    " FROM sale AS f JOIN calendar AS c ON c.day = CAST(f.at AS DATE)"
    " JOIN product AS p ON p.id = f.product_id JOIN category AS cat ON cat.id = p.category_id"
    " WHERE f.discount < 0.25 GROUP BY ROLLUP(c.year, c.quarter, p.category_id)",
    "SELECT f.shop_id, EXTRACT(YEAR FROM f.at) AS y, AVG(f.amount) AS a, MAX(f.at) - INTERVAL '7' DAY AS cutoff"
    " FROM sale AS f GROUP BY 1, 2"
    " UNION ALL SELECT s.id, 0, 0, s.opened FROM shop AS s WHERE s.tier >= 2",
    "SELECT cat.title, SUM(f.amount) AS rev FROM sale AS f JOIN product AS p ON p.id = f.product_id"
    " JOIN category AS cat ON cat.id = p.category_id"
    " WHERE f.amount > (SELECT AVG(s2.amount) FROM sale AS s2 WHERE s2.product_id = f.product_id)"
    " GROUP BY cat.title HAVING SUM(f.amount) > 500 ORDER BY rev DESC LIMIT 20",
    "SELECT cm.channel, SUM(f.amount * at.weight) AS attributed_rev"
    " FROM attribution AS at JOIN campaign AS cm ON cm.id = at.campaign_id"
    " JOIN sale AS f ON f.id = at.sale_id"
    " WHERE cm.starts_on >= DATE '2024-01-01' AND cm.budget > 1000"
    " GROUP BY cm.channel",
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
WRITE_DIALECTS = ["duckdb", "databricks", "spark", "snowflake", "bigquery", "postgres", "tsql"]


def main() -> None:
    for _ in range(15):
        for read in DIALECTS:
            for sql in QUERIES + OTHER:
                try:
                    written = ferrosql.transpile(sql, write=read)[0]
                    ferrosql.tokenize(written, read=read)
                    tree = ferrosql.parse_one(written, read=read)
                    for write in WRITE_DIALECTS:
                        if read in ("duckdb", "databricks", "") or write == "duckdb":
                            tree.sql(write)
                    ferrosql.transpile(written, read=read, write="duckdb")
                    if read == "duckdb":
                        ferrosql.transpile(written, read="duckdb", write="databricks")
                except ferrosql.SqlglotError:
                    pass
        for sql in QUERIES:
            tree = ferrosql.parse_one(sql, read="duckdb")
            optimize(tree, schema=SCHEMA, dialect="duckdb").sql("duckdb")
            optimize(sql, schema=SCHEMA, dialect="duckdb").sql("databricks")
            cols = [name for name in tree.named_selects if name != "*"][:1]
            for col in cols:
                lineage(col, sql, schema=SCHEMA, dialect="duckdb")
                lineage(col, tree, schema=SCHEMA, dialect="duckdb")


if __name__ == "__main__":
    main()
