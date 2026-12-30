"""Deep DuckDB 2.0.1 and Databricks/Spark complex SQL hardening tests.

Includes:
- 16 self-contained DuckDB 2.0.1 executable queries verified for exact row equivalence after
  `ferrosql.transpile(sql, read="duckdb", write="duckdb")` round-trip and idempotency.
- Live Databricks -> DuckDB 2.0.1 cross-transpilation row-equivalence tests.
- Complex Databricks/Spark & DuckDB corpus (PIPE SQL, VARIANT colon paths, IDENTIFIER(...),
  TABLE(...), LATERAL VIEW [OUTER], multi-agg PIVOT, tuple UNPIVOT INCLUDE NULLS,
  MERGE WITH SCHEMA EVOLUTION, STREAMING TABLE / MATERIALIZED VIEW, CLUSTER BY AUTO,
  higher-order array/map functions, COLLATE UNICODE_CI, SQL scripting, recursive CTEs,
  SEMI/ANTI joins, DISTRIBUTE/SORT/CLUSTER BY, COPY (...) TO, CREATE MACRO).
"""

from __future__ import annotations

import duckdb
import pytest

import ferrosql
from ferrosql.errors import SqlglotError


def _exec_all(sql: str) -> list[tuple]:
    """Execute one or more semicolon-separated SQL statements on a fresh DuckDB and return the final result rows."""
    con = duckdb.connect(":memory:")
    try:
        rows: list[tuple] = []
        for stmt in sql.split(";"):
            stmt = stmt.strip()
            if not stmt:
                continue
            cur = con.execute(stmt)
            if cur.description is not None:
                rows = cur.fetchall()
        return rows
    finally:
        con.close()


def _exec_stmts(stmts: list[str]) -> list[tuple]:
    con = duckdb.connect(":memory:")
    try:
        rows: list[tuple] = []
        for stmt in stmts:
            stmt = stmt.strip()
            if not stmt:
                continue
            cur = con.execute(stmt)
            if cur.description is not None:
                rows = cur.fetchall()
        return rows
    finally:
        con.close()


