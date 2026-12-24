//! Port of `sqlglot/generators/mysql.py`.

use super::GeneratorPort;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::{GeneratorClass, PropertiesLocation, helpers};
use crate::errors::SqlglotError;
use crate::expressions::Name;
use crate::generator::{Expressions, Generator, GeneratorHooks, Sql, SqlFn};

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &["locate_properties"],
    hooks,
    method,
    transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.expr.cast_sql = cast_sql;
    hooks.query.locate_properties = locate_properties;
}

fn is_a(g: &Generator, classes: &[GeneratorClass]) -> bool {
    g.class.lineage().iter().any(|c| classes.contains(c))
}

fn value(g: &Generator, id: NodeId, key: &str) -> Value {
    g.ast.get(id, key).clone()
}

// py: generators/mysql.py::MySQLGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Chr => |g, id| g.chr_sql_named(id, "CHAR"),
        Kind::CurrentDate => helpers::no_paren_current_date_sql,
        Kind::DateDiff => |g, id| {
            let to_sql: fn(&mut Generator, NodeId) -> Sql = |g, id| {
                let args = [value(g, id, "this"), value(g, id, "expression")];
                g.func("DATEDIFF", &args)
            };
            helpers::remove_ts_or_ds_to_date(g, id, Some(to_sql), &["this", "expression"])
        },
        Kind::DateAdd | Kind::TsOrDsAdd => |g, id| date_add_sql(g, id, "ADD"),
        Kind::DateSub => |g, id| date_add_sql(g, id, "SUB"),
        Kind::DateStrToDate => helpers::datestrtodate_sql,
        Kind::DateTrunc => date_trunc_sql,
        Kind::Day | Kind::Month | Kind::Week | Kind::Year => {
            |g, id| helpers::remove_ts_or_ds_to_date(g, id, None, &["this"])
        }
        Kind::DayOfMonth => |g, id| renamed_date(g, id, "DAYOFMONTH"),
        Kind::DayOfYear => |g, id| renamed_date(g, id, "DAYOFYEAR"),
        Kind::WeekOfYear => |g, id| renamed_date(g, id, "WEEKOFYEAR"),
        Kind::DayOfWeek => |g, id| {
            let to_sql: fn(&mut Generator, NodeId) -> Sql = |g, id| {
                if g.flag(id, "zero_based") {
                    return Err(crate::not_ported("generator.py::Generator.dayofweek_sql"));
                }
                let args = [value(g, id, "this")];
                g.func("DAYOFWEEK", &args)
            };
            helpers::remove_ts_or_ds_to_date(g, id, Some(to_sql), &["this"])
        },
        Kind::GroupConcat => |g, id| {
            let this = g.sql_key(id, "this")?;
            let mut separator = g.sql_key(id, "separator")?;
            if separator.is_empty() {
                separator = "','".to_owned();
            }
            Ok(format!("GROUP_CONCAT({this} SEPARATOR {separator})"))
        },
        Kind::ILike => helpers::no_ilike_sql,
        Kind::If => |g, id| helpers::if_sql(g, id, "IF", "NULL".into()),
        Kind::JSONExtractScalar => |g, id| helpers::arrow_json_extract_sql(g, id, None),
        Kind::Length => helpers::length_or_char_length_sql,
        Kind::Max => helpers::max_or_greatest,
        Kind::Min => helpers::min_or_least,
        Kind::NullSafeEQ => |g, id| g.binary(id, "<=>"),
        Kind::NullSafeNEQ => |g, id| Ok(format!("NOT {}", g.binary(id, "<=>")?)),
        Kind::PercentileCont | Kind::PercentileDisc => |g, id| {
            let name = g.ast[id].kind.info().sql_names.first().copied();
            g.unsupported(&format!("MySQL does not support {}", name.unwrap_or("")))?;
            g.function_fallback_sql(id)
        },
        Kind::Pivot => helpers::no_pivot_sql,
        Kind::StrPosition => |g, id| {
            let options = helpers::StrPosition {
                func_name: "LOCATE",
                supports_position: true,
                supports_occurrence: false,
                use_ansi_position: true,
            };
            helpers::strposition_sql(g, id, options)
        },
        Kind::StrToDate | Kind::StrToTime => str_to_date_sql,
        Kind::SessionUser => |_, _| Ok("SESSION_USER()".to_owned()),
        Kind::TableSample => helpers::no_tablesample_sql,
        Kind::TimestampAdd => |g, id| helpers::date_add_interval_sql(g, id, "DATE", "ADD"),
        Kind::TimestampDiff => |g, id| {
            let unit = helpers::unit_to_var(&mut g.ast, id, "DAY");
            let args = [unit.into(), value(g, id, "expression"), value(g, id, "this")];
            g.func("TIMESTAMPDIFF", &args)
        },
        Kind::TimestampSub => |g, id| helpers::date_add_interval_sql(g, id, "DATE", "SUB"),
        Kind::TimeStrToTime => |g, id| {
            let precision = !g.flag(id, "zone");
            helpers::timestrtotime_sql(g, id, precision)
        },
        Kind::TimeToStr => |g, id| {
            let to_sql: fn(&mut Generator, NodeId) -> Sql = |g, id| {
                let format = helpers::generator_format_time(g, id)?;
                let args = [value(g, id, "this"), format.into()];
                g.func("DATE_FORMAT", &args)
            };
            helpers::remove_ts_or_ds_to_date(g, id, Some(to_sql), &["this"])
        },
        Kind::Trim => |g, id| helpers::trim_sql(g, id, ""),
        Kind::Trunc => |g, id| {
            let decimals = match g.ast.child(id, "decimals") {
                Some(decimals) => decimals,
                None => g.ast.number("0"),
            };
            let args = [value(g, id, "this"), decimals.into()];
            g.func("TRUNCATE", &args)
        },
        Kind::TryCast => helpers::no_trycast_sql,
        Kind::TsOrDsDiff => |g, id| {
            let args = [value(g, id, "this"), value(g, id, "expression")];
            g.func("DATEDIFF", &args)
        },
        Kind::TsOrDsToDate => |g, id| {
            if g.flag(id, "format") {
                return str_to_date_sql(g, id);
            }
            let args = [value(g, id, "this")];
            g.func("DATE", &args)
        },
        Kind::Unicode => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("ORD(CONVERT({this} USING utf32))"))
        },
        Kind::UnixToTime => unix_to_time_sql,
        _ => return None,
    })
}

