"""Compare `ferrosql.expressions` with the real `sqlglot.expressions`.

    python3 -I diff_expressions.py <sqlglot checkout> <dir holding the built ferrosql> [seeds]

Real sqlglot parses the fixtures; each tree is mirrored into ferrosql node by node, and then
both are read and edited the same way.
"""

import copy
import faulthandler
import inspect
import pathlib
import pickle
import random
from decimal import Decimal
import re
import sys

sys.dont_write_bytecode = True
CHECKOUT, PACKAGE = sys.argv[1:3]
sys.path[:0] = [PACKAGE, CHECKOUT]

import ferrosql.expressions as fx  # noqa: E402
import sqlglot  # noqa: E402
from sqlglot import exp  # noqa: E402
from sqlglot.tokens import Token, TokenType  # noqa: E402


def mirror(node, target):
    """The same tree built from the classes of `target` (`fx` or `exp`)."""
    if node is None or isinstance(node, (str, int, float)):
        return node
    if isinstance(node, list):
        return [mirror(item, target) for item in node]
    if type(node).__name__ == "DType":
        return target.DType[node.name]
    new = getattr(target, type(node).__name__)()
    for key, value in node.args.items():
        if isinstance(value, list):
            new.args[key] = []
            for item in value:
                new.append(key, mirror(item, target))
        elif hasattr(value, "arg_types"):
            new.set(key, mirror(value, target))
        else:
            new.args[key] = mirror(value, target)
    new.comments = None if node.comments is None else list(node.comments)
    new._type = mirror(node._type, target)
    if node._meta is not None:
        new.meta.update({k: mirror(v, target) if hasattr(v, "arg_types") else v for k, v in node._meta.items()})
    return new


def outcome(fun):
    try:
        return "ok", fun()
    except NotImplementedError:
        raise
    except Exception as error:
        return "raised", type(error).__name__, str(error)


def string(value):
    # Known difference: on a malformed tree these return a non-str in sqlglot, "" in ferrosql
    return value if isinstance(value, str) else ""


def converted(node):
    result = outcome(node.to_py)
    # Only that it raised: the message holds SQL, and sqlglot's printer may itself fail on it
    return repr(result) if result[0] == "ok" else "raised"


def describe(root, module):
    """Everything readable about every node of a tree."""
    nodes = list(root.walk())
    first = {}
    rows = []
    for at, node in enumerate(nodes):
        parent = node.parent
        rows.append(
            (
                type(node).__name__,
                node.arg_key,
                node.index,
                parent and type(parent).__name__,
                [string(x) for x in (node.name, node.alias, node.alias_or_name, node.output_name)],
                [node.is_star, repr(node.is_string), node.is_number, node.is_int, node.is_leaf()],
                node.depth,
                node.same_parent,
                [string(node.text(key)) for key in node.args],
                node.alias_column_names,
                node.unnest().__class__.__name__,
                node.unalias().__class__.__name__,
                node.this is None or node.this.__class__.__name__,  # a list view is not `type(x) is list`
                node.comments,
                messages(re.sub(r"<class '(?:\w+\.)*(\w+)'>", r"\1", m) for m in node.error_messages()),
                # Which nodes are equal to which
                first.setdefault(hash(node), at),
                sorted(node.args),
                converted(node) if type(node).__name__ in ("Literal", "Neg", "Null", "Boolean") else None,
            )
        )
    orders = [
        [type(n).__name__ + string(n.name) for n in found]
        for found in (
            root.walk(bfs=False),
            root.iter_expressions(reverse=True),
            root.flatten(),
            root.flatten(unnest=False),
            root.find_all(module.Column, module.Table),
            root.find_all(module.Condition, bfs=False),
            root.walk(prune=lambda n: isinstance(n, module.Binary)),
            root.unnest_operands(),
        )
    ]
    links = all(child.parent is node for node in nodes for child in node.iter_expressions())
    return repr(root), rows, orders, links


def check(real, ours, context):
    a, b = describe(real, exp), describe(ours, fx)
    if a == b:
        return
    print("DIFFERENCE", context)
    for name, x, y in zip(("repr", "rows", "orders", "links"), a, b):
        if x != y:
            if name == "rows":
                x, y = next(((p, q) for p, q in zip(x, y) if p != q), (len(x), len(y)))
            print(f" {name}:\n  sqlglot  {x}\n  ferrosql {y}")
    raise SystemExit(1)


