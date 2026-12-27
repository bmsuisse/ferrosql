CREATE OR REPLACE TABLE bronze.returns AS
SELECT
  return_id,
  order_id,
  line_no,
  qty AS returned_qty,
  reason_code
FROM raw.returns;