fn renamed_date(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    helpers::remove_ts_or_ds_to_date(g, id, None, &["this"]).and_then(|_| {
        // `remove_ts_or_ds_to_date` has rewritten the argument in place
        helpers::rename_func(g, id, name)
    })
}

// py: generators/mysql.py::MySQLGenerator
fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Cast => |g, id| g.cast_sql(id, None),
        Kind::MakeInterval => make_interval_sql,
        Kind::ComputedColumnConstraint => computedcolumnconstraint_sql,
        Kind::Array => |g, id| unsupported_fallback(g, id, "Arrays are not supported by MySQL"),
        Kind::ArrayContainsAll | Kind::ArrayContainedBy => {
            |g, id| unsupported_fallback(g, id, "Array operations are not supported by MySQL")
        }
        Kind::DPipe => |g, id| {
            let parts: Vec<Value> = g.ast.flatten(id, true).map(Value::Node).collect();
            g.func("CONCAT", &parts)
        },
        Kind::Extract => extract_sql,
        Kind::DataType => datatype_sql,
        Kind::JSONArrayContains => |g, id| {
            let this = g.sql_key(id, "this")?;
            let expression = g.sql_key(id, "expression")?;
            Ok(format!("{this} MEMBER OF({expression})"))
        },
        Kind::Show => show_sql,
        Kind::AlterRename => |g, id| g.alterrename_sql(id, false),
        Kind::AlterColumn => altercolumn_sql,
        Kind::TimestampTrunc => timestamptrunc_sql,
        Kind::ConvertTimezone => |g, id| {
            let args = ["timestamp", "source_tz", "target_tz"].map(|key| value(g, id, key));
            g.func("CONVERT_TZ", &args)
        },
        Kind::AtTimeZone => |g, id| {
            g.unsupported("AT TIME ZONE is not supported by MySQL")?;
            g.sql_key(id, "this")
        },
        Kind::IsAscii => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("REGEXP_LIKE({this}, '^[[:ascii:]]*$')"))
        },
        Kind::IgnoreNulls => |g, id| {
            g.unsupported("MySQL does not support IGNORE NULLS.")?;
            g.sql_key(id, "this")
        },
        Kind::CurrentSchema => |g, id| {
            helpers::unsupported_args(g, id, &["this"])?;
            g.func("SCHEMA", &[])
        },
        Kind::Partition => partition_sql,
        Kind::PartitionByRangeProperty => |g, id| partition_by_sql(g, id, "RANGE"),
        Kind::PartitionByListProperty => |g, id| partition_by_sql(g, id, "LIST"),
        Kind::PartitionList => |g, id| partition_values_sql(g, id, "IN"),
        Kind::PartitionRange => |g, id| partition_values_sql(g, id, "LESS THAN"),
        _ => return None,
    })
}

