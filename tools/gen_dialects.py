"""Generate crates/ferrosql-sql/src/dialects/data.rs from sqlglot's live dialect classes.

Usage: PYTHONHASHSEED=0 python3 tools/gen_dialects.py SQLGLOT_CHECKOUT OUTPUT
(sqlglot builds some mappings from sets, so the seed fixes their order)

Everything a Parser, Generator or Dialect class holds as data becomes a struct field; every dict of
callables becomes a table of keys that says, per key, which class's Rust file implements it; every
`*_sql` method becomes the same kind of table. Nothing is typed in by hand.
"""

import enum
import inspect
import json
import re
import sys
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, sys.argv[1])

from sqlglot import exp  # noqa: E402
from sqlglot.dialects import DIALECTS  # noqa: E402
from sqlglot.dialects.dialect import Dialect  # noqa: E402
from sqlglot.generator import Generator  # noqa: E402
from sqlglot.parser import Parser  # noqa: E402
from sqlglot.tokens import TokenType  # noqa: E402

TOKEN_INDEX = {t: i for i, t in enumerate(TokenType)}

# Class attributes that are not data of their own: caches and derived lookups Rust rebuilds.
SKIP = {
    "_dispatch_cache", "_DISPATCH_CACHE", "__slots__", "SHOW_TRIE", "SET_TRIE", "TIME_TRIE",
    "FORMAT_TRIE", "INVERSE_TIME_TRIE", "INVERSE_FORMAT_TRIE", "tokenizer_class",
    "jsonpath_tokenizer_class", "parser_class", "generator_class", "Tokenizer", "Parser",
    "Generator", "JSONPathTokenizer", "EXPRESSION_METADATA", "ANNOTATORS",
}


def rust_escape(match):
    """One JSON escape as Rust spells it: \\uXXXX, \\b and \\f differ."""
    escape = match[1]
    if escape[0] == "u" and len(escape) > 1:
        return "\\u{" + escape[1:] + "}"
    return {"b": "\\u{8}", "f": "\\u{c}"}.get(escape, match[0])


def text(value):
    out = json.dumps(value, ensure_ascii=False)
    # whole escapes are matched, so the `b` after an escaped backslash stays a letter
    return re.sub(r"\\(u[0-9a-f]{4}|.)", rust_escape, out)


def camel(name):
    return "".join(part.capitalize() for part in name.split("_"))


def constant(name):
    return name.upper().replace("-", "_")


def variant(cls, suffix):
    """`PostgresParser` -> `Postgres`; the root class is `Root`."""
    if cls in (Parser, Generator, Dialect):
        return "Root"
    name = cls.__name__.lstrip("_")
    return name.removesuffix(suffix) or name


class Pool:
    """Deduplicated constants for the slices and sets the structs point at."""

    def __init__(self):
        self.items = {}

    def ref(self, prefix, kind, body):
        key = (kind, body)
        if key not in self.items:
            self.items[key] = f"{prefix}{len(self.items)}"
        return self.items[key]

    def lines(self):
        # a constant's references are `'static` already, and clippy rejects saying so
        return [
            f"const {name}: {kind.replace(chr(38) + chr(39) + 'static ', chr(38))} = {body};"
            for (kind, body), name in self.items.items()
        ]


POOL = Pool()


class Untyped(Exception):
    pass


def scalar_type(value):
    if isinstance(value, bool):
        return "bool"
    if isinstance(value, TokenType):
        return "TokenType"
    if isinstance(value, exp.DType):
        return "DType"
    if isinstance(value, exp.Properties.Location):
        return "PropertiesLocation"
    if isinstance(value, enum.Enum):
        return type(value).__name__
    if isinstance(value, type) and issubclass(value, exp.Expr):
        return "Kind"
    if isinstance(value, int):
        return "i64"
    if isinstance(value, str):
        return "&'static str"
    raise Untyped(repr(value))


