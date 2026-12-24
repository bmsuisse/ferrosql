//! The class attributes of `Dialect` and its `Generator` that callers read by name.

use super::DialectData;
use crate::ast::{DType, Kind};
use crate::tokens::TokenType;

/// The value of a class attribute.
#[derive(Debug, PartialEq)]
pub enum Attribute {
    Str(&'static str),
    /// The keys of a `dict` keyed by data types, in insertion order.
    DTypes(Vec<DType>),
    /// A `set` of strings.
    Names(Vec<&'static str>),
    /// A `set` of token types.
    Tokens(Vec<TokenType>),
    /// A `dict` of strings, in insertion order.
    Pairs(&'static [(&'static str, &'static str)]),
    Bool(bool),
    /// A tuple of expression classes.
    Kinds(&'static [Kind]),
    /// A `dict` from a character to its code point.
    Chars(&'static [(char, u8)]),
}

/// `getattr(cls, name)` on a dialect class, its generator or its module.
///
/// ```
/// use ferrosql_core::dialects::{Attribute, Dialect, class_attribute};
///
/// let mysql = Dialect::get_or_raise("mysql")?;
/// let start = class_attribute(mysql.data, "IDENTIFIER_START");
/// assert_eq!(start, Some(Attribute::Str("`")));
/// # Ok::<(), ferrosql_core::errors::SqlglotError>(())
/// ```
pub fn class_attribute(data: &DialectData, name: &str) -> Option<Attribute> {
    let dialect = data.flags;
    let generator = data.generator.flags();
    let keys = |map: Option<&'static [(DType, &'static str)]>| {
        map.map(|map| Attribute::DTypes(map.iter().map(|&(key, _)| key).collect()))
    };
    Some(match name {
        "IDENTIFIER_START" => Attribute::Str(dialect.identifier_start),
        "IDENTIFIER_END" => Attribute::Str(dialect.identifier_end),
        "QUOTE_START" => Attribute::Str(dialect.quote_start),
        "QUOTE_END" => Attribute::Str(dialect.quote_end),
        "SUPPORTED_SETTINGS" => Attribute::Names(dialect.supported_settings.to_vec()),
        "CREATABLES" => {
            let set = &data.parser.flags().creatables;
            let tokens = TokenType::VARIANTS.iter();
            Attribute::Tokens(
                tokens
                    .copied()
                    .filter(|&token| set.contains(token))
                    .collect(),
            )
        }
        "SUPPORTS_FORWARD_ALIAS_REFS" => Attribute::Bool(dialect.supports_forward_alias_refs),
        "PREFER_PROJECTION_ALIASES_IN_DOT_PATHS" => {
            Attribute::Bool(dialect.prefer_projection_aliases_in_dot_paths)
        }
        "CANONICAL_TIME_FORMAT" if data.name == "hive" => {
            Attribute::Str(crate::generators::hive::CANONICAL_TIME_FORMAT)
        }
        "LAX_TO_NON_PADDED_FORMATS" if data.name == "hive" => {
            Attribute::Pairs(&crate::generators::hive::LAX_TO_NON_PADDED_FORMATS)
        }
        "TIME_MAPPING" => Attribute::Pairs(dialect.time_mapping),
        "FORMAT_MAPPING" => Attribute::Pairs(dialect.format_mapping),
        "INVERSE_TIME_MAPPING" => Attribute::Pairs(dialect.inverse_time_mapping),
        // The keys of the `dict`
        "DESCRIBE_QUALIFIER_PARSERS" => {
            let lineage = data.parser.lineage().iter();
            let tables = lineage.map(|class| class.flags().describe_qualifier_parsers);
            Attribute::Names(tables.flatten().map(|&(key, _)| key).collect())
        }
        "DATE_PART_MAPPING" => Attribute::Pairs(dialect.date_part_mapping),
        // py: parsers/exasol.py::DATE_UNITS
        "DATE_UNITS" if data.name == "exasol" => {
            Attribute::Names(crate::generators::exasol::DATE_UNITS.to_vec())
        }
        "INITCAP_DEFAULT_DELIMITER_CHARS" => {
            Attribute::Str(dialect.initcap_default_delimiter_chars)
        }
        "CHAR_CAST_MAPPING" => keys(generator.char_cast_mapping)?,
        "SIGNED_CAST_MAPPING" => keys(generator.signed_cast_mapping)?,
        "STRING_TYPE_MAPPING" => keys(generator.string_type_mapping)?,
        "IGNORE_RESPECT_NULLS_WINDOW_FUNCTIONS" => {
            Attribute::Kinds(generator.ignore_respect_nulls_window_functions?)
        }
        // py: generators/duckdb.py::WS_CONTROL_CHARS_TO_DUCK
        "WS_CONTROL_CHARS_TO_DUCK" if data.name == "duckdb" => {
            Attribute::Chars(crate::generators::duckdb::WS_CONTROL_CHARS)
        }
        _ => return None,
    })
}
