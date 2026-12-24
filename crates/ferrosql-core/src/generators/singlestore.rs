//! Port of `sqlglot/generators/singlestore.py`.

use super::GeneratorPort;
use crate::optimizer::schema::parse_data_type;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::{Dialect, GeneratorClass, helpers};
use crate::errors::SqlglotError;
use crate::generator::{Expressions, Generator, Sql, SqlFn};
use crate::time::format_time;

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &[],
    hooks: |_| {},
    method,
    transform,
};

/// `Dialect.DATEINT_FORMAT`.
const DATEINT_FORMAT: &str = "'%Y%m%d'";

/// `INVERSE_VECTOR_TYPE_ALIASES` of the dialect.
const VECTOR_TYPES: &[(&str, &str)] = &[
    ("TINYINT", "I8"),
    ("SMALLINT", "I16"),
    ("INT", "I32"),
    ("BIGINT", "I64"),
    ("FLOAT", "F32"),
    ("DOUBLE", "F64"),
];

fn value(g: &Generator, id: NodeId, key: &str) -> Value {
    g.ast.get(id, key).clone()
}

fn call(g: &mut Generator, id: NodeId, name: &str, keys: &[&str]) -> Sql {
    let args: Vec<Value> = keys.iter().map(|key| value(g, id, key)).collect();
    g.func(name, &args)
}

fn without(g: &mut Generator, id: NodeId, args: &[&str]) -> Result<(), SqlglotError> {
    helpers::unsupported_args(g, id, args)
}

fn renamed(g: &mut Generator, id: NodeId, name: &str, unsupported: &[&str]) -> Sql {
    without(g, id, unsupported)?;
    helpers::rename_func(g, id, name)
}

/// `self.format_time(expression, inverse_time_mapping=MYSQL_INVERSE_TIME_MAPPING)`.
fn mysql_time(g: &mut Generator, id: NodeId) -> Result<Option<String>, SqlglotError> {
    let format = g.sql_key(id, "format")?;
    let mapping = Dialect::get_or_raise("mysql")?
        .inverse_time_mapping
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    Ok(format_time(&format, &mapping, None))
}

fn with_mysql_time(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let format = mysql_time(g, id)?;
    let args = [value(g, id, "this"), format.into()];
    g.func(name, &args)
}

fn with_time(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let format = helpers::generator_format_time(g, id)?;
    let args = [value(g, id, "this"), format.into()];
    g.func(name, &args)
}

fn suffixed(g: &mut Generator, id: NodeId, suffix: &str) -> Sql {
    Ok(format!("{} {suffix}", g.sql_key(id, "this")?))
}

fn cast_operator(g: &mut Generator, id: NodeId, operator: &str) -> Sql {
    without(g, id, &["format", "action", "default"])?;
    let this = g.sql_key(id, "this")?;
    let to = g.sql_key(id, "to")?;
    Ok(format!("{this} {operator} {to}"))
}

fn date_int(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    Ok(format!("(DATE_FORMAT({this}, {DATEINT_FORMAT}) :> INT)"))
}

fn diff(g: &mut Generator, id: NodeId) -> Sql {
    match g.ast.get(id, "unit") {
        Value::None => call(g, id, "DATEDIFF", &["this", "expression"]),
        _ => helpers::timestampdiff_sql(g, id),
    }
}

fn truncate(g: &mut Generator, id: NodeId) -> Sql {
    without(g, id, &["zone"])?;
    helpers::timestamptrunc_sql(g, id, "DATE_TRUNC", false)
}

fn binary_node(g: &mut Generator, kind: Kind, this: NodeId, expression: NodeId) -> NodeId {
    g.ast.create(
        kind,
        [("this", this.into()), ("expression", expression.into())],
    )
}

/// `left <op> right` on expressions, as `Condition._binop` builds it.
fn binop(g: &mut Generator, kind: Kind, left: NodeId, right: NodeId) -> NodeId {
    let wrap = !g.ast.is(left, kind) && !g.ast.is(right, kind);
    let [left, right] = [left, right].map(|side| {
        let copy = g.ast.copy(side);
        match wrap && g.ast.is(copy, Kind::Binary) {
            true => g.ast.create(Kind::Paren, [("this", copy.into())]),
            false => copy,
        }
    });
    binary_node(g, kind, left, right)
}

