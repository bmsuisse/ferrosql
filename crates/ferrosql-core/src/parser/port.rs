//! The callables in the class tables of `parser.py` itself: what `Entry::Ported(Root)` refers to.
//! Entries without an arm report `NotPorted`.

use super::statement::SelectArgs;
use super::{Parser, Res};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::errors::{ParseError, SqlglotError};
use crate::expressions::Name;
use crate::parsers::{
    ColumnOperatorFn, FunctionFn, Key, LambdaFn, ModifierFn, ParseFn, ParserPort, RangeFn, Table,
    TokenFn,
};
use crate::tokens::{Token, TokenType};

pub const PORT: ParserPort = ParserPort {
    ported: &[],
    hooks: |_| {},
    parser,
    token,
    function,
    range,
    modifier,
    column_operator,
    lambda,
};

fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Statement, Key::Token(TokenType::SEMICOLON)) => {
            |p| Ok(Some(p.ast.create(Kind::Semicolon, [])))
        }
        (Table::Statement, Key::Token(token)) => statement(token)?,
        (Table::Unary, Key::Token(token)) => unary(token)?,
        (Table::Placeholder, Key::Token(token)) => placeholder(token)?,
        (Table::NoParenFunction, Key::Str(name)) => no_paren_function(name)?,
        (Table::FunctionParser, Key::Str(name)) => function_parser(name)?,
        (Table::Expression, Key::Kind(kind)) => expression(kind)?,
        _ => return None,
    })
}

// py: parser.py::Parser.STATEMENT_PARSERS
fn statement(token: TokenType) -> Option<ParseFn> {
    Some(match token {
        TokenType::ALTER => |p| p.parse_alter(),
        TokenType::ANALYZE => |p| p.parse_analyze().map(Some),
        TokenType::CACHE => |p| p.parse_cache().map(Some),
        TokenType::COMMENT => |p| p.parse_comment().map(Some),
        TokenType::COPY => |p| p.parse_copy().map(Some),
        TokenType::DECLARE => |p| p.parse_declare().map(Some),
        TokenType::DESC | TokenType::DESCRIBE => |p| p.parse_describe().map(Some),
        TokenType::GRANT => |p| p.parse_grant().map(Some),
        TokenType::KILL => |p| p.parse_kill().map(Some),
        TokenType::LOAD => |p| p.parse_load().map(Some),
        TokenType::PIVOT => |p| p.parse_simplified_pivot(None),
        TokenType::PRAGMA => |p| p.parse_pragma().map(Some),
        TokenType::REVOKE => |p| p.parse_revoke().map(Some),
        TokenType::TRUNCATE => |p| p.parse_truncate_table(),
        TokenType::UNCACHE => |p| p.parse_uncache().map(Some),
        TokenType::UNPIVOT => |p| p.parse_simplified_pivot(Some(true)),
        TokenType::USE => |p| p.parse_use().map(Some),
        TokenType::BEGIN => |p| p.parse_transaction(),
        TokenType::COMMIT | TokenType::ROLLBACK => |p| p.parse_commit_or_rollback(),
        TokenType::CREATE => |p| p.parse_create(),
        TokenType::DELETE => |p| p.parse_delete(None),
        TokenType::DROP => |p| p.parse_drop(false, None),
        TokenType::INSERT => |p| p.parse_insert(),
        TokenType::MERGE => |p| p.parse_merge(),
        TokenType::REFRESH => |p| p.parse_refresh(),
        TokenType::SET => |p| p.parse_set(false, false),
        TokenType::UPDATE => |p| p.parse_update(),
        _ => return None,
    })
}

// py: parser.py::Parser.UNARY_PARSERS
fn unary(token: TokenType) -> Option<ParseFn> {
    fn node(p: &mut Parser, kind: Kind, this: Option<NodeId>) -> Res {
        p.expression(kind, [("this", this.into())]).map(Some)
    }
    Some(match token {
        // Unary + is handled as a no-op
        TokenType::PLUS => |p| p.parse_unary(),
        TokenType::NOT => |p| {
            let this = p.parse_equality(true)?;
            node(p, Kind::Not, this)
        },
        TokenType::TILDE => |p| {
            let this = p.parse_unary()?;
            node(p, Kind::BitwiseNot, this)
        },
        TokenType::DASH => |p| {
            let this = p.parse_unary()?;
            node(p, Kind::Neg, this)
        },
        TokenType::PIPE_SLASH => |p| {
            let this = p.parse_term(true)?;
            node(p, Kind::Sqrt, this)
        },
        TokenType::DPIPE_SLASH => |p| {
            let this = p.parse_term(true)?;
            node(p, Kind::Cbrt, this)
        },
        _ => return None,
    })
}

// py: parser.py::Parser.PLACEHOLDER_PARSERS
fn placeholder(token: TokenType) -> Option<ParseFn> {
    Some(match token {
        TokenType::PLACEHOLDER => |p| p.expression(Kind::Placeholder, []).map(Some),
        TokenType::PARAMETER => |p| p.parse_parameter(),
        TokenType::COLON => |p| {
            let tokens = p.flags.colon_placeholder_tokens;
            if p.match_set(&tokens) {
                let name = p.prev_text();
                return p
                    .expression(Kind::Placeholder, [("this", name.into())])
                    .map(Some);
            }
            Ok(None)
        },
        _ => return None,
    })
}

