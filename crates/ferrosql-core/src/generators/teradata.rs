//! Port of `sqlglot/generators/teradata.py`.

use super::GeneratorPort;
use super::hive;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::PropertiesLocation;
use crate::dialects::helpers::{self, StrPosition};
use crate::errors::SqlglotError;
use crate::expressions::Name;
use crate::generator::{Expressions, Generator, GeneratorHooks, Sql, SqlFn};
use crate::transforms::{self, preprocess};

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &["cast_sql", "createable_sql"],
    hooks,
    method,
    transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.expr.cast_sql = cast;
    hooks.query.createable_sql = createable;
}

fn method(kind: Kind) -> Option<SqlFn> {
    let method: SqlFn = match kind {
        Kind::Cast => |g, id| g.cast_sql(id, None),
        Kind::CurrentTime => |g, id| current(g, id, "CURRENT_TIME"),
        Kind::CurrentTimestamp => |g, id| current(g, id, "CURRENT_TIMESTAMP"),
        Kind::Execute => execute,
        Kind::Extract => extract,
        Kind::HexString => |g, id| {
            if !g.flag(id, "is_character") {
                return g.hexstring_sql(id);
            }
            let text = g.ast.this(id).as_str().unwrap_or("").to_owned();
            let literal = g.ast.string(&text);
            Ok(format!("{}XC", g.sql(literal)?))
        },
        Kind::Interval => interval,
        Kind::LockingStatement => |g, id| {
            let locking = g.sql_key(id, "this")?;
            let query = g.sql_key(id, "expression")?;
            Ok(format!("{locking} {query}"))
        },
        Kind::PartitionedByProperty => {
            |g, id| Ok(format!("PARTITION BY {}", g.sql_key(id, "this")?))
        }
        Kind::RangeN => rangen,
        Kind::TableSample => tablesample,
        Kind::TeradataConversion => |g, id| {
            let to = g.sql_key(id, "to")?;
            let format = match g.sql_key(id, "format")? {
                format if format.is_empty() => format,
                format => format!(", FORMAT {format}"),
            };
            Ok(format!("{} ({to}{format})", g.sql_key(id, "this")?))
        },
        Kind::TeradataTitle => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("{this} (TITLE {})", g.sql_key(id, "title")?))
        },
        Kind::TeradataNamed => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("{this} (NAMED {})", g.sql_key(id, "alias")?))
        },
        Kind::TryCast => |g, id| g.cast_sql(id, Some("TRY")),
        Kind::Update => update,
        Kind::Window => window,
        _ => return None,
    };
    Some(method)
}

// py: generators/teradata.py::TeradataGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::Max => helpers::max_or_greatest,
        Kind::Min => helpers::min_or_least,
        Kind::Pow => |g, id| g.binary(id, "**"),
        Kind::Rand => |g, id| {
            let args = ["lower", "upper"].map(|key| g.ast.get(id, key).clone());
            g.func("RANDOM", &args)
        },
        Kind::Select => |g, id| {
            let chain = [
                transforms::eliminate_distinct_on,
                transforms::eliminate_semi_and_anti_joins,
            ];
            preprocess(g, id, &chain, None)
        },
        Kind::StrPosition => |g, id| {
            let options = StrPosition {
                func_name: "INSTR",
                supports_position: true,
                supports_occurrence: true,
                ..StrPosition::default()
            };
            helpers::strposition_sql(g, id, options)
        },
        Kind::StrToDate => |g, id| {
            let this = g.sql_key(id, "this")?;
            let format = helpers::generator_format_time(g, id)?.unwrap_or_default();
            Ok(format!("CAST({this} AS DATE FORMAT {format})"))
        },
        Kind::ToChar => |g, id| g.function_fallback_sql(id),
        Kind::ToNumber => helpers::to_number_with_nls_param,
        Kind::Use => |g, id| Ok(format!("DATABASE {}", g.sql_key(id, "this")?)),
        Kind::DateTrunc => helpers::date_trunc_to_trunc_sql,
        Kind::DateAdd => |g, id| date_add(g, id, "+", "-"),
        Kind::DateSub => |g, id| date_add(g, id, "-", "+"),
        Kind::Quarter => |g, id| {
            let this = g.ast.get(id, "this").clone();
            let pairs = [("this", "QUARTER".into()), ("expression", this)];
            let extract = g.ast.create(Kind::Extract, pairs);
            g.sql(extract)
        },
        _ => return None,
    };
    Some(entry)
}

