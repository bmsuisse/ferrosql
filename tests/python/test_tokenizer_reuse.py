"""Tokenizers share their tables with the ones made before them, but not what they read."""

import ferrosql
from ferrosql.dialects import DuckDB


def seen(tokens):
    return [(t.token_type, t.text, t.line, t.col, t.start, t.end, t.comments) for t in tokens]


def test_tokenizers_do_not_share_queries():
    first = DuckDB.Tokenizer()
    expected = seen(first.tokenize("SELECT 1 -- c\nFROM t"))
    second = DuckDB.Tokenizer()
    second.tokenize("x")
    assert seen(first.tokens) == expected
    del first, second
    assert DuckDB.Tokenizer().tokens == []
    try:
        ferrosql.tokenize("SELECT 'a", read="duckdb")
    except ferrosql.TokenError:
        pass
    assert DuckDB.Tokenizer().tokens == []
    assert seen(ferrosql.tokenize("SELECT 1 -- c\nFROM t", read="duckdb")) == expected


def test_a_subclass_keeps_its_own_tables():
    plain = [t.text for t in ferrosql.tokenize("a # b", read="duckdb")]

    class Commented(DuckDB):
        class Tokenizer(DuckDB.Tokenizer):
            COMMENTS = ["#"]

    for _ in range(2):
        assert [t.text for t in Commented().tokenize("a # b")] == ["a"]
        assert [t.text for t in ferrosql.tokenize("a # b", read="duckdb")] == plain
