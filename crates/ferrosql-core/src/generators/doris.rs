//! Port of `sqlglot/generators/doris.py`.

use super::GeneratorPort;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::generator::{Expressions, Generator, GeneratorHooks, Sql, SqlFn};
use crate::transforms;

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &["refresh_options"],
    hooks,
    method,
    transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.query.join_sql = join_sql;
    hooks.query.refresh_options = refresh_options;
}

fn value(g: &Generator, id: NodeId, key: &str) -> Value {
    g.ast.get(id, key).clone()
}

fn renamed(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    helpers::rename_func(g, id, name)
}

fn call(g: &mut Generator, id: NodeId, name: &str, keys: &[&str]) -> Sql {
    let args: Vec<Value> = keys.iter().map(|key| value(g, id, key)).collect();
    g.func(name, &args)
}

// py: generators/doris.py::DorisGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::AddMonths => |g, id| renamed(g, id, "MONTHS_ADD"),
        Kind::ApproxDistinct => helpers::approx_count_distinct_sql,
        Kind::ArgMax => |g, id| renamed(g, id, "MAX_BY"),
        Kind::ArgMin => |g, id| renamed(g, id, "MIN_BY"),
        Kind::ArrayFilter => |g, id| call(g, id, "ARRAY_FILTER", &["expression", "this"]),
        Kind::ArrayFirst => |g, id| call(g, id, "ARRAY_FIRST", &["expression", "this"]),
        Kind::ArrayLast => |g, id| call(g, id, "ARRAY_LAST", &["expression", "this"]),
        Kind::ArrayToString => |g, id| renamed(g, id, "ARRAY_JOIN"),
        Kind::ArrayUniqueAgg => |g, id| renamed(g, id, "COLLECT_SET"),
        Kind::CommentColumnConstraint => |g, id| {
            let this = g.ast.child(id, "this");
            let kept = this.filter(|&this| g.ast[this].meta.get("doris_modify_comment").truthy());
            let comment = match kept {
                Some(this) => comment_value_sql(g, Some(this), false)?,
                None => g.sql_key(id, "this")?,
            };
            Ok(format!("COMMENT {comment}"))
        },
        Kind::CurrentDate => |g, _| g.func("CURRENT_DATE", &[]),
        Kind::CurrentTimestamp => |g, _| g.func("NOW", &[]),
        Kind::DateTrunc | Kind::TimestampTrunc => |g, id| {
            let unit = helpers::weekstart_unit_to_str(g, id, "DAY", false)?;
            let args = [value(g, id, "this"), unit.map_or(Value::None, Value::Node)];
            g.func("DATE_TRUNC", &args)
        },
        Kind::DayOfWeekIso => |g, id| {
            let weekday = g.ast.create(
                Kind::Anonymous,
                [
                    ("this", "WEEKDAY".into()),
                    ("expressions", vec![value(g, id, "this")].into()),
                ],
            );
            let one = g.ast.number("1");
            let add = g.ast.create(
                Kind::Add,
                [("this", weekday.into()), ("expression", one.into())],
            );
            let paren = g.ast.create(Kind::Paren, [("this", add.into())]);
            g.sql(paren)
        },
        Kind::EuclideanDistance => |g, id| renamed(g, id, "L2_DISTANCE"),
        Kind::GroupConcat => |g, id| {
            let options = helpers::GroupConcat {
                func_name: "GROUP_CONCAT",
                within_group: false,
                ..helpers::GroupConcat::default()
            };
            helpers::groupconcat_sql(g, id, options)
        },
        Kind::Lag => |g, id| lag_lead_sql(g, id, "LAG"),
        Kind::Lead => |g, id| lag_lead_sql(g, id, "LEAD"),
        Kind::Map | Kind::VarMap => |g, id| helpers::var_map_sql(g, id, "MAP"),
        Kind::Property => helpers::property_sql,
        Kind::Quantile => |g, id| renamed(g, id, "PERCENTILE"),
        Kind::RegexpLike => |g, id| renamed(g, id, "REGEXP"),
        Kind::RegexpSplit | Kind::Split | Kind::StringToArray => {
            |g, id| renamed(g, id, "SPLIT_BY_STRING")
        }
        Kind::Select => |g, id| {
            let steps = &[
                transforms::eliminate_distinct_on,
                transforms::unnest_generate_date_array_using_recursive_cte,
            ];
            transforms::preprocess(g, id, steps, None)
        },
        Kind::StrToUnix => |g, id| {
            let format = helpers::generator_format_time(g, id)?;
            let args = [value(g, id, "this"), format.into()];
            g.func("UNIX_TIMESTAMP", &args)
        },
        Kind::TimeStrToDate => |g, id| renamed(g, id, "TO_DATE"),
        Kind::TsOrDsAdd => |g, id| call(g, id, "DATE_ADD", &["this", "expression"]),
        Kind::TsOrDsToDate => |g, id| call(g, id, "TO_DATE", &["this"]),
        Kind::TimeToUnix => |g, id| renamed(g, id, "UNIX_TIMESTAMP"),
        Kind::UnixToStr => |g, id| {
            let format = helpers::time_format(g, id, "doris")?;
            let args = [value(g, id, "this"), format.into()];
            g.func("FROM_UNIXTIME", &args)
        },
        Kind::UnixToTime => |g, id| renamed(g, id, "FROM_UNIXTIME"),
        _ => return None,
    })
}

