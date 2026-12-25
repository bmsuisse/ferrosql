//! Port of `sqlglot/generators/bigquery.py`.

mod array_agg;
mod transforms;

use super::GeneratorPort;
use super::hive;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::GeneratorClass;
use crate::dialects::helpers::{self, TEXT_TYPES};
use crate::errors::SqlglotError;
use crate::expressions::{Name, PyScalar};
use crate::generator::{Generator, GeneratorHooks, Sql, SqlFn};
use crate::not_ported;

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &[
        "attimezone_sql",
        "bracket_sql",
        "cast_sql",
        "clusterproperty_sql",
        "column_parts",
        "concat_sql",
        "dateadd_sql",
        "datetrunc_sql",
        "eq_sql",
        "escape_sql",
        "in_unnest_op",
        "_native_dayofweek_sql",
        "mod_sql",
        "ordered_sql",
        "parsejson_sql",
        "table_parts",
        "trycast_sql",
        "version_sql",
        "weekstart_sql",
    ],
    hooks,
    method,
    transform: transforms::transform,
};

/// Types BigQuery writes as DATETIME and as TIMESTAMP.
const ZONELESS_TYPES: [DType; 3] = [DType::DATETIME, DType::TIMESTAMP, DType::TIMESTAMPNTZ];
const ZONED_TYPES: [DType; 2] = [DType::TIMESTAMPTZ, DType::TIMESTAMPLTZ];

/// DATE_DIFF parts that BigQuery only takes for DATE or DATETIME operands.
const DATE_DIFF_DATETIME_UNITS: [&str; 6] =
    ["WEEK", "ISOWEEK", "MONTH", "QUARTER", "YEAR", "ISOYEAR"];

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.expr.column_parts = column_parts;
    hooks.expr.cast_sql = cast_sql;
    hooks.expr.native_dayofweek_sql = native_dayofweek_sql;
    hooks.expr.in_unnest_op = |g, unnest| g.sql(unnest);
    hooks.query.table_parts = table_parts;
}

fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::ApproxQuantile => approxquantile_sql,
        Kind::AtTimeZone => attimezone_sql,
        Kind::Bracket => bracket_sql,
        Kind::Cast => |g, id| g.cast_sql(id, None),
        Kind::TryCast => |g, id| g.cast_sql(id, Some("SAFE_")),
        Kind::ClusterProperty => clusterproperty_sql,
        Kind::Concat => concat_sql,
        Kind::Contains => contains_sql,
        Kind::DateAdd | Kind::DateSub => dateadd_sql,
        Kind::DateDiff => datediff_sql,
        Kind::DateTrunc => datetrunc_sql,
        Kind::EQ => eq_sql,
        Kind::Escape => escape_sql,
        Kind::FromBase => frombase_sql,
        Kind::Mod => mod_sql,
        Kind::Ordered => ordered_sql,
        Kind::ParseJSON => parsejson_sql,
        Kind::StGeogFromGeoJson => stgeogfromgeojson_sql,
        Kind::TimeToStr => timetostr_sql,
        Kind::Version => version_sql,
        Kind::WeekStart => weekstart_sql,
        _ => return None,
    })
}

impl Generator {
    /// `_identifier_escaped_sequences`, to which BigQuery adds its string escapes.
    // py: generators/bigquery.py::BigQueryGenerator.__init__
    pub(crate) fn identifier_escapes(&self) -> Vec<(&'static str, &'static str)> {
        let mut escapes = self.dialect.identifier_escaped_sequences.to_vec();
        if self.class.lineage().contains(&GeneratorClass::BigQuery) {
            for &(from, to) in self.dialect.escaped_sequences {
                match escapes.iter_mut().find(|(known, _)| *known == from) {
                    Some(known) => known.1 = to,
                    None => escapes.push((from, to)),
                }
            }
        }
        escapes
    }
}

fn value(g: &Generator, id: NodeId, key: &str) -> Value {
    g.ast.get(id, key).clone()
}

fn required(g: &Generator, id: NodeId, key: &str) -> Result<NodeId, SqlglotError> {
    helpers::required(&g.ast, id, key)
}

