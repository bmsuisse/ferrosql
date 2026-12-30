//! Class attributes a user's subclass of a dialect sets.

use std::sync::Arc;

use super::{Dialect, Setting, strategy_from};
use crate::errors::SqlglotError as Error;

/// Attributes of sqlglot's `Dialect` that it reads and the core cannot change.
const FIXED: &[&str] = &[
    "COERCES_TO",
    "COLUMN_ALIAS_PRECEDENCE",
    "CREATABLE_KIND_MAPPING",
    "DATEINT_FORMAT",
    "DATE_FORMAT",
    "DATE_INTERVAL_DATE_UNITS",
    "DATE_INTERVAL_TYPE",
    "DEFAULT_FUNCTIONS_COLUMN_NAMES",
    "DEFAULT_NULL_TYPE",
    "DEFAULT_PROJECTION_NAMES",
    "EXPRESSION_METADATA",
    "EXTRACT_DATE_PART_MAPPING",
    "EXTRACT_DECIMAL_MIN_VERSION",
    "FOLD_SUBDAY_DATE_INTERVALS",
    "FORMAT_MAPPING",
    "GROUP_BY_ALL_HAVING_MIN_VERSION",
    "INITCAP_DEFAULT_DELIMITER_CHARS",
    "INT_LITERAL_TYPES",
    "INVERSE_TIME_MAPPING",
    "INVERSE_VECTOR_TYPE_ALIASES",
    "JSON_PATH_SINGLE_DOT_IS_WILDCARD",
    "LAMBDA_INDEX_TYPE",
    "ORIGINAL_NAME_META_KEY",
    "PSEUDOCOLUMNS",
    "SET_OP_DISTINCT_BY_DEFAULT",
    "TABLE_PSEUDOCOLUMNS",
    "TIME_FORMAT",
    "TIME_MAPPING",
    "UNESCAPED_SEQUENCES",
    "USING_COLUMN_ORDER",
    "VALID_INTERVAL_UNITS",
];

impl Dialect {
    /// Whether a subclass changed anything a dialect's name and settings do not carry.
    pub fn is_custom(&self) -> bool {
        self.user.is_some()
            || self.custom_flags.is_some()
            || self.custom_generator.is_some()
            || self.custom_tokenizer.is_some()
            || self.date_parts.is_some()
    }

