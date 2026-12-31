import ferrosql

sql = """select c.name, -- as billed
  nvl(sum(o.amount),0) total from customers c left join orders o on o.customer_id=c.id group by all"""

found = ferrosql.format_sql(sql, "databricks")
assert (
    found.sql
    == """select
  c.name, -- as billed
  nvl(sum(o.amount), 0) total
from customers c
left join orders o on o.customer_id = c.id
group by all"""
)
assert not found.unchanged

found = ferrosql.format_sql("select a, -- x\nb from t", "duckdb", keyword_case="upper", comma="leading")
assert found.sql == "SELECT\n  a -- x\n  , b\nFROM t"

# shandy-sqlfmt compatible preset (indent=4, width=88, keyword_case="lower")
found = ferrosql.format_sql("SELECT COUNT(*) FROM t  -- total", "duckdb", style="sqlfmt")
assert found.sql == "select count(*) from t  -- total"

# What cannot be formatted safely stays as it is
found = ferrosql.format_sql("select  1; select  (;", "duckdb")
assert found.sql == "select 1;\nselect  (;"
assert found.statements == 2
print(found.unchanged)
