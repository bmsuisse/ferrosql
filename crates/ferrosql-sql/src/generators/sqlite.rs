use super::GeneratorPort;
use super::func_of;
use crate::ast::nodes;
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::helpers::{self, GroupConcat, StrPosition};
use crate::errors::SqlglotError;
use crate::expressions::{Convert, Name};
use crate::generator::{Expressions, Generator, GeneratorHooks, INTEGER_TYPES, Sql, SqlFn};
use crate::optimizer::helpers::projection_has_aggregate;
use crate::parser::TEMPORAL_TYPES;
use crate::transforms::{self, preprocess};

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &["cast_sql", "offset_limit_modifiers", "root_properties"],
    hooks,
    method,
    transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.expr.cast_sql = cast;
    hooks.query.offset_limit_modifiers = offset_limit_modifiers;
    hooks.query.root_properties = root_properties;
}

fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Add | Kind::Sub => add_or_sub,
        Kind::AtTimeZone => attimezone,
        Kind::AutoIncrementColumnConstraint => autoincrementcolumnconstraint,
        Kind::Between => between,
        Kind::BitwiseAndAgg => |g, id| bitwise_agg(g, id, "AND"),
        Kind::BitwiseOrAgg => |g, id| bitwise_agg(g, id, "OR"),
        Kind::BitwiseXorAgg => |g, id| bitwise_agg(g, id, "XOR"),
        Kind::Cast => |g, id| g.cast_sql(id, None),
        Kind::ComputedColumnConstraint => computedcolumnconstraint,
        Kind::CurrentSchema => |g, id| {
            helpers::unsupported_args(g, id, &["this"])?;
            Ok("'main'".to_owned())
        },
        Kind::DateAdd | Kind::DateSub => |g, id| {
            let (base, modifier) = (child(g, id, "this")?, child(g, id, "expression")?);
            date_delta(g, id, base, modifier)
        },
        Kind::DateDiff => datediff,
        Kind::Extract => extract,
        Kind::GenerateSeries => generateseries,
        Kind::Greatest => |g, id| greatest_least(g, id, "MAX"),
        Kind::Group => group,
        Kind::GroupConcat => groupconcat,
        Kind::IgnoreNulls => |g, id| {
            g.unsupported("SQLite does not support IGNORE NULLS.")?;
            g.sql_key(id, "this")
        },
        Kind::Insert => insert,
        Kind::IsAscii => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!(
                "(NOT {this} GLOB CAST(x'2a5b5e012d7f5d2a' AS TEXT))"
            ))
        },
        Kind::JSONExtract => |g, id| match g.ast.expressions(id).is_empty() {
            true => helpers::arrow_json_extract_sql(g, id, None),
            false => g.function_fallback_sql(id),
        },
        Kind::JSONExtractScalar => jsonextractscalar,
        Kind::Least => |g, id| greatest_least(g, id, "MIN"),
        Kind::Rand => rand,
        Kind::RespectNulls => |g, id| g.sql_key(id, "this"),
        Kind::Subquery => subquery,
        Kind::Transaction => |g, id| {
            let this = match g.ast.text(id, "this") {
                "" => String::new(),
                this => format!(" {this}"),
            };
            Ok(format!("BEGIN{this} TRANSACTION"))
        },
        Kind::Trunc => |g, id| {
            helpers::unsupported_args(g, id, &["decimals"])?;
            func_of(g, id, "TRUNC", &["this"])
        },
        Kind::WindowSpec => windowspec,
        _ => return None,
    })
}

// py: generators/sqlite.py::SQLiteGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::AnyValue => helpers::any_value_to_max_sql,
        Kind::CountIf => helpers::count_if_to_sum,
        Kind::Create => |g, id| preprocess(g, id, &[transform_create], None),
        Kind::CurrentDate => |_, _| Ok("CURRENT_DATE".to_owned()),
        Kind::CurrentTime => |_, _| Ok("CURRENT_TIME".to_owned()),
        Kind::CurrentTimestamp => |_, _| Ok("CURRENT_TIMESTAMP".to_owned()),
        Kind::CurrentVersion => |_, _| Ok("SQLITE_VERSION()".to_owned()),
        Kind::ColumnDef => |g, id| preprocess(g, id, &[generated_to_auto_increment], None),
        Kind::DateStrToDate | Kind::TimeStrToTime | Kind::TsOrDsToTimestamp => {
            |g, id| g.sql_key(id, "this")
        }
        Kind::EQ => |g, id| comparison(g, id, "="),
        Kind::GT => |g, id| comparison(g, id, ">"),
        Kind::GTE => |g, id| comparison(g, id, ">="),
        Kind::LT => |g, id| comparison(g, id, "<"),
        Kind::LTE => |g, id| comparison(g, id, "<="),
        Kind::NEQ => |g, id| comparison(g, id, "<>"),
        Kind::NullSafeEQ => |g, id| comparison(g, id, "IS"),
        Kind::NullSafeNEQ => |g, id| comparison(g, id, "IS NOT"),
        Kind::ILike => helpers::no_ilike_sql,
        Kind::JSONArrayAgg => |g, id| {
            let names = ["order", "null_handling", "return_type", "strict"];
            helpers::unsupported_args(g, id, &names)?;
            g.rename_func_sql("JSON_GROUP_ARRAY", id)
        },
        Kind::JSONObjectAgg => jsonobjectagg,
        Kind::Levenshtein => |g, id| {
            let names = ["ins_cost", "del_cost", "sub_cost", "max_dist"];
            helpers::unsupported_args(g, id, &names)?;
            g.rename_func_sql("EDITDIST3", id)
        },
        Kind::Pivot => helpers::no_pivot_sql,
        Kind::RegexpLike => |g, id| g.binary(id, "REGEXP"),
        Kind::Select => |g, id| {
            let chain = [
                transforms::eliminate_distinct_on,
                transforms::eliminate_qualify,
                transforms::eliminate_semi_and_anti_joins,
            ];
            preprocess(g, id, &chain, None)
        },
        Kind::StrPosition => |g, id| {
            let options = StrPosition {
                func_name: "INSTR",
                ..StrPosition::default()
            };
            helpers::strposition_sql(g, id, options)
        },
        Kind::Subquery => {
            |g, id| preprocess(g, id, &[transforms::pushdown_alias_column_names], None)
        }
        Kind::TableSample => helpers::no_tablesample_sql,
        Kind::TimeToStr => |g, id| {
            let format = helpers::generator_format_time(g, id)?;
            let this = g.ast.get(id, "this").clone();
            g.func("STRFTIME", &[format.map_or(Value::None, Value::from), this])
        },
        Kind::TryCast => helpers::no_trycast_sql,
        _ => return None,
    })
}

