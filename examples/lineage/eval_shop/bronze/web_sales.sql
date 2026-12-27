CREATE OR REPLACE TABLE bronze.web_sales AS
SELECT
  web_order_id AS order_id,
  customer_ref AS cust_id,
  CAST(sold_at AS DATE) AS order_date,
  amount * exchange_rate AS net_amount
FROM raw.web_sales;
