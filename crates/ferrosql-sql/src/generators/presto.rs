//! Port of `sqlglot/generators/presto.py`. There is no annotator, so `_with_inferred_type` only
//! answers for literals, casts and columns.

use super::GeneratorPort;
use crate::optimizer::annotate_types::inferred_type;
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::helpers::{self, TEXT_TYPES};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::expressions::{Convert, Name};
use crate::generator::{Expressions, Generator, GeneratorHooks, INTEGER_TYPES, Sql, SqlFn};
use crate::helper::is_float;
use crate::optimizer::scope::walk_scope;
use crate::time::format_time;
use crate::transforms;

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &["offset_limit_modifiers", "_native_dayofweek_sql"],
    hooks,
    method,
    transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.query.offset_limit_modifiers = offset_limit_modifiers;
    hooks.expr.native_dayofweek_sql = native_dayofweek_sql;
}

// py: generators/presto.py::PrestoGenerator._native_dayofweek_sql
fn native_dayofweek_sql(g: &mut Generator, id: NodeId) -> Sql {
    // ISO Sunday is 7, so modulo 7 gives Sunday = 0.
    let this = required(g, id, "this")?;
    let day = node(&mut g.ast, Kind::DayOfWeekIso, this);
    let seven = g.ast.literal_number("7");
    let modulo = pair(&mut g.ast, Kind::Mod, day, seven);
    let paren = g.ast.paren(modulo, false);
    g.sql(paren)
}

type Res<T = NodeId> = Result<T, SqlglotError>;

fn value(g: &Generator, id: NodeId, key: &str) -> Value {
    g.ast.get(id, key).clone()
}

fn func_of(g: &mut Generator, id: NodeId, name: &str, keys: &[&str]) -> Sql {
    let args: Vec<Value> = keys.iter().map(|key| value(g, id, key)).collect();
    g.func(name, &args)
}

fn node(ast: &mut Ast, kind: Kind, this: NodeId) -> NodeId {
    ast.create(kind, [("this", this.into())])
}

fn pair(ast: &mut Ast, kind: Kind, this: NodeId, expression: NodeId) -> NodeId {
    let args = [("this", this.into()), ("expression", expression.into())];
    ast.create(kind, args)
}

/// `exp.cast(expression, to)`.
fn cast(ast: &mut Ast, expression: NodeId, to: DType) -> Res {
    Ok(ast.cast(expression, &Value::DType(to), &[], true)?)
}

fn required(g: &Generator, id: NodeId, key: &str) -> Res {
    helpers::required(&g.ast, id, key)
}


// py: generators/presto.py::_initcap_sql
fn initcap_sql(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(delimiters) = g.ast.child(id, "expression") {
        let default = g.dialect.initcap_default_delimiter_chars;
        if !(g.ast.is_string(delimiters) && g.ast.this(delimiters).as_str() == Some(default)) {
            g.unsupported("INITCAP does not support custom delimiters")?;
        }
    }
    let this = g.sql_key(id, "this")?;
    Ok(format!(
        r"REGEXP_REPLACE({this}, '(\w)(\w*)', x -> UPPER(x[1]) || LOWER(x[2]))"
    ))
}

// py: generators/presto.py::_array_sort_sql
fn array_sort_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "expression") {
        return func_of(g, id, "ARRAY_SORT", &["this", "expression"]);
    }
    // ARRAY_SORT puts NULLs last, so reversing it sorts descending with NULLs first
    let (asc, nulls_first) =
        helpers::array_sort_order(&g.ast, id).unwrap_or((true, Some(true)));
    if nulls_first == Some(asc) {
        g.unsupported(
            "ARRAY_SORT can't sort ascending with NULLs first or descending with NULLs last",
        )?;
    }
    let sort = func_of(g, id, "ARRAY_SORT", &["this"])?;
    match asc {
        true => Ok(sort),
        false => g.func("REVERSE", &[sort.into()]),
    }
}

// py: generators/presto.py::_schema_sql
fn schema_sql(g: &mut Generator, id: NodeId) -> Sql {
    let parent = g.ast[id].parent;
    if parent.is_some_and(|parent| g.ast.is(parent, Kind::PartitionedByProperty)) {
        // Any columns in the ARRAY[] string literals should not be quoted
        g.ast.transform(id, |ast, n| match ast.is(n, Kind::Identifier) {
            true => Value::Str(ast.name(n).to_owned()),
            false => Value::Node(n),
        });
        let mut literals = Vec::new();
        for item in g.ast.expressions(id).to_vec() {
            let sql = match item.as_node() {
                Some(c) if g.ast.is_any(c, &[Kind::Func, Kind::Property]) => g.sql(c)?,
                Some(c) => g.sql_key(c, "this")?,
                None => g.sql_value(&item)?,
            };
            literals.push(g.ast.string(&sql));
        }
        let array = g
            .ast
            .create(Kind::Array, [("expressions", literals.into())]);
        return g.sql(array);
    }

    if let Some(parent) = parent {
        let schemas: Vec<NodeId> = g.ast.find_all(parent, &[Kind::Schema], true).collect();
        for schema in schemas {
            let owned = g.ast[schema].parent;
            if schema == id || !owned.is_some_and(|p| g.ast.is(p, Kind::Property)) {
                continue;
            }
            let defs: Vec<NodeId> = g.ast.find_all(schema, &[Kind::ColumnDef], true).collect();
            for def in defs {
                let def = g.ast.copy(def);
                g.ast.append(id, "expressions", def);
            }
        }
    }
    g.schema_sql(id)
}

