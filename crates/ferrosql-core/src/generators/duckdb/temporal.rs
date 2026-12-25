//! Date and time functions of `DuckDBGenerator`.

use crate::errors::SqlglotError;
use super::build::*;
use super::transform::{call, date_diff};
use super::*;
use crate::optimizer::annotate_types::inferred_type;
use crate::ast::Ast;

/// The `self.sql` of `exp.cast(self.func(name, *args), to)`.
fn cast_call(g: &mut Generator, name: &str, args: &[Value], to: DType) -> Sql {
    let call = g.func(name, args)?;
    let call = var(&mut g.ast, &call);
    let node = cast(&mut g.ast, call, to)?;
    g.sql(node)
}

fn format_value(g: &mut Generator, id: NodeId) -> Res<Value> {
    Ok(helpers::generator_format_time(g, id)?.map_or(Value::None, Value::from))
}

// py: generators/duckdb.py::DuckDBGenerator._strptime_default_year
fn strptime_default_year(g: &mut Generator, id: NodeId) -> Res<[Value; 2]> {
    let mut value = arg(&g.ast, id, "this");
    let mut format = format_value(g, id)?;
    if let Some(year) = g.ast.child(id, "default_year") {
        let prefix = format!("{} ", g.ast.name(year));
        let prefix = g.ast.string(&prefix);
        value = g
            .ast
            .create(Kind::DPipe, [("this", prefix.into()), ("expression", value)])
            .into();
        let year = g.ast.string("%Y ");
        let format_node: Value = match format.as_str() {
            Some(sql) => {
                let sql = sql.to_owned();
                g.ast.create(Kind::Var, [("this", sql.into())]).into()
            }
            None => Value::None,
        };
        let args = [("this", year.into()), ("expression", format_node)];
        format = g.ast.create(Kind::DPipe, args).into();
    }
    Ok([value, format])
}

// py: generators/duckdb.py::DuckDBGenerator.strtotime_sql
pub(super) fn str_to_time(g: &mut Generator, id: NodeId) -> Sql {
    let needs_tz = g
        .ast
        .child(id, "target_type")
        .and_then(|target| g.ast.this(target).as_dtype())
        .is_some_and(|t| matches!(t, DType::TIMESTAMPLTZ | DType::TIMESTAMPTZ));
    let args = strptime_default_year(g, id)?;
    if g.flag(id, "safe") {
        let to = if needs_tz {
            DType::TIMESTAMPTZ
        } else {
            DType::TIMESTAMP
        };
        return cast_call(g, "TRY_STRPTIME", &args, to);
    }
    match needs_tz {
        true => cast_call(g, "STRPTIME", &args, DType::TIMESTAMPTZ),
        false => g.func("STRPTIME", &args),
    }
}

// py: generators/duckdb.py::DuckDBGenerator.strtodate_sql
pub(super) fn str_to_date(g: &mut Generator, id: NodeId) -> Sql {
    // the cast parses the call, which a missing value leaves unparsable
    if g.flag(id, "default_year") && g.ast.get(id, "this").is_none() {
        return Err(SqlglotError::parse("SQL cannot be None".to_owned()));
    }
    let args = strptime_default_year(g, id)?;
    let name = match g.flag(id, "safe") {
        true => "TRY_STRPTIME",
        false => "STRPTIME",
    };
    cast_call(g, name, &args, DType::DATE)
}

// py: generators/duckdb.py::DuckDBGenerator.parsedatetime_sql
pub(super) fn parse_datetime(g: &mut Generator, id: NodeId) -> Sql {
    let args = strptime_default_year(g, id)?;
    g.func("STRPTIME", &args)
}

// py: generators/duckdb.py::DuckDBGenerator.parsetime_sql
pub(super) fn parse_time(g: &mut Generator, id: NodeId) -> Sql {
    let format = format_value(g, id)?;
    let args = [arg(&g.ast, id, "this"), format];
    cast_call(g, "STRPTIME", &args, DType::TIME)
}

