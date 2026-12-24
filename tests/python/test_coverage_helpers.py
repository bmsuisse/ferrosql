"""helper.py, transforms.py and user overrides of the generator, against sqlglot."""

import copy
import importlib
import unittest

from parity import Differences, ferrosql, outcome, sqlglot  # noqa: F401

PACKAGES = ("sqlglot", "ferrosql")

STRINGS = [
    "", "1", "-1", "+1", " 2 ", "1_000", "1__0", "1.5", "1e3", "nan", "inf", "-Infinity", "0x1", "abc", "١",
    "9" * 50, "2024-01-01", "2024-13-01", "20240101", "2024-W01", "2024-W01-1", "2024W537", "2015-W53-7",
    "2024-01-01T10", "2024-01-01 10:11", "2024-01-01T101112", "2024-01-01 10:11:12.123456789", "2024-01-01 10:11:12,5",
    "2024-01-01T10:11:12Z", "2024-01-01T10:11:12+01:00", "2024-01-01T10:11:12-0130", "2024-01-01T10:11:12+01:00:30.5",
    "2024-01-01T10:11:12+99", "2024-01-01T25:00", "2024-01-01T10:61", "2024-01-01Txx", "0000-01-01", "9999-12-31",
    "2023-02-29", "2024-0101", "202401-01", "2024-01-01T10:11:", "2024-01-01T1011:12", "2024-01-01T10:11:12+",
]

HELPERS = {
    "is_int": [(s,) for s in STRINGS],
    "is_float": [(s,) for s in STRINGS],
    "is_iso_date": [(s,) for s in STRINGS],
    "is_iso_datetime": [(s,) for s in STRINGS],
    "to_int": [(s,) for s in STRINGS],
    "find_new_name": [(["a", "a_2", "a_3"], "a"), ([], "a")],
    "split_num_words": [("a.b.c", ".", 2), ("a.b", ".", 4, False), ("a.b.c", ".", 1)],
    "merge_ranges": [([(1, 3), (2, 6), (8, 9)],), ([],), ([(1.5, 2.0), (1.0, 1.6)],), ([("a", "c"), ("b", "d")],)],
    "dict_depth": [({},), ({"a": {}},), ({"a": {"b": 1}},), (1,)],
    "tsort": [({"a": {"b"}, "b": {"c"}},), ({"a": {"b"}, "b": {"a"}},), ({},)],
    "flatten": [([[1, [2, (3, "ab")]], {4}],)],
    "is_iterable": [([1],), ("a",), (b"a",), (1,)],
}

SQL = [
    "SELECT EXPLODE(x) FROM t", "SELECT EXPLODE(x) AS y, POSEXPLODE(z) AS (p, v) FROM t", "SELECT POSEXPLODE(x), EXPLODE(y) FROM t",
    "SELECT EXPLODE_OUTER(x) FROM t", "SELECT * FROM UNNEST([1, 2]) AS t(a)", "SELECT * FROM t CROSS JOIN UNNEST(x, y) AS u(a, b)",
    "SELECT * FROM t LEFT JOIN UNNEST(x) WITH ORDINALITY AS u(a) ON TRUE", "SELECT * FROM t, UNNEST(GENERATE_SERIES(1, 3)) AS u",
    "SELECT * FROM UNNEST(GENERATE_DATE_ARRAY('2020-01-01', '2020-02-01', INTERVAL 1 WEEK)) AS d",
    "SELECT DISTINCT ON (a) a, b FROM t ORDER BY a, b", "SELECT a FROM t QUALIFY ROW_NUMBER() OVER (ORDER BY a) = 1",
    "SELECT * FROM a FULL OUTER JOIN b ON a.id = b.id", "SELECT * FROM a SEMI JOIN b ON a.id = b.id", "SELECT * FROM a ANTI JOIN b ON a.id = b.id",
    "SELECT * FROM a, b WHERE a.id = b.id (+)", "SELECT SUM(a) OVER w FROM t WINDOW w AS (PARTITION BY b)",
    "SELECT PERCENTILE_CONT(0.5) WITHIN GROUP (ORDER BY x) FROM t", "SELECT PERCENTILE_CONT(x, 0.5) FROM t",
    "WITH t AS (SELECT 1 UNION ALL SELECT 2 FROM t) SELECT * FROM t", "SELECT * FROM (WITH y AS (SELECT 1) SELECT * FROM y) AS z",
    "SELECT STRUCT(x AS a, y, 1 AS b)", "SELECT CAST(a AS DECIMAL(10, 2)), CAST(b AS VARCHAR(3))", "SELECT t.a, u.b.c FROM t, u",
    "CREATE TABLE t (a INT UNIQUE, b INT, UNIQUE (b)) PARTITIONED BY (c INT)", "CREATE TABLE t (a INT, c TEXT) PARTITIONED BY (c)",
    "CREATE TEMPORARY TABLE t AS SELECT 1", "SELECT a = ANY(SELECT b FROM u), 1 = ANY(x) FROM t",
    "SELECT * FROM t PIVOT (SUM(t.a) FOR t.b IN ('x'))", "SELECT 1 WHERE a AND b = 1 OR 0", "SELECT CAST(0 AS TIMESTAMP), CAST('epoch' AS TIMESTAMP)",
    "WITH t(a) AS (SELECT 1) SELECT * FROM t", "SELECT 1",
]

