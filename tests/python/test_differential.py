"""The differential harness itself.

    SQLGLOT_CHECKOUT=../sqlglot python3 tests/python/test_differential.py
"""

import os
import pathlib
import sys
import tempfile
import unittest


sys.path[:0] = [str(pathlib.Path(__file__).resolve().parents[2] / "tools"), os.environ["SQLGLOT_CHECKOUT"]]

from differential import (
    category,
    outside_repository,
    private_cases,
    shrink,
)


class TestDifferential(unittest.TestCase):
    def test_shrink(self):
        self.assertEqual(shrink("SELECT a, 'x y', bad FROM t", lambda s: "bad" in s), "bad")

    def test_category(self):
        self.assertIsNone(category(["ok", ["a"]], ["ok", ["a"]]))
        self.assertEqual(category(["ok", ["a"]], ["ok", ["b"]]), "output")
        self.assertEqual(category(["ok", ["a"]], ["error", "ParseError", ""]), "rejects")
        self.assertEqual(category(["error", "ParseError", "x"], ["error", "ParseError", "y"]), "message")

    def test_private_corpus(self):
        from sqlglot.dialects.dialect import Dialect

        tokenizers = {d: Dialect.get_or_raise(d).tokenize for d in ("tsql", "duckdb")}
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            (root / "tsql").mkdir()
            (root / "tsql/made_up.sql").write_text("SELECT ';' AS a; -- c;\nSELECT 2;\n")
            (root / "duckdb_made_up.sql").write_text("SELECT 'open")
            found = [case for _, case in private_cases(root, ["tsql", "duckdb"], tokenizers)]
        identity = [(case[2], case[1]) for case in found if case[0] == "identity"]
        self.assertEqual(
            identity, [("duckdb", "SELECT 'open"), ("tsql", "SELECT ';' AS a"), ("tsql", "-- c;\nSELECT 2")]
        )

    def test_private_corpus_stays_outside_the_repository(self):
        with self.assertRaises(SystemExit):
            outside_repository(pathlib.Path(__file__).parent / "new.jsonl")


if __name__ == "__main__":
    unittest.main()