def value_for(rng, module):
    name = rng.choice(["a", "A", "b", ""])
    return rng.choice(
        [
            lambda: module.Var(this=name),
            lambda: module.Identifier(this=name, quoted=rng.random() < 0.5),
            lambda: module.Literal.number(rng.choice([0, 1, -2, 3.5])),
            lambda: module.Literal.string(name),
            lambda: module.Column(this=module.Identifier(this=name)),
            lambda: module.Paren(this=module.Var(this=name)),
            lambda: module.Star(),
            lambda: name,
            lambda: rng.choice([True, False, 0, 7, 10**30, 1.5]),
            lambda: None,
            lambda: [module.Var(this="x"), "Y", module.Var(this="z")],
            lambda: [],
        ]
    )()


def edit(rng, root, module):
    """One random edit. The same seed makes the same one in both modules."""
    nodes = list(root.walk())
    node = rng.choice(nodes)
    lists = [key for key, value in node.args.items() if isinstance(value, list)]
    keys = [*node.arg_types, *node.args] or ["this"]
    key = rng.choice(keys)
    action = rng.randrange(14)
    value = value_for(rng, module)
    # Known difference: a list inside a list is unhashable in sqlglot, so never append one
    flat = value[0] if isinstance(value, list) and value else None if isinstance(value, list) else value
    # Known difference: a node or list as the text of a leaf makes `name` differ
    is_text = key == "this" and isinstance(node, (module.Identifier, module.Literal, module.Var))
    if is_text and not isinstance(value, (str, type(None))):
        value = flat = "a"
    if is_text and action == 2:
        action = 0  # appending would make it a list
    if action == 0:
        node.set(key, value)
    elif action == 1 and lists:
        node.set(rng.choice(lists), value, index=rng.randrange(-4, 4), overwrite=rng.random() < 0.5)
    elif action == 2:
        node.append(key, flat)
    elif action == 3:
        node.replace(value)
    elif action == 4:
        node.pop()
    elif action == 5:
        return root.copy()
    elif action == 6:
        # Share or move a node that is already in the tree
        other = rng.choice(nodes)
        # A cycle would make every traversal endless, in sqlglot too
        if not is_text and not any(found is node for found in other.walk()):
            node.set(key, other)
    elif action == 7 and lists:
        items = node.args[rng.choice(lists)]
        method = rng.choice(["append", "reverse", "pop", "clear", "insert"])
        args = {"append": (flat,), "insert": (0, flat)}.get(method, ())
        getattr(items, method)(*args)
    elif action == 8:
        node.args[key] = value
    elif action == 9:
        node.args.pop(key, None)
    elif action == 10:
        node.add_comments(rng.choice([None, [], ["c"], ["sqlglot.meta a=1, b"]]), prepend=rng.random() < 0.5)
        node.meta.get("a")
    elif action == 11:
        hash(root)
        return root.transform(lambda n: module.Var(this="t") if n.name == "a" else n, copy=rng.random() < 0.5)
    elif action == 12:
        held = node.expressions
        node.set("expressions", value_for(rng, module))
        node.append("kept", [n for n in held if isinstance(n, str)])
    elif action == 13 and lists:
        for item in node.args[rng.choice(lists)]:
            if isinstance(item, module.Expr):
                item.pop()
    return root