// py: parser.py::Parser.NO_PAREN_FUNCTION_PARSERS
fn no_paren_function(name: &str) -> Option<ParseFn> {
    Some(match name {
        "ANY" => |p| {
            let this = p.parse_bitwise()?;
            p.expression(Kind::Any, [("this", this.into())]).map(Some)
        },
        "CASE" => |p| p.parse_case(),
        "CONNECT_BY_ROOT" => |p| {
            let this = p.parse_column()?;
            p.expression(Kind::ConnectByRoot, [("this", this.into())])
                .map(Some)
        },
        "IF" => |p| p.parse_if(),
        _ => return None,
    })
}

// py: parser.py::Parser.FUNCTION_PARSERS
fn function_parser(name: &str) -> Option<ParseFn> {
    Some(match name {
        "CAST" => |p| p.parse_cast(p.flags.strict_cast, None),
        "SAFE_CAST" | "TRY_CAST" => |p| p.parse_cast(false, Some(true)),
        "EXTRACT" => |p| p.parse_extract(),
        "CEIL" => |p| p.parse_ceil_floor(Kind::Ceil),
        "FLOOR" => |p| p.parse_ceil_floor(Kind::Floor),
        "TRIM" => |p| p.parse_trim(),
        "SUBSTRING" => |p| p.parse_substring(),
        "ARG_MAX" | "ARGMAX" | "MAX_BY" | "ARG_MIN" | "ARGMIN" | "MIN_BY" => {
            |p| p.parse_distinct_arg_function()
        }
        "CONVERT" => |p| p.parse_convert(p.flags.strict_cast, None),
        "TRY_CONVERT" => |p| p.parse_convert(false, Some(true)),
        "CHAR" | "CHR" => |p| p.parse_char(),
        "DECODE" => |p| p.parse_decode(),
        "GAP_FILL" => |p| p.parse_gap_fill(),
        "INITCAP" => |p| p.parse_initcap(),
        "JSON_OBJECT" => |p| p.parse_json_object(false),
        "JSON_OBJECTAGG" => |p| p.parse_json_object(true),
        "JSON_TABLE" => |p| p.parse_json_table(),
        "MATCH" => |p| p.parse_match_against(),
        "NORMALIZE" => |p| p.parse_normalize(),
        "OPENJSON" => |p| p.parse_open_json(),
        "OVERLAY" => |p| p.parse_overlay(),
        "POSITION" => |p| p.parse_position(false),
        "STRING_AGG" => |p| p.parse_string_agg(),
        "WEIGHT_STRING" => |p| p.parse_weight_string(),
        "XMLELEMENT" => |p| p.parse_xml_element(),
        "XMLTABLE" => |p| p.parse_xml_table(),
        _ => return None,
    })
}

// py: parser.py::Parser.EXPRESSION_PARSERS
fn expression(kind: Kind) -> Option<ParseFn> {
    Some(match kind {
        Kind::Column => |p| p.parse_column(),
        Kind::Cluster => |p| {
            let node = p.parse_sort(Kind::Cluster, TokenType::CLUSTER_BY)?;
            Ok(node)
        },
        Kind::Sort => |p| p.parse_sort(Kind::Sort, TokenType::SORT_BY),
        Kind::Hint => |p| p.parse_hint_body(),
        Kind::ColumnDef => |p| {
            let column = p.parse_column()?;
            p.parse_column_def(column, true)
        },
        Kind::Condition => |p| p.parse_disjunction(),
        Kind::DataType => |p| p.parse_types(false, true, false, false),
        Kind::Expr => |p| p.parse_expression(),
        Kind::From => |p| p.parse_from(true, false, false),
        Kind::GrantPrincipal => |p| p.parse_grant_principal(),
        Kind::GrantPrivilege => |p| p.parse_grant_privilege(),
        Kind::Group => |p| p.parse_group(),
        Kind::Having => |p| p.parse_having(),
        Kind::Identifier => |p| p.parse_id_var_default(),
        Kind::Join => |p| p.parse_join(false, false, None),
        Kind::PartitionedByProperty => |p| p.parse_partitioned_by().map(Some),
        Kind::Lambda => |p| p.parse_lambda(false),
        Kind::Lateral => |p| p.parse_lateral(),
        Kind::Limit => |p| p.parse_limit(None, false, false),
        Kind::Offset => |p| p.parse_offset(None),
        Kind::Order => |p| p.parse_order(None, false, true),
        Kind::Ordered => |p| p.parse_ordered_with_all(),
        Kind::GrantPrincipal => |p| p.parse_grant_principal(),
        Kind::GrantPrivilege => |p| p.parse_grant_privilege(),
        Kind::Properties => |p| p.parse_properties(false),
        Kind::Whens => |p| p.parse_when_matched().map(Some),
        Kind::Qualify => |p| p.parse_qualify(),
        Kind::Select => |p| p.parse_select(SelectArgs::default()),
        Kind::Table => |p| p.parse_table_parts_default(),
        Kind::TableAlias => |p| p.parse_table_alias(None),
        Kind::Tuple => |p| p.parse_value(false),
        Kind::Whens => |p| p.parse_when_matched().map(Some),
        Kind::Where => |p| p.parse_where(false),
        Kind::Window => |p| p.parse_named_window(),
        Kind::Returning => |p| p.parse_returning(),
        Kind::With => |p| p.parse_with(false),
        _ => return None,
    })
}