fn unsupported_fallback(g: &mut Generator, id: NodeId, message: &str) -> Sql {
    g.unsupported(message)?;
    g.function_fallback_sql(id)
}

// py: generators/mysql.py::_date_trunc_sql
fn date_trunc_sql(g: &mut Generator, id: NodeId) -> Sql {
    let expr = g.sql_key(id, "this")?;
    let unit = match g.ast.child(id, "unit") {
        Some(unit) if g.ast.is(unit, Kind::WeekStart) => {
            helpers::weekstart_name(g, unit)?.to_owned()
        }
        _ => g.ast.text(id, "unit").to_uppercase(),
    };
    let (concat, format) = match unit.as_str() {
        "WEEK" => (
            format!("CONCAT(YEAR({expr}), ' ', WEEK({expr}, 1), ' 1')"),
            "%Y %u %w",
        ),
        "MONTH" => (
            format!("CONCAT(YEAR({expr}), ' ', MONTH({expr}), ' 1')"),
            "%Y %c %e",
        ),
        "QUARTER" => (
            format!("CONCAT(YEAR({expr}), ' ', QUARTER({expr}) * 3 - 2, ' 1')"),
            "%Y %c %e",
        ),
        "YEAR" => (format!("CONCAT(YEAR({expr}), ' 1 1')"), "%Y %c %e"),
        _ => {
            if unit != "DAY" {
                g.unsupported(&format!("Unexpected interval unit: {unit}"))?;
            }
            return g.func("DATE", &[expr.into()]);
        }
    };
    g.func("STR_TO_DATE", &[concat.into(), format!("'{format}'").into()])
}

// py: generators/mysql.py::_str_to_date_sql
fn str_to_date_sql(g: &mut Generator, id: NodeId) -> Sql {
    let format = helpers::generator_format_time(g, id)?;
    let args = [value(g, id, "this"), format.into()];
    g.func("STR_TO_DATE", &args)
}

// py: generators/mysql.py::_unix_to_time_sql
fn unix_to_time_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut timestamp = value(g, id, "this");
    if let Some(scale) = g.ast.child(id, "scale")
        && !(g.ast.is_number(scale) && g.ast.name(scale) == "0")
    {
        let ten = g.ast.number("10");
        let pow = g.ast.create(
            Kind::Pow,
            [("this", ten.into()), ("expression", scale.into())],
        );
        let div = g.ast.create(
            Kind::Div,
            [("this", timestamp), ("expression", pow.into())],
        );
        timestamp = div.into();
    }
    let format = helpers::generator_format_time(g, id)?;
    g.func("FROM_UNIXTIME", &[timestamp, format.into()])
}

// py: generators/mysql.py::date_add_sql
pub(super) fn date_add_sql(g: &mut Generator, id: NodeId, kind: &str) -> Sql {
    let unit = helpers::unit_to_var(&mut g.ast, id, "DAY");
    let expression = value(g, id, "expression");
    let interval = g.ast.create(
        Kind::Interval,
        [("this", expression), ("unit", unit.into())],
    );
    let args = [value(g, id, "this"), interval.into()];
    g.func(&format!("DATE_{kind}"), &args)
}