// py: generators/teradata.py::_date_add_sql
fn date_add(g: &mut Generator, id: NodeId, op: &str, negated: &str) -> Sql {
    let this = g.sql_key(id, "this")?;
    let unit = g.ast.get(id, "unit").clone();
    let Some(amount) = g.ast.child(id, "expression") else {
        return Err(SqlglotError::Value("'expression'".to_owned()));
    };
    let mut value = g.simplify_unless_literal(amount)?;
    if !g.ast.is(value, Kind::Literal) && !g.ast.is(value, Kind::Neg) {
        g.unsupported("Cannot add non literal")?;
    }

    let mut op = op;
    if g.ast.is(value, Kind::Neg) {
        op = negated;
        let inner = g.ast.child(value, "this").unwrap_or(value);
        let text = g.ast.name(inner).to_owned();
        value = g.ast.string(&text);
    } else {
        g.ast.set(value, "is_string", true);
    }

    let interval = g
        .ast
        .create(Kind::Interval, [("this", value.into()), ("unit", unit)]);
    Ok(format!("{this} {op} {}", g.sql(interval)?))
}

/// `self.func(name, e.this, prefix=..., suffix=...)` with parentheses only around arguments.
// py: generators/teradata.py::TeradataGenerator.currenttime_sql
// py: generators/teradata.py::TeradataGenerator.currenttimestamp_sql
fn current(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let this = g.ast.get(id, "this").clone();
    match this.truthy() {
        true => g.func(name, &[this]),
        false => Ok(g.normalize_func(name)),
    }
}

// py: generators/teradata.py::TeradataGenerator.execute_sql
fn execute(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "return_status") {
        g.unsupported("Teradata EXECUTE does not support a return status")?;
    }
    let this = g.sql_key(id, "this")?;
    let arguments = match g.ast.expressions(id).is_empty() {
        true => String::new(),
        false => format!(
            "({})",
            g.expressions(id, Expressions::flat("expressions"))?
        ),
    };
    Ok(format!("EXECUTE {this}{arguments}"))
}

// py: generators/teradata.py::TeradataGenerator.cast_sql
fn cast(g: &mut Generator, id: NodeId, safe_prefix: Option<&str>) -> Sql {
    if let Some(to) = g.ast.child(id, "to")
        && g.ast.get(to, "this").as_dtype() == Some(DType::UNKNOWN)
        && g.flag(id, "format")
    {
        // We don't actually want to print the unknown type in CAST(<value> AS FORMAT <format>)
        g.ast.pop(to);
    }
    g.cast_sql_base(id, safe_prefix)
}

// py: generators/teradata.py::TeradataGenerator.tablesample_sql
fn tablesample(g: &mut Generator, id: NodeId) -> Sql {
    let mut sample = g.ast.child(id, "size");
    if let Some(percent) = g.ast.child(id, "percent")
        && g.ast.is_number(percent)
    {
        let Some(fraction) = hundredth(&hive::py_text(&g.ast, percent)?) else {
            return Err(crate::not_ported(
                "generators/teradata.py::TeradataGenerator.tablesample_sql (to_py)",
            ));
        };
        sample = Some(g.ast.number(&fraction));
    }
    let text = match sample {
        Some(sample) => g.sql(sample)?,
        None => String::new(),
    };
    let text = match text.is_empty() {
        true => g.expressions(id, Expressions::default())?,
        false => text,
    };
    Ok(format!(" SAMPLE {text}"))
}

