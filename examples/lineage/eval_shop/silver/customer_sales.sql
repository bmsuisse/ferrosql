CREATE OR REPLACE VIEW silver.customer_sales AS
SELECT
  s.*,
  c.customer_name,
  c.country_code,
  c.tier
FROM silver.all_sales AS s
LEFT JOIN bronze.customers AS c ON s.cust_id = c.cust_id;