const DATETIME_TYPES: [DType; 5] = [
    DType::DATETIME,
    DType::TIMESTAMP,
    DType::TIMESTAMPNTZ,
    DType::TIMESTAMPTZ,
    DType::TIMESTAMPLTZ,
];

const DATE_TYPES: [DType; 2] = [DType::DATE, DType::DATE32];
const TIME_TYPES: [DType; 2] = [DType::TIME, DType::TIMETZ];

/// How tightly SQLite binds what `kind` writes; `u8::MAX` for what stands by itself.
/// <https://www.sqlite.org/lang_expr.html>
fn precedence(kind: Kind) -> u8 {
    match kind {
        Kind::Or => 0,
        Kind::And => 1,
        Kind::Not => 2,
        Kind::EQ
        | Kind::NEQ
        | Kind::Is
        | Kind::NullSafeEQ
        | Kind::NullSafeNEQ
        | Kind::In
        | Kind::Like
        | Kind::ILike
        | Kind::Glob
        | Kind::Between
        | Kind::RegexpLike
        | Kind::Match
        | Kind::Escape => 3,
        Kind::LT | Kind::LTE | Kind::GT | Kind::GTE => 4,
        Kind::BitwiseAnd | Kind::BitwiseOr | Kind::BitwiseLeftShift | Kind::BitwiseRightShift => 5,
        Kind::Add | Kind::Sub => 6,
        Kind::Mul | Kind::Div | Kind::Mod => 7,
        // `||`
        Kind::DPipe | Kind::Concat | Kind::ConcatWs => 8,
        Kind::Collate => 9,
        Kind::Neg | Kind::BitwiseNot => 10,
        _ => u8::MAX,
    }
}

/// Parenthesizes the operands which SQLite would take apart: it binds `||` tighter than
/// arithmetic, unlike PostgreSQL and DuckDB (sqlglot #9717).
pub(crate) fn parenthesize(ast: &mut crate::ast::Ast, root: NodeId) {
    let all: Vec<_> = ast.walk(root, true).collect();
    for node in all {
        let kind = ast[node].kind;
        // The connectors come with their parentheses
        let own = precedence(kind);
        if own == u8::MAX || own < 2 {
            continue;
        }
        let operands: Vec<_> = match kind {
            Kind::Concat | Kind::ConcatWs => nodes(ast, node, "expressions"),
            _ => ["this", "expression", "low", "high"]
                .into_iter()
                .filter_map(|key| ast.child(node, key))
                .collect(),
        };
        let left = ast.child(node, "this");
        for operand in operands {
            let inner = precedence(ast[operand].kind);
            // An equal one on the right regroups, except in a chain of `||`.
            // A tree which nests `a * (b * c)` without parentheses is written flat, as by sqlglot
            let chain = ast[operand].kind == kind && matches!(kind, Kind::Add | Kind::Mul);
            let right =
                !chain && !matches!(kind, Kind::Concat | Kind::ConcatWs) && left != Some(operand);
            // Arithmetic on a bare `NOT` only comes from SQLite text like `NOT a IN (1) & b`,
            // where the `NOT` covers it all: it stays as written. A `CONCAT` argument does not
            let written = !matches!(kind, Kind::Concat | Kind::ConcatWs);
            if ast[operand].kind == Kind::Not && written && own > 4 {
                continue;
            }
            if inner < own || (inner == own && right && own != 8) {
                // `paren` would move the operand before it can be replaced
                let wrapped = ast.push(Kind::Paren);
                ast.replace(operand, wrapped);
                ast.set(wrapped, "this", operand);
            }
        }
    }
}