// py: generators/mysql.py::MySQLGenerator.makeinterval_sql
fn make_interval_sql(g: &mut Generator, id: NodeId) -> Sql {
    let args: Vec<(String, Value)> = g.ast[id]
        .args
        .iter()
        .map(|(key, value)| (key.to_string(), value.clone()))
        .collect();
    let mut intervals = Vec::new();
    for (key, argument) in args {
        let Some(mut node) = argument.as_node() else {
            continue;
        };
        let mut unit = key;
        if g.ast.is(node, Kind::Kwarg) {
            let name = g.ast.child(node, "this");
            let name = name.map_or_else(String::new, |this| g.ast.name(this).to_lowercase());
            unit = match name.as_str() {
                "years" => "year",
                "months" => "month",
                "weeks" => "week",
                "days" => "day",
                "hours" => "hour",
                "minutes" | "mins" => "minute",
                "seconds" | "secs" => "second",
                other => other,
            }
            .to_owned();
            let Some(inner) = g.ast.child(node, "expression") else {
                continue;
            };
            node = inner;
        }
        let this = g.ast.copy(node);
        let unit = g.ast.var(Name::Str(&unit.to_uppercase()))?;
        intervals.push(
            g.ast
                .create(Kind::Interval, [("this", this.into()), ("unit", unit.into())]),
        );
    }
    if intervals.is_empty() {
        return g.function_fallback_sql(id);
    }
    let subtracted = g.ast[id].parent.is_some_and(|parent| {
        g.ast.is(parent, Kind::Sub) && g.ast.child(parent, "expression") == Some(id)
    });
    let separator = if subtracted { " - " } else { " + " };
    let parts = intervals
        .into_iter()
        .map(|interval| g.sql(interval))
        .collect::<Result<Vec<_>, SqlglotError>>()?;
    Ok(parts.join(separator))
}

// py: generators/mysql.py::MySQLGenerator.locate_properties
fn locate_properties(
    g: &mut Generator,
    id: NodeId,
) -> Result<Vec<(PropertiesLocation, NodeId)>, SqlglotError> {
    let mut located = g.locate_properties_base(id)?;
    let view = g.ast[id].parent.is_some_and(|create| {
        g.ast.is(create, Kind::Create) && g.ast.text(create, "kind").to_uppercase() == "VIEW"
    });
    let found = located.iter().position(|&(location, item)| {
        location == PropertiesLocation::PostSchema && g.ast.is(item, Kind::SqlSecurityProperty)
    });
    if view && let Some(index) = found {
        let (_, item) = located.remove(index);
        let location = match is_a(g, &[GeneratorClass::StarRocks]) {
            true => PropertiesLocation::PostSchema,
            false => PropertiesLocation::PostCreate,
        };
        located.push((location, item));
    }
    Ok(located)
}

// py: generators/mysql.py::MySQLGenerator.computedcolumnconstraint_sql
fn computedcolumnconstraint_sql(g: &mut Generator, id: NodeId) -> Sql {
    let persisted = match g.flag(id, "persisted") {
        true => "STORED",
        false => "VIRTUAL",
    };
    let this = match g.ast.child(id, "this") {
        Some(this) => {
            let inner = g.ast.unnest(this);
            g.sql(inner)?
        }
        None => String::new(),
    };
    Ok(format!("GENERATED ALWAYS AS ({this}) {persisted}"))
}

// py: generators/mysql.py::MySQLGenerator.extract_sql
fn extract_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.name(id).to_lowercase() == "epoch" {
        let args = [value(g, id, "expression")];
        return g.func("UNIX_TIMESTAMP", &args);
    }
    g.extract_sql(id)
}

const UNSIGNED_TYPES: [DType; 7] = [
    DType::UBIGINT,
    DType::UINT,
    DType::UMEDIUMINT,
    DType::USMALLINT,
    DType::UTINYINT,
    DType::UDECIMAL,
    DType::UDOUBLE,
];

// py: generators/mysql.py::MySQLGenerator.datatype_sql
pub(super) fn datatype_sql(g: &mut Generator, id: NodeId) -> Sql {
    // `VARCHAR_REQUIRES_SIZE`
    let sized = !is_a(g, &[GeneratorClass::Doris, GeneratorClass::StarRocks]);
    if sized && g.ast.is_type(id, &[DType::VARCHAR]) && g.ast.expressions(id).is_empty() {
        return Ok("TEXT".to_owned());
    }
    // https://dev.mysql.com/doc/refman/8.0/en/numeric-type-syntax.html
    let dtype = g.ast.this(id).as_dtype();
    let mut result = g.datatype_sql(id)?;
    if dtype.is_some_and(|dtype| UNSIGNED_TYPES.contains(&dtype)) {
        result.push_str(" UNSIGNED");
    }
    Ok(result)
}

