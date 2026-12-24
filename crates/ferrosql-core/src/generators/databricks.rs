//! Port of `sqlglot/generators/databricks.py`.

use super::GeneratorPort;
use super::hive::{self, func_of, value};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::expressions::{Convert, Name};
use crate::generator::{Expressions, Generator, Sql, SqlFn};
use crate::not_ported;

pub const PORT: GeneratorPort = GeneratorPort {
    method,
    transform,
    ..GeneratorPort::NONE
};

const TIMESTAMP_TYPES: [DType; 6] = [
    DType::DATETIME,
    DType::TIME,
    DType::TIMESTAMP,
    DType::TIMESTAMPNTZ,
    DType::TIMESTAMPLTZ,
    DType::TIMESTAMPTZ,
];

fn date_delta(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    helpers::date_delta_sql(g, id, name, false)
}

// py: generators/databricks.py::DatabricksGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::CurrentPath => |_, _| Ok("CURRENT_PATH".to_owned()),
        Kind::CurrentVersion => |_, _| Ok("CURRENT_VERSION()".to_owned()),
        Kind::CurrentCatalog => |_, _| Ok("CURRENT_CATALOG()".to_owned()),
        Kind::DateAdd => |g, id| date_delta(g, id, "DATEADD"),
        Kind::DateDiff => |g, id| date_delta(g, id, "DATEDIFF"),
        Kind::DatetimeAdd => {
            |g, id| func_of(g, id, "TIMESTAMPADD", &["unit", "expression", "this"])
        }
        Kind::DatetimeSub => |g, id| {
            let unit = value(g, id, "unit");
            let minus = g.ast.number("-1");
            let amount = value(g, id, "expression");
            let negated = g
                .ast
                .create(Kind::Mul, [("this", amount), ("expression", minus.into())]);
            let this = value(g, id, "this");
            g.func("TIMESTAMPADD", &[unit, negated.into(), this])
        },
        Kind::DatetimeTrunc => {
            |g, id| helpers::timestamptrunc_sql(g, id, "DATE_TRUNC", false)
        }
        Kind::JSONExtract => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("{this}:{}", g.sql_key(id, "expression")?))
        },
        Kind::JSONPathRoot => |g, id| {
            let scalar = g.ast[id]
                .parent
                .and_then(|path| g.ast[path].parent)
                .is_some_and(|outer| g.ast.is(outer, Kind::JSONExtractScalar));
            Ok(if scalar { "$" } else { "" }.to_owned())
        },
        Kind::ToChar => |g, id| {
            if !g.flag(id, "is_numeric") {
                return g.function_fallback_sql(id);
            }
            let this = value(g, id, "this");
            let to = g.ast.create(Kind::DataType, [("this", "STRING".into())]);
            let cast = g
                .ast
                .create(Kind::Cast, [("this", this), ("to", to.into())]);
            g.cast_sql(cast, None)
        },
        Kind::RegrAvgx | Kind::RegrSxx | Kind::RegrSyy => regr_sql,
        _ => return None,
    })
}

fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Unnest => unnest_sql,
        Kind::Lateral => lateral_sql,
        Kind::DataType => datatype_sql,
        Kind::Create => create_sql,
        Kind::ColumnDef => columndef_sql,
        Kind::TimeseriesKey => {
            |g, id| Ok(format!("{} TIMESERIES", g.sql_key(id, "this")?))
        }
        Kind::Uniform => uniform_sql,
        Kind::ClusterProperty => clusterproperty_sql,
        Kind::JSONPath => jsonpath_sql,
        _ => return None,
    })
}