fn child(g: &Generator, id: NodeId, key: &str) -> Result<NodeId, SqlglotError> {
    g.ast
        .child(id, key)
        .ok_or_else(|| SqlglotError::Value(format!("'{key}'")))
}

// py: generators/sqlite.py::_has_auto_increment
fn has_auto_increment(g: &crate::ast::Ast, column: NodeId) -> bool {
    nodes(g, column, "constraints")
        .into_iter()
        .filter_map(|constraint| g.child(constraint, "kind"))
        .any(|kind| {
            g.is(kind, Kind::AutoIncrementColumnConstraint)
                || (g.is(kind, Kind::GeneratedAsIdentityColumnConstraint)
                    && g.get(kind, "expression").is_none())
        })
}

// py: generators/sqlite.py::_transform_create
fn transform_create(ast: &mut crate::ast::Ast, expression: NodeId) -> Result<NodeId, SqlglotError> {
    let Some(schema) = ast
        .child(expression, "this")
        .filter(|&schema| ast.is(expression, Kind::Create) && ast.is(schema, Kind::Schema))
    else {
        return Ok(expression);
    };
    let mut defs: Vec<(String, NodeId)> = Vec::new();
    let mut primary_key = None;
    for e in nodes(ast, schema, "expressions") {
        if ast.is(e, Kind::ColumnDef) {
            let name = ast.name(e).to_owned();
            match defs.iter_mut().find(|(n, _)| *n == name) {
                Some(slot) => slot.1 = e,
                None => defs.push((name, e)),
            }
        } else if ast.is(e, Kind::PrimaryKey) {
            primary_key = Some(e);
        }
    }

    if let Some(primary_key) = primary_key
        && let [Value::Node(mut key)] = *ast.expressions(primary_key)
    {
        let mut desc = Value::None;
        if ast.is(key, Kind::Ordered) {
            desc = ast.get(key, "desc").clone();
            key = ast.child(key, "this").unwrap_or(key);
        }
        let name = ast.name(key).to_owned();
        if let Some(&(_, column)) = defs.iter().find(|(n, _)| *n == name)
            && !ast.is(key, Kind::Collate)
            && (desc.is_none() || has_auto_increment(ast, column))
        {
            // Inline PRIMARY KEY DESC is not a rowid alias and cannot use AUTOINCREMENT.
            if desc.truthy() {
                desc = Value::None;
            }
            let inline_key = make!(ast, Kind::PrimaryKeyColumnConstraint, desc);
            let constraint = make!(ast, Kind::ColumnConstraint, kind = inline_key);
            ast.append(column, "constraints", constraint);
            ast.pop(primary_key);
        }
    }

    for (_, column) in defs {
        let mut constraints = nodes(ast, column, "constraints");
        let mut primary_key_index = None;
        let mut auto_increment = None;
        for (i, &constraint) in constraints.iter().enumerate() {
            let kind = ast.child(constraint, "kind");
            if kind.is_some_and(|k| ast.is(k, Kind::PrimaryKeyColumnConstraint)) {
                primary_key_index = Some(i);
            } else if kind.is_some_and(|k| ast.is(k, Kind::AutoIncrementColumnConstraint)) {
                auto_increment = Some(i);
            }
        }
        if let (Some(auto), Some(primary)) = (auto_increment, primary_key_index)
            && auto < primary
        {
            let constraint = constraints.remove(auto);
            constraints.insert(primary, constraint);
            ast.set(column, "constraints", constraints);
        }
    }
    Ok(expression)
}

// py: generators/sqlite.py::_generated_to_auto_increment
fn generated_to_auto_increment(
    ast: &mut crate::ast::Ast,
    expression: NodeId,
) -> Result<NodeId, SqlglotError> {
    if !ast.is(expression, Kind::ColumnDef) {
        return Ok(expression);
    }
    let generated = ast.find(
        expression,
        &[Kind::GeneratedAsIdentityColumnConstraint],
        true,
    );
    // Only rewrite true identity columns.
    if let Some(generated) = generated
        && ast.get(generated, "expression").is_none()
    {
        if let Some(parent) = ast[generated].parent {
            ast.pop(parent);
        }
        if let Some(not_null) = ast.find(expression, &[Kind::NotNullColumnConstraint], true)
            && let Some(parent) = ast[not_null].parent
        {
            ast.pop(parent);
        }
        let kind = make!(ast, Kind::AutoIncrementColumnConstraint);
        let constraint = make!(ast, Kind::ColumnConstraint, kind);
        ast.append(expression, "constraints", constraint);
    }
    Ok(expression)
}

// py: generators/sqlite.py::_date_delta_operands
fn date_delta_operands(g: &Generator, id: NodeId) -> Option<(NodeId, NodeId)> {
    let (this, expression) = (g.ast.child(id, "this")?, g.ast.child(id, "expression")?);
    if g.ast.is_any(id, &[Kind::DateAdd, Kind::DateSub]) {
        return Some((this, expression));
    }
    if !g.ast.is_any(id, &[Kind::Add, Kind::Sub]) {
        return None;
    }
    let (mut base, mut interval) = (this, expression);
    if g.ast.is(id, Kind::Add)
        && g.ast.is(base, Kind::Interval)
        && !g.ast.is(interval, Kind::Interval)
    {
        (base, interval) = (interval, base);
    }
    (g.ast.is(interval, Kind::Interval) && g.flag(interval, "unit")).then_some((base, interval))
}