// py: parser.py::Parser.STRING_PARSERS
// py: parser.py::Parser.NUMERIC_PARSERS
// py: parser.py::Parser.PRIMARY_PARSERS
fn token(_table: Table, token_type: TokenType) -> Option<TokenFn> {
    fn leaf(p: &mut Parser, kind: Kind, token: &Token) -> Res {
        let node = p.ast.create(kind, [("this", token.text.as_str().into())]);
        p.finish_at(node, token, Vec::new()).map(Some)
    }
    fn literal(p: &mut Parser, token: &Token, is_string: bool) -> Res {
        let node = p.ast.create(
            Kind::Literal,
            [
                ("this", token.text.as_str().into()),
                ("is_string", is_string.into()),
            ],
        );
        p.finish_at(node, token, Vec::new()).map(Some)
    }
    Some(match token_type {
        // py: parser.py::Parser._parse_introducer
        TokenType::INTRODUCER => |p, token| {
            let Some(literal) = p.parse_primary()? else {
                let args = [
                    ("this", token.text.as_str().into()),
                    ("quoted", Value::None),
                ];
                let node = p.ast.create(Kind::Identifier, args);
                return p.finish_at(node, token, Vec::new()).map(Some);
            };
            let args = [
                ("this", token.text.as_str().into()),
                ("expression", literal.into()),
            ];
            let node = p.ast.create(Kind::Introducer, args);
            p.finish_at(node, token, Vec::new()).map(Some)
        },
        // py: parser.py::Parser._parse_session_parameter
        TokenType::SESSION_PARAMETER => |p, _| {
            let mut kind = None;
            let mut this = p.parse_id_var_default()?;
            if this.is_none() {
                this = p.parse_primary()?;
            }
            if let Some(scope) = this
                && p.match_(TokenType::DOT)
            {
                kind = Some(p.ast.name(scope).to_owned());
                this = p.parse_var(false, None, false)?;
                if this.is_none() {
                    this = p.parse_primary()?;
                }
            }
            p.expression(
                Kind::SessionParameter,
                [("this", this.into()), ("kind", kind.into())],
            )
            .map(Some)
        },
        TokenType::HEREDOC_STRING | TokenType::RAW_STRING => {
            |p, token| leaf(p, Kind::RawString, token)
        }
        TokenType::NATIONAL_STRING | TokenType::NATIONAL_RAW_STRING => {
            |p, token| leaf(p, Kind::National, token)
        }
        TokenType::STRING => |p, token| literal(p, token, true),
        TokenType::NUMBER => |p, token| literal(p, token, false),
        TokenType::UNICODE_STRING => |p, token| {
            let escape = match p.match_text_seq(&["UESCAPE"]) {
                true => Value::from(p.parse_string()?),
                false => false.into(),
            };
            let node = p.ast.create(
                Kind::UnicodeString,
                [("this", token.text.as_str().into()), ("escape", escape)],
            );
            p.finish_at(node, token, Vec::new()).map(Some)
        },
        TokenType::BIT_STRING => |p, token| leaf(p, Kind::BitString, token),
        TokenType::BYTE_STRING => |p, token| {
            let is_bytes = p.dialect.byte_string_is_bytes_type.then_some(true);
            let node = p.ast.create(
                Kind::ByteString,
                [
                    ("this", token.text.as_str().into()),
                    ("is_bytes", is_bytes.into()),
                ],
            );
            p.finish_at(node, token, Vec::new()).map(Some)
        },
        TokenType::HEX_STRING => |p, token| p.parse_hex_string(token).map(Some),
        TokenType::NULL => |p, _| p.expression(Kind::Null, []).map(Some),
        TokenType::TRUE => |p, _| {
            p.expression(Kind::Boolean, [("this", true.into())])
                .map(Some)
        },
        TokenType::FALSE => |p, _| {
            p.expression(Kind::Boolean, [("this", false.into())])
                .map(Some)
        },
        TokenType::STAR => |p, _| p.parse_star_ops(),
        _ => return None,
    })
}

// py: parser.py::Parser.RANGE_PARSERS
fn range(token: TokenType) -> Option<RangeFn> {
    Some(match token {
        TokenType::BETWEEN => |p, this| p.parse_between(this),
        TokenType::IN => |p, this| p.parse_in(this, false),
        TokenType::IS => |p, this| p.parse_is(this),
        TokenType::FOR => |p, this| p.parse_comprehension(this),
        TokenType::OPERATOR => |p, this| p.parse_operator(this),
        _ => return None,
    })
}

