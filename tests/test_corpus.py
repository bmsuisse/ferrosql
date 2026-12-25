"""The corpus extractors on made-up input."""

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1] / "tools"))

import corpus  # noqa: E402


class Extractors(unittest.TestCase):
    def test_rust_literals(self):
        text = 'let q = \'"\'; // "SELECT no"\nf(r#"SELECT "a""#); g("SELECT \\\n    1");'
        self.assertEqual(list(corpus.literals(text, ".rs")), [(2, 'SELECT "a"'), (2, "SELECT 1")])

    def test_java_concatenation_and_text_block(self):
        text = 'q("SELECT a " +\n "FROM t;");\nq("""\n  SELECT \\"b\\" """, "not sql");'
        self.assertEqual(list(corpus.literals(text, ".java")), [(1, "SELECT a FROM t"), (3, 'SELECT "b"')])

    def test_sqllogictest(self):
        text = "statement ok\nSELECT 1;\n\nquery I\nSELECT 2\n----\n2\n"
        self.assertEqual(list(corpus.sqllogictest(text, "sqlite")), [(2, "SELECT 1"), (5, "SELECT 2")])


if __name__ == "__main__":
    unittest.main()
