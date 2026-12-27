CREATE OR REPLACE VIEW gold.customer_ranked AS
SELECT
  *,
  ROW_NUMBER() OVER (PARTITION BY cust_id ORDER BY order_date, order_id) AS order_seq
FROM silver.customer_sales;
