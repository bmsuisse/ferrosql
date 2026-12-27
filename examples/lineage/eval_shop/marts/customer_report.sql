CREATE OR REPLACE VIEW marts.customer_report AS
SELECT *
FROM gold.customer_summary
WHERE segment <> 'standard';
