"""Record random syntax-tree edits and what Python sqlglot observes after them.

Usage: python3 -I tools/gen_ast_cases.py SQLGLOT_CHECKOUT OUTPUT CASES SEED

crates/ferrosql-core/tests/ast.rs replays the output; it documents the line format. The checkout is
only read. Regenerate the committed file with `tools/upstream.py generate`; point FERROSQL_AST_CASES at a larger one
to test more.
"""

import logging
import random
import sys
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, sys.argv[1])
logging.disable(logging.CRITICAL)

import sqlglot  # noqa: E402
from sqlglot import exp  # noqa: E402

STRINGS = ["a", "A", "b", "", "Ab", "1", "-7", "1_0", "1.5", " 3 ", "x y", "INT", "Q", "week",
           "it's", 'q"', "'\"", "\\", "  p\n    q\n", "ÄÖ", "ΑΣ", "é", "\u200b", "\x01", "\u0301", "😀",
           "l1\r\nl2\x0bl3\u2028l4", "\ttab", " \n x"]  # fmt: skip
INTS = [0, 1, -1, -2, 7, 2**61 - 1, 2**62]
KINDS = sorted(
    {cls for cls in exp.EXPR_CLASSES.values() if issubclass(cls, exp.Expression)}
    | {exp.Expression},
    key=lambda cls: cls.__name__,
)
# Kinds with their own behaviour, picked more often than the rest
HOT = [
    cls
    for cls in KINDS
    if cls._hash_raw_args
    or cls.is_primitive
    or cls.is_data_type
    or cls.is_cast
    or any(
        next(c for c in cls.__mro__ if prop in vars(c)) is cls
        for prop in ("name", "output_name", "alias_or_name", "is_star")
    )
] + [exp.DateTrunc, exp.TimestampTrunc, exp.Interval, exp.Week, exp.Neg, exp.And]
COMMENTS = [" c", "sqlglot.meta x=1, y = No ,z", "a sqlglot.meta k=TRUE sqlglot.meta,w=a=b", ""]
FIELDS = {
    "repr": repr,
    "name": lambda n: n.name,
    "output_name": lambda n: n.output_name,
    "alias": lambda n: n.alias,
    "alias_or_name": lambda n: n.alias_or_name,
    "columns": lambda n: n.alias_column_names,
    "is_star": lambda n: bool(n.is_star),
    "is_string": lambda n: bool(n.is_string),
    "is_number": lambda n: bool(n.is_number),
    "is_int": lambda n: bool(n.is_int),
    "is_leaf": lambda n: n.is_leaf(),
    "is_type": lambda n: n.is_type(exp.DType.INT, exp.DType.USERDEFINED),
    "depth": lambda n: n.depth,
    "root": lambda n: n.root(),
    "same_parent": lambda n: n.same_parent,
    "parent_select": lambda n: n.parent_select,
    "links": lambda n: [n.parent, n.arg_key, n.index],
    "bfs": lambda n: list(n.bfs()),
    "dfs": lambda n: list(n.dfs()),
    "find_all": lambda n: list(n.find_all(exp.Condition, exp.Identifier)),
    "flatten": lambda n: list(n.flatten()),
    "flatten_raw": lambda n: list(n.flatten(unnest=False)),
    "unnest": lambda n: n.unnest(),
    "unalias": lambda n: n.unalias(),
    "operands": lambda n: list(n.unnest_operands()),
    "errors": lambda n: sorted(n.error_messages()),
    "errors9": lambda n: sorted(n.error_messages([None] * 9)),
    "meta": lambda n: [x for kv in (n._meta or {}).items() for x in kv],
}


def replace_columns(node):
    return exp.Literal(this="1", is_string=False) if isinstance(node, exp.Column) else node


def remove_literals(node):
    return None if isinstance(node, exp.Literal) else node


def wrap_columns(node):
    return exp.Paren(this=node) if isinstance(node, exp.Column) else node


def rename_identifiers(node):
    if isinstance(node, exp.Identifier):
        node.set("this", "z")
    return node


def split_columns(node):
    return [exp.Var(this="u"), exp.Var(this="v")] if isinstance(node, exp.Column) else node


TRANSFORMS = [replace_columns, remove_literals, wrap_columns, rename_identifiers, split_columns]


def can_remove(values, index):
    """Whether later entries survive `index - 1`: Python raises for scalars, and stores -1 for a
    node that is listed twice or numbered by another parent."""
    tail = values[index + 1 :]
    is_node = all(isinstance(v, exp.Expr) and v.index for v in tail)
    return is_node and len({id(v) for v in tail}) == len(tail)


def escape(text):
    for old, new in ("\\", "\\\\"), ("\t", "\\t"), ("\n", "\\n"), ("\r", "\\r"):
        text = text.replace(old, new)
    return text