def type_of(value):
    """The Rust type of a data value; None for values that do not settle one (empty or None)."""
    if value is None:
        return None
    if isinstance(value, exp.Expr):
        raise Untyped("expression instance")
    if isinstance(value, dict):
        if not value:
            return ("map", None, None)
        return ("map", union(map(type_of, value)), union(map(type_of, value.values())))
    if isinstance(value, (set, frozenset)):
        return ("set", union(map(type_of, value)) if value else None)
    if isinstance(value, (tuple, list)):
        return ("list", union(map(type_of, value)) if value else None)
    if callable(value) and not (isinstance(value, type) and issubclass(value, exp.Expr)):
        raise Untyped("callable")
    return scalar_type(value)


def union(types):
    result = None
    optional = False
    for item in types:
        if item is None:
            optional = True
            continue
        if isinstance(item, tuple) and item[0] == "option":
            optional, item = True, item[1]
        if result is None:
            result = item
        elif result != item:
            result = merge(result, item)
    return ("option", result) if optional and result is not None else result


def unify(a, b):
    """Like `union`, but None means an empty container, not an optional element."""
    if a is None or b is None:
        return a or b
    return union([a, b])


def merge(a, b):
    if isinstance(a, tuple) and isinstance(b, tuple):
        if {a[0], b[0]} <= {"set", "list"}:
            head = a[0] if a[0] == b[0] else "list"
            return (head, unify(a[1], b[1]))
        if a[0] == b[0] == "map":
            return ("map", unify(a[1], b[1]), unify(a[2], b[2]))
    for one, other in ((a, b), (b, a)):
        # An empty dict standing in for an empty set, and the reverse
        if one == ("map", None, None) and isinstance(other, tuple) and other[0] in ("set", "list"):
            return other
    raise Untyped(f"{a} and {b}")


def rust_type(kind):
    if isinstance(kind, str):
        return kind
    if kind is None:
        return "&'static str"
    head = kind[0]
    if head == "option":
        return f"Option<{rust_type(kind[1])}>"
    if head in ("set", "list"):
        if head == "set" and kind[1] == "TokenType":
            return "TokenSet"
        return f"&'static [{rust_type(kind[1])}]"
    return f"&'static [({rust_type(kind[1])}, {rust_type(kind[2])})]"


def sort_key(value):
    if isinstance(value, TokenType):
        return (0, TOKEN_INDEX[value])
    if isinstance(value, type):
        return (1, value.__name__)
    if isinstance(value, exp.DType):
        return (2, list(exp.DType).index(value))
    return (3, repr(value) if not isinstance(value, str) else value)


def literal(value, kind):
    if isinstance(kind, tuple) and kind[0] == "option":
        return "None" if value is None else f"Some({literal(value, kind[1])})"
    if kind == "bool":
        return "true" if value else "false"
    if kind == "i64":
        return str(value)
    if kind == "&'static str":
        return text(value)
    if kind == "TokenType":
        return f"TokenType::{value.name}"
    if kind == "DType":
        return f"DType::{value.name.replace('_', '')}"
    if kind == "Kind":
        return f"Kind::{value.__name__}"
    if kind == "PropertiesLocation":
        return f"PropertiesLocation::{camel(value.name)}"
    if isinstance(kind, str):
        return f"{kind}::{camel(value.name)}"
    head = kind[0]
    if head in ("set", "list"):
        items = sorted(value, key=sort_key) if isinstance(value, (set, frozenset, dict)) else value
        body = ", ".join(literal(item, kind[1]) for item in items)
        if head == "set" and kind[1] == "TokenType":
            return POOL.ref("T", "TokenSet", f"TokenSet::new(&[{body}])")
        return POOL.ref("S", rust_type(kind), f"&[{body}]")
    # Sorted where the keys have an order, so lookups can binary search; str dicts keep theirs
    items = list(value.items())
    if kind[1] in ("TokenType", "Kind", "DType"):
        items.sort(key=lambda item: sort_key(item[0]))
    body = ", ".join(f"({literal(k, kind[1])}, {literal(v, kind[2])})" for k, v in items)
    return POOL.ref("M", rust_type(kind), f"&[{body}]")


def is_table(values):
    """A dict whose values include functions: implemented in Rust, listed here by key."""
    return any(
        isinstance(v, dict)
        and any(callable(x) and not (isinstance(x, type) and issubclass(x, exp.Expr)) for x in v.values())
        for v in values
    )