// py: generators/sqlite.py::_uncast_timestamp
fn uncast_timestamp(g: &Generator, expression: NodeId) -> NodeId {
    let mut expression = g.ast.unnest(expression);
    while g.ast.is(expression, Kind::Cast) && g.ast.is_type(expression, &DATETIME_TYPES) {
        let precision = g
            .ast
            .child(expression, "to")
            .and_then(|to| g.ast.expressions(to).first()?.as_node())
            .and_then(|param| g.ast.child(param, "this"));
        // SQLite date functions preserve milliseconds. A coarser cast can change the comparison.
        if let Some(precision) = precision
            && !(g.ast.is(precision, Kind::Literal)
                && g.ast.is_int(precision)
                && g.ast.name(precision).parse::<u64>().is_ok_and(|p| p >= 3))
        {
            break;
        }
        let Some(this) = g.ast.child(expression, "this") else {
            break;
        };
        expression = g.ast.unnest(this);
    }
    expression
}

// py: generators/sqlite.py::_comparison_sql
fn comparison(g: &mut Generator, id: NodeId, op: &str) -> Sql {
    let operands = [child(g, id, "this")?, child(g, id, "expression")?];
    coerce_date_comparison(g, &operands)?;
    g.binary(id, op)
}

// py: generators/sqlite.py::SQLiteGenerator._coerce_date_comparison
fn coerce_date_comparison(g: &mut Generator, operands: &[NodeId]) -> Result<(), SqlglotError> {
    let interval_arithmetic = operands.iter().any(|&operand| {
        let value = g.ast.unnest(operand);
        let mut candidate = value;
        while g.ast.is(candidate, Kind::Cast)
            && let Some(this) = g.ast.child(candidate, "this")
        {
            candidate = g.ast.unnest(this);
        }
        date_delta_operands(g, candidate).is_some()
            && g.ast.is_type(value, &DATETIME_TYPES)
            && uncast_timestamp(g, value) == candidate
    });
    if !interval_arithmetic {
        return Ok(());
    }
    let values: Vec<NodeId> = operands.iter().map(|&o| g.ast.unnest(o)).collect();
    if !values.iter().any(|&v| g.ast.is_type(v, &DATE_TYPES)) {
        return Ok(());
    }

    // Evaluate modifiers inside JULIANDAY. An intermediate DATETIME would drop fractional seconds.
    for (&operand, mut value) in operands.iter().zip(values) {
        let mut modifiers: Vec<NodeId> = Vec::new();
        while g.ast.is_type(value, &DATETIME_TYPES) {
            value = uncast_timestamp(g, value);
            let Some((base, amount)) = date_delta_operands(g, value) else {
                break;
            };
            if g.ast.is_type(value, &DATE_TYPES) || g.ast.is_type(value, &TIME_TYPES) {
                break;
            }
            let (_, mut inner) = date_modifiers(g, value, amount)?;
            inner.append(&mut modifiers);
            modifiers = inner;
            value = g.ast.unnest(base);
        }
        let mut args = vec![g.ast.copy(value)];
        args.append(&mut modifiers);
        let julian = helpers::anonymous(&mut g.ast, "JULIANDAY", args.into());
        g.ast.replace(operand, julian);
    }
    Ok(())
}

// py: generators/sqlite.py::SQLiteGenerator.between_sql
fn between(g: &mut Generator, id: NodeId) -> Sql {
    let operands = [
        child(g, id, "this")?,
        child(g, id, "low")?,
        child(g, id, "high")?,
    ];
    coerce_date_comparison(g, &operands)?;
    g.between_sql(id)
}

// py: generators/sqlite.py::_is_sqlite_aggregate
fn is_sqlite_aggregate(ast: &Ast, func: NodeId) -> bool {
    !ast.is_any(func, &[Kind::Min, Kind::Max])
        || (ast.expressions(func).is_empty() && ast.get(func, "count").is_none())
}

// py: generators/sqlite.py::_has_aggregate_projection
fn has_aggregate_projection(g: &mut Generator, select: NodeId) -> bool {
    let projections = nodes(&g.ast, select, "expressions");
    if !g.flag(select, "having") {
        let windows = nodes(&g.ast, select, "windows");
        return projections.into_iter().any(|projection| {
            let filter = Some(is_sqlite_aggregate as fn(&Ast, NodeId) -> bool);
            projection_has_aggregate(&mut g.ast, projection, &windows, filter)
        });
    }
    projections.into_iter().any(|projection| {
        let pruned = |node: NodeId| {
            g.ast.is(node, Kind::Window) || g.ast[node].kind.is_subclass(Kind::Query)
        };
        g.ast.walk(projection, true).any(|node| {
            g.ast[node].kind.is_subclass(Kind::AggFunc)
                && is_sqlite_aggregate(&g.ast, node)
                && !std::iter::successors(Some(node), |&n| {
                    g.ast[n].parent.filter(|_| n != projection)
                })
                .any(pruned)
        })
    })
}