def check_classes():
    real = {cls.__name__: cls for cls in exp.EXPR_CLASSES.values()}
    real["Expr"] = exp.Expr
    for name, cls in real.items():
        ours = getattr(fx, name)
        assert [c.__name__ for c in ours.__mro__ if c not in (object, fx.Node)] == [
            c.__name__ for c in cls.__mro__ if c is not object
        ], name
        assert ours.arg_types == cls.arg_types, name
        for attr in ("key", "required_args", "is_var_len_args", "var_len_arg_key", "_hash_raw_args",
                     "is_subquery", "is_cast", "is_data_type", "is_primitive"):
            assert getattr(ours, attr) == getattr(cls, attr), (name, attr)
        if issubclass(cls, exp.Func) and cls is not exp.Func:
            assert ours.sql_names() == cls.sql_names(), name
        # Every member exists, ported or as a stub
        missing = [m for m in vars(cls) if not m.startswith("__") and not m.startswith("_abc") and not hasattr(ours, m)]
        assert not missing, (name, missing)
    assert set(fx.FUNCTION_BY_NAME) == set(exp.FUNCTION_BY_NAME)
    assert [(d.name, d.value) for d in fx.DType] == [(d.name, d.value) for d in exp.DType]
    for name, value in vars(exp).items():
        if inspect.isfunction(value) and not name.startswith("_") and value.__module__.startswith("sqlglot.expressions"):
            assert hasattr(fx, name), name


def check_objects():
    """Identity, subclasses, errors."""
    a = fx.Var(this="a")
    select = fx.Select(expressions=[a])
    assert select.expressions[0] is a and a.parent is select and select.expressions is select.expressions
    assert isinstance(select.expressions, list) and isinstance(select.args, dict)
    held = select.expressions
    select.set("expressions", [fx.Var(this="b")])
    assert [n.name for n in held] == ["a"] and a.parent is select

    class Mine(fx.Expression, fx.Func):
        arg_types = {"this": True, "extra": False}

    mine = Mine(this=fx.Var(this="x"))
    mine.note = 1
    paren = fx.Paren(this=mine)
    assert paren.this is mine and paren.this.note == 1 and Mine.key == "mine"
    assert repr(mine) == "Mine(\n  this=Var(this=x))" and type(mine.copy()) is Mine
    assert mine != fx.Anonymous(this=fx.Var(this="x")) and mine == mine.copy()
    del mine
    assert type(paren.this) is Mine
    assert Mine.from_arg_list([1, 2]).args == {"this": 1, "extra": 2}

    # A node outlives the tree it came from
    leaf = fx.Paren(this=fx.Paren(this=fx.Var(this="deep"))).this.this
    assert leaf.name == "deep" and leaf.root().this.this is leaf

    meta = [1]
    node = fx.Var(this="m")
    node.meta["list"] = meta
    assert node.meta["list"] is meta
    clone = node.copy()
    assert clone.meta["list"] == meta and clone.meta["list"] is not meta
    assert copy.copy(node) == node and copy.deepcopy(node) is not node

    for stub in (node.sql, lambda: str(node), lambda: pickle.dumps(node), lambda: node + 1, lambda: fx.select("a")):
        try:
            stub()
        except NotImplementedError:
            continue
        raise AssertionError(stub)


def check_deep():
    """A tree too deep to print raises, as in sqlglot, and does not end the process."""
    deep = fx.Var(this="a")
    for _ in range(20_000):
        deep = fx.Neg(this=deep)
    assert deep.copy() == deep and sum(1 for _ in deep.walk()) == 20_001
    try:
        repr(deep)
    except RecursionError:
        return
    raise AssertionError("repr of a deep tree")


def check_func_args():
    """`from_arg_list` and `error_messages` of every class, built from the same arguments."""
    rng = random.Random(0)
    for cls in sorted(exp.EXPR_CLASSES.values(), key=lambda c: c.__name__):
        if not issubclass(cls, exp.Expression):
            continue  # a trait such as `AggFunc`, which sqlglot cannot instantiate
        ours = getattr(fx, cls.__name__)
        for _ in range(4):
            args = [rng.choice([1, "x", None, [], [2], False]) for _ in range(rng.randrange(len(cls.arg_types) + 3))]
            if issubclass(cls, exp.Func):
                a, b = (outcome(lambda: c.from_arg_list(list(args))) for c in (cls, ours))
                assert a[0] == b[0], (cls, args, a, b)
                if a[0] == "ok":
                    if not (cls.is_cast and "to" not in a[1].args):  # sqlglot's repr raises KeyError
                        assert repr(a[1]) == repr(b[1]), (cls, args)
                    assert messages(a[1].error_messages(args)) == messages(b[1].error_messages(args)), (cls, args)
            kwargs = dict(zip([*cls.arg_types, "nope"], args))
            a, b = (outcome(lambda: messages(c(**kwargs).error_messages())) for c in (cls, ours))
            assert a[:2] == b[:2], (cls, kwargs, a, b)