// py: generators/singlestore.py::SingleStoreGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::TsOrDsToDate => |g, id| match g.flag(id, "format") {
            true => with_time(g, id, "TO_DATE"),
            false => call(g, id, "DATE", &["this"]),
        },
        Kind::StrToTime => |g, id| with_time(g, id, "TO_TIMESTAMP"),
        Kind::ToChar => |g, id| with_time(g, id, "TO_CHAR"),
        Kind::StrToDate => |g, id| with_mysql_time(g, id, "STR_TO_DATE"),
        Kind::TimeToStr => |g, id| with_mysql_time(g, id, "DATE_FORMAT"),
        Kind::UnixToStr => |g, id| with_mysql_time(g, id, "FROM_UNIXTIME"),
        Kind::UnixToTime => |g, id| {
            without(g, id, &["scale", "zone", "hours", "minutes"])?;
            with_mysql_time(g, id, "FROM_UNIXTIME")
        },
        Kind::UnixToTimeStr => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("FROM_UNIXTIME({this}) :> TEXT"))
        },
        Kind::Date => |g, id| renamed(g, id, "DATE", &["zone", "expressions"]),
        Kind::Cast => |g, id| cast_operator(g, id, ":>"),
        Kind::CastToStrType => |g, id| {
            let to = g.ast.child(id, "to").map(|to| g.ast.name(to).to_owned());
            let dialect = Dialect::get_or_raise("")?;
            let (parsed, root) = parse_data_type(&dialect, &to.unwrap_or_default(), false)?;
            let to = g.ast.copy_from(&parsed, root);
            let this = helpers::required(&g.ast, id, "this")?;
            let cast = g.ast.cast(this, &Value::Node(to), &[], true)?;
            g.sql(cast)
        },
        Kind::TryCast => |g, id| cast_operator(g, id, "!:>"),
        Kind::StrToUnix => |g, id| renamed(g, id, "UNIX_TIMESTAMP", &["format"]),
        Kind::TimeToUnix | Kind::TimeStrToUnix | Kind::UnixSeconds => {
            |g, id| renamed(g, id, "UNIX_TIMESTAMP", &[])
        }
        Kind::DateBin => |g, id| {
            without(g, id, &["unit", "zone"])?;
            call(g, id, "TIME_BUCKET", &["this", "expression", "origin"])
        },
        Kind::TimeStrToDate => |g, id| {
            let Some(this) = g.ast.child(id, "this") else {
                return Ok(String::new());
            };
            let mapping = GeneratorClass::Root.flags().type_mapping;
            let cast = g.ast.cast(this, &DType::DATE.into(), mapping, true)?;
            g.sql(cast)
        },
        Kind::FromTimeZone => |g, id| {
            let args = [value(g, id, "this"), value(g, id, "zone"), "'UTC'".into()];
            g.func("CONVERT_TZ", &args)
        },
        Kind::DiToDate => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("STR_TO_DATE({this}, {DATEINT_FORMAT})"))
        },
        Kind::DateToDi | Kind::TsOrDiToDi => date_int,
        Kind::Time => |g, id| {
            without(g, id, &["zone"])?;
            suffixed(g, id, ":> TIME")
        },
        Kind::DatetimeAdd => |g, id| {
            let to_sql: fn(&mut Generator, NodeId) -> Sql =
                |g, id| super::mysql::date_add_sql(g, id, "ADD");
            helpers::remove_ts_or_ds_to_date(g, id, Some(to_sql), &["this"])
        },
        Kind::DatetimeTrunc | Kind::DateTrunc | Kind::TimestampTrunc => truncate,
        Kind::DatetimeSub => |g, id| helpers::date_add_interval_sql(g, id, "DATE", "SUB"),
        Kind::DatetimeDiff => helpers::timestampdiff_sql,
        Kind::DateDiff => |g, id| {
            without(g, id, &["zone"])?;
            diff(g, id)
        },
        Kind::TsOrDsDiff => diff,
        Kind::CurrentDatetime => |g, _| {
            let six = g.ast.number("6");
            let now = g.ast.create(Kind::CurrentTimestamp, [("this", six.into())]);
            let size = g.ast.number("6");
            let param = g.ast.create(Kind::DataTypeParam, [("this", size.into())]);
            let to = g.ast.create(
                Kind::DataType,
                [
                    ("this", DType::DATETIME.into()),
                    ("expressions", vec![Value::Node(param)].into()),
                ],
            );
            let cast = g
                .ast
                .create(Kind::Cast, [("this", now.into()), ("to", to.into())]);
            g.sql(cast)
        },
        Kind::JSONExtract => |g, id| {
            let unsupported = [
                "only_json_types",
                "expressions",
                "variant_extract",
                "json_query",
                "option",
                "quote",
                "on_condition",
                "requires_json",
            ];
            without(g, id, &unsupported)?;
            helpers::json_extract_segments(g, id, "JSON_EXTRACT_JSON", true, None)
        },
        Kind::JSONBExtract => {
            |g, id| helpers::json_extract_segments(g, id, "BSON_EXTRACT_BSON", true, None)
        }
        Kind::JSONPathKey => helpers::json_path_key_only_name,
        Kind::JSONPathRoot => |_, _| Ok(String::new()),
        Kind::JSONPathSubscript => |g, id| {
            let this = value(g, id, "this");
            Ok(g.ast.json_path_part(&this))
        },
        Kind::JSONFormat => {
            |g, id| renamed(g, id, "JSON_PRETTY", &["options", "is_json"])
        }
        Kind::JSONArrayAgg => |g, id| {
            without(g, id, &["null_handling", "return_type", "strict"])?;
            let args = g.format_args(&[value(g, id, "this")], ", ")?;
            let order = g.sql_key(id, "order")?;
            Ok(format!("JSON_AGG({args}{order})"))
        },
        Kind::JSONArray => |g, id| {
            let unsupported = ["null_handling", "return_type", "strict"];
            renamed(g, id, "JSON_BUILD_ARRAY", &unsupported)
        },
        Kind::JSONBExists => |g, id| call(g, id, "BSON_MATCH_ANY_EXISTS", &["this", "path"]),
        Kind::JSONExists => |g, id| {
            if g.flag(id, "from_dcolonqmark") {
                let this = g.sql_key(id, "this")?;
                return Ok(format!("{this}::?{}", g.sql_key(id, "path")?));
            }
            call(g, id, "JSON_MATCH_ANY_EXISTS", &["this", "path"])
        },
        Kind::JSONObject => |g, id| {
            let unsupported = ["null_handling", "unique_keys", "return_type", "encoding"];
            renamed(g, id, "JSON_BUILD_OBJECT", &unsupported)
        },
        Kind::DayOfWeekIso => |g, id| {
            let day = call(g, id, "DAYOFWEEK", &["this"])?;
            Ok(format!("(({day} + 5) % 7 + 1)"))
        },
        Kind::DayOfMonth => |g, id| renamed(g, id, "DAY", &[]),
        Kind::Hll | Kind::ApproxDistinct => {
            |g, id| renamed(g, id, "APPROX_COUNT_DISTINCT", &[])
        }
        Kind::CountIf => helpers::count_if_to_sum,
        Kind::LogicalOr => |g, id| Ok(format!("MAX(ABS({}))", g.sql_key(id, "this")?)),
        Kind::LogicalAnd => |g, id| Ok(format!("MIN(ABS({}))", g.sql_key(id, "this")?)),
        Kind::ApproxQuantile => |g, id| {
            without(g, id, &["accuracy", "weight"])?;
            let keys = ["this", "quantile", "error_tolerance"];
            call(g, id, "APPROX_PERCENTILE", &keys)
        },
        Kind::VariancePop => |g, id| renamed(g, id, "VAR_POP", &[]),
        Kind::Xor => helpers::bool_xor_sql,
        Kind::Cbrt => |g, id| {
            let [one, three] = ["1", "3"].map(|number| g.ast.number(number));
            let third = binary_node(g, Kind::Div, one, three);
            let pow = g.ast.create(
                Kind::Pow,
                [("this", value(g, id, "this")), ("expression", third.into())],
            );
            g.sql(pow)
        },
        Kind::RegexpLike => |g, id| g.binary(id, "RLIKE"),
        Kind::Repeat => |g, id| {
            let empty = g.ast.string("");
            let length = call(g, id, "LENGTH", &["this"])?;
            // sqlglot puts the generated `LENGTH` call into the tree as a string
            let length = g.ast.create(Kind::Var, [("this", length.into())]);
            let times = g.ast.create(
                Kind::Mul,
                [("this", length.into()), ("expression", value(g, id, "times"))],
            );
            let args = [empty.into(), times.into(), value(g, id, "this")];
            g.func("LPAD", &args)
        },
        Kind::MD5Digest => |g, id| {
            let digest = call(g, id, "MD5", &["this"])?;
            g.func("UNHEX", &[digest.into()])
        },
        Kind::Contains => |g, id| renamed(g, id, "INSTR", &[]),
        Kind::RegexpExtractAll => |g, id| {
            without(g, id, &["position", "occurrence", "group"])?;
            call(g, id, "REGEXP_MATCH", &["this", "expression", "parameters"])
        },
        Kind::RegexpExtract => |g, id| {
            without(g, id, &["group"])?;
            let keys = ["this", "expression", "position", "occurrence", "parameters"];
            call(g, id, "REGEXP_SUBSTR", &keys)
        },
        Kind::StartsWith => |g, id| {
            let caret = g.ast.string("^");
            let pattern = g.func("CONCAT", &[caret.into(), value(g, id, "expression")])?;
            let args = [value(g, id, "this"), pattern.into()];
            g.func("REGEXP_INSTR", &args)
        },
        Kind::FromBase => |g, id| {
            let ten = g.ast.number("10");
            let args = [value(g, id, "this"), value(g, id, "expression"), ten.into()];
            g.func("CONV", &args)
        },
        Kind::RegexpILike => |g, id| {
            let [this, expression] = ["this", "expression"].map(|key| {
                let inner = value(g, id, key);
                g.ast.create(Kind::Lower, [("this", inner)])
            });
            let like = binary_node(g, Kind::RegexpLike, this, expression);
            g.binary(like, "RLIKE")
        },
        Kind::Stuff => stuff_sql,
        Kind::National => |g, id| {
            let name = g.ast.name(id).to_owned();
            let string = g.ast.string(&name);
            g.sql(string)
        },
        Kind::Reduce => |g, id| {
            without(g, id, &["finish"])?;
            call(g, id, "REDUCE", &["initial", "this", "merge"])
        },
        Kind::MatchAgainst => |g, id| {
            without(g, id, &["modifier"])?;
            g.matchagainst_sql(id)
        },
        Kind::Show => |g, id| {
            let unsupported = [
                "history",
                "terse",
                "offset",
                "starts_with",
                "limit",
                "from_",
                "scope",
                "scope_kind",
                "mutex",
                "query",
                "channel",
                "log",
                "types",
                "privileges",
            ];
            without(g, id, &unsupported)?;
            super::mysql::show_sql(g, id)
        },
        _ => return None,
    })
}