// py: generators/doris.py::DorisGenerator
fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Join => |g, id| join_sql(g, id, None),
        Kind::Comment => comment_sql,
        Kind::SchemaCommentProperty => schemacommentproperty_sql,
        Kind::Table => table_sql,
        Kind::ColumnDef => |g, id| {
            let field = g.ast[id].parent.is_some_and(|parent| {
                g.ast.is(parent, Kind::DataType) && g.ast.is_type(parent, &[DType::STRUCT])
            });
            g.columndef_sql_sep(id, if field { ": " } else { " " })
        },
        Kind::Array => array_sql,
        Kind::Window => window_sql,
        Kind::DateDiff => datediff_sql,
        Kind::Filter => filter_sql,
        Kind::CountIf => countif_sql,
        Kind::ApproxQuantile => approxquantile_sql,
        Kind::JSONExtractScalar => jsonextractscalar_sql,
        Kind::DataType => datatype_sql,
        Kind::Struct => struct_sql,
        Kind::ArrayAgg => arrayagg_sql,
        Kind::UniqueKeyProperty => uniquekeyproperty_sql,
        Kind::PartitionRange => partitionrange_sql,
        Kind::PartitionByRangePropertyDynamic => partitionbyrangepropertydynamic_sql,
        Kind::PartitionedByProperty => partitionedbyproperty_sql,
        Kind::TsOrDsToDatetime => |g, id| {
            let literal = g.ast.child(id, "this").is_some_and(|this| g.ast.is_string(this));
            match literal {
                true => Ok(format!("TIMESTAMP {}", g.sql_key(id, "this")?)),
                false => g.tsords_cast_sql(id),
            }
        },
        Kind::Match => |g, id| {
            let kind = g.ast.text(id, "kind").to_owned();
            let operator = match kind.is_empty() {
                true => "MATCH".to_owned(),
                false => format!("MATCH_{kind}"),
            };
            let sql = g.binary(id, &operator)?;
            let analyzer = g.sql_key(id, "analyzer")?;
            Ok(match analyzer.is_empty() {
                true => sql,
                false => format!("{sql} USING ANALYZER {analyzer}"),
            })
        },
        _ => return None,
    })
}

// py: generators/doris.py::_lag_lead_sql
fn lag_lead_sql(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let offset = match g.ast.child(id, "offset") {
        Some(offset) => offset,
        None => g.ast.number("1"),
    };
    let default = match g.ast.child(id, "default") {
        Some(default) => default,
        None => g.ast.create(Kind::Null, []),
    };
    let args = [value(g, id, "this"), offset.into(), default.into()];
    g.func(name, &args)
}

