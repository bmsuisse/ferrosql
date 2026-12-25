//! The class attributes of `Dialect` and its `Generator` that callers read by name.

use super::DialectData;
use crate::ast::{DType, Kind};
use crate::tokens::TokenType;

/// The value of a class attribute.
#[derive(Debug, PartialEq)]
pub enum Attribute {
    Str(&'static str),
    /// A `dict` from data types to strings, in insertion order.
    DTypes(&'static [(DType, &'static str)]),
    /// A `set` of strings.
    Names(Vec<&'static str>),
    /// A `set` of token types.
    Tokens(Vec<TokenType>),
    /// A `dict` of strings, in insertion order.
    Pairs(&'static [(&'static str, &'static str)]),
    Bool(bool),
    Int(i64),
    /// `None`.
    Null,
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
        "CHAR_CAST_MAPPING" => Attribute::DTypes(generator.char_cast_mapping?),
        "SIGNED_CAST_MAPPING" => Attribute::DTypes(generator.signed_cast_mapping?),
        "STRING_TYPE_MAPPING" => Attribute::DTypes(generator.string_type_mapping?),
        "IGNORE_RESPECT_NULLS_WINDOW_FUNCTIONS" => {
            Attribute::Kinds(generator.ignore_respect_nulls_window_functions?)
        }
        // py: generators/duckdb.py::WS_CONTROL_CHARS_TO_DUCK
        "WS_CONTROL_CHARS_TO_DUCK" if data.name == "duckdb" => {
            Attribute::Chars(crate::generators::duckdb::WS_CONTROL_CHARS)
        }
        "ALIAS_POST_TABLESAMPLE" => Attribute::Bool(dialect.alias_post_tablesample),
        "ALIAS_POST_VERSION" => Attribute::Bool(dialect.alias_post_version),
        "ALTER_TABLE_ADD_REQUIRED_FOR_EACH_COLUMN" => {
            Attribute::Bool(dialect.alter_table_add_required_for_each_column)
        }
        "ALTER_TABLE_DROP_REQUIRED_FOR_EACH_COLUMN" => {
            Attribute::Bool(dialect.alter_table_drop_required_for_each_column)
        }
        "ALTER_TABLE_SUPPORTS_CASCADE" => Attribute::Bool(dialect.alter_table_supports_cascade),
        "ANNOTATE_ALL_SCOPES" => Attribute::Bool(dialect.annotate_all_scopes),
        "ARRAY_FUNCS_PROPAGATES_NULLS" => Attribute::Bool(dialect.array_funcs_propagates_nulls),
        "ARRAY_REMOVE_PROPAGATES_NULLS" => Attribute::Bool(dialect.array_remove_propagates_nulls),
        "ASCII_ONLY_NORMALIZATION" => Attribute::Bool(dialect.ascii_only_normalization),
        "BYTE_STRINGS_SUPPORT_ESCAPED_SEQUENCES" => {
            Attribute::Bool(dialect.byte_strings_support_escaped_sequences)
        }
        "BYTE_STRING_IS_BYTES_TYPE" => Attribute::Bool(dialect.byte_string_is_bytes_type),
        "COALESCE_COMPARISON_NON_STANDARD" => {
            Attribute::Bool(dialect.coalesce_comparison_non_standard)
        }
        "CONCAT_COALESCE" => Attribute::Bool(dialect.concat_coalesce),
        "CONCAT_WS_COALESCE" => Attribute::Bool(dialect.concat_ws_coalesce),
        "COPY_PARAMS_ARE_CSV" => Attribute::Bool(dialect.copy_params_are_csv),
        "DISABLES_ALIAS_REF_EXPANSION" => Attribute::Bool(dialect.disables_alias_ref_expansion),
        "DPIPE_IS_STRING_CONCAT" => Attribute::Bool(dialect.dpipe_is_string_concat),
        "EXCLUDES_PSEUDOCOLUMNS_FROM_STAR" => {
            Attribute::Bool(dialect.excludes_pseudocolumns_from_star)
        }
        "EXPAND_ONLY_GROUP_ALIAS_REF" => Attribute::Bool(dialect.expand_only_group_alias_ref),
        "FOLD_MIXED_TEMPORAL_COMPARISONS" => {
            Attribute::Bool(dialect.fold_mixed_temporal_comparisons)
        }
        "FORCE_EARLY_ALIAS_REF_EXPANSION" => {
            Attribute::Bool(dialect.force_early_alias_ref_expansion)
        }
        "GROUP_BY_POSITIONS" => Attribute::Bool(dialect.group_by_positions),
        "HAS_DISTINCT_ARRAY_CONSTRUCTORS" => {
            Attribute::Bool(dialect.has_distinct_array_constructors)
        }
        "HEX_LOWERCASE" => Attribute::Bool(dialect.hex_lowercase),
        "HEX_STRING_IS_INTEGER_TYPE" => Attribute::Bool(dialect.hex_string_is_integer_type),
        "IDENTIFIERS_CAN_START_WITH_DIGIT" => {
            Attribute::Bool(dialect.identifiers_can_start_with_digit)
        }
        "INITCAP_SUPPORTS_CUSTOM_DELIMITERS" => {
            Attribute::Bool(dialect.initcap_supports_custom_delimiters)
        }
        "INTERSECT_BINDS_TIGHTER_THAN_UNION_AND_EXCEPT" => {
            Attribute::Bool(dialect.intersect_binds_tighter_than_union_and_except)
        }
        "JSON_EXTRACT_SCALAR_SCALAR_ONLY" => {
            Attribute::Bool(dialect.json_extract_scalar_scalar_only)
        }
        "JSON_PATH_SINGLE_DOT_IS_WILDCARD" => {
            Attribute::Bool(dialect.json_path_single_dot_is_wildcard)
        }
        "NORMALIZE_NOT_NULL" => Attribute::Bool(dialect.normalize_not_null),
        "NUMBERS_CAN_BE_UNDERSCORE_SEPARATED" => {
            Attribute::Bool(dialect.numbers_can_be_underscore_separated)
        }
        "ON_CONDITION_EMPTY_BEFORE_ERROR" => {
            Attribute::Bool(dialect.on_condition_empty_before_error)
        }
        "OUTER_COLUMNS_SHADOW_TABLE_ALIASES" => {
            Attribute::Bool(dialect.outer_columns_shadow_table_aliases)
        }
        "PREFER_CTE_ALIAS_COLUMN" => Attribute::Bool(dialect.prefer_cte_alias_column),
        "PRIORITIZE_NON_LITERAL_TYPES" => Attribute::Bool(dialect.prioritize_non_literal_types),
        "PROJECTION_ALIASES_SHADOW_SOURCE_NAMES" => {
            Attribute::Bool(dialect.projection_aliases_shadow_source_names)
        }
        "PROMOTE_TO_INFERRED_DATETIME_TYPE" => {
            Attribute::Bool(dialect.promote_to_inferred_datetime_type)
        }
        "QUERY_RESULTS_ARE_STRUCTS" => Attribute::Bool(dialect.query_results_are_structs),
        "REGEXP_EXTRACT_MISSING_GROUP_RETURNS_EMPTY" => {
            Attribute::Bool(dialect.regexp_extract_missing_group_returns_empty)
        }
        "REGEXP_EXTRACT_NO_MATCH_RETURNS_NULL" => {
            Attribute::Bool(dialect.regexp_extract_no_match_returns_null)
        }
        "REGEXP_EXTRACT_POSITION_OVERFLOW_RETURNS_NULL" => {
            Attribute::Bool(dialect.regexp_extract_position_overflow_returns_null)
        }
        "REQUIRES_PARENTHESIZED_STRUCT_ACCESS" => {
            Attribute::Bool(dialect.requires_parenthesized_struct_access)
        }
        "SAFE_DIVISION" => Attribute::Bool(dialect.safe_division),
        "SAFE_TO_ELIMINATE_DOUBLE_NEGATION" => {
            Attribute::Bool(dialect.safe_to_eliminate_double_negation)
        }
        "STAR_ILIKE_BACKSLASH_ESCAPE" => Attribute::Bool(dialect.star_ilike_backslash_escape),
        "STRICT_JSON_PATH_SYNTAX" => Attribute::Bool(dialect.strict_json_path_syntax),
        "STRICT_STRING_CONCAT" => Attribute::Bool(dialect.strict_string_concat),
        "STRINGS_SUPPORT_ESCAPED_SEQUENCES" => {
            Attribute::Bool(dialect.strings_support_escaped_sequences)
        }
        "SUPPORTS_ALIAS_REFS_IN_JOIN_CONDITIONS" => {
            Attribute::Bool(dialect.supports_alias_refs_in_join_conditions)
        }
        "SUPPORTS_COLUMN_JOIN_MARKS" => Attribute::Bool(dialect.supports_column_join_marks),
        "SUPPORTS_FIXED_SIZE_ARRAYS" => Attribute::Bool(dialect.supports_fixed_size_arrays),
        "SUPPORTS_LIMIT_ALL" => Attribute::Bool(dialect.supports_limit_all),
        "SUPPORTS_NULL_TYPE" => Attribute::Bool(dialect.supports_null_type),
        "SUPPORTS_ORDER_BY_ALL" => Attribute::Bool(dialect.supports_order_by_all),
        "SUPPORTS_POSITIONAL_COLUMN_REFS" => {
            Attribute::Bool(dialect.supports_positional_column_refs)
        }
        "SUPPORTS_STRUCT_STAR_EXPANSION" => Attribute::Bool(dialect.supports_struct_star_expansion),
        "SUPPORTS_UPDATE_OR" => Attribute::Bool(dialect.supports_update_or),
        "SUPPORTS_USER_DEFINED_TYPES" => Attribute::Bool(dialect.supports_user_defined_types),
        "SUPPORTS_VALUES_DEFAULT" => Attribute::Bool(dialect.supports_values_default),
        "TABLESAMPLE_SIZE_IS_PERCENT" => Attribute::Bool(dialect.tablesample_size_is_percent),
        "TABLES_REFERENCEABLE_AS_COLUMNS" => {
            Attribute::Bool(dialect.tables_referenceable_as_columns)
        }
        "TABLE_ALIASES_SHADOW_COLUMN_NAMES" => {
            Attribute::Bool(dialect.table_aliases_shadow_column_names)
        }
        "TYPED_DIVISION" => Attribute::Bool(dialect.typed_division),
        "UNNEST_COLUMN_ONLY" => Attribute::Bool(dialect.unnest_column_only),
        "UUID_IS_STRING_TYPE" => Attribute::Bool(dialect.uuid_is_string_type),
        "ARRAY_AGG_INCLUDES_NULLS" => dialect
            .array_agg_includes_nulls
            .map_or(Attribute::Null, Attribute::Bool),
        "LEAST_GREATEST_IGNORES_NULLS" => dialect
            .least_greatest_ignores_nulls
            .map_or(Attribute::Null, Attribute::Bool),
        // the generator's: the dialect class attribute is only ever equal to it
        "LOCKING_READS_SUPPORTED" => Attribute::Bool(generator.locking_reads_supported),
        "LOG_BASE_FIRST" => dialect
            .log_base_first
            .map_or(Attribute::Null, Attribute::Bool),
        "TRY_CAST_REQUIRES_STRING" => dialect
            .try_cast_requires_string
            .map_or(Attribute::Null, Attribute::Bool),
        "BIT_END" => dialect.bit_end.map_or(Attribute::Null, Attribute::Str),
        "BIT_START" => dialect.bit_start.map_or(Attribute::Null, Attribute::Str),
        "BYTE_END" => dialect.byte_end.map_or(Attribute::Null, Attribute::Str),
        "BYTE_START" => dialect.byte_start.map_or(Attribute::Null, Attribute::Str),
        "HEX_END" => dialect.hex_end.map_or(Attribute::Null, Attribute::Str),
        "HEX_START" => dialect.hex_start.map_or(Attribute::Null, Attribute::Str),
        "NORMALIZE_FUNCTIONS" => dialect
            .normalize_functions
            .map_or(Attribute::Bool(false), Attribute::Str),
        "ORIGINAL_NAME_META_KEY" => dialect
            .original_name_meta_key
            .map_or(Attribute::Null, Attribute::Str),
        "UNICODE_END" => dialect.unicode_end.map_or(Attribute::Null, Attribute::Str),
        "UNICODE_START" => dialect
            .unicode_start
            .map_or(Attribute::Null, Attribute::Str),
        "CONVERT_FORMAT_MAPPING" => dialect
            .convert_format_mapping
            .map_or(Attribute::Null, Attribute::Pairs),
        "FORMAT_TIME_MAPPING" => dialect
            .format_time_mapping
            .map_or(Attribute::Null, Attribute::Pairs),
        "INVERSE_JODA_TIME_MAPPING" => dialect
            .inverse_joda_time_mapping
            .map_or(Attribute::Null, Attribute::Pairs),
        "JODA_TIME_MAPPING" => dialect
            .joda_time_mapping
            .map_or(Attribute::Null, Attribute::Pairs),
        "MYSQL_INVERSE_TIME_MAPPING" => dialect
            .mysql_inverse_time_mapping
            .map_or(Attribute::Null, Attribute::Pairs),
        "VECTOR_TYPE_ALIASES" => dialect
            .vector_type_aliases
            .map_or(Attribute::Null, Attribute::Pairs),
        "CREATABLE_KIND_MAPPING" => Attribute::Pairs(dialect.creatable_kind_mapping),
        "ESCAPED_SEQUENCES" => Attribute::Pairs(dialect.escaped_sequences),
        "EXTRACT_DATE_PART_MAPPING" => Attribute::Pairs(dialect.extract_date_part_mapping),
        "IDENTIFIER_ESCAPED_SEQUENCES" => Attribute::Pairs(dialect.identifier_escaped_sequences),
        "INVERSE_CREATABLE_KIND_MAPPING" => {
            Attribute::Pairs(dialect.inverse_creatable_kind_mapping)
        }
        "INVERSE_FORMAT_MAPPING" => Attribute::Pairs(dialect.inverse_format_mapping),
        "INVERSE_VECTOR_TYPE_ALIASES" => Attribute::Pairs(dialect.inverse_vector_type_aliases),
        "UNESCAPED_SEQUENCES" => Attribute::Pairs(dialect.unescaped_sequences),
        "DATEINT_FORMAT" => Attribute::Str(dialect.dateint_format),
        "DATE_FORMAT" => Attribute::Str(dialect.date_format),
        "NULL_ORDERING" => Attribute::Str(dialect.null_ordering),
        "TIME_FORMAT" => Attribute::Str(dialect.time_format),
        "DATE_INTERVAL_DATE_UNITS" => Attribute::Names(dialect.date_interval_date_units.to_vec()),
        "PSEUDOCOLUMNS" => Attribute::Names(dialect.pseudocolumns.to_vec()),
        "TABLE_PSEUDOCOLUMNS" => Attribute::Names(dialect.table_pseudocolumns.to_vec()),
        "VALID_INTERVAL_UNITS" => Attribute::Names(dialect.valid_interval_units.to_vec()),
        "INDEX_OFFSET" => Attribute::Int(dialect.index_offset),
        "REGEXP_EXTRACT_DEFAULT_GROUP" => Attribute::Int(dialect.regexp_extract_default_group),
        "WEEK_OFFSET" => Attribute::Int(dialect.week_offset),
        _ => return None,
    })
}