class Case:
    def __init__(self, rng):
        self.rng = rng
        self.nodes = []
        self.ids = {}
        self.lines = ["case"]

    def register(self, node):
        self.ids[id(node)] = len(self.nodes)
        self.nodes.append(node)
        return node

    def tokens(self, value):
        if value is None:
            return ["~"]
        if isinstance(value, bool):
            return ["T" if value else "F"]
        if isinstance(value, int):
            return [f"i{value}"]
        if isinstance(value, str):
            return ["s" + escape(value)]
        if isinstance(value, exp.DType):
            return ["d" + value.value]
        if isinstance(value, exp.Expr):
            return [f"n{self.ids.get(id(value), '?')}"]
        return ["[", *(token for item in value for token in self.tokens(item)), "]"]

    def emit(self, op, *values):
        """Strings in `values` are raw tokens; wrap encoded values in a list from `tokens`."""
        parts = [op]
        for value in values:
            parts.extend(value if isinstance(value, list) else [str(value)])
        self.lines.append("\t".join(parts))

    def new(self, cls, args):
        self.emit("new", cls.__name__, [t for k, v in args.items() for t in [k, *self.tokens(v)]])
        return self.register(cls(**args))

    def rebuild(self, tree):
        """Recreate a parsed tree bottom-up."""
        built = {}

        def convert(value):
            if isinstance(value, exp.Expr):
                return built[id(value)]
            return [convert(item) for item in value] if isinstance(value, list) else value

        for node in reversed(list(tree.bfs())):
            args = {k: convert(v) for k, v in node.args.items()}
            built[id(node)] = self.new(type(node), args)
        return built[id(tree)]

    # Random edits

    def pick(self):
        return self.rng.randrange(len(self.nodes))

    def scalar(self):
        rng = self.rng
        return rng.choice(
            [None, False, True, rng.choice(INTS), rng.choice(list(exp.DType)[:60:9]), exp.DType.INT]
            + [exp.DType.USERDEFINED, *rng.sample(STRINGS, 6)]
        )

    def value(self, target=None):
        rng = self.rng
        roll = rng.random()
        if roll < 0.35:
            return self.scalar()
        blocked, node = set(), target
        while node:
            blocked.add(id(node))
            node = node.parent

        def child():
            node = self.nodes[self.pick()] if self.nodes else None
            # Anything reaching the target or its ancestors would close a cycle
            if node is None or any(id(n) in blocked for n in node.dfs()):
                return self.scalar()
            return node

        return child() if roll < 0.75 else [child() for _ in range(rng.randrange(4))]

    def random_node(self):
        rng = self.rng
        cls = rng.choice(HOT if rng.random() < 0.6 else KINDS)
        args = {}
        for key, required in cls.arg_types.items():
            if rng.random() < (0.9 if required else 0.3):
                args[key] = self.value()
        if cls is exp.DateTrunc and rng.random() < 0.3:
            args["unabbreviate"] = rng.random() < 0.5
        if cls.is_cast and not isinstance(args.get("to"), exp.Expr):
            args["to"] = self.new(exp.DataType, {"this": exp.DType.INT})
        self.new(cls, args)

    def edit(self):
        rng = self.rng
        i = self.pick()
        node = self.nodes[i]
        key = rng.choice([*node.args, *node.arg_types, "expressions"])
        op = rng.choice(
            "set set set_at set_at append replace replace pop copy comments pos copy_pos type"
            " transform eq eq eq func".split()
        )
        if op == "set":
            value = self.value(node)
            self.emit(op, i, key, self.tokens(value))
            node.set(key, value)
        elif op == "set_at":
            lists = [k for k, v in node.args.items() if type(v) is list]
            if not lists:
                return
            key, index, value = rng.choice(lists), rng.randrange(4), self.value(node)
            if value is None and not can_remove(node.args[key], index):
                return
            overwrite = rng.random() < 0.5
            self.emit(op, i, key, index, self.tokens(overwrite), self.tokens(value))
            node.set(key, value, index, overwrite)
        elif op == "append":
            value = self.value(node)
            self.emit(op, i, key, self.tokens(value))
            node.append(key, value)
        elif op in ("replace", "pop"):
            value = self.value(node) if op == "replace" else None
            siblings = node.parent and node.parent.args.get(node.arg_key)
            if value is None and type(siblings) is list and node.index is not None:
                if not can_remove(siblings, node.index):
                    return
            self.emit("replace", i, self.tokens(value))
            node.replace(value)
        elif op == "copy":
            self.emit(op, i)
            for copied in list(node.copy().dfs()):
                self.register(copied)
        elif op == "comments":
            comments, prepend = rng.sample(COMMENTS, rng.randrange(4)), rng.random() < 0.5
            self.emit(op, i, self.tokens(prepend), self.tokens(comments))
            node.add_comments(comments, prepend=prepend)
        elif op == "pos":
            positions = [rng.choice([None, 3, 14]) for _ in range(4)]
            self.emit(op, i, self.tokens(positions))
            node.update_positions(None, *positions)
        elif op == "copy_pos":
            other = self.pick()
            self.emit(op, i, other)
            node.update_positions(self.nodes[other])
        elif op == "type":
            dtype = self.new(exp.DataType, {"this": rng.choice([exp.DType.INT, exp.DType.USERDEFINED])})
            self.emit(op, i, self.tokens(dtype))
            node.type = dtype
        elif op == "transform":
            mode = rng.randrange(len(TRANSFORMS))
            if type(node) in (exp.Literal, exp.Column):
                return
            self.emit(op, i, mode)
            node.transform(TRANSFORMS[mode], copy=False)
        elif op == "func":
            cls = rng.choice([f for f in exp.ALL_FUNCTIONS if not issubclass(f, exp.TimeUnit)])
            args = [self.value() for _ in range(rng.randrange(6))]
            if cls is exp.DateTrunc:
                return
            self.emit(op, cls.__name__, self.tokens(args))
            self.register(cls.from_arg_list(args))
        else:
            self.equal(i, self.pick())

    def variant(self):
        """A node and a near copy, which are equal only through hash normalisation."""
        rng = self.rng
        i = self.pick()
        node = self.nodes[i]
        swaps = [("a", "A"), (None, False), (True, 1), ("", 0), (-1, -2), (exp.DType.INT, "INT")]
        swaps += [([], None), (["b"], "b"), ([None], [False]), ("ΑΣ", "ας"), (2**61 - 1, 0)]
        left, right = rng.choice(swaps)
        # Python would share the list objects between the nodes; the arena never does
        args = {k: [*v] if type(v) is list else v for k, v in node.args.items()}
        args.pop("unit", None)
        key = rng.choice([*args, *(k for k in node.arg_types if k != "unit"), "this"])
        args[key] = left
        self.new(type(node), args)
        args[key] = right
        args = {k: [*v] if type(v) is list else v for k, v in reversed(args.items())}
        self.new(type(node), args)
        self.equal(len(self.nodes) - 2, len(self.nodes) - 1)

    def equal(self, i, j):
        try:
            result = self.nodes[i] == self.nodes[j]
        except TypeError:  # a list inside a list is unhashable
            return
        self.emit("eq", i, j, self.tokens(result))

    def is_well_formed(self, node, field, value):
        """Whether the observed part of a random tree has the types sqlglot itself puts there."""
        if field in ("name", "output_name", "alias", "alias_or_name"):
            return type(value) is str  # not a Literal whose `this` is a node
        if field in ("unnest", "unalias", "operands", "flatten"):
            nodes = value if field in ("operands", "flatten") else [value]
            return all(isinstance(n, exp.Expr) for n in nodes)  # not Paren(this="x")
        if field == "columns" and value:
            return type(node.args["alias"].args["columns"]) is list
        if field == "repr":
            casts = [n for n in self.nodes if n.is_cast]
            return all(isinstance(n.args.get("to"), exp.Expr) for n in casts)
        return True

    def observe(self, i, fields=tuple(FIELDS)):
        node = self.nodes[i]
        for field in fields:
            try:
                value = FIELDS[field](node)
            except (AttributeError, IndexError, KeyError, TypeError):
                continue  # Python fails on this malformed node
            if not self.is_well_formed(node, field, value):
                continue
            self.emit("obs", i, field, self.tokens(value))