// py: generators/duckdb.py::DuckDBGenerator.tsordstotime_sql
pub(super) fn ts_or_ds_to_time(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let format = format_value(g, id)?;
    let safe = g.flag(id, "safe");
    let kind = if safe { Kind::TryCast } else { Kind::Cast };
    let formatted = format.truthy();
    if !formatted
        && (g.ast.is(this, Kind::TsOrDsToTime) || g.ast.is_type(this, &[DType::TIME]))
    {
        return g.sql(this);
    }
    let value = match formatted {
        true => {
            let name = if safe { "TRY_STRPTIME" } else { "STRPTIME" };
            let sql = g.func(name, &[this.into(), format])?;
            var(&mut g.ast, &sql)
        }
        false => this,
    };
    let to = g.ast.data_type(DType::TIME);
    let node = g.ast.create(kind, [("this", value.into()), ("to", to.into())]);
    g.sql(node)
}

fn current_timestamp_at(ast: &mut Ast, zone: NodeId) -> NodeId {
    let now = ast.create(Kind::CurrentTimestamp, []);
    ast.create(Kind::AtTimeZone, [("this", now.into()), ("zone", zone.into())])
}

// py: generators/duckdb.py::DuckDBGenerator.currentdate_sql
pub(super) fn current_date(g: &mut Generator, id: NodeId) -> Sql {
    let Some(zone) = g.ast.child(id, "this") else {
        return Ok("CURRENT_DATE".to_owned());
    };
    let shifted = current_timestamp_at(&mut g.ast, zone);
    let to = g.ast.data_type(DType::DATE);
    let node = g
        .ast
        .create(Kind::Cast, [("this", shifted.into()), ("to", to.into())]);
    g.sql(node)
}

// py: generators/duckdb.py::_normalize_timezone_offset
pub(super) fn normalize_timezone_offset(ast: &mut Ast, zone: NodeId) -> NodeId {
    if ast.is_string(zone) {
        let name = ast.name(zone);
        // `^(?:UTC)?([+-])` -> `GMT\1`
        let rest = name.strip_prefix("UTC").unwrap_or(name);
        if rest.starts_with(['+', '-']) {
            let name = format!("GMT{rest}");
            return ast.string(&name);
        }
        return zone;
    }
    let pattern = ast.string(r"^(?:UTC)?([+-])");
    let replacement = ast.string(r"GMT\1");
    let args = [
        ("this", zone.into()),
        ("expression", pattern.into()),
        ("replacement", replacement.into()),
        ("single_replace", true.into()),
    ];
    ast.create(Kind::RegexpReplace, args)
}

// py: generators/duckdb.py::DuckDBGenerator.currentdatetime_sql
pub(super) fn current_datetime(g: &mut Generator, id: NodeId) -> Sql {
    let zone = match g.ast.child(id, "this") {
        Some(zone) => zone,
        None => g.ast.string("UTC"),
    };
    let zone = normalize_timezone_offset(&mut g.ast, zone);
    let node = current_timestamp_at(&mut g.ast, zone);
    g.sql(node)
}

/// `sec + part.pop() / divisor`.
fn add_fraction(g: &mut Generator, sec: NodeId, part: NodeId, divisor: &str) -> NodeId {
    g.ast.pop(part);
    let divisor = g.ast.number(divisor);
    let fraction = op(&mut g.ast, part, Kind::Div, divisor);
    op(&mut g.ast, sec, Kind::Add, fraction)
}