// py: generators/sqlite.py::SQLiteGenerator.group_sql
fn group(g: &mut Generator, id: NodeId) -> Sql {
    let expressions = nodes(&g.ast, id, "expressions");
    let empty = |&e: &NodeId| g.ast.is(e, Kind::Tuple) && g.ast.expressions(e).is_empty();
    if expressions.iter().any(empty) {
        let select = g.ast[id].parent.filter(|&p| g.ast.is(p, Kind::Select));
        if expressions.len() == 1
            && !["grouping_sets", "cube", "rollup", "totals"]
                .iter()
                .any(|key| g.flag(id, key))
            && let Some(select) = select
            && has_aggregate_projection(g, select)
        {
            return Ok(String::new());
        }
        g.unsupported("SQLite does not support GROUP BY ()")?;
    }
    g.group_sql(id)
}

// py: generators/sqlite.py::SQLiteGenerator.root_properties
fn root_properties(g: &mut Generator, id: NodeId) -> Sql {
    g.expressions(
        id,
        Expressions {
            indent: false,
            ..Expressions::default()
        },
    )
}

// py: generators/sqlite.py::SQLiteGenerator.offset_limit_modifiers
fn offset_limit_modifiers(
    g: &mut Generator,
    id: NodeId,
    fetch: bool,
    mut limit: Option<NodeId>,
) -> Result<[String; 2], SqlglotError> {
    let limit_all = |limit: NodeId| {
        g.ast.is(limit, Kind::Limit)
            && g.ast.child(limit, "expression").is_some_and(|e| {
                g.ast.is(e, Kind::Var) && g.ast.name(e).eq_ignore_ascii_case("ALL")
            })
    };
    if g.flag(id, "offset") && limit.is_none_or(limit_all) {
        let minus_one = g.ast.number("-1");
        limit = Some(make!(g.ast, Kind::Limit, expression = minus_one));
    }
    g.offset_limit_modifiers_base(id, fetch, limit)
}

// py: generators/sqlite.py::SQLiteGenerator.subquery_sql
fn subquery(g: &mut Generator, id: NodeId) -> Sql {
    if !["order", "limit", "offset"].iter().any(|k| g.flag(id, k)) {
        return g.subquery_sql(id);
    }
    let mut query = child(g, id, "this")?;
    let keys = ["order", "limit", "offset", "with_"];
    // Merge grouping modifiers unless doing so would overwrite an inner clause.
    if keys.iter().any(|k| g.flag(id, k) && g.flag(query, k)) {
        let source = make!(g.ast, Kind::Subquery, this = query);
        let star = make!(g.ast, Kind::Star);
        let outer = g.ast.select(&[star], false)?;
        query = g.ast.from_(outer, source, false);
    }
    for key in keys {
        if let Some(value) = g.ast.child(id, key) {
            g.ast.pop(value);
            g.ast.set(query, key, value);
        }
    }
    g.sql(query)
}

// py: generators/sqlite.py::SQLiteGenerator.autoincrementcolumnconstraint_sql
fn autoincrementcolumnconstraint(g: &mut Generator, id: NodeId) -> Sql {
    let keyed = g
        .ast
        .find_ancestor(id, &[Kind::ColumnDef])
        .is_some_and(|column| {
            g.ast
                .find(column, &[Kind::PrimaryKeyColumnConstraint], true)
                .is_some()
        });
    if keyed {
        return Ok(g.token_sql(crate::tokens::TokenType::AUTO_INCREMENT));
    }
    g.unsupported("SQLite AUTOINCREMENT requires an INTEGER PRIMARY KEY")?;
    Ok(String::new())
}

// py: generators/sqlite.py::SQLiteGenerator.insert_sql
fn insert(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "ignore") {
        g.ast.set(id, "ignore", false);
        g.ast.set(id, "alternative", "IGNORE");
    }
    g.insert_sql(id)
}

// py: generators/sqlite.py::SQLiteGenerator.rand_sql
fn rand(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.ast.get(id, "this").clone();
    let random = g.func("RANDOM", &[this])?;
    if ["this", "lower", "upper"].iter().any(|k| g.flag(id, k)) {
        return Ok(random);
    }
    // Keep 53 bits so even the largest draw is exactly representable.
    Ok(format!(
        "(CAST({random} & 9007199254740991 AS REAL) / 9007199254740992)"
    ))
}

// py: generators/sqlite.py::SQLiteGenerator.bitwiseandagg_sql
// py: generators/sqlite.py::SQLiteGenerator.bitwiseoragg_sql
// py: generators/sqlite.py::SQLiteGenerator.bitwisexoragg_sql
fn bitwise_agg(g: &mut Generator, id: NodeId, op: &str) -> Sql {
    g.unsupported(&format!(
        "BITWISE_{op} aggregation is not supported in SQLite"
    ))?;
    g.function_fallback_sql(id)
}