fn stuff_sql(g: &mut Generator, id: NodeId) -> Sql {
    let (Some(start), Some(length)) = (g.ast.child(id, "start"), g.ast.child(id, "length")) else {
        return Err(SqlglotError::Value("STUFF needs a start and a length".to_owned()));
    };
    let one = g.ast.number("1");
    let before = g.ast.number("1");
    let previous = binop(g, Kind::Sub, start, before);
    let head = g.func(
        "SUBSTRING",
        &[value(g, id, "this"), one.into(), previous.into()],
    )?;
    let after = binop(g, Kind::Add, start, length);
    let tail = g.func("SUBSTRING", &[value(g, id, "this"), after.into()])?;
    let args = [head.into(), value(g, id, "expression"), tail.into()];
    g.func("CONCAT", &args)
}

// py: generators/singlestore.py::_unicode_substitute
pub(crate) fn unicode_substitute(text: &str, marker: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some(tail) = rest.strip_prefix(marker) {
            let digits = tail.len() - tail.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            let code = u32::from_str_radix(&tail[..digits], 16);
            if let Some(decoded) = code.ok().and_then(char::from_u32) {
                out.push(decoded);
                rest = &tail[digits..];
                continue;
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

// py: generators/singlestore.py::SingleStoreGenerator
fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::IsAscii => isascii_sql,
        Kind::JSONExtractScalar => |g, id| json_scalar(g, id, "JSON_EXTRACT"),
        Kind::JSONBExtractScalar => |g, id| json_scalar(g, id, "BSON_EXTRACT"),
        Kind::JSONExtractArray => |g, id| {
            g.unsupported("Arrays are not supported in SingleStore")?;
            g.function_fallback_sql(id)
        },
        Kind::JSONValue => jsonvalue_sql,
        Kind::WithinGroup => withingroup_sql,
        Kind::All => |g, id| {
            g.unsupported("ALL subquery predicate is not supported in SingleStore")?;
            g.all_sql(id)
        },
        Kind::JSONArrayContains => jsonarraycontains_sql,
        Kind::DataType => datatype_sql,
        Kind::Collate => |g, id| {
            let longtext = g.ast.child(id, "this").is_some_and(|this| {
                g.ast.is(this, Kind::Cast)
                    && g.ast
                        .child(this, "to")
                        .is_some_and(|to| g.ast.is_type(to, &[DType::LONGTEXT]))
            });
            let operator = match longtext {
                true => "COLLATE",
                false => ":> LONGTEXT COLLATE",
            };
            g.binary(id, operator)
        },
        Kind::CurrentDate => currentdate_sql,
        Kind::CurrentTime => |g, id| current_sql(g, id, "UTC_TIME", "CURRENT_TIME", "CurrentTime"),
        Kind::CurrentTimestamp => |g, id| {
            current_sql(g, id, "UTC_TIMESTAMP", "CURRENT_TIMESTAMP", "CurrentTimestamp")
        },
        Kind::StandardHash => standardhash_sql,
        Kind::TruncateTable => truncatetable_sql,
        Kind::RenameColumn => |g, id| {
            if g.flag(id, "exists") {
                g.unsupported("RENAME COLUMN does not support exists")?;
            }
            let old = g.sql_key(id, "this")?;
            let new = g.sql_key(id, "to")?;
            Ok(format!("CHANGE {old} {new}"))
        },
        Kind::AlterColumn => altercolumn_sql,
        Kind::ComputedColumnConstraint => |g, id| {
            let this = g.sql_key(id, "this")?;
            let not_null = if g.flag(id, "not_null") {
                " NOT NULL"
            } else {
                ""
            };
            let mut kind = g.sql_key(id, "data_type")?;
            if kind.is_empty() {
                kind = "AUTO".to_owned();
            }
            Ok(format!("AS {this} PERSISTED {kind}{not_null}"))
        },
        _ => return None,
    })
}