// py: generators/duckdb.py::DuckDBGenerator.timestampfromparts_sql
pub(super) fn timestamp_from_parts(g: &mut Generator, id: NodeId) -> Sql {
    if let (Some(date), Some(time)) = (g.ast.child(id, "this"), g.ast.child(id, "expression")) {
        let node = node2(&mut g.ast, Kind::Add, date, time);
        return g.sql(node);
    }
    let Some(mut sec) = g.ast.child(id, "sec") else {
        return helpers::rename_func(g, id, "MAKE_TIMESTAMP");
    };
    let milli = g.ast.child(id, "milli");
    if let Some(milli) = milli {
        sec = add_fraction(g, sec, milli, "1000.0");
    }
    let nano = g.ast.child(id, "nano");
    if let Some(nano) = nano {
        sec = add_fraction(g, sec, nano, "1000000000.0");
    }
    if milli.is_some() || nano.is_some() {
        g.ast.set(id, "sec", sec);
    }
    if let Some(zone) = g.ast.child(id, "zone") {
        g.ast.pop(zone);
        let node = node1(&mut g.ast, Kind::AtTimeZone, id);
        g.ast.set(node, "zone", zone);
        return g.sql(node);
    }
    helpers::rename_func(g, id, "MAKE_TIMESTAMP")
}

// py: generators/duckdb.py::DuckDBGenerator.timestampltzfromparts_sql
pub(super) fn timestamp_ltz_from_parts(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["nano"])?;
    if let Some(nano) = g.ast.child(id, "nano") {
        g.ast.pop(nano);
    }
    let timestamp = helpers::rename_func(g, id, "MAKE_TIMESTAMP")?;
    Ok(format!("CAST({timestamp} AS TIMESTAMPTZ)"))
}

// py: generators/duckdb.py::DuckDBGenerator.timestamptzfromparts_sql
pub(super) fn timestamp_tz_from_parts(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["nano"])?;
    let zone = g.ast.child(id, "zone");
    for node in [zone, g.ast.child(id, "nano")].into_iter().flatten() {
        g.ast.pop(node);
    }
    let timestamp = helpers::rename_func(g, id, "MAKE_TIMESTAMP")?;
    match zone {
        Some(zone) => Ok(format!("{timestamp} AT TIME ZONE {}", g.sql(zone)?)),
        None => Ok(timestamp),
    }
}

// py: generators/duckdb.py::DuckDBGenerator.timefromparts_sql
pub(super) fn time_from_parts(g: &mut Generator, id: NodeId) -> Sql {
    let nano = g.ast.child(id, "nano");
    if g.flag(id, "overflow") {
        let hour = required(&mut g.ast, id, "hour")?;
        let minute = required(&mut g.ast, id, "min")?;
        let mut sec = required(&mut g.ast, id, "sec")?;
        let within = |ast: &Ast, id, max| int_of(ast, id).is_some_and(|v| (0..=max).contains(&v));
        if nano.is_none()
            && within(&g.ast, hour, 23)
            && within(&g.ast, minute, 59)
            && within(&g.ast, sec, 59)
        {
            return helpers::rename_func(g, id, "MAKE_TIME");
        }
        if let Some(nano) = nano {
            sec = add_fraction(g, sec, nano, "1000000000.0");
        }
        let hours = op_n(&mut g.ast, hour, Kind::Mul, 3600);
        let minutes = op_n(&mut g.ast, minute, Kind::Mul, 60);
        let total = op(&mut g.ast, hours, Kind::Add, minutes);
        let total = op(&mut g.ast, total, Kind::Add, sec);
        let start = g.ast.string("00:00:00");
        let to = g.ast.data_type(DType::TIME);
        let start = g
            .ast
            .create(Kind::Cast, [("this", start.into()), ("to", to.into())]);
        let unit = var(&mut g.ast, "SECOND");
        let args = [("this", total.into()), ("unit", unit.into())];
        let interval = g.ast.create(Kind::Interval, args);
        let node = node2(&mut g.ast, Kind::Add, start, interval);
        return g.sql(node);
    }
    if let Some(nano) = nano {
        let sec = required(&mut g.ast, id, "sec")?;
        let sec = add_fraction(g, sec, nano, "1000000000.0");
        g.ast.set(id, "sec", sec);
    }
    helpers::rename_func(g, id, "MAKE_TIME")
}

