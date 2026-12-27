"""Databricks queries of nested brackets, `PIVOT`, `USING`, `NATURAL` and `LATERAL`, with their true sources.

Every table is written once and every alias is unique, so what a relation reads is known by its alias.
The same seed gives the same query in another spelling: with more brackets, other aliases, or its derived tables
as CTEs. `collided` gives some of the names of a query to others, where Spark still reads the same.
"""

import random
import re
from dataclasses import dataclass, field, replace

NONE = frozenset()
# The columns tables share
KEYS = ("id", "k")


@dataclass(frozen=True)
class Column:
    name: str
    # What it comes from, as `table.column`
    sources: frozenset
    # The alias it can be named by, and what it comes from then: a merged key has more sources
    of: str = None
    own: frozenset = None


@dataclass
class From:
    """What a `FROM` clause, or a part of one, shows. A merged key is one column without an alias."""

    sql: str
    aliases: frozenset
    columns: list  # those of a `*`
    tables: frozenset
    # The keys which only an alias reaches
    hidden: list = field(default_factory=list)

    def once(self, name):
        found = [c for c in self.columns if c.name == name]
        return found[0] if len(found) == 1 else None

    def first(self, name):
        return next((c for c in self.columns if c.name == name), None)

    def star(self, alias, parts=None):
        """The columns of `alias.*`."""
        columns = self.hidden + self.columns if parts is None else parts
        return [replace(c, sources=c.own) for c in columns if c.of == alias]

    def refs(self):
        """`(text, column)` of all that can be named."""
        found = []
        for alias in sorted(self.aliases):
            shown = self.star(alias, self.columns)
            names = {c.name for c in shown}
            hidden = [c for c in self.star(alias, self.hidden) if c.name not in names]
            found += [(f"{alias}.{c.name}", c) for c in unique(hidden + shown)]
        return found + [(c.name, c) for c in self.columns if self.once(c.name)]


@dataclass
class Query:
    sql: str = ""
    columns: list = field(default_factory=list)
    tables: frozenset = NONE
    # The tables behind each alias
    reads: dict = field(default_factory=dict)
    # The sources of the key of each `USING`
    keys: list = field(default_factory=list)
    schema: dict = field(default_factory=dict)
    # Aliases one clause can name, and `(output, its alias, input, its alias)` of the generators
    together: list = field(default_factory=list)
    generated: list = field(default_factory=list)
    ctes: list = field(default_factory=list)
    # `(alias, outer alias)`, where the inner one lacks the column it is asked for if both are one
    shadows: list = field(default_factory=list)


def unique(columns):
    """The columns a query can take from a relation: those of one name are ambiguous."""
    names = [c.name for c in columns]
    return [c for c in columns if names.count(c.name) == 1]