// py: generators/doris.py::DorisGenerator.join_sql
fn join_sql(g: &mut Generator, id: NodeId, join_op: Option<&str>) -> Sql {
    let semi_or_anti = matches!(
        g.ast.text(id, "kind").to_uppercase().as_str(),
        "SEMI" | "ANTI"
    );
    if semi_or_anti && g.ast.text(id, "side").is_empty() {
        g.ast.set(id, "side", "LEFT");
    }
    g.join_sql_base(id, join_op)
}

// py: generators/doris.py::DorisGenerator.filter_sql
fn filter_sql(g: &mut Generator, id: NodeId) -> Sql {
    let Some(agg) = g.ast.child(id, "this") else {
        return g.filter_sql(id);
    };
    let mut arg = g.ast.child(agg, "this");
    let count_star = g.ast.is(agg, Kind::Count)
        && arg.is_none_or(|arg| g.ast.is(arg, Kind::Star));
    if let Some(distinct) = arg
        && g.ast.is(distinct, Kind::Distinct)
        && let [only] = g.ast.expressions(distinct)
    {
        arg = only.as_node();
    }
    if let Some(paren) = arg
        && g.ast.is(paren, Kind::Paren)
    {
        arg = Some(g.ast.unnest(paren));
    }
    let supported = [
        Kind::Count,
        Kind::Sum,
        Kind::Avg,
        Kind::Min,
        Kind::Max,
        Kind::AnyValue,
    ];
    let windowed = g.ast[id].parent.is_some_and(|parent| {
        g.ast.is(parent, Kind::Window) && g.ast.child(parent, "this") == Some(id)
    });
    let shape = [
        Kind::Distinct,
        Kind::Order,
        Kind::Limit,
        Kind::HavingMax,
        Kind::Tuple,
    ];
    // `find_in_scope`: a star outside any nested query
    let has_star = || {
        g.ast
            .walk_pruned(agg, true, |node| {
                node != agg && g.ast.is(node, Kind::Query)
            })
            .any(|node| g.ast.is(node, Kind::Star))
    };
    if !g.ast.is_any(agg, &supported)
        || windowed
        || !g.ast.expressions(agg).is_empty()
        || arg.is_some_and(|arg| g.ast.is_any(arg, &shape))
        || (!count_star && has_star())
    {
        g.unsupported("Cannot rewrite this aggregate FILTER for Doris")?;
        return g.filter_sql(id);
    }
    let copy = g.ast.copy(id);
    helpers::no_filter_sql(g, copy)
}

// py: generators/doris.py::DorisGenerator.countif_sql
fn countif_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut cond = g.ast.child(id, "this");
    let distinct = cond.is_some_and(|cond| g.ast.is(cond, Kind::Distinct));
    if distinct && let Some(node) = cond {
        cond = g.ast.expressions(node).first().and_then(Value::as_node);
    }
    let one = g.ast.number("1");
    let mut arg = g.ast.create(
        Kind::If,
        [
            ("this", cond.map_or(Value::None, Value::Node)),
            ("true", one.into()),
        ],
    );
    if distinct {
        arg = g.ast.create(
            Kind::Distinct,
            [("expressions", vec![Value::Node(arg)].into())],
        );
    }
    g.func("COUNT", &[arg.into()])
}

// py: generators/doris.py::DorisGenerator.approxquantile_sql
fn approxquantile_sql(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["accuracy", "error_tolerance"])?;
    let name = match g.flag(id, "weight") {
        true => "PERCENTILE_APPROX_WEIGHTED",
        false => "PERCENTILE_APPROX",
    };
    call(g, id, name, &["this", "weight", "quantile"])
}