// py: generators/mysql.py::MySQLGenerator.CAST_MAPPING
fn cast_mapping(dtype: DType) -> Option<&'static str> {
    use DType::*;
    Some(match dtype {
        LONGTEXT | LONGBLOB | MEDIUMBLOB | MEDIUMTEXT | TEXT | TINYBLOB | TINYTEXT | VARCHAR => {
            "CHAR"
        }
        BIGINT | BOOLEAN | INT | SMALLINT | TINYINT | MEDIUMINT => "SIGNED",
        UBIGINT => "UNSIGNED",
        _ => return None,
    })
}

// py: generators/mysql.py::MySQLGenerator.cast_sql
fn cast_sql(g: &mut Generator, id: NodeId, safe_prefix: Option<&str>) -> Sql {
    let to = g.ast.child(id, "to");
    if let Some(to) = to
        && let Some(dtype) = g.ast.this(to).as_dtype()
    {
        // `TIMESTAMP_FUNC_TYPES`
        if matches!(dtype, DType::TIMESTAMPTZ | DType::TIMESTAMPLTZ)
            && !is_a(g, &[GeneratorClass::Doris])
        {
            let args = [value(g, id, "this")];
            return g.func("TIMESTAMP", &args);
        }
        if !is_a(g, &[GeneratorClass::Doris, GeneratorClass::StarRocks])
            && let Some(name) = cast_mapping(dtype)
        {
            g.ast.set(to, "this", name);
        }
    }
    g.cast_sql_base(id, safe_prefix)
}

// py: generators/mysql.py::MySQLGenerator._prefixed_sql
fn prefixed(g: &mut Generator, prefix: &str, id: NodeId, key: &str) -> Sql {
    let sql = g.sql_key(id, key)?;
    Ok(match sql.is_empty() {
        true => sql,
        false => format!(" {prefix} {sql}"),
    })
}

// py: generators/mysql.py::MySQLGenerator._oldstyle_limit_sql
fn oldstyle_limit_sql(g: &mut Generator, id: NodeId) -> Sql {
    let limit = g.sql_key(id, "limit")?;
    let offset = g.sql_key(id, "offset")?;
    Ok(match (limit.is_empty(), offset.is_empty()) {
        (true, _) => limit,
        (false, true) => format!(" LIMIT {limit}"),
        (false, false) => format!(" LIMIT {offset}, {limit}"),
    })
}