// py: generators/singlestore.py::SingleStoreGenerator.isascii_sql
fn isascii_sql(g: &mut Generator, id: NodeId) -> Sql {
    let Some(this) = g.ast.child(id, "this") else {
        return Ok(String::new());
    };
    let pattern = g.ast.string("^[\x00-\x7f]*$");
    let rlike = binop(g, Kind::RegexpLike, this, pattern);
    let paren = g.ast.create(Kind::Paren, [("this", rlike.into())]);
    g.sql(paren)
}

// py: generators/singlestore.py::SingleStoreGenerator.jsonextractscalar_sql
// py: generators/singlestore.py::SingleStoreGenerator.jsonbextractscalar_sql
fn json_scalar(g: &mut Generator, id: NodeId, prefix: &str) -> Sql {
    let name = match g.ast.get(id, "json_type") {
        Value::None if prefix == "BSON_EXTRACT" => format!("{prefix}_BSON"),
        Value::None => format!("{prefix}_JSON"),
        _ => format!("{prefix}_{}", g.ast.text(id, "json_type")),
    };
    helpers::json_extract_segments(g, id, &name, true, None)
}

// py: generators/singlestore.py::SingleStoreGenerator.jsonvalue_sql
fn jsonvalue_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "on_condition") {
        g.unsupported("JSON_VALUE does not support on_condition")?;
    }
    let mut result = g.ast.create(
        Kind::JSONExtractScalar,
        [
            ("this", value(g, id, "this")),
            ("expression", value(g, id, "path")),
            ("json_type", "STRING".into()),
        ],
    );
    if let Some(returning) = g.ast.child(id, "returning") {
        result = g.ast.create(
            Kind::Cast,
            [("this", result.into()), ("to", returning.into())],
        );
    }
    g.sql(result)
}