// py: generators/doris.py::DorisGenerator.jsonextractscalar_sql
fn jsonextractscalar_sql(g: &mut Generator, id: NodeId) -> Sql {
    let sql = call(g, id, "GET_JSON_STRING", &["this", "expression"])?;
    if !g.flag(id, "scalar_only") {
        return Ok(sql);
    }
    let json_type = g.ast.create(
        Kind::JSONType,
        [
            ("this", value(g, id, "this")),
            ("expression", value(g, id, "expression")),
        ],
    );
    let literals = ["array", "object"].map(|name| Value::Node(g.ast.string(name)));
    let is_in = g.ast.create(
        Kind::In,
        [
            ("this", json_type.into()),
            ("expressions", literals.to_vec().into()),
        ],
    );
    let null = g.ast.create(Kind::Null, []);
    g.func("IF", &[is_in.into(), null.into(), sql.into()])
}

// py: generators/doris.py::DorisGenerator.datediff_sql
fn datediff_sql(g: &mut Generator, id: NodeId) -> Sql {
    let unit = match g.ast.child(id, "unit") {
        Some(unit) => {
            let mapping = g.dialect.date_part_mapping;
            Some(helpers::map_date_part(&mut g.ast, unit, mapping))
        }
        None => None,
    };
    let boundary = g.flag(id, "date_part_boundary");
    let Some(mut unit) =
        unit.filter(|&unit| !(boundary && g.ast.name(unit) == "DAY"))
    else {
        return call(g, id, "DATEDIFF", &["this", "expression"]);
    };

    let mut start = value(g, id, "expression");
    let mut end = value(g, id, "this");
    if let Some(dow) = helpers::week_unit_to_dow(&g.ast, unit) {
        unit = g.ast.create(Kind::Var, [("this", "WEEK".into())]);
        if boundary && dow != 1 {
            // Align the requested week start with the Monday used by DATE_TRUNC.
            for side in [&mut start, &mut end] {
                let days = g.ast.number(&(8 - dow).to_string());
                let day = g.ast.create(Kind::Var, [("this", "DAY".into())]);
                let shift = g.ast.create(
                    Kind::Interval,
                    [("this", days.into()), ("unit", day.into())],
                );
                let add = g.ast.create(
                    Kind::Add,
                    [("this", side.clone()), ("expression", shift.into())],
                );
                *side = add.into();
            }
        }
    }

    let name = g.ast.name(unit).to_owned();
    if name == "MILLISECOND" {
        if boundary {
            // Doris DATE_TRUNC stops at seconds. Count milliseconds from the earliest date.
            let origin = g.ast.string("0000-01-01");
            let [end_ms, start_ms] = [end, start].map(|side| {
                g.ast.create(
                    Kind::Anonymous,
                    [
                        ("this", "MILLISECONDS_DIFF".into()),
                        ("expressions", vec![side, origin.into()].into()),
                    ],
                )
            });
            let sub = g.ast.create(
                Kind::Sub,
                [("this", end_ms.into()), ("expression", start_ms.into())],
            );
            let paren = g.ast.create(Kind::Paren, [("this", sub.into())]);
            return g.sql(paren);
        }
        return g.func("MILLISECONDS_DIFF", &[end, start]);
    }

    let units = [
        "YEAR", "QUARTER", "MONTH", "WEEK", "DAY", "HOUR", "MINUTE", "SECOND",
    ];
    if units.contains(&name.as_str()) {
        if boundary {
            // TIMESTAMPDIFF counts complete units. Truncating both operands counts boundaries.
            for side in [&mut start, &mut end] {
                let unit = g.ast.copy(unit);
                let trunc = g.ast.create(
                    Kind::TimestampTrunc,
                    [("this", side.clone()), ("unit", unit.into())],
                );
                *side = trunc.into();
            }
        }
    } else if name != "MICROSECOND" {
        g.unsupported(&format!("Unsupported Doris date difference unit: {name}"))?;
    }
    g.func("TIMESTAMPDIFF", &[unit.into(), start, end])
}

