"""Writes `optimizer/typing/data.rs` from the live `EXPRESSION_METADATA` of every dialect.

    PYTHONHASHSEED=0 python3 tools/gen_typing.py SQLGLOT_CHECKOUT

A lambda becomes a data rule or a call of the method it names; a named function `f` of
`typing/m.py` is written by hand as `rules::m_f`.
"""

import pathlib
import sys

sys.path.insert(0, sys.argv[1])

from sqlglot import exp  # noqa: E402
from sqlglot.dialects.dialect import Dialect, Dialects  # noqa: E402
from sqlglot.optimizer.annotate_types import TypeAnnotator  # noqa: E402

OUT = pathlib.Path(__file__).parent.parent / "crates/ferrosql-core/src/optimizer/typing/data.rs"

METHODS = {
    "_annotate_binary",
    "_annotate_unary",
    "_annotate_by_array_element",
    "_annotate_timeunit",
    "_annotate_map",
    "_annotate_bracket",
    "_annotate_div",
    "_annotate_dot",
    "_annotate_explode",
    "_annotate_extract",
    "_annotate_literal",
    "_annotate_struct",
    "_annotate_to_map",
    "_annotate_unnest",
    "_annotate_within_group",
    "_annotate_subquery",
}


def member(dtype):
    # `DType` in Rust spells `TIMESTAMP_S` as `TIMESTAMPS`.
    name = dtype.name
    return "DType::" + (name.replace("_", "") if name.startswith("TIMESTAMP_") else name)


def strings(values):
    return ", ".join(f'"{v}"' for v in values)


def lambda_rule(func):
    code = func.__code__
    names = code.co_names
    consts = [c for c in code.co_consts if c is not None]
    file = pathlib.Path(code.co_filename).stem
    words = [c for c in consts if isinstance(c, str)]
    flags = [c for t in consts if isinstance(t, tuple) for c in t]
    first = names[0] if names else ""

    if not names:
        return "Keep"
    if first == "annotate_negated_literal":
        return f"Call(rules::{file}_neg)"
    if first == "_annotate_by_args" and names == ("_annotate_by_args",):
        promote, array = str("promote" in flags).lower(), str("array" in flags).lower()
        return f"ByArgs(&[{strings(words)}], {promote}, {array})"
    if first == "_annotate_by_args" and words == ["ifs", "true", "default"]:
        return "Call(rules::case)"
    if first == "_annotate_by_args" and "count" in words:
        return "Call(rules::min_max)"
    if first == "_annotate_by_args" and "quantile" in words:
        return "Call(rules::spark2_approx_quantile)"
    if first in METHODS and words in ([], ["coerce_integer_operands"]) and len(names) == 1:
        if first == "_annotate_div" and consts:
            return "Call(rules::coercing_div)"
        name = first.removeprefix("_annotate_")
        return f"Call(rules::{'r#struct' if name == 'struct' else name})"
    if names[0] == "_set_type":
        if "from_str" in names or "build" in names:
            return f'Type("{words[0]}")'
        if "literal_type" in names:
            return "Call(rules::literal_type)"
        if "get_udf_type" in names:
            return "Call(rules::udf)"
        if words == ["to"]:
            return "Call(rules::to_type)"
        for flag in ("big_int", "with_tz", "to_json", "is_character", "source_tz"):
            if flag in words:
                yes, no = [n for n in names[names.index("DType") + 1 :]][:2]
                return f'Flag("{flag}", DType::{yes}, DType::{no})'
    if first == "annotate_array_of" and "MAP" in names:
        return f"Call(rules::map_{'values' if 1 in consts else 'keys'})"
    if first == "annotate_array_of" and "element_type" in names:
        return "Call(rules::array_distinct)"
    if first == "annotate_array_of":
        return "Call(rules::array_unique_agg)"
    if first == "annotate_array_args":
        return f"Call(rules::{'presto_array_args' if 'iter_expressions' in names else 'array_union'})"
    if first == "annotate_array_transform":
        return "Call(rules::zip_with)"
    special = {
        "_annotate_date_func": "bigquery_date_func",
        "_annotate_by_args_with_coerce": "bigquery_by_args_with_coerce",
        "_annotate_by_args_approx_top": "bigquery_approx_top",
        "_annotate_int_pair_as_double": "bigquery_int_pair_as_double",
    }
    if first in special:
        return f"Call(rules::{special[first]})"
    if file == "bigquery" and "_annotate_bracket" in names:
        return "Call(rules::bigquery_bracket)"
    if file == "bigquery" and "_annotate_dot" in names:
        return "Call(rules::bigquery_dot)"
    if file == "snowflake" and "_annotate_bracket" in names:
        return "Call(rules::snowflake_bracket)"
    if file == "snowflake" and "FLOAT_TYPES" in names:
        return "Call(rules::snowflake_sign)"
    if file == "presto" and "DOUBLE" in names:
        return "Call(rules::presto_rand)"
    if file == "spark2" and "all" in names:
        return "Call(rules::spark2_concat)"
    if file == "spark2" and first == "_annotate_by_similar_args":
        return "Call(rules::spark2_pad)"
    raise ValueError(f"unknown lambda {file}:{code.co_firstlineno} {names} {consts}")