// py: parser.py::Parser.QUERY_MODIFIER_PARSERS
fn modifier(token: TokenType) -> Option<ModifierFn> {
    Some(match token {
        TokenType::PREWHERE => |p| Ok(("prewhere", p.parse_prewhere()?.into())),
        TokenType::WHERE => |p| Ok(("where", p.parse_where(false)?.into())),
        TokenType::GROUP_BY => |p| Ok(("group", p.parse_group()?.into())),
        TokenType::HAVING => |p| Ok(("having", p.parse_having()?.into())),
        TokenType::QUALIFY => |p| Ok(("qualify", p.parse_qualify()?.into())),
        TokenType::WINDOW => |p| Ok(("windows", p.parse_window_clause()?.into())),
        TokenType::ORDER_BY => |p| Ok(("order", p.parse_order(None, false, true)?.into())),
        TokenType::LIMIT | TokenType::FETCH => {
            |p| Ok(("limit", p.parse_limit(None, false, false)?.into()))
        }
        TokenType::OFFSET => |p| Ok(("offset", p.parse_offset(None)?.into())),
        TokenType::FOR | TokenType::LOCK => |p| Ok(("locks", p.parse_locks()?.into())),
        TokenType::TABLE_SAMPLE | TokenType::USING => {
            |p| Ok(("sample", p.parse_table_sample(true)?.into()))
        }
        TokenType::CLUSTER_BY => |p| Ok(("cluster", p.parse_cluster()?.into())),
        TokenType::DISTRIBUTE_BY => |p| {
            let node = p.parse_sort(Kind::Distribute, TokenType::DISTRIBUTE_BY)?;
            Ok(("distribute", node.into()))
        },
        TokenType::SORT_BY => |p| {
            let node = p.parse_sort(Kind::Sort, TokenType::SORT_BY)?;
            Ok(("sort", node.into()))
        },
        TokenType::CONNECT_BY => |p| Ok(("connect", p.parse_connect(true)?.into())),
        _ => return None,
    })
}

// py: parser.py::Parser.COLUMN_OPERATORS
fn column_operator(token: TokenType) -> Option<ColumnOperatorFn> {
    Some(match token {
        TokenType::DCOLON => |p, this, to| {
            let args = vec![("this", this.into()), ("to", to.into())];
            p.build_cast(p.flags.strict_cast, args).map(Some)
        },
        TokenType::DOTCOLON => |p, this, to| {
            p.expression(Kind::JSONCast, [("this", this.into()), ("to", to.into())])
                .map(Some)
        },
        TokenType::ARROW => |p, this, path| {
            let only_json_types = p.flags.json_arrows_require_json_type;
            let path = p.to_json_path(path)?;
            p.expression(
                Kind::JSONExtract,
                [
                    ("this", this.into()),
                    ("expression", path.into()),
                    ("only_json_types", only_json_types.into()),
                ],
            )
            .map(Some)
        },
        TokenType::DARROW => |p, this, path| {
            let only_json_types = p.flags.json_arrows_require_json_type;
            let scalar_only = p.dialect.json_extract_scalar_scalar_only;
            let path = p.to_json_path(path)?;
            p.expression(
                Kind::JSONExtractScalar,
                [
                    ("this", this.into()),
                    ("expression", path.into()),
                    ("only_json_types", only_json_types.into()),
                    ("scalar_only", scalar_only.into()),
                ],
            )
            .map(Some)
        },
        TokenType::HASH_ARROW => |p, this, path| {
            let args = [("this", this.into()), ("expression", path.into())];
            p.expression(Kind::JSONBExtract, args).map(Some)
        },
        TokenType::DHASH_ARROW => |p, this, path| {
            let args = [("this", this.into()), ("expression", path.into())];
            p.expression(Kind::JSONBExtractScalar, args).map(Some)
        },
        TokenType::PLACEHOLDER => |p, this, key| {
            let args = [("this", this.into()), ("expression", key.into())];
            p.expression(Kind::JSONBContainsTopKey, args).map(Some)
        },
        _ => return None,
    })
}

// py: parser.py::Parser.LAMBDAS
fn lambda(token: TokenType) -> Option<LambdaFn> {
    Some(match token {
        TokenType::ARROW => |p, expressions| {
            let body = p.parse_disjunction()?;
            let body = p.replace_lambda(body, &expressions)?;
            p.expression(
                Kind::Lambda,
                [("this", body.into()), ("expressions", expressions.into())],
            )
            .map(Some)
        },
        TokenType::FARROW => |p, expressions| {
            let name = expressions
                .first()
                .map_or("", |&e| p.ast.name(e))
                .to_owned();
            let this = p.ast.var(Name::Str(&name))?;
            let mut expression = p.parse_disjunction()?;
            if expression.is_none() {
                expression = p.parse_select(SelectArgs::default())?;
            }
            p.expression(
                Kind::Kwarg,
                [("this", this.into()), ("expression", expression.into())],
            )
            .map(Some)
        },
        _ => return None,
    })
}

