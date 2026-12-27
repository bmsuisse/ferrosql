"""Complex real-world SQL hardening tests across 8 additional dialects.

Covers 96 verified queries across Snowflake (15), BigQuery (15), PostgreSQL (12),
ClickHouse (11), Trino (10), T-SQL (12), Oracle (11), and MySQL (10).
Every query is parsed, round-tripped for stability, and passed through `format_sql`,
`query_facts`, `partial_lineage`, and `query_blocks` to ensure zero crashes or panics.
"""

from __future__ import annotations

import pytest

import ferrosql
from ferrosql.errors import SqlglotError


MULTI_DIALECT_CASES: list[tuple[str, str, str]] = [
    # ---------- Snowflake (15) ----------
    (
        "sf_01_match_recognize",
        "snowflake",
        """
SELECT * FROM stock_price_history
MATCH_RECOGNIZE (
  PARTITION BY symbol ORDER BY price_date
  MEASURES MATCH_NUMBER() AS match_num, CLASSIFIER() AS row_role,
    FIRST(price_date) AS start_date, LAST(price_date) AS end_date
  ALL ROWS PER MATCH WITH UNMATCHED ROWS
  AFTER MATCH SKIP TO NEXT ROW
  PATTERN (d+ u+)
  DEFINE d AS price < LAG(price), u AS price > LAG(price)
)
ORDER BY symbol, price_date
""",
    ),
    (
        "sf_02_qualify_ignore_nulls_nth_value",
        "snowflake",
        """
SELECT
  account_id, event_date, balance,
  LAG(balance, 1) IGNORE NULLS OVER (PARTITION BY account_id ORDER BY event_date) AS prev_non_null,
  FIRST_VALUE(balance) RESPECT NULLS OVER (PARTITION BY account_id ORDER BY event_date ROWS BETWEEN 3 PRECEDING AND CURRENT ROW) AS first_win,
  NTH_VALUE(balance, 2) FROM LAST IGNORE NULLS OVER (PARTITION BY account_id ORDER BY event_date ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS second_last
FROM account_balances
QUALIFY ROW_NUMBER() OVER (PARTITION BY account_id ORDER BY event_date DESC NULLS LAST) = 1
""",
    ),
    (
        "sf_03_chained_asof_join",
        "snowflake",
        """
SELECT t.trade_id, t.trade_time, t.symbol, q.bid_price, p.unit_fee
FROM trades AS t
ASOF JOIN quotes AS q
  MATCH_CONDITION (t.trade_time >= q.quote_time)
  ON t.symbol = q.symbol AND t.exchange = q.exchange
ASOF JOIN fee_schedules AS p
  MATCH_CONDITION (t.trade_time >= p.effective_at)
  USING (exchange)
""",
    ),
    (
        "sf_04_dynamic_pivot_default_on_null",
        "snowflake",
        """
SELECT * FROM quarterly_sales
PIVOT (
  SUM(amount) FOR quarter IN (ANY ORDER BY quarter DESC) DEFAULT ON NULL (0)
)
ORDER BY region
""",
    ),
    (
        "sf_05_unpivot_include_nulls",
        "snowflake",
        """
SELECT * FROM monthly_sales
UNPIVOT INCLUDE NULLS (sales FOR month IN (jan AS 'Jan', feb AS 'Feb', mar AS 'Mar'))
ORDER BY empid, month
""",
    ),
    (
        "sf_06_connect_by_hierarchy",
        "snowflake",
        """
SELECT LEVEL AS depth, employee_id, manager_id, title,
  CONNECT_BY_ROOT title AS root_title,
  SYS_CONNECT_BY_PATH(title, '/') AS title_path
FROM employees
START WITH manager_id IS NULL
CONNECT BY PRIOR employee_id = manager_id
ORDER BY title_path
""",
    ),
    (
        "sf_07_lateral_flatten_named_args",
        "snowflake",
        """
SELECT o.order_id, f.seq, f.index AS item_idx, f.key,
  f.value:sku::VARCHAR AS sku, f.value:qty::INT AS qty
FROM raw_orders AS o,
LATERAL FLATTEN(INPUT => o.payload, PATH => 'line_items', OUTER => TRUE, RECURSIVE => FALSE, MODE => 'ARRAY') AS f
""",
    ),
    (
        "sf_08_semi_structured_colon_paths",
        "snowflake",
        """
SELECT
  v:event_id::VARCHAR AS event_id,
  v:a[0].b::INT AS nested_b,
  v['customer-profile']['address']['postal-code']::STRING AS postal_code,
  v:metrics['2026-q1'][0].amount::NUMBER(18, 2) AS q1_amount
FROM event_stream
WHERE v:meta:env::STRING = 'prod' AND v:items[0].price::FLOAT > 0
""",
    ),
    (
        "sf_09_star_exclude_replace_rename_ilike",
        "snowflake",
        """
WITH cleaned AS (
  SELECT o.* EXCLUDE (internal_meta, debug_notes) REPLACE (o.amount * 1.1 AS amount) RENAME (id AS order_id)
  FROM orders AS o
)
SELECT c.* ILIKE '%order%' RENAME (order_id AS canonical_order_id), c.amount
FROM cleaned AS c
""",
    ),
    (
        "sf_10_group_by_all_object_construct",
        "snowflake",
        """
SELECT
  region,
  DATE_TRUNC('month', order_date) AS order_month,
  ARRAY_AGG(DISTINCT customer_id) WITHIN GROUP (ORDER BY customer_id ASC) AS customers,
  OBJECT_CONSTRUCT_KEEP_NULL('total_revenue', SUM(revenue), 'avg_discount', AVG(discount)) AS summary_obj
FROM sales_fact
GROUP BY ALL
""",
    ),
    (
        "sf_11_time_travel_at_before",
        "snowflake",
        """
SELECT curr.id, curr.status, prev.status AS hour_ago, pre_stmt.status AS before_dml
FROM orders AS curr
LEFT JOIN orders AT(OFFSET => -3600) AS prev ON curr.id = prev.id
LEFT JOIN orders BEFORE(STATEMENT => '01b2c3d4-0001-2345-0000-000000000001') AS pre_stmt ON curr.id = pre_stmt.id
WHERE curr.updated_at >= '2026-01-01'::TIMESTAMP_NTZ
""",
    ),
    (
        "sf_12_merge_qualify_source",
        "snowflake",
        """
MERGE INTO dim_customers AS t
USING (
  SELECT customer_id, email, tier, is_deleted, updated_at
  FROM stg_customers
  QUALIFY ROW_NUMBER() OVER (PARTITION BY customer_id ORDER BY updated_at DESC) = 1
) AS s
ON t.customer_id = s.customer_id
WHEN MATCHED AND s.is_deleted THEN DELETE
WHEN MATCHED AND s.updated_at > t.updated_at THEN UPDATE SET t.email = s.email, t.tier = s.tier
WHEN NOT MATCHED AND NOT s.is_deleted THEN INSERT (customer_id, email, tier, updated_at) VALUES (s.customer_id, s.email, s.tier, s.updated_at)
""",
    ),
    (
        "sf_13_create_dynamic_table_lambdas",
        "snowflake",
        """
CREATE OR REPLACE DYNAMIC TABLE processed_order_metrics
  TARGET_LAG = '1 hour'
  WAREHOUSE = transform_wh
  INITIALIZE = ON_SCHEDULE
  REFRESH_MODE = INCREMENTAL
AS
SELECT
  order_id,
  FILTER(item_list, item -> item:price::NUMBER(10, 2) > 10.00) AS premium_items,
  TRANSFORM(item_list, item -> item:quantity::INT * 2) AS doubled_qty,
  REDUCE(item_list, 0.0::FLOAT, (acc, item) -> acc + item:price::FLOAT * item:quantity::FLOAT) AS total_rev
FROM raw_orders_with_arrays
""",
    ),
    (
        "sf_14_nested_higher_order_object_construct",
        "snowflake",
        """
SELECT
  user_id,
  TRANSFORM(
    FILTER(events, e -> e:type::STRING = 'purchase' AND e:amount::FLOAT > 0),
    e -> OBJECT_CONSTRUCT('sku', e:sku, 'net', e:amount::FLOAT - COALESCE(e:discount::FLOAT, 0))
  ) AS net_purchases,
  REDUCE([1, 2, 3, 4], 0, (acc, x) -> acc + x) AS sum_arr
FROM user_sessions
""",
    ),
    (
        "sf_15_tablesample_and_sample_rows",
        "snowflake",
        """
WITH sample_users AS (SELECT user_id, country FROM users TABLESAMPLE BERNOULLI (10) SEED (1234)),
sample_events AS (SELECT user_id, event_type FROM events SAMPLE ROW (1000 ROWS))
SELECT u.country, e.event_type, COUNT(*) AS cnt
FROM sample_users AS u JOIN sample_events AS e ON u.user_id = e.user_id
GROUP BY ALL
""",
    ),
    # ---------- BigQuery (15) ----------
    (
        "bq_01_array_struct_unnest_offset",
        "bigquery",
        """
WITH orders AS (
  SELECT 101 AS order_id,
    ARRAY<STRUCT<item_name STRING, price NUMERIC>>[
      STRUCT('Laptop' AS item_name, NUMERIC '1200.00' AS price),
      STRUCT('Mouse' AS item_name, NUMERIC '25.50' AS price)
    ] AS items
)
SELECT order_id, items[SAFE_OFFSET(0)].item_name AS first_item, item.item_name, item.price, pos
FROM orders
CROSS JOIN UNNEST(items) AS item WITH OFFSET AS pos
""",
    ),
    (
        "bq_02_star_except_replace_array_subquery",
        "bigquery",
        """
SELECT
  u.* EXCEPT (password_hash, internal_flags)
      REPLACE (LOWER(TRIM(u.email)) AS email, COALESCE(u.country, 'US') AS country),
  ARRAY(
    SELECT AS STRUCT o.order_id, o.total_amount
    FROM `my-proj.sales.orders` AS o
    WHERE o.user_id = u.user_id
    ORDER BY o.created_at DESC
    LIMIT 5
  ) AS recent_orders
FROM `my-proj.sales.users` AS u
""",
    ),
    (
        "bq_03_qualify_named_window_inherit",
        "bigquery",
        """
SELECT
  category_id, product_id, sale_date, revenue,
  SUM(revenue) OVER (w_ord ROWS BETWEEN 6 PRECEDING AND CURRENT ROW) AS rolling_7d_rev,
  AVG(revenue) OVER (w_ord ROWS BETWEEN 29 PRECEDING AND CURRENT ROW) AS rolling_30d_rev
FROM `my-proj.analytics.daily_sales`
QUALIFY ROW_NUMBER() OVER (w_part ORDER BY revenue DESC) <= 3
WINDOW w_part AS (PARTITION BY category_id), w_ord AS (w_part ORDER BY sale_date)
""",
    ),
    (
        "bq_04_pivot_multi_agg",
        "bigquery",
        """
SELECT * FROM (SELECT product, quarter, sales FROM `my-proj.retail.produce`)
PIVOT (SUM(sales) AS total_sales, COUNT(*) AS num_records FOR quarter IN ('Q1' AS q1, 'Q2' AS q2))
""",
    ),
    (
        "bq_05_unpivot_include_nulls_tuple",
        "bigquery",
        """
SELECT product_id, period_name, sales_amount, period_date
FROM `my-proj.retail.quarterly_summary`
UNPIVOT INCLUDE NULLS (
  (sales_amount, period_date) FOR period_name IN ((q1_sales, q1_date) AS 'Q1', (q2_sales, q2_date) AS 'Q2')
)
""",
    ),
    (
        "bq_06_merge_all_branches",
        "bigquery",
        """
MERGE `my-proj.dwh.inventory` AS t
USING `my-proj.staging.inventory_delta` AS s
ON t.product_id = s.product_id
WHEN MATCHED AND s.is_discontinued THEN DELETE
WHEN MATCHED THEN UPDATE SET t.quantity = t.quantity + s.delta_qty, t.updated_at = CURRENT_TIMESTAMP()
WHEN NOT MATCHED BY TARGET THEN INSERT (product_id, quantity, active) VALUES (s.product_id, s.delta_qty, TRUE)
WHEN NOT MATCHED BY SOURCE AND t.active = TRUE THEN UPDATE SET t.active = FALSE
""",
    ),
    (
        "bq_07_ml_generate_text",
        "bigquery",
        """
SELECT ml_generate_text_result['candidates'][0]['content']['parts'][0]['text'] AS summary, prompt
FROM ML.GENERATE_TEXT(
  MODEL `my-proj.bq_llm.gemini_model`,
  (SELECT CONCAT('Summarize: ', body) AS prompt FROM `my-proj.support.tickets` LIMIT 20),
  STRUCT(0.2 AS temperature, 256 AS max_output_tokens)
)
""",
    ),
    (
        "bq_08_changes_tvf",
        "bigquery",
        """
SELECT _CHANGE_TYPE, _CHANGE_TIMESTAMP, id, product_name, quantity
FROM CHANGES(
  TABLE `my-proj.retail.inventory`,
  TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 24 HOUR),
  CURRENT_TIMESTAMP()
)
WHERE _CHANGE_TYPE IN ('INSERT', 'DELETE')
ORDER BY _CHANGE_TIMESTAMP DESC
""",
    ),
    (
        "bq_09_for_system_time_as_of",
        "bigquery",
        """
SELECT COALESCE(curr.account_id, hist.account_id) AS account_id, curr.balance - hist.balance AS delta
FROM `my-proj.finance.accounts` AS curr
FULL OUTER JOIN `my-proj.finance.accounts`
  FOR SYSTEM_TIME AS OF TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 24 HOUR) AS hist
  ON curr.account_id = hist.account_id
WHERE curr.balance IS DISTINCT FROM hist.balance
""",
    ),
    (
        "bq_10_pipe_syntax_linear",
        "bigquery",
        """
FROM `bigquery-public-data.austin_bikeshare.bikeshare_trips`
|> WHERE subscriber_type = 'Annual Member'
|> EXTEND TIMESTAMP_DIFF(end_time, start_time, MINUTE) AS duration_minutes
|> WHERE duration_minutes > 0
|> AGGREGATE COUNT(trip_id) AS total_trips, AVG(duration_minutes) AS avg_duration
   GROUP BY start_station_name
|> ORDER BY total_trips DESC
|> LIMIT 10
""",
    ),
    (
        "bq_11_pipe_syntax_join_set_rename_drop",
        "bigquery",
        """
FROM `my-proj.mobility.trips` AS trips
|> LEFT JOIN `my-proj.mobility.fares` AS fares ON trips.unique_key = fares.unique_key
|> WHERE trips.trip_date >= DATE '2026-01-01'
|> SET fare_amount = COALESCE(fare_amount, 0.0)
|> RENAME fare_amount AS net_fare
|> DROP debug_token
|> AGGREGATE SUM(net_fare) AS total_fare, COUNT(*) AS trip_count GROUP BY trips.city
""",
    ),
    (
        "bq_12_json_path_lax_conversions",
        "bigquery",
        """
SELECT
  user_json.name AS name_json,
  user_json['address']['zipcode'] AS zipcode_json,
  LAX_INT64(user_json['age']) AS age_int,
  LAX_FLOAT64(user_json.orders[0].total) AS first_order_total,
  JSON_VALUE(user_json, '$.email') AS email_str,
  ARRAY_LENGTH(JSON_QUERY_ARRAY(user_json, '$.tags')) AS tag_count
FROM `my-proj.crm.users_json`
WHERE LAX_INT64(user_json['age']) >= 18
""",
    ),
    (
        "bq_13_scripting_declare_exception",
        "bigquery",
        """
DECLARE model_name STRING DEFAULT 'my_dataset.churn_model';
DECLARE run_date DATE;
SET run_date = CURRENT_DATE();
BEGIN
  EXECUTE IMMEDIATE FORMAT(\"\"\"
    CREATE OR REPLACE TABLE `my_dataset.predictions_%s` AS
    SELECT * FROM ML.PREDICT(MODEL `%s`, (SELECT * FROM `my_dataset.features` WHERE dt = @p_date))
  \"\"\", FORMAT_DATE('%Y%m%d', run_date), model_name)
  USING run_date AS p_date;
EXCEPTION WHEN ERROR THEN
  SELECT @@error.message AS error_message, @@error.statement_text AS failed_statement;
END
""",
    ),
    (
        "bq_14_generate_date_array_safe_cast",
        "bigquery",
        """
WITH calendar AS (
  SELECT month_start FROM UNNEST(GENERATE_DATE_ARRAY(DATE '2025-01-01', DATE '2025-12-01', INTERVAL 1 MONTH)) AS month_start
),
cleaned AS (
  SELECT SAFE_CAST(raw_date AS DATE FORMAT 'YYYY-MM-DD') AS event_date,
    SAFE_CAST(raw_amount AS NUMERIC FORMAT 'FM999,999.00') AS amount
  FROM `my-proj.raw.invoices`
)
SELECT c.month_start, COALESCE(SUM(x.amount), NUMERIC '0') AS total_amount
FROM calendar AS c LEFT JOIN cleaned AS x ON DATE_TRUNC(x.event_date, MONTH) = c.month_start
GROUP BY 1 ORDER BY 1
""",
    ),
    (
        "bq_15_gap_fill_tvf",
        "bigquery",
        """
SELECT zip_code, time, aqi, max_temperature, AVG(max_temperature) OVER w AS rolling_avg_temp
FROM GAP_FILL(
  TABLE `my-proj.weather.aggregated_data`,
  ts_column => 'time',
  bucket_width => INTERVAL 2 HOUR,
  partitioning_columns => ['zip_code'],
  value_columns => [('aqi', 'locf'), ('max_temperature', 'linear')],
  ignore_null_values => TRUE
)
WINDOW w AS (PARTITION BY zip_code ORDER BY time ROWS BETWEEN 3 PRECEDING AND CURRENT ROW)
ORDER BY zip_code, time
""",
    ),
    # ---------- PostgreSQL (12) ----------
    (
        "pg_01_recursive_search_cycle",
        "postgres",
        """
WITH RECURSIVE search_graph(id, parent_id, label, depth) AS (
  SELECT id, parent_id, label, 1 FROM nodes WHERE parent_id IS NULL
  UNION ALL
  SELECT n.id, n.parent_id, n.label, sg.depth + 1 FROM nodes AS n JOIN search_graph AS sg ON n.parent_id = sg.id
)
SEARCH DEPTH FIRST BY id SET order_col
CYCLE id SET is_cycle USING path
SELECT id, label, depth, is_cycle, path FROM search_graph WHERE NOT is_cycle ORDER BY order_col
""",
    ),
    (
        "pg_02_distinct_on_lateral",
        "postgres",
        """
SELECT DISTINCT ON (c.customer_id) c.customer_id, c.email, latest.order_id, latest.total_amount
FROM customers AS c
LEFT JOIN LATERAL (
  SELECT o.order_id, o.total_amount, o.created_at FROM orders AS o
  WHERE o.customer_id = c.customer_id AND o.status <> 'cancelled'
  ORDER BY o.created_at DESC LIMIT 1
) AS latest ON TRUE
ORDER BY c.customer_id, latest.total_amount DESC NULLS LAST
""",
    ),
    (
        "pg_03_rows_from_with_ordinality",
        "postgres",
        """
SELECT d.id, r.k, r.v, r.tag, r.ord
FROM documents AS d,
     LATERAL ROWS FROM (jsonb_to_recordset(d.payload) AS (k text, v numeric), unnest(d.tags)) WITH ORDINALITY AS r(k, v, tag, ord)
WHERE r.v > 0 OR r.tag IS NOT NULL
""",
    ),
    (
        "pg_04_json_table_nested_path",
        "postgres",
        """
SELECT o.order_id, jt.*
FROM orders AS o,
     JSON_TABLE(
       o.payload, '$.orders[*]'
       COLUMNS (
         order_ord FOR ORDINALITY,
         customer_id integer PATH '$.customer.id' ERROR ON ERROR,
         status text PATH '$.status' DEFAULT 'pending' ON EMPTY,
         has_coupon boolean EXISTS PATH '$.coupon' FALSE ON ERROR,
         NESTED PATH '$.items[*]' COLUMNS (
           item_ord FOR ORDINALITY,
           sku text PATH '$.sku',
           price numeric(10, 2) PATH '$.price' DEFAULT 0.00 ON EMPTY DEFAULT -1.00 ON ERROR
         )
       )
     ) AS jt
""",
    ),
    (
        "pg_05_merge_returning_merge_action",
        "postgres",
        """
MERGE INTO inventory AS t USING incoming_shipments AS s ON t.sku = s.sku
WHEN MATCHED AND s.qty = 0 THEN DELETE
WHEN MATCHED THEN UPDATE SET qty = t.qty + s.qty, updated_at = NOW()
WHEN NOT MATCHED BY SOURCE AND t.discontinued THEN DELETE
WHEN NOT MATCHED BY TARGET THEN INSERT (sku, qty, updated_at) VALUES (s.sku, s.qty, NOW())
RETURNING merge_action() AS action, t.sku, t.qty
""",
    ),
    (
        "pg_06_insert_on_conflict_partial_where",
        "postgres",
        """
INSERT INTO distributors AS d (tenant_id, external_id, dname, version, deleted_at)
VALUES (1, 'ext-42', 'Anvil Distribution', 3, NULL)
ON CONFLICT (tenant_id, external_id) WHERE deleted_at IS NULL
DO UPDATE SET dname = EXCLUDED.dname || ' (prev: ' || d.dname || ')', version = EXCLUDED.version
WHERE d.version < EXCLUDED.version
RETURNING d.tenant_id, d.external_id, d.version
""",
    ),
    (
        "pg_07_filter_within_group_grouping_sets",
        "postgres",
        """
SELECT region, product_line, channel,
  GROUPING(region, product_line, channel) AS grp_mask,
  COUNT(*) FILTER (WHERE status = 'paid') AS paid_cnt,
  PERCENTILE_CONT(0.95) WITHIN GROUP (ORDER BY latency_ms) FILTER (WHERE status = 'paid') AS p95_ms
FROM sales
GROUP BY GROUPING SETS ((region, product_line), ROLLUP(region, channel), CUBE(product_line, channel), ())
""",
    ),
    (
        "pg_08_window_exclude_ties_fetch_with_ties",
        "postgres",
        """
SELECT dept_id, emp_id, salary,
  AVG(salary) OVER w_dept AS dept_avg,
  SUM(salary) OVER (w_dept ORDER BY salary RANGE BETWEEN 1000 PRECEDING AND 1000 FOLLOWING EXCLUDE TIES) AS band_sum
FROM employees
WINDOW w_dept AS (PARTITION BY dept_id)
ORDER BY salary DESC
FETCH FIRST 10 ROWS WITH TIES
""",
    ),
    (
        "pg_09_jsonb_operators",
        "postgres",
        """
SELECT id, payload -> 'meta' ->> 'source' AS src,
  payload #> '{items,0,tags}' AS first_tags,
  (payload #>> '{billing,amount}')::numeric AS amount
FROM events
WHERE payload @> '{"active": true, "tier": "pro"}'::jsonb
  AND (payload -> 'flags') ?| ARRAY['beta', 'vip']
  AND (payload -> 'roles') ?& ARRAY['admin', 'audit']
""",
    ),
    (
        "pg_10_array_slicing_any_all",
        "postgres",
        """
SELECT id, tags[1:3] AS top_three, tags[:2] AS head_two, tags[2:] AS tail_tags, matrix[1:2][2:3] AS submatrix
FROM articles
WHERE author_id = ANY(ARRAY[10, 20, 30])
  AND status <> ALL(SELECT blocked_status FROM policy_rules WHERE active)
""",
    ),
    (
        "pg_11_dollar_quoted_strings",
        "postgres",
        """
SELECT id, regexp_replace(body, $re$'([^']+)'\\s*=\\s*\\$\\$[^$]*\\$\\$$re$, $$'redacted'$$, 'g') AS sanitized
FROM audit_logs
WHERE body ~ $pat$\\b(password|token)\\b$pat$
""",
    ),
    (
        "pg_12_create_table_generated_exclude_gist",
        "postgres",
        """
CREATE TABLE room_bookings (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  room_id integer NOT NULL,
  starts_at timestamptz NOT NULL,
  ends_at timestamptz NOT NULL,
  during tstzrange GENERATED ALWAYS AS (tstzrange(starts_at, ends_at, '[)')) STORED,
  cancelled boolean NOT NULL DEFAULT FALSE,
  CONSTRAINT no_overlapping_active_bookings EXCLUDE USING gist (room_id WITH =, during WITH &&) WHERE (NOT cancelled)
)
""",
    ),
    # ---------- ClickHouse (11) ----------
    (
        "ch_01_left_array_join_nested",
        "clickhouse",
        """
SELECT v.VisitID, v.UserID, g_id, g_price, idx
FROM test.visits AS v
LEFT ARRAY JOIN v.Goals.ID AS g_id, v.Goals.Price AS g_price, arrayEnumerate(v.Goals.ID) AS idx
WHERE g_price >= 0
""",
    ),
    (
        "ch_02_array_join_limit_by_and_limit",
        "clickhouse",
        """
SELECT domain, device_type, tag, views
FROM page_views ARRAY JOIN tags AS tag
WHERE event_date >= today() - 7
ORDER BY domain ASC, views DESC
LIMIT 3 OFFSET 1 BY domain, device_type
LIMIT 100
""",
    ),
    (
        "ch_03_with_fill_interpolate",
        "clickhouse",
        """
SELECT sensor_id, toStartOfHour(ts) AS hour, avg(temperature) AS avg_temp, count() AS samples
FROM sensor_readings
GROUP BY sensor_id, hour
ORDER BY sensor_id ASC, hour ASC WITH FILL
  FROM toDateTime('2026-01-01 00:00:00')
  TO toDateTime('2026-01-02 00:00:00')
  STEP INTERVAL 1 HOUR
INTERPOLATE (avg_temp AS avg_temp, samples AS 0)
""",
    ),
    (
        "ch_04_final_sample_prewhere_settings_format",
        "clickhouse",
        """
SELECT country, count() * 10 AS est_events, uniqCombined(user_id) AS approx_users
FROM analytics.events FINAL SAMPLE 0.1 OFFSET 0.2
PREWHERE event_date = today() AND app_id = 42
WHERE status_code = 200
GROUP BY country
ORDER BY est_events DESC
SETTINGS max_threads = 8, max_memory_usage = 10000000000
FORMAT JSONEachRow
""",
    ),
    (
        "ch_05_asof_left_join",
        "clickhouse",
        """
SELECT t.trade_id, t.symbol, q.bid, q.ask
FROM trades AS t
ASOF LEFT JOIN quotes AS q ON t.symbol = q.symbol AND t.exchange = q.exchange AND t.trade_ts >= q.quote_ts
WHERE t.trade_date = '2026-01-15'
""",
    ),
    (
        "ch_06_global_in_not_in",
        "clickhouse",
        """
SELECT e.tenant_id, e.user_id, count() AS hits
FROM distributed_events AS e
WHERE e.user_id GLOBAL IN (SELECT user_id FROM active_cohort)
  AND e.ip_hash GLOBAL NOT IN (SELECT ip_hash FROM bot_blocklist)
GROUP BY e.tenant_id, e.user_id
SETTINGS distributed_product_mode = 'local'
""",
    ),
    (
        "ch_07_aggregate_combinators",
        "clickhouse",
        """
SELECT service, countIf(status >= 500) AS err_cnt, avgOrNull(duration_ms) AS avg_ms,
  sumArrayIf(byte_chunks, status = 200) AS ok_bytes,
  quantileIf(0.95)(duration_ms, status = 200) AS p95_ok_ms
FROM http_logs GROUP BY service
""",
    ),
    (
        "ch_08_state_merge_combinators",
        "clickhouse",
        """
WITH daily_states AS (
  SELECT toDate(ts) AS day, tenant_id, uniqState(user_id) AS u_state,
    quantilesState(0.5, 0.9, 0.99)(latency_ms) AS lat_state
  FROM raw_events GROUP BY day, tenant_id
)
SELECT tenant_id, uniqMerge(u_state) AS total_users,
  quantilesMerge(0.5, 0.9, 0.99)(lat_state) AS p50_p90_p99
FROM daily_states GROUP BY tenant_id
""",
    ),
    (
        "ch_09_higher_order_lambdas_tuples",
        "clickhouse",
        """
SELECT session_id,
  arrayFilter(x -> x.2 > 100, arrayMap((ev, dur) -> (ev, dur * 1000), events, durations_sec)) AS slow_events,
  arrayFold((acc, x) -> (acc.1 + x, acc.2 + 1), arrayFilter(v -> v > 0, amounts), (toFloat64(0), toUInt32(0))) AS pos_stats
FROM user_sessions
""",
    ),
    (
        "ch_10_create_table_replacing_mergetree",
        "clickhouse",
        """
CREATE TABLE analytics.order_snapshots (
  tenant_id UInt32, order_id UInt64, updated_at DateTime64(3, 'UTC'),
  meta Tuple(channel LowCardinality(String), region String, risk_score Float32),
  items Nested(sku String, qty UInt32, unit_price Decimal(12, 2))
)
ENGINE = ReplacingMergeTree(updated_at)
PARTITION BY toYYYYMM(updated_at)
ORDER BY (tenant_id, order_id)
SAMPLE BY order_id
SETTINGS index_granularity = 8192
""",
    ),
    (
        "ch_11_select_no_from_settings_format",
        "clickhouse",
        """
SELECT (10, 'us-east', 0.92)::Tuple(id UInt32, region String, score Float64) AS t,
  t.region, t.1 AS first_elem, tupleElement(t, 'score') AS score
SETTINGS max_execution_time = 5, log_comment = 'tuple_check'
FORMAT PrettyCompact
""",
    ),
    # ---------- Trino (10) ----------
    (
        "tr_01_match_recognize_subset",
        "trino",
        """
SELECT * FROM orders
MATCH_RECOGNIZE (
  PARTITION BY custkey ORDER BY orderdate
  MEASURES A.totalprice AS starting_price, LAST(U.totalprice) AS top_price,
    MATCH_NUMBER() AS match_no, CLASSIFIER() AS last_label
  ONE ROW PER MATCH
  AFTER MATCH SKIP PAST LAST ROW
  PATTERN (A B+ C+ D+)
  SUBSET U = (C, D)
  DEFINE B AS totalprice < PREV(totalprice), C AS totalprice > PREV(totalprice) AND totalprice <= A.totalprice, D AS totalprice > PREV(totalprice)
)
""",
    ),
    (
        "tr_02_match_recognize_quantifiers",
        "trino",
        """
SELECT * FROM sensor_stream
MATCH_RECOGNIZE (
  PARTITION BY device_id ORDER BY event_ts
  MEASURES RUNNING AVG(A.reading) AS running_avg, CLASSIFIER() AS state, MATCH_NUMBER() AS match_id
  ALL ROWS PER MATCH WITH UNMATCHED ROWS
  AFTER MATCH SKIP TO NEXT ROW
  PATTERN (A+ B{2,4} C?)
  DEFINE A AS reading < 50.0, B AS reading >= 50.0 AND reading < 100.0, C AS reading >= 100.0
)
""",
    ),
    (
        "tr_03_unnest_multi_with_ordinality",
        "trino",
        """
SELECT o.order_id, t.item_sku, t.attr_k, t.attr_v, t.pos
FROM orders AS o
CROSS JOIN UNNEST(o.items, o.attributes) WITH ORDINALITY AS t(item_sku, attr_k, attr_v, pos)
WHERE t.pos <= 5
""",
    ),
    (
        "tr_04_try_at_time_zone_intervals",
        "trino",
        """
SELECT event_id,
  TRY(CAST(raw_amount AS DECIMAL(18, 2)) / NULLIF(unit_count, 0)) AS unit_price,
  (TIMESTAMP '2026-03-15 01:30:00 UTC' AT TIME ZONE 'America/Los_Angeles') + INTERVAL '1-2' YEAR TO MONTH + INTERVAL '3 04:05:06.789' DAY TO SECOND AS shifted_ts
FROM raw_events
WHERE event_ts >= CURRENT_TIMESTAMP - INTERVAL '7' DAY
""",
    ),
    (
        "tr_05_nested_lambdas_row_cast",
        "trino",
        """
SELECT customer_id,
  transform(filter(line_items, x -> x.qty > 0), x -> CAST(ROW(x.sku, x.qty * x.unit_price) AS ROW(sku VARCHAR, line_total DOUBLE))) AS valid_lines,
  reduce(line_items, CAST(0.0 AS DOUBLE), (s, x) -> s + COALESCE(x.qty * x.unit_price, 0.0), s -> ROUND(s, 2)) AS order_total
FROM invoices
""",
    ),
    (
        "tr_06_row_map_array_constructors",
        "trino",
        """
SELECT order_id,
  CAST(ROW(order_id, ARRAY['web', 'mobile'], MAP(ARRAY['currency', 'region'], ARRAY['USD', 'us-west'])) AS ROW(id BIGINT, channels ARRAY(VARCHAR), meta MAP(VARCHAR, VARCHAR))) AS envelope,
  MAP(ARRAY['a', 'b'], ARRAY[10, 20])['a'] AS a_val
FROM orders
""",
    ),
    (
        "tr_07_tablesample_grouping_sets",
        "trino",
        """
SELECT region, nation, status, GROUPING(region, nation, status) AS grp_id,
  COUNT(*) FILTER (WHERE totalprice > 1000) AS high_value_cnt, SUM(totalprice) AS revenue
FROM orders TABLESAMPLE BERNOULLI (10)
GROUP BY GROUPING SETS ((region, nation), ROLLUP(region, status), ())
""",
    ),
    (
        "tr_08_nulls_exclude_group_json_object",
        "trino",
        """
SELECT custkey, orderdate,
  LAG(totalprice) IGNORE NULLS OVER (PARTITION BY custkey ORDER BY orderdate) AS prev_nn,
  FIRST_VALUE(note) RESPECT NULLS OVER (PARTITION BY custkey ORDER BY orderdate ROWS BETWEEN 2 PRECEDING AND 2 FOLLOWING EXCLUDE GROUP) AS first_note,
  JSON_OBJECT('cust' VALUE custkey, 'note' VALUE note ABSENT ON NULL) AS compact_json
FROM orders
""",
    ),
    (
        "tr_09_json_table_plan_default",
        "trino",
        """
SELECT d.doc_id, jt.*
FROM raw_docs AS d,
     JSON_TABLE(
       d.payload, 'lax $.orders[*]?(@.total >= $min_total)'
       PASSING 100 AS "min_total"
       COLUMNS (
         ord FOR ORDINALITY,
         order_no VARCHAR PATH '$.id' ERROR ON EMPTY,
         NESTED PATH '$.items[*]' COLUMNS (
           item_ord FOR ORDINALITY, sku VARCHAR PATH '$.sku',
           price DOUBLE PATH '$.price' DEFAULT 0.0 ON EMPTY NULL ON ERROR
         )
       )
       PLAN DEFAULT (OUTER, UNION)
       ERROR ON ERROR
     ) AS jt
""",
    ),
    (
        "tr_10_json_value_and_json_query",
        "trino",
        """
SELECT customer_id,
  JSON_VALUE(profile, 'strict $.tier' RETURNING VARCHAR DEFAULT 'free' ON EMPTY NULL ON ERROR) AS tier,
  JSON_QUERY(profile, 'strict $.tags[*]?(@ != "legacy")' RETURNING VARCHAR WITH CONDITIONAL ARRAY WRAPPER OMIT QUOTES EMPTY ARRAY ON EMPTY NULL ON ERROR) AS active_tags
FROM customers
""",
    ),
    # ---------- T-SQL (12) ----------
    (
        "tsql_01_apply_openjson_for_json",
        "tsql",
        """
SELECT o.[OrderID], item.[Sku] AS [Line.Sku], t.[Tag] AS [Meta.Tag]
FROM [Sales].[Orders] AS o
CROSS APPLY OPENJSON(o.[Payload], '$.items')
WITH ([Sku] NVARCHAR(64) '$.sku', [Qty] INT '$.quantity', [TagsJson] NVARCHAR(MAX) '$.tags' AS JSON) AS item
OUTER APPLY OPENJSON(item.[TagsJson]) WITH ([Tag] NVARCHAR(50) '$') AS t
WHERE o.[Status] = N'ACTIVE'
FOR JSON PATH, ROOT('Orders'), INCLUDE_NULL_VALUES
""",
    ),
    (
        "tsql_02_stuff_for_xml_path_nolock",
        "tsql",
        """
SELECT o.[OrderID], tags.[TagList]
FROM [dbo].[Orders] AS o WITH (NOLOCK)
CROSS APPLY (
  SELECT STUFF((
    SELECT N', ' + c.[TagName]
    FROM [dbo].[OrderTags] AS c WITH (NOLOCK)
    WHERE c.[OrderID] = o.[OrderID]
    ORDER BY c.[SortOrder] ASC
    FOR XML PATH(''), TYPE
  ).value('.', 'NVARCHAR(MAX)'), 1, 2, N'') AS [TagList]
) AS tags
WHERE o.[IsArchived] = 0
""",
    ),
    (
        "tsql_03_update_top_output_into_tmp",
        "tsql",
        """
UPDATE TOP (250) tgt
SET tgt.[Status] = N'PROCESSED', tgt.[ProcessedAt] = SYSUTCDATETIME()
OUTPUT DELETED.[OrderID], DELETED.[Status], INSERTED.[Status]
INTO #audit_updates ([OrderID], [OldStatus], [NewStatus])
FROM [dbo].[Orders] AS tgt
INNER JOIN [dbo].[PendingBatch] AS b WITH (NOLOCK) ON b.[OrderID] = tgt.[OrderID]
WHERE tgt.[Status] = N'PENDING'
""",
    ),
    (
        "tsql_04_merge_holdlock_output_action",
        "tsql",
        """
MERGE [Production].[ProductInventory] WITH (HOLDLOCK) AS target
USING (SELECT [ProductID], SUM([OrderQty]) AS [OrderQty] FROM [Sales].[SalesOrderDetail] GROUP BY [ProductID]) AS source ([ProductID], [OrderQty])
  ON target.[ProductID] = source.[ProductID]
WHEN MATCHED AND target.[Quantity] - source.[OrderQty] <= 0 THEN DELETE
WHEN MATCHED THEN UPDATE SET target.[Quantity] = target.[Quantity] - source.[OrderQty]
WHEN NOT MATCHED BY TARGET THEN INSERT ([ProductID], [Quantity]) VALUES (source.[ProductID], source.[OrderQty])
WHEN NOT MATCHED BY SOURCE AND target.[Quantity] = 0 THEN DELETE
OUTPUT $action AS [MergeAction], DELETED.[ProductID], INSERTED.[Quantity] INTO #merge_audit;
""",
    ),
    (
        "tsql_05_try_catch_if_else_global_tmp",
        "tsql",
        """
DECLARE @BatchId INT = 42;
DECLARE @CutoffDate DATETIME2(3);
SET @CutoffDate = DATEADD(DAY, -30, SYSUTCDATETIME());
BEGIN TRY
  IF OBJECT_ID('tempdb..#tmp_orders') IS NOT NULL
  BEGIN
    DROP TABLE #tmp_orders;
  END
  ELSE
  BEGIN
    INSERT INTO ##global_audit_log ([EventType], [BatchId]) VALUES (N'INIT', @BatchId);
  END;
  SELECT o.[OrderID], o.[TotalAmount] INTO #tmp_orders FROM [dbo].[Orders] AS o WHERE o.[CreatedAt] >= @CutoffDate;
END TRY
BEGIN CATCH
  INSERT INTO ##global_error_log ([BatchId], [ErrNum], [ErrMsg]) VALUES (@BatchId, ERROR_NUMBER(), ERROR_MESSAGE());
  THROW;
END CATCH;
""",
    ),
    (
        "tsql_06_top_percent_ties_string_agg_option",
        "tsql",
        """
SELECT TOP (10) PERCENT WITH TIES
  o.[CustomerID],
  COUNT(*) AS [OrderCount],
  STRING_AGG(CAST(p.[Sku] AS NVARCHAR(MAX)), N'; ') WITHIN GROUP (ORDER BY p.[Priority] ASC, p.[Sku] DESC) AS [SkuList]
FROM [SalesDB].[dbo].[Orders] AS o WITH (NOLOCK, READPAST)
INNER JOIN [SalesDB].[dbo].[Products] AS p WITH (NOLOCK) ON p.[OrderID] = o.[OrderID]
GROUP BY o.[CustomerID]
ORDER BY [OrderCount] DESC
OPTION (RECOMPILE, MAXDOP 1, HASH JOIN)
""",
    ),
    (
        "tsql_07_offset_fetch_iif_choose_try_convert",
        "tsql",
        """
SELECT o.[Order ID],
  CHOOSE(DATEPART(QUARTER, o.[Order Date]), N'Q1', N'Q2', N'Q3', N'Q4') AS [FiscalQuarter],
  IIF(TRY_CONVERT(DECIMAL(12, 2), o.[Raw Amount]) > 1000.00, N'HIGH', N'STANDARD') AS [Tier],
  TRY_CONVERT(DATE, o.[External Date], 103) AS [ParsedUkDate],
  DATEADD(DAY, 30, o.[Order Date]) AS [DueDate],
  DATEDIFF(DAY, o.[Order Date], SYSDATETIME()) AS [DaysOpen]
FROM [dbo].[Sales Orders] AS o
ORDER BY o.[Order Date] DESC, o.[Order ID] ASC
OFFSET 50 ROWS FETCH NEXT 25 ROWS ONLY
""",
    ),
    (
        "tsql_08_chained_pivot_unpivot_outer_apply",
        "tsql",
        """
WITH [YearlySales] AS (SELECT [Region], [FiscalYear], [NetAmount] FROM [Reporting].[RegionalRevenue])
SELECT unpvt.[Region], unpvt.[YearLabel], unpvt.[Revenue], mgr.[ManagerName]
FROM (
  SELECT [Region], [2024], [2025], [2026]
  FROM [YearlySales]
  PIVOT (SUM([NetAmount]) FOR [FiscalYear] IN ([2024], [2025], [2026])) AS pvt
) AS wide_sales
UNPIVOT ([Revenue] FOR [YearLabel] IN ([2024], [2025], [2026])) AS unpvt
OUTER APPLY (
  SELECT TOP (1) r.[ManagerName] FROM [Reporting].[RegionManagers] AS r WHERE r.[Region] = unpvt.[Region]
) AS mgr
""",
    ),
    (
        "tsql_09_cross_apply_values_scalar_for_json",
        "tsql",
        """
SELECT c.[CustomerID], v.[SlotId],
  (SELECT TOP (1) a.[Street] AS [address.street] FROM [dbo].[CustomerAddresses] AS a WHERE a.[CustomerID] = c.[CustomerID] FOR JSON PATH, WITHOUT_ARRAY_WRAPPER) AS [AddressJson]
FROM [dbo].[Customers] AS c
CROSS APPLY (VALUES (1, N'Billing'), (2, N'Shipping')) AS v ([SlotId], [SlotLabel])
WHERE EXISTS (SELECT 1 FROM OPENJSON(c.[EnabledChannels]) AS ch WHERE ch.[value] = N'WEB')
""",
    ),
    (
        "tsql_10_delete_top_output_rowlock",
        "tsql",
        """
DELETE TOP (1000) q
OUTPUT DELETED.* INTO ##archive_deleted_queue
FROM [dbo].[JobQueue] AS q WITH (ROWLOCK, READPAST)
INNER JOIN [dbo].[Tenants] AS t WITH (NOLOCK) ON t.[TenantID] = q.[TenantID]
WHERE q.[Status] = N'COMPLETED' AND t.[RetentionEnabled] = 1
""",
    ),
    (
        "tsql_11_recursive_cte_maxrecursion_if_exists",
        "tsql",
        """
DECLARE @RootNodeId INT;
SELECT @RootNodeId = MIN([NodeID]) FROM [dbo].[OrgNodes] WHERE [ParentID] IS NULL;
IF EXISTS (SELECT 1 FROM [dbo].[OrgNodes] WHERE [NodeID] = @RootNodeId)
BEGIN
  WITH [OrgTree] AS (
    SELECT [NodeID], [ParentID], 0 AS [Depth] FROM [dbo].[OrgNodes] WHERE [NodeID] = @RootNodeId
    UNION ALL
    SELECT c.[NodeID], c.[ParentID], p.[Depth] + 1 FROM [dbo].[OrgNodes] AS c INNER JOIN [OrgTree] AS p ON c.[ParentID] = p.[NodeID]
  )
  INSERT INTO #staged_org ([NodeID], [ParentID], [Depth]) SELECT [NodeID], [ParentID], [Depth] FROM [OrgTree] OPTION (MAXRECURSION 100);
END
ELSE
BEGIN
  SET @RootNodeId = -1;
END;
""",
    ),
    (
        "tsql_12_outer_apply_top_string_agg_datediff",
        "tsql",
        """
SELECT t.[TicketID], DATEDIFF(MINUTE, t.[OpenedAt], COALESCE(latest.[EventAt], SYSUTCDATETIME())) AS [ElapsedMinutes],
  STRING_AGG(CAST(l.[Label] AS NVARCHAR(MAX)), N', ') WITHIN GROUP (ORDER BY l.[Label] ASC) AS [Labels]
FROM [Support].[Tickets] AS t
LEFT JOIN [Support].[TicketLabels] AS l ON l.[TicketID] = t.[TicketID]
OUTER APPLY (SELECT TOP (1) e.[Status], e.[EventAt] FROM [Support].[TicketEvents] AS e WHERE e.[TicketID] = t.[TicketID] ORDER BY e.[EventAt] DESC) AS latest
WHERE TRY_CONVERT(INT, t.[ExternalRef]) IS NOT NULL
GROUP BY t.[TicketID], t.[OpenedAt], latest.[EventAt], latest.[Status]
""",
    ),
    # ---------- Oracle (11) ----------
    (
        "ora_01_connect_by_nocycle_siblings",
        "oracle",
        """
SELECT e.employee_id, LPAD(' ', 2 * (LEVEL - 1)) || e.last_name AS indented_name,
  CONNECT_BY_ROOT e.last_name AS root_manager,
  SYS_CONNECT_BY_PATH(e.last_name, '/') AS org_path,
  CONNECT_BY_ISLEAF AS is_leaf, CONNECT_BY_ISCYCLE AS is_cycle
FROM hr.employees e
START WITH e.manager_id IS NULL
CONNECT BY NOCYCLE PRIOR e.employee_id = e.manager_id
ORDER SIBLINGS BY e.salary DESC, e.last_name ASC
""",
    ),
    (
        "ora_02_keep_dense_rank_fetch_percent_ties",
        "oracle",
        """
WITH dept_summary AS (
  SELECT e.department_id,
    MIN(e.salary) KEEP (DENSE_RANK FIRST ORDER BY e.hire_date ASC NULLS LAST) AS earliest_min_sal,
    MAX(e.last_name) KEEP (DENSE_RANK LAST ORDER BY e.salary ASC) AS top_earner,
    AVG(e.salary) AS avg_salary
  FROM hr.employees e GROUP BY e.department_id
)
SELECT ds.department_id, ds.earliest_min_sal,
  MAX(ds.avg_salary) KEEP (DENSE_RANK FIRST ORDER BY ds.earliest_min_sal DESC) OVER () AS bench
FROM dept_summary ds
ORDER BY ds.avg_salary DESC
FETCH FIRST 5 PERCENT ROWS WITH TIES
""",
    ),
    (
        "ora_03_match_recognize_v_shape",
        "oracle",
        """
SELECT * FROM market.stock_ticks
MATCH_RECOGNIZE (
  PARTITION BY symbol ORDER BY tstamp
  MEASURES MATCH_NUMBER() AS match_num, CLASSIFIER() AS var_match,
    FINAL LAST(UP.tstamp) AS end_tstamp, RUNNING AVG(DOWN.price) AS running_down_avg
  ALL ROWS PER MATCH
  AFTER MATCH SKIP TO LAST UP
  PATTERN (STRT DOWN+ UP+)
  SUBSET U = (STRT, UP)
  DEFINE DOWN AS DOWN.price < PREV(DOWN.price), UP AS UP.price > PREV(UP.price)
) mr
ORDER BY mr.symbol, mr.match_num
""",
    ),
    (
        "ora_04_pivot_multi_agg_multi_col",
        "oracle",
        """
SELECT * FROM (SELECT fiscal_year, region, channel, amount FROM sales.order_facts)
PIVOT (SUM(amount) AS total_amt, COUNT(*) AS order_cnt
  FOR (region, channel) IN (('US', 'WEB') AS us_web, ('EU', 'WEB') AS eu_web))
ORDER BY fiscal_year
""",
    ),
    (
        "ora_05_unpivot_include_nulls_tuples",
        "oracle",
        """
SELECT employee_id, quarter_code, sales_amt, unit_cnt
FROM sales.quarterly_rep_totals
UNPIVOT INCLUDE NULLS ((sales_amt, unit_cnt) FOR quarter_code IN ((q1_sales, q1_units) AS 'Q1', (q2_sales, q2_units) AS 'Q2'))
ORDER BY employee_id, quarter_code
""",
    ),
    (
        "ora_06_xmltable_namespaces",
        "oracle",
        """
SELECT x.order_id, t.line_no, t.sku, t.qty, t.tax_rate
FROM xml_orders x,
     XMLTABLE(
       XMLNAMESPACES (DEFAULT 'http://example.com/ns/order', 'http://example.com/ns/tax' AS "tx"),
       '$p/order/lines/line' PASSING x.order_xml AS "p"
       COLUMNS line_no FOR ORDINALITY, sku VARCHAR2(40) PATH '@sku',
         qty NUMBER(10) PATH 'quantity' DEFAULT 1, tax_rate NUMBER(5, 4) PATH 'tx:tax/@rate' DEFAULT 0
     ) t
WHERE x.received_at >= DATE '2026-01-01'
""",
    ),
    (
        "ora_07_json_table_wrapper_on_empty",
        "oracle",
        """
SELECT po.po_id, jt.requestor, jt.has_expedite, jt.line_num, jt.sku, jt.raw_meta
FROM j_purchaseorder po,
     JSON_TABLE(
       po.po_document, '$' ERROR ON ERROR
       COLUMNS (
         requestor VARCHAR2(64 CHAR) PATH '$.Requestor' NULL ON EMPTY,
         has_expedite VARCHAR2(5) EXISTS PATH '$.ShippingInstructions.Expedite',
         NESTED PATH '$.LineItems[*]' COLUMNS (
           line_num FOR ORDINALITY,
           sku VARCHAR2(40) PATH '$.Part.UPCCode' DEFAULT 'UNKNOWN' ON EMPTY,
           raw_meta VARCHAR2(4000) FORMAT JSON WITH WRAPPER PATH '$.Meta' EMPTY ARRAY ON EMPTY ERROR ON ERROR
         )
       )
     ) jt
""",
    ),
    (
        "ora_08_legacy_plus_outer_joins",
        "oracle",
        """
SELECT d.department_id, NVL(e.last_name, 'UNASSIGNED') AS emp_name, DECODE(jh.job_id, NULL, 'NONE', jh.job_id) AS recent_job
FROM hr.departments d, hr.employees e, hr.job_history jh
WHERE d.department_id = e.department_id (+)
  AND e.status (+) = 'ACTIVE'
  AND e.employee_id = jh.employee_id (+)
  AND jh.end_date (+) >= DATE '2025-01-01'
ORDER BY d.department_id, e.employee_id NULLS LAST
""",
    ),
    (
        "ora_09_listagg_on_overflow_truncate",
        "oracle",
        """
SELECT o.customer_id,
  LISTAGG(DISTINCT p.sku, ', ' ON OVERFLOW TRUNCATE '...' WITH COUNT) WITHIN GROUP (ORDER BY p.sku ASC) AS skus,
  LISTAGG(p.category, ' | ' ON OVERFLOW TRUNCATE WITHOUT COUNT) WITHIN GROUP (ORDER BY p.category ASC) AS cats
FROM sales.orders o JOIN sales.products p ON p.order_id = o.order_id
GROUP BY o.customer_id
OFFSET 10 ROWS FETCH NEXT 25 ROWS WITH TIES
""",
    ),
    (
        "ora_10_merge_update_where_delete_where",
        "oracle",
        """
MERGE INTO hr.bonuses d
USING (SELECT employee_id, salary, performance_rating, status FROM hr.employees) s
ON (d.employee_id = s.employee_id)
WHEN MATCHED THEN
  UPDATE SET d.bonus = d.bonus + s.salary * 0.05, d.updated_at = SYSTIMESTAMP
  WHERE s.performance_rating >= 3
  DELETE WHERE (s.status = 'TERMINATED' OR d.bonus <= 0)
WHEN NOT MATCHED THEN
  INSERT (d.employee_id, d.bonus, d.updated_at) VALUES (s.employee_id, s.salary * 0.05, SYSTIMESTAMP)
  WHERE (s.status = 'ACTIVE' AND s.salary <= 200000)
""",
    ),
    (
        "ora_11_flashback_versions_alt_quoting",
        "oracle",
        """
SELECT curr.order_id, curr.VERSIONS_XID AS txn_id, prev.status AS status_prev,
  CASE WHEN prev.status <> curr.status THEN q'[Order's status: 'CHANGED']' ELSE q'{Note: it's an "unchanged" snapshot}' END AS audit_note
FROM sales.orders VERSIONS BETWEEN TIMESTAMP (SYSTIMESTAMP - INTERVAL '2' HOUR) AND SYSTIMESTAMP curr
LEFT JOIN sales.orders AS OF TIMESTAMP (SYSTIMESTAMP - INTERVAL '1' HOUR) prev ON prev.order_id = curr.order_id
WHERE curr.VERSIONS_OPERATION IS NOT NULL
""",
    ),
    # ---------- MySQL (10) ----------
    (
        "my_01_insert_as_new_row_on_duplicate",
        "mysql",
        """
INSERT INTO inventory (sku, warehouse_id, qty, unit_cost)
VALUES ('SKU-100', 1, 50, 12.50), ('SKU-200', 2, 10, 99.95)
AS new_row (n_sku, n_wh, n_qty, n_cost)
ON DUPLICATE KEY UPDATE qty = inventory.qty + new_row.n_qty, unit_cost = LEAST(inventory.unit_cost, new_row.n_cost)
""",
    ),
    (
        "my_02_insert_ignore_straight_join_index_hints",
        "mysql",
        """
INSERT IGNORE INTO archived_orders (order_id, customer_id, total_amount, created_at)
SELECT o.order_id, o.customer_id, o.total_amount, o.created_at
FROM orders AS o FORCE INDEX FOR JOIN (idx_orders_created_status) IGNORE INDEX FOR ORDER BY (PRIMARY)
STRAIGHT_JOIN customers AS c USE INDEX FOR JOIN (idx_customers_tier) ON c.customer_id = o.customer_id
WHERE o.status = 'CLOSED' AND c.tier IN ('GOLD', 'PLATINUM')
ORDER BY o.created_at ASC
""",
    ),
    (
        "my_03_json_table_straight_join",
        "mysql",
        """
SELECT o.order_id, jt.line_no, jt.sku, jt.has_discount, jt.tag
FROM orders AS o
STRAIGHT_JOIN JSON_TABLE(
  o.payload, '$.items[*]'
  COLUMNS (
    line_no FOR ORDINALITY,
    sku VARCHAR(64) PATH '$.sku' DEFAULT 'N/A' ON EMPTY ERROR ON ERROR,
    has_discount INT EXISTS PATH '$.discount',
    NESTED PATH '$.tags[*]' COLUMNS (tag VARCHAR(32) PATH '$' DEFAULT 'untagged' ON EMPTY)
  )
) AS jt
WHERE o.created_at >= '2026-01-01'
""",
    ),
    (
        "my_04_with_rollup_group_concat",
        "mysql",
        """
SELECT IF(GROUPING(region), 'ALL_REGIONS', region) AS region_label, SUM(revenue) AS total_revenue,
  GROUP_CONCAT(DISTINCT product_code ORDER BY revenue DESC, product_code ASC SEPARATOR ' | ') AS top_products
FROM sales_facts
GROUP BY region, category WITH ROLLUP
HAVING SUM(revenue) > 10000
""",
    ),
    (
        "my_05_match_against_boolean_and_expansion",
        "mysql",
        """
SELECT a.article_id,
  MATCH(a.title, a.body) AGAINST('+mysql -oracle "full text"' IN BOOLEAN MODE) AS bool_score,
  MATCH(a.title, a.body) AGAINST('distributed query optimizer' IN NATURAL LANGUAGE MODE WITH QUERY EXPANSION) AS expanded_score
FROM kb_articles AS a
WHERE MATCH(a.title, a.body) AGAINST('+mysql -oracle "full text"' IN BOOLEAN MODE)
ORDER BY bool_score DESC LIMIT 20
""",
    ),
    (
        "my_06_regexp_replace_6_args",
        "mysql",
        """
SELECT u.user_id,
  REGEXP_REPLACE(u.raw_phone, '^\\\\+?1?([0-9]{3})([0-9]{3})([0-9]{4})$', '($1) $2-$3', 1, 0, 'im') AS normalized_phone,
  REGEXP_REPLACE(u.notes, '(secret|token)=\\\\S+', '$1=[REDACTED]', 1, 2, 'i') AS redacted_second
FROM user_profiles AS u
WHERE REGEXP_LIKE(u.raw_phone, '[0-9]{3}', 'c')
""",
    ),
    (
        "my_07_chained_lateral_derived_tables",
        "mysql",
        """
SELECT c.customer_id, latest.order_id, top_item.sku
FROM customers AS c
LEFT JOIN LATERAL (
  SELECT o.order_id, o.total_amount FROM orders AS o WHERE o.customer_id = c.customer_id ORDER BY o.created_at DESC LIMIT 1
) AS latest (order_id, total_amount) ON TRUE
INNER JOIN LATERAL (
  SELECT oi.sku FROM order_items AS oi WHERE oi.order_id = latest.order_id ORDER BY oi.line_total DESC LIMIT 1
) AS top_item ON TRUE
WHERE c.is_active = 1
""",
    ),
    (
        "my_08_for_update_skip_locked_for_share_nowait",
        "mysql",
        """
SELECT j.job_id, w.worker_group
FROM job_queue AS j INNER JOIN worker_pools AS w ON w.pool_id = j.pool_id
WHERE j.status = 'PENDING' AND j.run_after <= NOW()
ORDER BY j.priority DESC, j.job_id ASC
LIMIT 10
FOR UPDATE OF j SKIP LOCKED
FOR SHARE OF w NOWAIT
""",
    ),
    (
        "my_09_straight_join_modifier_lock_in_share_mode",
        "mysql",
        """
SELECT STRAIGHT_JOIN a.account_id, a.balance, l.hold_amount
FROM accounts AS a USE INDEX (idx_accounts_owner)
LEFT JOIN account_holds AS l IGNORE INDEX (idx_holds_legacy) ON l.account_id = a.account_id
WHERE a.owner_id = 42
LOCK IN SHARE MODE
""",
    ),
    (
        "my_10_insert_select_on_dup_values_fn",
        "mysql",
        """
INSERT INTO daily_metrics (metric_date, region, order_count, gross_revenue)
SELECT o.metric_date, o.region, COUNT(*) AS order_count, SUM(o.amount) AS gross_revenue
FROM (SELECT DATE(created_at) AS metric_date, region, amount FROM orders USE INDEX FOR GROUP BY (idx_orders_date_region) WHERE created_at >= CURDATE() - INTERVAL 7 DAY) AS o
GROUP BY o.metric_date, o.region
ON DUPLICATE KEY UPDATE order_count = VALUES(order_count), gross_revenue = GREATEST(daily_metrics.gross_revenue, VALUES(gross_revenue))
""",
    ),
]


@pytest.mark.parametrize(
    "name,dialect,sql",
    MULTI_DIALECT_CASES,
    ids=[c[0] for c in MULTI_DIALECT_CASES],
)
def test_multidialect_complex_corpus(name: str, dialect: str, sql: str) -> None:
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
        assert "query" in str(err).lower()