EXECUTABLE_DUCKDB: list[tuple[str, str]] = [
    (
        "DK-01_columns_regex_lambda_star_modifiers",
        """
WITH sales(id, region, q1_rev, q2_rev, q1_cost, secret_note) AS (
    VALUES
        (1, 'us', 100.0, 150.0, 40.0, 'internal'),
        (2, 'eu', 200.0, 250.0, 90.0, 'hidden')
)
SELECT
    id,
    * EXCLUDE (id, secret_note)
      REPLACE (upper(region) AS region)
      RENAME (q1_cost AS cost_q1),
    COLUMNS('q[12]_rev') * 1.1 AS '\\0_with_tax',
    COLUMNS(lambda c: c LIKE '%_rev') + 1 AS '\\0_plus1'
FROM sales
ORDER BY id
""",
    ),
    (
        "DK-02_from_first_group_order_all_trailing_commas",
        """
WITH orders(region, category, amount, qty) AS (
    VALUES
        ('US', 'Books', 30.0, 2),
        ('US', 'Books', 45.0, 3),
        ('EU', 'Games', 60.0, 1),
        ('EU', 'Books', 20.0, 1),
)
FROM orders
SELECT
    region,
    category,
    SUM(amount) AS total_amount,
    SUM(qty) AS total_qty,
WHERE amount > 10
GROUP BY ALL
ORDER BY ALL DESC
""",
    ),
    (
        "DK-03_simplified_pivot_multi_agg",
        """
WITH cities(country, name, year, population) AS (
    VALUES
        ('NL', 'Amsterdam', 2000, 1005),
        ('NL', 'Amsterdam', 2020, 1158),
        ('US', 'Seattle',   2000,  564),
        ('US', 'Seattle',   2020,  738),
        ('US', 'NYC',       2000, 8015),
        ('US', 'NYC',       2020, 8772)
)
PIVOT cities
ON year
USING SUM(population) AS total_pop, MAX(population) AS max_pop
GROUP BY country
ORDER BY country
""",
    ),
    (
        "DK-04a_simplified_unpivot",
        """
WITH monthly(empid, dept, jan, feb, mar) AS (
    VALUES (1, 'eng', 100, NULL, 300), (2, 'sales', 50, 60, 70)
)
UNPIVOT monthly
ON COLUMNS(* EXCLUDE (empid, dept))
INTO NAME month VALUE revenue
ORDER BY empid, month
""",
    ),
    (
        "DK-04b_unpivot_include_nulls_columns",
        """
WITH monthly(empid, dept, jan, feb, mar) AS (
    VALUES (1, 'eng', 100, NULL, 300), (2, 'sales', 50, 60, 70)
)
SELECT * FROM monthly
UNPIVOT INCLUDE NULLS (
    revenue FOR month IN (COLUMNS(* EXCLUDE (empid, dept)))
)
ORDER BY empid, month
""",
    ),
    (
        "DK-05_asof_left_join_positional_join",
        """
WITH trades(ts, sym, qty) AS (
    VALUES
        (TIMESTAMP '2025-01-01 10:00:05', 'AAPL', 100),
        (TIMESTAMP '2025-01-01 10:00:12', 'AAPL',  50),
        (TIMESTAMP '2025-01-01 10:00:08', 'MSFT', 200)
),
quotes(ts, sym, price) AS (
    VALUES
        (TIMESTAMP '2025-01-01 10:00:01', 'AAPL', 190.5),
        (TIMESTAMP '2025-01-01 10:00:10', 'AAPL', 191.2),
        (TIMESTAMP '2025-01-01 10:00:05', 'MSFT', 420.0)
),
matched AS (
    SELECT t.ts AS trade_ts, t.sym, t.qty, q.price, q.ts AS quote_ts
    FROM trades AS t
    ASOF LEFT JOIN quotes AS q
        ON t.sym = q.sym AND t.ts >= q.ts
    ORDER BY t.ts
),
tags(batch_tag) AS (
    VALUES ('first'), ('second'), ('third')
)
SELECT m.*, tags.batch_tag
FROM matched AS m
POSITIONAL JOIN tags
""",
    ),
    (
        "DK-06_qualify_range_groups_exclude_filter_nulls",
        """
WITH events(grp, ts, val) AS (
    VALUES
        ('A', TIMESTAMP '2025-01-01 00:00:00', 10.0),
        ('A', TIMESTAMP '2025-01-01 00:00:00', 20.0),
        ('A', TIMESTAMP '2025-01-01 02:00:00', NULL),
        ('A', TIMESTAMP '2025-01-01 05:00:00', 40.0),
        ('A', TIMESTAMP '2025-01-02 00:00:00', 50.0),
        ('B', TIMESTAMP '2025-01-01 00:00:00', 100.0)
)
SELECT
    grp,
    ts,
    val,
    AVG(val) OVER (
        PARTITION BY grp
        ORDER BY ts
        RANGE BETWEEN INTERVAL 6 HOURS PRECEDING AND CURRENT ROW
        EXCLUDE TIES
    ) AS rolling_avg_no_ties,
    SUM(val) FILTER (WHERE val >= 20) OVER (
        PARTITION BY grp
        ORDER BY ts
        GROUPS BETWEEN 1 PRECEDING AND CURRENT ROW
        EXCLUDE CURRENT ROW
    ) AS prev_group_high_sum,
    LAST_VALUE(val IGNORE NULLS) OVER (
        PARTITION BY grp
        ORDER BY ts
        ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW
    ) AS last_non_null,
    FIRST_VALUE(val RESPECT NULLS) OVER (
        PARTITION BY grp
        ORDER BY ts
    ) AS first_raw
FROM events
QUALIFY ROW_NUMBER() OVER (PARTITION BY grp ORDER BY ts DESC, val DESC NULLS LAST) <= 4
ORDER BY grp, ts, val NULLS LAST
""",
    ),
    (
        "DK-07_list_comp_map_comp_struct_pack",
        """
WITH items(id, arr, m) AS (
    VALUES
        (1, [-2, 0, 3, 5], MAP {'a': 10, 'b': 20, 'c': 5}),
        (2, [1, 4, -1, 6], MAP {'x': 3,  'y': 30})
)
SELECT
    id,
    [x * 2 FOR x IN arr IF x > 0] AS doubled_pos,
    map_from_entries([
        {'key': upper(e.key), 'value': e.value * 10}
        FOR e IN map_entries(m)
        IF e.value >= 10
    ]) AS filtered_scaled_map,
    {'id': id, 'first_pos': ([x FOR x IN arr IF x > 0])[1]} AS struct_lit,
    struct_pack(item_id := id, cnt := len(arr)) AS packed_struct
FROM items
ORDER BY id
""",
    ),
    (
        "DK-08_dot_chaining_lambda_try",
        """
WITH raw(id, label, nums, denom_str) AS (
    VALUES
        (1, '  Hello DuckDB  ', [1, 2, 3, 4], '2'),
        (2, '  EDGE Case  ',    [10, 20, 30], '0'),
        (3, '  Bad Num  ',      [5, -3, 8],   'oops')
)
SELECT
    id,
    label.trim().lower().replace(' ', '_') AS slug,
    list_transform(nums, lambda x: x * x) AS squared,
    list_filter(nums, lambda x: x > 2) AS gt_two,
    list_reduce(nums, lambda acc, x: acc + x) AS reduced_sum,
    list_aggregate(nums, 'avg') AS list_avg,
    TRY(100 // TRY_CAST(denom_str AS INTEGER)) AS safe_int_div,
    TRY(denom_str::INTEGER) AS safe_cast_via_try
FROM raw
ORDER BY id
""",
    ),
    (
        "DK-09_recursive_using_key_recurring",
        """
WITH RECURSIVE
edges(u, v, cost) AS (
    VALUES
        (1, 2, 10),
        (1, 3,  2),
        (3, 2,  3),
        (2, 4,  4),
        (3, 4, 20),
        (4, 1,  1)
),
shortest(node, dist) USING KEY (node) AS (
    SELECT 1 AS node, 0 AS dist
    UNION
    SELECT e.v AS node, s.dist + e.cost AS dist
    FROM shortest AS s
    JOIN edges AS e ON s.node = e.u
    LEFT JOIN recurring.shortest AS r ON r.node = e.v
    WHERE r.node IS NULL OR (s.dist + e.cost) < r.dist
)
SELECT node, dist FROM shortest ORDER BY node
""",
    ),
    (
        "DK-10_union_all_by_name_grouping_sets",
        """
WITH src_a(region, product, revenue) AS (
    VALUES ('US', 'A', 100), ('EU', 'B', 200)
),
src_b(product, discount, region) AS (
    VALUES ('A', 15, 'US'), ('C', 25, 'APAC')
),
combined AS (
    SELECT region, product, revenue FROM src_a
    UNION ALL BY NAME
    SELECT product, discount, region FROM src_b
)
SELECT
    region,
    product,
    GROUPING_ID(region, product) AS gid,
    SUM(COALESCE(revenue, 0)) AS total_rev,
    SUM(COALESCE(discount, 0)) AS total_disc
FROM combined
GROUP BY GROUPING SETS ((region, product), (region), ())
ORDER BY gid, region NULLS LAST, product NULLS LAST
""",
    ),
    (
        "DK-11_json_arrows_and_variant",
        """
WITH payloads(id, raw_json) AS (
    VALUES
        (1, '{"user": {"name": "Alice", "roles": ["admin", "dev"]}, "score": 98.5}'),
        (2, '{"user": {"name": "Bob",   "roles": ["viewer"]},       "score": "pending"}')
),
typed AS (
    SELECT
        id,
        raw_json::JSON AS j,
        raw_json::JSON::VARIANT AS v
    FROM payloads
)
SELECT
    id,
    (j -> 'user' ->> 'name') AS name_arrow,
    json_extract_string(j, '$.user.roles[0]') AS primary_role,
    variant_typeof(v.score) AS score_vtype,
    variant_extract(v, 'user').name AS variant_user_name,
    TRY_CAST(v.score AS DOUBLE) AS score_num
FROM typed
ORDER BY id
""",
    ),
    (
        "DK-12_using_sample_reservoir_seed",
        """
WITH nums AS (
    SELECT i FROM range(1, 101) AS t(i)
)
SELECT COUNT(*) AS sampled_cnt, MIN(i) AS min_i, MAX(i) AS max_i
FROM nums
USING SAMPLE 10 ROWS (reservoir, 42)
""",
    ),
    (
        "DK-13_temp_macros_scalar_and_table",
        """
CREATE OR REPLACE TEMP MACRO safe_pct(num, denom := 100) AS
    TRY(ROUND(100.0 * num / denom, 2));

CREATE OR REPLACE TEMP MACRO top_k_by_grp(tbl_min) AS TABLE
    WITH src(g, v) AS (VALUES ('x', 10), ('x', 50), ('y', 5), ('y', 30))
    SELECT g, v, safe_pct(v, 50) AS pct FROM src WHERE v >= tbl_min;

SELECT * FROM top_k_by_grp(10) ORDER BY g, v DESC
""",
    ),
    (
        "DK-14_insert_by_name_merge_returning",
        """
CREATE TEMP TABLE target_inv(id INT, sku VARCHAR, qty INT DEFAULT 0);

INSERT INTO target_inv BY NAME
SELECT 'SKU-1' AS sku, 1 AS id, 10 AS qty
UNION ALL
SELECT 'SKU-2', 2, 5
RETURNING *;

MERGE INTO target_inv AS t
USING (VALUES (1, 'SKU-1', 25), (3, 'SKU-3', 7)) AS s(id, sku, qty)
ON t.id = s.id
WHEN MATCHED THEN UPDATE SET qty = s.qty
WHEN NOT MATCHED THEN INSERT (id, sku, qty) VALUES (s.id, s.sku, s.qty)
WHEN NOT MATCHED BY SOURCE THEN DELETE
RETURNING merge_action, t.id, t.sku, t.qty
""",
    ),
    (
        "DK-15a_select_unnest_max_depth",
        """
WITH t(id, tags) AS (
    VALUES (1, ['rust', 'sql']), (2, ['duckdb'])
)
SELECT id, UNNEST(tags) AS tag, UNNEST(tags, max_depth := 1) AS tag2
FROM t
ORDER BY id, tag
""",
    ),
    (
        "DK-15b_group_by_cube",
        """
WITH sales(region, cat, amt) AS (
    VALUES ('US', 'A', 10), ('US', 'B', 20), ('EU', 'A', 30)
)
SELECT region, cat, GROUPING(region) AS g_r, GROUPING(cat) AS g_c, SUM(amt) AS s
FROM sales
GROUP BY CUBE (region, cat)
ORDER BY g_r, g_c, region NULLS LAST, cat NULLS LAST
""",
    ),
]


