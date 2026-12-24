"""DAX to SQL: the table functions of sqlglot/parsers/dax.py, with and without a schema."""

import unittest

from parity import Differences, ferrosql, outcome, sqlglot

SCHEMA = {
    "Sales": {"Amount": "double", "Qty": "int", "Region": "text", "CustomerId": "int", "Date": "date"},
    "Customer": {"CustomerId": "int", "Name": "text", "Region": "text", "Plan": "text"},
}

SCALARS = [
    "Sales[Amount] > 100", "[Revenue] > 1", "SUM(Sales[Amount]) > 1", "CALCULATE([Revenue]) > 0",
    "CALCULATE([Revenue] + 1, Sales[Qty] > 1) > 0", "CALCULATE(SUM(Sales[Amount])) > 0",
    "CALCULATE(Sales[Amount] + 1) > 0", "FOO([Revenue]) > 0", "Customer[Name] = \"a\"",
    "Sales[Margin] > 0", "Amount > 0", "COUNTROWS(Sales) > 0", "ISBLANK(Sales[Qty] > 1)",
    "Sales[Region] IN {\"a\", \"b\"}", "AND(TRUE(), OR(FALSE, Sales[Qty] = 1))",
    "MAX(Sales[Qty], 1) > MIN(Sales[Qty], 2)", "DIVIDE(Sales[Amount], Sales[Qty], 0) > 1",
    "DISTINCTCOUNT(Sales[Qty]) > COUNTA(Sales[Qty])", "Sales[Date] > DATE(99, 1, 1)",
    "Sales[Region] & \"x\" & BLANK() = \"ax\"", "SUMX(Sales, Sales[Amount]) > 0",
]

TABLES = [
    "Sales", "'Customer'", "Unknown", "FOO(Sales)", "{(1, \"a\"), (2, BLANK())}",
    "VALUES(Sales[Region])", "DISTINCT(Sales[Region])", "VALUES(Sales)", "DISTINCT(Sales)",
    "DISTINCT(VALUES(Sales[Region]))", "DISTINCT(TOPN(2, Sales, Sales[Amount]))",
    "KEEPFILTERS(VALUES(Sales[Region]))", "SAMPLEAXISWITHLOCALMINMAX(10, Sales)",
    "FILTER(Sales, Sales[Amount] > 1)", "FILTER(VALUES(Sales[Region]), [Revenue] > 1)",
    "SUMMARIZE(Sales, Sales[Region])", "SUMMARIZE(Sales, Sales[Region], \"m\", [Revenue])",
    "SUMMARIZE(Sales, Customer[Region], Customer[Name], \"m\", SUM(Sales[Amount]))",
    "SELECTCOLUMNS(Sales, \"a\", Sales[Amount], \"b\", Sales[Qty] + 1)",
    "SELECTCOLUMNS(Sales, \"Customer[Plan]\", Customer[Plan], \"t\", [Revenue])",
    "SELECTCOLUMNS(FOO(Sales), \"a\", [x])",
    "ADDCOLUMNS(VALUES(Sales[Region]), \"m\", [Revenue])",
    "ADDCOLUMNS(Sales, \"d\", Sales[Amount] * 2)", "ADDCOLUMNS(FOO(Sales), \"d\", 1)",
    "ADDCOLUMNS(SUMMARIZE(Sales, Sales[Region]), \"m\", SUM(Sales[Amount]), \"n\", [Revenue])",
    "SUMMARIZECOLUMNS(Sales[Region], \"m\", [Revenue])",
    "SUMMARIZECOLUMNS(Sales[Region], Customer[Region], \"m\", SUM(Sales[Amount]))",
    "SUMMARIZECOLUMNS(Sales[Region], FILTER(VALUES(Sales[Qty]), Sales[Qty] > 1), \"m\", IGNORE([Revenue]))",
    "SUMMARIZECOLUMNS(ROLLUPADDISSUBTOTAL(Sales[Region], \"t\", ROLLUPGROUP(Sales[Qty], Sales[Date]), \"u\"), \"m\", [Revenue])",
    "SUMMARIZECOLUMNS(Sales[Region], TREATAS({\"a\", BLANK()}, Sales[Region]), \"m\", [Revenue])",
    "SUMMARIZECOLUMNS(Sales[Region], TOPN(3, VALUES(Sales[Qty]), Sales[Qty]), \"m\", [Revenue])",
    "ROW(\"m\", [Revenue], \"n\", COUNTROWS(Sales))", "ROW(\"m\", SUMX(Sales, Sales[Amount]))",
    "TOPN(3, Sales, Sales[Amount])", "TOPN(3, Sales, Sales[Amount], ASC, Sales[Qty], 0)",
    "TOPN(3, Sales, Sales[Amount], 1, Sales[Qty], FALSE)",
    "TOPN(3, SUMMARIZECOLUMNS(Sales[Region], \"m\", [Revenue]), [m])",
    "TOPN(2, TOPN(3, Sales, Sales[Amount]), Sales[Qty])", "TOPN(3, ADDCOLUMNS(VALUES(Sales[Region]), \"m\", [Revenue]), [Revenue])",
    "TREATAS({(\"a\", 1), (BLANK(), 2)}, Sales[Region], Sales[Qty])",
    "TREATAS(VALUES(Customer[Region]), Sales[Region])", "TREATAS(FOO(x), Sales[Region])",
    "NATURALLEFTOUTERJOIN(Sales, Customer)", "NATURALLEFTOUTERJOIN(FOO(x), Sales)",
    "NATURALLEFTOUTERJOIN(VALUES(Sales[Region]), VALUES(Customer[Name]))",
    "NATURALLEFTOUTERJOIN(SELECTCOLUMNS(Sales, \"r\", Sales[Region]), SELECTCOLUMNS(Sales, \"r\", Sales[Region]))",
    "SUBSTITUTEWITHINDEX(Sales, \"i\", VALUES(Sales[Region]), Sales[Region], ASC)",
    "SUBSTITUTEWITHINDEX(FOO(x), \"i\", FOO(y), [a])",
    "FILTER(SUMMARIZECOLUMNS(Sales[Region], \"m\", [Revenue]), [m] > 1 && [m] < 9)",
    "FILTER(TOPN(3, Sales, Sales[Amount]), Sales[Qty] > 1)",
    "FILTER(SELECTCOLUMNS(Sales, \"a\", Sales[Amount]), [a] > 1 || [Revenue] > 2)",
]