def no_name(_):
    raise AttributeError("name")


def main():
    # Random trees hold DTypes where nodes belong; Enum.name would pass for Expr.name there
    exp.DType.name = property(no_name)
    root, count, seed = Path(sys.argv[1]), int(sys.argv[3]), int(sys.argv[4])
    rng = random.Random(seed)
    sqls = (root / "tests/fixtures/identity.sql").read_text().splitlines()
    sys.stdout = open(sys.argv[2], "w", encoding="utf-8", newline="\n")
    for number in range(count):
        try:
            lines = record(Case(rng), rng, sqls if number % 2 else None)
        except (AttributeError, RecursionError, TypeError):
            continue  # a malformed tree that Python cannot edit, or a cycle through nested lists
        print("\n".join(lines))


def record(case, rng, sqls):
    if sqls:
        case.rebuild(sqlglot.parse_one(rng.choice([sql for sql in sqls if 0 < len(sql) < 90])))
    else:
        for _ in range(8):
            case.random_node()
    for _ in range(3):
        case.variant()
    for _ in range(12):
        case.edit()
    for i in rng.sample(range(len(case.nodes)), min(3, len(case.nodes))):
        case.observe(i)
    for i in range(len(case.nodes)):
        case.observe(i, ("links",))
    return case.lines


if __name__ == "__main__":
    main()
