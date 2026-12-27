CREATE OR REPLACE TABLE silver.all_sales AS
SELECT
  order_id,
  cust_id,
  order_date,
  SUM(net_amount) AS net_amount,
  'shop' AS channel
FROM silver.order_lines_enriched
WHERE status <> 'cancelled'
GROUP BY order_id, cust_id, order_date
UNION ALL
SELECT
  order_id,
  cust_id,
  order_date,
  net_amount,
  'web' AS channel
FROM bronze.web_sales;