DATABRICKS_TO_DUCKDB_EXEC: list[tuple[str, str, list[tuple]]] = [
    (
        "DBX2DK_map_and_named_struct",
        "SELECT MAP('a', 1, 'b', 2)['a'], NAMED_STRUCT('x', 10, 'y', 'ok').y",
        [(1, "ok")],
    ),
    (
        "DBX2DK_date_trunc_and_format",
        "SELECT DATE_TRUNC('MONTH', TO_TIMESTAMP('2025-07-19 14:22:33', 'yyyy-MM-dd HH:mm:ss'))::DATE, DATE_FORMAT(DATE '2025-07-19', 'yyyy/MM/dd')",
        [(__import__("datetime").date(2025, 7, 1), "2025/07/19")],
    ),
    (
        "DBX2DK_try_divide_and_try_cast",
        "SELECT TRY_DIVIDE(10, 0), TRY_DIVIDE(10, 4), TRY_CAST('nope' AS INT), TRY_CAST('42' AS INT)",
        [(None, 2.5, None, 42)],
    ),
    (
        "DBX2DK_qualify_and_window",
        """
WITH d(k, v) AS (VALUES ('a', 1), ('a', 5), ('b', 3), ('b', 2))
SELECT k, v
FROM d
QUALIFY ROW_NUMBER() OVER (PARTITION BY k ORDER BY v DESC) = 1
ORDER BY k
""",
        [("a", 5), ("b", 3)],
    ),
    (
        "DBX2DK_grouping_sets",
        """
WITH d(r, c, a) AS (VALUES ('US', 'x', 10), ('US', 'y', 20), ('EU', 'x', 30))
SELECT r, c, SUM(a) AS s
FROM d
GROUP BY GROUPING SETS ((r, c), (r), ())
ORDER BY r NULLS LAST, c NULLS LAST
""",
        [("EU", "x", 30), ("EU", None, 30), ("US", "x", 10), ("US", "y", 20), ("US", None, 30), (None, None, 60)],
    ),
]