// py: parser.py::Parser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "COALESCE" | "IFNULL" | "NVL" => |p, args| {
            let node = split_first(p, Kind::Coalesce, args);
            p.ast.set(node, "is_nvl", Value::None);
            p.ast.set(node, "is_null", Value::None);
            Ok(node)
        },
        "COUNT" => |p, args| {
            let node = split_first(p, Kind::Count, args);
            p.ast.set(node, "big_int", true);
            Ok(node)
        },
        "ARRAY" => |p, args| Ok(p.ast.create(Kind::Array, [("expressions", args.into())])),
        "SORT_ARRAY" => sort_array,
        "ARRAYAGG" | "ARRAY_AGG" => |p, args| {
            let excluded = p.dialect.array_agg_includes_nulls.is_none().then_some(true);
            Ok(p.ast.create(
                Kind::ArrayAgg,
                [
                    ("this", args.first().copied().into()),
                    ("nulls_excluded", excluded.into()),
                ],
            ))
        },
        "ARRAY_APPEND" => |p, args| Ok(array_item(p, Kind::ArrayAppend, args)),
        "ARRAY_PREPEND" => |p, args| Ok(array_item(p, Kind::ArrayPrepend, args)),
        "ARRAY_CAT" | "ARRAY_CONCAT" => |p, args| {
            let node = split_first(p, Kind::ArrayConcat, args);
            let propagates = p.dialect.array_funcs_propagates_nulls;
            p.ast.set(node, "null_propagation", propagates);
            Ok(node)
        },
        "ARRAY_INTERSECT" | "ARRAY_INTERSECTION" => |p, args| {
            Ok(p.ast
                .create(Kind::ArrayIntersect, [("expressions", args.into())]))
        },
        "ARRAY_REMOVE" => |p, args| {
            let propagates = p.dialect.array_remove_propagates_nulls;
            Ok(p.ast.create(
                Kind::ArrayRemove,
                [
                    ("this", args.first().copied().into()),
                    ("expression", args.get(1).copied().into()),
                    ("null_propagation", propagates.into()),
                ],
            ))
        },
        "ARRAY_UNION" => |p, args| Ok(with_arity(p, Kind::ArrayUnion, 2, args)),
        "MAP_VALUES" => |p, args| Ok(with_arity(p, Kind::MapValues, 1, args)),
        "ZIP_WITH" => |p, args| Ok(with_arity(p, Kind::ZipWith, 3, args)),
        "CONVERT_TIMEZONE" => |p, args| {
            if args.len() == 2 {
                return Ok(p.ast.create(
                    Kind::ConvertTimezone,
                    [
                        ("source_tz", Value::None),
                        ("target_tz", args[0].into()),
                        ("timestamp", args[1].into()),
                    ],
                ));
            }
            let args = args.into_iter().map(Value::Node).collect();
            Ok(p.ast.from_arg_list(Kind::ConvertTimezone, args))
        },
        "GENERATE_DATE_ARRAY" => |p, args| {
            let step = match args.get(2) {
                Some(&step) => step,
                None => {
                    let this = p.ast.string("1");
                    let unit = p.ast.var(Name::Str("DAY"))?;
                    p.ast.create(
                        Kind::Interval,
                        [("this", this.into()), ("unit", unit.into())],
                    )
                }
            };
            Ok(p.ast.create(
                Kind::GenerateDateArray,
                [
                    ("start", args.first().copied().into()),
                    ("end", args.get(1).copied().into()),
                    ("step", step.into()),
                ],
            ))
        },
        "GENERATE_UUID" | "UUID" => |p, _| {
            let is_string = p.dialect.uuid_is_string_type.then_some(true);
            Ok(p.ast.create(Kind::Uuid, [("is_string", is_string.into())]))
        },
        "UUID_STRING" => |p, args| {
            let is_string = p.dialect.uuid_is_string_type.then_some(true);
            Ok(p.ast.create(
                Kind::Uuid,
                [
                    ("this", args.first().copied().into()),
                    ("name", args.get(1).copied().into()),
                    ("is_string", is_string.into()),
                ],
            ))
        },
        "JSON_EXTRACT" => |p, args| json_with_path(p, Kind::JSONExtract, args),
        "JSON_EXTRACT_SCALAR" | "JSON_EXTRACT_PATH_TEXT" => {
            |p, args| json_with_path(p, Kind::JSONExtractScalar, args)
        }
        "JSON_KEYS" => |p, args| {
            let path = p.to_json_path(args.get(1).copied())?;
            Ok(p.ast.create(
                Kind::JSONKeys,
                [
                    ("this", args.first().copied().into()),
                    ("expression", path.into()),
                ],
            ))
        },
        "SCOPE_RESOLUTION" => |p, args| {
            let arg = |i: usize| Value::from(args.get(i).copied());
            Ok(match args.len() {
                2 => p.ast.create(
                    Kind::ScopeResolution,
                    [("this", arg(0)), ("expression", arg(1))],
                ),
                _ => p
                    .ast
                    .create(Kind::ScopeResolution, [("expression", arg(0))]),
            })
        },
        "ST_GEOGFROMGEOJSON" => |p, args| {
            let mut make_valid = args.get(1).copied();
            if let Some(kwarg) = make_valid
                && p.ast.is(kwarg, Kind::Kwarg)
                && p.ast.name(kwarg).eq_ignore_ascii_case("make_valid")
            {
                make_valid = p.ast.child(kwarg, "expression");
            }
            Ok(p.ast.create(
                Kind::StGeogFromGeoJson,
                [
                    ("this", args.first().copied().into()),
                    ("make_valid", make_valid.into()),
                ],
            ))
        },
        "CHARINDEX" | "LOCATE" => |p, args| {
            let arg = |i: usize| Value::from(args.get(i).copied());
            Ok(p.ast.create(
                Kind::StrPosition,
                [("this", arg(1)), ("substr", arg(0)), ("position", arg(2))],
            ))
        },
        "STRPOS" | "INSTR" => |p, args| {
            let args = args.into_iter().map(Value::Node).collect();
            Ok(p.ast.from_arg_list(Kind::StrPosition, args))
        },
        "TS_OR_DS_TO_DATE_STR" => |p, args| {
            let to = p.ast.data_type(DType::TEXT);
            let cast = p.ast.create(
                Kind::Cast,
                [("this", args.first().copied().into()), ("to", to.into())],
            );
            let (start, length) = (p.ast.number("1"), p.ast.number("10"));
            Ok(p.ast.create(
                Kind::Substring,
                [
                    ("this", cast.into()),
                    ("start", start.into()),
                    ("length", length.into()),
                ],
            ))
        },
        "VAR_MAP" => var_map,
        "UNNEST" => |p, args| Ok(p.ast.create(Kind::Unnest, [("expressions", args.into())])),
        "CONCAT" => |p, args| {
            let coalesce = p.dialect.concat_coalesce;
            Ok(concat(p, Kind::Concat, args, coalesce))
        },
        "CONCAT_WS" => |p, args| {
            let coalesce = p.dialect.concat_ws_coalesce;
            Ok(concat(p, Kind::ConcatWs, args, coalesce))
        },
        "GREATEST" => |p, args| Ok(extreme(p, Kind::Greatest, args)),
        "LEAST" => |p, args| Ok(extreme(p, Kind::Least, args)),
        "LOG2" => |p, args| Ok(log_of(p, "2", args)),
        "LOG10" => |p, args| Ok(log_of(p, "10", args)),
        "LOG" => logarithm,
        "MOD" => |p, args| {
            let mut side = |i: usize| {
                let arg = args.get(i).copied();
                match arg {
                    Some(node) if p.ast.is(node, Kind::Binary) => {
                        Some(p.ast.create(Kind::Paren, [("this", node.into())]))
                    }
                    arg => arg,
                }
            };
            let (this, expression) = (side(0), side(1));
            let safe = p.dialect.safe_division;
            Ok(p.ast.create(
                Kind::Mod,
                [
                    ("this", this.into()),
                    ("expression", expression.into()),
                    ("safe", safe.into()),
                ],
            ))
        },
        "LOWER" => |p, args| Ok(cased(p, Kind::Lower, Kind::LowerHex, args)),
        "UPPER" => |p, args| Ok(cased(p, Kind::Upper, Kind::Hex, args)),
        "HEX" | "TO_HEX" => |p, args| {
            let kind = match p.dialect.hex_lowercase {
                true => Kind::LowerHex,
                false => Kind::Hex,
            };
            Ok(p.ast.create(kind, [("this", args.first().copied().into())]))
        },
        "LIKE" => |p, args| {
            let arg = |i: usize| Value::from(args.get(i).copied());
            let like = p
                .ast
                .create(Kind::Like, [("this", arg(1)), ("expression", arg(0))]);
            if args.len() > 2 {
                return Ok(p.ast.create(
                    Kind::Escape,
                    [("this", like.into()), ("expression", arg(2))],
                ));
            }
            Ok(like)
        },
        "GLOB" => |p, args| {
            let arg = |i: usize| Value::from(args.get(i).copied());
            Ok(p.ast
                .create(Kind::Glob, [("this", arg(1)), ("expression", arg(0))]))
        },
        "LPAD" | "LEFTPAD" => |p, args| Ok(pad(p, args, true)),
        "RPAD" | "RIGHTPAD" => |p, args| Ok(pad(p, args, false)),
        "LTRIM" => |p, args| Ok(trim(p, args, "LEADING")),
        "RTRIM" => |p, args| Ok(trim(p, args, "TRAILING")),
        "DATE_TO_DATE_STR" | "TIME_TO_TIME_STR" => |p, args| {
            let to = p.ast.data_type(DType::TEXT);
            Ok(p.ast.create(
                Kind::Cast,
                [("this", args.first().copied().into()), ("to", to.into())],
            ))
        },
        "DAYOFWEEK" | "DAY_OF_WEEK" => |p, args| {
            Ok(p.ast
                .create(Kind::DayOfWeek, [("this", args.first().copied().into())]))
        },
        _ => return None,
    })
}

