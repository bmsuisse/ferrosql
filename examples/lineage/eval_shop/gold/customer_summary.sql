CREATE OR REPLACE TABLE gold.customer_summary AS
WITH per_customer AS (
  SELECT
    cust_id,
    COALESCE(MAX(customer_name), 'unknown') AS customer_name,
    MAX(tier) AS tier,
    SUM(net_amount) AS total_net,
    AVG(net_amount) AS avg_order_net,
    COUNT(*) AS order_count,
    MAX(CASE WHEN order_seq = 1 THEN channel END) AS first_channel
  FROM gold.customer_ranked
  GROUP BY cust_id
)
SELECT
  cust_id,
  customer_name,
  total_net,
  avg_order_net,
  order_count,
  first_channel,
  CASE
    WHEN total_net >= 1000 AND tier = 'gold' THEN 'vip'
    WHEN total_net >= 1000 THEN 'high'
    ELSE 'standard'
  END AS segment
FROM per_customer;
