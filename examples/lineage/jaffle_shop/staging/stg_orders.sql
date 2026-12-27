-- @rows: 1.4M
-- @size: 210MB
-- @runtime: 28s
-- @owner: platform
-- @hot

CREATE OR REPLACE VIEW staging.stg_orders AS
WITH source AS (
  SELECT
    id,
    user_id,
    order_date,
    status
  FROM raw.orders
),

renamed AS (
  SELECT
    id AS order_id,
    user_id AS customer_id,
    order_date,
    status
  FROM source
)

SELECT
  order_id,
  customer_id,
  order_date,
  status
FROM renamed;