TRANSFORMS = [
    "any_to_exists", "ctas_with_tmp_tables_to_create_tmp_view", "eliminate_distinct_on", "eliminate_full_outer_join",
    "eliminate_join_marks", "eliminate_qualify", "eliminate_semi_and_anti_joins", "eliminate_window_clause", "ensure_bools",
    "epoch_cast_to_ts", "explode_projection_to_unnest", "inherit_struct_field_names", "move_ctes_to_top_level",
    "move_partitioned_by_to_schema_columns", "move_schema_columns_to_partitioned_by", "pushdown_alias_column_names",
    "remove_precision_parameterized_types", "remove_unique_constraints", "remove_within_group_for_percentiles",
    "struct_kv_to_alias", "unnest_generate_date_array_using_recursive_cte", "unnest_generate_series", "unnest_to_explode",
    "unnest_with_offset", "unqualify_columns", "unqualify_pivot_fields", "unqualify_unnest",
    "add_recursive_cte_column_names", "add_within_group_for_percentiles",
]


# Known differences (handoff/coverage.md): asserted to still differ, so a fix removes them from here.
KNOWN_HELPERS = {
    ("is_int", "١"), ("is_float", "١"), ("to_int", "١"), ("to_int", "9" * 50),
    ("merge_ranges", "[(1.5, 2.0), (1.0, 1.6)]"), ("merge_ranges", "[('a', 'c'), ('b', 'd')]"),
}
KNOWN_TRANSFORMS = {
    ("explode_projection_to_unnest", "SELECT EXPLODE(x) AS y, POSEXPLODE(z) AS (p, v) FROM t", ""),
    ("explode_projection_to_unnest", "SELECT POSEXPLODE(x), EXPLODE(y) FROM t", ""),
}


def helper(package, name, args):
    # a copy: tsort empties its argument
    result = getattr(importlib.import_module(f"{package}.helper"), name)(*copy.deepcopy(args))
    return list(result) if name == "flatten" else result


def transformed(package, name, sql, read):
    module = importlib.import_module(package)
    function = getattr(importlib.import_module(f"{package}.transforms"), name)
    if name == "explode_projection_to_unnest":
        function = function(1)
    return function(module.parse_one(sql, read=read)).sql(read)


def generator_class(package):
    module = importlib.import_module(package)
    exp = module.expressions
    base = module.Dialect

    class Custom(base):
        class Generator(base.generator_class):
            TRANSFORMS = {**base.generator_class.TRANSFORMS, exp.Column: lambda self, e: f"<{self.sql(e.this)}>"}

            def literal_sql(self, expression):
                return "[" + super().literal_sql(expression) + "]"

            def add_sql(self, e):
                return self.func("ADD", e.this, None, e.expression)

            def sub_sql(self, e):
                return self.expressions(e, sqls=[e.this, e.expression], flat=True)

            def mul_sql(self, e):
                return self.format_args(e.this, e.expression)

            def neg_sql(self, e):
                self.unsupported("no minus")
                return self.sql(None) + self.sql("x") + self.sql(e.this)

            def div_sql(self, e):
                raise ValueError("boom")

    return Custom


def custom(package, sql):
    return importlib.import_module(package).parse_one(sql).sql(dialect=generator_class(package))


class TestHelpers(Differences, unittest.TestCase):
    def test_helper(self):
        for name, calls in HELPERS.items():
            for args in calls:
                expected, got = outcome(helper, "sqlglot", name, args), outcome(helper, "ferrosql", name, args)
                if (name, str(args[0])) in KNOWN_HELPERS:
                    self.assertNotEqual(got, expected, (name, args))
                else:
                    self.check((name, args), expected, got)

    def test_transforms(self):
        for name in TRANSFORMS:
            for sql in SQL:
                for read in ("", "hive", "presto"):
                    expected = outcome(transformed, "sqlglot", name, sql, read)
                    got = outcome(transformed, "ferrosql", name, sql, read)
                    if (name, sql, read) in KNOWN_TRANSFORMS:
                        self.assertNotEqual(got, expected, (name, sql))
                    else:
                        self.check((name, sql, read), expected, got)

    def test_custom_generator(self):
        for sql in ("SELECT a, 1, 'x'", "SELECT a + b", "SELECT a / b", "SELECT a * b", "SELECT -a", "SELECT a - b"):
            expected, got = outcome(custom, "sqlglot", sql), outcome(custom, "ferrosql", sql)
            # Known: the generator handed to overrides lacks super().literal_sql, format_args and
            # unsupported, and its expressions() does not take sqlglot's arguments.
            if sql in ("SELECT a, 1, 'x'", "SELECT a - b", "SELECT a * b", "SELECT -a"):
                self.assertNotEqual(got, expected, sql)
            else:
                self.check(sql, expected, got)


if __name__ == "__main__":
    unittest.main()