// py: generators/databricks.py::DatabricksGenerator.unnest_sql
fn unnest_sql(g: &mut Generator, id: NodeId) -> Sql {
    let alias = g.ast.child(id, "alias");
    let offset = value(g, id, "offset");
    let items: Vec<NodeId> = g
        .ast
        .expressions(id)
        .iter()
        .filter_map(Value::as_node)
        .collect();
    let Some(&first) = items.first() else {
        return Err(not_ported("UNNEST without expressions"));
    };
    let multiple = items.len() > 1;
    let mut this = match multiple {
        true => g
            .ast
            .create(Kind::ArraysZip, [("expressions", items.into())]),
        false => first,
    };
    if g.ast.is(this, Kind::ExplodingGenerateSeries) {
        let args = ["start", "end", "step", "is_end_exclusive"]
            .map(|key| (key, value(g, this, key)));
        this = g.ast.create(Kind::GenerateSeries, args);
    }

    let table = if offset.truthy() {
        let offset = match offset
            .as_node()
            .filter(|&node| g.ast.is(node, Kind::Identifier))
        {
            Some(identifier) => identifier,
            None => g.ast.to_identifier(Name::Str("ordinality"), None, true)?,
        };
        let mut position = g
            .ast
            .column(Name::Str("pos"), [None, None, None], &[], None, true)?;
        if *g.ast.get(id, "offset_base") != Value::Int(0) {
            let cast = g.ast.cast(position, &DType::BIGINT.into(), g.flags.type_mapping, true)?;
            position = g
                .ast
                .binop(cast, Kind::Add, &Convert::Number("1"), false);
        }
        let star = g.ast.create(Kind::Star, []);
        let projection = match multiple {
            true => {
                let name = g.ast.to_identifier(Name::Str("col"), None, true)?;
                g.ast
                    .create(Kind::Column, [("this", star.into()), ("table", name.into())])
            }
            false => {
                let pos = g
                    .ast
                    .column(Name::Str("pos"), [None, None, None], &[], None, true)?;
                g.ast.set(star, "except_", vec![pos]);
                star
            }
        };
        let aliased = g
            .ast
            .alias_(position, Some(Name::Node(offset)), None, None, true)?;
        let exploded = g.ast.create(Kind::Posexplode, [("this", this.into())]);
        let source = g.ast.create(Kind::Table, [("this", exploded.into())]);
        let from = g.ast.create(Kind::From, [("this", source.into())]);
        let select = g.ast.create(
            Kind::Select,
            [
                ("expressions", vec![projection, aliased].into()),
                ("from_", from.into()),
            ],
        );
        if let Some(alias) = alias
            && !g.ast.get(alias, "columns").items().is_empty()
        {
            g.ast.append(alias, "columns", offset);
        }
        g.ast.create(Kind::Subquery, [("this", select.into())])
    } else {
        let kind = if multiple { Kind::Inline } else { Kind::Explode };
        let exploded = g.ast.create(kind, [("this", this.into())]);
        g.ast.create(Kind::Table, [("this", exploded.into())])
    };
    let mut table = table;

    if let Some(alias) = alias {
        if !g.ast.get(alias, "columns").items().is_empty() && !g.flag(alias, "this") {
            let name = g.next_name();
            let name = g.ast.to_identifier(Name::Str(&name), None, true)?;
            g.ast.set(alias, "this", name);
        }
        g.ast.set(table, "alias", alias);
    }
    if g.ast[id]
        .parent
        .is_some_and(|parent| g.ast.is(parent, Kind::Join))
    {
        table = g.ast.create(Kind::Lateral, [("this", table.into())]);
    }
    g.sql(table)
}

// py: generators/databricks.py::DatabricksGenerator.lateral_sql
fn lateral_sql(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(unnest) = g
        .ast
        .child(id, "this")
        .filter(|&this| g.ast.is(this, Kind::Unnest))
    {
        let alias = g.ast.child(id, "alias");
        if let Some(alias) = alias {
            g.ast.pop(alias);
        }
        g.ast.set(unnest, "alias", alias);
    }
    g.lateral_sql(id)
}

// py: generators/databricks.py::DatabricksGenerator.datatype_sql
fn datatype_sql(g: &mut Generator, id: NodeId) -> Sql {
    let timestamp = g
        .ast
        .this(id)
        .as_dtype()
        .is_some_and(|dtype| TIMESTAMP_TYPES.contains(&dtype));
    let param = g.ast.expressions(id).first().and_then(Value::as_node);
    if timestamp && let Some(mut param) = param {
        if g.ast.is(param, Kind::DataTypeParam)
            && let Some(inner) = g.ast.child(param, "this")
        {
            param = inner;
        }
        if g.ast.is_int(param)
            && !g
                .ast
                .name(param)
                .parse::<i64>()
                .is_ok_and(|precision| (6..=9).contains(&precision))
        {
            g.ast.set(id, "expressions", Value::None);
        }
    }
    hive::datatype_sql(g, id)
}

