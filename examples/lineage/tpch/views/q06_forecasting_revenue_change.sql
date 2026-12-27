-- TPC-H Query 6: Forecasting Revenue Change
CREATE OR REPLACE VIEW analytics.tpch_q06_forecasting_revenue_change AS
SELECT
  SUM(l.l_extendedprice * l.l_discount) AS revenue
FROM tpch.lineitem AS l
WHERE
  l.l_shipdate >= DATE '1994-01-01'
  AND l.l_shipdate < DATE '1995-01-01'
  AND l.l_discount BETWEEN 0.05 AND 0.07
  AND l.l_quantity < 24;
