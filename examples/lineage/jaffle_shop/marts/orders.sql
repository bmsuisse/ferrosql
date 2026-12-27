-- @rows: 1.4M
-- @size: 620MB
-- @runtime: 2.2m
-- @owner: analytics
-- @hot

CREATE OR REPLACE VIEW marts.orders AS
WITH orders AS (
  SELECT
    order_id,
    customer_id,
    order_date,
    status
  FROM staging.stg_orders
),

payments AS (
  SELECT
    payment_id,
    order_id,
    payment_method,
    amount
  FROM staging.stg_payments
),

order_payments AS (
  SELECT
    order_id,
    SUM(CASE WHEN payment_method = 'credit_card' THEN amount ELSE 0 END) AS credit_card_amount,
    SUM(CASE WHEN payment_method = 'coupon' THEN amount ELSE 0 END) AS coupon_amount,
    SUM(CASE WHEN payment_method = 'bank_transfer' THEN amount ELSE 0 END) AS bank_transfer_amount,
    SUM(CASE WHEN payment_method = 'gift_card' THEN amount ELSE 0 END) AS gift_card_amount,
    SUM(amount) AS total_amount
  FROM payments
  GROUP BY order_id
),

final AS (
  SELECT
    orders.order_id,
    orders.customer_id,
    orders.order_date,
    orders.status,
    order_payments.credit_card_amount,
    order_payments.coupon_amount,
    order_payments.bank_transfer_amount,
    order_payments.gift_card_amount,
    order_payments.total_amount AS amount
  FROM orders
  LEFT JOIN order_payments ON orders.order_id = order_payments.order_id
)

SELECT
  order_id,
  customer_id,
  order_date,
  status,
  credit_card_amount,
  coupon_amount,
  bank_transfer_amount,
  gift_card_amount,
  amount
FROM final;