// py: generators/sqlite.py::SQLiteGenerator.jsonextractscalar_sql
fn jsonextractscalar(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "json_subtype") {
        // json_extract() keeps the JSON subtype on object/array results
        let args = ["this", "expression"].map(|key| g.ast.get(id, key).clone());
        return g.func("JSON_EXTRACT", &args);
    }
    helpers::arrow_json_extract_sql(g, id, None)
}

// py: generators/sqlite.py::SQLiteGenerator.attimezone_sql
fn attimezone(g: &mut Generator, id: NodeId) -> Sql {
    let now = crate::parsers::sqlite::sqlite_now(&mut g.ast);
    if !g.ast.eq(id, now) {
        return g.attimezone_sql(id);
    }
    // SQLite date functions accept 'now' directly and retain its milliseconds.
    let direct = g.ast[id].arg_key.as_deref() == Some("this")
        && g.ast[id]
            .parent
            .is_some_and(|p| g.ast.is_any(p, &[Kind::Date, Kind::TimeToStr]));
    if direct {
        return Ok("'now'".to_owned());
    }
    g.func("STRFTIME", &["'%Y-%m-%d %H:%M:%f'".into(), "'now'".into()])
}

// py: generators/sqlite.py::SQLiteGenerator.extract_sql
fn extract(g: &mut Generator, id: NodeId) -> Sql {
    let part = g.ast.name(id).to_uppercase();
    let format = match part.as_str() {
        "YEAR" => "%Y",
        "MONTH" | "QUARTER" => "%m",
        "DAY" => "%d",
        "DOY" | "DAYOFYEAR" => "%j",
        _ => return g.extract_sql(id),
    };
    let value = child(g, id, "expression")?;
    // PostgreSQL DATE_PART returns double precision even for integral fields.
    let unnested = g.ast.unnest(value);
    if !g.ast.is_type(unnested, &[DType::DATE]) || g.flag(id, "date_part") {
        return g.extract_sql(id);
    }
    let value = g.ast.copy(value);
    let format = g.ast.string(format);
    let mut field = make!(g.ast, Kind::TimeToStr, this = value, format);
    if part == "QUARTER" {
        // Adding 2 to the two-digit month coerces it to an integer before division.
        let two = g.ast.number("2");
        let sum = g.ast.binop(field, Kind::Add, &Convert::Node(two), false);
        let three = g.ast.number("3");
        field = g.ast.binop(sum, Kind::Div, &Convert::Node(three), false);
        g.ast.set(field, "typed", true);
    }
    // Default to REAL so division preserves fractions when EXTRACT is untyped.
    let dtype = match g.ast.is_type(id, &INTEGER_TYPES) {
        true => DType::INT,
        false => DType::DOUBLE,
    };
    let cast = g.ast.cast(field, &Value::DType(dtype), &[], false)?;
    g.sql(cast)
}

// py: generators/sqlite.py::SQLiteGenerator.add_sql
// py: generators/sqlite.py::SQLiteGenerator.sub_sql
fn add_or_sub(g: &mut Generator, id: NodeId) -> Sql {
    if let Some((base, modifier)) = date_delta_operands(g, id) {
        return date_delta(g, id, base, modifier);
    }
    let op = match g.ast.is(id, Kind::Add) {
        true => "+",
        false => "-",
    };
    g.binary(id, op)
}

// py: generators/sqlite.py::SQLiteGenerator._date_delta_sql
fn date_delta(g: &mut Generator, id: NodeId, base: NodeId, modifier: NodeId) -> Sql {
    let (unit_name, mut args) = date_modifiers(g, id, modifier)?;
    // DATE + INTERVAL can return DATE or TIMESTAMP depending on the source dialect.
    let func = if g.ast.is_type(id, &DATE_TYPES) {
        "DATE"
    } else if g.ast.is_type(id, &TIME_TYPES) {
        "TIME"
    } else if g.ast.is_type(id, TEMPORAL_TYPES)
        || matches!(unit_name.as_str(), "HOUR" | "MINUTE" | "SECOND")
        || g.ast.is(base, Kind::CurrentTimestamp)
        || g.ast.is_type(base, &DATETIME_TYPES)
    {
        "DATETIME"
    } else {
        if matches!(
            unit_name.as_str(),
            "DAY" | "WEEK" | "MONTH" | "QUARTER" | "YEAR"
        ) && (g.ast.type_of(base).is_none()
            || g.ast.is_type(base, &[DType::UNKNOWN])
            || g.ast.is_type(base, helpers::TEXT_TYPES))
        {
            g.unsupported(
                "SQLite DATE() may discard the time in interval arithmetic. Cast text operands \
                 to a temporal type, or qualify untyped columns and use annotate_types \
                 with the source schema.",
            )?;
        }
        "DATE"
    };
    args.insert(0, base);
    let args: Vec<Value> = args.into_iter().map(Value::Node).collect();
    g.func(func, &args)
}

