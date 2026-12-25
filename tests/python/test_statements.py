"""`iter_statements`, which sqlglot has not."""

import pytest

import ferrosql

SQL = "SELECT 'é;';\n-- c;\nSELECT (;\nSELECT 2"


def test_pieces_and_errors(tmp_path):
    path = tmp_path / "script.sql"
    path.write_text(SQL, encoding="utf-8")
    for source in (SQL, path):
        first, bad, last = ferrosql.iter_statements(source, "duckdb")
        assert [first.line, bad.line, last.line] == [1, 3, 4]
        assert SQL.encode()[first.start : first.end].decode() == first.sql == "SELECT 'é;';"
        assert first.error is None and first.expressions == ferrosql.parse(first.sql, "duckdb")[:1]
        assert isinstance(bad.error, ferrosql.ParseError) and not bad.expressions
        assert bad.error.errors[0]["line"] == 3
        assert last.expressions[0].sql() == "SELECT 2"


def test_refused(tmp_path):
    class Custom(ferrosql.Dialect):
        class Generator(ferrosql.Dialect.generator_class):
            def literal_sql(self, expression):
                return "custom"

    with pytest.raises(ValueError):
        ferrosql.iter_statements("SELECT 1", Custom)
    with pytest.raises(FileNotFoundError):
        ferrosql.iter_statements(tmp_path / "missing.sql")