// py: generators/doris.py::DorisGenerator.array_sql
fn array_sql(g: &mut Generator, id: NodeId) -> Sql {
    let args = g.ast.expressions(id).to_vec();
    let query = match args.as_slice() {
        [only] => only
            .as_node()
            .is_some_and(|node| g.ast.is_any(node, &[Kind::Query, Kind::Values])),
        _ => false,
    };
    if query && !g.flag(id, "value_constructor") {
        g.unsupported("Doris does not support ARRAY constructors from a query")?;
    }
    g.func("ARRAY", &args)
}

// py: generators/doris.py::DorisGenerator.datatype_sql
fn datatype_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut id = id;
    if g.dialect.version < (4, 0, 3) && g.ast.is_type(id, &[DType::TIMESTAMPTZ]) {
        g.unsupported("TIMESTAMPTZ requires Doris 4.0.3 or later")?;
        id = g.ast.copy(id);
        g.ast.set(id, "this", DType::DATETIME);
    } else if g.ast.is_type(id, &[DType::STRUCT]) {
        let fields = g.ast.expressions(id).to_vec();
        let mut columns = Vec::with_capacity(fields.len());
        for (i, field) in fields.into_iter().enumerate() {
            columns.push(match field.as_node() {
                Some(kind) if g.ast.is(kind, Kind::DataType) => {
                    let name = g.ast.create(
                        Kind::Identifier,
                        [
                            ("this", format!("col{}", i + 1).into()),
                            ("quoted", false.into()),
                        ],
                    );
                    let column = g.ast.create(
                        Kind::ColumnDef,
                        [("this", name.into()), ("kind", kind.into())],
                    );
                    Value::Node(column)
                }
                _ => field,
            });
        }
        g.ast.set(id, "expressions", columns);
    }
    super::mysql::datatype_sql(g, id)
}

// py: generators/doris.py::DorisGenerator.struct_sql
fn struct_sql(g: &mut Generator, id: NodeId) -> Sql {
    let fields = g.ast.expressions(id).to_vec();
    let is_pair = |field: &Value| {
        field
            .as_node()
            .filter(|&node| g.ast.is(node, Kind::PropertyEQ))
    };
    if !fields.iter().any(|field| is_pair(field).is_some()) {
        return g.func("STRUCT", &fields);
    }
    let pairs: Vec<Option<NodeId>> = fields.iter().map(is_pair).collect();
    let mut args = Vec::new();
    for (i, (field, pair)) in fields.into_iter().zip(pairs).enumerate() {
        let Some(pair) = pair else {
            args.push(Value::Node(g.ast.string(&format!("col{}", i + 1))));
            args.push(field);
            continue;
        };
        let mut key = value(g, pair, "this");
        if let Some(node) = key.as_node() {
            if g.ast.is(node, Kind::Identifier) {
                let name = g.ast.name(node).to_owned();
                key = g.ast.string(&name).into();
            } else if !g.ast.is_string(node) {
                g.unsupported("Doris requires literal field names in NAMED_STRUCT")?;
            }
        }
        args.push(key);
        args.push(value(g, pair, "expression"));
    }
    g.func("NAMED_STRUCT", &args)
}

fn null_if_empty(g: &mut Generator, sql: String) -> Sql {
    let empty = g.ast.create(Kind::Array, [("expressions", Vec::<Value>::new().into())]);
    g.func("NULLIF", &[sql.into(), empty.into()])
}

// py: generators/doris.py::DorisGenerator.arrayagg_sql
fn arrayagg_sql(g: &mut Generator, id: NodeId) -> Sql {
    let name = match g.flag(id, "nulls_excluded") {
        true => "COLLECT_LIST",
        false => "ARRAY_AGG",
    };
    let sql = call(g, id, name, &["this"])?;
    let ordered = g.ast.child(id, "this").is_some_and(|this| g.ast.is(this, Kind::Order));
    let parent = g.ast[id].parent;
    if ordered
        || parent.is_some_and(|parent| g.ast.is_any(parent, &[Kind::Filter, Kind::WithinGroup]))
    {
        g.unsupported(&format!(
            "Doris does not support aggregate ORDER BY or FILTER on {name}"
        ))?;
        return Ok(sql);
    }
    let windowed = parent.is_some_and(|parent| {
        g.ast.is(parent, Kind::Window) && g.ast.child(parent, "this") == Some(id)
    });
    if g.flag(id, "null_on_empty") && !windowed {
        return null_if_empty(g, sql);
    }
    Ok(sql)
}