def data_attributes(classes):
    names = {}
    for cls in classes:
        for base in reversed(cls.__mro__):
            if base is object:
                continue
            for name, value in vars(base).items():
                if name in SKIP or name.startswith("__") or inspect.isroutine(value):
                    continue
                if isinstance(value, (property, classmethod, staticmethod)) or inspect.ismemberdescriptor(value):
                    continue
                names.setdefault(name, None)
    return sorted(names)


def lineage(cls, root):
    return [c for c in cls.__mro__ if issubclass(c, root)]


def owner_of(cls, root, attr, key, value):
    """The most basic class whose `attr` already maps `key` to this very value."""
    owner = cls
    for base in lineage(cls, root):
        table = vars(base).get(attr)
        if table is not None and table.get(key) is value:
            owner = base
    return owner


def closure(value):
    code = getattr(value, "__code__", None)
    if code is None or value.__closure__ is None:
        return {}
    return {name: cell.cell_contents for name, cell in zip(code.co_freevars, value.__closure__)}


def entry(cls, root, attr, key, value, suffix):
    # co_qualname, not __qualname__, which decorators such as `unsupported_args` copy
    qualname = getattr(getattr(value, "__code__", None), "co_qualname", "")
    free = closure(value)
    bound = getattr(value, "__self__", None)
    if attr == "FUNCTIONS" and getattr(value, "__func__", None) is exp.Func.from_arg_list.__func__:
        return f"Entry::FromArgList(Kind::{bound.__name__})"
    if value is None:
        return "Entry::Null"
    if qualname == "rename_func.<locals>.<lambda>":
        return f"Entry::Rename({text(free['name'])})"
    if qualname == "binary_range_parser.<locals>._parse_binary_range":
        return f"Entry::BinaryRange(Kind::{free['expr_type'].__name__}, {literal(free['reverse_args'], 'bool')})"
    if isinstance(value, type) and issubclass(value, exp.Expr):
        return f"Entry::Kind(Kind::{value.__name__})"
    owner = owner_of(cls, root, attr, key, value)
    return f"Entry::Ported({suffix}Class::{variant(owner, suffix)})"


KEY_TYPES = {TokenType: "TokenType", str: "&'static str", type: "Kind"}


def key_type(keys):
    types = {scalar_type(k) for k in keys}
    assert len(types) == 1, types
    return types.pop()


# `OPTIONS_TYPE` allows a bare string where a sequence of one is meant, and `BRACKET_OFFSETS`
# mixes `int` with `bool`; both are read the same way by sqlglot.
# Sets sqlglot iterates where the order shows in the tree. The recordings were made with
# PYTHONHASHSEED=0, under which these are iterated in this order.
SET_ORDER = {
    "SET_OP_MODIFIERS": [
        "sort", "distribute", "for_", "options", "offset", "cluster", "order", "limit",
        "settings", "format",
    ],
}


def normalized(attr, value):
    if attr in SET_ORDER and isinstance(value, set):
        assert value <= set(SET_ORDER[attr]), value
        return [item for item in SET_ORDER[attr] if item in value]
    if attr == "NORMALIZE_FUNCTIONS":
        # `False` turns normalisation off, like `None` would
        return None if value is False else "upper" if value is True else value
    if attr == "DEFAULT_FUNCTIONS_COLUMN_NAMES":
        return {k: [v] if isinstance(v, str) else list(v) for k, v in value.items()}
    if not isinstance(value, dict):
        return value
    if attr == "BRACKET_OFFSETS":
        return {k: (v[0], bool(v[1])) for k, v in value.items()}
    if any(isinstance(v, (tuple, list)) and any(isinstance(x, (tuple, list)) for x in v)
           or attr.endswith(("_OPTIONS", "_CHARACTERISTICS")) for v in value.values()):
        return {
            k: [[x] if isinstance(x, str) else list(x) for x in v] for k, v in value.items()
        }
    return value