// py: generators/singlestore.py::SingleStoreGenerator.withingroup_sql
fn withingroup_sql(g: &mut Generator, id: NodeId) -> Sql {
    let percentile = g.ast.child(id, "this").is_some_and(|this| {
        g.ast
            .is_any(this, &[Kind::PercentileCont, Kind::PercentileDisc])
    });
    let ordered = g
        .ast
        .child(id, "expression")
        .is_some_and(|order| g.ast.is(order, Kind::Order));
    if !(percentile && ordered) {
        return g.withingroup_sql(id);
    }
    // SingleStore includes trailing NULLs in percentile calculations, so we sort them first
    let copy = g.ast.copy(id);
    if let Some(order) = g.ast.child(copy, "expression") {
        let items: Vec<NodeId> = g
            .ast
            .expressions(order)
            .iter()
            .filter_map(Value::as_node)
            .collect();
        for item in items {
            g.ast.set(item, "nulls_first", true);
        }
    }
    g.withingroup_sql(copy)
}

// py: generators/singlestore.py::SingleStoreGenerator.jsonarraycontains_sql
fn jsonarraycontains_sql(g: &mut Generator, id: NodeId) -> Sql {
    let json_type = g.ast.text(id, "json_type").to_uppercase();
    if !json_type.is_empty() {
        let name = format!("JSON_ARRAY_CONTAINS_{json_type}");
        return call(g, id, &name, &["expression", "this"]);
    }
    let this = call(g, id, "TO_JSON", &["this"])?;
    let args = [value(g, id, "expression"), this.into()];
    g.func("JSON_ARRAY_CONTAINS_JSON", &args)
}

