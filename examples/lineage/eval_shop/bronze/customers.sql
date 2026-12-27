CREATE OR REPLACE TABLE bronze.customers AS
SELECT
  customer_id AS cust_id,
  full_name AS customer_name,
  LOWER(email) AS email,
  country_code,
  signup_date,
  tier
FROM raw.customers;