def struct(name, classes, root, suffix, values_of):
    """A struct of every data attribute of `classes`, one constant per class, and its tables."""
    attrs = data_attributes(classes)
    fields, tables, skipped = {}, {}, []
    # A dict whose order is the output order: a list per class, not a diff table
    ordered = "AFTER_HAVING_MODIFIER_TRANSFORMS"
    has_ordered = ordered in attrs
    attrs = [a for a in attrs if a != ordered]
    for attr in attrs:
        values = [values_of(cls, attr) for cls in classes]
        if is_table(values):
            keys = [k for v in values if isinstance(v, dict) for k in v]
            tables[attr] = key_type(keys)
            continue
        try:
            kind = union(map(type_of, values))
            if kind is None:
                raise Untyped("always empty")
            for value in values:
                literal(value, kind)
            fields[attr] = kind
        except (Untyped, TypeError, AttributeError, KeyError) as error:
            skipped.append(f"{attr} ({str(error)[:60]})")

    out = [f"/// Data attributes of sqlglot's `{root.__name__}` classes.",
           "#[derive(Debug)]" if name == "ParserFlags" else "#[derive(Clone, Debug)]", f"pub struct {name} {{"]
    aliases = []
    for attr, kind in fields.items():
        spelled = rust_type(kind)
        # deeply nested types get a name, or clippy calls them too complex
        if spelled.count("&'static") > 2:
            alias = "".join(part.title() for part in attr.split("_"))
            aliases += [f"pub type {alias} = {spelled};"]
            spelled = alias
        out.append(f"    pub {attr.lower()}: {spelled},")
    for attr, keys in tables.items():
        out.append(f"    pub {attr.lower()}: &'static [({keys}, Option<Entry<{suffix}Class>>)],")
    if has_ordered:
        out.append(f"    pub {ordered.lower()}: &'static [(&'static str, {suffix}Class)],")
    out += ["}", "", *aliases, ""]
    if name == "GeneratorFlags":
        out += flag_access(fields)

    for cls in classes:
        parent = next((c for c in cls.__mro__[1:] if c in classes), None)
        rows = []
        for attr, kind in fields.items():
            value = literal(values_of(cls, attr), kind)
            if parent is None or literal(values_of(parent, attr), kind) != value:
                rows.append(f"    {attr.lower()}: {value},")
        for attr, keys in tables.items():
            def entries(c):
                table = (values_of(c, attr) if c else None) or {}
                return {k: entry(c, root, attr, k, v, suffix) for k, v in table.items()}

            own, inherited = entries(cls), entries(parent)
            changed = [(k, f"Some({e})") for k, e in own.items() if inherited.get(k) != e]
            changed += [(k, "None") for k in inherited if k not in own]
            changed.sort(key=lambda item: sort_key(item[0]))
            diff = ", ".join(f"({literal(k, keys)}, {e})" for k, e in changed)
            value = POOL.ref("E", f"&[({keys}, Option<Entry<{suffix}Class>>)]", f"&[{diff}]")
            rows.append(f"    {attr.lower()}: {value},")
        if has_ordered:
            items = ", ".join(
                f"({text(k)}, {suffix}Class::{variant(owner_of(cls, root, ordered, k, v), suffix)})"
                for k, v in values_of(cls, ordered).items()
            )
            rows.append(f"    {ordered.lower()}: &[{items}],")
        if parent is not None:
            rows.append(f"    ..{constant(variant(parent, suffix))}_{constant(name)}")
        vis = "pub(super) " if variant(cls, suffix) == "Postgres" else ""
        out.append(f"{vis}const {constant(variant(cls, suffix))}_{constant(name)}: {name} = {name} {{")
        out += rows + ["};", ""]
    print(f"{name}: {len(fields)} fields, {len(tables)} tables; skipped: {skipped}", file=sys.stderr)
    return out


def class_values(cls, attr):
    for base in cls.__mro__:
        if attr in vars(base):
            return normalized(attr, vars(base)[attr])
    return None


def dialect_names():
    """Every dialect module, plus the base dialect. The `Dialects` enum lacks SingleStore."""
    return [""] + sorted(name.lower() for name in DIALECTS)


def classes_of(leaves, root):
    seen = []
    for leaf in leaves:
        for cls in reversed(lineage(leaf, root)):
            if cls not in seen:
                seen.append(cls)
    return seen