def messages(found):
    # Python walks `required_args`, a set, so their order is arbitrary
    return sorted(found)


def data_type_input(rng, module, depth=0):
    """Something to pass to `DataType.build`, the same for both modules under the same `rng`."""
    name = rng.choice(["INT", "TEXT", "DECIMAL", "ARRAY", "USERDEFINED", "UNKNOWN", "STRUCT"])
    action = rng.randrange(9 if depth < 2 else 5)
    if action < 3:
        return getattr(module.DType, name)
    elif action == 3:
        return rng.choice([None, 1, "unknown", "Unknown", module.Var(this="x")])
    elif action == 4:
        return module.Identifier(this=rng.choice("ab"), quoted=False)
    node = module.DataType(this=getattr(module.DType, name))
    if action == 5:
        node.set("nullable", rng.choice([True, False, None]))
    elif action == 6:
        node.set("expressions", [module.DataType(this=module.DType.INT)])
        node.set("nested", True)
    elif action == 7:
        node.set("kind", module.Identifier(this=rng.choice("ab"), quoted=False))
    return node


def check_data_types(cases=3000):
    for seed in range(cases):
        found = []
        for module in (exp, fx):
            rng = random.Random(seed)
            value = data_type_input(rng, module)
            udt, copy = rng.random() < 0.6, rng.random() < 0.5
            kwargs = rng.choice([{}, {}, {"nullable": True}, {"nested": False}])
            built = outcome(lambda: module.DataType.build(value, udt=udt, copy=copy, **kwargs))
            detail = repr(built[1]) if built[0] == "ok" else re.sub(r"(?:\w+\.)+(\w+)'>", r"\1'>", built[-1])
            results = [built[0], detail, built[1] is value]
            node = built[1] if built[0] == "ok" else module.DataType(this=module.DType.INT)
            holder = rng.choice(
                [node, module.Cast(this=module.Var(this="v"), to=node), module.Var(this="v")]
            )
            if holder is not node and rng.random() < 0.5:
                holder.type = node
            others = [data_type_input(rng, module) for _ in range(rng.randrange(4))]
            flags = {"check_nullable": True} if holder is node and rng.random() < 0.5 else {}
            results.append(outcome(lambda: holder.is_type(*others, **flags))[:2])
            found.append(results)
        assert found[0] == found[1], (seed, found)


def check_numbers(cases=4000):
    """`Literal.number` and `to_py` on number-like strings and on values that are not strings.

    Known difference: Python's `int` and `Decimal` also read non-ASCII digits, so none are tried."""
    rng = random.Random(0)
    fixed = [0, -0.0, 1.5, -2, True, None, 10**40, -(10**40), Decimal("-1.50"), float("nan"), float("-inf"), ""]
    for case in range(cases):
        value = fixed[case] if case < len(fixed) else "".join(
            rng.choice(["0", "1", "9", "-", "+", ".", "e", "E", "_", " ", "nan", "inf", "x"])
            for _ in range(rng.randrange(7))
        )
        found = []
        for module in (exp, fx):
            built = module.Literal.number(value)
            held = module.Literal(this=value, is_string=rng.random() < 0.0)
            nodes = [built, module.Neg(this=built.copy()), held, module.Boolean(this=value), module.Null()]
            found.append([repr(built)] + [number_result(node) for node in nodes])
        assert found[0] == found[1], (value, found)


def number_result(node):
    result = outcome(node.to_py)
    # The message of an unconvertible node shows its SQL in sqlglot, its repr here
    return (type(result[1]), str(result[1])) if result[0] == "ok" else result[1]