class Brackets:
    def __init__(self, seed, brackets=False, prefix="a", as_ctes=False, generators=False):
        self.r = random.Random(seed)
        self.generators = generators
        self.brackets, self.prefix, self.as_ctes = brackets, prefix, as_ctes
        self.with_ = []
        self.n = 0
        self.found = Query()
        self.ctes = {}

    def fresh(self, prefix):
        self.n += 1
        return f"{prefix}{self.n}"

    def named(self, alias, columns, sql, tables):
        self.found.reads[alias] = tables
        columns = [Column(c.name, c.sources, alias, c.sources) for c in columns]
        return From(sql, frozenset({alias}), columns, tables)

    def listed(self, alias, columns):
        """`alias`, maybe with a column list, and the columns it has then."""
        if self.r.random() > 0.2:
            return alias, columns
        names = self.r.sample([*KEYS, *(self.fresh("l") for _ in columns)], len(columns))
        return f"{alias}({', '.join(names)})", [Column(n, c.sources) for n, c in zip(names, columns)]

    def table(self):
        free = [name for name in self.ctes if f"s.{name}" not in self.found.schema]
        # A table may have the name of a CTE
        name = self.r.choice([self.fresh("t")] * 4 + free)
        names = ["id", *["k"] * self.r.randint(0, 1), f"p{self.n}", f"q{self.n}"]
        self.found.schema[f"s.{name}"] = names
        columns = [Column(c, frozenset({f"{name}.{c}"})) for c in names]
        alias = self.fresh(self.prefix)
        sql = self.r.choice([f"s.{name}"] * 8 + [f"STREAM s.{name}", f"STREAM(s.{name})"])
        if name in self.ctes and self.r.random() < 0.5:
            return From(self.wrap(sql), NONE, columns, frozenset({name}))
        text, columns = self.listed(alias, columns)
        return self.named(alias, columns, self.wrap(f"{sql} {text}"), frozenset({name}))

    def wrap(self, sql):
        return f"({sql})" if self.brackets else sql

    def item(self, depth):
        """One relation, or several in brackets without a name."""
        r = self.r
        kinds = ["table"] * 6 + ["values"] + ["cte"] * 2 * bool(self.ctes)
        if depth < 3:
            kinds += ["bracket"] * 4 + ["named"] * 4 + ["pivot", "unpivot"] * 2 + ["derived"] * 4
        kind = r.choice(kinds)
        if kind == "table":
            return self.table()
        alias = self.fresh(self.prefix)
        if kind == "values":
            columns = [Column("id", NONE), Column(self.fresh("p"), NONE)]
            sql = f"(VALUES (1, 'u')) {alias}({', '.join(c.name for c in columns)})"
            return self.named(alias, columns, sql, NONE)
        if kind == "cte":
            name = r.choice(list(self.ctes))
            columns, tables = self.ctes[name]
            if r.random() < 0.2:
                return From(name, NONE, [Column(c.name, c.sources) for c in columns], tables)
            return self.named(alias, columns, f"{name} {alias}", tables)
        if kind == "derived":
            sql, columns, tables = self.query(depth + 1)
            within, columns = self.listed(self.fresh("i"), columns)
            text, columns = self.listed(alias, columns)
            if self.as_ctes:
                self.with_.append(f"d{alias} AS ({sql})")
                return self.named(alias, columns, f"(d{alias} {within}) {text}", tables)
            sql = f"({self.wrap(sql)})"
            if "(" in within:
                sql = f"({sql} {within})"
            return self.named(alias, columns, f"{sql} {text}", tables)
        inner = self.sources(depth + 1)
        inner.sql = self.wrap(inner.sql)
        if kind == "bracket":
            return replace(inner, sql=f"({inner.sql})")
        pivoted = kind != "named" and self.pivot(f"({inner.sql})", kind, inner)
        if pivoted:
            return pivoted
        text, columns = self.listed(alias, inner.columns)
        return self.named(alias, columns, f"({inner.sql}) {text}", inner.tables)

    def pivot(self, sql, kind, of):
        """A `PIVOT` or `UNPIVOT` after `sql`, which shows `of`, if that has columns for it."""
        usable = [c for c in unique(of.columns) if c.name not in KEYS]
        if len(usable) < 2:
            return None
        alias = self.fresh(self.prefix)
        one, two = self.r.sample(usable, 2)
        left = [c for c in of.columns if c not in (one, two)]
        both = one.sources | two.sources
        if kind == "pivot":
            new = [Column(self.fresh("x"), both)]
            clause = f"PIVOT (sum({one.name}) FOR {two.name} IN ('u' AS {new[0].name}))"
        else:
            new = [Column(self.fresh("n"), NONE), Column(self.fresh("v"), both)]
            clause = f"UNPIVOT ({new[1].name} FOR {new[0].name} IN ({one.name}, {two.name}))"
        return self.named(alias, left + new, f"{sql} {clause} {alias}", of.tables)

    def shadowed(self, text, outer):
        """A `LATERAL` which reads `outer` beside a `PIVOT` that uses up a column of that name."""
        table, of, alias, inner = self.fresh("t"), self.fresh("l"), self.fresh(self.prefix), self.fresh(self.prefix)
        new, out, pivoted = self.fresh("x"), self.fresh("w"), self.fresh(self.prefix)
        self.found.schema[f"s.{table}"] = [f"p{self.n}", f"q{self.n}"]
        before = self.found.reads[text.split(".")[0]]
        sources = outer.sources | {f"{table}.p{self.n}", f"{table}.q{self.n}"}
        self.found.reads[pivoted] = frozenset({table})
        self.found.shadows.append((pivoted, text.split(".")[0]))
        sql = f"s.{table} {inner}({of}, {outer.name}) PIVOT (max({outer.name}) FOR {of} IN ('u' AS {new})) {pivoted}"
        sql = f"LATERAL (SELECT concat({text}, {new}) AS {out} FROM {sql}) {alias}"
        return self.named(alias, [Column(out, sources)], sql, before | {table})

    def lateral(self, before):
        """A subquery which reads a column of what stands before it."""
        text, outer = self.r.choice([ref for ref in before.refs() if "." in ref[0]])
        if self.generators and self.r.random() < 0.3:
            return self.shadowed(text, outer)
        own = self.table()
        name, column = self.r.choice(own.refs())
        of = text.split(".")[0]
        alias = self.fresh(self.prefix)
        if self.generators and self.r.random() < 0.5:
            out = Column(self.fresh("y"), outer.sources)
            self.found.generated.append((out.name, alias, outer.name, of))
            sql = f"LATERAL explode(split({text}, ',')) {alias}({out.name})"
            return self.named(alias, [out], sql, self.found.reads[of])
        if outer.name in {c.name for c in own.columns}:
            self.found.together.append(own.aliases | {of})
        out = Column(self.fresh("w"), outer.sources | column.sources)
        sql = f"LATERAL (SELECT concat({text}, {name}) AS {out.name} FROM {own.sql}) {alias}"
        return self.named(alias, [out], sql, own.tables | self.found.reads[of])

    def inputs(self, of):
        """What of `of` can be named and is of one alias, which a merged key is not."""
        merged = re.search("USING|NATURAL", of.sql)
        return [(text, c) for text, c in of.refs() if c.of and ("." in text or not merged)]

    def view(self, of):
        """`of` with a `LATERAL VIEW` of one of its columns."""
        text, column = self.r.choice(self.inputs(of))
        alias, out = self.fresh(self.prefix), Column(self.fresh("y"), column.sources)
        self.found.generated.append((out.name, alias, column.name, column.of))
        view = self.named(alias, [out], "", self.found.reads[column.of])
        self.found.together.append(of.aliases | view.aliases)
        sql = f"{of.sql} LATERAL VIEW explode(split({text}, ',')) {alias} AS {out.name}"
        return From(sql, of.aliases | view.aliases, of.columns + view.columns, of.tables, of.hidden)

    def sources(self, depth):
        r = self.r
        left = self.item(depth)
        for _ in range(r.choice([0, 1, 1, 1, 2, 2])):
            lateral = r.random() < 0.15 and any("." in text for text, _ in left.refs())
            right = self.lateral(left) if lateral else self.item(depth)
            left = self.join(left, right, lateral)
            if r.random() < 0.1 and re.search(r"(ON true|ON \S+ = \S+|USING \([^()]*\))$", left.sql):
                left = self.pivot(left.sql, r.choice(["pivot", "unpivot"]), left) or left
        return left

    def join(self, left, right, lateral):
        r = self.r
        tables = left.tables | right.tables
        aliases = left.aliases | right.aliases
        self.found.together.append(aliases)
        hidden = left.hidden + right.hidden
        columns = left.columns + right.columns
        # Without a condition the `PIVOT` is of both sides
        pivot = re.search(r"PIVOT \((?:[^()]|\([^()]*\))*\) (\w+)$", right.sql)
        if lateral or r.random() < 0.15:
            sql = f"{left.sql}{r.choice([', ', ' CROSS JOIN '])}{right.sql}"
            return self.behind(pivot, From(sql, aliases, columns, tables, hidden))
        side = r.choice(["", "LEFT ", "RIGHT ", "FULL "])
        common = {c.name for c in left.columns} & {c.name for c in right.columns}
        kind = r.choice(["ON", "SEMI", "USING", "USING", "NATURAL"])
        names = [name for name in KEYS if name in common]
        if kind == "USING" and names:
            names = r.sample(names, r.randint(1, len(names)))
            self.found.keys += [left.first(name).sources | right.first(name).sources for name in names]
            if r.random() < 0.15:
                keys = [left.first(name) for name in names]
                columns = keys + [c for c in left.columns if c not in keys]
                sql = f"{left.sql} LEFT {r.choice(['SEMI', 'ANTI'])} JOIN {right.sql} USING ({', '.join(names)})"
                return From(sql, left.aliases, columns, tables, left.hidden)
            sql = f"{left.sql} {side}JOIN {right.sql} USING ({', '.join(names)})"
        elif kind == "NATURAL" and common:
            # One which both sides have twice is a key twice
            free = [c.name for c in right.columns]
            names = [c.name for c in left.columns if c.name in free and not free.remove(c.name)]
            sql = f"{left.sql} NATURAL {side}JOIN {right.sql}"
        else:
            sides = [[text for text, _ in side.refs() if "." in text] for side in (left, right)]
            on = f"ON {' = '.join(map(r.choice, sides))}" if all(sides) else "ON true"
            if kind == "SEMI":
                sql = f"{left.sql} LEFT {r.choice(['SEMI', 'ANTI'])} JOIN {right.sql} {on}"
                return From(sql, left.aliases, left.columns, tables, left.hidden)
            return From(f"{left.sql} {side}JOIN {right.sql} {on}", aliases, columns, tables, hidden)
        # Of a name which a side has twice, the first is merged
        keys = [(left.first(name), right.first(name)) for name in names]
        shown = {"RIGHT ": 1, "FULL ": None}.get(side, 0)
        merged = []
        for pair in keys:
            by = (None, None) if shown is None else (pair[shown].of, pair[shown].own)
            merged.append(Column(pair[0].name, pair[0].sources | pair[1].sources, *by))
        hidden = [pair[at] for at in (0, 1) if at != shown for pair in keys] + hidden
        rest = [c for c in left.columns if c not in [one for one, _ in keys]]
        rest += [c for c in right.columns if c not in [two for _, two in keys]]
        joined = From(sql, aliases, merged + rest, tables, hidden)
        return self.behind(pivot if kind == "NATURAL" else None, joined)

    def behind(self, pivot, joined):
        """`joined`, which only has the name of the `PIVOT` at its end if that is of all of it."""
        if not pivot:
            return joined
        self.found.reads[pivot[1]] = joined.tables
        columns = [replace(c, of=pivot[1], own=c.sources) for c in joined.columns]
        return replace(joined, aliases=frozenset({pivot[1]}), columns=columns, hidden=[])

    def select(self, depth, names=None):
        r = self.r
        found = self.sources(depth)
        if self.generators and self.inputs(found) and r.random() < 0.3:
            found = self.view(found)
        refs = found.refs() or [("1", Column("1", NONE))]
        if names is None and r.random() < 0.35:
            plain = [ref for ref in refs if "." in ref[0] and found.once(ref[1].name) == ref[1]]
            if plain and len(found.columns) > 1 and r.random() < 0.3:
                text, column = r.choice(plain)
                columns = [c for c in found.columns if c != column]
                name = r.choice([text, column.name])
                return f"SELECT * EXCEPT ({name}) FROM {found.sql}", columns, found.tables
            return f"SELECT * FROM {found.sql}", found.columns, found.tables
        if names is None and found.aliases and r.random() < 0.15:
            alias = r.choice(sorted(found.aliases))
            text, column = r.choice(refs)
            first = [(f"{text}, ", column)] * (text != "1" and r.random() < 0.4)
            sql = f"SELECT {''.join(text for text, _ in first)}{alias}.* FROM {found.sql}"
            return sql, [c for _, c in first] + found.star(alias), found.tables
        items, out, tables, windows = [], [], found.tables, []
        keys = [ref for ref in refs if ref[0] in KEYS]
        names = names or [r.choice(["id", self.fresh("c")]), self.fresh("c")][: r.randint(1, 2)]
        for name in names:
            text, column = r.choice(keys * len(refs) + refs)
            sources = column.sources
            if r.random() < 0.2:
                other, column = r.choice(refs)
                text, sources = f"concat({text}, {other})", sources | column.sources
            kind = r.choice(["plain"] * 6 + ["path"] * 2 + ["call"] * 2 + ["scalar", "window"])
            if kind == "path" and "(" not in text and text != "1":
                text += r.choice([".f", "[0]", "[0].f", "['f']"])
            elif kind == "call":
                call = r.choice(["max({})", "count({}) OVER ()", "sum({}) FILTER (WHERE {} > 1)"])
                other, column = r.choice(refs)
                text, sources = call.format(text, other), sources | (column.sources if "FILTER" in call else NONE)
            elif kind == "window":
                (part, of), (order, by) = r.choice(refs), r.choice(refs)
                base, window = self.fresh("w"), self.fresh("w")
                windows += [f"{base} AS (PARTITION BY {part})", f"{window} AS ({base} ORDER BY {order})"]
                name_of, by = r.choice([(base, NONE), (window, by.sources)])
                over = r.choice([name_of, f"({name_of})"])
                text, sources = f"lag({text}) OVER {over}", sources | of.sources | by
            elif kind == "scalar":
                inner = self.table()
                key = inner.columns[-1]
                text = f"coalesce({text}, (SELECT max({key.name}) FROM {inner.sql}))"
                sources, tables = sources | key.sources, tables | inner.tables
            items.append(f"{text} AS {name}")
            out.append(Column(name, sources))
        clause = f" WINDOW {', '.join(windows)}" if windows else ""
        return f"SELECT {', '.join(items)} FROM {found.sql}{clause}", out, tables

    def query(self, depth):
        if self.r.random() < 0.15:
            names = [self.fresh("c")]
            (one, first, left), (two, second, right) = self.select(depth, names), self.select(depth, names)
            columns = [Column(names[0], first[0].sources | second[0].sources)]
            return f"{one} UNION ALL {two}", columns, left | right
        if self.generators and self.r.random() < 0.08:
            return self.twice(depth)
        return self.select(depth)

    def twice(self, depth):
        """A `UNION` of two columns of one name, which are the same in the first query only."""
        one, two = self.sources(depth), self.sources(depth)
        refs = [[ref for ref in of.refs() if ref[1].name not in KEYS] or [("1", Column("1", NONE))] for of in (one, two)]
        (text, column), (left, first), (right, second) = (self.r.choice(refs[at]) for at in (0, 1, 1))
        columns = [Column(column.name, column.sources | c.sources) for c in (first, second)]
        sql = f"SELECT {text}, {text} FROM {one.sql} UNION ALL SELECT {left}, {right} FROM {two.sql}"
        return sql, columns, one.tables | two.tables

    def build(self):
        for _ in range(self.r.choice([0, 1, 1, 2])):
            sql, columns, tables = self.query(2)
            name = self.fresh("w")
            self.with_.append(f"{name} AS ({sql})")
            self.ctes[name] = (columns, tables)
        sql, self.found.columns, self.found.tables = self.query(0)
        self.found.sql = f"WITH {', '.join(self.with_)} {sql}" if self.with_ else sql
        self.found.ctes = list(self.ctes)
        return self.found


