"""Writes the per-dialect tokenizer settings, read from sqlglot's own classes.

usage: python3 -I tools/gen_tokenizers.py SQLGLOT_CHECKOUT OUTPUT
"""

import sys

sys.dont_write_bytecode = True
ref, out = sys.argv[1], sys.argv[2]
sys.path.insert(0, ref)
from sqlglot.dialects import DIALECTS  # noqa: E402
from sqlglot.dialects.athena import _TrinoTokenizer  # noqa: E402
from sqlglot.dialects.dialect import Dialect  # noqa: E402
from sqlglot.tokens import Tokenizer  # noqa: E402

PATTERNS = {
    r"[^0-9$][^$]*": "Some(HeredocTagPattern::Materialize)",
    r"\w+": "Some(HeredocTagPattern::Risingwave)",
    r"[^\S\x1c-\x1f]+": "Some(HexStringWhitespace::Trino)",
    None: "None",
}


def lit(x):
    """A Rust literal for a str or char, escaping everything that needs it."""
    return "".join(
        c if " " <= c <= "~" and c not in '\\"' else f"\\u{{{ord(c):x}}}" for c in x
    )


def s(x):
    return f'"{lit(x)}"'


def ch(c):
    return "'\\''" if c == "'" else "'\\\\'" if c == "\\" else f"'{c}'"


def tt(t):
    return f"T::{t.name}"


def slice_of(items):
    return "&[" + ", ".join(items) + "]"


def pairs(items):
    split = [(i, i) if isinstance(i, str) else i for i in items]
    return slice_of(f"({s(a)}, {s(b)})" for a, b in split)


SCALAR_FIELDS = (
    ("quotes", "Option<&'static [(&'static str, &'static str)]>", "pairs"),
    ("identifiers", "Option<&'static [(&'static str, &'static str)]>", "pairs"),
    ("bit_strings", "Option<&'static [(&'static str, &'static str)]>", "pairs"),
    ("byte_strings", "Option<&'static [(&'static str, &'static str)]>", "pairs"),
    ("hex_strings", "Option<&'static [(&'static str, &'static str)]>", "pairs"),
    ("hex_string_whitespace", "Option<Option<HexStringWhitespace>>", "copy"),
    ("national_raw_strings", "Option<&'static [(&'static str, &'static str)]>", "pairs"),
    ("raw_strings", "Option<&'static [(&'static str, &'static str)]>", "pairs"),
    ("heredoc_strings", "Option<&'static [(&'static str, &'static str)]>", "pairs"),
    ("unicode_strings", "Option<&'static [(&'static str, &'static str)]>", "pairs"),
    ("unicode_identifiers", "Option<&'static [(&'static str, &'static str)]>", "pairs"),
    ("string_escapes", "Option<&'static [&'static str]>", "strs"),
    ("byte_string_escapes", "Option<&'static [&'static str]>", "strs"),
    ("identifier_escapes", "Option<&'static [&'static str]>", "strs"),
    ("hint_start", "Option<&'static str>", "into"),
    ("comments", "Option<&'static [(&'static str, Option<&'static str>)]>", "comments"),
    ("var_single_tokens", "Option<&'static [char]>", "to_vec"),
    ("commands", "Option<&'static [T]>", "to_vec"),
    ("command_prefix_tokens", "Option<&'static [T]>", "to_vec"),
    ("tokens_preceding_hint", "Option<&'static [T]>", "to_vec"),
    ("heredoc_tag_pattern", "Option<Option<HeredocTagPattern>>", "copy"),
    ("heredoc_tag_is_identifier", "Option<bool>", "copy"),
    ("heredoc_string_alternative", "Option<T>", "copy"),
    ("string_escapes_allowed_in_raw_strings", "Option<bool>", "copy"),
    ("drop_unknown_escapes", "Option<bool>", "copy"),
    ("numeric_escapes_are_bytes", "Option<bool>", "copy"),
    ("lone_surrogate_replacement", "Option<&'static str>", "into"),
    ("nested_comments", "Option<bool>", "copy"),
    ("dash_comment_requires_boundary", "Option<bool>", "copy"),
    ("comments_terminate_at_newline_only", "Option<bool>", "copy"),
    ("unquoted_path_terminators", "Option<&'static [char]>", "to_vec"),
    ("numbers_can_have_decimals", "Option<bool>", "copy"),
    ("numbers_can_be_underscore_separated", "Option<bool>", "copy"),
    ("identifiers_can_start_with_digit", "Option<bool>", "copy"),
    ("byte_strings_are_bytes", "Option<bool>", "copy"),
)