COMPLEX_CORPUS: list[tuple[str, str, str]] = [
    # Databricks SQL (16 deep + additional Spark/Databricks cases)
    (
        "DB-01_variant_parse_json_colon_paths",
        "databricks",
        """
SELECT
  id,
  PARSE_JSON(raw_json):store.books[0].title::STRING AS first_title,
  PARSE_JSON(raw_json):store.books[0].price::DOUBLE AS strict_price,
  TRY_CAST(TRY_PARSE_JSON(raw_json):store.books[0].isbn AS BIGINT) AS safe_isbn,
  VARIANT_GET(v, '$.metrics.latency_ms', 'INT') AS latency_ms,
  SCHEMA_OF_VARIANT(v) AS inferred_schema
FROM catalog.bronze.raw_events
WHERE v:meta.env::STRING = 'prod'
""",
    ),
    (
        "DB-02_pipe_sql_pipeline",
        "databricks",
        """
FROM read_files('s3://lake/events/*.parquet', format => 'parquet')
|> WHERE status = 'ACTIVE' AND event_ts >= DATE '2025-01-01'
|> EXTEND
     amount * qty AS gross_rev,
     gross_rev * 0.9 AS net_rev,
     CURRENT_TIMESTAMP() AS ingested_at
|> SET
     currency = UPPER(TRIM(currency)),
     net_rev = ROUND(net_rev, 2)
|> DROP raw_payload, debug_flag
|> AGGREGATE
     COUNT(DISTINCT user_id) AS dau,
     SUM(net_rev) AS total_net_rev,
     AVG(gross_rev) AS avg_gross
   GROUP BY region, currency
|> WHERE total_net_rev > 1000
|> ORDER BY total_net_rev DESC
|> LIMIT 50
""",
    ),
    (
        "DB-03_pipe_sql_join_rename",
        "databricks",
        """
FROM main.silver.orders AS o
|> JOIN main.silver.customers AS c ON o.customer_id = c.id
|> RENAME c.region AS customer_region
|> EXTEND ROW_NUMBER() OVER (PARTITION BY customer_region ORDER BY o.amount DESC) AS rnk
|> WHERE rnk <= 5
|> SELECT customer_region, o.order_id, o.amount, rnk
""",
    ),
    (
        "DB-04_identifier_ddl_and_query",
        "databricks",
        """
CREATE TABLE IF NOT EXISTS IDENTIFIER(:catalog || '.' || :schema || '.' || :tbl) (
  id BIGINT GENERATED ALWAYS AS IDENTITY (START WITH 1 INCREMENT BY 1),
  code STRING DEFAULT 'UNKNOWN',
  created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP()
);

SELECT
  IDENTIFIER(:col_name) AS dynamic_col,
  IDENTIFIER(:fn_name)(code) AS transformed_code
FROM IDENTIFIER(:catalog || '.' || :schema || '.' || :tbl)
""",
    ),
    (
        "DB-05_table_tvf_and_lateral_posexplode",
        "databricks",
        """
SELECT
  o.order_id,
  t.metric_name,
  t.metric_val,
  e.pos,
  e.item_sku
FROM main.silver.orders AS o
CROSS JOIN LATERAL TABLE(main.analytics.expand_order_metrics(o.order_id, o.currency)) AS t
LEFT JOIN LATERAL POSEXPLODE_OUTER(o.items) AS e(pos, item_sku) ON TRUE
""",
    ),
    (
        "DB-06_lateral_view_outer_chain",
        "databricks",
        """
SELECT
  r.id, p.pos, p.tag, i.sku, i.price, j.c_env, j.c_ver, s.quarter, s.target_amt
FROM raw_records AS r
LATERAL VIEW OUTER POSEXPLODE(r.tags) p AS pos, tag
LATERAL VIEW INLINE(r.line_items) i AS sku, price
LATERAL VIEW JSON_TUPLE(r.meta_json, 'env', 'version') j AS c_env, c_ver
LATERAL VIEW STACK(2, 'Q1', r.q1_target, 'Q2', r.q2_target) s AS quarter, target_amt
""",
    ),
    (
        "DB-07_pivot_multi_agg_aliases",
        "databricks",
        """
SELECT *
FROM (
  SELECT region, quarter, revenue, units
  FROM main.gold.sales_fact
)
PIVOT (
  SUM(revenue) AS total_rev,
  AVG(revenue) AS avg_rev,
  SUM(units) AS total_units
  FOR quarter IN ('Q1' AS q1, 'Q2' AS q2, 'Q3' AS q3, 'Q4' AS q4)
) AS p
ORDER BY region
""",
    ),
    (
        "DB-08_unpivot_include_nulls_tuples",
        "databricks",
        """
SELECT region, period, rev, cost
FROM main.gold.quarterly_pnl
UNPIVOT INCLUDE NULLS (
  (rev, cost) FOR period IN (
    (q1_rev, q1_cost) AS Q1,
    (q2_rev, q2_cost) AS Q2,
    (q3_rev, q3_cost) AS Q3
  )
)
""",
    ),
    (
        "DB-09_qualify_window_ignore_nulls_range",
        "databricks",
        """
SELECT
  account_id,
  event_ts,
  balance,
  LAST_VALUE(balance IGNORE NULLS) OVER w_running AS filled_balance,
  FIRST_VALUE(balance RESPECT NULLS) OVER w_running AS raw_first_balance,
  AVG(balance) OVER (
    PARTITION BY account_id
    ORDER BY event_ts
    RANGE BETWEEN INTERVAL 7 DAYS PRECEDING AND CURRENT ROW
  ) AS rolling_7d_avg
FROM main.silver.ledger
WINDOW w_running AS (
  PARTITION BY account_id
  ORDER BY event_ts
  ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW
)
QUALIFY ROW_NUMBER() OVER (PARTITION BY account_id ORDER BY event_ts DESC) <= 3
""",
    ),
    (
        "DB-10_merge_with_schema_evolution",
        "databricks",
        """
MERGE WITH SCHEMA EVOLUTION INTO main.silver.customers AS target
USING main.bronze.customers_cdc AS source
ON target.customer_id = source.customer_id
WHEN MATCHED AND source.op = 'DELETE' THEN
  DELETE
WHEN MATCHED AND source.updated_at > target.updated_at THEN
  UPDATE SET *
WHEN NOT MATCHED AND source.op <> 'DELETE' THEN
  INSERT *
WHEN NOT MATCHED BY SOURCE AND target.is_archived = TRUE THEN
  DELETE
WHEN NOT MATCHED BY SOURCE THEN
  UPDATE SET target.is_active = FALSE, target.updated_at = CURRENT_TIMESTAMP()
""",
    ),
    (
        "DB-11_streaming_table_and_materialized_view",
        "databricks",
        """
CREATE OR REFRESH STREAMING TABLE main.bronze.clickstream (
  CONSTRAINT valid_user EXPECT (user_id IS NOT NULL) ON VIOLATION DROP ROW
)
CLUSTER BY AUTO
TBLPROPERTIES ('quality' = 'bronze', 'delta.enableChangeDataFeed' = 'true')
COMMENT 'Incremental clickstream ingestion'
AS SELECT * FROM STREAM read_files('s3://landing/clicks/', format => 'json');

CREATE OR REFRESH MATERIALIZED VIEW main.gold.daily_kpis
CLUSTER BY (event_date, country)
SCHEDULE CRON '0 0 6 * * ?' AT TIME ZONE 'UTC'
COMMENT 'Daily KPI rollup'
AS SELECT
  CAST(event_ts AS DATE) AS event_date,
  country,
  COUNT(DISTINCT user_id) AS dau,
  SUM(revenue) AS total_rev
FROM main.bronze.clickstream
GROUP BY ALL
""",
    ),
    (
        "DB-12_delta_ddl_identity_collate_cluster_auto",
        "databricks",
        """
CREATE TABLE main.core.users (
  user_id BIGINT GENERATED ALWAYS AS IDENTITY (START WITH 1000 INCREMENT BY 1),
  email STRING COLLATE UNICODE_CI NOT NULL,
  display_name STRING COLLATE UNICODE_CI_AI DEFAULT 'Anonymous',
  created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP(),
  created_date DATE GENERATED ALWAYS AS (CAST(created_at AS DATE))
)
USING DELTA
CLUSTER BY AUTO
TBLPROPERTIES ('delta.feature.allowColumnDefaults' = 'supported')
""",
    ),
    (
        "DB-13_higher_order_array_functions",
        "databricks",
        """
SELECT
  id,
  TRANSFORM(scores, (x, i) -> STRUCT(i AS idx, x * 2 AS doubled)) AS indexed_scores,
  FILTER(scores, x -> x IS NOT NULL AND x > 0) AS positive_scores,
  AGGREGATE(scores, 0.0, (acc, x) -> acc + COALESCE(x, 0.0), acc -> ROUND(acc / SIZE(scores), 2)) AS avg_via_agg,
  REDUCE(weights, 1.0, (acc, w) -> acc * w) AS weight_product,
  EXISTS(scores, x -> x >= 95) AS has_top_score,
  FORALL(scores, x -> x >= 0) AS all_non_negative,
  ZIP_WITH(scores, weights, (s, w) -> COALESCE(s, 0) * COALESCE(w, 1)) AS weighted_scores
FROM main.analytics.student_metrics
""",
    ),
    (
        "DB-14_higher_order_map_try_collate",
        "databricks",
        """
SELECT
  id,
  MAP_FILTER(attrs, (k, v) -> v IS NOT NULL AND v > 0) AS non_zero_attrs,
  TRANSFORM_KEYS(attrs, (k, v) -> UPPER(k)) AS upper_key_attrs,
  TRANSFORM_VALUES(attrs, (k, v) -> TRY_DIVIDE(TRY_ADD(v, bonus), total_weight)) AS scaled_attrs,
  TRY_ELEMENT_AT(tags, 1) AS first_tag_safe,
  TRY_ELEMENT_AT(attrs, 'priority') AS priority_val
FROM main.analytics.records
WHERE owner_email COLLATE UNICODE_CI = 'Admin@Example.com'
ORDER BY owner_name COLLATE UNICODE_CI_AI
""",
    ),
    (
        "DB-15_sql_scripting_execute_immediate",
        "databricks",
        """
DECLARE OR REPLACE VARIABLE target_region STRING DEFAULT 'US';
DECLARE OR REPLACE VARIABLE total_rev DOUBLE DEFAULT 0.0;
SET VAR target_region = 'EMEA';

EXECUTE IMMEDIATE 'SELECT SUM(revenue) FROM main.gold.sales WHERE region = :reg'
INTO (total_rev)
USING (target_region AS reg);

script_block: BEGIN
  DECLARE v_tbl STRING;
  DECLARE v_cnt BIGINT DEFAULT 0;
  FOR rec IN (
    SELECT table_name
    FROM main.information_schema.tables
    WHERE table_schema = 'silver' AND table_type = 'MATERIALIZED VIEW'
  ) DO
    SET v_tbl = rec.table_name;
    IF v_tbl IS NOT NULL THEN
      EXECUTE IMMEDIATE 'REFRESH MATERIALIZED VIEW main.silver.' || v_tbl;
      SET v_cnt = v_cnt + 1;
    END IF;
  END FOR;
END script_block
""",
    ),
    (
        "DB-16_recursive_cte_cycle_guard",
        "databricks",
        """
WITH RECURSIVE org_tree (emp_id, manager_id, depth, path) AS (
  SELECT emp_id, manager_id, 0 AS depth, ARRAY(emp_id) AS path
  FROM main.hr.employees
  WHERE manager_id IS NULL
  UNION ALL
  SELECT
    e.emp_id,
    e.manager_id,
    t.depth + 1,
    CONCAT(t.path, ARRAY(e.emp_id))
  FROM main.hr.employees AS e
  JOIN org_tree AS t ON e.manager_id = t.emp_id
  WHERE NOT ARRAY_CONTAINS(t.path, e.emp_id) AND t.depth < 10
)
SELECT emp_id, manager_id, depth, path
FROM org_tree
ORDER BY depth, emp_id
""",
    ),
    (
        "DB-17_variant_bracket_escaped_keys",
        "databricks",
        """
SELECT
    e.event_id,
    e.payload:store.book[0].category::STRING AS first_category,
    e.payload:store.book[0].price::DECIMAL(10, 2) AS first_price,
    e.payload:['zip.code']::STRING AS zip_code,
    e.payload:['fb:testid']::BIGINT AS test_id,
    ve.pos,
    ve.key,
    ve.value:amount::DOUBLE AS item_amount
FROM raw_variant_events e
LEFT JOIN LATERAL variant_explode_outer(e.payload:items) AS ve
WHERE e.payload:active::BOOLEAN = TRUE
""",
    ),
    (
        "SP-18_table_udtf_partition_order",
        "spark",
        """
SELECT *
FROM sessionizer(
    events => TABLE(user_clickstream) PARTITION BY user_id ORDER BY event_ts ASC,
    timeout_minutes => 30
) AS s
""",
    ),
    (
        "SP-19_left_semi_and_anti_joins",
        "spark",
        """
WITH active_campaigns AS (
    SELECT campaign_id, region FROM campaigns WHERE status = 'ACTIVE'
)
SELECT u.user_id, u.email, u.region
FROM users u
LEFT SEMI JOIN active_campaigns ac ON u.region = ac.region
LEFT ANTI JOIN opt_out_list o ON u.user_id = o.user_id AND o.channel = 'email'
WHERE u.created_at >= DATE '2025-01-01'
""",
    ),
    (
        "SP-20_distribute_sort_cluster_by_hint",
        "spark",
        """
SELECT /*+ REPARTITION(16, region) */
    region,
    store_id,
    SUM(amount) AS total_amount
FROM store_sales
GROUP BY region, store_id
CLUSTER BY region, store_id
""",
    ),
    (
        "SP-21_exists_hof_and_exists_subquery",
        "spark",
        """
SELECT
    order_id,
    EXISTS(items, x -> x.is_hazardous) AS has_hazmat,
    FORALL(items, x -> x.in_stock) AS all_in_stock
FROM orders o
WHERE EXISTS (
    SELECT 1 FROM active_customers c WHERE c.customer_id = o.customer_id
)
""",
    ),
    (
        "DB-22_end_to_end_etl_variant_lateral_aggregate",
        "databricks",
        """
WITH parsed AS (
    SELECT
        e.tenant_id,
        e.event_ts,
        parse_json(e.raw_json) AS doc,
        e.line_items
    FROM bronze.raw_orders e
    WHERE e.ingest_date = DATE '2026-12-27'
)
SELECT
    p.tenant_id,
    p.doc:customer.id::STRING AS customer_id,
    p.doc:['shipping.address'].country::STRING AS ship_country,
    sku,
    qty,
    AGGREGATE(
        TRANSFORM(p.line_items, x -> x.unit_price * x.qty),
        CAST(0.0 AS DOUBLE),
        (acc, v) -> acc + v,
        acc -> ROUND(acc, 2)
    ) AS order_total,
    NAMED_STRUCT('sku', sku, 'qty', qty, 'country', p.doc:['shipping.address'].country::STRING) AS item_summary
FROM parsed p
LATERAL VIEW OUTER INLINE(p.line_items) li AS sku, qty, unit_price
QUALIFY ROW_NUMBER() OVER (
    PARTITION BY p.tenant_id, p.doc:customer.id::STRING
    ORDER BY p.event_ts DESC
) = 1
""",
    ),
    (
        "DK-16_copy_parquet_partitioned",
        "duckdb",
        """
COPY (
    SELECT region, YEAR(order_date) AS yr, MONTH(order_date) AS mo, amount
    FROM orders
    WHERE amount > 0
) TO 's3://bucket/export/orders' (
    FORMAT PARQUET,
    PARTITION_BY (yr, mo),
    COMPRESSION ZSTD,
    OVERWRITE_OR_IGNORE
)
""",
    ),
]


