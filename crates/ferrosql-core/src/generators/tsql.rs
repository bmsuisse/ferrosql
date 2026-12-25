//! Port of `sqlglot/generators/tsql.py`.

use std::collections::HashMap;

use super::GeneratorPort;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers::{self, StrPosition};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::expressions::{Convert, Name, PyScalar};
use crate::generator::{Expressions, Generator, GeneratorHooks, GeneratorOptions, Sql, SqlFn};
use crate::not_ported;
use crate::time::format_time;
use crate::transforms::{self, preprocess};

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &[
        "createable_sql",
        "options_modifier",
        "_native_dayofweek_sql",
        "scope_resolution",
        "set_operations",
        "select_sql",
    ],
    hooks,
    method,
    transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.expr.scope_resolution = |_, this, rhs| {
        let scope = match this {
            Value::Str(text) => text,
            _ => String::new(),
        };
        Ok(format!("{scope}::{rhs}"))
    };
    hooks.expr.native_dayofweek_sql = native_dayofweek;
    hooks.query.set_operations = set_operations;
    hooks.query.options_modifier = options_modifier;
    hooks.query.createable_sql = createable;
    hooks.query.lateral_op = lateral_op;
}

fn method(kind: Kind) -> Option<SqlFn> {
    let method: SqlFn = match kind {
        Kind::Alter => alter,
        Kind::Boolean => boolean,
        Kind::Coalesce => coalesce,
        Kind::ColumnDef => columndef,
        Kind::Commit => commit,
        Kind::Constraint => constraint,
        Kind::Convert => convert,
        Kind::Count => count,
        Kind::CountIf => countif,
        Kind::Create => create,
        Kind::DPipe => dpipe,
        Kind::DateDiff => datediff,
        Kind::DateTrunc => datetrunc,
        Kind::Drop => drop_statement,
        Kind::Execute | Kind::ExecuteSql => execute,
        Kind::Extract => extract,
        Kind::Identifier => identifier,
        Kind::IfBlock => ifblock,
        Kind::Into => into,
        Kind::Is => is,
        Kind::IsAscii => isascii,
        Kind::Left => |g, id| uncast_text(g, id, "LEFT"),
        Kind::Length => |g, id| uncast_text(g, id, "LEN"),
        Kind::Offset => |g, id| Ok(format!("{} ROWS", g.offset_sql(id)?)),
        Kind::Partition => partition,
        Kind::QueryOption => queryoption,
        Kind::Returning => returning,
        Kind::ReturnsProperty => returnsproperty,
        Kind::Right => |g, id| uncast_text(g, id, "RIGHT"),
        Kind::Rollback => rollback,
        Kind::Select => select,
        Kind::SetItem => setitem,
        Kind::SplitPart => splitpart,
        Kind::StoredProcedure => storedprocedure,
        Kind::TimeFromParts => timefromparts,
        Kind::TimestampFromParts => timestampfromparts,
        Kind::Transaction => transaction,
        Kind::Version => version,
        Kind::WhileBlock => whileblock,
        _ => return None,
    };
    Some(method)
}

// py: generators/tsql.py::TSQLGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::AnyValue => helpers::any_value_to_max_sql,
        Kind::AutoIncrementColumnConstraint => |_, _| Ok("IDENTITY".to_owned()),
        Kind::Chr => |g, id| g.chr_sql_named(id, "CHAR"),
        Kind::CTE | Kind::Subquery => {
            |g, id| preprocess(g, id, &[qualify_derived_table_outputs], None)
        }
        Kind::DateAdd | Kind::TimestampAdd => {
            |g, id| helpers::date_delta_sql(g, id, "DATEADD", false)
        }
        Kind::TsOrDsAdd => |g, id| helpers::date_delta_sql(g, id, "DATEADD", true),
        Kind::TsOrDsDiff => |g, id| helpers::date_delta_sql(g, id, "DATEDIFF", false),
        Kind::DateStrToDate => helpers::datestrtodate_sql,
        Kind::Day | Kind::Month | Kind::Year => {
            |g, id| helpers::remove_ts_or_ds_to_date(g, id, None, &["this"])
        }
        Kind::DayOfYear => |g, id| {
            let this = g.ast.get(id, "this").clone();
            g.func("DATEPART", &["DAYOFYEAR".into(), this])
        },
        Kind::Filter => helpers::no_filter_sql,
        Kind::GeneratedAsIdentityColumnConstraint => {
            helpers::generatedasidentitycolumnconstraint_sql
        }
        Kind::GroupConcat => string_agg,
        Kind::JSONExtract | Kind::JSONExtractScalar => json_extract,
        Kind::LastDay => |g, id| {
            let this = g.ast.get(id, "this").clone();
            g.func("EOMONTH", &[this])
        },
        Kind::MD5 => |g, id| hashbytes(g, id, "MD5"),
        Kind::SHA | Kind::SHA1Digest => |g, id| hashbytes(g, id, "SHA1"),
        Kind::SHA2 | Kind::SHA2Digest => sha2,
        Kind::Max => helpers::max_or_greatest,
        Kind::Min => helpers::min_or_least,
        Kind::NumberToStr | Kind::TimeToStr => format_call,
        Kind::StrPosition => |g, id| {
            let options = StrPosition {
                func_name: "CHARINDEX",
                supports_position: true,
                ..StrPosition::default()
            };
            helpers::strposition_sql(g, id, options)
        },
        Kind::TemporaryProperty => |_, _| Ok(String::new()),
        Kind::TimeStrToTime => timestrtotime,
        Kind::Trim => |g, id| helpers::trim_sql(g, id, ""),
        Kind::TimestampTrunc => |g, id| {
            let [unit, this] = ["unit", "this"].map(|key| g.ast.get(id, key).clone());
            g.func("DATETRUNC", &[unit, this])
        },
        Kind::Trunc => |g, id| {
            let [this, mut decimals] = ["this", "decimals"].map(|key| g.ast.get(id, key).clone());
            if !decimals.truthy() {
                decimals = g.ast.number("0").into();
            }
            let one = g.ast.number("1");
            g.func("ROUND", &[this, decimals, one.into()])
        },
        Kind::Uuid => |_, _| Ok("NEWID()".to_owned()),
        _ => return None,
    };
    Some(entry)
}