// py: generators/duckdb.py::DuckDBGenerator.timeslice_sql
pub(super) fn time_slice(g: &mut Generator, id: NodeId) -> Sql {
    let date = required(&mut g.ast, id, "this")?;
    let length = required(&mut g.ast, id, "expression")?;
    let mut unit = required(&mut g.ast, id, "unit")?;
    given(&g.ast, [date])?;
    unit = helpers::map_date_part(&mut g.ast, unit, &g.dialect);
    let end = g.ast.text(id, "kind").eq_ignore_ascii_case("END");
    let interval = g
        .ast
        .create(Kind::Interval, [("this", length.into()), ("unit", unit.into())]);
    let origin = match g.ast.child(id, "origin") {
        Some(origin) => origin,
        None => {
            let week = g.ast.name(unit).eq_ignore_ascii_case("WEEK");
            g.ast
                .string(if week { "1969-12-29" } else { "1970-01-01" })
        }
    };
    let origin = cast(&mut g.ast, origin, DType::DATE)?;
    let args = vec![interval, date, origin];
    let bucket = helpers::anonymous(&mut g.ast, "time_bucket", args.into());
    if !end {
        return g.sql(bucket);
    }
    let copy = g.ast.copy(interval);
    let mut sum = node2(&mut g.ast, Kind::Add, bucket, copy);
    if g.ast.is_type(date, &[DType::DATE]) {
        sum = cast(&mut g.ast, sum, DType::DATE)?;
    }
    g.sql(sum)
}

// py: generators/duckdb.py::_build_week_trunc_expression
pub(super) fn week_trunc(
    g: &mut Generator,
    date: NodeId,
    start_dow: i64,
    preserve_start_day: bool,
    cast_to_date: bool,
) -> Res {
    let shift = if start_dow == 7 { 1 } else { 1 - start_dow };
    let truncated = template(&mut g.ast, "DATE_TRUNC(WEEK, :date)", &[("date", date)])?;
    if shift == 0 {
        return Ok(truncated);
    }
    let day_interval = |ast: &mut Ast, days: i64| {
        let text = ast.string(&days.to_string());
        let unit = var(ast, "DAY");
        ast.create(Kind::Interval, [("this", text.into()), ("unit", unit.into())])
    };
    let interval = day_interval(&mut g.ast, shift);
    let shifted = node2(&mut g.ast, Kind::DateAdd, date, interval);
    g.ast.set(truncated, "this", shifted);
    if !preserve_start_day {
        return Ok(truncated);
    }
    let interval = day_interval(&mut g.ast, -shift);
    let back = node2(&mut g.ast, Kind::DateAdd, truncated, interval);
    match cast_to_date {
        true => cast(&mut g.ast, back, DType::DATE),
        false => Ok(back),
    }
}

// py: generators/duckdb.py::_week_trunc_start_dow
pub(super) fn week_start(g: &Generator, id: NodeId) -> Option<i64> {
    let unit = g.ast.child(id, "unit")?;
    // DuckDB's weeks are ISO 8601, so ISOWEEK maps to its plain WEEK unit
    if g.ast.is(unit, Kind::Literal) && g.ast.name(unit).eq_ignore_ascii_case("ISOWEEK") {
        return Some(1);
    }
    helpers::week_unit_to_dow(&g.ast, unit).filter(|&dow| dow != 0)
}

fn trunc_unit(g: &mut Generator, id: NodeId, week: Option<i64>) -> Res<Option<NodeId>> {
    match week {
        Some(_) => Ok(helpers::unit_to_str(&mut g.ast, id, "DAY")),
        None => helpers::weekstart_unit_to_str(g, id, "DAY", true),
    }
}

const TEMPORAL: &[DType] = helpers::TEMPORAL_TYPES;