/// The dtype of `expression.type`; `None` without one.
fn dtype(g: &Generator, id: NodeId) -> Option<DType> {
    let data_type = match g.ast.is(id, Kind::Cast) {
        true => g.ast.child(id, "to"),
        false => g.ast.type_of(id),
    };
    data_type.and_then(|data_type| g.ast.this(data_type).as_dtype())
}

/// BigQuery can't compare a DATETIME with a TIMESTAMP, while other engines read the zoneless
/// side in the session time zone, so a known DATETIME side is cast to TIMESTAMP.
// py: generators/bigquery.py::_cast_zoneless_operand
fn cast_zoneless_operand(g: &mut Generator, id: NodeId) -> Result<(), SqlglotError> {
    let (left, right) = (required(g, id, "this")?, required(g, id, "expression")?);
    let (Some(left_type), Some(right_type)) = (dtype(g, left), dtype(g, right)) else {
        return Ok(());
    };
    let side = if ZONELESS_TYPES.contains(&left_type) && ZONED_TYPES.contains(&right_type) {
        ("this", left)
    } else if ZONED_TYPES.contains(&left_type) && ZONELESS_TYPES.contains(&right_type) {
        ("expression", right)
    } else {
        return Ok(());
    };
    let cast = helpers::cast(&mut g.ast, side.1, DType::TIMESTAMPTZ)?;
    g.ast.set(id, side.0, cast);
    Ok(())
}

/// Whether BigQuery writes the node as a TIMESTAMP.
// py: generators/bigquery.py::_is_timestamp
fn is_timestamp(g: &Generator, mut node: NodeId) -> bool {
    const FIRST_ARG_TYPED: [Kind; 6] = [
        Kind::Paren,
        Kind::DateAdd,
        Kind::DateSub,
        Kind::TimestampTrunc,
        Kind::TimestampAdd,
        Kind::TimestampSub,
    ];
    const TIMESTAMP_TYPED: [Kind; 6] = [
        Kind::AtTimeZone,
        Kind::CurrentTimestamp,
        Kind::StrToTime,
        Kind::TimestampAdd,
        Kind::TimestampSub,
        Kind::UnixToTime,
    ];
    while g.ast.is_any(node, &FIRST_ARG_TYPED) {
        let Some(this) = g.ast.child(node, "this") else {
            break;
        };
        node = this;
    }
    // TIME_STR_TO_TIME is written as CAST(x AS DATETIME) without a zone, whatever its type
    if g.ast.is(node, Kind::TimeStrToTime) {
        return g.ast.get(node, "zone").truthy();
    }
    g.ast.is_any(node, &TIMESTAMP_TYPED) || g.ast.is_type(node, &[DType::TIMESTAMPTZ])
}

// py: generators/bigquery.py::_datetime_operand
fn datetime_operand(g: &mut Generator, node: NodeId) -> Result<NodeId, SqlglotError> {
    if g.ast
        .is_any(node, &[Kind::CurrentDatetime, Kind::TsOrDsToDatetime])
        || g.ast.is_type(node, &[DType::DATETIME])
        || (g.ast.is(node, Kind::TimeStrToTime) && !g.ast.get(node, "zone").truthy())
    {
        return Ok(node);
    }
    g.cast_node(node, DType::DATETIME, true)
}

/// A bare WEEK unit starts on Monday, but BigQuery's bare WEEK starts on Sunday.
// py: generators/bigquery.py::_week_start_unit
fn week_start_unit(g: &mut Generator, unit: NodeId) -> Result<NodeId, SqlglotError> {
    if g.ast.is_any(unit, &[Kind::Var, Kind::Literal])
        && g.ast.name(unit).eq_ignore_ascii_case("WEEK")
    {
        let monday = g.ast.var(Name::Str("MONDAY"))?;
        return Ok(g.ast.create(Kind::WeekStart, [("this", monday.into())]));
    }
    Ok(unit)
}