MAP_FIELDS = (
    ("single_tokens", "char", "T"),
    ("keywords", "&'static str", "T"),
    ("numeric_literals", "&'static str", "&'static str"),
    ("numeric_escapes", "&'static str", "(i64, usize, usize, i64)"),
    ("unescaped_sequences", "&'static str", "&'static str"),
)

TOTAL_PATCH_FIELDS = len(SCALAR_FIELDS) + len(MAP_FIELDS)


def scalar_fields(k, d):
    """Every non-map field, as Rust text. `k` is a tokenizer class, `d` its dialect."""
    pattern = lambda p: PATTERNS[p.pattern if p is not None else None]  # noqa: E731
    flag = lambda v: str(bool(v)).lower()  # noqa: E731
    tokens = lambda items: slice_of(tt(t) for t in sorted(items, key=lambda t: t.name))  # noqa: E731
    return {
        "quotes": pairs(k.QUOTES),
        "identifiers": pairs(k.IDENTIFIERS),
        "bit_strings": pairs(k.BIT_STRINGS),
        "byte_strings": pairs(k.BYTE_STRINGS),
        "hex_strings": pairs(k.HEX_STRINGS),
        "hex_string_whitespace": pattern(k.HEX_STRING_WHITESPACE),
        "national_raw_strings": pairs(k.NATIONAL_RAW_STRINGS),
        "raw_strings": pairs(k.RAW_STRINGS),
        "heredoc_strings": pairs(k.HEREDOC_STRINGS),
        "unicode_strings": pairs(k.UNICODE_STRINGS),
        "unicode_identifiers": pairs(k.UNICODE_IDENTIFIERS),
        "string_escapes": slice_of(map(s, k.STRING_ESCAPES)),
        "byte_string_escapes": slice_of(map(s, k.BYTE_STRING_ESCAPES)),
        "identifier_escapes": slice_of(map(s, k.IDENTIFIER_ESCAPES)),
        "hint_start": s(k.HINT_START),
        "comments": slice_of(
            f"({s(c)}, None)" if isinstance(c, str) else f"({s(c[0])}, Some({s(c[1])}))"
            for c in k.COMMENTS
        ),
        "var_single_tokens": slice_of(map(ch, sorted(k.VAR_SINGLE_TOKENS))),
        # T-SQL's `END` closes a block, so it takes no command string (docs/fixes.md).
        "commands": tokens(t for t in k.COMMANDS if t.name != "END" or "TSQL" not in (c.__name__ for c in type(d).__mro__)),
        "command_prefix_tokens": tokens(k.COMMAND_PREFIX_TOKENS),
        "tokens_preceding_hint": tokens(k.TOKENS_PRECEDING_HINT),
        "heredoc_tag_pattern": pattern(k.HEREDOC_TAG_PATTERN),
        "heredoc_tag_is_identifier": flag(k.HEREDOC_TAG_IS_IDENTIFIER),
        "heredoc_string_alternative": tt(k.HEREDOC_STRING_ALTERNATIVE),
        "string_escapes_allowed_in_raw_strings": flag(k.STRING_ESCAPES_ALLOWED_IN_RAW_STRINGS),
        "drop_unknown_escapes": flag(k.DROP_UNKNOWN_ESCAPES),
        "numeric_escapes_are_bytes": flag(k.NUMERIC_ESCAPES_ARE_BYTES),
        "lone_surrogate_replacement": s(k.LONE_SURROGATE_REPLACEMENT),
        "nested_comments": flag(k.NESTED_COMMENTS),
        "dash_comment_requires_boundary": flag(k.DASH_COMMENT_REQUIRES_BOUNDARY),
        "comments_terminate_at_newline_only": flag(k.COMMENTS_TERMINATE_AT_NEWLINE_ONLY),
        "unquoted_path_terminators": slice_of(map(ch, sorted(k.UNQUOTED_PATH_TERMINATORS))),
        "numbers_can_have_decimals": flag(k.NUMBERS_CAN_HAVE_DECIMALS),
        "numbers_can_be_underscore_separated": flag(d.NUMBERS_CAN_BE_UNDERSCORE_SEPARATED),
        "identifiers_can_start_with_digit": flag(d.IDENTIFIERS_CAN_START_WITH_DIGIT),
        "byte_strings_are_bytes": flag(d.BYTE_STRING_IS_BYTES_TYPE),
    }