def collided(query, seed):
    """`query` with some aliases, columns and CTEs named like others. What each means stays the same."""
    r, sql = random.Random(seed), query.sql
    called = {alias: outer for alias, outer in query.shadows if r.random() < 0.5}

    def of(name):
        return called.get(name, name)

    def names(pattern):
        return sorted(set(re.findall(rf"\b[{pattern}]\d+\b", sql)))

    aliases, columns = names("ai"), names("xnvcyl")
    def rename():
        return re.sub(r"\b[a-z]\d+\b", lambda found: of(found[0]), sql)

    def fields():
        """Whether an alias is now read as a column of its name: one inside a `LATERAL`, or for a hidden key."""
        now = rename()
        inner = re.findall(r"LATERAL \(SELECT concat\((\w+)\.\w+, [\w.]+\) AS \w+ FROM [^()]*(?:\(s\.\w+\))?[^()]*\(([^()]*)", now)
        targets = {of(name) for name in columns if name in called}
        key = r"\w+" if "NATURAL" in now else "|".join(KEYS)
        # What a `PIVOT` adds comes before it too
        added = re.findall(r"LATERAL \(SELECT concat\((\w+)\.\w+, \w+\) AS \w+ FROM [^()]*\([^()]*\) PIVOT .*? AS (\w+)\)\)", now)
        return any(alias in listed.split(", ") for alias, listed in inner + added) or any(
            re.search(rf"\b{name}\.({key})\b", now) for name in targets
        )

    for _ in range(4 * r.randint(1, 4)):
        kind = r.choice(["alias", "alias", "column", "generated", "cte"])
        pool = {"alias": aliases, "column": columns, "generated": query.generated, "cte": query.ctes}[kind]
        if not pool or not aliases:
            continue
        name, target = r.choice(pool), of(r.choice(aliases))
        if kind == "generated":
            name, its, target, of_input = name
            # Both are only read by their alias, or by the generator itself
            read = re.sub(rf"AS {name}\b|(?<=\d)\({name}\)|\({target}, ','\)", "", sql)
            valid = "*" not in sql and not re.search(rf"(?<!\b{its}\.)\b{name}\b|(?<!\b{of_input}\.)\b{target}\b", read)
            valid = valid and target not in called
        elif kind == "alias":
            same = [other for other in aliases if other != name and of(other) == target]
            # Two of a name in one clause are fine as long as nothing calls them by it
            valid = name not in called.values() and all(
                not re.search(rf"\b({name}|{other})\.", sql)
                for other in same
                if any({name, other} <= together for together in query.together)
            )
        elif kind == "column":
            valid = not re.search(rf"(?<![.\w]){name}\.", sql)
            valid = valid and target not in [of(other) for other in columns if other != name]
        else:
            # Every use has an alias, and no table is called so
            valid = f"s.{name}" not in query.schema and not re.search(rf"\b{name}\b(?! (a|AS )|\.)", sql)
            valid = valid and target not in [of(other) for other in query.ctes if other != name]
        if valid and name not in called:
            called[name] = target
            if fields():
                del called[name]
    outputs = [replace(c, name=of(c.name)) for c in query.columns]
    return replace(query, sql=rename(), columns=outputs)
