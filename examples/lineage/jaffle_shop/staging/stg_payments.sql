-- @rows: 3.2M
-- @size: 480MB
-- @runtime: 45s
-- @owner: finance

CREATE OR REPLACE VIEW staging.stg_payments AS
WITH source AS (
  SELECT
    id,
    order_id,
    payment_method,
    amount
  FROM raw.payments
),

renamed AS (
  SELECT
    id AS payment_id,
    order_id,
    payment_method,
    -- amount is stored in cents; convert to dollars
    amount / 100 AS amount
  FROM source
)

SELECT
  payment_id,
  order_id,
  payment_method,
  amount
FROM renamed;