/// The dialect `TSQL()`, which the module reads class attributes of.
fn tsql() -> Result<Dialect, SqlglotError> {
    Dialect::get_or_raise("tsql")
}

/// `node.sql()`: the base dialect.
pub(crate) fn base_sql(g: &mut Generator, id: NodeId) -> Sql {
    let base = Dialect::get_or_raise("")?;
    base.generate(&mut g.ast, id, GeneratorOptions::default())
}

fn literal(g: &mut Generator, text: &str) -> Sql {
    let node = g.ast.string(text);
    g.sql(node)
}

/// ` f"{self.sql(e, key)}"` with `prefix` when it is not empty.
fn prefixed(g: &mut Generator, id: NodeId, key: &str, prefix: &str) -> Sql {
    let sql = g.sql_key(id, key)?;
    Ok(match sql.is_empty() {
        true => sql,
        false => format!("{prefix}{sql}"),
    })
}

fn rename(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    helpers::rename_func(g, id, name)
}

// ---- TRANSFORMS ----

// py: generators/tsql.py::_format_sql
fn format_call(g: &mut Generator, id: NodeId) -> Sql {
    let Some(fmt) = g.ast.child(id, "format") else {
        return Err(SqlglotError::Value("'format'".to_owned()));
    };
    let fmt_sql = if g.ast.is(id, Kind::NumberToStr) {
        g.sql(fmt)?
    } else if g.ast.is_string(fmt) {
        let mapping: HashMap<String, String> = tsql()?
            .inverse_time_mapping
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let mapped = format_time(g.ast.name(fmt), &mapping, None);
        literal(g, mapped.as_deref().unwrap_or("None"))?
    } else {
        match helpers::generator_format_time(g, id)?.filter(|sql| !sql.is_empty()) {
            Some(sql) => sql,
            None => g.sql(fmt)?,
        }
    };
    let [this, culture] = ["this", "culture"].map(|key| g.ast.get(id, key).clone());
    g.func("FORMAT", &[this, fmt_sql.into(), culture])
}

fn hashbytes(g: &mut Generator, id: NodeId, algorithm: &str) -> Sql {
    let this = g.ast.get(id, "this").clone();
    let name = g.ast.string(algorithm);
    g.func("HASHBYTES", &[name.into(), this])
}

// py: generators/tsql.py::_sha2_sql
fn sha2(g: &mut Generator, id: NodeId) -> Sql {
    let length = match g.ast.child(id, "length") {
        Some(length) => base_sql(g, length)?,
        None => "256".to_owned(),
    };
    hashbytes(g, id, &format!("SHA2_{length}"))
}

// py: generators/tsql.py::_string_agg_sql
fn string_agg(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = g.ast.child(id, "this");
    if let Some(distinct) = transforms::find_in_scope(&g.ast, id, Kind::Distinct) {
        // exp.Distinct can appear below an exp.Order or an exp.GroupConcat expression
        g.unsupported("T-SQL STRING_AGG doesn't support DISTINCT.")?;
        g.ast.pop(distinct);
        let first = g.ast.expressions(distinct).first().and_then(Value::as_node);
        let Some(first) = first else {
            return Err(SqlglotError::Value("list index out of range".to_owned()));
        };
        this = Some(first);
    }

    let mut order = String::new();
    if let Some(node) = g.ast.child(id, "this")
        && g.ast.is(node, Kind::Order)
    {
        if let Some(ordered) = g.ast.child(node, "this") {
            g.ast.pop(ordered);
            this = Some(ordered);
        }
        // Order has a leading space
        let sql = g.sql(node)?;
        let sql: String = sql.chars().skip(1).collect();
        order = format!(" WITHIN GROUP ({sql})");
    }

    let separator = match g.ast.child(id, "separator") {
        Some(separator) => separator,
        None => g.ast.string(","),
    };
    let args = g.format_args(&[this.into(), separator.into()], ", ")?;
    Ok(format!("STRING_AGG({args}){order}"))
}

// py: generators/tsql.py::qualify_derived_table_outputs
fn qualify_derived_table_outputs(
    ast: &mut crate::ast::Ast,
    expression: NodeId,
) -> Result<NodeId, SqlglotError> {
    let Some(alias) = ast.child(expression, "alias") else {
        return Ok(expression);
    };
    let Some(query) = ast.child(expression, "this") else {
        return Ok(expression);
    };
    if !ast.is(alias, Kind::TableAlias)
        || ast.get(alias, "columns").truthy()
        || !ast.is(query, Kind::Query)
    {
        return Ok(expression);
    }

    // The unaliased column projections, which are replaced by new aliases
    let selects = ast.selects(query)?;
    let unaliased: Vec<usize> = selects
        .iter()
        .enumerate()
        .filter(|&(_, &select)| ast.is(select, Kind::Column))
        .map(|(index, _)| index)
        .collect();
    qualify_outputs(ast, query)?;

    // Preserve the quoting information of columns for newly added Alias nodes
    let selects = ast.selects(query)?;
    for index in unaliased {
        let Some(&alias) = selects.get(index) else {
            continue;
        };
        if let Some(column) = ast.child(alias, "this")
            && let Some(identifier) = ast.child(column, "this")
            && ast.is(identifier, Kind::Identifier)
            && let Some(name) = ast.child(alias, "alias")
        {
            let quoted = ast.get(identifier, "quoted").clone();
            ast.set(name, "quoted", quoted);
        }
    }
    Ok(expression)
}