// py: generators/presto.py::_quantile_sql
fn quantile_sql(g: &mut Generator, id: NodeId) -> Sql {
    g.unsupported("Presto does not support exact quantiles")?;
    func_of(g, id, "APPROX_PERCENTILE", &["this", "quantile"])
}

// py: generators/presto.py::_str_to_time_sql
fn str_to_time_sql(g: &mut Generator, id: NodeId) -> Sql {
    let format = helpers::generator_format_time(g, id)?;
    let this = value(g, id, "this");
    g.func("DATE_PARSE", &[this, format.into()])
}

// py: generators/presto.py::_ts_or_ds_to_date_sql
fn ts_or_ds_to_date_sql(g: &mut Generator, id: NodeId) -> Sql {
    let format = helpers::generator_format_time(g, id)?;
    let defaults = [g.dialect.time_format, g.dialect.date_format];
    if format.is_some_and(|format| !format.is_empty() && !defaults.contains(&format.as_str())) {
        let parsed = str_to_time_sql(g, id)?;
        // `exp.cast` of SQL text parses it
        let parsed = g.ast.create(Kind::Var, [("this", parsed.into())]);
        let date = cast(&mut g.ast, parsed, DType::DATE)?;
        return g.sql(date);
    }
    let this = required(g, id, "this")?;
    let timestamp = cast(&mut g.ast, this, DType::TIMESTAMP)?;
    let date = cast(&mut g.ast, timestamp, DType::DATE)?;
    g.sql(date)
}

// py: generators/presto.py::_ts_or_ds_add_sql
fn ts_or_ds_add_sql(g: &mut Generator, id: NodeId) -> Sql {
    let id = helpers::ts_or_ds_add_cast(&mut g.ast, id)?;
    let unit = helpers::unit_to_str(&mut g.ast, id, "DAY");
    let args = [unit.into(), value(g, id, "expression"), value(g, id, "this")];
    g.func("DATE_ADD", &args)
}

// py: generators/presto.py::_ts_or_ds_diff_sql
fn ts_or_ds_diff_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(g, id, "this")?;
    let this = cast(&mut g.ast, this, DType::TIMESTAMP)?;
    let expr = required(g, id, "expression")?;
    let expr = cast(&mut g.ast, expr, DType::TIMESTAMP)?;
    let unit = helpers::unit_to_str(&mut g.ast, id, "DAY");
    g.func("DATE_DIFF", &[unit.into(), expr.into(), this.into()])
}

// py: generators/presto.py::_first_last_sql
fn first_last_sql(g: &mut Generator, id: NodeId) -> Sql {
    let ancestor = g
        .ast
        .find_ancestor(id, &[Kind::MatchRecognize, Kind::Select]);
    if ancestor.is_some_and(|found| g.ast.is(found, Kind::MatchRecognize)) {
        return g.function_fallback_sql(id);
    }
    g.rename_func_sql("ARBITRARY", id)
}

// py: generators/presto.py::_unix_to_time_sql
fn unix_to_time_sql(g: &mut Generator, id: NodeId) -> Sql {
    let timestamp = g.sql_key(id, "this")?;
    let seconds = g
        .ast
        .child(id, "scale")
        .is_none_or(|scale| g.ast.is_number(scale) && g.ast.name(scale) == "0");
    if seconds {
        return g.rename_func_sql("FROM_UNIXTIME", id);
    }
    let scale = g.sql_key(id, "scale")?;
    Ok(format!(
        "FROM_UNIXTIME(CAST({timestamp} AS DOUBLE) / POW(10, {scale}))"
    ))
}

// py: generators/presto.py::_date_delta_sql
fn date_delta_sql(g: &mut Generator, id: NodeId, negate: bool) -> Sql {
    let mut interval = required(g, id, "expression")?;
    // Presto can retain DOUBLE for computed intervals (e.g. Spark FLOOR returns BIGINT)
    let plain = [Kind::Column, Kind::Cast, Kind::Literal];
    let computed = g.ast.type_of(interval).is_some() && !g.ast.is_any(interval, &plain);
    if computed || !INTEGER_TYPES.contains(&inferred_type(&mut g.ast, interval, &g.dialect)?) {
        interval = cast(&mut g.ast, interval, DType::BIGINT)?;
    }
    let unit = helpers::unit_to_str(&mut g.ast, id, "DAY");
    if negate {
        interval = g
            .ast
            .binop(interval, Kind::Mul, &Convert::Number("-1"), false);
    }
    let this = value(g, id, "this");
    g.func("DATE_ADD", &[unit.into(), interval.into(), this])
}

