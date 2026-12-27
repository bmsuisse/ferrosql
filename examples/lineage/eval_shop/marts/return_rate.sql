CREATE OR REPLACE VIEW marts.return_rate AS
WITH line_returns AS (
  SELECT order_id, line_no, SUM(returned_qty) AS returned_qty
  FROM bronze.returns
  WHERE reason_code <> 'test'
  GROUP BY order_id, line_no
)
SELECT
  e.category,
  SUM(COALESCE(r.returned_qty, 0)) / SUM(e.quantity) AS return_rate
FROM silver.order_lines_enriched AS e
LEFT JOIN line_returns AS r ON e.order_id = r.order_id AND e.line_no = r.line_no
WHERE e.status <> 'cancelled'
GROUP BY e.category;