/// `format(Decimal(text).scaleb(-2).normalize(), "f")`.
fn hundredth(text: &str) -> Option<String> {
    let unsigned = text.trim_start_matches('-');
    let sign = &text[..text.len() - unsigned.len()];
    if unsigned == "Infinity" {
        return Some(text.to_owned());
    }
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if !whole.chars().chain(fraction.chars()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    // ponytail: exponents beyond 1000 digits are rejected, Python prints them all
    let exponent: i16 = exponent.parse().ok().filter(|e| (-1000..=1000).contains(e))?;
    let point = i64::try_from(whole.len()).ok()? + i64::from(exponent) - 2;
    let zeros = usize::try_from(-point).unwrap_or(0);
    let point = usize::try_from(point).unwrap_or(0);
    let digits = format!("{}{whole}{fraction}", "0".repeat(zeros));
    let digits = format!("{digits:0<point$}");
    let (head, tail) = digits.split_at(point);
    let head = match head.trim_start_matches('0') {
        "" => "0",
        head => head,
    };
    // Only a fraction below 1 is normalized
    let tail = match head == "0" || !sign.is_empty() {
        true => tail.trim_end_matches('0'),
        false => tail,
    };
    Some(match tail {
        "" => format!("{sign}{head}"),
        tail => format!("{sign}{head}.{tail}"),
    })
}

// py: generators/teradata.py::TeradataGenerator.window_sql
fn window(g: &mut Generator, id: NodeId) -> Sql {
    let default_frame = [
        ("kind", "ROWS"),
        ("start", "UNBOUNDED"),
        ("start_side", "PRECEDING"),
        ("end", "UNBOUNDED"),
        ("end_side", "FOLLOWING"),
    ];
    if let Some(spec) = g.ast.child(id, "spec")
        && g.flag(id, "order")
        && crate::parsers::teradata::is_window_aggregate(&g.ast, id)
        && default_frame
            .iter()
            .all(|(key, value)| g.ast.text(spec, key).eq_ignore_ascii_case(value))
    {
        // This is the default frame of window aggregates with ORDER BY in Teradata
        g.ast.set(id, "spec", Value::None);
    }
    g.window_sql(id)
}

// py: generators/teradata.py::TeradataGenerator.update_sql
fn update(g: &mut Generator, id: NodeId) -> Sql {
    g.warn_unsupported_arg(id, "alternative")?;
    let this = g.sql_key(id, "this")?;
    let from = g.sql_key(id, "from_")?;
    let set = g.expressions(id, Expressions::flat("expressions"))?;
    let where_ = g.sql_key(id, "where")?;
    let sql = format!("UPDATE {this}{from} SET {set}{where_}");
    g.prepend_ctes(id, sql)
}

// py: generators/teradata.py::TeradataGenerator.rangen_sql
fn rangen(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let expressions = g.expressions(id, Expressions::default())?;
    let each = match g.sql_key(id, "each")? {
        each if each.is_empty() => each,
        each => format!(" EACH {each}"),
    };
    Ok(format!("RANGE_N({this} BETWEEN {expressions}{each})"))
}

// py: generators/teradata.py::TeradataGenerator.createable_sql
fn createable(
    g: &mut Generator,
    id: NodeId,
    located: &mut Vec<(PropertiesLocation, NodeId)>,
) -> Sql {
    let kind = g.sql_key(id, "kind")?.to_uppercase();
    let properties = g.ast.child(id, "properties");
    if kind == "TABLE"
        && let Some(properties) = properties
    {
        let post_name: Vec<NodeId> = g
            .locate_properties(properties)?
            .into_iter()
            .filter(|(location, _)| *location == PropertiesLocation::PostName)
            .map(|(_, node)| node)
            .collect();
        if !post_name.is_empty()
            && let Some(schema) = g.ast.child(id, "this")
        {
            let name = g.sql_key(schema, "this")?;
            let detached = g.detached_properties(post_name, None);
            let properties = g.properties(detached, ",", ", ", false)?;
            let columns = g.schema_columns_sql(schema)?;
            return Ok(format!("{name}{properties}{}{columns}", g.sep(" ")));
        }
    }
    g.createable_sql_base(id, located)
}

// py: generators/teradata.py::TeradataGenerator.extract_sql
fn extract(g: &mut Generator, id: NodeId) -> Sql {
    if !g.sql_key(id, "this")?.eq_ignore_ascii_case("QUARTER") {
        return g.extract_sql(id);
    }
    let value = g.ast.get(id, "expression").clone();
    let format = g.ast.string("Q");
    let to_char = g.ast.var(Name::Str("to_char"))?;
    let name = g.ast.name(to_char).to_owned();
    let call = helpers::anonymous(&mut g.ast, &name, vec![value, format.into()].into());
    let cast = g.ast.cast(call, &Value::DType(DType::INT), &[], true)?;
    g.sql(cast)
}

// py: generators/teradata.py::TeradataGenerator.interval_sql
fn interval(g: &mut Generator, id: NodeId) -> Sql {
    let unit = g.ast.text(id, "unit").to_owned();
    let multiplier = if unit.starts_with("WEEK") {
        7
    } else if unit.starts_with("QUARTER") {
        90
    } else {
        return g.interval_sql(id);
    };
    let this = g.ast.get(id, "this").clone();
    let day = g.ast.var(Name::Str("DAY"))?;
    let days = g
        .ast
        .create(Kind::Interval, [("this", this), ("unit", day.into())]);
    Ok(format!("({multiplier} * {})", g.interval_sql(days)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    // sqlglot crashes on a NaN; an exponent beyond the port's limit is refused
    #[test]
    fn a_percent_without_a_fraction_is_refused() {
        assert_eq!(hundredth("NaN"), None);
        assert_eq!(hundredth("1e1001"), None);
    }
}