TEMPLATES = [
    "EVALUATE {t}",
    "EVALUATE {t} ORDER BY Sales[Region] DESC, [m]",
    "DEFINE VAR __T = {t} EVALUATE __T",
    "DEFINE VAR __T = {t} EVALUATE NATURALLEFTOUTERJOIN(__T, __T)",
    "DEFINE VAR __T = {t} EVALUATE SUMMARIZECOLUMNS(Sales[Region], __T, \"m\", [Revenue])",
    "DEFINE VAR __T = {t} EVALUATE FILTER(__T, Sales[Amount] > 1) EVALUATE TOPN(1, __T)",
    "EVALUATE ADDCOLUMNS({t}, \"z\", [Revenue])",
    "EVALUATE SUMMARIZE({t}, Sales[Region])",
]

# iterations, sorts given twice, CALCULATE outside a measure and filters over computed columns
QUERIES = [
    *[f"EVALUATE ROW(\"a\", {f}(Sales, Sales[Amount]), \"b\", {f}(FILTER(Sales, Sales[Qty] > 1), Sales[Qty]))" for f in ("AVERAGEX", "COUNTX", "MAXX", "MINX", "SUMX")],
    *[f"EVALUATE TOPN(2, Sales, Sales[Amount], {d})" for d in ("-1", "-0", "1.0", "2", "Sales[Qty]", "\"x\"")],
    "EVALUATE TOPN(3, Sales, Sales[Amount]) ORDER BY Sales[Amount] DESC", "EVALUATE TOPN(3, Sales, Sales[Amount]) ORDER BY Sales[Qty] DESC",
    "EVALUATE TOPN(3, Sales, [Revenue]) ORDER BY [Revenue] DESC", "EVALUATE FILTER(Sales, CALCULATE(Sales[Amount]) > 0)",
    "EVALUATE TOPN(3, Sales, CALCULATE(Sales[Amount]))", "EVALUATE FILTER(SUMMARIZECOLUMNS(Sales[Region], \"m\", [Revenue] + 1, \"n\", [Revenue] > 1), [m] > 0 && [n])",
    "EVALUATE FILTER(SUMMARIZECOLUMNS(Sales[Region], \"m\", [Revenue] + 1), [m] * 2 > 0)", "EVALUATE SUMMARIZECOLUMNS(Sales[Region], FILTER(VALUES(Sales[Qty]), Sales[Qty] > 1 && Sales[Qty] < 9), \"m\", [Revenue])",
    "EVALUATE", "DEFINE VAR x", "DEFINE VAR x = EVALUATE Sales", "DEFINE VAR = 1", "EVALUATE Sales x y",
    "DEFINE FOO EVALUATE Sales", "DEFINE VAR x = 1 SELECT 1", "EVALUATE Sales; EVALUATE Customer;",
    "EVALUATE FILTER(Sales)", "EVALUATE TOPN(1)", "EVALUATE Sales[Region] IN {1", "SELECT 1",
    "DEFINE VAR r = [Revenue] VAR c = COUNTROWS(Sales) EVALUATE ROW(\"a\", r + 1, \"b\", c, \"d\", r)",
    "DEFINE VAR k = 1 + 2 EVALUATE FILTER(Sales, Sales[Qty] > k)",
    "DEFINE VAR r = [Revenue] EVALUATE FILTER(Sales, Sales[Qty] > r)",
    "EVALUATE ROW(\"a\", COUNTROWS(FILTER(Sales, Sales[Qty] > 1)))", "EVALUATE ROW(\"a\", COUNTROWS())",
]


