//! Port of `sqlglot/generators/spark.py`.

use super::GeneratorPort;
use super::hive::{func_of, value};
use super::spark2::{self, temporary_storage_provider, version_at_least};
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::errors::SqlglotError;
use crate::expressions::{Convert, Name};
use crate::generator::{Expressions, Generator, Sql, SqlFn};
use crate::not_ported;
use crate::transforms;

pub const PORT: GeneratorPort = GeneratorPort {
    method,
    transform,
    ..GeneratorPort::NONE
};

// py: generators/spark.py::_normalize_partition
fn normalize_partition(ast: &mut Ast, item: &Value) -> Result<Value, SqlglotError> {
    let name = match item {
        Value::Str(name) => name.clone(),
        Value::Node(id) if ast.is(*id, Kind::Literal) => ast.name(*id).to_owned(),
        other => return Ok(other.clone()),
    };
    Ok(ast.to_identifier(Name::Str(&name), None, true)?.into())
}

// py: generators/spark.py::_dateadd_sql
fn date_add_sql(g: &mut Generator, id: NodeId) -> Sql {
    let is_ts_or_ds = g.ast.is(id, Kind::TsOrDsAdd);
    if !g.flag(id, "unit") || (is_ts_or_ds && g.ast.text(id, "unit").to_uppercase() == "DAY") {
        // Coming from Hive/Spark2 DATE_ADD or roundtripping the 2-arg version of Spark3/DB
        return func_of(g, id, "DATE_ADD", &["this", "expression"]);
    }
    let unit = helpers::unit_to_var(&mut g.ast, id, "DAY");
    let args = [unit.into(), value(g, id, "expression"), value(g, id, "this")];
    let mut this = g.func("DATE_ADD", &args)?;
    if is_ts_or_ds {
        // The 3 arg version of DATE_ADD produces a timestamp in Spark3/DB
        let return_type = g.ast.return_type(id)?;
        if !g
            .ast
            .is_type(return_type, &[DType::TIMESTAMP, DType::DATETIME])
        {
            let to = g.sql(return_type)?;
            this = format!("CAST({this} AS {to})");
        }
    }
    Ok(this)
}

// py: generators/spark.py::SparkGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::ArrayConstructCompact => |g, id| {
            let items = g.ast.expressions(id).to_vec();
            let array = g.func("ARRAY", &items)?;
            g.func("ARRAY_COMPACT", &[array.into()])
        },
        Kind::ArrayAppend => |g, id| helpers::array_append_sql(g, id, "ARRAY_APPEND", false),
        Kind::ArrayPrepend => |g, id| helpers::array_append_sql(g, id, "ARRAY_PREPEND", false),
        Kind::Create => |g, id| {
            let steps: [transforms::Transform; 3] = [
                transforms::remove_unique_constraints,
                |ast, id| {
                    transforms::ctas_with_tmp_tables_to_create_tmp_view(
                        ast,
                        id,
                        temporary_storage_provider,
                    )
                },
                transforms::move_partitioned_by_to_schema_columns,
            ];
            transforms::preprocess(g, id, &steps, None)
        },
        Kind::DatetimeAdd
        | Kind::DatetimeSub
        | Kind::TimeAdd
        | Kind::TimeSub
        | Kind::TimestampSub => {
            |g, id| helpers::date_delta_to_binary_interval_op(g, id, false)
        }
        Kind::PartitionedByProperty => |g, id| {
            let Some(schema) = g.ast.child(id, "this") else {
                return Err(not_ported("PARTITIONED BY without a list"));
            };
            let mut sqls = Vec::new();
            for item in g.ast.expressions(schema).to_vec() {
                let item = normalize_partition(&mut g.ast, &item)?;
                sqls.push(g.sql_value(&item)?);
            }
            let list: Vec<Value> = sqls.into_iter().map(Value::Str).collect();
            let holder = g.ast.create(Kind::Tuple, []);
            g.ast.set(holder, "expressions", Value::List(list));
            let args = Expressions {
                skip_first: true,
                ..Expressions::default()
            };
            let list = g.expressions(holder, args)?;
            Ok(format!("PARTITIONED BY {}", g.wrap_sql(&list)))
        },
        Kind::StabilityProperty => |g, id| {
            Ok(match g.ast.name(id) == "IMMUTABLE" {
                true => "DETERMINISTIC",
                false => "NOT DETERMINISTIC",
            }
            .to_owned())
        },
        Kind::TsOrDsAdd | Kind::TimestampAdd => date_add_sql,
        Kind::DatetimeDiff | Kind::TimestampDiff => helpers::timestampdiff_sql,
        Kind::TryCast => |g, id| match g.flag(id, "safe") {
            true => g.trycast_sql(id),
            false => g.cast_sql(id, None),
        },
        _ => return None,
    })
}

fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::DateAdd | Kind::DateSub => dateadd_sql,
        Kind::GroupConcat => groupconcat_sql,
        Kind::Bracket => bracket_sql,
        Kind::ComputedColumnConstraint => |g, id| {
            Ok(format!(
                "GENERATED ALWAYS AS ({})",
                g.sql_key(id, "this")?
            ))
        },
        Kind::AnyValue => Generator::function_fallback_sql,
        Kind::DateDiff => datediff_sql,
        Kind::Placeholder => |g, id| match g.flag(id, "widget") {
            true => Ok(format!("{{{}}}", g.ast.name(id))),
            false => g.placeholder_sql(id),
        },
        Kind::ReadParquet => readparquet_sql,
        // `Generator.ignorenulls_sql`, past Hive's override
        Kind::IgnoreNulls => Generator::nulls_sql,
        // py: generators/spark.py::SparkGenerator.arrayinsert_sql
        Kind::ArrayInsert => |g, id| g.arrayinsert_sql(id, 1),
        Kind::IfBlock => ifblock_sql,
        _ => return None,
    })
}

// py: generators/spark.py::SparkGenerator.dateadd_sql
fn dateadd_sql(g: &mut Generator, id: NodeId) -> Sql {
    let unit = g.ast.text(id, "unit").to_uppercase();
    if !matches!(
        unit.as_str(),
        "HOUR" | "MINUTE" | "SECOND" | "MILLISECOND" | "MICROSECOND"
    ) {
        return spark2::dateadd_sql(g, id);
    }
    let unit = helpers::unit_to_var(&mut g.ast, id, "DAY");
    let mut amount = value(g, id, "expression");
    if g.ast.is(id, Kind::DateSub)
        && let Some(node) = amount.as_node()
    {
        amount = g.ast.neg(node).into();
    }
    let this = value(g, id, "this");
    g.func("TIMESTAMPADD", &[unit.into(), amount, this])
}

// py: generators/spark.py::SparkGenerator.groupconcat_sql
fn groupconcat_sql(g: &mut Generator, id: NodeId) -> Sql {
    let native = |g: &mut Generator| helpers::groupconcat_sql(g, id, Default::default());
    if g.flags
        .listagg_min_version
        .is_some_and(|min| version_at_least(g, min))
    {
        return native(g);
    }
    let this = g.ast.child(id, "this");
    let windowed = g.ast[id].parent.is_some_and(|parent| {
        g.ast.is_any(parent, &[Kind::Filter, Kind::Window]) && g.ast[id].arg_key == Some("this")
    });
    if windowed || this.is_some_and(|this| g.ast.is(this, Kind::Limit)) {
        g.unsupported("Cannot emulate LISTAGG with LIMIT, FILTER or OVER")?;
        return native(g);
    }
    let values = match this.filter(|&this| g.ast.is(this, Kind::Order)) {
        Some(order) => {
            let item = g.ast.child(order, "this");
            let distinct = item.is_some_and(|item| g.ast.is(item, Kind::Distinct));
            let keys = g.ast.expressions(order);
            let key = keys.first().and_then(Value::as_node);
            let single = keys.len() == 1 && !distinct;
            let (true, Some(item), Some(key)) = (single, item, key) else {
                g.unsupported(
                    "Cannot emulate ordered LISTAGG with multiple sort keys or DISTINCT",
                )?;
                return native(g);
            };
            sorted_values(g, item, key)?
        }
        None => g.ast.create(Kind::ArrayAgg, [("this", this.into())]),
    };
    let mut values = values;
    if !g.flag(id, "empty_string_on_empty") {
        let empty = g.ast.create(Kind::Array, []);
        values = g.ast.create(
            Kind::Nullif,
            [("this", values.into()), ("expression", empty.into())],
        );
    }
    let mut separator = match g.ast.child(id, "separator") {
        Some(separator) => separator,
        None => g.ast.string(","),
    };
    if g.flag(id, "null_separator_is_empty") && !g.ast.is_string(separator) {
        let empty = g.ast.string("");
        separator = g.ast.create(
            Kind::Coalesce,
            [("this", separator.into()), ("expressions", vec![empty].into())],
        );
    }
    g.func("ARRAY_JOIN", &[values.into(), separator.into()])
}

