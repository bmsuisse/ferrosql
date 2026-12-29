"""Tests of the installed package. Run by run.py in a venv that holds ferrosql and nothing else."""

import copy
import importlib
import importlib.metadata
import importlib.util
import pathlib
import pickle
import sys
import unittest

import ferrosql
from ferrosql import expressions as exp

SUBMODULES = """dialects diff executor executor.python executor.table expressions generators helper
jsonpath lineage optimizer optimizer.annotate_types optimizer.qualify optimizer.scope
optimizer.simplify parsers planner schema serde transforms trie""".split()


class Installed(unittest.TestCase):
    def test_comes_from_the_venv(self):
        self.assertTrue(pathlib.Path(ferrosql.__file__).is_relative_to(sys.prefix))

    def test_python_files_come_compiled(self):
        # from the installed files, not the text built into the extension
        method = next(value for value in vars(exp.Expr).values() if hasattr(value, "__code__"))
        file = pathlib.Path(method.__code__.co_filename)
        self.assertEqual(file, pathlib.Path(ferrosql.__file__).parent / "_code" / "expressions.py")

    def test_no_sqlglot(self):
        self.assertIsNone(importlib.util.find_spec("sqlglot"))
        top = {path.parts[0] for path in importlib.metadata.files("ferrosql")}
        # `..` is the `ferrosql` command, installed beside the interpreter
        self.assertEqual({name for name in top if "dist-info" not in name}, {"..", "ferrosql", "ferrosql-stubs"})
        self.assertTrue(list(pathlib.Path(sys.prefix).glob("*/ferrosql*")))

    def test_parse_and_transpile(self):
        self.assertEqual(
            ferrosql.transpile("SELECT TOP 5 name FROM users", read="tsql", write="postgres"),
            ["SELECT name FROM users LIMIT 5"],
        )
        tree = ferrosql.parse_one("SELECT IFNULL(a, 0) FROM t", read="mysql")
        self.assertIsInstance(tree, exp.Select)
        self.assertEqual(tree.sql("postgres"), "SELECT COALESCE(a, 0) FROM t")
        self.assertEqual(len(ferrosql.parse("SELECT 1; SELECT 2")), 2)

    def test_submodules(self):
        for name in SUBMODULES:
            with self.subTest(name):
                importlib.import_module(f"ferrosql.{name}")
        from ferrosql.optimizer import optimize

        tree = ferrosql.parse_one("SELECT a FROM t")
        self.assertEqual(
            optimize(tree, schema={"t": {"a": "INT"}}).sql(), 'SELECT "t"."a" AS "a" FROM "t" AS "t"'
        )

    def test_mutation(self):
        tree = ferrosql.parse_one("SELECT a FROM t")
        other = tree.copy()
        other.expressions[0].replace(exp.column("z"))
        other = other.where("b > 1")
        self.assertEqual(other.sql(), "SELECT z FROM t WHERE b > 1")
        self.assertEqual(tree.sql(), "SELECT a FROM t")
        tree.set("expressions", [exp.column("y")])
        self.assertEqual(tree.sql(), "SELECT y FROM t")
        for again in (copy.deepcopy(tree), pickle.loads(pickle.dumps(tree))):
            self.assertEqual(again, tree)

    def test_exceptions(self):
        with self.assertRaises(ferrosql.ParseError) as caught:
            ferrosql.parse_one("SELECT (")
        self.assertIsInstance(caught.exception, ferrosql.SqlglotError)
        self.assertEqual(caught.exception.errors[0]["line"], 1)
        with self.assertRaises(ferrosql.TokenError):
            ferrosql.parse_one("SELECT '")

    def test_metadata(self):
        metadata = importlib.metadata.metadata("ferrosql")
        self.assertEqual(metadata["Name"], "ferrosql")
        self.assertEqual(metadata["Requires-Python"], ">=3.10")
        self.assertEqual(metadata["License-Expression"], "MIT")
        web = "crates/ferrosql-lineage/web"
        files = ["LICENSE", "NOTICE", f"{web}/LICENSE-APACHE-2.0", f"{web}/src/THIRD-PARTY.txt"]
        self.assertEqual(metadata.get_all("License-File"), files)
        self.assertIsNone(importlib.metadata.requires("ferrosql"))


if __name__ == "__main__":
    unittest.main()