/// `qualify_outputs` of a query without outer columns, under the `TSQL` dialect.
// py: optimizer/qualify_columns.py::qualify_outputs
fn qualify_outputs(ast: &mut crate::ast::Ast, query: NodeId) -> Result<(), SqlglotError> {
    // Python only writes the new projections back into a Select
    if !ast.is(query, Kind::Select) {
        return Ok(());
    }
    let dialect = tsql()?;
    let selects = ast.selects(query)?;
    let mut new_selections = Vec::with_capacity(selects.len());
    for (index, mut selection) in selects.into_iter().enumerate() {
        if ast.is(selection, Kind::QueryTransform) {
            break;
        }
        if ast.is(selection, Kind::Subquery) {
            if ast.output_name(selection).is_empty() {
                let identifier = ast.identifier(&format!("_col_{index}"), None);
                let args = [("this", selection.into()), ("alias", identifier.into())];
                selection = ast.create(Kind::Alias, args);
            }
        } else if !ast.is_any(selection, &[Kind::Alias, Kind::Aliases]) && !ast.is_star(selection) {
            let unwrapped = ast.unnest(selection);
            let source = if ast.is(unwrapped, Kind::Column) {
                ast.child(unwrapped, "this")
            } else if ast.is(unwrapped, Kind::Dot) {
                ast.child(unwrapped, "expression")
            } else {
                None
            };
            let source = source.filter(|&node| ast.is(node, Kind::Identifier));
            let mut name = ast.output_name(selection).to_owned();
            if name.is_empty() {
                let kind = ast[selection].kind;
                let default = dialect
                    .default_projection_names
                    .iter()
                    .find(|(found, _)| *found == kind);
                name = default.map_or_else(
                    || format!("_col_{index}"),
                    |(_, name)| (*name).to_owned(),
                );
            }
            selection = ast.alias_(selection, Some(Name::Str(&name)), None, None, false)?;
            if let Some(identifier) = ast.child(selection, "alias") {
                match source {
                    Some(source) => {
                        if ast.get(source, "quoted").truthy() {
                            ast.set(identifier, "quoted", true);
                        }
                    }
                    // TSQL is case insensitive, so `normalize_identifier` lowercases
                    None => {
                        let lower = ast.name(identifier).to_lowercase();
                        ast.set(identifier, "this", lower);
                    }
                }
            }
        }
        new_selections.push(Value::Node(selection));
    }
    if !new_selections.is_empty() {
        ast.set(query, "expressions", Value::List(new_selections));
    }
    Ok(())
}

// py: generators/tsql.py::_json_extract_sql
fn json_extract(g: &mut Generator, id: NodeId) -> Sql {
    let [this, path] = ["this", "expression"].map(|key| g.ast.get(id, key).clone());
    if g.ast.is(id, Kind::JSONExtractScalar) && g.flag(id, "scalar_only") {
        return g.func("JSON_VALUE", &[this, path]);
    }
    let json_query = g.func("JSON_QUERY", &[this.clone(), path.clone()])?;
    if g.flag(id, "json_query") {
        return Ok(json_query);
    }
    let json_value = g.func("JSON_VALUE", &[this, path])?;
    g.func("ISNULL", &[json_query.into(), json_value.into()])
}

// py: generators/tsql.py::_timestrtotime_sql
fn timestrtotime(g: &mut Generator, id: NodeId) -> Sql {
    let sql = helpers::timestrtotime_sql(g, id, false)?;
    if !g.flag(id, "zone") {
        return Ok(sql);
    }
    // Without AT TIME ZONE 'UTC', casting back to DATETIME2 just drops the time zone
    let zone = g.ast.string("UTC");
    let args = [("this", sql.into()), ("zone", zone.into())];
    let node = g.ast.create(Kind::AtTimeZone, args);
    g.sql(node)
}

// ---- methods ----

// py: generators/tsql.py::TSQLGenerator.datetrunc_sql
fn datetrunc(g: &mut Generator, id: NodeId) -> Sql {
    g.warn_unsupported_arg(id, "zone")?;
    g.warn_unsupported_arg(id, "century_from_zero")?;
    let expr = g.ast.unit(id);
    let unit = match expr {
        Some(week) if g.ast.is(week, Kind::WeekStart) => {
            let name = match g.ast.name(week).eq_ignore_ascii_case("MONDAY") {
                true => "ISO_WEEK",
                false => helpers::weekstart_name(g, week)?,
            };
            Some(g.ast.var(Name::Str(name))?)
        }
        _ => {
            if let Some(expr) = expr
                && g.ast.is_string(expr)
                && ["WEEK_OF_MONTH", "WEEK_OF_YEAR"]
                    .contains(&g.ast.name(expr).to_uppercase().as_str())
            {
                let message = format!("Unexpected interval unit: {}", g.ast.name(expr));
                g.unsupported(&message)?;
            }
            let unit = helpers::unit_to_var(&mut g.ast, id, "DAY");
            match unit {
                Some(node)
                    if g.ast.is(node, Kind::Var)
                        && g.ast.name(node).eq_ignore_ascii_case("ISOWEEK") =>
                {
                    Some(g.ast.var(Name::Str("ISO_WEEK"))?)
                }
                unit => unit,
            }
        }
    };
    let this = g.ast.get(id, "this").clone();
    g.func("DATETRUNC", &[unit.into(), this])
}

/// `exp.select("*").from_(query.subquery("_l_0", copy=False), copy=False)`.
fn select_star_from(g: &mut Generator, query: NodeId) -> Result<NodeId, SqlglotError> {
    let select = g
        .ast
        .select_from_subquery(query, Some(Name::Str("_l_0")), false)?;
    let star = g.ast.create(Kind::Star, []);
    g.ast.set(select, "expressions", vec![star]);
    Ok(select)
}

// py: generators/tsql.py::TSQLGenerator.select_sql
fn select(g: &mut Generator, id: NodeId) -> Sql {
    prepare_limit_offset(g, id)?;
    // `SELECT ... FETCH FIRST 1 ROWS ONLY UNION ALL SELECT ...`
    let in_set_operation = g.ast[id]
        .parent
        .is_some_and(|parent| g.ast.is(parent, Kind::SetOperation));
    if in_set_operation
        && g.ast
            .child(id, "limit")
            .is_some_and(|limit| g.ast.is(limit, Kind::Fetch))
    {
        let select = select_star_from(g, id)?;
        return g.sql(select);
    }
    g.select_sql(id)
}