def methods(cls, root):
    """`(Kind, defining class)` for every `<key>_sql` method the class answers to, by name."""
    out = []
    for kind in sorted(kinds(), key=lambda c: c.__name__):
        name = f"{kind.key}_sql"
        owner = next((c for c in lineage(cls, root) if name in vars(c)), None)
        if owner is not None:
            out.append((kind, owner))
    return out


def kinds():
    seen, stack = set(), [exp.Expr]
    while stack:
        cls = stack.pop()
        if cls not in seen:
            seen.add(cls)
            stack.extend(cls.__subclasses__())
    return seen


def overrides(cls, root):
    """The methods `cls` itself defines over a base class, sorted. `__init__` is left to the port."""
    bases = [base for base in cls.__mro__[1:] if issubclass(base, root)]
    out = []
    for name, value in vars(cls).items():
        function = value.fget if isinstance(value, property) else getattr(value, "__func__", value)
        if name.startswith("__") or not inspect.isfunction(function):
            continue
        if any(name in vars(base) for base in bases):
            out.append(name)
    return sorted(out)


def overrides_impl(suffix, classes, root):
    out = [f"impl {suffix}Class {{",
           "    /// The methods the class defines over its bases, sorted. The port of the class has to",
           "    /// provide them: see `unported`.",
           "    pub fn overrides(self) -> &'static [&'static str] {",
           "        match self {"]
    for cls in classes:
        body = ", ".join(map(text, overrides(cls, root) if cls is not root else []))
        out.append(f"            Self::{variant(cls, suffix)} => {POOL.ref('O', '&[&str]', f'&[{body}]')},")
    out.append(f"            Self::DataFusion => super::datafusion::DATAFUSION_{suffix.upper()}_OVERRIDES,")
    return out + ["        }", "    }", "}", ""]


def class_enum(suffix, classes, root):
    names = [variant(c, suffix) for c in classes]
    assert len(set(names)) == len(names), names
    out = [f"/// One per sqlglot `{suffix}` class; each has its own Rust file.",
           "#[derive(Clone, Copy, Debug, Eq, PartialEq)]", f"pub enum {suffix}Class {{"]
    out += [f"    {n}," for n in names] + ["    DataFusion,", "}", ""]
    out += [f"impl {suffix}Class {{",
            "    /// The class and its bases, the root first.",
            "    pub fn lineage(self) -> &'static [Self] {",
            "        match self {"]
    for cls in classes:
        chain = ", ".join(f"Self::{variant(c, suffix)}" for c in reversed(lineage(cls, root)))
        out.append(f"            Self::{variant(cls, suffix)} => &[{chain}],")
    out.append("            Self::DataFusion => &[Self::Root, Self::Postgres, Self::DataFusion],")
    out += ["        }", "    }", "",
            f"    pub fn flags(self) -> &'static {suffix}Flags {{",
            "        match self {"]
    for cls in classes:
        name = variant(cls, suffix)
        out.append(f"            Self::{name} => &{constant(name)}_{constant(suffix + "Flags")},")
    out.append(f"            Self::DataFusion => &super::datafusion::DATAFUSION_{constant(suffix + 'Flags')},")
    out += ["        }", "    }", "}", ""]
    return out


# What the Rust generator does not read from its flags: setting these would change nothing
UNREAD_FLAGS = {
    "CAST_MAPPING", "CHAR_CAST_MAPPING", "SIGNED_CAST_MAPPING", "STRING_TYPE_MAPPING", "TIMESTAMP_TYPE_MAPPING",
    "UNSIGNED_TYPE_MAPPING", "VARCHAR_REQUIRES_SIZE", "_TRYCAST_DATE_MON_FMT", "_TRYCAST_DATE_SLASH_FMT",
}
FLAG_TYPES = {"bool", "Option<bool>", "&'static str", "Option<&'static str>"}