// py: generators/doris.py::DorisGenerator.window_sql
fn window_sql(g: &mut Generator, id: NodeId) -> Sql {
    let sql = g.window_sql(id)?;
    let nullable = g.ast.child(id, "this").is_some_and(|agg| {
        g.ast.is(agg, Kind::ArrayAgg) && g.flag(agg, "null_on_empty")
    });
    match nullable {
        true => null_if_empty(g, sql),
        false => Ok(sql),
    }
}

// py: generators/doris.py::DorisGenerator.uniquekeyproperty_sql
fn uniquekeyproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    let materialized = g
        .ast
        .find_ancestor(id, &[Kind::Create])
        .and_then(|create| g.ast.child(create, "properties"))
        .is_some_and(|properties| {
            g.ast
                .find(properties, &[Kind::MaterializedProperty], true)
                .is_some()
        });
    let prefix = if materialized { "KEY" } else { "UNIQUE KEY" };
    let columns = g.expressions(id, Expressions::flat("expressions"))?;
    Ok(format!("{prefix} ({columns})"))
}

// py: generators/doris.py::DorisGenerator.partitionrange_sql
fn partitionrange_sql(g: &mut Generator, id: NodeId) -> Sql {
    let name = g.sql_key(id, "this")?;
    let values = g.ast.expressions(id).to_vec();
    if let [only] = values.as_slice() {
        let only = g.sql_value(only)?;
        return Ok(format!("PARTITION {name} VALUES LESS THAN ({only})"));
    }
    let mut listed = Vec::with_capacity(values.len());
    for value in &values {
        let mut sqls = Vec::new();
        match value {
            Value::List(inner) => {
                for item in inner {
                    sqls.push(g.sql_value(item)?);
                }
            }
            value => sqls.push(g.sql_value(value)?),
        }
        listed.push(format!("({})", sqls.join(", ")));
    }
    Ok(format!("PARTITION {name} VALUES [{})", listed.join(", ")))
}

// py: generators/doris.py::DorisGenerator.partitionbyrangepropertydynamic_sql
fn partitionbyrangepropertydynamic_sql(g: &mut Generator, id: NodeId) -> Sql {
    let start = g.sql_key(id, "start")?;
    let end = g.sql_key(id, "end")?;
    let interval = match g.ast.child(id, "every") {
        Some(every) => {
            let number = g.sql_key(every, "this")?;
            format!("INTERVAL {number} {}", g.sql_key(every, "unit")?)
        }
        None => String::new(),
    };
    Ok(format!("FROM ({start}) TO ({end}) {interval}"))
}

// py: generators/doris.py::DorisGenerator.partitionedbyproperty_sql
fn partitionedbyproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(this) = g.ast.child(id, "this")
        && g.ast.is(this, Kind::Schema)
    {
        let columns = g.expressions(this, Expressions::flat("expressions"))?;
        return Ok(format!("PARTITION BY ({columns})"));
    }
    Ok(format!("PARTITION BY ({})", g.sql_key(id, "this")?))
}

// py: generators/doris.py::DorisGenerator.refresh_options
fn refresh_options(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["partition_start", "partition_end", "force", "mode"])?;
    if g.ast.text(id, "kind") != "MATERIALIZED VIEW" {
        return Ok(String::new());
    }
    let partitions = g.expressions(
        id,
        Expressions {
            key: "partitions",
            ..Expressions::flat("partitions")
        },
    )?;
    if !partitions.is_empty() {
        return Ok(format!(" PARTITIONS({partitions})"));
    }
    let method = g.ast.text(id, "method");
    if !method.is_empty() {
        return Ok(format!(" {method}"));
    }
    g.unsupported("Doris requires a refresh method or partition list for a materialized view")?;
    Ok(" AUTO".to_owned())
}