def map_fields(k, d):
    return {
        "single_tokens": {ch(a): tt(b) for a, b in k.SINGLE_TOKENS.items()},
        "keywords": {s(a): tt(b) for a, b in k.KEYWORDS.items()},
        "numeric_literals": {s(a): s(b) for a, b in k.NUMERIC_LITERALS.items()},
        "numeric_escapes": {s(a): str(tuple(b)) for a, b in k.NUMERIC_ESCAPES.items()},
        "unescaped_sequences": {s(a): s(b) for a, b in d.UNESCAPED_SEQUENCES.items()},
    }


BASE = (scalar_fields(Tokenizer, Dialect()), map_fields(Tokenizer, Dialect()))


def body(k, d):
    """Patch field initializers turning the base settings into those of `k`."""
    inits = [f"{f}: Some({v})" for f, v in scalar_fields(k, d).items() if v != BASE[0][f]]
    for field, new in map_fields(k, d).items():
        old = BASE[1][field]
        removed = [key for key in old if key not in new]
        clear = len(removed) > len(old) // 2
        if clear:
            removed, old = [], {}
        added = [f"({key}, {v})" for key, v in new.items() if old.get(key) != v]
        mp = []
        if clear:
            mp.append("clear: true")
        if removed:
            mp.append(f"remove: {slice_of(removed)}")
        if added:
            mp.append(f"add: {slice_of(added)}")
        if mp:
            if len(mp) < 3:
                mp.append("..MapPatch::EMPTY")
            inits.append(f"{field}: MapPatch {{ {', '.join(mp)} }}")
    return inits


names = sorted(name.lower() for name in DIALECTS)
entries = {}  # function name -> (match patterns, lines)
tables = {"tokenizer_config": {}, "jsonpath_tokenizer_config": {}}
var_tokens, wildcard = {}, []


def add(table, name, lines):
    tables[table].setdefault(tuple(lines), []).append(name)


for name in ["", *names, "athena_trino"]:
    if name == "athena_trino":
        dialect = Dialect.get_or_raise("athena")
        add("tokenizer_config", name, body(_TrinoTokenizer, dialect))
        continue
    dialect = Dialect.get_or_raise(name)
    add("tokenizer_config", name, body(dialect.tokenizer_class if name else Tokenizer, dialect))
    path = dialect.jsonpath_tokenizer_class
    add("jsonpath_tokenizer_config", name, body(path, dialect))
    extra = sorted(t.name for t in path.VAR_TOKENS if t.name != "VAR")
    var_tokens.setdefault(tuple(extra), []).append(name)
    if dialect.JSON_PATH_SINGLE_DOT_IS_WILDCARD:
        wildcard.append(name)

# DataFusion is not in upstream sqlglot; it matches Postgres except FLOAT is Float32 (T::FLOAT).
pg_tok = next(inits for inits, group in tables["tokenizer_config"].items() if "postgres" in group)
df_tok = tuple(
    line.replace('("FLOAT", T::DOUBLE), ', "").replace(', ("FLOAT", T::DOUBLE)', "")
    for line in pg_tok
)
assert df_tok != pg_tok, "expected ('FLOAT', T::DOUBLE) in postgres tokenizer keywords"
add("tokenizer_config", "datafusion", df_tok)
pg_jp = next(inits for inits, group in tables["jsonpath_tokenizer_config"].items() if "postgres" in group)
add("jsonpath_tokenizer_config", "datafusion", pg_jp)


def pattern(items):
    return " | ".join(f'"{n}"' for n in items)


def apply_line(name, kind):
    if kind == "pairs":
        return f"    if let Some(v) = p.{name} {{ c.{name} = pairs(v); }}"
    if kind == "strs":
        return f"    if let Some(v) = p.{name} {{ c.{name} = strs(v); }}"
    if kind == "comments":
        return (
            f"    if let Some(v) = p.{name} {{"
            f" c.{name} = v.iter().map(|&(a, b)| (a.into(), b.map(Into::into))).collect(); }}"
        )
    if kind == "to_vec":
        return f"    if let Some(v) = p.{name} {{ c.{name} = v.to_vec(); }}"
    if kind == "into":
        return f"    if let Some(v) = p.{name} {{ c.{name} = v.into(); }}"
    return f"    if let Some(v) = p.{name} {{ c.{name} = v; }}"


def patch_expr(inits):
    if not inits:
        return "&Patch::EMPTY"
    tail = ", ..Patch::EMPTY" if len(inits) < TOTAL_PATCH_FIELDS else ""
    return f"&Patch {{ {', '.join(inits)}{tail} }}"


