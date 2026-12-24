//! Rewrites that need both the source and the target dialect, run before source normalization.
//! They mirror builders in sqlglot's `parsers/tsql.py` and methods in `generators/tsql.py`.

use super::DialectType;
use crate::error::Result;
use crate::expressions::{
    Cast, DataType, DateTimeField, Expression, ExtractFunc, Function, IntervalUnitSpec, Literal,
    OracleDataType, OracleTimestampTimeZone, UnaryFunc, UnaryOp, Var,
};

fn is_tsql(dialect: DialectType) -> bool {
    matches!(dialect, DialectType::TSQL | DialectType::Fabric)
}

pub(super) fn rewrite(
    expr: Expression,
    source: DialectType,
    target: DialectType,
) -> Result<Expression> {
    if !is_tsql(source) && !is_tsql(target) {
        return Ok(expr);
    }
    crate::traversal::transform_all(expr, &|node| {
        let node = if is_tsql(source) {
            from_tsql(node, target)
        } else {
            node
        };
        Ok(if is_tsql(target) {
            to_tsql(node, source)
        } else {
            node
        })
    })
}

fn function(name: &str, args: Vec<Expression>) -> Expression {
    Expression::Function(Box::new(Function::new(name.to_string(), args)))
}

fn null() -> Expression {
    Expression::Null(crate::expressions::Null)
}

fn var(name: &str) -> Expression {
    Expression::Var(Box::new(Var {
        this: name.to_string(),
    }))
}

fn cast(this: Expression, to: DataType) -> Expression {
    Expression::Cast(Box::new(Cast {
        this,
        to,
        trailing_comments: Vec::new(),
        double_colon_syntax: false,
        format: None,
        default: None,
        inferred_type: None,
    }))
}

fn string_value(expr: &Expression) -> Option<&str> {
    match expr {
        Expression::Literal(literal) => match literal.as_ref() {
            Literal::String(value) => Some(value),
            _ => None,
        },
        _ => None,
    }
}

fn is_cast_to(expr: &Expression, name: &str) -> bool {
    let Expression::Cast(cast) = expr else {
        return false;
    };
    match &cast.to {
        // A precision, as in `DATETIME2(6)`, does not change the type.
        DataType::Custom { name: found } => found
            .split('(')
            .next()
            .is_some_and(|found| found.eq_ignore_ascii_case(name)),
        DataType::Date
        | DataType::Oracle {
            oracle_type: OracleDataType::Date,
        } => name == "DATE",
        DataType::Oracle {
            oracle_type:
                OracleDataType::Timestamp {
                    timezone: OracleTimestampTimeZone::None,
                    ..
                },
        } => name == "DATETIME2",
        DataType::Timestamp {
            timezone: false, ..
        } => name == "DATETIME2",
        _ => false,
    }
}

// py: parsers/tsql.py::DATE_DELTA_INTERVAL
const DATE_DELTA_UNITS: &[(&str, &[&str])] = &[
    ("YEAR", &["YEAR", "YYYY", "YY"]),
    ("QUARTER", &["QUARTER", "QQ", "Q"]),
    ("MONTH", &["MONTH", "MM", "M"]),
    ("WEEK", &["WEEK", "WW", "WK"]),
    ("DAY", &["DAY", "DD", "D"]),
];

fn date_delta_unit(unit: &Expression) -> Option<Expression> {
    let name = match unit {
        Expression::Var(var) => &var.this,
        Expression::Identifier(identifier) => &identifier.name,
        Expression::Column(column) => &column.name.name,
        _ => return None,
    }
    .to_ascii_uppercase();
    let name = DATE_DELTA_UNITS
        .iter()
        .find(|(_, aliases)| aliases.contains(&name.as_str()))
        .map_or(name.as_str(), |(unit, _)| unit);
    Some(var(name))
}

fn numeric(expr: &Expression) -> Option<(bool, &str)> {
    match expr {
        Expression::Literal(literal) => match literal.as_ref() {
            Literal::Number(value) => Some((false, value)),
            _ => None,
        },
        Expression::Neg(neg) => numeric(&neg.this).map(|(negative, value)| (!negative, value)),
        _ => None,
    }
}