// py: generators/doris.py::DorisGenerator.table_sql
fn table_sql(g: &mut Generator, id: NodeId) -> Sql {
    let ancestor = g
        .ast
        .find_ancestor(id, &[Kind::Update, Kind::Delete, Kind::Select]);
    let select = ancestor.is_some_and(|node| g.ast.is(node, Kind::Select));
    g.table_sql_sep(id, if select { " AS " } else { " " })
}

// py: generators/doris.py::DorisGenerator.comment_sql
fn comment_sql(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["exists", "materialized"])?;
    let kind = g.ast.text(id, "kind").to_uppercase();
    let target = g.ast.child(id, "this");
    let qualified = target.filter(|&target| {
        kind == "COLUMN" && g.ast.is(target, Kind::Column) && !g.ast.text(target, "table").is_empty()
    });
    let (table, column) = match qualified {
        Some(target) => {
            let parts: Vec<NodeId> = ["catalog", "db", "table", "this"]
                .iter()
                .filter_map(|key| g.ast.child(target, key))
                .collect();
            let mut table = Vec::new();
            for &part in &parts[..parts.len().saturating_sub(1)] {
                table.push(g.sql(part)?);
            }
            (table.join("."), format!(" COLUMN {}", g.sql_key(target, "this")?))
        }
        None if kind == "TABLE" => (g.sql_key(id, "this")?, String::new()),
        None => return g.comment_sql(id),
    };
    let value = g.ast.child(id, "expression");
    let comment = comment_value_sql(g, value, kind == "COLUMN")?;
    let sep = g.sep(" ");
    Ok(format!("ALTER TABLE {table}{sep}MODIFY{column} COMMENT {comment}"))
}

// py: generators/doris.py::DorisGenerator.schemacommentproperty_sql
fn schemacommentproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast[id].parent.is_some_and(|parent| g.ast.is(parent, Kind::Alter)) {
        let value = g.ast.child(id, "this");
        let comment = comment_value_sql(g, value, false)?;
        return Ok(format!("MODIFY COMMENT {comment}"));
    }
    g.naked_property(id)
}

/// `_COMMENT_TEXT[quote].fullmatch(text)`: every quote is doubled, and no backslash escapes one.
fn comment_text_fits(text: &str, quote: char) -> bool {
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        let fits = match c {
            '\\' => chars.next().is_some_and(|next| next != quote),
            c if c == quote => chars.next() == Some(quote),
            _ => true,
        };
        if !fits {
            return false;
        }
    }
    true
}

// py: generators/doris.py::DorisGenerator._comment_value_sql
fn comment_value_sql(g: &mut Generator, value: Option<NodeId>, column: bool) -> Sql {
    let Some(node) = value else {
        return Ok(String::new());
    };
    if g.ast.is_string(node) {
        // Adding escapes would change the stored text. The delimiter must work
        // both with and without backslash escapes enabled.
        let mut text = g.ast.text(node, "this").to_owned();
        let source = g.ast[node].meta.get("doris_modify_comment").items();
        let literal = match source {
            [kept, literal] if kept.as_str() == Some(&text) => literal.as_str(),
            _ => None,
        };
        let double_quoted = match literal {
            Some(literal) => {
                let mut inner = literal.chars();
                let first = inner.next();
                inner.next_back();
                text = inner.as_str().to_owned();
                first == Some('"') && text.contains(['\'', '"'])
            }
            None => text.contains('\''),
        };
        let quotes = if double_quoted { ['"', '\''] } else { ['\'', '"'] };
        for quote in quotes {
            if comment_text_fits(&text, quote) {
                if column && text.contains(['\\', quote]) {
                    g.unsupported("Doris versions differ on escapes in column comments")?;
                }
                let text = g.replace_line_breaks(&text);
                return Ok(format!("{quote}{text}{quote}"));
            }
        }
        g.unsupported("Cannot preserve the comment text in Doris MODIFY COMMENT")?;
    }
    g.sql(node)
}