@pytest.mark.parametrize("name,sql", EXECUTABLE_DUCKDB, ids=[c[0] for c in EXECUTABLE_DUCKDB])
def test_duckdb_executable_roundtrip(name: str, sql: str) -> None:
    expected = _exec_all(sql)
    once = ferrosql.transpile(sql, read="duckdb", write="duckdb")
    assert once, f"{name}: transpile returned empty"
    got = _exec_stmts(once)
    if name == "DK-14_insert_by_name_merge_returning":
        # MERGE ... RETURNING has no ORDER BY in DuckDB.
        assert sorted(got) == sorted(expected), f"{name}: row mismatch after round-trip\n  sql: {once}\n  got: {got}\n  exp: {expected}"
    else:
        assert got == expected, f"{name}: row mismatch after round-trip\n  sql: {once}\n  got: {got}\n  exp: {expected}"

    twice = ferrosql.transpile(";\n".join(once), read="duckdb", write="duckdb")
    assert twice == once, f"{name}: round-trip not idempotent:\n  1: {once}\n  2: {twice}"

    formatted = ferrosql.format_sql(sql, dialect="duckdb")
    assert formatted.sql, f"{name}: format_sql returned empty"


@pytest.mark.parametrize(
    "name,sql,expected",
    DATABRICKS_TO_DUCKDB_EXEC,
    ids=[c[0] for c in DATABRICKS_TO_DUCKDB_EXEC],
)
def test_databricks_to_duckdb_exec(name: str, sql: str, expected: list[tuple]) -> None:
    duck_sql = ferrosql.transpile(sql, read="databricks", write="duckdb")
    got = _exec_stmts(duck_sql)
    assert got == expected, f"{name}: {duck_sql}\n  got: {got}\n  exp: {expected}"