// py: generators/tsql.py::TSQLGenerator.set_operations
fn set_operations(g: &mut Generator, id: NodeId) -> Sql {
    const SET_OP_MODIFIERS: [&str; 5] = ["limit", "offset", "order", "for_", "options"];
    let limit = g.ast.child(id, "limit");
    let offset = g.ast.child(id, "offset");
    let order = g.ast.child(id, "order");

    // Set operations cannot order by the CASE used to emulate null ordering,
    // or by expressions that aren't in their select list.
    let mut wrap_order = false;
    if let Some(order) = order {
        let selects: Vec<NodeId> = g
            .ast
            .selects(id)?
            .into_iter()
            .map(|select| g.ast.unnest(g.ast.unalias(select)))
            .collect();
        for ordered in g.nodes(order, "expressions") {
            let Some(this) = g.ast.child(ordered, "this") else {
                continue;
            };
            let this = g.ast.unnest(this);
            if g.ast.is_int(this) {
                continue;
            }
            let desc = g.flag(ordered, "desc");
            let nulls_first = g.flag(ordered, "nulls_first");
            let emulate = desc == nulls_first;
            if emulate
                || (!g.ast.is(this, Kind::Column)
                    && !selects.iter().any(|&select| g.ast.eq(select, this)))
            {
                wrap_order = true;
                break;
            }
        }
    }

    let is = |g: &Generator, node: Option<NodeId>, kind| node.is_some_and(|n| g.ast.is(n, kind));
    if wrap_order
        || (is(g, limit, Kind::Limit) && offset.is_none())
        || (order.is_none() && (offset.is_some() || is(g, limit, Kind::Fetch)))
    {
        let select = select_star_from(g, id)?;
        // py: generator.py::Generator._move_ctes_to_top_level
        let select = if g.ast[select].parent.is_none()
            && g.flags
                .expressions_without_nested_ctes
                .contains(&g.ast[select].kind)
            && g.ast
                .find_all(select, &[Kind::With], true)
                .any(|node| g.ast[node].parent != Some(select))
        {
            transforms::move_ctes_to_top_level(&mut g.ast, select)?
        } else {
            select
        };
        for key in SET_OP_MODIFIERS {
            let value = g.ast.get(id, key).clone();
            if value.truthy() {
                g.ast.set(id, key, Value::None);
                g.ast.set(select, key, value);
            }
        }
        return g.sql(select);
    }

    prepare_limit_offset(g, id)?;
    g.set_operations_base(id)
}

// py: generators/tsql.py::TSQLGenerator._prepare_limit_offset
fn prepare_limit_offset(g: &mut Generator, id: NodeId) -> Result<(), SqlglotError> {
    let limit = g.ast.child(id, "limit");
    let mut offset = g.ast.child(id, "offset");

    if limit.is_some_and(|limit| g.ast.is(limit, Kind::Fetch)) && offset.is_none() {
        // T-SQL requires an ORDER BY + OFFSET clause in order to FETCH
        let zero = g.ast.number("0");
        let node = g.ast.create(Kind::Offset, [("expression", zero.into())]);
        g.ast.set(id, "offset", node);
        offset = Some(node);
    }

    if offset.is_some() {
        if g.ast.child(id, "order").is_none() {
            // ORDER BY is required in order to use OFFSET, so we use a noop order by
            let null = g.ast.create(Kind::Null, []);
            let select = g.ast.select(&[null], true)?;
            let subquery = g.ast.subquery(select, None, true)?;
            g.ast.order_by(id, &[subquery], true, false)?;
        }
        if let Some(limit) = limit
            && g.ast.is(limit, Kind::Limit)
            && !g.is_limit_all(limit)
        {
            // TOP and OFFSET can't be combined, so FETCH replaces TOP
            let direction = ("direction", Value::Str("FIRST".to_owned()));
            let count = ("count", g.ast.get(limit, "expression").clone());
            let fetch = g.ast.create(Kind::Fetch, [direction, count]);
            g.ast.replace(limit, fetch);
        }
    }
    Ok(())
}

// py: generators/tsql.py::TSQLGenerator._native_dayofweek_sql
fn native_dayofweek(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.ast.get(id, "this").clone();
    g.func("DATEPART", &["WEEKDAY".into(), this])
}

// py: generators/tsql.py::TSQLGenerator.convert_sql
fn convert(g: &mut Generator, id: NodeId) -> Sql {
    let name = match g.flag(id, "safe") {
        true => "TRY_CONVERT",
        false => "CONVERT",
    };
    let args = ["this", "expression", "style"].map(|key| g.ast.get(id, key).clone());
    g.func(name, &args)
}

// py: generators/tsql.py::TSQLGenerator.queryoption_sql
fn queryoption(g: &mut Generator, id: NodeId) -> Sql {
    const OPTIONS_THAT_REQUIRE_EQUAL: [&str; 3] =
        ["MAX_GRANT_PERCENT", "MIN_GRANT_PERCENT", "LABEL"];
    let option = g.sql_key(id, "this")?;
    let value = g.sql_key(id, "expression")?;
    if value.is_empty() {
        return Ok(option);
    }
    let equal = match OPTIONS_THAT_REQUIRE_EQUAL.contains(&option.as_str()) {
        true => "= ",
        false => "",
    };
    Ok(format!("{option} {equal}{value}"))
}

// py: generators/tsql.py::TSQLGenerator.lateral_op
fn lateral_op(g: &mut Generator, id: NodeId) -> Sql {
    Ok(match g.ast.get(id, "cross_apply") {
        Value::Bool(true) => "CROSS APPLY".to_owned(),
        Value::Bool(false) => "OUTER APPLY".to_owned(),
        _ => {
            g.unsupported("LATERAL clause is not supported.")?;
            "LATERAL".to_owned()
        }
    })
}