/// The date `days` after 1900-01-01, T-SQL's date zero.
fn date_from_day_number(days: i64) -> String {
    // Howard Hinnant's civil_from_days, with day zero moved to 0000-03-01.
    let z = days - 25_567 + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

// py: parsers/tsql.py::_build_date_delta
fn date_diff(mut f: Box<Function>, target: DialectType) -> Expression {
    if let Some(unit) = date_delta_unit(&f.args[0]) {
        f.args[0] = unit;
    }
    if !is_tsql(target) && target != DialectType::SQLite {
        f.name = "DATEDIFF".to_string();
    }
    if let Some((negative, value)) = numeric(&f.args[1]) {
        let Ok(days) = value.parse::<i32>() else {
            return Expression::Function(f);
        };
        let days = i64::from(days);
        f.args[1] = Expression::string(date_from_day_number(if negative { -days } else { days }));
    }
    let to = || {
        if is_tsql(target) {
            DataType::Custom {
                name: "DATETIME2".to_string(),
            }
        } else {
            DataType::Timestamp {
                precision: None,
                timezone: false,
            }
        }
    };
    for arg in &mut f.args[1..] {
        // SQLite writes the time string as it is, without a cast.
        if target != DialectType::SQLite
            && (target == DialectType::ClickHouse || !is_cast_to(arg, "DATETIME2"))
        {
            let value = std::mem::replace(arg, null());
            *arg = cast(value, to());
        }
    }
    Expression::Function(f)
}

// py: parsers/tsql.py::_build_parsename
fn parsename(f: &Function) -> Option<Expression> {
    let [this, part] = f.args.as_slice() else {
        return None;
    };
    let count = string_value(this)?.split('.').count();
    let (false, part) = numeric(part)? else {
        return None;
    };
    let part: i64 = part.parse().ok()?;
    (count <= 4).then(|| {
        function(
            "SPLIT_PART",
            vec![
                this.clone(),
                Expression::string("."),
                Expression::number(count as i64 + 1 - part),
            ],
        )
    })
}

fn date_part_of(this: Expression) -> Expression {
    if is_cast_to(&this, "DATE") {
        this
    } else {
        cast(this, DataType::Date)
    }
}

fn from_tsql(node: Expression, target: DialectType) -> Expression {
    let date_part = |mut f: Box<UnaryFunc>| {
        if !is_tsql(target) {
            let this = std::mem::replace(&mut f.this, null());
            f.this = date_part_of(this);
        }
        f
    };
    match node {
        Expression::Day(f) => Expression::Day(date_part(f)),
        Expression::Month(f) => Expression::Month(date_part(f)),
        Expression::Year(f) => Expression::Year(date_part(f)),
        Expression::Function(mut f) if f.qualified_name.is_empty() => {
            let name = f.name.to_ascii_uppercase();
            match (name.as_str(), f.args.len()) {
                ("DATEDIFF" | "DATEDIFF_BIG", 3) => date_diff(f, target),
                ("DATEADD", 3) if target == DialectType::PostgreSQL => quarters_as_months(f),
                ("DAY" | "MONTH" | "YEAR", 1) if !is_tsql(target) => {
                    let this = std::mem::replace(&mut f.args[0], null());
                    f.args[0] = date_part_of(this);
                    Expression::Function(f)
                }
                ("DATE_SUB", 2) if target == DialectType::Exasol => {
                    exasol_date_sub(&f).unwrap_or(Expression::Function(f))
                }
                ("PARSENAME", _) if !is_tsql(target) => {
                    parsename(&f).unwrap_or(Expression::Function(f))
                }
                _ if target == DialectType::Generic => to_generic(name.as_str(), f),
                _ => Expression::Function(f),
            }
        }
        other => other,
    }
}

// Postgres has no quarter intervals.
// py: generators/postgres.py::_date_add_sql
fn quarters_as_months(mut f: Box<Function>) -> Expression {
    let quarters = match &f.args[0] {
        Expression::Var(unit) => unit.this.eq_ignore_ascii_case("QUARTER"),
        Expression::Column(unit) => unit.name.name.eq_ignore_ascii_case("QUARTER"),
        Expression::Identifier(unit) => unit.name.eq_ignore_ascii_case("QUARTER"),
        _ => false,
    };
    if let (true, Some((negative, count))) = (quarters, numeric(&f.args[1])) {
        if let Ok(count) = count.parse::<i64>() {
            let months = if negative { -3 * count } else { 3 * count };
            f.args[0] = var("MONTH");
            f.args[1] = Expression::number(months);
        }
    }
    Expression::Function(f)
}

/// T-SQL functions that sqlglot's default dialect names differently.
fn to_generic(name: &str, mut f: Box<Function>) -> Expression {
    let renamed = match (name, f.args.len()) {
        ("LOG2", 1) => {
            f.args.insert(0, Expression::number(2));
            "LOG"
        }
        ("LOG10", 1) => {
            f.args.insert(0, Expression::number(10));
            "LOG"
        }
        ("CHARINDEX", 2 | 3) => {
            f.args.swap(0, 1);
            "STR_POSITION"
        }
        ("NEWID", 0) => "UUID",
        ("SCHEMA_NAME", 0) => "CURRENT_SCHEMA",
        ("STDEV", 1) => "STDDEV",
        _ => return Expression::Function(f),
    };
    f.name = renamed.to_string();
    Expression::Function(f)
}

const EXASOL_UNITS: &[&str] = &["YEAR", "MONTH", "WEEK", "DAY", "HOUR", "MINUTE", "SECOND"];

// py: generators/exasol.py::_add_sql
fn exasol_date_sub(f: &Function) -> Option<Expression> {
    let [this, Expression::Interval(interval)] = f.args.as_slice() else {
        return None;
    };
    let Some(IntervalUnitSpec::Simple { unit, .. }) = &interval.unit else {
        return None;
    };
    let unit = format!("{unit:?}").to_ascii_uppercase();
    EXASOL_UNITS.contains(&unit.as_str()).then_some(())?;
    Some(function(
        &format!("ADD_{unit}S"),
        vec![
            this.clone(),
            Expression::Neg(Box::new(UnaryOp::new(interval.this.clone()?))),
        ],
    ))
}

// py: parsers/exasol.py::ExasolParser.FUNCTIONS
fn exasol_date_function(f: &Function) -> Option<Expression> {
    let name = f.name.to_ascii_uppercase();
    let [first, second] = f.args.as_slice() else {
        return None;
    };
    let unit = |plural: &str| {
        EXASOL_UNITS
            .iter()
            .find(|unit| plural.strip_suffix('S') == Some(**unit))
            .copied()
    };
    if let Some(unit) = name.strip_prefix("ADD_").and_then(unit) {
        return Some(function(
            "DATEADD",
            vec![var(unit), second.clone(), first.clone()],
        ));
    }
    let unit = name.strip_suffix("_BETWEEN").and_then(unit)?;
    Some(function(
        "DATEDIFF",
        vec![var(unit), second.clone(), first.clone()],
    ))
}

// Units accepted by Oracle's and Teradata's `TRUNC` on dates.
const TRUNC_UNITS: &[(&str, &[&str])] = &[
    ("YEAR", &["YEAR", "YYYY", "YY"]),
    ("QUARTER", &["Q", "QUARTER"]),
    ("MONTH", &["MM", "MON", "MONTH", "RM"]),
    ("WEEK", &["DAY", "DY", "D"]),
    ("ISO_WEEK", &["IW"]),
    ("DAY", &["DD", "DDD", "J"]),
    ("HOUR", &["HH", "HH12", "HH24"]),
    ("MINUTE", &["MI"]),
];

fn date_trunc(this: &Expression, unit: Option<&Expression>) -> Option<Expression> {
    if !(is_cast_to(this, "DATE") || is_cast_to(this, "DATETIME2")) {
        return None;
    }
    let unit = match unit {
        Some(unit) => {
            let unit = string_value(unit)?.to_ascii_uppercase();
            TRUNC_UNITS
                .iter()
                .find(|(_, aliases)| aliases.contains(&unit.as_str()))?
                .0
        }
        None => "DAY",
    };
    let mut this = this.clone();
    // Here Oracle's `DATE` and `TIMESTAMP` keep their plain spelling, without the precision
    // they get elsewhere.
    if let Expression::Cast(cast) = &mut this {
        if let DataType::Oracle { oracle_type } = &cast.to {
            match oracle_type {
                OracleDataType::Date => cast.to = DataType::Date,
                OracleDataType::Timestamp {
                    precision: None, ..
                } => {
                    cast.to = DataType::Custom {
                        name: "DATETIME2".to_string(),
                    }
                }
                _ => {}
            }
        }
    }
    Some(function("DATETRUNC", vec![var(unit), this]))
}

// py: generators/tsql.py::TSQLGenerator.splitpart_sql
fn split_part(this: &Expression, delimiter: &Expression, index: &Expression) -> Option<Expression> {
    let count = string_value(this)?.split('.').count();
    let (false, index) = numeric(index)? else {
        return None;
    };
    let index: i64 = index.parse().ok()?;
    (string_value(delimiter)? == "." && count <= 4).then(|| {
        function(
            "PARSENAME",
            vec![this.clone(), Expression::number(count as i64 + 1 - index)],
        )
    })
}

fn is_cast_to_text(expr: &Expression) -> bool {
    matches!(expr, Expression::Cast(cast) if matches!(cast.to, DataType::Text))
}

fn unwrap_cast(expr: &mut Expression) {
    if let Expression::Cast(cast) = expr {
        *expr = std::mem::replace(&mut cast.this, null());
    }
}

// py: generators/tsql.py::TSQLGenerator.create_sql and drop_sql
fn to_tsql_ddl(node: Expression) -> Expression {
    match node {
        Expression::CreateTable(mut table) => {
            if table.temporary {
                let name = &mut table.name.name.name;
                if !name.starts_with('#') {
                    name.insert(0, '#');
                }
                table.temporary = false;
            }
            // CTEs go in front of the whole `SELECT ... INTO`.
            let with = match &mut table.as_select {
                Some(Expression::Select(query)) => query.with.take(),
                Some(Expression::Union(query)) => query.with.take(),
                _ => None,
            };
            if let Some(mut with) = with {
                crate::transforms::flatten_cte_bodies(&mut with);
                table.with_cte = Some(with);
            }
            Expression::CreateTable(table)
        }
        Expression::DropView(mut view) => {
            view.name.catalog = None;
            for name in &mut view.additional_names {
                name.catalog = None;
            }
            Expression::DropView(view)
        }
        other => other,
    }
}

/// Rewrites that must see the tree after the source dialect's own transform.
pub(super) fn rewrite_after_source(
    expr: Expression,
    source: DialectType,
    target: DialectType,
) -> Result<Expression> {
    if is_tsql(source) && !is_tsql(target) {
        return crate::traversal::transform_all(expr, &|node| Ok(from_tsql_late(node, target)));
    }
    let truncates = matches!(source, DialectType::Oracle | DialectType::Teradata);
    if !is_tsql(target) || !(truncates || source == DialectType::Exasol) {
        return Ok(expr);
    }
    crate::traversal::transform_all(expr, &|node| {
        let rewritten = match &node {
            Expression::Function(f) if source == DialectType::Exasol => exasol_date_function(f),
            Expression::Function(f) if f.name.eq_ignore_ascii_case("TRUNC") => f
                .args
                .split_first()
                .and_then(|(this, rest)| date_trunc(this, rest.first())),
            Expression::TruncFunc(f) if truncates => date_trunc(&f.this, f.decimals.as_ref()),
            Expression::MonthsBetween(f) if source == DialectType::Exasol => Some(function(
                "DATEDIFF",
                vec![var("MONTH"), f.expression.clone(), f.this.clone()],
            )),
            _ => None,
        };
        Ok(rewritten.unwrap_or(node))
    })
}

/// Renames of what the T-SQL transform itself produces.
fn from_tsql_late(node: Expression, target: DialectType) -> Expression {
    let extract =
        |this: Expression, field| Expression::Extract(Box::new(ExtractFunc { this, field }));
    let postgres = target == DialectType::PostgreSQL;
    match node {
        // py: generators/postgres.py transforms of exp.Day, exp.Month and exp.Year
        Expression::Day(f) if postgres => extract(f.this, DateTimeField::Day),
        Expression::Month(f) if postgres => extract(f.this, DateTimeField::Month),
        Expression::Year(f) if postgres => extract(f.this, DateTimeField::Year),
        Expression::Function(mut f) => {
            let renamed = match (f.name.to_ascii_uppercase().as_str(), f.args.len()) {
                ("IIF", 3) if target == DialectType::MySQL => "IF",
                ("STUFF", 4) if target == DialectType::Snowflake => "INSERT",
                ("LOG", 1) if target == DialectType::Generic => "LN",
                _ => return Expression::Function(f),
            };
            f.name = renamed.to_string();
            Expression::Function(f)
        }
        other => other,
    }
}

fn to_tsql(node: Expression, source: DialectType) -> Expression {
    let node = to_tsql_ddl(node);
    if is_tsql(source) {
        return node;
    }
    let rewritten = match &node {
        Expression::Function(f) if f.qualified_name.is_empty() => {
            match (f.name.to_ascii_uppercase().as_str(), f.args.as_slice()) {
                ("SPLIT_PART", [this, delimiter, index]) => split_part(this, delimiter, index),
                ("MAKETIME" | "TIME_FROM_PARTS", [hour, minute, second]) => Some(function(
                    "TIMEFROMPARTS",
                    vec![
                        hour.clone(),
                        minute.clone(),
                        second.clone(),
                        Expression::number(0),
                        Expression::number(0),
                    ],
                )),
                ("TIMESTAMP_FROM_PARTS", parts @ [_, _, _, _, _, _, ..]) => {
                    let mut parts = parts[..6].to_vec();
                    parts.push(Expression::number(0));
                    Some(function("DATETIMEFROMPARTS", parts))
                }
                _ => None,
            }
        }
        // py: generators/tsql.py::TSQLGenerator.left_sql drops the cast its parser adds.
        Expression::Left(f) if is_cast_to_text(&f.this) => {
            let mut f = f.clone();
            unwrap_cast(&mut f.this);
            Some(Expression::Left(f))
        }
        Expression::Right(f) if is_cast_to_text(&f.this) => {
            let mut f = f.clone();
            unwrap_cast(&mut f.this);
            Some(Expression::Right(f))
        }
        Expression::SplitPart(f) => f
            .delimiter
            .as_deref()
            .zip(f.part_index.as_deref())
            .and_then(|(delimiter, index)| split_part(&f.this, delimiter, index)),
        _ => None,
    };
    rewritten.unwrap_or(node)
}