// py: generators/presto.py::_date_diff_sql
fn date_diff_sql(g: &mut Generator, id: NodeId) -> Sql {
    // date_diff(unit, ts1, ts2) returns ts2 - ts1, so the operands are swapped
    let mut this = value(g, id, "this");
    let mut expr = value(g, id, "expression");
    let mut unit = helpers::unit_to_str(&mut g.ast, id, "DAY");

    // DATE_DIFF counts complete units, `date_part_boundary` counts boundary crossings, so the
    // operands are truncated down to the unit to make the two coincide
    if unit.is_some() && g.flag(id, "date_part_boundary") {
        let raw_unit = g.ast.child(id, "unit");
        let dow = raw_unit.and_then(|raw| helpers::week_unit_to_dow(&g.ast, raw));
        if let Some(dow) = dow {
            unit = Some(g.ast.string("WEEK"));
            // DATE_TRUNC('WEEK', ...) is Monday-based; shifting both operands realigns it
            let shift = if dow == 7 { 1 } else { 1 - dow };
            if shift != 0 {
                let amount = g.ast.string(&shift.to_string());
                let day = g.ast.var(Name::Str("DAY"))?;
                let parts = [("this", amount.into()), ("unit", day.into())];
                let delta = g.ast.create(Kind::Interval, parts);
                let parts = [("this", this), ("expression", delta.into())];
                this = g.ast.create(Kind::Add, parts).into();
                let copy = g.ast.copy(delta);
                let parts = [("this", expr), ("expression", copy.into())];
                expr = g.ast.create(Kind::Add, parts).into();
            }
        }
        let week_start = raw_unit.is_some_and(|raw| g.ast.is(raw, Kind::WeekStart));
        if (!week_start || dow.is_some())
            && let Some(unit) = unit
        {
            let trunc = |ast: &mut Ast, operand: Value| {
                let unit = ast.copy(unit);
                let parts = [("unit", unit.into()), ("this", operand)];
                Value::from(ast.create(Kind::DateTrunc, parts))
            };
            this = trunc(&mut g.ast, this);
            expr = trunc(&mut g.ast, expr);
        }
    }
    g.func("DATE_DIFF", &[unit.into(), expr, this])
}

// py: generators/presto.py::_explode_to_unnest_sql
fn explode_to_unnest_sql(g: &mut Generator, id: NodeId) -> Sql {
    let left_join = g.flags.supports_left_join_unnest == Some(true);
    // Missing under `error_level` IGNORE: then it is a plain lateral
    let Some(explode) = g.ast.child(id, "this") else {
        return helpers::explode_to_unnest_sql(g, id, left_join);
    };
    if g.ast.is(explode, Kind::Explode) {
        let exploded = g.ast.child(explode, "this");
        let exploded_type = exploded.and_then(|this| g.ast.type_of(this));
        // A best-effort transpilation of LATERAL VIEW EXPLODE on a struct array
        if let Some(alias) = g.ast.child(id, "alias")
            && g.ast.is(alias, Kind::TableAlias)
            && let Some(exploded_type) = exploded_type
            && g.ast.is_type(exploded_type, &[DType::ARRAY])
            && let Some(element) = g.ast.expressions(exploded_type).first()
            && let Some(element) = element.as_node()
            && g.ast.is_type(element, &[DType::STRUCT])
        {
            // Unnesting a ROW produces N columns, so the alias has to be fixed
            let mut columns = Vec::new();
            for field in helpers::nodes(&g.ast, element, "expressions") {
                let name = required(g, field, "this")?;
                columns.push(g.ast.copy(name));
            }
            g.ast.set(alias, "columns", columns);
        }
    } else if g.ast.is(explode, Kind::Inline) {
        let this = required(g, explode, "this")?;
        let this = g.ast.copy(this);
        let replacement = node(&mut g.ast, Kind::Explode, this);
        g.ast.replace(explode, replacement);
    }
    helpers::explode_to_unnest_sql(g, id, left_join)
}

// py: generators/presto.py::amend_exploded_column_table
pub(super) fn amend_exploded_column_table(ast: &mut Ast, id: NodeId) -> Res {
    // Columns can be amended only if types were inferred
    if !ast.is(id, Kind::Select) || ast.type_of(id).is_none() {
        return Ok(id);
    }
    let laterals: Vec<NodeId> = helpers::nodes(ast, id, "laterals");
    for lateral in laterals {
        let explode = ast.child(lateral, "this");
        let alias = ast.child(lateral, "alias");
        let (Some(alias), true) = (alias, explode.is_some_and(|e| ast.is(e, Kind::Explode))) else {
            continue;
        };
        let columns = helpers::nodes(ast, alias, "columns");
        let [column] = columns[..] else {
            continue;
        };
        if !ast.is(alias, Kind::TableAlias) {
            continue;
        }
        let new_table = ast.child(alias, "this");
        let old_table = ast.name(column).to_lowercase();

        // When transpiling a LATERAL VIEW EXPLODE Spark query, the exploded fields may be qualified
        // with the struct column, resulting in invalid Presto references that need to be amended
        let mut columns = walk_scope(ast, id, true, &|_| false);
        columns.retain(|&node| ast.is(node, Kind::Column));
        for column in columns {
            if ast.text(column, "db").to_lowercase() == old_table {
                if let Some(db) = ast.child(column, "db") {
                    ast.pop(db);
                    ast.set(column, "table", db);
                }
            } else if ast.text(column, "table").to_lowercase() == old_table {
                let table = new_table.map(|table| ast.copy(table));
                ast.set(column, "table", table);
            } else if ast.name(column).to_lowercase() == old_table
                && let Some(dot) = ast[column].parent.filter(|&dot| ast.is(dot, Kind::Dot))
                && let Some(field) = ast.child(dot, "expression")
            {
                let table = new_table.map(Name::Node);
                let column = ast.column(Name::Node(field), [table, None, None], &[], None, true)?;
                ast.replace(dot, column);
            }
        }
    }
    Ok(id)
}

