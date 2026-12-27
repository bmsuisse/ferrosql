CREATE OR REPLACE VIEW marts.category_report AS
WITH active AS (
  SELECT category, COUNT(*) AS active_products
  FROM bronze.products
  WHERE status = 'active'
  GROUP BY category
),
totals AS (
  SELECT category, SUM(revenue) AS revenue, SUM(margin) AS margin
  FROM gold.product_margin
  GROUP BY category
)
SELECT
  t.category,
  t.revenue,
  t.margin,
  t.margin / NULLIF(t.revenue, 0) AS margin_pct,
  a.active_products
FROM totals AS t
LEFT JOIN active AS a ON t.category = a.category;