// py: parser.py::build_array_append
// py: parser.py::build_array_prepend
fn array_item(p: &mut Parser, kind: Kind, args: Vec<NodeId>) -> NodeId {
    let propagates = p.dialect.array_funcs_propagates_nulls;
    p.ast.create(
        kind,
        [
            ("this", args.first().copied().into()),
            ("expression", args.get(1).copied().into()),
            ("null_propagation", propagates.into()),
        ],
    )
}

// py: parser.py::build_with_arity
fn with_arity(p: &mut Parser, kind: Kind, arity: usize, args: Vec<NodeId>) -> NodeId {
    let named = args.len() != arity;
    let args: Vec<Value> = args.into_iter().map(Value::Node).collect();
    if !named {
        return p.ast.from_arg_list(kind, args);
    }
    let name = kind.info().sql_names.first().copied().unwrap_or_default();
    p.ast.create(
        Kind::Anonymous,
        [("this", name.into()), ("expressions", args.into())],
    )
}

// py: parser.py::build_sort_array
fn sort_array(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let asc = args.get(1).copied();
    let nulls_first = match asc {
        Some(asc) => p.ast.copy(asc),
        None => p.ast.create(Kind::Boolean, [("this", true.into())]),
    };
    Ok(p.ast.create(
        Kind::ArraySort,
        [
            ("this", args.first().copied().into()),
            ("asc", asc.into()),
            ("nulls_first", nulls_first.into()),
        ],
    ))
}

