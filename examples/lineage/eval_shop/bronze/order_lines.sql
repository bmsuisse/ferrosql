CREATE OR REPLACE TABLE bronze.order_lines AS
SELECT
  order_id,
  line_no,
  product_id,
  qty AS quantity,
  unit_price,
  COALESCE(discount_pct, 0) AS discount_pct
FROM raw.order_lines;
