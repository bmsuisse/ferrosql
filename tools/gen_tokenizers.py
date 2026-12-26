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
    return f'"{lit(x)}".into()'


def ch(c):
    return "'\\''" if c == "'" else "'\\\\'" if c == "\\" else f"'{c}'"


def tt(t):
    return f"T::{t.name}"


def vec(items):
    return "vec![" + ", ".join(items) + "]"


def pairs(items):
    split = [(i, i) if isinstance(i, str) else i for i in items]
    return vec(f"({s(a)}, {s(b)})" for a, b in split)


def scalar_fields(k, d):
    """Every non-map field, as Rust text. `k` is a tokenizer class, `d` its dialect."""
    pattern = lambda p: PATTERNS[p.pattern if p is not None else None]  # noqa: E731
    flag = lambda v: str(bool(v)).lower()  # noqa: E731
    tokens = lambda items: vec(tt(t) for t in sorted(items, key=lambda t: t.name))  # noqa: E731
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
        "string_escapes": vec(map(s, k.STRING_ESCAPES)),
        "byte_string_escapes": vec(map(s, k.BYTE_STRING_ESCAPES)),
        "identifier_escapes": vec(map(s, k.IDENTIFIER_ESCAPES)),
        "hint_start": s(k.HINT_START),
        "comments": vec(
            f"({s(c)}, None)" if isinstance(c, str) else f"({s(c[0])}, Some({s(c[1])}))"
            for c in k.COMMENTS
        ),
        "var_single_tokens": vec(map(ch, sorted(k.VAR_SINGLE_TOKENS))),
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
        "unquoted_path_terminators": vec(map(ch, sorted(k.UNQUOTED_PATH_TERMINATORS))),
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
    """Statements turning the base settings into those of `k`."""
    lines = [f"c.{f} = {v};" for f, v in scalar_fields(k, d).items() if v != BASE[0][f]]
    for field, new in map_fields(k, d).items():
        old = BASE[1][field]
        removed = [key for key in old if key not in new]
        if len(removed) > len(old) // 2:
            lines.append(f"c.{field}.clear();")
            removed, old = [], {}
        borrow = "&" if field == "single_tokens" else ""
        lines += [f"c.{field}.remove({borrow}{key.removesuffix('.into()')});" for key in removed]
        added = [f"({key}, {v})" for key, v in new.items() if old.get(key) != v]
        if added:
            lines.append(f"c.{field}.extend([{', '.join(added)}]);")
    return lines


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


def pattern(items):
    return " | ".join(f'"{n}"' for n in items)


src = [
    "//! Generated by `tools/gen_tokenizers.py` from sqlglot's classes. Do not edit.",
    "",
    "use crate::tokens::{HeredocTagPattern, HexStringWhitespace, TokenType as T, TokenizerConfig};",
    "",
]
for table, groups in tables.items():
    src += [
        "/// The settings of a dialect by name (`\"\"` is the base dialect).",
        f"pub fn {table}(dialect: &str) -> Option<TokenizerConfig> {{",
        # A function per arm: as one, their temporaries make a debug frame of over 200 KB.
        "    let settings: fn(&mut TokenizerConfig) = match dialect {",
    ]
    for lines, group in groups.items():
        src.append(f"        {pattern(group)} => |{'c' if lines else '_'}| {{{' '.join(lines)}}},")
    src += [
        "        _ => return None,",
        "    };",
        "    let mut c = TokenizerConfig::default();",
        "    settings(&mut c);",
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