// py: generators/presto.py::PrestoGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::ApproxQuantile => |g, id| {
            let keys = ["this", "weight", "quantile", "accuracy"];
            func_of(g, id, "APPROX_PERCENTILE", &keys)
        },
        Kind::Array => |g, id| {
            let brackets: SqlFn = |g, id| {
                let items = g.expressions(id, Expressions::flat("expressions"))?;
                Ok(format!("ARRAY[{items}]"))
            };
            let steps: [transforms::Transform; 1] = [transforms::inherit_struct_field_names];
            transforms::preprocess(g, id, &steps, Some(brackets))
        },
        Kind::ArraySort => array_sort_sql,
        Kind::ArraySlice => helpers::array_slice_to_slice_sql,
        Kind::BitwiseAnd => |g, id| func_of(g, id, "BITWISE_AND", &["this", "expression"]),
        Kind::BitwiseNot => |g, id| func_of(g, id, "BITWISE_NOT", &["this"]),
        Kind::BitwiseOr => |g, id| func_of(g, id, "BITWISE_OR", &["this", "expression"]),
        Kind::BitwiseXor => |g, id| func_of(g, id, "BITWISE_XOR", &["this", "expression"]),
        Kind::Cast | Kind::TryCast => |g, id| {
            transforms::preprocess(g, id, &[transforms::epoch_cast_to_ts], None)
        },
        Kind::CurrentTime => |_, _| Ok("CURRENT_TIME".to_owned()),
        Kind::CurrentTimestamp => |_, _| Ok("CURRENT_TIMESTAMP".to_owned()),
        Kind::CurrentUser => |_, _| Ok("CURRENT_USER".to_owned()),
        Kind::DateAdd | Kind::TimestampAdd => |g, id| date_delta_sql(g, id, false),
        Kind::DateDiff | Kind::DatetimeDiff | Kind::TimestampDiff => date_diff_sql,
        Kind::DateStrToDate => helpers::datestrtodate_sql,
        Kind::DateToDi => |g, id| {
            let this = g.sql_key(id, "this")?;
            let format = g.dialect.dateint_format;
            Ok(format!("CAST(DATE_FORMAT({this}, {format}) AS INT)"))
        },
        Kind::DateSub => |g, id| date_delta_sql(g, id, true),
        Kind::Decode => |g, id| helpers::encode_decode_sql(g, id, "FROM_UTF8", true),
        Kind::DiToDate => |g, id| {
            let this = g.sql_key(id, "this")?;
            let format = g.dialect.dateint_format;
            Ok(format!(
                "CAST(DATE_PARSE(CAST({this} AS VARCHAR), {format}) AS DATE)"
            ))
        },
        Kind::Encode => |g, id| helpers::encode_decode_sql(g, id, "TO_UTF8", true),
        Kind::FileFormatProperty => |g, id| {
            let name = g.ast.name(id).to_owned();
            let literal = g.ast.string(&name);
            Ok(format!("format={}", g.sql(literal)?))
        },
        Kind::First | Kind::Last => first_last_sql,
        Kind::FromTimeZone => |g, id| {
            let this = g.sql_key(id, "this")?;
            let zone = g.sql_key(id, "zone")?;
            Ok(format!("WITH_TIMEZONE({this}, {zone}) AT TIME ZONE 'UTC'"))
        },
        Kind::GenerateSeries | Kind::GenerateDateArray => helpers::sequence_sql,
        Kind::If => |g, id| helpers::if_sql(g, id, "IF", Value::None),
        Kind::ILike => helpers::no_ilike_sql,
        Kind::Initcap => initcap_sql,
        Kind::LastDay => |g, id| func_of(g, id, "LAST_DAY_OF_MONTH", &["this"]),
        Kind::Lateral => explode_to_unnest_sql,
        Kind::Left => helpers::left_to_substring_sql,
        Kind::Levenshtein => |g, id| {
            let unused = ["ins_cost", "del_cost", "sub_cost", "max_dist"];
            helpers::unsupported_args(g, id, &unused)?;
            g.rename_func_sql("LEVENSHTEIN_DISTANCE", id)
        },
        Kind::Pivot => helpers::no_pivot_sql,
        Kind::Quantile => quantile_sql,
        Kind::RegexpExtract | Kind::RegexpExtractAll => helpers::regexp_extract_sql,
        Kind::Right => helpers::right_to_substring_sql,
        Kind::Schema => schema_sql,
        Kind::SchemaCommentProperty => |g, id| g.naked_property(id),
        Kind::Select => |g, id| {
            let steps: [transforms::Transform; 6] = [
                |ast, id| transforms::eliminate_window_clause(ast, id, None),
                transforms::eliminate_qualify,
                transforms::eliminate_distinct_on,
                |ast, id| transforms::explode_projection_to_unnest(ast, id, 1, true),
                transforms::eliminate_semi_and_anti_joins,
                amend_exploded_column_table,
            ];
            transforms::preprocess(g, id, &steps, None)
        },
        Kind::SqlSecurityProperty => |g, id| Ok(format!("SECURITY {}", g.sql_key(id, "this")?)),
        Kind::StrPosition => |g, id| {
            let options = helpers::StrPosition {
                supports_occurrence: true,
                ..Default::default()
            };
            helpers::strposition_sql(g, id, options)
        },
        Kind::StrToDate => |g, id| Ok(format!("CAST({} AS DATE)", str_to_time_sql(g, id)?)),
        Kind::StrToTime => str_to_time_sql,
        Kind::StructExtract => helpers::struct_extract_sql,
        Kind::Table => |g, id| {
            transforms::preprocess(g, id, &[transforms::unnest_generate_series], None)
        },
        Kind::TimestampTrunc => {
            |g, id| helpers::timestamptrunc_sql(g, id, "DATE_TRUNC", false)
        }
        Kind::TimeStrToDate | Kind::TimeStrToTime => {
            |g, id| helpers::timestrtotime_sql(g, id, false)
        }
        Kind::TimeStrToUnix => |g, id| {
            let this = value(g, id, "this");
            let format = g.dialect.time_format;
            let parsed = g.func("DATE_PARSE", &[this, format.into()])?;
            g.func("TO_UNIXTIME", &[parsed.into()])
        },
        Kind::ToChar => |g, id| {
            let format = helpers::generator_format_time(g, id)?;
            let this = value(g, id, "this");
            g.func("DATE_FORMAT", &[this, format.into()])
        },
        Kind::TsOrDiToDi => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!(
                "CAST(SUBSTR(REPLACE(CAST({this} AS VARCHAR), '-', ''), 1, 8) AS INT)"
            ))
        },
        Kind::TsOrDsAdd => ts_or_ds_add_sql,
        Kind::TsOrDsDiff => ts_or_ds_diff_sql,
        Kind::TsOrDsToDate => ts_or_ds_to_date_sql,
        Kind::UnixToStr => |g, id| {
            let this = g.sql_key(id, "this")?;
            let format = helpers::generator_format_time(g, id)?;
            let format = format.unwrap_or_else(|| "None".to_owned());
            Ok(format!("DATE_FORMAT(FROM_UNIXTIME({this}), {format})"))
        },
        Kind::UnixToTime => unix_to_time_sql,
        Kind::UnixToTimeStr => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("CAST(FROM_UNIXTIME({this}) AS VARCHAR)"))
        },
        Kind::With => |g, id| {
            let steps: [transforms::Transform; 1] =
                [transforms::add_recursive_cte_column_names];
            transforms::preprocess(g, id, &steps, None)
        },
        Kind::WithinGroup => |g, id| {
            let steps: [transforms::Transform; 1] =
                [transforms::remove_within_group_for_percentiles];
            transforms::preprocess(g, id, &steps, None)
        },
        Kind::Xor => helpers::bool_xor_sql,
        Kind::MD5 => |g, id| hash_sql(g, id, "MD5", true),
        Kind::MD5Digest => |g, id| hash_sql(g, id, "MD5", false),
        Kind::SHA => |g, id| hash_sql(g, id, "SHA1", true),
        Kind::SHA1Digest => |g, id| hash_sql(g, id, "SHA1", false),
        _ => return None,
    })
}

fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::AddMonths => addmonths_sql,
        Kind::Bracket => |g, id| match g.flag(id, "safe") {
            true => helpers::bracket_to_element_at_sql(g, id),
            false => g.bracket_sql(id),
        },
        Kind::Create => create_sql,
        Kind::DataType => datatype_sql,
        Kind::Delete => delete_sql,
        Kind::Execute => execute_sql,
        Kind::Exists => |g, id| match g.flag(id, "expression") {
            true => func_of(g, id, "ANY_MATCH", &["this", "expression"]),
            false => g.exists_sql(id),
        },
        Kind::Extract => extract_sql,
        Kind::Greatest => |g, id| greatest_least_sql(g, id, "ARRAY_MAX"),
        Kind::Least => |g, id| greatest_least_sql(g, id, "ARRAY_MIN"),
        Kind::GroupConcat => |g, id| {
            let this = value(g, id, "this");
            let items = g.func("ARRAY_AGG", &[this])?;
            let separator = value(g, id, "separator");
            g.func("ARRAY_JOIN", &[items.into(), separator])
        },
        Kind::Interval => interval_sql,
        Kind::JSONExtract => jsonextract_sql,
        Kind::JSONFormat => jsonformat_sql,
        Kind::SHA2 | Kind::SHA2Digest => sha2_sql,
        Kind::Show => show_sql,
        Kind::StrToUnix => strtounix_sql,
        Kind::Struct => struct_sql,
        Kind::TimeToStr => timetostr_sql,
        Kind::Timestamp => timestamp_sql,
        Kind::Transaction => transaction_sql,
        _ => return None,
    })
}

// py: generators/presto.py::PrestoGenerator.datatype_sql
fn datatype_sql(g: &mut Generator, id: NodeId) -> Sql {
    let temporal = g
        .ast
        .this(id)
        .as_dtype()
        .is_some_and(|dtype| helpers::TEMPORAL_TYPES.contains(&dtype));
    if g.flags.supports_temporal_precision != Some(true) && temporal {
        let first = g.ast.expressions(id).first().and_then(Value::as_node);
        if first.is_some_and(|first| g.ast.name(first) != "3") {
            g.unsupported("Presto only supports millisecond precision for temporal types")?;
        }
        g.ast.set(id, "expressions", Value::None);
    }
    g.datatype_sql(id)
}

// py: generators/presto.py::PrestoGenerator._greatest_least_sql
fn greatest_least_sql(g: &mut Generator, id: NodeId, array_func: &str) -> Sql {
    let ignores = g.ast.get(id, "ignore_nulls") != &Value::Bool(false);
    if g.ast.expressions(id).is_empty() || !ignores {
        return g.function_fallback_sql(id);
    }
    let mut items = vec![value(g, id, "this")];
    items.extend_from_slice(g.ast.expressions(id));
    let array = format!("ARRAY[{}]", g.format_args(&items, ", ")?);
    // Presto disallows lambdas in GROUP BY. Removing duplicates does not affect extrema.
    let kept = g.func("ARRAY_EXCEPT", &[array.into(), "ARRAY[NULL]".into()])?;
    g.func(array_func, &[kept.into()])
}