// py: generators/singlestore.py::SingleStoreGenerator.datatype_sql
fn datatype_sql(g: &mut Generator, id: NodeId) -> Sql {
    for name in ["kind", "values"] {
        if g.flag(id, name) {
            g.unsupported(&format!("DATATYPE does not support {name}"))?;
        }
    }
    if g.flag(id, "nested") && !g.ast.is_type(id, &[DType::STRUCT]) {
        let dtype = g.ast.this(id).as_dtype().map(|dtype| format!("{dtype:?}"));
        g.unsupported(&format!(
            "Argument 'nested' is not supported for representation of '{}' in SingleStore",
            dtype.unwrap_or_default()
        ))?;
    }
    if g.ast.is_type(id, &[DType::VARBINARY]) && g.ast.expressions(id).is_empty() {
        // `VARBINARY` must always have a size
        return Ok("BLOB".to_owned());
    }
    // 65 is a maximum precision supported in SingleStore
    let decimals = [
        (DType::DECIMAL32, "9"),
        (DType::DECIMAL64, "18"),
        (DType::DECIMAL128, "38"),
        (DType::DECIMAL256, "65"),
    ];
    for (dtype, precision) in decimals {
        if g.ast.is_type(id, &[dtype]) {
            let scale = g.expressions(id, Expressions::flat("expressions"))?;
            // sqlglot takes the first character of the joined sizes, and fails without any
            let Some(first) = scale.chars().next() else {
                return Err(SqlglotError::Value("string index out of range".to_owned()));
            };
            return Ok(format!("DECIMAL({precision}, {first})"));
        }
    }
    if g.ast.is_type(id, &[DType::VECTOR]) {
        let sizes: Vec<NodeId> = g
            .ast
            .expressions(id)
            .iter()
            .filter_map(Value::as_node)
            .collect();
        if let [element, count] = sizes[..] {
            let mut name = g.sql(element)?;
            if let Some((_, alias)) = VECTOR_TYPES.iter().find(|(long, _)| *long == name) {
                name = (*alias).to_owned();
            }
            return Ok(format!("VECTOR({}, {name})", g.sql(count)?));
        }
    }
    super::mysql::datatype_sql(g, id)
}