// py: generators/sqlite.py::SQLiteGenerator._date_modifiers
fn date_modifiers(
    g: &mut Generator,
    id: NodeId,
    mut modifier: NodeId,
) -> Result<(String, Vec<NodeId>), SqlglotError> {
    let mut unit = g.ast.child(id, "unit");
    // An INTERVAL amount carries its own unit; unwrap it.
    if g.ast.is(modifier, Kind::Interval) {
        unit = unit.or_else(|| g.ast.child(modifier, "unit"));
        modifier = child(g, modifier, "this")?;
    }
    if g.ast.is_any(id, &[Kind::Sub, Kind::DateSub]) {
        modifier = negate_date_modifier(g, modifier)?;
    }

    // Plural units (e.g. Postgres INTERVAL '2 hours') are valid SQLite modifiers
    let name = unit.map_or_else(String::new, |unit| g.ast.name(unit).to_uppercase());
    let unit_name = name.strip_suffix('S').unwrap_or(&name).to_owned();
    let scaled = match unit_name.as_str() {
        "WEEK" => Some(("7", "DAY")),
        "QUARTER" => Some(("3", "MONTH")),
        _ => None,
    };
    if let Some((factor, to)) = scaled {
        let factor = g.ast.number(factor);
        modifier = g
            .ast
            .binop(modifier, Kind::Mul, &Convert::Node(factor), false);
        unit = Some(g.ast.var(Name::Str(to))?);
    }

    modifier = g.ast.unnest(modifier);
    let negative_number = g.ast.is(modifier, Kind::Neg)
        && g.ast
            .child(modifier, "this")
            .is_some_and(|this| g.ast.is_number(this));
    let modifier = match unit {
        Some(unit) if !g.ast.is(modifier, Kind::Literal) && !negative_number => {
            let suffix = format!(" {}", g.ast.name(unit));
            let paren = g.ast.paren(modifier, true);
            let suffix = g.ast.string(&suffix);
            make!(g.ast, Kind::DPipe, this = paren, expression = suffix)
        }
        _ => {
            let value = match g.ast.is_string(modifier) {
                true => g.ast.name(modifier).to_owned(),
                false => g.sql(modifier)?,
            };
            let text = match unit {
                Some(unit) => format!("{value} {}", g.ast.name(unit)),
                None => value,
            };
            g.ast.string(&text)
        }
    };
    let mut modifiers = vec![modifier];
    if matches!(unit_name.as_str(), "MONTH" | "QUARTER" | "YEAR") {
        // SQLite otherwise rolls overflowing days into the following month.
        if g.dialect.version >= (3, 46, 0) {
            modifiers.push(g.ast.string("floor"));
        } else {
            g.unsupported("Clamping month-end interval arithmetic requires SQLite 3.46+")?;
        }
    }
    Ok((unit_name, modifiers))
}

// py: generators/sqlite.py::SQLiteGenerator._negate_date_modifier
fn negate_date_modifier(g: &mut Generator, amount: NodeId) -> Result<NodeId, SqlglotError> {
    let amount = g.ast.unnest(amount);
    if g.ast.is(amount, Kind::Neg) {
        return child(g, amount, "this");
    }
    if g.ast.is(amount, Kind::Literal) {
        let name = g.ast.name(amount);
        let text = name.strip_prefix('+').unwrap_or(name);
        let negated = match text.strip_prefix('-') {
            Some(rest) => rest.to_owned(),
            None => format!("-{text}"),
        };
        return Ok(g.ast.string(&negated));
    }
    let bare = g.ast.is(amount, Kind::Column) || g.ast[amount].kind.is_subclass(Kind::Func);
    let this = match bare {
        true => amount,
        false => g.ast.paren(amount, false),
    };
    Ok(make!(g.ast, Kind::Neg, this))
}

// py: generators/sqlite.py::SQLiteGenerator.cast_sql
fn cast(g: &mut Generator, id: NodeId, safe_prefix: Option<&str>) -> Sql {
    let func = if g.ast.is_type(id, &[DType::DATE]) {
        "DATE"
    } else if g.ast.is_type(id, &DATETIME_TYPES) {
        "DATETIME"
    } else if g.ast.is_type(id, &[DType::TIME]) {
        "TIME"
    } else if g.ast.is_type(id, &[DType::JSON, DType::JSONB]) {
        "JSON"
    } else {
        return g.cast_sql_base(id, safe_prefix);
    };
    let this = g.ast.get(id, "this").clone();
    g.func(func, &[this])
}

// py: generators/sqlite.py::SQLiteGenerator.computedcolumnconstraint_sql
fn computedcolumnconstraint(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "data_type") {
        g.unsupported("SQLite generated columns do not support a data type")?;
    }
    let this = child(g, id, "this")?;
    let mut this_sql = g.sql(this)?;
    if !g.ast.is(this, Kind::Paren) {
        this_sql = format!("({this_sql})");
    }
    let storage = if g.flag(id, "persisted") {
        " STORED"
    } else {
        ""
    };
    let not_null = if g.flag(id, "not_null") {
        " NOT NULL"
    } else {
        ""
    };
    Ok(format!("AS {this_sql}{storage}{not_null}"))
}