// py: generators/presto.py::PrestoGenerator.timestamp_sql
fn timestamp_sql(g: &mut Generator, id: NodeId) -> Sql {
    let zone = value(g, id, "zone");
    if g.flag(id, "with_tz") && zone.truthy() {
        let mut this = required(g, id, "this")?;
        if g.ast.is_string(this)
            || g.ast.is_type(this, TEXT_TYPES)
            || g.ast.is_type(this, &[DType::DATE])
        {
            this = cast(&mut g.ast, this, DType::TIMESTAMP)?;
        }
        return g.func("WITH_TIMEZONE", &[this.into(), zone]);
    }
    helpers::no_timestamp_sql(g, id)
}

// py: generators/presto.py::PrestoGenerator.extract_sql
fn extract_sql(g: &mut Generator, id: NodeId) -> Sql {
    let date_part = g.ast.name(id).to_owned();
    if !date_part.starts_with("EPOCH") {
        return g.extract_sql(id);
    }
    let scale = match date_part.as_str() {
        "EPOCH_MILLISECOND" => Some("1000"),
        "EPOCH_MICROSECOND" => Some("1000000"),
        "EPOCH_NANOSECOND" => Some("1000000000"),
        _ => None,
    };
    let value = required(g, id, "expression")?;
    let timestamp = cast(&mut g.ast, value, DType::TIMESTAMP)?;
    let mut to_unix = node(&mut g.ast, Kind::TimeToUnix, timestamp);
    if let Some(scale) = scale {
        let scale = g.ast.number(scale);
        to_unix = pair(&mut g.ast, Kind::Mul, to_unix, scale);
    }
    g.sql(to_unix)
}

// py: generators/presto.py::PrestoGenerator.addmonths_sql
fn addmonths_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = required(g, id, "this")?;
    if g.ast.is_string(this) || g.ast.is_type(this, TEXT_TYPES) {
        this = node(&mut g.ast, Kind::TimeStrToTime, this);
    }
    if g.ast.is_type(id, &[DType::DATE]) && !g.ast.is_type(this, &[DType::DATE]) {
        this = cast(&mut g.ast, this, DType::DATE)?;
    }

    let add = |ast: &mut Ast, this: NodeId, amount: NodeId, unit: &str| -> Res {
        let unit = ast.var(Name::Str(unit))?;
        let parts = [
            ("this", this.into()),
            ("expression", amount.into()),
            ("unit", unit.into()),
        ];
        Ok(ast.create(Kind::DateAdd, parts))
    };
    let amount = required(g, id, "expression")?;
    let added = add(&mut g.ast, this, amount, "MONTH")?;
    if !g.flag(id, "preserve_end_of_month") {
        return g.sql(added);
    }

    // Shift the original value by whole days to preserve its time of day.
    let copy = g.ast.copy(added);
    let last = node(&mut g.ast, Kind::LastDay, copy);
    let date = cast(&mut g.ast, this, DType::DATE)?;
    let day = g.ast.var(Name::Str("DAY"))?;
    let parts = [
        ("this", last.into()),
        ("expression", date.into()),
        ("unit", day.into()),
    ];
    let shift = g.ast.create(Kind::DateDiff, parts);
    let copy = g.ast.copy(this);
    let to_eom = add(&mut g.ast, copy, shift, "DAY")?;
    let copy = g.ast.copy(this);
    let day_of = node(&mut g.ast, Kind::Day, copy);
    let copy = g.ast.copy(this);
    let last = node(&mut g.ast, Kind::LastDay, copy);
    let last = node(&mut g.ast, Kind::Day, last);
    let is_eom = g.ast.binop(day_of, Kind::EQ, &Convert::Node(last), false);

    let case = g.ast.case(None, true);
    let case = g.ast.when(case, is_eom, to_eom, true);
    let case = g.ast.else_(case, added, true);
    g.sql(case)
}

// py: generators/presto.py::PrestoGenerator.jsonformat_sql
fn jsonformat_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(g, id, "this")?;
    if !(g.flag(id, "is_json") || inferred_type(&mut g.ast, this, &g.dialect)? == DType::JSON) {
        let json = cast(&mut g.ast, this, DType::JSON)?;
        g.ast.replace(this, json);
    }
    g.function_fallback_sql(id)
}

/// `this.unnest()`: what the parentheses hold.
fn unparen(ast: &Ast, mut id: NodeId) -> NodeId {
    while ast.is(id, Kind::Paren) {
        match ast.child(id, "this") {
            Some(this) => id = this,
            None => break,
        }
    }
    id
}

// py: generators/presto.py::PrestoGenerator._hash_sql
fn hash_sql(g: &mut Generator, id: NodeId, name: &str, hex_output: bool) -> Sql {
    let mut this = required(g, id, "this")?;
    let source = match g.ast.type_of(this) {
        Some(_) => this,
        None => unparen(&g.ast, this),
    };
    if g.ast.is_string(source) {
        let utf8 = g.ast.string("utf-8");
        let parts = [("this", this.into()), ("charset", utf8.into())];
        this = g.ast.create(Kind::Encode, parts);
    } else {
        let untyped = g.ast.type_of(source).is_none() || g.ast.is_type(source, &[DType::UNKNOWN]);
        if g.ast.is_type(source, TEXT_TYPES) || (hex_output && untyped) {
            if g.ast.is_type(source, &[DType::CHAR, DType::NCHAR]) {
                this = cast(&mut g.ast, this, DType::VARCHAR)?;
            }
            // CAST accepts both VARCHAR and VARBINARY. Even an inferred VARCHAR can be binary
            // at runtime, e.g. CONCAT or SUBSTR on VARBINARY.
            this = cast(&mut g.ast, this, DType::VARBINARY)?;
        }
    }
    let mut args = vec![Value::from(this)];
    args.extend_from_slice(g.ast.expressions(id));
    let digest = g.func(name, &args)?;
    if !hex_output {
        return Ok(digest);
    }
    let hex = g.func("TO_HEX", &[digest.into()])?;
    g.func("LOWER", &[hex.into()])
}

