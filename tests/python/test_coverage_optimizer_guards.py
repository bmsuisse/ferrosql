"""Bindings only ferrosql has: its private entry points and re-entrancy guards."""

import unittest

import ferrosql
from ferrosql import expressions as exp
from ferrosql.optimizer.scope import traverse_scope
from ferrosql.schema import MappingSchema


class TestGuards(unittest.TestCase):
    def test_unknown_rule(self):
        with self.assertRaises(ValueError):
            exp._tree_rule("nothing", ferrosql.parse_one("SELECT 1"))

    def test_scope_of_a_changed_tree(self):
        tree = ferrosql.parse_one("WITH c AS (SELECT 1 AS a) SELECT (SELECT a FROM c) FROM c")
        scopes = traverse_scope(tree)
        tree.set("with_", None)
        tree.set("expressions", [exp.Literal.number(1)])
        tree.set("from_", None)
        # a lazy attribute of a scope which no longer exists is an error, not a crash
        with self.assertRaisesRegex(ValueError, "the scope is gone"):
            for scope in scopes:
                self.assertIsNotNone(scope.references)

    def test_mapping_of_data_types(self):
        schema = MappingSchema({"x": {"a": exp.DataType.build("int")}}, normalize=False)
        self.assertEqual(schema.mapping["x"]["a"], exp.DataType.build("int"))
        self.assertIsNone(schema.find(exp.to_table("y"), raise_on_missing=False))


if __name__ == "__main__":
    unittest.main()
