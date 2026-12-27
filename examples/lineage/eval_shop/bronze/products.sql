CREATE OR REPLACE TABLE bronze.products AS
SELECT
  product_id,
  product_name,
  category,
  unit_cost,
  status
FROM raw.products;
