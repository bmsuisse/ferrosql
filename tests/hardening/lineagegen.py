"""Random queries built together with the true sources of every output column.

A column is `(name, must, may)`: a complete answer has to name every source in `must` and nothing outside `may`.
"""

import random

NONE = frozenset()
TABLES = {"t": ["a", "b", "k"], "u": ["a", "c", "k"], "v": ["b", "c", "d"]}
NAMES = ["a", "b", "c", "d", "k", "x", "y"]


def source(table, column):
    return (column, frozenset({f"{table}.{column}"}), frozenset({f"{table}.{column}"}))


def union(columns, name=None):
    must = NONE.union(*(c[1] for c in columns))
    may = NONE.union(*(c[2] for c in columns))
    return (name, must, may)


class Lineage:
    def __init__(self, seed, tables=None, omit=()):
        self.omit = set(omit)
        self.r = random.Random(seed)
        self.tables = tables or {name: [source(name, c) for c in columns] for name, columns in TABLES.items()}
        self.n = 0

    def fresh(self, prefix):
        self.n += 1
        return f"{prefix}{self.n}"

    def spell(self, name):
        return name.upper() if self.r.random() < 0.1 else name

    def relation(self, depth, ctes):
        """`(sql, columns)` of something to read from."""
        r = self.r
        kind = r.choice(["table", "table", "table", "cte", "derived", "derived", "renamed", "values"])
        if kind == "cte" and ctes:
            name = r.choice(list(ctes))
            return self.spell(name), ctes[name]
        if kind in ("derived", "renamed") and depth < 3:
            sql, columns = self.query(depth + 1, ctes)
            if kind == "derived":
                return f"({sql})", columns
            alias = self.fresh("r")
            names = r.sample(NAMES, len(columns))
            inner = f"(SELECT * FROM ({sql}) AS {alias}({', '.join(names)}))"
            return inner, [(n, c[1], c[2]) for n, c in zip(names, columns)]
        name = r.choice(list(self.tables))
        if name in ctes:
            return name, ctes[name]
        return self.spell(name), self.tables[name]

    def sources(self, depth, ctes):
        """`(from clause, visible references)`, a reference being `(text, column)`."""
        r = self.r
        sql, columns = self.relation(depth, ctes)
        alias = self.fresh("s")
        sql = f"{sql} AS {alias}"
        relations = [(alias, columns)]
        refs = [(f"{alias}.{c[0]}", c) for c in columns]
        for _ in range(r.choice([0, 0, 1, 1, 2])):
            other, more = self.relation(depth, ctes)
            alias = self.fresh("s")
            kind = r.choice(["JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN", "CROSS JOIN", "SEMI JOIN", "ANTI JOIN"])
            left_alias, left = relations[0]
            shared = sorted({c[0] for c in left} & {c[0] for c in more})
            using = None
            if len(relations) == 1 and shared and kind != "CROSS JOIN" and r.random() < 0.3:
                using = r.choice(shared)
                sql += f" {kind} {other} AS {alias} USING ({using})"
            elif kind == "CROSS JOIN":
                sql += f" CROSS JOIN {other} AS {alias}"
            else:
                sql += f" {kind} {other} AS {alias} ON {r.choice(refs)[0]} = {alias}.{r.choice(more)[0]}"
            if kind in ("SEMI JOIN", "ANTI JOIN"):
                continue
            relations.append((alias, more))
            refs += [(f"{alias}.{c[0]}", c) for c in more]
            if using:
                first = next(c for c in left if c[0] == using)
                second = next(c for c in more if c[0] == using)
                both = union([first, second], using)
                must = {"JOIN": NONE, "LEFT JOIN": first[1], "RIGHT JOIN": second[1], "FULL JOIN": both[1]}[kind]
                refs.append((using, (using, must, both[2])))
        if "using then join" in self.omit:
            refs = [
                (text, column)
                for text, column in refs
                if "." in text or sum(c[0] == text for _, columns in relations for c in columns) <= 2
            ]
        return sql, relations, refs

    def expression(self, refs, depth, ctes):
        r = self.r

        def ref():
            text, column = r.choice(refs)
            return self.spell(text), column

        kind = r.choice(["ref"] * 6 + ["add", "case", "coalesce", "window", "scalar", "literal", "cast", "lambda"])
        if kind == "add":
            (x, cx), (y, cy) = ref(), ref()
            return f"{x} + {y}", union([cx, cy])
        if kind == "case":
            (x, cx), (y, cy), (z, cz) = ref(), ref(), ref()
            return f"CASE WHEN {x} > 0 THEN {y} ELSE {z} END", union([cx, cy, cz])
        if kind == "coalesce":
            (x, cx), (y, cy) = ref(), ref()
            return f"COALESCE({x}, {y}, 1)", union([cx, cy])
        if kind == "window":
            (x, cx), (y, cy), (z, cz) = ref(), ref(), ref()
            return f"SUM({x}) OVER (PARTITION BY {y} ORDER BY {z})", union([cx, cy, cz])
        if kind == "scalar" and depth < 3:
            sql, relations, inner = self.sources(depth + 1, ctes)
            text, column = r.choice(inner)
            return f"(SELECT MAX({text}) FROM {sql})", column
        if kind == "literal":
            return "42", (None, NONE, NONE)
        if kind == "cast":
            x, cx = ref()
            return f"CAST({x} AS BIGINT)", cx
        if kind == "lambda":
            (x, cx), (y, cy) = ref(), ref()
            return f"LEN(list_transform([{x}], lambda z: z + {y}))", union([cx, cy])
        text, column = ref()
        return text, column

    def select(self, depth, ctes, width=None):
        r = self.r
        sql, relations, refs = self.sources(depth, ctes)
        if width is None and r.random() < 0.25:
            alias, columns = r.choice(relations)
            names = [c[0] for c in columns]
            if len(set(names)) == len(names):
                return f"SELECT {alias}.* FROM {sql}", columns
        items, out = [], []
        for _ in range(width or r.randint(1, 3)):
            text, column = self.expression(refs, depth, ctes)
            name = r.choice([n for n in NAMES if n not in {c[0] for c in out}])
            items.append(f"{text} AS {name}")
            out.append((name, column[1], column[2]))
        where = f" WHERE {r.choice(refs)[0]} IS NOT NULL" if r.random() < 0.3 else ""
        return f"SELECT {', '.join(items)} FROM {sql}{where}", out

    def query(self, depth=0, ctes=None):
        r = self.r
        ctes = dict(ctes or {})
        prefix = []
        if depth < 2 and r.random() < 0.3:
            for _ in range(r.randint(1, 2)):
                # A CTE may take the name of a table, which then has to be shadowed.
                name = r.choice(["w1", "w2", "t", "u"])
                if name in (p.split()[0] for p in prefix):
                    continue
                sql, columns = self.query(depth + 1, ctes)
                prefix.append(f"{name} AS ({sql})")
                ctes[name] = columns
        if r.random() < 0.2:
            width = r.randint(1, 3)
            left, first = self.select(depth, ctes, width)
            right, second = self.select(depth, ctes, width)
            op = r.choice(["UNION", "UNION ALL"])
            sql = f"{left} {op} {right}"
            columns = [union([x, y], x[0]) for x, y in zip(first, second)]
        else:
            sql, columns = self.select(depth, ctes)
        if prefix:
            sql = f"WITH {', '.join(prefix)} {sql}"
        return sql, columns