// py: generators/bigquery.py::BigQueryGenerator.frombase_sql
fn frombase_sql(g: &mut Generator, id: NodeId) -> Sql {
    let base = required(g, id, "expression")?;
    if g.ast.name(base) != "16" {
        g.unsupported("FROM_BASE is only supported for base 16")?;
        return g.function_fallback_sql(id);
    }
    let this = value(g, id, "this");
    let pattern = g.ast.string("^([+-]?)");
    let replacement = g.ast.string("\\10x");
    let prefixed = g.ast.create(
        Kind::RegexpReplace,
        [
            ("this", this),
            ("expression", pattern.into()),
            ("replacement", replacement.into()),
        ],
    );
    let cast = helpers::cast(&mut g.ast, prefixed, DType::BIGINT)?;
    g.sql(cast)
}

/// The numerator and denominator of a literal quantile of at most five decimal places.
// py: generators/bigquery.py::BigQueryGenerator.approxquantile_sql
fn fraction(text: &str) -> Option<(u64, u64)> {
    let (mantissa, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
    let (int, decimals) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut numerator: u128 = format!("{int}{decimals}").parse().ok()?;
    let mut places = i64::try_from(decimals.len()).ok()? - exponent.parse::<i64>().ok()?;
    if numerator == 0 {
        return Some((0, 1));
    }
    while places > 0 && numerator.is_multiple_of(10) {
        numerator /= 10;
        places -= 1;
    }
    if places > 5 {
        return None;
    }
    let scale = 10_u128.checked_pow(u32::try_from(-places.min(0)).ok()?)?;
    numerator = numerator.checked_mul(scale)?;
    let denominator = 10_u128.pow(u32::try_from(places.max(0)).ok()?);
    if numerator > denominator {
        return None;
    }
    let (mut a, mut b) = (numerator, denominator);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    Some((
        u64::try_from(numerator / a).ok()?,
        u64::try_from(denominator / a).ok()?,
    ))
}

// py: generators/bigquery.py::BigQueryGenerator.approxquantile_sql
fn approxquantile_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut node = id;
    while let Some(parent) = g.ast[node].parent {
        if g.ast
            .is_any(parent, &[Kind::Window, Kind::AggFunc, Kind::Select])
        {
            break;
        }
        node = parent;
    }
    let in_window = g.ast[node]
        .parent
        .is_some_and(|parent| g.ast.is(parent, Kind::Window));
    if in_window && g.ast[node].arg_key == Some("this") {
        g.unsupported("APPROX_QUANTILES does not support window functions")?;
        return g.function_fallback_sql(id);
    }

    // The k/n quantile is APPROX_QUANTILES(x, n)[k], e.g. 0.95 -> n = 20, k = 19
    let quantile = required(g, id, "quantile")?;
    let found = match g.ast.is_number(quantile) {
        true => fraction(&hive::py_text(&g.ast, quantile)?),
        false => None,
    };
    let weighted = match g.ast.child(id, "weight") {
        Some(weight) => {
            !g.ast.is_number(weight)
                || !matches!(g.ast.to_py(weight)?,
                    PyScalar::Int(text) | PyScalar::Decimal(text) if fraction(&text) == Some((1, 1)))
        }
        None => false,
    };
    let Some((numerator, denominator)) = found.filter(|_| !weighted) else {
        g.unsupported("APPROX_QUANTILE needs a literal quantile and no weight")?;
        return g.function_fallback_sql(id);
    };
    let this = value(g, id, "this");
    let count = g.ast.number(&denominator.to_string());
    let quantiles = g.ast.create(
        Kind::ApproxQuantiles,
        [("this", this), ("expression", count.into())],
    );
    let index = g.ast.number(&numerator.to_string());
    let bracket = g.ast.create(
        Kind::Bracket,
        [
            ("this", quantiles.into()),
            ("expressions", vec![index].into()),
        ],
    );
    g.sql(bracket)
}

// py: generators/bigquery.py::BigQueryGenerator._native_dayofweek_sql
fn native_dayofweek_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = value(g, id, "this");
    let part = g.ast.var(Name::Str("DAYOFWEEK"))?;
    let extract = g
        .ast
        .create(Kind::Extract, [("this", part.into()), ("expression", this)]);
    g.sql(extract)
}

// py: generators/bigquery.py::BigQueryGenerator.weekstart_sql
fn weekstart_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(g, id, "this")?;
    if g.ast.name(this).eq_ignore_ascii_case("SUNDAY") {
        // WEEK(SUNDAY) == WEEK
        return Ok("WEEK".to_owned());
    }
    g.func("WEEK", &[this.into()])
}