/// `str(total - node.to_py())` for an `int` or `Decimal` literal.
// ponytail: i128 digits and no scientific notation for a tiny zero, unlike Python's `Decimal`
fn subtract_from(g: &Generator, total: usize, id: NodeId) -> Result<String, SqlglotError> {
    let number = match g.ast.to_py(id)? {
        PyScalar::Int(text) | PyScalar::Decimal(text) => Some(text),
        _ => None,
    };
    number
        .and_then(|number| {
            let (mantissa, exponent) = number.split_once(['e', 'E']).unwrap_or((&number, "0"));
            let (int, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
            let digits: i128 = format!("{int}{fraction}").parse().ok()?;
            let scale = exponent.parse::<i64>().ok()? - fraction.len() as i64;
            let places = u32::try_from((-scale).max(0)).ok()?;
            let unit = 10i128.checked_pow(places)?;
            let shift = u32::try_from(scale + i64::from(places)).ok()?;
            let value = unit
                .checked_mul(total as i128)?
                .checked_sub(digits.checked_mul(10i128.checked_pow(shift)?)?)?;
            if places == 0 {
                return Some(value.to_string());
            }
            let sign = if value < 0 { "-" } else { "" };
            let (int, fraction) = (value / unit, value.unsigned_abs() % unit.unsigned_abs());
            let width = places as usize;
            Some(format!("{sign}{}.{fraction:0width$}", int.unsigned_abs()))
        })
        .ok_or_else(|| not_ported("generators/tsql.py::TSQLGenerator.splitpart_sql"))
}

// py: generators/tsql.py::TSQLGenerator.splitpart_sql
fn splitpart(g: &mut Generator, id: NodeId) -> Sql {
    let [this, delimiter, part_index] =
        ["this", "delimiter", "part_index"].map(|key| g.ast.child(id, key));
    let split_count = this.map_or(1, |this| g.ast.name(this).split('.').count());
    let literals = [this, delimiter, part_index]
        .iter()
        .all(|arg| arg.is_some_and(|arg| g.ast.is(arg, Kind::Literal)));
    match (this, part_index) {
        (Some(this), Some(part_index))
            if literals
                && delimiter.is_some_and(|delimiter| g.ast.name(delimiter) == ".")
                && split_count <= 4 =>
        {
            let part = subtract_from(g, split_count + 1, part_index)?;
            let part = g.ast.number(&part);
            g.func("PARSENAME", &[this.into(), part.into()])
        }
        _ => {
            g.unsupported(
                "SPLIT_PART can be transpiled to PARSENAME only for '.' delimiter and literal values",
            )?;
            Ok(String::new())
        }
    }
}

// py: generators/tsql.py::TSQLGenerator.extract_sql
fn extract(g: &mut Generator, id: NodeId) -> Sql {
    let source = g.ast.child(id, "expression");
    if g.flag(id, "uses_session_timezone")
        && source.is_some_and(|source| g.ast.is_type(source, &[DType::TIMESTAMPTZ]))
    {
        let name = g
            .ast
            .child(id, "this")
            .map_or_else(String::new, |this| g.ast.name(this).to_uppercase());
        g.unsupported(&format!(
            "Extracting {name} from TIMESTAMPTZ depends on the source session time zone. \
             Use AT TIME ZONE on the input to make the time zone explicit."
        ))?;
    }

    let mut result = if g.flag(id, "zero_based_dow") {
        // The earliest SQL Server date was a Monday, so the dividend is always positive
        let source = super::operand(source)?;
        let date = g.cast_node(source, DType::DATE, true)?;
        let epoch = g.ast.string("00010101");
        let unit = g.ast.var(Name::Str("DAY"))?;
        let args = [
            ("this", date.into()),
            ("expression", epoch.into()),
            ("unit", unit.into()),
        ];
        let days = g.ast.create(Kind::DateDiff, args);
        let sum = g.ast.binop(days, Kind::Add, &Convert::Number("1"), false);
        g.ast.binop(sum, Kind::Mod, &Convert::Number("7"), false)
    } else {
        let part = g.ast.child(id, "this");
        let mut name = String::new();
        if let Some(part) = part
            && (!g.flag(id, "date_part") || g.ast.is_any(part, &[Kind::Var, Kind::Literal]))
        {
            name = g.ast.name(part).to_uppercase();
        }
        if name != "DOY" {
            let mapped = match name.as_str() {
                "ISOWEEK" | "WEEKISO" => Some("ISO_WEEK"),
                "DAYOFWEEK" => Some("WEEKDAY"),
                "TIMEZONE_MINUTE" => Some("TZOFFSET"),
                _ => None,
            };
            let part = mapped.map_or_else(|| Value::from(part), Value::from);
            let expression = g.ast.get(id, "expression").clone();
            return g.func("DATEPART", &[part, expression]);
        }
        let Some(source) = source else {
            return Err(SqlglotError::Value("'expression'".to_owned()));
        };
        let this = g.ast.copy(source);
        g.ast.create(Kind::DayOfYear, [("this", this.into())])
    };

    let data_type = g.ast.type_of(id);
    match data_type {
        Some(data_type) if !g.ast.is_type(id, &[DType::INT, DType::UNKNOWN]) => {
            result = g.ast.cast(result, &Value::Node(data_type), &[], false)?;
        }
        _ if g.ast.is(result, Kind::Mod) => result = g.ast.paren(result, false),
        _ => {}
    }
    g.sql(result)
}

/// Sets `key` to `0` when it is absent.
fn default_zero(g: &mut Generator, id: NodeId, key: &'static str) {
    if g.ast.get(id, key).is_none() {
        let zero = g.ast.number("0");
        g.ast.set(id, key, zero);
    }
}

/// Removes `key`, which T-SQL does not support.
fn drop_arg(g: &mut Generator, id: NodeId, key: &str, message: &str) -> Result<(), SqlglotError> {
    if let Some(node) = g.ast.child(id, key) {
        g.ast.pop(node);
        g.unsupported(message)?;
    }
    Ok(())
}

// py: generators/tsql.py::TSQLGenerator.timefromparts_sql
fn timefromparts(g: &mut Generator, id: NodeId) -> Sql {
    drop_arg(
        g,
        id,
        "nano",
        "Specifying nanoseconds is not supported in TIMEFROMPARTS.",
    )?;
    default_zero(g, id, "fractions");
    default_zero(g, id, "precision");
    rename(g, id, "TIMEFROMPARTS")
}

// py: generators/tsql.py::TSQLGenerator.timestampfromparts_sql
fn timestampfromparts(g: &mut Generator, id: NodeId) -> Sql {
    drop_arg(
        g,
        id,
        "zone",
        "Time zone is not supported in DATETIMEFROMPARTS.",
    )?;
    drop_arg(
        g,
        id,
        "nano",
        "Specifying nanoseconds is not supported in DATETIMEFROMPARTS.",
    )?;
    default_zero(g, id, "milli");
    rename(g, id, "DATETIMEFROMPARTS")
}

// py: generators/tsql.py::TSQLGenerator.setitem_sql
fn setitem(g: &mut Generator, id: NodeId) -> Sql {
    // T-SQL does not use '=' in SET, except when the left side is a variable
    if let Some(this) = g.ast.child(id, "this")
        && g.ast.is(this, Kind::EQ)
        && let Some(left) = g.ast.child(this, "this")
        && !g.ast.is(left, Kind::Parameter)
    {
        let left = g.sql(left)?;
        return Ok(format!("{left} {}", g.sql_key(this, "expression")?));
    }
    g.setitem_sql(id)
}

// py: generators/tsql.py::TSQLGenerator.boolean_sql
fn boolean(g: &mut Generator, id: NodeId) -> Sql {
    let bit_parent = g.ast[id].parent.is_some_and(|parent| {
        matches!(
            g.ast[parent].kind,
            Kind::EQ | Kind::NEQ | Kind::Is | Kind::In | Kind::Select | Kind::Alias
        )
    });
    let in_values = g
        .ast
        .find_ancestor(id, &[Kind::Values, Kind::Select])
        .is_some_and(|node| g.ast.is(node, Kind::Values));
    let value = g.ast.this(id).truthy();
    let sql = match (bit_parent || in_values, value) {
        (true, true) => "1",
        (true, false) => "0",
        (false, true) => "(1 = 1)",
        (false, false) => "(1 = 0)",
    };
    Ok(sql.to_owned())
}

// py: generators/tsql.py::TSQLGenerator.is_sql
fn is(g: &mut Generator, id: NodeId) -> Sql {
    let negate = g.flag(id, "negate");
    let boolean = g
        .ast
        .child(id, "expression")
        .is_some_and(|expression| g.ast.is(expression, Kind::Boolean));
    let op = match (boolean, negate) {
        (true, true) => "<>",
        (true, false) => "=",
        (false, true) => "IS NOT",
        (false, false) => "IS",
    };
    g.binary(id, op)
}

// py: generators/tsql.py::TSQLGenerator.createable_sql
fn createable(g: &mut Generator, id: NodeId, _: &mut Vec<(crate::dialects::PropertiesLocation, NodeId)>) -> Sql {
    let sql = g.sql_key(id, "this")?;
    let start = g.dialect.identifier_start;
    let temporary = g.ast.child(id, "properties").is_some_and(|properties| {
        g.nodes(properties, "expressions")
            .iter()
            .any(|&prop| g.ast.is(prop, Kind::TemporaryProperty))
    });
    if !temporary || sql.starts_with('#') || sql.starts_with(&format!("{start}#")) {
        return Ok(sql);
    }
    Ok(match sql.strip_prefix(start) {
        Some(rest) => format!("{start}#{rest}"),
        None => format!("#{sql}"),
    })
}

/// `exp.column(name).eq(value)`.
fn column_equals(g: &mut Generator, name: &str, value: &str) -> Result<NodeId, SqlglotError> {
    let column = g
        .ast
        .column(Name::Str(name), [None, None, None], &[], None, true)?;
    let value = g.ast.string(value);
    let args = [("this", column.into()), ("expression", value.into())];
    Ok(g.ast.create(Kind::EQ, args))
}

// py: generators/tsql.py::TSQLGenerator.create_sql
fn create(g: &mut Generator, id: NodeId) -> Sql {
    let kind = g.ast.text(id, "kind").to_uppercase();
    let exists = g.flag(id, "exists");
    g.ast.set(id, "exists", Value::None);

    let like_property = g.ast.find(id, &[Kind::LikeProperty], true);
    let mut ctas = match like_property {
        Some(like) => g.ast.child(like, "this"),
        None => g.ast.child(id, "expression"),
    };

    if kind == "VIEW" {
        if let Some(this) = g.ast.child(id, "this") {
            g.ast.set(this, "catalog", Value::None);
        }
        if let Some(query) = ctas
            && let Some(with) = g.ast.child(id, "with_")
        {
            // CREATE VIEW requires the WITH clause to come after it
            g.ast.pop(with);
            g.ast.set(query, "with_", with);
        }
    } else if kind == "FUNCTION"
        && let Some(body) = ctas.filter(|&node| g.ast.is(node, Kind::Return))
        && let Some(body) = g.ast.child(body, "this")
    {
        // Table valued functions require the WITH clause to stay inside the RETURN body
        let body = g.ast.unnest(body);
        if g.ast.is(body, Kind::Query)
            && let Some(with) = g.ast.child(id, "with_")
        {
            g.ast.pop(with);
            g.ast.set(body, "with_", with);
        }
    }

    let table = g.ast.find(id, &[Kind::Table], true);

    // Convert CTAS statement to SELECT .. INTO ..
    let sql = if kind == "TABLE"
        && let Some(mut query) = ctas.take()
    {
        if g.ast.is_any(query, &[Kind::Select, Kind::SetOperation]) {
            query = g.ast.subquery(query, None, true)?;
        }
        let temporary = g.ast.child(id, "properties").is_some_and(|properties| {
            g.nodes(properties, "expressions")
                .iter()
                .any(|&prop| g.ast.is(prop, Kind::TemporaryProperty))
        });
        let aliased = g
            .ast
            .alias_(query, Some(Name::Str("temp")), Some(&[]), None, true)?;
        let star = g.ast.create(Kind::Star, []);
        let select = g.ast.create(Kind::Select, [("expressions", vec![star].into())]);
        let select_into = g.ast.from_(select, aliased, false);
        let into_args = [("this", table.into()), ("temporary", temporary.into())];
        let into = g.ast.create(Kind::Into, into_args);
        g.ast.set(select_into, "into", into);
        if like_property.is_some() {
            let zero = g.ast.number("0");
            g.ast.limit(select_into, zero, false);
        }
        g.sql(select_into)?
    } else {
        g.create_sql(id)?
    };

    if exists {
        let name = match table {
            // Each part as `part.sql(identify=True)` of the base dialect
            Some(table) => g.ast.table_name(table, false, |ast, part| {
                format!("\"{}\"", ast.name(part).replace('"', "\"\""))
            })?,
            None => String::new(),
        };
        let identifier = literal(g, &name)?;
        let with_ctes = g.prepend_ctes(id, sql.clone())?;
        let statement = literal(g, &with_ctes)?;
        if kind == "SCHEMA" {
            return Ok(format!(
                "IF NOT EXISTS (SELECT * FROM INFORMATION_SCHEMA.SCHEMATA WHERE SCHEMA_NAME = {identifier}) EXEC({statement})"
            ));
        }
        if kind == "TABLE" {
            let Some(table) = table else {
                return Err(not_ported(
                    "generators/tsql.py::TSQLGenerator.create_sql without a table",
                ));
            };
            let mut conditions = Vec::new();
            for (column, key) in [
                ("TABLE_NAME", "this"),
                ("TABLE_SCHEMA", "db"),
                ("TABLE_CATALOG", "catalog"),
            ] {
                // `table.name` also reads a `Dot` of more than three parts
                let value = match key {
                    "this" => g.ast.name(table).to_owned(),
                    _ => g.ast.text(table, key).to_owned(),
                };
                if key == "this" || !value.is_empty() {
                    conditions.push(column_equals(g, column, &value)?);
                }
            }
            let condition = g.ast.and_(&conditions, true, true)?;
            let condition = base_sql(g, condition)?;
            return Ok(format!(
                "IF NOT EXISTS (SELECT * FROM INFORMATION_SCHEMA.TABLES WHERE {condition}) EXEC({statement})"
            ));
        }
        if kind == "INDEX" {
            let index = g
                .ast
                .child(id, "this")
                .map_or_else(String::new, |this| g.ast.text(this, "this").to_owned());
            let index = literal(g, &index)?;
            return Ok(format!(
                "IF NOT EXISTS (SELECT * FROM sys.indexes WHERE object_id = object_id({identifier}) AND name = {index}) EXEC({statement})"
            ));
        }
        return g.prepend_ctes(id, sql);
    }
    let sql = match g.flag(id, "replace") {
        true => sql.replacen("CREATE OR REPLACE ", "CREATE OR ALTER ", 1),
        false => sql,
    };
    g.prepend_ctes(id, sql)
}

// py: generators/tsql.py::TSQLGenerator.into_sql
fn into(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["unlogged", "expressions"])?;
    if g.flag(id, "temporary")
        && let Some(table) = g.ast.find(id, &[Kind::Table], true)
        && let Some(identifier) = g.ast.child(table, "this")
        && g.ast.is(identifier, Kind::Identifier)
    {
        // Push the temporary property down to the Identifier
        g.ast.set(identifier, "temporary", true);
    }
    let keyword = g.seg("INTO", " ");
    Ok(format!("{keyword} {}", g.sql_key(id, "this")?))
}