// py: generators/presto.py::PrestoGenerator.sha2_sql
// py: generators/presto.py::PrestoGenerator.sha2digest_sql
fn sha2_sql(g: &mut Generator, id: NodeId) -> Sql {
    let length = match g.ast.text(id, "length") {
        "" => "256".to_owned(),
        length => length.to_owned(),
    };
    if length != "256" && length != "512" {
        g.unsupported(&format!("SHA{length} is not supported in Presto"))?;
    }
    let hex_output = g.ast.is(id, Kind::SHA2);
    hash_sql(g, id, &format!("SHA{length}"), hex_output)
}

// py: generators/presto.py::PrestoGenerator.timetostr_sql
fn timetostr_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = value(g, id, "this");
    if g.flag(id, "joda") {
        let presto = Dialect::get_or_raise("presto")?;
        let mapping = presto.inverse_joda_time_mapping.unwrap_or_default();
        let format = mapped_time(g, id, mapping)?;
        return g.func("FORMAT_DATETIME", &[this, format.into()]);
    }
    let format = helpers::generator_format_time(g, id)?;
    g.func("DATE_FORMAT", &[this, format.into()])
}

/// `self.format_time(expression, inverse_time_mapping)`.
fn mapped_time(g: &mut Generator, id: NodeId, mapping: &[(&str, &str)]) -> Res<Option<String>> {
    let format = g.sql_key(id, "format")?;
    let mapping = mapping
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    Ok(format_time(&format, &mapping, None))
}

// py: generators/presto.py::PrestoGenerator.strtounix_sql
fn strtounix_sql(g: &mut Generator, id: NodeId) -> Sql {
    // TO_UNIXTIME requires a TIMESTAMP: DATE_PARSE can fail on a timezone, so it is wrapped in
    // TRY with PARSE_DATETIME, which uses Hive's time mapping, as fallback
    let this = required(g, id, "this")?;
    let value_as_text = cast(&mut g.ast, this, DType::TEXT)?;
    let value_as_timestamp = match g.ast.is_string(this) {
        true => cast(&mut g.ast, this, DType::TIMESTAMP)?,
        false => this,
    };
    let format = helpers::generator_format_time(g, id)?;
    let without_tz = g.func("DATE_PARSE", &[value_as_text.into(), format.into()])?;
    let format = helpers::generator_format_time(g, id)?;
    let formatted = g.func("DATE_FORMAT", &[value_as_timestamp.into(), format.into()])?;
    let hive = Dialect::get_or_raise("hive")?;
    let format = mapped_time(g, id, hive.inverse_time_mapping)?;
    let with_tz = g.func("PARSE_DATETIME", &[formatted.into(), format.into()])?;
    let tried = g.func("TRY", &[without_tz.into()])?;
    let coalesced = g.func("COALESCE", &[tried.into(), with_tz.into()])?;
    g.func("TO_UNIXTIME", &[coalesced.into()])
}

// py: generators/presto.py::PrestoGenerator.struct_sql
fn struct_sql(g: &mut Generator, id: NodeId) -> Sql {
    let (mut values, mut schema, mut unknown_type) = (Vec::new(), Vec::new(), false);
    let items = helpers::nodes(&g.ast, id, "expressions");
    for &e in &items {
        if !g.ast.is(e, Kind::PropertyEQ) {
            values.push(g.sql(e)?);
            continue;
        }
        // The value is missing under `error_level` IGNORE, and its type then unknown
        let item = g.ast.child(e, "expression");
        let found = g.ast.type_of(e).or_else(|| g.ast.type_of(item?));
        let data_type = match (found, item) {
            (Some(data_type), _) => data_type,
            (None, Some(item)) => {
                let dtype = inferred_type(&mut g.ast, item, &g.dialect)?;
                // the annotated node keeps nested fields, which the bare `DType` loses
                let annotated = g.ast.type_of(item);
                annotated.unwrap_or_else(|| g.ast.data_type(dtype))
            }
            (None, None) => {
                unknown_type = true;
                values.push(String::new());
                continue;
            }
        };
        if g.ast.is_type(data_type, &[DType::UNKNOWN]) {
            unknown_type = true;
        } else {
            let data_type = g.ast.copy(data_type);
            let name = g.sql_key(e, "this")?;
            schema.push(format!("{name} {}", g.sql(data_type)?));
        }
        values.push(g.sql_key(e, "expression")?);
    }

    if items.is_empty() || schema.len() != items.len() {
        if unknown_type {
            g.unsupported("Cannot convert untyped key-value definitions (try annotate_types).")?;
        }
        let values: Vec<Value> = values.into_iter().map(Value::Str).collect();
        return g.func("ROW", &values);
    }
    Ok(format!(
        "CAST(ROW({}) AS ROW({}))",
        values.join(", "),
        schema.join(", ")
    ))
}