// py: generators/bigquery.py::BigQueryGenerator.dateadd_sql
// py: generators/bigquery.py::BigQueryGenerator.datesub_sql
fn dateadd_sql(g: &mut Generator, id: NodeId) -> Sql {
    let kind = match g.ast.is(id, Kind::DateSub) {
        true => "SUB",
        false => "ADD",
    };
    let calendar = ["WEEK", "MONTH", "QUARTER", "YEAR"].contains(&g.ast.text(id, "unit"));
    // a missing operand is only looked at for calendar units, where sqlglot crashes on it
    if calendar
        && let Some(this) = g.ast.child(id, "this")
        && is_timestamp(g, this)
    {
        // TIMESTAMP arithmetic only takes units up to DAY, so use the UTC DATETIME instead
        let datetime = g
            .ast
            .create(Kind::TsOrDsToDatetime, [("this", this.into())]);
        let shifted = match kind {
            "SUB" => Kind::DatetimeSub,
            _ => Kind::DatetimeAdd,
        };
        let expression = value(g, id, "expression");
        let unit = value(g, id, "unit");
        let shifted = g.ast.create(
            shifted,
            [
                ("this", datetime.into()),
                ("expression", expression),
                ("unit", unit),
            ],
        );
        return g.func("TIMESTAMP", &[shifted.into()]);
    }
    helpers::date_add_interval_sql(g, id, "DATE", kind)
}

fn date_diff_call(g: &mut Generator, id: NodeId, this: NodeId, expression: NodeId) -> Sql {
    let unit = helpers::unit_to_var(&mut g.ast, id, "DAY");
    g.func(
        "DATE_DIFF",
        &[this.into(), expression.into(), unit.into()],
    )
}

// py: generators/bigquery.py::BigQueryGenerator.datediff_sql
fn datediff_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(g, id, "this")?;
    let expression = required(g, id, "expression")?;
    let unit = g.ast.text(id, "unit").to_owned();
    let week_start = g
        .ast
        .unit(id)
        .is_some_and(|node| g.ast.is(node, Kind::WeekStart));
    if !week_start && !DATE_DIFF_DATETIME_UNITS.contains(&unit.as_str()) {
        return date_diff_call(g, id, this, expression);
    }

    let zoned = [this, expression]
        .iter()
        .any(|&node| g.ast.is_type(g.ast.unnest(node), &ZONED_TYPES));
    if zoned {
        g.unsupported("DATE_DIFF reads TIMESTAMP WITH TIME ZONE values in UTC")?;
    }
    if unit == "WEEK" && !g.ast.get(id, "date_part_boundary").truthy() {
        g.unsupported("DATE_DIFF counts the Sundays crossed, not whole weeks")?;
    }
    if !zoned && !(is_timestamp(g, this) || is_timestamp(g, expression)) {
        return date_diff_call(g, id, this, expression);
    }

    // These units only take DATE or DATETIME operands; a TIMESTAMP is read in UTC
    let this = datetime_operand(g, this)?;
    let expression = datetime_operand(g, expression)?;
    date_diff_call(g, id, this, expression)
}

// py: generators/bigquery.py::BigQueryGenerator.datetrunc_sql
fn datetrunc_sql(g: &mut Generator, id: NodeId) -> Sql {
    g.warn_unsupported_arg(id, "century_from_zero")?;
    let unit = g
        .ast
        .unit(id)
        .ok_or_else(|| not_ported("DATE_TRUNC without a unit"))?;
    let unit = week_start_unit(g, unit)?;
    let is_string = g.ast.is_string(unit);
    let name = g.ast.name(unit).to_owned();
    if is_string && ["WEEK_OF_MONTH", "WEEK_OF_YEAR"].contains(&name.to_uppercase().as_str()) {
        g.unsupported(&format!("Unexpected interval unit: {name}"))?;
    }
    let unit_sql = match is_string {
        true => name,
        false => g.sql(unit)?,
    };
    let args = [value(g, id, "this"), unit_sql.into(), value(g, id, "zone")];
    g.func("DATE_TRUNC", &args)
}