// py: parser.py::build_extract_json_with_path
pub(crate) fn json_with_path(p: &mut Parser, kind: Kind, args: Vec<NodeId>) -> Res<NodeId> {
    let path = p.to_json_path(args.get(1).copied())?;
    let node = p.ast.create(
        kind,
        [
            ("this", args.first().copied().into()),
            ("expression", path.into()),
        ],
    );
    if args.len() > 2 && kind == Kind::JSONExtract {
        p.ast.set(node, "expressions", args[2..].to_vec());
    }
    if kind == Kind::JSONExtractScalar {
        let scalar_only = p.dialect.json_extract_scalar_scalar_only;
        p.ast.set(node, "scalar_only", scalar_only);
    }
    Ok(node)
}

// py: parser.py::build_var_map
pub(crate) fn var_map(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    if !args.len().is_multiple_of(2) {
        if let &[star] = args.as_slice()
            && p.ast.is_star(star)
        {
            return Ok(p.ast.create(Kind::StarMap, [("this", star.into())]));
        }
        return Err(SqlglotError::Parse(ParseError {
            message: "Map constructors require an even number of arguments".to_owned(),
            errors: Vec::new(),
        }));
    }
    let side =
        |offset: usize| -> Vec<NodeId> { args.iter().skip(offset).step_by(2).copied().collect() };
    let keys = p.ast.array(Kind::Array, &side(0), false);
    let values = p.ast.array(Kind::Array, &side(1), false);
    Ok(p.ast.create(
        Kind::VarMap,
        [("keys", keys.into()), ("values", values.into())],
    ))
}

/// `kind(this=seq_get(args, 0), expressions=args[1:])`.
fn split_first(p: &mut Parser, kind: Kind, mut args: Vec<NodeId>) -> NodeId {
    let first = (!args.is_empty()).then(|| args.remove(0));
    p.ast
        .create(kind, [("this", first.into()), ("expressions", args.into())])
}

fn concat(p: &mut Parser, kind: Kind, args: Vec<NodeId>, coalesce: bool) -> NodeId {
    let safe = !p.dialect.strict_string_concat;
    p.ast.create(
        kind,
        [
            ("expressions", args.into()),
            ("safe", safe.into()),
            ("coalesce", coalesce.into()),
        ],
    )
}

fn extreme(p: &mut Parser, kind: Kind, args: Vec<NodeId>) -> NodeId {
    let node = split_first(p, kind, args);
    let ignore_nulls = p.dialect.least_greatest_ignores_nulls;
    p.ast.set(node, "ignore_nulls", ignore_nulls);
    node
}

fn log_of(p: &mut Parser, base: &str, args: Vec<NodeId>) -> NodeId {
    let base = p.ast.number(base);
    p.ast.create(
        Kind::Log,
        [
            ("this", base.into()),
            ("expression", args.first().copied().into()),
        ],
    )
}

// py: parser.py::build_logarithm
fn logarithm(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let mut this = args.first().copied();
    let mut expression = args.get(1).copied();
    if expression.is_some() {
        if p.dialect.log_base_first == Some(false) {
            std::mem::swap(&mut this, &mut expression);
        }
        return Ok(p.ast.create(
            Kind::Log,
            [("this", this.into()), ("expression", expression.into())],
        ));
    }
    let kind = match p.flags.log_defaults_to_ln {
        true => Kind::Ln,
        false => Kind::Log,
    };
    Ok(p.ast.create(kind, [("this", this.into())]))
}

/// `build_lower` and `build_upper`: a hex argument folds into the hex function.
// py: parser.py::build_lower
// py: parser.py::build_upper
fn cased(p: &mut Parser, kind: Kind, hex: Kind, args: Vec<NodeId>) -> NodeId {
    let arg = args.first().copied();
    if let Some(node) = arg
        && p.ast.is(node, Kind::Hex)
    {
        let this = p.ast.get(node, "this").clone();
        return p.ast.create(hex, [("this", this)]);
    }
    p.ast.create(kind, [("this", arg.into())])
}

