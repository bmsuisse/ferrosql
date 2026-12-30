"""`ferrosql-stubs/` says what the module has: no name missing, none invented, parameters as they run."""

import ast
import collections.abc
import enum
import importlib
import inspect
import pathlib
import re
import sys

import pytest

import ferrosql

ROOT = pathlib.Path(__file__).resolve().parents[2]
STUBS = ROOT / "ferrosql-stubs"
MODULES = {
    ".".join(("ferrosql", *path.relative_to(STUBS).with_suffix("").parts)).removesuffix(".__init__"): path
    for path in sorted(STUBS.rglob("*.pyi"))
}
# For annotations only
TYPED_DICTS = {"OutputSchemaResult"}
# Set on the instance, so the class does not show them
INSTANCE = {
    "ParseError": {"errors"},
    "TokenError": {"start", "end"},
    "Parser": {"errors"},
    "Dialect": {"version", "settings", "normalization_strategy"},
    "GraphHTML": {"imports", "options", "nodes", "edges"},
    "TokenType": {"name"},
}


def body(path):
    return ast.parse(path.read_text()).body


def declared(statements):
    """The public names which `statements` of a stub declare, with their definitions."""
    found = {}
    for node in statements:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            found.setdefault(node.name, []).append(node)
        elif isinstance(node, (ast.Assign, ast.AnnAssign)):
            for target in getattr(node, "targets", None) or [node.target]:
                found.setdefault(target.id, []).append(node)
        elif isinstance(node, (ast.Import, ast.ImportFrom)):
            for alias in node.names:
                if alias.name == "*":
                    found.update(declared(body(MODULES[node.module])))
                elif alias.asname == alias.name:
                    found.setdefault(alias.name, []).append(node)
    return {name: nodes for name, nodes in found.items() if not name.startswith("_") or name == "_repr_html_"}


def runtime_names(module):
    found = set()
    for name, value in vars(module).items():
        origin = value.__name__ if inspect.ismodule(value) else getattr(value, "__module__", type(value).__module__)
        stdlib = origin.partition(".")[0] in sys.stdlib_module_names and (inspect.ismodule(value) or callable(value))
        if not name.startswith("_") and not stdlib and value is not sys.modules.get("ferrosql.ferrosql"):
            found.add(name)
    return found


def partial(path):
    return any(isinstance(node, ast.FunctionDef) and node.name == "__getattr__" for node in body(path))


@pytest.mark.parametrize("name", MODULES)
def test_names(name):
    module, path = importlib.import_module(name), MODULES[name]
    stub = declared(body(path))
    assert [n for n in stub if not hasattr(module, n) and n not in TYPED_DICTS] == [], "names which do not exist"
    if not partial(path):
        assert sorted(runtime_names(module) - stub.keys()) == [], "names which the stub lacks"


def classes():
    for name, path in MODULES.items():
        for node in body(path):
            if isinstance(node, ast.ClassDef) and not node.name.startswith("_Attributes"):
                if node.name not in TYPED_DICTS and (not node.name.startswith("_") or name == "ferrosql.exp"):
                    yield name, node.name


def members(module, name, seen=()):
    """The members of a class of a stub and of its bases there, and the bases from elsewhere."""
    tree = {node.name: node for node in body(MODULES[module]) if isinstance(node, ast.ClassDef)}
    node = tree[name]
    found, outside = declared(node.body), []
    for base in node.bases:
        base = ast.unparse(base).partition("[")[0]
        if base in tree and base not in seen:
            inherited, more = members(module, base, (*seen, name))
            found, outside = inherited | found, outside + more
        else:
            outside.append(base)
    return found, outside


@pytest.mark.parametrize("module,name", list(classes()), ids=lambda value: value)
def test_class_members(module, name):
    cls = getattr(importlib.import_module(module), name)
    if name == "TokenType":
        cls = type(cls.VAR)
    own = declared(next(n for n in body(MODULES[module]) if isinstance(n, ast.ClassDef) and n.name == name).body)
    missing = [m for m in own if not hasattr(cls, m) and m not in INSTANCE.get(name, ())]
    assert missing == [], "members which do not exist"
    if not isinstance(cls, type):
        return
    stub, outside = members(module, name)
    if issubclass(cls, enum.Enum):
        assert sorted(set(cls.__members__) - stub.keys()) == []
        return
    # class flags and `<key>_sql` are read through `__getattr__`
    dynamic = hasattr(type(cls), "__getattr__") or "__getattr__" in vars(cls)
    required = {
        m for m in dir(cls) if not m.startswith("_") and not m.endswith("_sql") and not (dynamic and m.isupper())
    }
    for base in cls.__mro__[1:]:
        if base.__module__.partition(".")[0] in sys.stdlib_module_names:
            required -= set(dir(base))
    for base in outside:
        required -= set(dir(getattr(collections.abc, base, None)))
    assert sorted(required - stub.keys()) == [], "members which the stub lacks"


