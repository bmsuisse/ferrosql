"""Run sqlglot's test_expressions.py and test_serde.py on `ferrosql.expressions`.

    python3 -I tools/measure_expressions.py <sqlglot checkout> <dir holding the built ferrosql>

The port has no parser or printer yet, so this is a measurement of the tree, not of the product:
real sqlglot parses, the tree is mirrored into ferrosql, and whatever is not ported (printing,
parsing, builders, optimizer) is borrowed by mirroring the arguments back. serde.py is run as it
is, directly on ferrosql's nodes.
"""

import builtins
import importlib
import pathlib
import sys
import types
import unittest

sys.dont_write_bytecode = True
sys.path.insert(0, str(pathlib.Path(__file__).parents[1] / "crates/ferrosql-python/tests"))

# Reads the checkout and the package from argv and puts both on sys.path
from diff_expressions import CHECKOUT, exp, fx, mirror, sqlglot  # noqa: E402

sys.path.insert(0, CHECKOUT)

from sqlglot import serde  # noqa: E402
from sqlglot.optimizer import annotate_types  # noqa: E402


def to(target, source, value):
    if isinstance(value, source.Expr):
        return mirror(value, target)
    if isinstance(value, source.DType):
        return target.DType[value.name]
    if isinstance(value, dict):
        return {k: to(target, source, v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        items = [to(target, source, v) for v in value]
        return tuple(items) if isinstance(value, tuple) else items
    if isinstance(value, type) and issubclass(value, source.Expr):
        return getattr(target, value.__name__)
    return value


def bridge(fun):
    """Calls real sqlglot code with real copies of ferrosql's trees, and mirrors the result."""

    def call(*args, **kwargs):
        args = [to(exp, fx, a) for a in args]
        kwargs = {k: to(exp, fx, v) for k, v in kwargs.items()}
        return to(fx, exp, fun(*args, **kwargs))

    return call


def plain(value):
    if isinstance(value, dict):
        return {k: plain(v) for k, v in value.items()}
    return [plain(v) for v in value] if isinstance(value, list) else value


def is_stub(member):
    return getattr(member, "__qualname__", "") == "_unported.<locals>.method"


def bridge_methods():
    for name, members in fx._UNPORTED.items():
        ours, real = getattr(fx, name), getattr(exp, name)
        for member in members:
            found = vars(real)[member]
            current = vars(ours).get(member)
            if not is_stub(getattr(current, "fget", current)):
                continue
            if isinstance(found, property):
                setattr(ours, member, property(bridge(found.fget)))
            elif not member.startswith("__"):
                if isinstance(found, classmethod):
                    setattr(ours, member, staticmethod(bridge(getattr(real, member))))
                else:
                    setattr(ours, member, bridge(found))
    for name, found in vars(exp.Expr).items():
        if is_stub(vars(fx.Expr).get(name)):
            setattr(fx.Expr, name, bridge(getattr(exp.Expression, name)))
    build = fx.DataType.build
    real_build = bridge(exp.DataType.build)
    fx.DataType.build = staticmethod(lambda dtype, *a, **k: (real_build if isinstance(dtype, str) else build)(dtype, *a, **k))
    fx.Expr.sql = lambda self, *args, **kwargs: mirror(self, exp).sql(*args, **kwargs)
    fx.Expr.__str__ = fx.Expr.sql
    # sqlglot's own serde, on our nodes
    serde.exp = fx
    serde.type = lambda x: list if isinstance(x, list) else builtins.type(x)
    # json rejects list views
    fx.Expr.dump = lambda self: plain(serde.dump(self))
    fx.Expr.load = staticmethod(serde.load)
    fx.Expr.__reduce__ = lambda self: (serde.load, (serde.dump(self),))


def shim():
    expressions = types.ModuleType("sqlglot.expressions")
    expressions.__dict__.update({k: v for k, v in vars(fx).items() if not k.startswith("__")})
    for name, value in vars(exp).items():
        if name in fx._UNPORTED_FUNCTIONS:
            setattr(expressions, name, bridge(value))
    package = types.ModuleType("sqlglot")
    package.__dict__.update(vars(sqlglot))
    package.exp = package.expressions = expressions
    package.parse_one = bridge(sqlglot.parse_one)
    package.parse = bridge(sqlglot.parse)
    package.alias = expressions.alias_
    return {"sqlglot": package, "sqlglot.expressions": expressions}


def main():
    sys.setrecursionlimit(100_000)  # mirroring recurses, the deep tests nest thousands
    bridge_methods()
    importlib.import_module("tests.helpers")
    modules = shim()
    saved = {name: sys.modules[name] for name in modules}
    annotate = annotate_types.annotate_types
    annotate_types.annotate_types = bridge(annotate)
    sys.modules.update(modules)
    names = ["tests.test_expressions", "tests.test_serde"]
    loaded = [importlib.import_module(name) for name in names]
    sys.modules.update(saved)

    for module in loaded:
        result = unittest.TestResult()
        suite = unittest.defaultTestLoader.loadTestsFromModule(module)
        total = suite.countTestCases()
        suite.run(result)
        bad = {t.id().split(" ")[0]: e if "-v" in sys.argv else e.strip().splitlines()[-1] for t, e in result.errors + result.failures}
        print(f"{module.__name__}: {total - len(bad)}/{total} pass")
        for test, error in bad.items():
            print(f"  {test.rsplit('.', 1)[1]}: {error if "-v" in sys.argv else error[:150]}")


main()