// py: generators/sqlite.py::SQLiteGenerator.generateseries_sql
fn generateseries(g: &mut Generator, id: NodeId) -> Sql {
    let alias = g.ast[id]
        .parent
        .and_then(|parent| g.ast.child(parent, "alias"))
        .filter(|&alias| g.ast.is(alias, Kind::TableAlias));
    let column = alias.and_then(|alias| nodes(&g.ast, alias, "columns").first().copied());
    let (Some(alias), Some(column)) = (alias, column) else {
        return helpers::generate_series_sql(g, id, "GENERATE_SERIES", None);
    };
    g.ast.set(alias, "columns", Value::None);
    let name = g.ast.var(Name::Str("value"))?;
    let identifier = make!(g.ast, Kind::Identifier, this = "value", quoted = false);
    g.ast.replace(name, Value::None);
    let value = make!(g.ast, Kind::Column, this = identifier);
    let projection = make!(g.ast, Kind::Alias, this = value, alias = column);
    let select = g.ast.select(&[projection], false)?;
    let source = g.ast.copy(id);
    let select = g.ast.from_(select, source, false);
    let subquery = make!(g.ast, Kind::Subquery, this = select);
    g.sql(subquery)
}

// py: generators/sqlite.py::SQLiteGenerator.datediff_sql
fn datediff(g: &mut Generator, id: NodeId) -> Sql {
    let unit = match g.ast.text(id, "unit").to_uppercase() {
        unit if unit.is_empty() => "DAY".to_owned(),
        unit => unit,
    };
    let modifier = match unit == "DAY" && g.flag(id, "date_part_boundary") {
        true => Value::from(g.ast.string("start of day")),
        false => Value::None,
    };
    let this = g.ast.get(id, "this").clone();
    let end = g.func("JULIANDAY", &[this, modifier.clone()])?;
    let expression = g.ast.get(id, "expression").clone();
    let start = g.func("JULIANDAY", &[expression, modifier])?;
    let difference = format!("({end} - {start})");

    let factor = match unit.as_str() {
        "MONTH" => " / 30.0",
        "YEAR" => " / 365.0",
        "HOUR" => " * 24.0",
        "MINUTE" => " * 1440.0",
        "SECOND" => " * 86400.0",
        "MILLISECOND" => " * 86400000.0",
        "MICROSECOND" => " * 86400000000.0",
        "NANOSECOND" => " * 86400000000000.0",
        "DAY" => "",
        _ => {
            g.unsupported(&format!("DATEDIFF unsupported for '{unit}'."))?;
            ""
        }
    };
    Ok(format!("CAST({difference}{factor} AS INTEGER)"))
}

// py: generators/sqlite.py::SQLiteGenerator.groupconcat_sql
fn groupconcat(g: &mut Generator, id: NodeId) -> Sql {
    let node = g.ast[id]
        .parent
        .filter(|&p| g.ast.is(p, Kind::Filter))
        .unwrap_or(id);
    let windowed = g.ast[node].parent.is_some_and(|window| {
        g.ast.is(window, Kind::Window) && g.ast.child(window, "this") == Some(node)
    });
    if windowed
        && let Some(order) = g.ast.child(id, "this")
        && g.ast.is(order, Kind::Order)
    {
        g.unsupported("SQLite GROUP_CONCAT window functions do not support argument ORDER BY")?;
        let this = g.ast.get(order, "this").clone();
        g.ast.set(id, "this", this);
    }

    let mut this = g.ast.child(id, "this");
    if let Some(order) = this.filter(|&this| g.ast.is(this, Kind::Order)) {
        this = g.ast.child(order, "this");
    }
    let comma = g
        .ast
        .child(id, "separator")
        .is_some_and(|s| g.ast.is_string(s) && g.ast.name(s) == ",");
    if comma && this.is_some_and(|this| g.ast.is(this, Kind::Distinct)) {
        // DISTINCT aggregates accept one argument; SQLite already defaults to a comma.
        g.ast.set(id, "separator", Value::None);
    }

    let options = GroupConcat {
        func_name: "GROUP_CONCAT",
        sep: None,
        within_group: false,
        ..GroupConcat::default()
    };
    helpers::groupconcat_sql(g, id, options)
}

// py: generators/sqlite.py::SQLiteGenerator._greatest_least_sql
fn greatest_least(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    if g.ast.expressions(id).is_empty() {
        return g.sql_key(id, "this");
    }
    if g.ast.get(id, "ignore_nulls") == &Value::Bool(false) {
        return g.rename_func_sql(name, id);
    }
    // SQLite's multi-argument MAX/MIN return NULL if any argument is NULL.
    g.rewrite_extremum_sql(id, name, true)
}

// py: generators/sqlite.py::SQLiteGenerator.TRANSFORMS
fn jsonobjectagg(g: &mut Generator, id: NodeId) -> Sql {
    g.jsonobject_sql_named(id, "JSON_GROUP_OBJECT")
}

// py: generators/sqlite.py::SQLiteGenerator.windowspec_sql
fn windowspec(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.text(id, "kind").eq_ignore_ascii_case("RANGE")
        && g.ast.text(id, "start").eq_ignore_ascii_case("CURRENT ROW")
        && g.ast.get(id, "end").is_none()
    {
        return Ok("RANGE CURRENT ROW".to_owned());
    }
    g.windowspec_sql(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_column_definitions_are_rewritten() {
        let mut ast = crate::ast::Ast::new();
        let node = ast.number("1");
        assert_eq!(generated_to_auto_increment(&mut ast, node), Ok(node));
    }
}
