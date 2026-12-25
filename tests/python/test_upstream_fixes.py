"""sqlglot's open issues fixed in ferrosql; see docs/fixes.md."""

import ferrosql
from ferrosql.optimizer import optimize
from ferrosql.optimizer.qualify import qualify


def transpiled(sql, read, write):
    return ferrosql.transpile(sql, read=read, write=write)[0]


def optimized(sql, schema, dialect="duckdb"):
    return optimize(sql, schema=schema, dialect=dialect).sql(dialect)


def test_9685_parameter_like_table_name():
    query = ferrosql.parse_one('SELECT * FROM "$t"', read="snowflake")
    assert qualify(query, dialect="snowflake").sql("snowflake") == 'SELECT * FROM "$t" AS "$t"'
    assert ferrosql.exp.parse_identifier(":t", dialect="snowflake") == ferrosql.exp.to_identifier(":t")