// py: generators/tsql.py::TSQLGenerator.count_sql
fn count(g: &mut Generator, id: NodeId) -> Sql {
    let name = match g.flag(id, "big_int") {
        true => "COUNT_BIG",
        false => "COUNT",
    };
    rename(g, id, name)
}

// py: generators/tsql.py::TSQLGenerator.countif_sql
fn countif(g: &mut Generator, id: NodeId) -> Sql {
    // T-SQL has no COUNT_IF, so count the rows where the predicate holds
    let this = g.ast.get(id, "this").clone();
    let one = g.ast.number("1");
    let null = g.ast.create(Kind::Null, []);
    let args = [("this", this), ("true", one.into()), ("false", null.into())];
    let node = g.ast.create(Kind::If, args);
    g.func("COUNT", &[node.into()])
}

// py: generators/tsql.py::TSQLGenerator.datediff_sql
fn datediff(g: &mut Generator, id: NodeId) -> Sql {
    let name = match g.flag(id, "big_int") {
        true => "DATEDIFF_BIG",
        false => "DATEDIFF",
    };
    helpers::date_delta_sql(g, id, name, false)
}

// py: generators/tsql.py::TSQLGenerator.version_sql
fn version(g: &mut Generator, id: NodeId) -> Sql {
    let name = match g.ast.name(id) {
        "TIMESTAMP" => "SYSTEM_TIME".to_owned(),
        name => name.to_owned(),
    };
    let expression = g.ast.child(id, "expression");
    let kind = g.ast.text(id, "kind").to_owned();
    let mut sql = match expression {
        Some(expression) if kind == "FROM" || kind == "BETWEEN" => {
            let args = g.nodes(expression, "expressions");
            let separator = if kind == "FROM" { "TO" } else { "AND" };
            let low = g.sql_value(&args.first().copied().into())?;
            let high = g.sql_value(&args.get(1).copied().into())?;
            format!("{low} {separator} {high}")
        }
        _ => g.sql_key(id, "expression")?,
    };
    if !sql.is_empty() {
        sql.insert(0, ' ');
    }
    Ok(format!("FOR {name} {kind}{sql}"))
}