// py: generators/databricks.py::DatabricksGenerator.create_sql
fn create_sql(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(body) = g.ast.child(id, "expression")
        && !g.ast.is(body, Kind::Return)
        && g.ast.kind_name(id).as_deref() == Some("FUNCTION")
    {
        let returns: Vec<NodeId> = g
            .ast
            .find_all(id, &[Kind::ReturnsProperty], true)
            .collect();
        if returns.iter().any(|&node| g.flag(node, "is_table")) {
            let body = g.ast.copy(body);
            let wrapped = g.ast.create(Kind::Return, [("this", body.into())]);
            g.ast.set(id, "expression", wrapped);
        }
    }
    g.create_sql(id)
}

// py: generators/databricks.py::DatabricksGenerator.columndef_sql
fn columndef_sql(g: &mut Generator, id: NodeId) -> Sql {
    let identity = &[Kind::GeneratedAsIdentityColumnConstraint];
    if g.ast.find(id, identity, true).is_some()
        && let Some(kind) = g.ast.child(id, "kind")
        && g.ast.is(kind, Kind::DataType)
        && g.ast.this(kind).as_dtype().is_some_and(is_integer_type)
    {
        // only BIGINT generated identity constraints are supported
        let bigint = g.ast.data_type(DType::BIGINT);
        g.ast.set(id, "kind", bigint);
    }
    hive::columndef_sql(g, id)
}

/// `DataType.INTEGER_TYPES`.
fn is_integer_type(dtype: DType) -> bool {
    matches!(
        dtype,
        DType::BIGINT
            | DType::BIT
            | DType::INT
            | DType::INT128
            | DType::INT256
            | DType::MEDIUMINT
            | DType::SMALLINT
            | DType::TINYINT
            | DType::UBIGINT
            | DType::UINT
            | DType::UINT128
            | DType::UINT256
            | DType::UMEDIUMINT
            | DType::USMALLINT
            | DType::UTINYINT
    )
}

// py: generators/databricks.py::DatabricksGenerator.uniform_sql
fn uniform_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut seed = value(g, id, "seed");
    // From Snowflake UNIFORM(min, max, gen) as RANDOM(), RANDOM(seed), or constant value
    if let Some(generator) = g.ast.child(id, "gen") {
        seed = value(g, generator, "this");
    }
    let args = [value(g, id, "this"), value(g, id, "expression"), seed];
    g.func("UNIFORM", &args)
}

// py: generators/databricks.py::DatabricksGenerator._regr_sql
fn regr_sql(g: &mut Generator, id: NodeId) -> Sql {
    let name = g.ast[id]
        .kind
        .info()
        .sql_names
        .first()
        .copied()
        .unwrap_or_default();
    let (this, x) = (value(g, id, "this"), value(g, id, "expression"));
    if let Some(distinct) = x.as_node().filter(|&x| g.ast.is(x, Kind::Distinct)) {
        let rest = g.ast.expressions(distinct).to_vec();
        let first = g
            .ast
            .create(Kind::Distinct, [("expressions", Value::List(vec![this]))]);
        let mut args = vec![Value::Node(first)];
        args.extend(rest);
        return g.func(name, &args);
    }
    g.func(name, &[this, x])
}

// py: generators/databricks.py::DatabricksGenerator.clusterproperty_sql
fn clusterproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = g.sql_key(id, "this")?;
    if this.is_empty() {
        let columns = g.expressions(id, Expressions::flat("expressions"))?;
        this = format!("({columns})");
    }
    Ok(format!("CLUSTER BY {this}"))
}

// py: generators/databricks.py::DatabricksGenerator.jsonpath_sql
fn jsonpath_sql(g: &mut Generator, id: NodeId) -> Sql {
    let path = g.jsonpath_entry(id)?;
    let scalar = g.ast[id]
        .parent
        .is_some_and(|parent| g.ast.is(parent, Kind::JSONExtractScalar));
    if !scalar {
        return Ok(path);
    }
    let path = g.escape_str(&path, true);
    Ok(format!(
        "{}{path}{}",
        g.dialect.quote_start, g.dialect.quote_end
    ))
}