# tables and columns that only mean something with a schema
SCHEMA_TABLES = [
    "SALES", "ADDCOLUMNS(Sales, \"t\", [Revenue], \"c\", Customer[Name])", "SELECTCOLUMNS(Sales, \"a\", sales[amount], \"c\", Customer[Name])",
    "FILTER(Sales, Customer[Margin] > 1 && Sales[Amount] > 0)", "FILTER(Sales, Customer[Name] = \"a\")", "FILTER(Sales, Other[x] > 1)",
    "NATURALLEFTOUTERJOIN(Customer, Sales)", "TREATAS(Customer, Sales[Region])", "TOPN(2, Sales, [Revenue], ASC)",
    "SUBSTITUTEWITHINDEX(Sales, \"i\", Customer, Customer[Name])", "SUMMARIZE(Sales, sales[REGION], \"m\", [Revenue])",
]


def tree(package, sql, into, schema):
    kwargs = {"read": "dax", "schema": schema}
    if into:
        kwargs["into"] = getattr(package.expressions, into)
    parsed = package.parse_one(sql, **kwargs)
    return repr(parsed), parsed.sql()


class TestDax(Differences, unittest.TestCase):
    def compare(self, sql, schemas=(None,)):
        for schema in schemas:
            for write in (None, "duckdb"):
                expected = outcome(sqlglot.transpile, sql, read="dax", write=write, schema=schema)
                got = outcome(ferrosql.transpile, sql, read="dax", write=write, schema=schema)
                self.check((sql, bool(schema), write), expected, got)

    def test_queries(self):
        for template in TEMPLATES:
            for table in TABLES:
                self.compare(template.format(t=table))

    def test_scalars(self):
        for scalar in SCALARS:
            for table in ("Sales", "VALUES(Sales[Region])", "SUMMARIZECOLUMNS(Sales[Region], \"m\", [Revenue])"):
                self.compare(f"EVALUATE FILTER({table}, {scalar})")
            self.compare(f"EVALUATE ADDCOLUMNS(VALUES(Sales[Region]), \"m\", {scalar})")
            self.compare(f"DEFINE VAR v = {scalar} EVALUATE ROW(\"m\", v)")

    def test_schema(self):
        for template in TEMPLATES:
            for table in TABLES + SCHEMA_TABLES:
                self.compare(template.format(t=table), (SCHEMA,))
        for scalar in SCALARS:
            for table in ("Sales", "'SALES'", "VALUES(Sales[Region])", "SUMMARIZECOLUMNS(Sales[Region], \"m\", [Revenue])"):
                self.compare(f"EVALUATE FILTER({table}, {scalar})", (SCHEMA,))
                self.compare(f"EVALUATE ADDCOLUMNS({table}, \"m\", {scalar})", (SCHEMA,))
        for sql in QUERIES:
            self.compare(sql, (SCHEMA, {}))

    def test_schema_parse(self):
        nested = {"db": {"Sales": {"Amount": "double"}}}
        for sql in ("EVALUATE Sales", "EVALUATE ADDCOLUMNS(Sales, \"d\", sales[AMOUNT] + 1)", "SELECT 1"):
            for schema in (SCHEMA, nested, {"Sales": {}}):
                for into in (None, "Select", "Expression"):
                    expected = outcome(tree, sqlglot, sql, into, schema)
                    self.check((sql, str(schema), into), expected, outcome(tree, ferrosql, sql, into, schema))

    def test_statements(self):
        for sql in QUERIES:
            self.compare(sql)


if __name__ == "__main__":
    unittest.main()
