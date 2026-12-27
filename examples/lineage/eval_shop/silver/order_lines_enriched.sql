CREATE OR REPLACE TABLE silver.order_lines_enriched AS
SELECT
  l.order_id,
  l.line_no,
  l.product_id,
  o.cust_id,
  o.order_date,
  o.region,
  o.status,
  p.category,
  l.quantity,
  l.quantity * l.unit_price AS gross_amount,
  l.quantity * l.unit_price * (1 - l.discount_pct / 100) * COALESCE(o.fx_rate, 1) AS net_amount,
  l.quantity * p.unit_cost AS cost_amount
FROM bronze.order_lines AS l
JOIN bronze.orders AS o ON l.order_id = o.order_id
LEFT JOIN bronze.products AS p ON l.product_id = p.product_id;