fn is_utc(g: &Generator, arg: NodeId) -> bool {
    g.ast.is(arg, Kind::Literal) && g.ast.name(arg).to_lowercase() == "utc"
}

// py: generators/singlestore.py::SingleStoreGenerator.currentdate_sql
fn currentdate_sql(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(zone) = g.ast.child(id, "this") {
        if is_utc(g, zone) {
            return g.func("UTC_DATE", &[]);
        }
        g.unsupported("CurrentDate with timezone is not supported in SingleStore")?;
    }
    g.func("CURRENT_DATE", &[])
}

// py: generators/singlestore.py::SingleStoreGenerator.currenttime_sql
// py: generators/singlestore.py::SingleStoreGenerator.currenttimestamp_sql
fn current_sql(g: &mut Generator, id: NodeId, utc: &str, name: &str, class: &str) -> Sql {
    if let Some(arg) = g.ast.child(id, "this") {
        if is_utc(g, arg) {
            return g.func(utc, &[]);
        }
        if g.ast.is(arg, Kind::Literal) && g.ast.is_number(arg) {
            return g.func(name, &[arg.into()]);
        }
        g.unsupported(&format!(
            "{class} with timezone is not supported in SingleStore"
        ))?;
    }
    g.func(name, &[])
}

// py: generators/singlestore.py::SingleStoreGenerator.standardhash_sql
fn standardhash_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut name = "SHA";
    if let Some(hash) = g.ast.child(id, "expression") {
        if g.ast.is(hash, Kind::Literal) {
            match g.ast.name(hash).to_lowercase().as_str() {
                "sha" => {}
                "md5" => name = "MD5",
                _ => {
                    let method = g.ast.name(hash).to_owned();
                    g.unsupported(&format!(
                        "{method} hash method is not supported in SingleStore"
                    ))?;
                }
            }
        } else {
            g.unsupported("STANDARD_HASH function is not supported in SingleStore")?;
        }
    }
    call(g, id, name, &["this"])
}

// py: generators/singlestore.py::SingleStoreGenerator.truncatetable_sql
fn truncatetable_sql(g: &mut Generator, id: NodeId) -> Sql {
    for name in [
        "is_database",
        "exists",
        "cluster",
        "identity",
        "option",
        "partition",
    ] {
        if g.flag(id, name) {
            g.unsupported(&format!("TRUNCATE TABLE does not support {name}"))?;
        }
    }
    let tables: Vec<NodeId> = g
        .ast
        .expressions(id)
        .iter()
        .filter_map(Value::as_node)
        .collect();
    let mut statements = Vec::with_capacity(tables.len());
    for table in tables {
        statements.push(format!("TRUNCATE {}", g.sql(table)?));
    }
    Ok(statements.join("; "))
}

// py: generators/singlestore.py::SingleStoreGenerator.altercolumn_sql
fn altercolumn_sql(g: &mut Generator, id: NodeId) -> Sql {
    for name in ["drop", "comment", "visible", "using"] {
        if g.flag(id, name) {
            g.unsupported(&format!("ALTER COLUMN does not support {name}"))?;
        }
    }
    let alter = super::mysql::altercolumn_sql(g, id)?;
    let mut collate = g.sql_key(id, "collate")?;
    if !collate.is_empty() {
        collate = format!(" COLLATE {collate}");
    }
    Ok(format!("{alter}{collate}"))
}
