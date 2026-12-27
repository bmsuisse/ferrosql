-- @rows: 120K
-- @size: 18MB
-- @runtime: 12s
-- @owner: platform

CREATE OR REPLACE VIEW staging.stg_customers AS
WITH source AS (
  SELECT
    id,
    first_name,
    last_name
  FROM raw.customers
),

renamed AS (
  SELECT
    id AS customer_id,
    first_name,
    last_name
  FROM source
)

SELECT
  customer_id,
  first_name,
  last_name
FROM renamed;