def check_iteration(cases=3000):
    """`iter_expressions` while the loop edits the node, and `update_positions`."""
    for seed in range(cases):
        found = []
        for module in (exp, fx):
            rng = random.Random(seed)
            leaf = lambda: module.Var(this=rng.choice("abcdef"))
            node = module.Coalesce()
            for key in rng.sample(["this", "expressions", "extra", "more"], rng.randrange(5)):
                many = key in ("expressions", "extra") and rng.random() < 0.8
                node.set(key, [leaf() for _ in range(rng.randrange(4))] if many else leaf())

            def loop():
                seen = []
                for child in node.iter_expressions(reverse=rng.random() < 0.5):
                    seen.append(child.name)
                    action = rng.randrange(8)
                    if action == 0:
                        child.pop()
                    elif action == 1:
                        child.replace(leaf())
                    elif action == 2 and child.arg_key in ("expressions", "extra"):
                        node.append(child.arg_key, leaf())
                    elif action == 3:
                        node.set("added%d" % rng.randrange(2), leaf())
                    if len(seen) > 20:
                        break
                return seen

            looped = outcome(loop)
            other = leaf()
            for target in (other, node):
                choice = rng.randrange(5)
                if choice == 0:
                    target.meta
                elif choice == 1:
                    target.meta["name"] = 1
                elif choice == 2:
                    target.update_positions(line=rng.randrange(9), start=rng.choice([None, 3]))
                elif choice == 3:
                    target.update_positions(Token(TokenType.VAR, "x", line=2, col=4, start=1, end=2))
            node.update_positions(other)
            found.append((looped, repr(node), node._meta, node.update_positions()._meta))
        assert found[0] == found[1], (seed, found)


def check_custom_classes():
    """A user's class brings its own `arg_types`; both modules see the same."""
    found = []
    for module in (exp, fx):

        class Custom(module.Expression, module.Func):
            arg_types = {"this": True, "extra": True, "expressions": False}
            is_var_len_args = True

            def __init__(self, **args):
                super().__init__(**args)
                self.meta["ran"] = True

        node = Custom.from_arg_list([1, None, 3, 4])
        assert node.meta["ran"]
        found.append((repr(node), messages(node.error_messages([1]))))
    assert found[0] == found[1], found


def corpus():
    fixtures = pathlib.Path(CHECKOUT) / "tests/fixtures"
    for file in ("identity.sql", "pretty.sql", "optimizer/optimizer.sql"):
        text = (fixtures / file).read_text()
        for sql in text.split(";" if "/" in file or file == "pretty.sql" else "\n"):
            try:
                yield sql, sqlglot.parse_one(sql)
            except Exception:
                continue


def main():
    check_classes()
    check_objects()
    check_deep()
    check_func_args()
    check_custom_classes()
    check_numbers()
    check_iteration()
    check_data_types()
    trees = list(corpus())
    for sql, real in trees:
        ours = mirror(real, fx)
        check(real, ours, sql)
        check(real.copy(), ours.copy(), f"copy of {sql}")
    print(f"{len(trees)} fixture trees match")

    seeds = int(sys.argv[3]) if len(sys.argv) > 3 else 3000
    small = [t for t in trees if len(list(t[1].walk())) < 60]
    skipped = 0
    for seed in range(seeds):
        sql, tree = random.Random(seed).choice(small)
        real, ours = mirror(tree, exp), mirror(tree, fx)  # neither with cached hashes
        for step in range(8):
            a = outcome(lambda: edit(random.Random(seed * 100 + step), real, exp))
            b = outcome(lambda: edit(random.Random(seed * 100 + step), ours, fx))
            context = f"seed {seed} step {step}: {sql}"
            # Known difference: sqlglot crashes where a list in a malformed tree holds a
            # str, None or an unindexed node (`v.index - 1`), or another list (hash)
            crash = ("has no attribute 'index'", "for -:", "unhashable type: 'list'")
            if a[0] == "raised" and b[0] == "ok" and any(text in a[2] for text in crash):
                skipped += 1
                break
            if a[0] != b[0] or (a[0] == "raised" and a[1] != b[1]):
                raise SystemExit(f"DIFFERENCE {context}\n sqlglot {a}\n ferrosql {b}")
            if a[0] == "raised":
                break
            real, ours = a[1], b[1]
            described = outcome(lambda: describe(real, exp))
            if described[0] == "raised":
                break
            check(real, ours, context)
    print(f"{seeds} random edit sequences match ({skipped} stopped at a known TypeError difference)")


if __name__ == "__main__":
    faulthandler.dump_traceback_later(900, exit=True)
    main()