// py: generators/presto.py::PrestoGenerator.interval_sql
fn interval_sql(g: &mut Generator, id: NodeId) -> Sql {
    let week = g.ast.text(id, "unit").to_uppercase().starts_with("WEEK");
    if let Some(this) = g.ast.child(id, "this")
        && week
    {
        if !g.ast.is_string(this) {
            return Ok(format!("({} * INTERVAL '7' DAY)", g.sql(this)?));
        }
        let name = g.ast.name(this);
        if is_float(name) {
            return Ok(format!("({name} * INTERVAL '7' DAY)"));
        }
    }
    g.interval_sql(id)
}

// py: generators/presto.py::PrestoGenerator.show_sql
fn show_sql(g: &mut Generator, id: NodeId) -> Sql {
    let clause = |g: &mut Generator, key: &str, keyword: &str| -> Sql {
        let sql = g.sql_key(id, key)?;
        Ok(match sql.is_empty() {
            true => sql,
            false => format!(" {keyword} {sql}"),
        })
    };
    let target = clause(g, "target", "FOR")?;
    let from = clause(g, "from_", "FROM")?;
    let like = clause(g, "like", "LIKE")?;
    Ok(format!("SHOW {}{target}{from}{like}", g.ast.name(id)))
}

// py: generators/presto.py::PrestoGenerator.transaction_sql
fn transaction_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut modes = Vec::new();
    for mode in g.ast.get(id, "modes").items().to_vec() {
        modes.push(g.sql_value(&mode)?);
    }
    Ok(match modes.is_empty() {
        true => "START TRANSACTION".to_owned(),
        false => format!("START TRANSACTION {}", modes.join(", ")),
    })
}

// py: generators/presto.py::PrestoGenerator.offset_limit_modifiers
fn offset_limit_modifiers(
    g: &mut Generator,
    id: NodeId,
    _fetch: bool,
    limit: Option<NodeId>,
) -> Res<[String; 2]> {
    let offset = g.sql_key(id, "offset")?;
    let limit = match limit {
        Some(limit) => g.sql(limit)?,
        None => String::new(),
    };
    Ok([offset, limit])
}

// py: generators/presto.py::PrestoGenerator.create_sql
fn create_sql(g: &mut Generator, id: NodeId) -> Sql {
    // Presto doesn't support `CREATE VIEW x (cola)`, so the columns are removed
    if g.ast.text(id, "kind") == "VIEW"
        && let Some(schema) = g.ast.child(id, "this")
        && !g.ast.expressions(schema).is_empty()
    {
        g.ast.set(schema, "expressions", Value::None);
    }
    g.create_sql(id)
}

// py: generators/presto.py::PrestoGenerator.delete_sql
fn delete_sql(g: &mut Generator, id: NodeId) -> Sql {
    // Presto only supports DELETE FROM for a single table without an alias
    let tables = helpers::nodes(&g.ast, id, "tables");
    if tables.len() > 1 {
        return g.delete_sql(id);
    }
    let table = tables.first().copied().or_else(|| g.ast.child(id, "this"));
    g.ast.set(id, "this", table);
    g.ast.set(id, "tables", Value::None);

    let mut expression = id;
    if let Some(table) = table
        && g.ast.is(table, Kind::Table)
        && let Some(alias) = g.ast.child(table, "alias")
    {
        g.ast.pop(alias);
        let copy = g.ast.copy(id);
        expression = transforms::unqualify_columns(&mut g.ast, copy)?;
    }
    g.delete_sql(expression)
}

// py: generators/presto.py::PrestoGenerator.jsonextract_sql
pub(super) fn jsonextract_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "variant_extract")
        && !g
            .dialect
            .setting_is_true("variant_extract_is_json_extract", true)
    {
        return variant_row_access(g, id);
    }
    let mut args = vec![value(g, id, "this"), value(g, id, "expression")];
    args.extend_from_slice(g.ast.expressions(id));
    g.func("JSON_EXTRACT", &args)
}

/// `JSON_EXTRACT(col, '$.x.y')` as the ROW access `col.x.y`.
// py: generators/presto.py::PrestoGenerator.jsonextract_sql
fn variant_row_access(g: &mut Generator, id: NodeId) -> Sql {
    let mut sql = g.sql_key(id, "this")?;
    let path = crate::dialects::helpers::required(&g.ast, id, "expression")?;
    let segments = g.ast.expressions(path).to_vec();
    for segment in segments.iter().skip(1).filter_map(Value::as_node) {
        if !g.ast.is(segment, Kind::JSONPathKey) {
            let segment = g.sql(segment)?;
            g.unsupported(&format!(
                "Cannot transpile JSONPath segment '{segment}' to ROW access"
            ))?;
            continue;
        }
        let key = g.ast.name(segment);
        sql = match crate::dialects::is_safe_identifier(key) {
            true => format!("{sql}.{key}"),
            false => format!("{sql}.\"{key}\""),
        };
    }
    Ok(sql)
}

// py: generators/presto.py::PrestoGenerator.execute_sql
fn execute_sql(g: &mut Generator, id: NodeId) -> Sql {
    g.warn_unsupported_arg(id, "return_status")?;
    let mut using = g.expressions(id, Expressions::flat("expressions"))?;
    if !using.is_empty() {
        using = format!(" USING {using}");
    }
    Ok(format!("EXECUTE {}{using}", g.sql_key(id, "this")?))
}