// py: parser.py::build_pad
fn pad(p: &mut Parser, args: Vec<NodeId>, is_left: bool) -> NodeId {
    let arg = |i: usize| Value::from(args.get(i).copied());
    let args = [
        ("this", arg(0)),
        ("expression", arg(1)),
        ("fill_pattern", arg(2)),
        ("is_left", is_left.into()),
    ];
    p.ast.create(Kind::Pad, args)
}

// py: parser.py::build_trim
pub(crate) fn trim(p: &mut Parser, args: Vec<NodeId>, position: &str) -> NodeId {
    let arg = |i: usize| Value::from(args.get(i).copied());
    let args = [
        ("this", arg(0)),
        ("expression", arg(1)),
        ("position", position.into()),
    ];
    p.ast.create(Kind::Trim, args)
}

impl Parser {
    // py: parser.py::Parser._replace_lambda
    pub fn replace_lambda(&mut self, node: Option<NodeId>, expressions: &[NodeId]) -> Res {
        let Some(mut node) = node else {
            return Ok(None);
        };
        // A later argument of the same name wins, as in the Python dict
        let lambda_types: Vec<(String, Option<NodeId>)> = expressions
            .iter()
            .map(|&e| (self.ast.name(e).to_owned(), self.ast.child(e, "to")))
            .collect();

        let columns: Vec<NodeId> = self.ast.find_all(node, &[Kind::Column], true).collect();
        for column in columns {
            let parts = self.ast.parts(column)?;
            let first = parts.first().map_or("", |&part| self.ast.name(part));
            let Some(&(_, typ)) = lambda_types.iter().rev().find(|(name, _)| name == first) else {
                continue;
            };
            let mut replacement = if self.ast.text(column, "table").is_empty() {
                self.ast.child(column, "this").unwrap_or(column)
            } else {
                self.ast.to_dot(column, true)?
            };
            if let Some(typ) = typ
                && self.ast.is(typ, Kind::DataType)
            {
                let to = self.ast.copy(typ);
                replacement = self.expression(
                    Kind::Cast,
                    [("this", replacement.into()), ("to", to.into())],
                )?;
            }

            let mut parent = self.ast[column].parent;
            let mut in_dot = false;
            while let Some(dot) = parent
                && self.ast.is(dot, Kind::Dot)
            {
                in_dot = true;
                if !self.ast[dot]
                    .parent
                    .is_some_and(|outer| self.ast.is(outer, Kind::Dot))
                {
                    self.ast.replace(dot, replacement);
                    break;
                }
                parent = self.ast[dot].parent;
            }
            if !in_dot {
                if column == node {
                    node = replacement;
                } else {
                    self.ast.replace(column, replacement);
                }
            }
        }
        Ok(Some(node))
    }

    // py: parser.py::Parser._parse_ceil_floor
    fn parse_ceil_floor(&mut self, kind: Kind) -> Res {
        let args = self.parse_csv(|parser| parser.parse_lambda(false))?;
        let to = match self.match_text_seq(&["TO"]) {
            true => self.parse_var(false, None, false)?,
            false => None,
        };
        self.expression(
            kind,
            [
                ("this", args.first().copied().into()),
                ("decimals", args.get(1).copied().into()),
                ("to", to.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_trim
    fn parse_trim(&mut self) -> Res {
        let mut position = None;
        let mut collation = None;
        let mut expression = None;

        let flags = self.flags;
        if self.match_texts(flags.trim_types) {
            position = Some(self.prev_upper());
        }

        let mut this = self.parse_bitwise()?;
        if self.match_any(&[TokenType::FROM, TokenType::COMMA]) {
            let invert = self.prev_type() == TokenType::FROM || flags.trim_pattern_first;
            expression = self.parse_bitwise()?;
            if invert {
                std::mem::swap(&mut this, &mut expression);
            }
        }

        if self.match_(TokenType::COLLATE) {
            collation = self.parse_bitwise()?;
        }

        self.expression(
            Kind::Trim,
            [
                ("this", this.into()),
                ("position", position.into()),
                ("expression", expression.into()),
                ("collation", collation.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_substring
    pub fn parse_substring_base(&mut self) -> Res {
        self.reach("_parse_substring");
        let mut args = self.parse_csv(|parser| parser.parse_bitwise())?;

        let (mut start, mut length) = (None, None);
        while self.has_curr() {
            if self.match_(TokenType::FROM) {
                start = self.parse_bitwise()?;
            } else if self.match_(TokenType::FOR) {
                if start.is_none() {
                    start = Some(self.ast.number("1"));
                }
                length = self.parse_bitwise()?;
            } else {
                break;
            }
        }
        args.extend(start);
        args.extend(length);

        let count = args.len();
        let args = args.into_iter().map(Value::Node).collect();
        let node = self.ast.from_arg_list(Kind::Substring, args);
        self.validate_expression(node, Some(count)).map(Some)
    }
}