// py: generators/bigquery.py::BigQueryGenerator.mod_sql
fn mod_sql(g: &mut Generator, id: NodeId) -> Sql {
    g.nullif_zero_divisor(id);
    let mut args = [required(g, id, "this")?, required(g, id, "expression")?];
    for arg in &mut args {
        if g.ast.is(*arg, Kind::Paren) {
            *arg = g.ast.unnest(*arg);
        }
    }
    g.func("MOD", &args.map(Value::from))
}

/// `".".join(p.name for p in parts)` as one quoted identifier.
fn quoted_path(g: &mut Generator, parts: &[NodeId]) -> Sql {
    let names: Vec<&str> = parts.iter().map(|&part| g.ast.name(part)).collect();
    let path = names.join(".");
    let identifier = g.ast.identifier(&path, Some(true));
    g.sql(identifier)
}

// py: generators/bigquery.py::BigQueryGenerator.column_parts
fn column_parts(g: &mut Generator, id: NodeId) -> Sql {
    // `dataset.table`.name has to keep its quoted table path, or the reference breaks
    if g.ast[id].meta.get("quoted_column").truthy() {
        let parts = g.ast.parts(id)?;
        let table = parts.get(..parts.len().saturating_sub(1)).unwrap_or_default();
        let table = quoted_path(g, table)?;
        return Ok(format!("{table}.{}", g.sql_key(id, "this")?));
    }
    g.column_parts_base(id)
}

// py: generators/bigquery.py::BigQueryGenerator.table_parts
fn table_parts(g: &mut Generator, id: NodeId) -> Sql {
    // `x.y` may not resolve to the same source as `x`.`y`, so keep the quoting
    if g.ast[id].meta.get("quoted_table").truthy() {
        let parts = g.ast.parts(id)?;
        return quoted_path(g, &parts);
    }
    g.table_parts_base(id)
}

// py: generators/bigquery.py::BigQueryGenerator.timetostr_sql
fn timetostr_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(g, id, "this")?;
    let (name, wrapped) = match g.ast[this].kind {
        Kind::TsOrDsToDatetime => ("FORMAT_DATETIME", true),
        Kind::TsOrDsToTimestamp => ("FORMAT_TIMESTAMP", true),
        Kind::TsOrDsToTime => ("FORMAT_TIME", true),
        Kind::TsOrDsToDate => ("FORMAT_DATE", true),
        _ => ("FORMAT_DATE", false),
    };
    let time = match wrapped {
        true => value(g, this, "this"),
        false => value(g, id, "this"),
    };
    let format = helpers::generator_format_time(g, id)?;
    let zone = value(g, id, "zone");
    g.func(name, &[format.into(), time, zone])
}

// py: generators/bigquery.py::BigQueryGenerator.eq_sql
fn eq_sql(g: &mut Generator, id: NodeId) -> Sql {
    // Operands of = cannot be NULL in BigQuery
    let null = ["this", "expression"].iter().any(|key| {
        g.ast
            .child(id, key)
            .is_some_and(|side| g.ast.is(side, Kind::Null))
    });
    let updated = g.ast[id]
        .parent
        .is_some_and(|parent| g.ast.is(parent, Kind::Update));
    if null && !updated {
        return Ok("NULL".to_owned());
    }
    cast_zoneless_operand(g, id)?;
    g.binary(id, "=")
}

/// `re.fullmatch(f"(?:[^{e}]|{e}[%_{e}])*", pattern)`.
fn is_escaped(pattern: &str, escape: char) -> bool {
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c == escape
            && !chars
                .next()
                .is_some_and(|next| next == '%' || next == '_' || next == escape)
        {
            return false;
        }
    }
    true
}

/// Escaped `%`, `_` and backslash, and unescaped backslash, get a backslash.
fn backslash_escapes(pattern: &str, escape: char) -> String {
    let mut chars = pattern.chars().peekable();
    let mut result = String::new();
    while let Some(c) = chars.next() {
        let escaped = (c == escape)
            .then(|| chars.next_if(|&next| next == '%' || next == '_' || next == escape))
            .flatten();
        let next = escaped.unwrap_or(c);
        if (escaped.is_some() || c == '\\') && matches!(next, '%' | '_' | '\\') {
            result.push('\\');
        }
        result.push(next);
    }
    result
}