// py: generators/tsql.py::TSQLGenerator.returnsproperty_sql
fn returnsproperty(g: &mut Generator, id: NodeId) -> Sql {
    let table = match g.ast.child(id, "table") {
        Some(table) => format!("{} ", base_sql(g, table)?),
        None => String::new(),
    };
    Ok(format!("RETURNS {table}{}", g.sql_key(id, "this")?))
}

// py: generators/tsql.py::TSQLGenerator.returning_sql
fn returning(g: &mut Generator, id: NodeId) -> Sql {
    let mut into = g.sql_key(id, "into")?;
    if !into.is_empty() {
        into = g.seg(&format!("INTO {into}"), " ");
    }
    let keyword = g.seg("OUTPUT", " ");
    let flat = Expressions::flat("expressions");
    let expressions = g.expressions(id, flat)?;
    Ok(format!("{keyword} {expressions}{into}"))
}

// py: generators/tsql.py::TSQLGenerator.transaction_sql
fn transaction(g: &mut Generator, id: NodeId) -> Sql {
    let this = prefixed(g, id, "this", " ")?;
    let mark = prefixed(g, id, "mark", " WITH MARK ")?;
    Ok(format!("BEGIN TRANSACTION{this}{mark}"))
}

// py: generators/tsql.py::TSQLGenerator.commit_sql
fn commit(g: &mut Generator, id: NodeId) -> Sql {
    let this = prefixed(g, id, "this", " ")?;
    let durability = match g.ast.get(id, "durability") {
        Value::None => String::new(),
        value => {
            let on = if value.truthy() { "ON" } else { "OFF" };
            format!(" WITH (DELAYED_DURABILITY = {on})")
        }
    };
    Ok(format!("COMMIT TRANSACTION{this}{durability}"))
}