def rule(spec):
    if func := spec.get("annotator"):
        if func.__name__ == "<lambda>":
            return lambda_rule(func)
        module = pathlib.Path(func.__code__.co_filename).stem
        if module == "__init__":
            module = "typing"
        return f"Call(rules::{module}_{func.__name__.lstrip('_')})"
    returns = spec["returns"]
    if isinstance(returns, exp.DataType):
        # evaluated when sqlglot imports, so in the base dialect
        return f'BaseType("{returns.sql()}")'
    return f"Returns({member(returns)})"


classes = sorted({Dialect.get_or_raise(name).__class__: 0 for name in [*(d.value for d in Dialects), "singlestore"]}, key=lambda c: len(c.__mro__))
classes.sort(key=lambda c: c is not Dialect)
tables = {c: {k: rule(v) for k, v in c.EXPRESSION_METADATA.items()} for c in classes}
base = tables[Dialect]


def ident(cls):
    return cls.__name__.lower()


def parent_of(cls):
    return next(p for p in cls.__mro__[1:] if p in tables)


out = [
    "// Generated by tools/gen_typing.py. Do not edit.",
    "",
    "use super::{Rule, Rule::*, rules};",
    "use crate::ast::{DType, Kind};",
]
emitted = {}
for cls in classes:
    table = tables[cls]
    if cls is not Dialect:
        parent = parent_of(cls)
        missing = set(tables[parent]) - set(table)
        assert not missing, (cls, missing)
        diff = {k: v for k, v in table.items() if tables[parent].get(k) != v}
    else:
        parent, diff = None, table
    if parent is not None and not diff:
        emitted[cls] = emitted[parent]
        continue
    emitted[cls] = ident(cls)
    by_rule = {}
    for kind, value in diff.items():
        by_rule.setdefault(value, []).append(kind.__name__)
    out.append(f"\nfn {ident(cls)}(kind: Kind) -> Option<Rule> {{\n    Some(match kind {{")
    for value, kinds in sorted(by_rule.items()):
        pattern = " | ".join(f"Kind::{k}" for k in sorted(kinds))
        out.append(f"        {pattern} => {value},")
    fallback = f"return {emitted[parent]}(kind)" if parent else "return None"
    out.append(f"        _ => {fallback},\n    }})\n}}")

out.append("""
/// What `annotate_types` reads of one dialect class, beyond its `DialectFlags`.
pub struct Typing {
    pub metadata: fn(Kind) -> Option<Rule>,
    pub supports_null_type: bool,
    pub prioritize_non_literal_types: bool,
    pub query_results_are_structs: bool,
    /// `INT_LITERAL_TYPES`: the type of the first bound a value does not exceed.
    pub int_literal_types: &'static [(Option<i128>, DType)],
}

pub fn typing(class_name: &str) -> Typing {
    match class_name {""")


def flag(value):
    return str(bool(value)).lower()


def clamped(value):
    """`TypeAnnotator::int_of`: the ends of `i128` stand for the numbers beyond them."""
    if value < -(2**127):
        return -(2**127)
    if value == -(2**127):
        return -(2**127) + 1
    if value == 2**127:
        return 2**127 - 3
    if value > 2**127:
        return 2**127 - 2 if value < 2**128 else 2**127 - 1
    return max(-(2**127) + 2, min(value, 2**127 - 4))


def bounds(cls):
    items = []
    for bound, dtype in cls.INT_LITERAL_TYPES:
        if bound is None:
            text = "None"
        else:
            text = f"Some({clamped(bound)})"
        items.append(f"({text}, {member(dtype)})")
    return ", ".join(items)


def entry(pattern, cls):
    return f"""        {pattern} => Typing {{
            metadata: {emitted[cls]},
            supports_null_type: {flag(cls.SUPPORTS_NULL_TYPE)},
            prioritize_non_literal_types: {flag(cls.PRIORITIZE_NON_LITERAL_TYPES)},
            query_results_are_structs: {flag(cls.QUERY_RESULTS_ARE_STRUCTS)},
            int_literal_types: &[{bounds(cls)}],
        }},"""


for cls in classes:
    if cls is not Dialect:
        out.append(entry(f'"{cls.__name__}"', cls))
out.append(entry("_", Dialect))
out.append("    }\n}")

default = TypeAnnotator.COERCES_TO
pairs = ", ".join(
    f"({member(k)}, &[{', '.join(member(t) for t in sorted(v, key=lambda d: d.name))}])"
    for k, v in default.items()
)
out.append(f"\npub const COERCES_TO: &[(DType, &[DType])] = &[{pairs}];")
OUT.parent.mkdir(parents=True, exist_ok=True)
OUT.write_text("\n".join(out) + "\n")