/// BigQuery's LIKE has no ESCAPE clause and always escapes with a backslash, so a literal
/// pattern is rewritten to backslash escapes.
// py: generators/bigquery.py::BigQueryGenerator.escape_sql
fn escape_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(g, id, "this")?;
    let expression = required(g, id, "expression")?;
    let like = g.ast.copy(this);
    let escape = g.ast.name(expression).to_owned();
    let mut pattern = g.ast.child(like, "expression");
    // UPPER/LOWER can't change a caseless escape character, e.g. ^
    if let Some(wrapper) = pattern
        && g.ast.is_any(wrapper, &[Kind::Upper, Kind::Lower])
        && escape.to_uppercase() == escape.to_lowercase()
    {
        pattern = g.ast.child(wrapper, "this");
    }
    let mut chars = escape.chars();
    let single = chars.next().filter(|_| chars.next().is_none());
    let rewritable = g.ast.is(like, Kind::Like)
        && g.ast.is_string(expression);
    let pattern = pattern.filter(|&pattern| rewritable && g.ast.is_string(pattern));
    let Some((escape, pattern)) = single
        .zip(pattern)
        .filter(|&(escape, pattern)| is_escaped(g.ast.name(pattern), escape))
    else {
        return g.escape_sql(id);
    };
    let text = backslash_escapes(g.ast.name(pattern), escape);
    g.ast.set(pattern, "this", text);
    g.sql(like)
}

// py: generators/bigquery.py::BigQueryGenerator.attimezone_sql
fn attimezone_sql(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(sql) = helpers::session_at_time_zone_sql(g, id)? {
        return Ok(sql);
    }
    // CAST(.. AS STRING FORMAT <fmt> AT TIME ZONE <tz>) keeps the clause
    let formats_text = g.ast[id].parent.is_some_and(|parent| {
        g.ast.is(parent, Kind::Cast)
            && g.ast
                .child(parent, "to")
                .is_some_and(|to| g.ast.is_type(to, &[DType::TEXT]))
    });
    if formats_text {
        return g.attimezone_sql(id);
    }
    let datetime = datetime_at_zone_sql(g, id)?;
    g.func("TIMESTAMP", &[datetime.into()])
}

// py: generators/bigquery.py::BigQueryGenerator._datetime_at_zone_sql
fn datetime_at_zone_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = g.ast.child(id, "this");
    if g.ast.get(id, "session_zone").truthy()
        && !this.is_some_and(|this| g.ast.is(this, Kind::Timestamp))
    {
        // Assumes the source session time zone is UTC
        let operand = super::operand(this)?;
        this = Some(helpers::cast(&mut g.ast, operand, DType::TIMESTAMPTZ)?);
    }
    let this = this.map_or(Value::None, Value::Node);
    let zone = value(g, id, "zone");
    g.func("DATETIME", &[this, zone])
}

// py: generators/bigquery.py::BigQueryGenerator.concat_sql
fn concat_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.is_type(id, &[DType::ARRAY]) && !g.ast.get(id, "coalesce").truthy() {
        let args: Vec<Value> = g.nodes(id, "expressions").into_iter().map(Value::from).collect();
        return g.func("ARRAY_CONCAT", &args);
    }
    g.concat_sql(id)
}

// py: expressions/builders.py::unwrap_text_casts
fn unwrap_text_casts(g: &Generator, id: NodeId) -> NodeId {
    let mut node = g.ast.unnest(id);
    while g.ast.is(node, Kind::Cast)
        && g.ast.is_type(node, TEXT_TYPES)
        && let Some(this) = g.ast.child(node, "this")
    {
        node = g.ast.unnest(this);
    }
    node
}