def functions():
    for name, path in MODULES.items():
        for node in body(path):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and not node.name.startswith("_"):
                yield name, None, node
            elif isinstance(node, ast.ClassDef) and name != "ferrosql.exp":
                for item in node.body:
                    if isinstance(item, ast.FunctionDef) and (item.name == "__init__" or item.name[0] != "_"):
                        yield name, node.name, item


def stub_parameters(node):
    """Name to whether it has a default, for the parameters which can be passed by name or position."""
    arguments = node.args
    positional = arguments.posonlyargs + arguments.args
    first_default = len(positional) - len(arguments.defaults)
    found = {a.arg: number >= first_default for number, a in enumerate(positional)}
    keyword = {a.arg: default is not None for a, default in zip(arguments.kwonlyargs, arguments.kw_defaults)}
    for name in ("self", "cls"):
        found.pop(name, None)
    return found, keyword


@pytest.mark.parametrize("module,owner,node", list(functions()), ids=lambda value: getattr(value, "name", value))
def test_parameters(module, owner, node):
    holder = importlib.import_module(module)
    if owner:
        holder = getattr(holder, owner)
    if any(ast.unparse(d) == "property" or ".setter" in ast.unparse(d) for d in node.decorator_list):
        return
    function = holder if node.name == "__init__" else getattr(holder, node.name, None)
    if function is None:
        return
    try:
        signature = inspect.signature(function)
    except (ValueError, TypeError):
        return
    # The awaitables hand on whatever they get to the function without the `a`
    if str(signature) == "(*args, **kwargs)" and isinstance(node, ast.AsyncFunctionDef):
        if node.name in ("aexecute", "aoptimize"):
            return
        signature = inspect.signature(getattr(holder, node.name[1:]))
    runtime = [p for name, p in signature.parameters.items() if name not in ("self", "cls")]
    kinds = {p.kind for p in runtime}
    # an overload narrows a default away, so only its names are checked
    overloaded = any(ast.unparse(d) == "overload" for d in node.decorator_list)
    positional, keyword = stub_parameters(node)
    named = positional | keyword
    for parameter in runtime:
        if parameter.kind in (parameter.VAR_POSITIONAL, parameter.VAR_KEYWORD):
            continue
        assert parameter.name in named, f"{parameter.name} is missing"
        if not overloaded:
            assert named[parameter.name] == (parameter.default is not parameter.empty), f"{parameter.name}: default"
    before = [p.name for p in runtime if p.kind in (p.POSITIONAL_ONLY, p.POSITIONAL_OR_KEYWORD)]
    if overloaded:
        before = before[: len(positional)]
    assert list(positional)[: len(before)] == before, "order of the positional parameters"
    if inspect.Parameter.VAR_KEYWORD not in kinds:
        assert sorted(named) == sorted(p.name for p in runtime if p.kind != p.VAR_POSITIONAL), "extra parameters"
        assert node.args.kwarg is None, "**kwargs which does not run"


def test_options_are_those_of_the_core():
    api = (ROOT / "crates/ferrosql-python/src/api.rs").read_text()
    stub = {node.name: declared(node.body) for node in body(STUBS / "__init__.pyi") if isinstance(node, ast.ClassDef)}
    for function, options in (("parser_options", "_ParserArgs"), ("generator_options", "_GeneratorArgs")):
        source = api.split(f"pub fn {function}(")[1].split("\n}\n")[0]
        keys = re.findall(r'^ {12}"(\w+)" =>', source, re.M)
        assert sorted(stub[options]) == sorted(keys)


@pytest.mark.parametrize("name", ["parse_one", "transpile"])
def test_docstrings(name):
    documented = {
        ast.get_docstring(node)
        for node in body(STUBS / "__init__.pyi")
        if isinstance(node, ast.FunctionDef) and node.name == name
    }
    assert documented == {inspect.getdoc(getattr(ferrosql, name))}


def test_generated_stub_is_current():
    sys.path.insert(0, str(ROOT / "tools"))
    try:
        import build_stubs
    finally:
        sys.path.pop(0)
    assert build_stubs.render() == (STUBS / "exp.pyi").read_text(), "run tools/build_stubs.py"


def test_stubs_take_self_from_typing_extensions():
    # `typing.Self` is Python 3.11, and the stubs serve 3.10
    assert [p.name for p in STUBS.rglob("*.pyi") if "t.Self" in p.read_text()] == []


def test_column_with_fields_is_a_dot():
    found = [n for n in body(STUBS / "exp.pyi") if isinstance(n, ast.FunctionDef) and n.name == "column"]
    assert [n.returns.id for n in found] == ["Column", "Dot"]