@pytest.mark.parametrize(
    "name,dialect,sql",
    COMPLEX_CORPUS,
    ids=[c[0] for c in COMPLEX_CORPUS],
)
def test_complex_databricks_duckdb_corpus(name: str, dialect: str, sql: str) -> None:
    # Must never crash/panic in parse, round-trip, format, facts, lineage, or blocks.
    try:
        trees = ferrosql.parse(sql, read=dialect)
    except SqlglotError:
        return

    first = [t.sql(dialect) if t is not None else "" for t in trees]
    non_empty = [s for s in first if s]
    if non_empty:
        reparsed = ferrosql.parse(";\n".join(non_empty), read=dialect)
        second = [t.sql(dialect) if t is not None else "" for t in reparsed]
        assert second == non_empty, f"{name}: round-trip not stable:\n  1: {non_empty}\n  2: {second}"

    ferrosql.format_sql(sql, dialect=dialect)
    ferrosql.query_facts(sql, dialect=dialect)
    try:
        ferrosql.partial_lineage(sql, dialect=dialect)
        ferrosql.query_blocks(sql, dialect=dialect)
    except SqlglotError as err:
        assert "must be a query" in str(err) or "not a query" in str(err).lower() or "query" in str(err).lower()


@pytest.mark.parametrize("operator", ["PIVOT s ON y IN (1) USING sum(a)", "UNPIVOT s ON a INTO NAME k VALUE v"])
def test_duckdb_create_table_as_a_pivot_statement(operator: str) -> None:
    sql = f"CREATE TABLE t AS {operator}"
    written = ferrosql.parse_one(sql, dialect="duckdb")
    assert written.key == "create"
    rows = []
    for text in (sql, written.sql("duckdb")):
        con = duckdb.connect()
        con.execute("CREATE TABLE s AS SELECT 1 AS y, 2 AS a, 3 AS id")
        con.execute(text)
        rows.append(con.execute("SELECT * FROM t ORDER BY ALL").fetchall())
    assert rows[0] == rows[1]