// py: generators/bigquery.py::BigQueryGenerator.bracket_sql
fn bracket_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.ast.child(id, "this");
    let items = g.nodes(id, "expressions");
    if let (&[only], Some(this)) = (items.as_slice(), this)
        && g.ast.is_type(this, &[DType::STRUCT])
    {
        let key = unwrap_text_casts(g, only);
        if g.ast.is_string(key) {
            // No bracket syntax with string values for structs
            let name = g.ast.name(key).to_owned();
            let field = g.ast.to_identifier(Name::Str(&name), None, true)?;
            return Ok(format!("{}.{}", g.sql(this)?, g.sql(field)?));
        }
    }

    let safe = g.ast.get(id, "safe").clone();
    let mut offset = value(g, id, "offset");
    if offset.is_none() && !safe.is_none() {
        offset = g.ast.index_offset(id).clone();
    }
    let items = match offset.is_none() {
        true => g.bracket_offset_expressions(id, None)?,
        false => items,
    };
    let mut sqls = Vec::with_capacity(items.len());
    for item in items {
        sqls.push(g.sql(item)?);
    }
    let mut inner = sqls.join(", ");
    match offset {
        Value::None => {}
        Value::Int(0) | Value::Bool(false) => inner = format!("OFFSET({inner})"),
        Value::Int(1) | Value::Bool(true) => inner = format!("ORDINAL({inner})"),
        // A float from the host compares equal to 0 and 1
        Value::Host(host) => match host.text.parse::<f64>() {
            Ok(0.0) => inner = format!("OFFSET({inner})"),
            Ok(1.0) => inner = format!("ORDINAL({inner})"),
            _ => g.unsupported(&format!("Unsupported array offset: {}", host.text))?,
        },
        Value::Int(other) => g.unsupported(&format!("Unsupported array offset: {other}"))?,
        Value::Str(other) | Value::BigInt(other) => {
            g.unsupported(&format!("Unsupported array offset: {other}"))?
        }
        Value::Node(other) => {
            let other = g.sql(other)?;
            g.unsupported(&format!("Unsupported array offset: {other}"))?;
        }
        Value::DType(_) | Value::List(_) => g.unsupported("Unsupported array offset")?,
    }
    if safe.truthy() {
        inner = format!("SAFE_{inner}");
    }
    Ok(format!("{}[{inner}]", g.sql_key(id, "this")?))
}

// py: generators/bigquery.py::BigQueryGenerator.version_sql
fn version_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.name(id) == "TIMESTAMP" {
        g.ast.set(id, "this", "SYSTEM_TIME");
    }
    g.version_sql(id)
}

// py: generators/bigquery.py::BigQueryGenerator.contains_sql
fn contains_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut sides = [required(g, id, "this")?, required(g, id, "expression")?];
    if sides.iter().all(|&side| g.ast.is(side, Kind::Lower)) {
        sides = [required(g, sides[0], "this")?, required(g, sides[1], "this")?];
    }
    let scope = value(g, id, "json_scope");
    g.func(
        "CONTAINS_SUBSTR",
        &[sides[0].into(), sides[1].into(), scope],
    )
}

// py: generators/bigquery.py::BigQueryGenerator.parsejson_sql
fn parsejson_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.get(id, "is_literal").truthy() {
        return Ok(format!("JSON {}", g.sql_key(id, "this")?));
    }
    g.parsejson_sql(id)
}

// py: generators/bigquery.py::BigQueryGenerator.stgeogfromgeojson_sql
fn stgeogfromgeojson_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut make_valid = value(g, id, "make_valid");
    if !make_valid.is_none()
        && !make_valid
            .as_node()
            .is_some_and(|node| g.ast.is(node, Kind::Kwarg))
    {
        let name = g.ast.var(Name::Str("make_valid"))?;
        let pair = [("this", name.into()), ("expression", make_valid)];
        make_valid = g.ast.create(Kind::Kwarg, pair).into();
    }
    let name = g.ast[id].kind.info().sql_names.first().copied();
    let this = value(g, id, "this");
    g.func(name.unwrap_or_default(), &[this, make_valid])
}