/// `SORT_ARRAY(ARRAY_AGG(STRUCT(..)), asc).value`, the ordered emulation of `LISTAGG`.
fn sorted_values(g: &mut Generator, item: NodeId, key: NodeId) -> Result<NodeId, SqlglotError> {
    let asc = !g.flag(key, "desc");
    let nulls_first = g.flag(key, "nulls_first");
    let Some(sort_key) = g.ast.child(key, "this") else {
        return Err(not_ported("LISTAGG with an empty sort key"));
    };
    let aliased_key = g
        .ast
        .alias_(sort_key, Some(Name::Str("sort_key")), None, None, true)?;
    let aliased_value = g
        .ast
        .alias_(item, Some(Name::Str("value")), None, None, true)?;
    let mut fields = vec![aliased_key, aliased_value];
    if nulls_first != asc {
        // SORT_ARRAY treats NULL as the smallest key within a struct.
        let copy = g.ast.copy(sort_key);
        fields.insert(0, g.ast.is_(copy, &Convert::Null));
    }
    let copy = g.ast.copy(item);
    let condition = g.ast.is_(copy, &Convert::Null);
    let null = g.ast.create(Kind::Null, []);
    let record = g
        .ast
        .create(Kind::Struct, [("expressions", fields.into())]);
    let row = g.ast.create(
        Kind::If,
        [
            ("this", condition.into()),
            ("true", null.into()),
            ("false", record.into()),
        ],
    );
    let rows = g.ast.create(Kind::ArrayAgg, [("this", row.into())]);
    // `exp.func("SORT_ARRAY", ..)` runs `build_sort_array`
    let direction = g.ast.create(Kind::Boolean, [("this", asc.into())]);
    let nulls_first = g.ast.create(Kind::Boolean, [("this", asc.into())]);
    let sorted = g.ast.create(
        Kind::ArraySort,
        [
            ("this", rows.into()),
            ("asc", direction.into()),
            ("nulls_first", nulls_first.into()),
        ],
    );
    let name = g.ast.to_identifier(Name::Str("value"), None, true)?;
    Ok(g.ast.create(
        Kind::Dot,
        [("this", sorted.into()), ("expression", name.into())],
    ))
}

// py: generators/spark.py::SparkGenerator.bracket_sql
fn bracket_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "safe") {
        let keys = g.bracket_offset_expressions(id, Some(1))?;
        let key: Value = keys.first().copied().into();
        let this = value(g, id, "this");
        return g.func("TRY_ELEMENT_AT", &[this, key]);
    }
    spark2::bracket_sql(g, id)
}

// py: generators/spark.py::SparkGenerator.datediff_sql
fn datediff_sql(g: &mut Generator, id: NodeId) -> Sql {
    let end = g.sql_key(id, "this")?;
    let start = g.sql_key(id, "expression")?;
    if g.flag(id, "unit") {
        let unit = helpers::unit_to_var(&mut g.ast, id, "DAY");
        return g.func("DATEDIFF", &[unit.into(), start.into(), end.into()]);
    }
    g.func("DATEDIFF", &[end.into(), start.into()])
}

// py: generators/spark.py::SparkGenerator.readparquet_sql
fn readparquet_sql(g: &mut Generator, id: NodeId) -> Sql {
    let files = g.ast.expressions(id);
    let file = files.first().and_then(Value::as_node);
    let (1, Some(file)) = (files.len(), file) else {
        g.unsupported("READ_PARQUET with multiple arguments is not supported")?;
        return Ok(String::new());
    };
    Ok(format!("parquet.`{}`", g.ast.name(file)))
}

// py: generators/spark.py::SparkGenerator.ifblock_sql
fn ifblock_sql(g: &mut Generator, id: NodeId) -> Sql {
    let object = g
        .ast
        .child(id, "this")
        .filter(|&condition| g.ast.is(condition, Kind::Not))
        .and_then(|not| g.ast.child(not, "this"))
        .filter(|&inner| {
            g.ast.is(inner, Kind::Is)
                && g.ast
                    .child(inner, "expression")
                    .is_some_and(|null| g.ast.is(null, Kind::Null))
        })
        .and_then(|inner| g.ast.child(inner, "this"))
        .filter(|&object| g.ast.is(object, Kind::ObjectId));
    if let Some(object) = object {
        let table = g
            .ast
            .child(object, "expression")
            .is_none_or(|kind| g.ast.name(kind).to_uppercase() == "U");
        let drop = g
            .ast
            .child(id, "true")
            .filter(|&block| table && g.ast.is(block, Kind::Block))
            .and_then(|block| g.ast.expressions(block).first().and_then(Value::as_node))
            .filter(|&drop| g.ast.is(drop, Kind::Drop));
        if let Some(drop) = drop {
            g.ast.set(drop, "exists", true);
            return g.sql(drop);
        }
    }
    g.unsupported("Unsupported If block syntax")?;
    Ok(String::new())
}
