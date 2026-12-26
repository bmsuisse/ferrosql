"""Seeded random queries over three small tables with NULLs and duplicates."""

import collections
import random

import duckdb

SCHEMA = {
    "t": {"a": "INT", "b": "INT", "s": "VARCHAR"},
    "u": {"a": "INT", "c": "INT", "s": "VARCHAR"},
    "v": {"b": "INT", "c": "INT"},
}


def data(seed):
    r = random.Random(seed)

    def value(kind):
        if r.random() < 0.15:
            return None
        return r.choice(["x", "y", "xy", ""]) if kind == "VARCHAR" else r.randint(-2, 3)

    return {
        table: [{column: value(kind) for column, kind in columns.items()} for _ in range(r.randint(0, 7))]
        for table, columns in SCHEMA.items()
    }


def bag(rows):
    def norm(value):
        if isinstance(value, bool) or value is None or isinstance(value, str):
            return value
        return round(float(value), 6)

    return collections.Counter(tuple(norm(value) for value in row) for row in rows)


class Query:
    def __init__(self, seed, omit=()):
        self.omit = set(omit)
        self.r = random.Random(seed)
        self.n = 0

    def choice(self, options):
        return self.r.choice([option for option in options if option not in self.omit])

    def alias(self, table):
        self.n += 1
        return f"{table}{self.n}"

    def ints(self, scope):
        return [f"{alias}.{column}" for alias, table in scope for column, kind in SCHEMA[table].items() if kind == "INT"]

    def scalar(self, scope, depth=0):
        r = self.r
        column = r.choice(self.ints(scope))
        if depth > 1:
            return column
        return r.choice(
            [
                lambda: column,
                lambda: column,
                lambda: str(r.randint(-2, 3)),
                lambda: f"({self.scalar(scope, depth + 1)} {r.choice('+-*')} {self.scalar(scope, depth + 1)})",
                lambda: f"COALESCE({column}, {self.scalar(scope, depth + 1)})",
                lambda: f"CASE WHEN {self.predicate(scope, depth + 1)} THEN {column} ELSE {self.scalar(scope, 2)} END",
                lambda: column if "NULLIF" in self.omit else f"NULLIF({column}, {r.randint(-1, 2)})",
                lambda: f"ABS({column})",
                lambda: column if "negation" in self.omit else f"-({self.scalar(scope, depth + 1)})",
            ]
        )()

    def predicate(self, scope, depth=0):
        r = self.r
        x, y = r.choice(self.ints(scope)), r.choice(self.ints(scope))
        simple = [
            lambda: f"{x} {r.choice(['=', '<>', '<', '<=', '>', '>='])} {y}",
            lambda: f"{x} {r.choice(['=', '<', '>'])} {r.randint(-2, 3)}",
            lambda: f"{x} IS {r.choice(['', 'NOT '])}NULL",
            lambda: f"{x} <> {y}" if "DISTINCT FROM" in self.omit else f"{x} IS {r.choice(['', 'NOT '])}DISTINCT FROM {y}",
            lambda: f"{x} {r.choice(['', 'NOT '])}IN ({r.randint(-2, 3)}, {r.choice(['NULL', '0', y])})",
            lambda: f"{x} {r.choice(['', 'NOT '])}BETWEEN {r.randint(-2, 1)} AND {y}",
        ]
        if depth > 1:
            return r.choice(simple)()
        nested = [
            lambda: f"({self.predicate(scope, depth + 1)} OR {self.predicate(scope, depth + 1)})",
            lambda: f"({self.predicate(scope, depth + 1)} AND {self.predicate(scope, depth + 1)})",
            lambda: f"NOT ({self.predicate(scope, depth + 1)})",
            lambda: self.subquery(scope, x, depth + 1),
        ]
        return r.choice(simple + nested)()

    def subquery(self, scope, x, depth):
        r = self.r
        table = r.choice(list(SCHEMA))
        inner = [(self.alias(table), table)]
        source = f"{table} AS {inner[0][0]}"
        column = r.choice(self.ints(inner))
        where = self.predicate(inner, 2)
        if r.random() < 0.7:
            correlation = f"{r.choice(self.ints(inner))} {r.choice(['=', '=', '<', '<>'])} {r.choice(self.ints(scope))}"
            where = f"{correlation} {r.choice(['AND', 'AND', 'OR'])} {where}"
        negate = r.choice(["", "NOT "])
        return r.choice(
            [
                f"{negate}EXISTS (SELECT 1 FROM {source} WHERE {where})",
                f"{x} {negate}IN (SELECT {column} FROM {source} WHERE {where})",
                f"{x} > (SELECT {r.choice(['MIN', 'MAX', 'SUM', 'COUNT', 'AVG'])}({column}) FROM {source} WHERE {where})",
                f"{x} IN (SELECT {column} FROM {source} WHERE {where})"
                if "quantified" in self.omit
                else f"{x} = {r.choice(['ANY', 'ALL'])} (SELECT {column} FROM {source} WHERE {where})",
            ]
        )

    def sources(self):
        r = self.r
        table = r.choice(list(SCHEMA))
        scope = [(self.alias(table), table)]
        sql = f"{table} AS {scope[0][0]}"
        for _ in range(r.choice([0, 1, 1, 2, 3])):
            table = r.choice(list(SCHEMA))
            new = (self.alias(table), table)
            kind = self.choice(["JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN", "CROSS JOIN", "SEMI JOIN", "ANTI JOIN"])
            source = f"{table} AS {new[0]}"
            if r.random() < 0.25:
                columns = ", ".join(SCHEMA[table])
                source = f"(SELECT {columns} FROM {table} WHERE {self.predicate([(table, table)], 1)}) AS {new[0]}"
            if kind == "CROSS JOIN":
                sql += f" CROSS JOIN {source}"
            else:
                left = r.choice(self.ints(scope))
                on = f"{left} = {r.choice(self.ints([new]))}"
                if r.random() < 0.5:
                    on = r.choice(
                        [
                            f"{on} OR {self.predicate(scope + [new], 1)}",
                            f"{on} AND {self.predicate(scope + [new], 1)}",
                            f"({on} AND {self.predicate([new], 2)}) OR ({left} = {r.choice(self.ints([new]))})",
                            self.predicate(scope + [new], 1),
                        ]
                    )
                sql += f" {kind} {source} ON {on}"
            if kind not in ("SEMI JOIN", "ANTI JOIN"):
                scope.append(new)
        return sql, scope

    def select(self, width, depth=0):
        r = self.r
        sql, scope = self.sources()
        where = f" WHERE {self.predicate(scope)}" if r.random() < 0.6 else ""
        shape = self.choice(["plain", "plain", "distinct", "group", "window", "scalar"])
        if shape == "group" and "grouped join" in self.omit and len(scope) > 1:
            shape = "plain"
        if shape == "group":
            key = r.choice(self.ints(scope))
            aggregates = [
                f"{r.choice(['SUM', 'MIN', 'MAX', 'COUNT', 'AVG'])}({r.choice(['', 'DISTINCT '])}{self.scalar(scope)})"
                for _ in range(width - 1)
            ]
            having = r.choice(["", "", f" HAVING COUNT(*) > {r.randint(0, 2)}"])
            columns = ", ".join(f"{e} AS c{i}" for i, e in enumerate([key] + aggregates))
            return f"SELECT {columns} FROM {sql}{where} GROUP BY {key}{having}"
        columns = [self.scalar(scope) for _ in range(width)]
        if shape == "window":
            partition, order = r.choice(self.ints(scope)), r.choice(self.ints(scope))
            x = r.choice(self.ints(scope))
            columns[-1] = r.choice(
                [
                    f"SUM({x}) OVER (PARTITION BY {partition} ORDER BY {order})",
                    f"COUNT({x}) OVER (PARTITION BY {partition})",
                    f"RANK() OVER (PARTITION BY {partition} ORDER BY {order} DESC)",
                    f"MIN({x}) OVER (ORDER BY {order} RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)",
                    f"DENSE_RANK() OVER (ORDER BY {order} NULLS FIRST)",
                    f"MAX({x}) OVER ()",
                ]
            )
        if shape == "scalar":
            table = r.choice(list(SCHEMA))
            inner = [(self.alias(table), table)]
            columns[-1] = (
                f"(SELECT {r.choice(['MIN', 'MAX', 'SUM', 'COUNT'])}({r.choice(self.ints(inner))}) FROM {table} AS "
                f"{inner[0][0]} WHERE {r.choice(self.ints(inner))} = {r.choice(self.ints(scope))})"
            )
        distinct = "DISTINCT " if shape == "distinct" else ""
        columns = ", ".join(f"{e} AS c{i}" for i, e in enumerate(columns))
        return f"SELECT {distinct}{columns} FROM {sql}{where}"

    def query(self):
        r = self.r
        width = r.randint(1, 3)
        kind = r.choice(["select", "select", "select", "setop", "cte", "derived", "limit"])
        names = ", ".join(f"c{i}" for i in range(width))
        if kind == "setop":
            op = r.choice(["UNION", "UNION ALL", "INTERSECT", "EXCEPT", "INTERSECT ALL", "EXCEPT ALL"])
            left = self.select(width)
            self.n = 0  # both sides use the same aliases
            sql = f"{left} {op} {self.select(width)}"
            if r.random() < 0.3:
                sql = f"SELECT * FROM ({sql}) AS q WHERE c0 > 0"
            return sql
        if kind == "cte":
            reuse = r.choice([f"SELECT {names} FROM w WHERE c0 IS NOT NULL", "SELECT x.c0 FROM w AS x JOIN w AS y ON x.c0 = y.c0"])
            return f"WITH w AS ({self.select(width)}) {reuse}"
        if kind == "derived":
            where = r.choice(["c0 > 0", "c0 IS NULL", "c0 = 1 OR c0 = 2", "NOT c0 < 0"])
            outer = r.choice(["DISTINCT c0", names, "COUNT(*), SUM(c0)", "c0 AS k, c0 + 1 AS l"])
            return f"SELECT {outer} FROM ({self.select(width)}) AS q WHERE {where}"
        if kind == "limit":
            order = ", ".join(f"c{i} {r.choice(['ASC', 'DESC'])} NULLS {r.choice(['FIRST', 'LAST'])}" for i in range(width))
            return f"{self.select(width)} ORDER BY {order} LIMIT {r.randint(0, 4)}"
        return self.select(width)


class Engine:
    """DuckDB over `data(seed)` for a few seeds that the queries share."""

    def __init__(self, datasets=12):
        self.data = [data(seed) for seed in range(datasets)]
        self.connections = {}

    def rows(self, number, sql):
        if number not in self.connections:
            connection = duckdb.connect()
            for table, columns in SCHEMA.items():
                connection.execute(f"CREATE TABLE {table} ({', '.join(f'{k} {v}' for k, v in columns.items())})")
                if self.data[number][table]:
                    rows = [list(row.values()) for row in self.data[number][table]]
                    connection.executemany(f"INSERT INTO {table} VALUES ({', '.join('?' * len(columns))})", rows)
            self.connections[number] = connection
        try:
            return self.connections[number].execute(sql).fetchall()
        except (duckdb.FatalException, duckdb.InternalException):
            # DuckDB's own crash leaves the database unusable.
            del self.connections[number]
            raise