// py: generators/bigquery.py::BigQueryGenerator.cast_sql
fn cast_sql(g: &mut Generator, id: NodeId, safe_prefix: Option<&str>) -> Sql {
    // Both arguments may be missing under `error_level` IGNORE; `to` is read only where Python does
    let this = g.ast.child(id, "this");

    // The wall clock of <ts> AT TIME ZONE <zone> is DATETIME(<ts>, <zone>)
    if let Some(this) = this.filter(|&n| g.ast.is(n, Kind::AtTimeZone))
        && g.ast
            .this(required(g, id, "to")?)
            .as_dtype()
            .is_some_and(|dtype| ZONELESS_TYPES.contains(&dtype))
        && !g.ast.get(id, "format").truthy()
        && safe_prefix.is_none()
        && helpers::is_wall_clock_at_time_zone(&g.ast, this)
    {
        return datetime_at_zone_sql(g, this);
    }

    // Typed array literals such as ARRAY<INT64>[1, 2, 3], but not ARRAY(SELECT ...)
    if let Some(this) = this.filter(|&n| g.ast.is(n, Kind::Array)) {
        let first = g.nodes(this, "expressions").first().copied();
        if !first.is_some_and(|item| g.ast.find(item, &[Kind::Query], true).is_some()) {
            let to = g.sql_key(id, "to")?;
            return Ok(format!("{to}{}", g.sql(this)?));
        }
    }
    g.cast_sql_base(id, safe_prefix)
}

/// BigQuery sorts NULLs first in ascending order and last in descending order.
// py: generators/bigquery.py::_nondefault_null_order
fn nondefault_null_order(g: &Generator, id: NodeId) -> bool {
    transforms::nondefault_null_order(&g.ast, id)
}

// py: generators/bigquery.py::BigQueryGenerator.ordered_sql
fn ordered_sql(g: &mut Generator, id: NodeId) -> Sql {
    let order = g.ast[id].parent;
    let window = order
        .filter(|&order| g.ast.is(order, Kind::Order))
        .and_then(|order| g.ast[order].parent)
        .filter(|&window| g.ast.is(window, Kind::Window));
    let Some(window) = window.filter(|_| nondefault_null_order(g, id)) else {
        return g.ordered_sql(id);
    };

    // A WINDOW definition can be used with different functions and frames.
    if g.ast
        .child(window, "this")
        .is_some_and(|this| g.ast.is(this, Kind::Identifier))
    {
        let copy = g.ast.copy(id);
        return g.ordered_sql(copy);
    }

    let spec = g.ast.child(window, "spec");
    let ranged = spec.is_none_or(|spec| g.ast.text(spec, "kind").to_uppercase() == "RANGE");
    if !transforms::is_value_window(&g.ast, window) || !ranged {
        return g.ordered_sql(id);
    }

    let key = required(g, id, "this")?;
    let partition = g.nodes(window, "partition_by");
    let mut needs_null_key = !partition.iter().any(|&part| g.ast.eq(key, part));
    if let Some(spec) = spec
        && ["start", "end"]
            .iter()
            .any(|bound| g.ast.child(spec, bound).is_some())
    {
        // An offset RANGE allows only one key. With finite bounds, NULL keys can only frame
        // other NULLs, so their position relative to non-NULLs is immaterial.
        let unbounded = ["start", "end"]
            .iter()
            .any(|bound| g.ast.text(spec, bound).to_uppercase() == "UNBOUNDED");
        if needs_null_key && unbounded {
            return g.ordered_sql(id);
        }
        needs_null_key = false;
    }

    let desc = g.ast.get(id, "desc").truthy();
    let copy = g.ast.copy(id);
    g.ast.set(copy, "nulls_first", !desc);
    let sql = g.ordered_sql(copy)?;
    if !needs_null_key {
        return Ok(sql);
    }

    let key = match g.ast.is_any(key, &[Kind::Not, Kind::Predicate]) {
        true => g.ast.paren(key, true),
        false => key,
    };
    let null = g.ast.create(Kind::Null, []);
    let is_null = g.ast.is_(key, &crate::expressions::Convert::Node(null));
    let direction = if desc { " DESC" } else { "" };
    Ok(format!("{}{direction}, {sql}", g.sql(is_null)?))
}

// py: generators/bigquery.py::BigQueryGenerator.clusterproperty_sql
fn clusterproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.get(id, "this").truthy() {
        let this = g.sql_key(id, "this")?;
        g.unsupported(&format!("Unsupported CLUSTER BY {this}"))?;
        return Ok(String::new());
    }
    g.op_expressions("CLUSTER BY", id, false)
}
