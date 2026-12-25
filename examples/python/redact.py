import ferrosql

sql = "SELECT name FROM patients WHERE ssn = '123-45-6789' AND site IN (1, 2) -- for Ann"

# Every literal but TRUE, FALSE and NULL is `?`, comments are gone
redacted = "SELECT name FROM patients WHERE ssn = ? AND site IN (?)"
assert ferrosql.redact(sql, "databricks") == redacted

# The same query with other values has the same fingerprint
found = ferrosql.fingerprint(sql, "databricks")
assert found.sql == redacted
other = "select name from patients where ssn = 'x' and site in (7)"
assert ferrosql.fingerprint(other, "databricks") == found

# A node of a parsed tree works too, and stays as it is
condition = ferrosql.parse_one(sql, "databricks").find(ferrosql.exp.EQ)
assert ferrosql.redact(condition, "databricks") == "ssn = ?"

# What cannot be redacted is an error that holds none of the SQL
try:
    ferrosql.redact("VACUUM t RETAIN 168 HOURS", "databricks")
    raise AssertionError("redacted a Command")
except ferrosql.SqlglotError as error:
    assert "168" not in str(error)

print(found.digest, found.sql)
