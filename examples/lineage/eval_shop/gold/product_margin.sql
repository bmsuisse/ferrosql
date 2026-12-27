CREATE OR REPLACE TABLE gold.product_margin AS
WITH line_returns AS (
  SELECT order_id, line_no, SUM(returned_qty) AS returned_qty
  FROM bronze.returns
  WHERE reason_code <> 'test'
  GROUP BY order_id, line_no
)
SELECT
  e.product_id,
  e.category,
  SUM(e.net_amount) AS revenue,
  SUM(e.net_amount) - SUM(e.cost_amount) AS margin,
  SUM(e.quantity - COALESCE(r.returned_qty, 0)) AS kept_qty
FROM silver.order_lines_enriched AS e
LEFT JOIN line_returns AS r ON e.order_id = r.order_id AND e.line_no = r.line_no
WHERE e.status <> 'cancelled'
GROUP BY e.product_id, e.category;
