CREATE OR REPLACE TABLE bronze.orders AS
SELECT
  order_id,
  customer_id AS cust_id,
  CAST(order_ts AS DATE) AS order_date,
  status,
  region_code AS region,
  fx_rate
FROM raw.orders;