def flag_access(fields):
    """The attributes a user's subclass of a `Generator` may set."""
    rows = [
        f'            "{attr}" => &mut self.{attr.lower()},'
        for attr, kind in fields.items()
        if attr in ("TYPE_MAPPING", "STRUCT_DELIMITER") or rust_type(kind) in FLAG_TYPES and attr not in UNREAD_FLAGS
    ]
    return [
        "impl GeneratorFlags {",
        "    pub(super) fn flag_mut(&mut self, name: &str) -> Option<&mut dyn ClassFlag> {",
        "        Some(match name {",
        *rows,
        "            _ => return None,",
        "        })",
        "    }",
        "}",
        "",
    ]


def generate():
    dialects = [Dialect.get_or_raise(name).__class__ for name in dialect_names()]
    parsers = classes_of([d.parser_class for d in dialects], Parser)
    generators = classes_of([d.generator_class for d in dialects], Generator)

    body = []
    body += class_enum("Parser", parsers, Parser)
    body += class_enum("Generator", generators, Generator)
    body += struct("ParserFlags", parsers, Parser, "Parser", class_values)
    body += struct("GeneratorFlags", generators, Generator, "Generator", class_values)
    body += struct("DialectFlags", dialects, Dialect, "Dialect",
                   lambda cls, attr: normalized(attr, getattr(cls, attr, None)))

    body += ["impl GeneratorClass {",
             "    /// `<key>_sql` methods whose definition differs from the base class's, by kind.",
             "    pub fn methods(self) -> &'static [(Kind, GeneratorClass)] {",
             "        match self {"]
    for cls in generators:
        parent = next((c for c in cls.__mro__[1:] if c in generators), None)
        inherited = dict(methods(parent, Generator)) if parent else {}
        rows = ", ".join(
            f"(Kind::{k.__name__}, GeneratorClass::{variant(o, 'Generator')})"
            for k, o in methods(cls, Generator)
            if inherited.get(k) is not o
        )
        ref = POOL.ref("G", "&[(Kind, GeneratorClass)]", f"&[{rows}]")
        body.append(f"            Self::{variant(cls, 'Generator')} => {ref},")
    body.append("            Self::DataFusion => super::datafusion::DATAFUSION_METHODS,")
    body += ["        }", "    }", "}", ""]

    body += overrides_impl("Parser", parsers, Parser)
    body += overrides_impl("Generator", generators, Generator)

    names = {Dialect.get_or_raise(name).__class__: name for name in dialect_names()}
    entries = [
        (
            names[cls],
            f"    DialectData {{ name: {text(names[cls])}, class_name: {text(cls.__name__)}, "
            f"parser: ParserClass::{variant(cls.parser_class, 'Parser')}, "
            f"generator: GeneratorClass::{variant(cls.generator_class, 'Generator')}, "
            f"flags: &{constant(variant(cls, 'Dialect'))}_DIALECTFLAGS }},",
        )
        for cls in dialects
    ]
    entries.append((
        "datafusion",
        '    DialectData { name: "datafusion", class_name: "DataFusion", '
        "parser: ParserClass::DataFusion, generator: GeneratorClass::DataFusion, "
        "flags: &super::datafusion::DATAFUSION_DIALECTFLAGS },",
    ))
    entries.sort(key=lambda item: item[0])
    body += ["/// Every dialect by its sqlglot name, sorted.",
             f"pub static DIALECTS: [DialectData; {len(entries)}] = ["]
    body += [line for _, line in entries]
    body += ["];", ""]

    enums = sorted({type(v) for c in dialects for v in [c.NORMALIZATION_STRATEGY]}, key=str)
    head = [
        "//! Generated by tools/gen_dialects.py from sqlglot's live classes. Do not edit.",
        "",
        "use super::{",
        "    AliasPrecedence, ClassFlag, DialectData, Entry, IsPredicatePrecedence, NormalizationStrategy,",
        "    PropertiesLocation, TokenSet, UsingColumnOrder,",
        "};",
        "use crate::ast::{DType, Kind};",
        "use crate::tokens::TokenType;",
        "",
    ]
    assert [e.__name__ for e in enums] == ["NormalizationStrategy"]
    return "\n".join(head + POOL.lines() + [""] + body)


if __name__ == "__main__":
    output = Path(sys.argv[2])
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(generate())