    /// Sets the class attribute `name`, as a subclass's body does; `None` is a value that is not a
    /// scalar. Names sqlglot does not read, or derives itself, are ignored.
    ///
    /// ```
    /// # use ferrosql_sql::dialects::{Dialect, Setting};
    /// let mut dialect = Dialect::get_or_raise("")?;
    /// dialect.set_class_flag("INDEX_OFFSET", Some(&Setting::Str("1".to_owned())))?;
    /// assert_eq!(dialect.index_offset, 1);
    /// # Ok::<(), ferrosql_base::errors::SqlglotError>(())
    /// ```
    // py: dialects/dialect.py::Dialect
    pub fn set_class_flag(&mut self, name: &str, value: Option<&Setting>) -> Result<(), Error> {
        let refused = || crate::not_ported(&format!("a dialect's own {name}"));
        let flag = || match value {
            Some(Setting::Bool(value)) => Ok(*value),
            _ => Err(refused()),
        };
        let optional = || match value {
            Some(Setting::Bool(value)) => Ok(Some(*value)),
            Some(Setting::None) => Ok(None),
            _ => Err(refused()),
        };
        let number = || match value {
            Some(Setting::Str(value)) => value.parse::<i64>().map_err(|_| refused()),
            _ => Err(refused()),
        };
        macro_rules! set {
            ($field:ident = $value:expr) => {{
                let value = $value?;
                Arc::make_mut(
                    self.custom_flags
                        .get_or_insert_with(|| Arc::new(self.data.flags.clone())),
                )
                .$field = value;
            }};
        }
        match name {
            "NORMALIZATION_STRATEGY" => match value {
                Some(Setting::Str(value)) => {
                    let strategy = strategy_from(value)?;
                    set!(normalization_strategy = Ok::<_, Error>(strategy));
                    self.normalization_strategy = strategy;
                }
                _ => return Err(refused()),
            },
            "NULL_ORDERING" => set!(
                null_ordering = ["nulls_are_small", "nulls_are_large", "nulls_are_last"]
                    .into_iter()
                    .find(|&known| matches!(value, Some(Setting::Str(value)) if value == known))
                    .ok_or_else(refused)
            ),
            "NORMALIZE_FUNCTIONS" => set!(
                normalize_functions = match value {
                    Some(Setting::Bool(true)) => Ok(Some("upper")),
                    Some(Setting::Bool(false)) => Ok(None),
                    Some(Setting::Str(value)) if value == "upper" => Ok(Some("upper")),
                    Some(Setting::Str(value)) if value == "lower" => Ok(Some("lower")),
                    _ => Err(refused()),
                }
            ),
            "ALIAS_POST_TABLESAMPLE" => set!(alias_post_tablesample = flag()),
            "ALIAS_POST_VERSION" => set!(alias_post_version = flag()),
            "ALTER_TABLE_ADD_REQUIRED_FOR_EACH_COLUMN" => {
                set!(alter_table_add_required_for_each_column = flag())
            }
            "ALTER_TABLE_DROP_REQUIRED_FOR_EACH_COLUMN" => {
                set!(alter_table_drop_required_for_each_column = flag())
            }
            "ALTER_TABLE_SUPPORTS_CASCADE" => set!(alter_table_supports_cascade = flag()),
            "ANNOTATE_ALL_SCOPES" => set!(annotate_all_scopes = flag()),
            "ARRAY_AGG_INCLUDES_NULLS" => set!(array_agg_includes_nulls = optional()),
            "ARRAY_FUNCS_PROPAGATES_NULLS" => set!(array_funcs_propagates_nulls = flag()),
            "ARRAY_REMOVE_PROPAGATES_NULLS" => set!(array_remove_propagates_nulls = flag()),
            "ASCII_ONLY_NORMALIZATION" => set!(ascii_only_normalization = flag()),
            "BYTE_STRING_IS_BYTES_TYPE" => {
                set!(byte_string_is_bytes_type = flag());
                let mut config = self.tokenizer_config()?.clone();
                config.byte_strings_are_bytes = flag()?;
                self.custom_tokenizer = Some(Arc::new(config));
            }
            "COALESCE_COMPARISON_NON_STANDARD" => set!(coalesce_comparison_non_standard = flag()),
            "CONCAT_COALESCE" => set!(concat_coalesce = flag()),
            "CONCAT_WS_COALESCE" => set!(concat_ws_coalesce = flag()),
            "COPY_PARAMS_ARE_CSV" => set!(copy_params_are_csv = flag()),
            "DISABLES_ALIAS_REF_EXPANSION" => set!(disables_alias_ref_expansion = flag()),
            "DPIPE_IS_STRING_CONCAT" => set!(dpipe_is_string_concat = flag()),
            "EXCLUDES_PSEUDOCOLUMNS_FROM_STAR" => set!(excludes_pseudocolumns_from_star = flag()),
            "EXPAND_ONLY_GROUP_ALIAS_REF" => set!(expand_only_group_alias_ref = flag()),
            "FOLD_MIXED_TEMPORAL_COMPARISONS" => set!(fold_mixed_temporal_comparisons = flag()),
            "FORCE_EARLY_ALIAS_REF_EXPANSION" => set!(force_early_alias_ref_expansion = flag()),
            "GROUP_BY_POSITIONS" => set!(group_by_positions = flag()),
            "HAS_DISTINCT_ARRAY_CONSTRUCTORS" => set!(has_distinct_array_constructors = flag()),
            "HEX_LOWERCASE" => set!(hex_lowercase = flag()),
            "HEX_STRING_IS_INTEGER_TYPE" => set!(hex_string_is_integer_type = flag()),
            "INDEX_OFFSET" => set!(index_offset = number()),
            "INITCAP_SUPPORTS_CUSTOM_DELIMITERS" => {
                set!(initcap_supports_custom_delimiters = flag())
            }
            "INTERSECT_BINDS_TIGHTER_THAN_UNION_AND_EXCEPT" => {
                set!(intersect_binds_tighter_than_union_and_except = flag())
            }
            "JSON_EXTRACT_SCALAR_SCALAR_ONLY" => set!(json_extract_scalar_scalar_only = flag()),
            "LEAST_GREATEST_IGNORES_NULLS" => set!(least_greatest_ignores_nulls = optional()),
            "LOG_BASE_FIRST" => set!(log_base_first = optional()),
            "NORMALIZE_NOT_NULL" => set!(normalize_not_null = flag()),
            "ON_CONDITION_EMPTY_BEFORE_ERROR" => set!(on_condition_empty_before_error = flag()),
            "OUTER_COLUMNS_SHADOW_TABLE_ALIASES" => {
                set!(outer_columns_shadow_table_aliases = flag())
            }
            "PREFER_CTE_ALIAS_COLUMN" => set!(prefer_cte_alias_column = flag()),
            "PRIORITIZE_NON_LITERAL_TYPES" => set!(prioritize_non_literal_types = flag()),
            "PROJECTION_ALIASES_SHADOW_SOURCE_NAMES" => {
                set!(projection_aliases_shadow_source_names = flag())
            }
            "PROMOTE_TO_INFERRED_DATETIME_TYPE" => set!(promote_to_inferred_datetime_type = flag()),
            "QUERY_RESULTS_ARE_STRUCTS" => set!(query_results_are_structs = flag()),
            "REGEXP_EXTRACT_DEFAULT_GROUP" => set!(regexp_extract_default_group = number()),
            "REGEXP_EXTRACT_MISSING_GROUP_RETURNS_EMPTY" => {
                set!(regexp_extract_missing_group_returns_empty = flag())
            }
            "REGEXP_EXTRACT_NO_MATCH_RETURNS_NULL" => {
                set!(regexp_extract_no_match_returns_null = flag())
            }
            "REGEXP_EXTRACT_POSITION_OVERFLOW_RETURNS_NULL" => {
                set!(regexp_extract_position_overflow_returns_null = flag())
            }
            "REQUIRES_PARENTHESIZED_STRUCT_ACCESS" => {
                set!(requires_parenthesized_struct_access = flag())
            }
            "SAFE_DIVISION" => set!(safe_division = flag()),
            "SAFE_TO_ELIMINATE_DOUBLE_NEGATION" => set!(safe_to_eliminate_double_negation = flag()),
            "STAR_ILIKE_BACKSLASH_ESCAPE" => set!(star_ilike_backslash_escape = flag()),
            "STRICT_JSON_PATH_SYNTAX" => set!(strict_json_path_syntax = flag()),
            "STRICT_STRING_CONCAT" => set!(strict_string_concat = flag()),
            "SUPPORTS_ALIAS_REFS_IN_JOIN_CONDITIONS" => {
                set!(supports_alias_refs_in_join_conditions = flag())
            }
            "SUPPORTS_FIXED_SIZE_ARRAYS" => set!(supports_fixed_size_arrays = flag()),
            "SUPPORTS_LIMIT_ALL" => set!(supports_limit_all = flag()),
            "SUPPORTS_NULL_TYPE" => set!(supports_null_type = flag()),
            "SUPPORTS_ORDER_BY_ALL" => set!(supports_order_by_all = flag()),
            "SUPPORTS_POSITIONAL_COLUMN_REFS" => set!(supports_positional_column_refs = flag()),
            "SUPPORTS_STRUCT_STAR_EXPANSION" => set!(supports_struct_star_expansion = flag()),
            "SUPPORTS_UPDATE_OR" => set!(supports_update_or = flag()),
            "SUPPORTS_USER_DEFINED_TYPES" => set!(supports_user_defined_types = flag()),
            "SUPPORTS_VALUES_DEFAULT" => set!(supports_values_default = flag()),
            "TABLESAMPLE_SIZE_IS_PERCENT" => set!(tablesample_size_is_percent = flag()),
            "TABLES_REFERENCEABLE_AS_COLUMNS" => set!(tables_referenceable_as_columns = flag()),
            "TABLE_ALIASES_SHADOW_COLUMN_NAMES" => set!(table_aliases_shadow_column_names = flag()),
            "TRY_CAST_REQUIRES_STRING" => set!(try_cast_requires_string = optional()),
            "TYPED_DIVISION" => set!(typed_division = flag()),
            "UNNEST_COLUMN_ONLY" => set!(unnest_column_only = flag()),
            "UUID_IS_STRING_TYPE" => set!(uuid_is_string_type = flag()),
            "WEEK_OFFSET" => set!(week_offset = number()),
            "IDENTIFIERS_CAN_START_WITH_DIGIT" => {
                set!(identifiers_can_start_with_digit = flag());
                let mut config = self.tokenizer_config()?.clone();
                config.identifiers_can_start_with_digit = flag()?;
                self.custom_tokenizer = Some(Arc::new(config));
            }
            "NUMBERS_CAN_BE_UNDERSCORE_SEPARATED" => {
                set!(numbers_can_be_underscore_separated = flag());
                let mut config = self.tokenizer_config()?.clone();
                config.numbers_can_be_underscore_separated = flag()?;
                self.custom_tokenizer = Some(Arc::new(config));
            }
            _ if FIXED.contains(&name) => return Err(refused()),
            _ => {}
        }
        Ok(())
    }
}