fn word(set: bool, word: &'static str) -> &'static str {
    if set { word } else { "" }
}

// py: generators/mysql.py::MySQLGenerator.show_sql
pub(super) fn show_sql(g: &mut Generator, id: NodeId) -> Sql {
    let name = g.ast.name(id).to_owned();
    let full = word(g.flag(id, "full"), " FULL");
    let global = word(g.flag(id, "global_"), " GLOBAL");
    let mut target = g.sql_key(id, "target")?;

    // SHOW CREATE ... takes a possibly qualified name, it has no FROM clause
    let db_id = match name.starts_with("CREATE") {
        true => g.sql_key(id, "db")?,
        false => String::new(),
    };
    let db = if db_id.is_empty() {
        prefixed(g, "FROM", id, "db")?
    } else {
        target = format!("{db_id}.{target}");
        String::new()
    };

    if !target.is_empty() {
        target.insert(0, ' ');
    }
    let target = match name.as_str() {
        "COLUMNS" | "INDEX" => format!(" FROM{target}"),
        "GRANTS" => format!(" FOR{target}"),
        "LINKS" | "PARTITIONS" if !target.is_empty() => format!(" ON{target}"),
        "PROJECTIONS" if !target.is_empty() => format!(" ON TABLE{target}"),
        _ => target,
    };

    let like = prefixed(g, "LIKE", id, "like")?;
    let where_ = g.sql_key(id, "where")?;
    let mut types = g.expressions(
        id,
        Expressions {
            key: "types",
            ..Expressions::default()
        },
    )?;
    if !types.is_empty() {
        types.insert(0, ' ');
    }
    let query = prefixed(g, "FOR QUERY", id, "query")?;
    let (offset, limit) = if name == "PROFILE" {
        (
            prefixed(g, "OFFSET", id, "offset")?,
            prefixed(g, "LIMIT", id, "limit")?,
        )
    } else {
        (String::new(), oldstyle_limit_sql(g, id)?)
    };

    let log = prefixed(g, "IN", id, "log")?;
    let position = prefixed(g, "FROM", id, "position")?;
    let channel = prefixed(g, "FOR CHANNEL", id, "channel")?;
    let mutex_or_status = match name.as_str() {
        "ENGINE" if g.flag(id, "mutex") => " MUTEX",
        "ENGINE" => " STATUS",
        _ => "",
    };
    let for_table = prefixed(g, "FOR TABLE", id, "for_table")?;
    let for_group = prefixed(g, "FOR GROUP", id, "for_group")?;
    let for_user = prefixed(g, "FOR USER", id, "for_user")?;
    let for_role = prefixed(g, "FOR ROLE", id, "for_role")?;
    let into_outfile = prefixed(g, "INTO OUTFILE", id, "into_outfile")?;
    let json = word(g.flag(id, "json"), " JSON");

    Ok(format!(
        "SHOW{full}{global} {name}{json}{target}{for_table}{types}{db}{query}{log}{position}{channel}{mutex_or_status}{like}{where_}{offset}{limit}{for_group}{for_user}{for_role}{into_outfile}"
    ))
}

// py: generators/mysql.py::MySQLGenerator.altercolumn_sql
pub(super) fn altercolumn_sql(g: &mut Generator, id: NodeId) -> Sql {
    let dtype = g.sql_key(id, "dtype")?;
    if dtype.is_empty() {
        return g.altercolumn_sql(id);
    }
    if g.flag(id, "exists") {
        g.unsupported("ALTER COLUMN IF EXISTS is not supported by this dialect")?;
    }
    let this = g.sql_key(id, "this")?;
    let null = g.alter_column_null_constraint_sql(id)?;
    Ok(format!("MODIFY COLUMN {this} {dtype}{null}"))
}

// py: generators/mysql.py::MySQLGenerator.timestamptrunc_sql
fn timestamptrunc_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut unit = value(g, id, "unit");
    if let Some(node) = unit.as_node()
        && g.ast.is(node, Kind::WeekStart)
    {
        let name = helpers::weekstart_name(g, node)?;
        unit = g.ast.var(Name::Str(name))?.into();
    }

    // Pick an old-enough date to avoid negative timestamp diffs
    let start = "'0000-01-01 00:00:00'";

    // Source: https://stackoverflow.com/a/32955740
    let diff = g.ast.create(
        Kind::TimestampDiff,
        [
            ("this", value(g, id, "this")),
            ("expression", start.into()),
            ("unit", unit.clone()),
        ],
    );
    let interval = g
        .ast
        .create(Kind::Interval, [("this", diff.into()), ("unit", unit)]);
    let unit = helpers::unit_to_str(&mut g.ast, interval, "DAY");
    let amount = value(g, interval, "this");
    let date_add = g.ast.create(
        Kind::DateAdd,
        [
            ("this", start.into()),
            ("expression", amount),
            ("unit", unit.into()),
        ],
    );
    g.sql(date_add)
}

// py: generators/mysql.py::MySQLGenerator.partition_sql
fn partition_sql(g: &mut Generator, id: NodeId) -> Sql {
    let listed = g.ast[id].parent.is_some_and(|parent| {
        g.ast.is_any(
            parent,
            &[Kind::PartitionByRangeProperty, Kind::PartitionByListProperty],
        )
    });
    match listed {
        true => g.expressions(id, Expressions::flat("expressions")),
        false => g.partition_sql(id),
    }
}

// py: generators/mysql.py::MySQLGenerator._partition_by_sql
fn partition_by_sql(g: &mut Generator, id: NodeId, kind: &str) -> Sql {
    let partitions = g.expressions(id, Expressions::flat("partition_expressions"))?;
    let create = g.expressions(id, Expressions::flat("create_expressions"))?;
    Ok(format!("PARTITION BY {kind} ({partitions}) ({create})"))
}

// py: generators/mysql.py::MySQLGenerator.partitionlist_sql
// py: generators/mysql.py::MySQLGenerator.partitionrange_sql
fn partition_values_sql(g: &mut Generator, id: NodeId, relation: &str) -> Sql {
    let name = g.sql_key(id, "this")?;
    let values = g.expressions(id, Expressions::flat("expressions"))?;
    Ok(format!("PARTITION {name} VALUES {relation} ({values})"))
}