/// The type of `node` if it is one of `types`.
fn type_in(g: &Generator, node: NodeId, types: &[DType]) -> Option<NodeId> {
    let found = g.ast.type_of(node)?;
    g.ast.is_type(node, types).then_some(found)
}

fn cast_to_type_of(g: &mut Generator, sql: String, to: NodeId) -> Sql {
    let value = var(&mut g.ast, &sql);
    let to = g.ast.copy(to);
    let node = g
        .ast
        .create(Kind::Cast, [("this", value.into()), ("to", to.into())]);
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.datetrunc_sql
pub(super) fn date_trunc(g: &mut Generator, id: NodeId) -> Sql {
    let date = required(&mut g.ast, id, "this")?;
    let week = week_start(g, id);
    let unit = trunc_unit(g, id, week)?;
    let result = match week {
        Some(start) => {
            let node = week_trunc(g, date, start, true, true)?;
            g.sql(node)?
        }
        None => g.func("DATE_TRUNC", &[unit.into(), date.into()])?,
    };
    if g.flag(id, "input_type_preserved")
        && let Some(to) = type_in(g, date, TEMPORAL)
    {
        return cast_to_type_of(g, result, to);
    }
    Ok(result)
}

// py: generators/duckdb.py::DuckDBGenerator.datetimetrunc_sql
pub(super) fn datetime_trunc(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let this = cast(&mut g.ast, this, DType::DATETIME)?;
    if let Some(start) = week_start(g, id) {
        let node = week_trunc(g, this, start, true, false)?;
        return g.sql(node);
    }
    let unit = helpers::unit_to_str(&mut g.ast, id, "DAY");
    g.func("DATE_TRUNC", &[unit.into(), this.into()])
}

// py: generators/duckdb.py::DuckDBGenerator.timestamptrunc_sql
pub(super) fn timestamp_trunc(g: &mut Generator, id: NodeId) -> Sql {
    let zone = g.ast.child(id, "zone");
    let mut timestamp = required(&mut g.ast, id, "this")?;
    let week = week_start(g, id);
    let unit = trunc_unit(g, id, week)?;
    let date_unit = week.is_some()
        || unit.is_some_and(|unit| {
            matches!(
                g.ast.name(unit).to_lowercase().as_str(),
                "day" | "week" | "month" | "quarter" | "year" | "year_month"
            )
        });
    let century = arg(&g.ast, id, "century_from_zero");
    let trunc = |g: &mut Generator, this: NodeId| -> Res {
        match week {
            Some(start) => week_trunc(g, this, start, true, false),
            None => Ok(g.ast.create(
                Kind::DateTrunc,
                [
                    ("unit", unit.into()),
                    ("this", this.into()),
                    ("century_from_zero", century.clone()),
                ],
            )),
        }
    };
    if date_unit && let Some(zone) = zone {
        let args = [("this", timestamp.into()), ("zone", zone.into())];
        timestamp = g.ast.create(Kind::AtTimeZone, args);
        let mut truncated = trunc(g, timestamp)?;
        if g.ast.is(truncated, Kind::DateAdd) {
            truncated = g.ast.paren(truncated, false);
        }
        let zone = g.ast.copy(zone);
        let args = [("this", truncated.into()), ("zone", zone.into())];
        let node = g.ast.create(Kind::AtTimeZone, args);
        return g.sql(node);
    }
    let node = trunc(g, timestamp)?;
    let result = g.sql(node)?;
    if g.flag(id, "input_type_preserved") {
        if let Some(to) = type_in(g, timestamp, &[DType::TIME, DType::TIMETZ]) {
            let day = g.ast.string("1970-01-01");
            let day = cast(&mut g.ast, day, DType::DATE)?;
            let moment = node2(&mut g.ast, Kind::Add, day, timestamp);
            let result = g.func("DATE_TRUNC", &[unit.into(), moment.into()])?;
            return cast_to_type_of(g, result, to);
        }
        if let Some(to) = type_in(g, timestamp, TEMPORAL) {
            return cast_to_type_of(g, result, to);
        }
    }
    Ok(result)
}

// py: generators/duckdb.py::_is_nanosecond_unit
pub(super) fn is_nanosecond(ast: &Ast, unit: Option<NodeId>) -> bool {
    unit.is_some_and(|unit| {
        ast.is_any(unit, &[Kind::Var, Kind::Literal])
            && ast.name(unit).eq_ignore_ascii_case("NANOSECOND")
    })
}

// py: generators/duckdb.py::_handle_nanosecond_diff
pub(super) fn nanosecond_diff(g: &mut Generator, end: NodeId, start: NodeId) -> Sql {
    let end = cast(&mut g.ast, end, DType::TIMESTAMPNS)?;
    let start = cast(&mut g.ast, start, DType::TIMESTAMPNS)?;
    let end = template(&mut g.ast, "EPOCH_NS(:x)", &[("x", end)])?;
    let start = template(&mut g.ast, "EPOCH_NS(:x)", &[("x", start)])?;
    let node = node2(&mut g.ast, Kind::Sub, end, start);
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.timestampdiff_sql
pub(super) fn timestamp_diff(g: &mut Generator, id: NodeId) -> Sql {
    let unit = g.ast.child(id, "unit");
    let mut this = required(&mut g.ast, id, "this")?;
    let mut other = required(&mut g.ast, id, "expression")?;
    if is_nanosecond(&g.ast, unit) {
        return nanosecond_diff(g, this, other);
    }
    let name = unit
        .filter(|&unit| g.ast.is_any(unit, &[Kind::Var, Kind::Literal]))
        .map(|unit| g.ast.name(unit).to_uppercase());
    let dated = [DType::DATE, DType::DATETIME, DType::TIMESTAMP];
    if g.flag(id, "boundary_for_date")
        && g.ast.is_type(this, &dated)
        && g.ast.is_type(other, &dated)
    {
        let args = [
            ("this", this.into()),
            ("expression", other.into()),
            ("unit", unit.into()),
            ("date_part_boundary", true.into()),
        ];
        let node = g.ast.create(Kind::DateDiff, args);
        return date_diff(g, node);
    }
    for side in [&mut this, &mut other] {
        if g.ast.is_any(*side, &[Kind::Null, Kind::Literal]) {
            *side = cast(&mut g.ast, *side, DType::TIMESTAMPTZ)?;
        }
    }
    if name.as_deref() == Some("DAY") {
        let hour = g.ast.string("HOUR");
        let diff = g.func("DATE_SUB", &[hour.into(), other.into(), this.into()])?;
        let diff = var(&mut g.ast, &diff);
        let day = num(&mut g.ast, 24);
        let node = node2(&mut g.ast, Kind::IntDiv, diff, day);
        return g.sql(node);
    }
    let unit = helpers::unit_to_str(&mut g.ast, id, "DAY");
    g.func("DATE_SUB", &[unit.into(), other.into(), this.into()])
}

// py: generators/duckdb.py::_timediff_sql
pub(super) fn time_diff(g: &mut Generator, id: NodeId) -> Sql {
    let unit = g.ast.child(id, "unit");
    let this = required(&mut g.ast, id, "this")?;
    let other = required(&mut g.ast, id, "expression")?;
    if is_nanosecond(&g.ast, unit) {
        return nanosecond_diff(g, other, this);
    }
    let this = cast(&mut g.ast, this, DType::TIME)?;
    let other = cast(&mut g.ast, other, DType::TIME)?;
    let unit = helpers::unit_to_str(&mut g.ast, id, "DAY");
    g.func("DATE_DIFF", &[unit.into(), other.into(), this.into()])
}

// py: generators/duckdb.py::_date_sql
pub(super) fn date(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = required(&mut g.ast, id, "this")?;
    if let Some(zone) = g.ast.child(id, "zone")
        && !g.sql(zone)?.is_empty()
    {
        this = cast(&mut g.ast, this, DType::TIMESTAMP)?;
        let utc = g.ast.string("UTC");
        let args = [("this", this.into()), ("zone", utc.into())];
        this = g.ast.create(Kind::AtTimeZone, args);
        let args = [("this", this.into()), ("zone", zone.into())];
        this = g.ast.create(Kind::AtTimeZone, args);
    }
    let node = cast(&mut g.ast, this, DType::DATE)?;
    g.sql(node)
}

// py: generators/duckdb.py::_last_day_sql
pub(super) fn last_day(g: &mut Generator, id: NodeId) -> Sql {
    let date = required(&mut g.ast, id, "this")?;
    let start = g
        .ast
        .child(id, "unit")
        .and_then(|unit| helpers::week_unit_to_dow(&g.ast, unit))
        .filter(|&dow| dow != 0);
    if let Some(start) = start {
        let dow = template(&mut g.ast, "EXTRACT(DAYOFWEEK, :d)", &[("d", date)])?;
        let last = num(&mut g.ast, start - 1 + 7);
        let difference = node2(&mut g.ast, Kind::Sub, last, dow);
        let difference = g.ast.paren(difference, false);
        let seven = num(&mut g.ast, 7);
        let days = node2(&mut g.ast, Kind::Mod, difference, seven);
        let unit = var(&mut g.ast, "DAY");
        let args = [("this", days.into()), ("unit", unit.into())];
        let interval = g.ast.create(Kind::Interval, args);
        let sum = node2(&mut g.ast, Kind::Add, date, interval);
        let node = cast(&mut g.ast, sum, DType::DATE)?;
        return g.sql(node);
    }
    let unit = g.ast.text(id, "unit").to_owned();
    match unit.to_uppercase().as_str() {
        "" | "MONTH" => g.func("LAST_DAY", &[date.into()]),
        "YEAR" => sql_of(g, "MAKE_DATE(EXTRACT(YEAR, :d), 12, 31)", &[("d", date)]),
        "QUARTER" => sql_of(
            g,
            "LAST_DAY(MAKE_DATE(EXTRACT(YEAR, :d), EXTRACT(QUARTER, :d) * 3, 1))",
            &[("d", date)],
        ),
        _ => {
            g.unsupported(&format!("Unsupported date part '{unit}' in LAST_DAY function"))?;
            g.function_fallback_sql(id)
        }
    }
}

// py: generators/duckdb.py::_day_navigation_sql
pub(super) fn day_navigation(g: &mut Generator, id: NodeId) -> Sql {
    let date = required(&mut g.ast, id, "this")?;
    let day = required(&mut g.ast, id, "expression")?;
    let isodow = template(&mut g.ast, "ISODOW(:d)", &[("d", date)])?;
    let target = if g.ast.is(day, Kind::Literal) {
        let name = g.ast.name(day).to_uppercase();
        let found = helpers::WEEK_START_DAY_TO_DOW
            .iter()
            .find(|(candidate, _)| candidate.starts_with(&name));
        match found {
            Some(&(_, dow)) => num(&mut g.ast, dow),
            None => return g.function_fallback_sql(id),
        }
    } else {
        let upper = node1(&mut g.ast, Kind::Upper, day);
        let mut branches = Vec::new();
        for &(name, dow) in helpers::WEEK_START_DAY_TO_DOW {
            let upper = g.ast.copy(upper);
            let prefix = g.ast.string(name.get(..2).unwrap_or(name));
            let args = [("a", upper), ("b", prefix)];
            let starts = template(&mut g.ast, "STARTS_WITH(:a, :b)", &args)?;
            let dow = num(&mut g.ast, dow);
            let args = [("this", starts.into()), ("true", dow.into())];
            branches.push(g.ast.create(Kind::If, args));
        }
        g.ast
            .create(Kind::Case, [("ifs", branches.into())])
    };
    let next = g.ast.is(id, Kind::NextDay);
    let (from, to) = match next {
        true => (target, isodow),
        false => (isodow, target),
    };
    let difference = op(&mut g.ast, from, Kind::Sub, to);
    let shifted = op_n(&mut g.ast, difference, Kind::Add, 6);
    let paren = g.ast.paren(shifted, false);
    let modulo = op_n(&mut g.ast, paren, Kind::Mod, 7);
    let days = op_n(&mut g.ast, modulo, Kind::Add, 1);
    let unit = var(&mut g.ast, "DAY");
    let args = [("this", days.into()), ("unit", unit.into())];
    let interval = g.ast.create(Kind::Interval, args);
    let kind = if next { Kind::Add } else { Kind::Sub };
    let moved = op(&mut g.ast, date, kind, interval);
    let node = cast(&mut g.ast, moved, DType::DATE)?;
    g.sql(node)
}

// py: generators/duckdb.py::_date_from_parts_sql
pub(super) fn date_from_parts(g: &mut Generator, id: NodeId) -> Sql {
    let year = g.ast.child(id, "year");
    let month = g.ast.child(id, "month");
    let day = g.ast.child(id, "day");
    if !g.flag(id, "allow_overflow") {
        return call(g, id, "MAKE_DATE", &["year", "month", "day"]);
    }
    let Some(year) = year else {
        return Err(SqlglotError::parse("SQL cannot be None".to_owned()));
    };
    let mut base = template(&mut g.ast, "MAKE_DATE(:y, 1, 1)", &[("y", year)])?;
    for (part, unit) in [(month, "MONTH"), (day, "DAY")] {
        if let Some(part) = part {
            let value = op_n(&mut g.ast, part, Kind::Sub, 1);
            let unit = var(&mut g.ast, unit);
            let args = [("this", value.into()), ("unit", unit.into())];
            let interval = g.ast.create(Kind::Interval, args);
            base = op(&mut g.ast, base, Kind::Add, interval);
        }
    }
    let node = cast(&mut g.ast, base, DType::DATE)?;
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.addmonths_sql
pub(super) fn add_months(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = required(&mut g.ast, id, "this")?;
    let months = required(&mut g.ast, id, "expression")?;
    let mut this_type = inferred_type(&mut g.ast, this, &g.dialect)?;
    if helpers::TEXT_TYPES.contains(&this_type) {
        this = cast(&mut g.ast, this, DType::TIMESTAMP)?;
        this_type = DType::TIMESTAMP;
    }
    let real = matches!(
        inferred_type(&mut g.ast, months, &g.dialect)?,
        DType::FLOAT | DType::DOUBLE | DType::DECIMAL
    );
    let step = if real {
        template(&mut g.ast, "TO_MONTHS(CAST(ROUND(:m) AS INT))", &[("m", months)])?
    } else {
        let unit = var(&mut g.ast, "MONTH");
        let args = [("this", months.into()), ("unit", unit.into())];
        g.ast.create(Kind::Interval, args)
    };
    let mut result = node2(&mut g.ast, Kind::Add, this, step);
    if g.flag(id, "preserve_end_of_month") {
        let last = template(&mut g.ast, "LAST_DAY(:d)", &[("d", this)])?;
        let condition = node2(&mut g.ast, Kind::EQ, last, this);
        let then = template(&mut g.ast, "LAST_DAY(:d)", &[("d", result)])?;
        result = case(&mut g.ast, None, &[(condition, then)], Some(result))?;
    }
    if matches!(this_type, DType::DATE | DType::TIMESTAMPTZ) {
        let to = match g.ast.type_of(this) {
            Some(to) => g.ast.copy(to),
            None => g.ast.data_type(this_type),
        };
        result = g
            .ast
            .create(Kind::Cast, [("this", result.into()), ("to", to.into())]);
    }
    g.sql(result)
}