// py: generators/tsql.py::TSQLGenerator.rollback_sql
fn rollback(g: &mut Generator, id: NodeId) -> Sql {
    let this = prefixed(g, id, "this", " ")?;
    Ok(format!("ROLLBACK TRANSACTION{this}"))
}

// py: generators/tsql.py::TSQLGenerator.identifier_sql
fn identifier(g: &mut Generator, id: NodeId) -> Sql {
    let sql = g.identifier_sql(id)?;
    let prefix = if g.flag(id, "global_") {
        "##"
    } else if g.flag(id, "temporary") {
        "#"
    } else {
        return Ok(sql);
    };
    let start = g.dialect.identifier_start;
    if g.flag(id, "quoted")
        && let Some(rest) = sql.strip_prefix(start)
    {
        return Ok(format!("{start}{prefix}{rest}"));
    }
    Ok(format!("{prefix}{sql}"))
}

// py: generators/tsql.py::TSQLGenerator.constraint_sql
fn constraint(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let options = Expressions {
        flat: true,
        sep: " ",
        ..Expressions::key("expressions")
    };
    let expressions = g.expressions(id, options)?;
    Ok(format!("CONSTRAINT {this} {expressions}"))
}

// py: generators/tsql.py::TSQLGenerator._uncast_text
fn uncast_text(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let this = g.ast.child(id, "this");
    let this_sql = match this {
        Some(cast) if g.ast.is(cast, Kind::Cast) && g.ast.is_type(cast, &[DType::TEXT]) => {
            g.sql_key(cast, "this")?
        }
        _ => g.sql_key(id, "this")?,
    };
    let expression = g.sql_key(id, "expression")?;
    let expression = match expression.is_empty() {
        true => Value::None,
        false => expression.into(),
    };
    g.func(name, &[this_sql.into(), expression])
}

// py: generators/tsql.py::TSQLGenerator.partition_sql
fn partition(g: &mut Generator, id: NodeId) -> Sql {
    let items = g.expressions(id, Expressions::flat("expressions"))?;
    Ok(format!("WITH (PARTITIONS({items}))"))
}

// py: generators/tsql.py::TSQLGenerator.alter_sql
fn alter(g: &mut Generator, id: NodeId) -> Sql {
    if let [action] = g.nodes(id, "actions")[..]
        && g.ast.is(action, Kind::AlterRename)
    {
        let old = g.sql_key(id, "this")?;
        let old = literal(g, &old)?;
        let new = g
            .ast
            .child(action, "this")
            .map_or_else(String::new, |this| g.ast.name(this).to_owned());
        let new = literal(g, &new)?;
        return Ok(format!("EXEC sp_rename {old}, {new}"));
    }
    g.alter_sql(id)
}

// py: generators/tsql.py::TSQLGenerator.drop_sql
fn drop_statement(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.text(id, "kind") == "VIEW" {
        for table in g.nodes(id, "tables") {
            g.ast.set(table, "catalog", Value::None);
        }
    }
    g.drop_sql(id)
}

// py: generators/tsql.py::TSQLGenerator.options_modifier
fn options_modifier(g: &mut Generator, id: NodeId) -> Sql {
    let options = g.expressions(id, Expressions::key("options"))?;
    Ok(match options.is_empty() {
        true => options,
        false => format!(" OPTION{}", g.wrap_sql(&options)),
    })
}

// py: generators/tsql.py::TSQLGenerator.dpipe_sql
fn dpipe(g: &mut Generator, id: NodeId) -> Sql {
    let parts: Vec<NodeId> = g.ast.flatten(id, true).collect();
    let Some((&first, rest)) = parts.split_first() else {
        return Err(SqlglotError::Value(
            "reduce() of empty iterable with no initial value".to_owned(),
        ));
    };
    let sum = rest.iter().fold(first, |left, &right| {
        let args = [("this", left.into()), ("expression", right.into())];
        g.ast.create(Kind::Add, args)
    });
    g.sql(sum)
}

// py: generators/tsql.py::TSQLGenerator.isascii_sql
fn isascii(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    Ok(format!(
        "(PATINDEX(CONVERT(VARCHAR(MAX), 0x255b5e002d7f5d25) COLLATE Latin1_General_BIN, {this}) = 0)"
    ))
}

// py: generators/tsql.py::TSQLGenerator.columndef_sql
fn columndef(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.columndef_sql(id)?;
    let default = prefixed(g, id, "default", " = ")?;
    let output = prefixed(g, id, "output", " ")?;
    Ok(format!("{this}{default}{output}"))
}

// py: generators/tsql.py::TSQLGenerator.coalesce_sql
fn coalesce(g: &mut Generator, id: NodeId) -> Sql {
    let name = match g.flag(id, "is_null") {
        true => "ISNULL",
        false => "COALESCE",
    };
    rename(g, id, name)
}

// py: generators/tsql.py::TSQLGenerator.storedprocedure_sql
fn storedprocedure(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let mut expressions = g.expressions(id, Expressions::default())?;
    expressions = match g.flag(id, "wrapped") {
        true => g.wrap_sql(&expressions),
        false => format!(" {expressions}"),
    };
    Ok(
        match expressions.trim_matches(crate::generator::is_space).is_empty() {
            true => this,
            false => format!("{this}{expressions}"),
        },
    )
}

// py: generators/tsql.py::TSQLGenerator.ifblock_sql
fn ifblock(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let mut on_true = g.sql_key(id, "true")?;
    on_true.insert(0, ' ');
    let on_false = prefixed(g, id, "false", "; ELSE BEGIN ")?;
    Ok(format!("IF {this} BEGIN{on_true}{on_false}"))
}

// py: generators/tsql.py::TSQLGenerator.whileblock_sql
fn whileblock(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let body = g.sql_key(id, "body")?;
    Ok(format!("WHILE {this} BEGIN {body}"))
}

// py: generators/tsql.py::TSQLGenerator.execute_sql
// py: generators/tsql.py::TSQLGenerator.executesql_sql
fn execute(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let mut expressions = g.expressions(id, Expressions::default())?;
    if !expressions.is_empty() {
        expressions.insert(0, ' ');
    }
    let mut status = g.sql_key(id, "return_status")?;
    if !status.is_empty() {
        status.push_str(" = ");
    }
    Ok(format!("EXECUTE {status}{this}{expressions}"))
}