src = [
    "//! Generated by `tools/gen_tokenizers.py` from sqlglot's classes. Do not edit.",
    "",
    "use std::collections::BTreeMap;",
    "",
    "use crate::tokens::{HeredocTagPattern, HexStringWhitespace, TokenType as T, TokenizerConfig};",
    "",
    "struct MapPatch<K: 'static, V: 'static> {",
    "    clear: bool,",
    "    remove: &'static [K],",
    "    add: &'static [(K, V)],",
    "}",
    "",
    "impl<K: 'static, V: 'static> MapPatch<K, V> {",
    "    const EMPTY: Self = Self { clear: false, remove: &[], add: &[] };",
    "}",
    "",
    "struct Patch {",
    *[f"    {name}: {ty}," for name, ty, _ in SCALAR_FIELDS],
    *[f"    {name}: MapPatch<{k}, {v}>," for name, k, v in MAP_FIELDS],
    "}",
    "",
    "impl Patch {",
    "    const EMPTY: Self = Self {",
    *[f"        {name}: None," for name, _, _ in SCALAR_FIELDS],
    *[f"        {name}: MapPatch::EMPTY," for name, _, _ in MAP_FIELDS],
    "    };",
    "}",
    "",
    "fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {",
    "    items.iter().map(|&(a, b)| (a.into(), b.into())).collect()",
    "}",
    "",
    "fn strs(items: &[&str]) -> Vec<String> {",
    "    items.iter().map(|&s| s.into()).collect()",
    "}",
    "",
    "fn apply_str_map<V: Copy, MV: From<V>>(",
    "    map: &mut BTreeMap<String, MV>,",
    "    p: &MapPatch<&'static str, V>,",
    ") {",
    "    if p.clear {",
    "        map.clear();",
    "    }",
    "    for &k in p.remove {",
    "        map.remove(k);",
    "    }",
    "    for &(k, v) in p.add {",
    "        map.insert(k.into(), v.into());",
    "    }",
    "}",
    "",
    "fn apply(c: &mut TokenizerConfig, p: &Patch) {",
    *[apply_line(name, kind) for name, _, kind in SCALAR_FIELDS],
    "    if p.single_tokens.clear {",
    "        c.single_tokens.clear();",
    "    }",
    "    for k in p.single_tokens.remove {",
    "        c.single_tokens.remove(k);",
    "    }",
    "    for &(k, v) in p.single_tokens.add {",
    "        c.single_tokens.insert(k, v);",
    "    }",
    "    apply_str_map(&mut c.keywords, &p.keywords);",
    "    apply_str_map(&mut c.numeric_literals, &p.numeric_literals);",
    "    apply_str_map(&mut c.numeric_escapes, &p.numeric_escapes);",
    "    apply_str_map(&mut c.unescaped_sequences, &p.unescaped_sequences);",
    "}",
    "",
]
for table, groups in tables.items():
    src += [
        "/// The settings of a dialect by name (`\"\"` is the base dialect).",
        f"pub fn {table}(dialect: &str) -> Option<TokenizerConfig> {{",
        # Data tables rather than per-dialect closures to keep code size small.
        "    let patch: &'static Patch = match dialect {",
    ]
    for inits, group in groups.items():
        src.append(f"        {pattern(group)} => {patch_expr(inits)},")
    src += [
        "        _ => return None,",
        "    };",
        "    let mut c = TokenizerConfig::default();",
        "    apply(&mut c, patch);",
        "    Some(c)",
        "}",
        "",
    ]
src += [
    "/// `JSONPathTokenizer.VAR_TOKENS` of a dialect.",
    "pub fn jsonpath_var_tokens(dialect: &str) -> &'static [T] {",
    "    match dialect {",
]
for extra, group in var_tokens.items():
    if extra:
        src.append(f"        {pattern(group)} => &[T::VAR, {', '.join('T::' + t for t in extra)}],")
src += [
    "        _ => &[T::VAR],",
    "    }",
    "}",
    "",
    "/// `Dialect.JSON_PATH_SINGLE_DOT_IS_WILDCARD`.",
    "pub fn json_path_single_dot_is_wildcard(dialect: &str) -> bool {",
    f"    matches!(dialect, {pattern(wildcard)})",
    "}",
]
with open(out, "w", encoding="utf-8") as f:
    f.write("\n".join(src) + "\n")
