//! Port of `sqlglot/generators/clickhouse.py`.

mod transforms;

use super::GeneratorPort;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::PropertiesLocation;
use crate::dialects::helpers::{self, TEXT_TYPES};
use crate::errors::SqlglotError;
use crate::expressions::Convert;
use crate::generator::{Expressions, Generator, GeneratorHooks, Sql, SqlFn};

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &[
        "_jsonpathsubscript_sql",
        "after_limit_modifiers",
        "cast_sql",
        "createable_sql",
    ],
    hooks,
    method,
    transform: transforms::transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.expr.cast_sql = cast_sql;
    hooks.expr.jsonpathsubscript_sql = jsonpathsubscript_sql;
    hooks.query.after_limit_modifiers = after_limit_modifiers;
    hooks.query.createable_sql = createable_sql;
}

fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::ArrayRemove => arrayremove_sql,
        Kind::AutoRefreshProperty => autorefreshproperty_sql,
        Kind::CTE => cte_sql,
        Kind::Cast => |g, id| g.cast_sql(id, None),
        Kind::Contains => contains_sql,
        Kind::Create => create_sql,
        Kind::DataType => datatype_sql,
        Kind::DateTrunc | Kind::TimestampTrunc => timestamptrunc_sql,
        Kind::DayOfWeek => dayofweek_sql,
        Kind::Dot => dot_sql,
        Kind::EQ => eq_sql,
        Kind::GroupConcat => groupconcat_sql,
        Kind::In => in_sql,
        Kind::IndexColumnConstraint => indexcolumnconstraint_sql,
        Kind::Is => is_sql,
        Kind::LikeProperty => likeproperty_sql,
        Kind::NEQ => neq_sql,
        Kind::Not => not_sql,
        Kind::Offset => offset_sql,
        Kind::OnCluster => oncluster_sql,
        Kind::Partition => partition_sql,
        Kind::PartitionId => partitionid_sql,
        Kind::Placeholder => placeholder_sql,
        Kind::PreWhere => prewhere_sql,
        Kind::ProjectionDef => projectiondef_sql,
        Kind::RegexpCount => regexpcount_sql,
        Kind::RegexpILike => regexpilike_sql,
        Kind::ReplacePartition => replacepartition_sql,
        Kind::Select => select_sql,
        Kind::StrToDate => strtodate_sql,
        Kind::TryCast => trycast_sql,
        Kind::Values => values_sql,
        _ => return None,
    })
}

// py: generators/clickhouse.py::ClickHouseGenerator.STRING_TYPE_MAPPING
const STRING_TYPES: [DType; 11] = [
    DType::BLOB,
    DType::CHAR,
    DType::LONGBLOB,
    DType::LONGTEXT,
    DType::MEDIUMBLOB,
    DType::MEDIUMTEXT,
    DType::TINYBLOB,
    DType::TINYTEXT,
    DType::TEXT,
    DType::VARBINARY,
    DType::VARCHAR,
];

// https://clickhouse.com/docs/en/sql-reference/data-types/nullable
// py: generators/clickhouse.py::ClickHouseGenerator.NON_NULLABLE_TYPES
const NON_NULLABLE_TYPES: [DType; 9] = [
    DType::ARRAY,
    DType::MAP,
    DType::STRUCT,
    DType::POINT,
    DType::RING,
    DType::LINESTRING,
    DType::MULTILINESTRING,
    DType::POLYGON,
    DType::MULTIPOLYGON,
];

// py: generators/clickhouse.py::ClickHouseGenerator.ON_CLUSTER_TARGETS
const ON_CLUSTER_TARGETS: [&str; 8] = [
    "SCHEMA",
    "DATABASE",
    "TABLE",
    "VIEW",
    "DICTIONARY",
    "INDEX",
    "FUNCTION",
    "NAMED COLLECTION",
];

fn arg(g: &Generator, id: NodeId, key: &str) -> Value {
    g.ast.get(id, key).clone()
}

fn required(g: &Generator, id: NodeId, key: &str) -> Result<NodeId, SqlglotError> {
    helpers::required(&g.ast, id, key)
}

/// `" prefix sql"`, or nothing when the key has no sql.
fn prefixed(g: &mut Generator, id: NodeId, prefix: &str, key: &str) -> Sql {
    let sql = g.sql_key(id, key)?;
    Ok(match sql.is_empty() {
        true => sql,
        false => format!("{prefix}{sql}"),
    })
}

fn is_type(g: &mut Generator, id: NodeId, types: &[DType]) -> Result<bool, SqlglotError> {
    let types: Vec<Value> = types.iter().map(|&dtype| Value::DType(dtype)).collect();
    Ok(g.ast.data_type_is_type(id, &types, true)?)
}

// py: generators/clickhouse.py::ClickHouseGenerator.dayofweek_sql
fn dayofweek_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mode = if g.flag(id, "zero_based") { "2" } else { "3" };
    let args = [arg(g, id, "this"), mode.into()];
    g.func("toDayOfWeek", &args)
}

// py: generators/clickhouse.py::ClickHouseGenerator.arrayremove_sql
fn arrayremove_sql(g: &mut Generator, id: NodeId) -> Sql {
    helpers::remove_from_array_using_filter(
        g,
        id,
        Some(|ast, element, target| {
            let array = ast.array(Kind::Array, &[target], true);
            let args = [("this", array.into()), ("expression", element.into())];
            let contains = ast.create(Kind::ArrayContains, args);
            ast.not_(contains, true)
        }),
        false,
    )
}

// py: generators/clickhouse.py::ClickHouseGenerator.dot_sql
fn dot_sql(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(depth) = g.ast.get(id, "subcolumn_depth").as_int()
        && depth != 0
    {
        let mut root = id;
        let mut fields = Vec::new();
        while g.ast.is(root, Kind::Dot) && (fields.len() as i64) < depth {
            fields.push(g.ast.name(required(g, root, "expression")?).to_owned());
            root = required(g, root, "this")?;
        }
        // expr.a.b performs two lookups, while a column path resolves the entire subcolumn.
        if fields.len() as i64 == depth && !g.ast.is(root, Kind::Column) {
            fields.reverse();
            let path = g.ast.literal_string(&fields.join("."));
            return g.func("getSubcolumn", &[root.into(), path.into()]);
        }
    }
    g.dot_sql(id)
}

// py: generators/clickhouse.py::ClickHouseGenerator.contains_sql
fn contains_sql(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["json_scope"])?;
    // ClickHouse has no CONTAINS; keep the parentheses only where the parent needs them
    let args = [("this", arg(g, id, "this")), ("substr", arg(g, id, "expression"))];
    let position = g.ast.create(Kind::StrPosition, args);
    let greater = g.ast.binop(position, Kind::GT, &Convert::Number("0"), false);
    let paren = g.ast.paren(greater, false);
    g.ast[paren].parent = g.ast[id].parent;
    let simplified = simplify_parens(g, paren, greater);
    g.sql(simplified)
}

/// `simplify_parens` of a `Paren` around a comparison, which is all `contains_sql` builds.
// py: optimizer/simplify.py::simplify_parens
fn simplify_parens(g: &Generator, paren: NodeId, this: NodeId) -> NodeId {
    let Some(parent) = g.ast[paren].parent else {
        return this;
    };
    let keep = g.ast.is_any(
        parent,
        &[
            Kind::SubqueryPredicate,
            Kind::Bracket,
            Kind::Predicate,
            Kind::Pos,
            Kind::Neg,
            Kind::BitwiseNot,
        ],
    ) || (g.ast.is(parent, Kind::Binary) && !g.ast.is(parent, Kind::Connector));
    if keep { paren } else { this }
}

// py: generators/clickhouse.py::ClickHouseGenerator.groupconcat_sql
fn groupconcat_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = arg(g, id, "this");
    let separator = arg(g, id, "separator");

    let mut limit = None;
    if let Some(node) = this.as_node().filter(|&node| g.ast.is(node, Kind::Limit))
        && let Some(inner) = g.ast.child(node, "this")
    {
        g.ast.pop(inner);
        this = inner.into();
        limit = Some(node);
    }

    let expressions = match limit {
        Some(limit) => vec![separator, arg(g, limit, "expression")],
        None if separator.truthy() => vec![separator],
        None => return g.func("groupConcat", &[this]),
    };
    let args = [
        ("this", "groupConcat".into()),
        ("params", vec![this].into()),
        ("expressions", expressions.into()),
    ];
    let node = g.ast.create(Kind::ParameterizedAgg, args);
    g.sql(node)
}

// py: generators/clickhouse.py::ClickHouseGenerator.select_sql
fn select_sql(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(limit) = g.ast.child(id, "limit")
        && g.ast.is(limit, Kind::Fetch)
        && !g.flag(id, "order")
    {
        let count = match g.ast.child(limit, "count") {
            Some(count) => count,
            None => g.ast.number("1"),
        };
        let limit = g.ast.create(Kind::Limit, [("expression", count.into())]);
        g.ast.set(id, "limit", limit);
    }
    g.select_sql(id)
}

// py: generators/clickhouse.py::ClickHouseGenerator.offset_sql
fn offset_sql(g: &mut Generator, id: NodeId) -> Sql {
    let offset = g.offset_sql(id)?;

    // OFFSET ... FETCH syntax requires a "ROW" or "ROWS" keyword
    let fetch = g.ast[id].parent.is_some_and(|parent| {
        g.ast.is(parent, Kind::Select)
            && g.ast
                .child(parent, "limit")
                .is_some_and(|limit| g.ast.is(limit, Kind::Fetch))
    });
    Ok(match fetch {
        true => format!("{offset} ROWS"),
        false => offset,
    })
}

// py: generators/clickhouse.py::ClickHouseGenerator.strtodate_sql
fn strtodate_sql(g: &mut Generator, id: NodeId) -> Sql {
    let strtodate_sql = g.function_fallback_sql(id)?;
    let in_cast = g.ast[id]
        .parent
        .is_some_and(|parent| g.ast.is(parent, Kind::Cast));
    if !in_cast {
        // StrToDate returns DATEs in other dialects (eg. postgres), so
        // this branch aims to improve the transpilation to clickhouse
        let cast = helpers::cast(&mut g.ast, id, DType::DATE)?;
        return g.cast_sql(cast, None);
    }
    Ok(strtodate_sql)
}

// py: generators/clickhouse.py::ClickHouseGenerator.cast_sql
fn cast_sql(g: &mut Generator, id: NodeId, safe_prefix: Option<&str>) -> Sql {
    let this = required(g, id, "this")?;

    // `to` is read only where the class of `this` asks for it, as in Python
    if g.ast.is(this, Kind::StrToDate) {
        let datetime = g.ast.data_type(DType::DATETIME);
        if g.ast.eq(required(g, id, "to")?, datetime) {
            return g.sql(this);
        }
    }

    let this = g.ast.unnest(this);
    if g.ast.is(this, Kind::JSONExtract) && g.flag(this, "requires_json") {
        let text: Vec<Value> = TEXT_TYPES.iter().map(|&t| Value::DType(t)).collect();
        if g.ast.data_type_is_type(required(g, id, "to")?, &text, false)? {
            let kind = g.ast.literal_string("Nullable(String)");
            return g.func("JSONExtract", &[this.into(), kind.into()]);
        }
    }

    g.cast_sql_base(id, safe_prefix)
}

// py: generators/clickhouse.py::ClickHouseGenerator.trycast_sql
fn trycast_sql(g: &mut Generator, id: NodeId) -> Sql {
    let dtype = required(g, id, "to")?;
    if !is_type(g, dtype, &NON_NULLABLE_TYPES)? {
        // Casting x into Nullable(T) appears to behave similarly to TRY_CAST(x AS T)
        g.ast.set(dtype, "nullable", true);
    }
    g.cast_sql_base(id, None)
}

// py: generators/clickhouse.py::ClickHouseGenerator._jsonpathsubscript_sql
fn jsonpathsubscript_sql(g: &mut Generator, this: Value) -> Sql {
    let part = g.json_path_value(&this)?;
    // `is_int` is whether Python's `int()` reads the text
    Ok(match part.trim().replace('_', "").parse::<i128>() {
        Ok(index) => (index + 1).to_string(),
        Err(_) => part,
    })
}

// py: generators/clickhouse.py::ClickHouseGenerator.likeproperty_sql
fn likeproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    Ok(format!("AS {}", g.sql_key(id, "this")?))
}

// py: generators/clickhouse.py::ClickHouseGenerator._any_to_has
fn any_to_has(g: &mut Generator, id: NodeId, default: SqlFn, prefix: &str) -> Sql {
    // `expression.this` and `.expression` may be missing: `error_level` IGNORE builds such nodes
    let (left, right) = (g.ast.child(id, "this"), g.ast.child(id, "expression"));
    let is_any = |g: &Generator, side: Option<NodeId>| side.filter(|&n| g.ast.is(n, Kind::Any));
    let (any, this) = if let Some(any) = is_any(g, left) {
        (any, right)
    } else if let Some(any) = is_any(g, right) {
        (any, left)
    } else {
        return default(g, id);
    };
    let array = required(g, any, "this")?;
    if g.ast.is(array, Kind::Query) {
        return default(g, id);
    }
    let array = g.ast.unnest(array);
    Ok(prefix.to_owned() + &g.func("has", &[array.into(), this.into()])?)
}

// py: generators/clickhouse.py::ClickHouseGenerator.eq_sql
fn eq_sql(g: &mut Generator, id: NodeId) -> Sql {
    any_to_has(g, id, |g, id| g.binary(id, "="), "")
}

// py: generators/clickhouse.py::ClickHouseGenerator.neq_sql
fn neq_sql(g: &mut Generator, id: NodeId) -> Sql {
    any_to_has(g, id, |g, id| g.binary(id, "<>"), "NOT ")
}

// py: generators/clickhouse.py::ClickHouseGenerator.regexpcount_sql
fn regexpcount_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = arg(g, id, "this");
    let mut pattern = arg(g, id, "expression");
    let position = arg(g, id, "position");

    if position.truthy() {
        // SUBSTRING counts bytes in ClickHouse, the position counts characters
        this = g.func("substringUTF8", &[this, position])?.into();
    }

    if let Some(parameters) = g.ast.child(id, "parameters") {
        let is_string = g.ast.is_string(parameters);
        let mut flags = match is_string {
            true => g.ast.name(parameters).to_owned(),
            false => String::new(),
        };
        if !is_string || flags.chars().any(|c| !"cims".contains(c)) {
            g.unsupported("Only literal 'c', 'i', 'm' and 's' regexp flags are supported")?;
        }
        // "c" (case-sensitive) is the default, and the last of "c" and "i" wins
        if flags.rfind('c') > flags.rfind('i') {
            flags = flags.replace('i', "");
        }
        flags.retain(|c| "ims".contains(c));
        if !flags.is_empty() {
            // countMatches has no flags argument, so they are embedded in the pattern
            let flags = g.ast.literal_string(&format!("(?{flags})"));
            pattern = g.func("CONCAT", &[flags.into(), pattern])?.into();
        }
    }

    g.func("countMatches", &[this, pattern])
}

// py: generators/clickhouse.py::ClickHouseGenerator.regexpilike_sql
fn regexpilike_sql(g: &mut Generator, id: NodeId) -> Sql {
    // Manually add a flag to make the search case-insensitive
    let args = ["'(?i)'".into(), arg(g, id, "expression")];
    let regex = g.func("CONCAT", &args)?;
    let args = [arg(g, id, "this"), regex.into()];
    g.func("match", &args)
}

// py: generators/clickhouse.py::ClickHouseGenerator.datatype_sql
fn datatype_sql(g: &mut Generator, id: NodeId) -> Sql {
    // String is the standard ClickHouse type, every other variant is just an alias.
    // Additionally, any supplied length parameter will be ignored.
    let string = g
        .ast
        .this(id)
        .as_dtype()
        .is_some_and(|dtype| STRING_TYPES.contains(&dtype));
    let dtype = match string {
        true => "String".to_owned(),
        false => g.datatype_sql(id)?,
    };

    // Wrap in `Nullable(...)` if it is marked as nullable, or unmarked while being neither the
    // key type of a `Map` nor a composite type
    let nullable = arg(g, id, "nullable");
    let wrap = if nullable == Value::Bool(true) {
        true
    } else if nullable.is_none() {
        let map_key = match g.ast[id].parent {
            Some(parent) if g.ast.is(parent, Kind::DataType) => {
                is_type(g, parent, &[DType::MAP])? && matches!(g.ast[id].index, None | Some(0))
            }
            _ => false,
        };
        !map_key && !is_type(g, id, &NON_NULLABLE_TYPES)?
    } else {
        false
    };
    Ok(match wrap {
        true => format!("Nullable({dtype})"),
        false => dtype,
    })
}

// py: generators/clickhouse.py::ClickHouseGenerator.cte_sql
fn cte_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "scalar") {
        let this = g.sql_key(id, "this")?;
        let alias = g.sql_key(id, "alias")?;
        return Ok(format!("{this} AS {alias}"));
    }
    g.cte_sql(id)
}

// py: generators/clickhouse.py::ClickHouseGenerator.after_limit_modifiers
fn after_limit_modifiers(g: &mut Generator, id: NodeId) -> Result<Vec<String>, SqlglotError> {
    let mut modifiers = (crate::generator::GeneratorHooks::BASE.query.after_limit_modifiers)(g, id)?;
    let mut settings = String::new();
    if g.flag(id, "settings") {
        settings = g.seg("SETTINGS ", " ");
        settings += &g.expressions(id, Expressions::flat("settings"))?;
    }
    let mut format = String::new();
    if g.flag(id, "format") {
        format = g.seg("FORMAT ", " ");
        format += &g.sql_key(id, "format")?;
    }
    modifiers.extend([settings, format]);
    Ok(modifiers)
}

// py: generators/clickhouse.py::ClickHouseGenerator.placeholder_sql
fn placeholder_sql(g: &mut Generator, id: NodeId) -> Sql {
    let name = g.ast.name(id).to_owned();
    Ok(format!("{{{name}: {}}}", g.sql_key(id, "kind")?))
}

// py: generators/clickhouse.py::ClickHouseGenerator.oncluster_sql
fn oncluster_sql(g: &mut Generator, id: NodeId) -> Sql {
    Ok(format!("ON CLUSTER {}", g.sql_key(id, "this")?))
}

// py: generators/clickhouse.py::ClickHouseGenerator._refresh_interval_sql
#[recursive::recursive]
fn refresh_interval_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.is(id, Kind::Add) {
        let this = refresh_interval_sql(g, required(g, id, "this")?)?;
        let expression = refresh_interval_sql(g, required(g, id, "expression")?)?;
        return Ok(format!("{this} {expression}"));
    }
    let interval = g.ast.assert_is(id, Kind::Interval)?;
    g.sql(interval)
}

fn refresh_part(g: &mut Generator, id: NodeId, prefix: &str, key: &str) -> Sql {
    match g.ast.child(id, key) {
        Some(part) => Ok(format!("{prefix}{}", refresh_interval_sql(g, part)?)),
        None => Ok(String::new()),
    }
}

// py: generators/clickhouse.py::ClickHouseGenerator.autorefreshproperty_sql
fn autorefreshproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    let cadence = g.sql_key(id, "cadence")?;
    let schedule = match g.ast.child(id, "this") {
        Some(interval) if !cadence.is_empty() => {
            format!(" {cadence} {}", refresh_interval_sql(g, interval)?)
        }
        _ => String::new(),
    };
    let offset = refresh_part(g, id, " OFFSET ", "offset")?;
    let randomize = refresh_part(g, id, " RANDOMIZE FOR ", "randomize")?;
    let mut dependencies = g.expressions(id, Expressions::flat("expressions"))?;
    if !dependencies.is_empty() {
        dependencies = format!(" DEPENDS ON {dependencies}");
    }
    let settings = prefixed(g, id, " ", "settings")?;
    let append = if g.flag(id, "append") { " APPEND" } else { "" };
    Ok(format!(
        "REFRESH{schedule}{offset}{randomize}{dependencies}{settings}{append}"
    ))
}

// py: generators/clickhouse.py::ClickHouseGenerator.createable_sql
fn createable_sql(g: &mut Generator, id: NodeId, located: &mut Vec<(crate::dialects::PropertiesLocation, NodeId)>) -> Sql {
    let kind = g.ast.text(id, "kind").to_uppercase();
    // The base method is handed `create_sql`'s locations; they are located again here
    let post_name: Vec<NodeId> = match g.ast.child(id, "properties") {
        Some(properties) if ON_CLUSTER_TARGETS.contains(&kind.as_str()) => g
            .locate_properties(properties)?
            .into_iter()
            .filter(|(location, _)| *location == PropertiesLocation::PostName)
            .map(|(_, node)| node)
            .collect(),
        _ => Vec::new(),
    };
    if post_name.is_empty() {
        return g.createable_sql_base(id, located);
    }

    let this = required(g, id, "this")?;
    let is_schema = g.ast.is(this, Kind::Schema);
    let this_name = g.sql_key(if is_schema { this } else { id }, "this")?;
    let mut properties = Vec::with_capacity(post_name.len());
    for property in post_name {
        properties.push(g.sql(property)?);
    }
    let properties = properties.join(" ");
    let mut schema = g.schema_columns_sql(this)?;
    if !schema.is_empty() {
        schema = g.sep(" ") + &schema;
    }
    let sep = g.sep(" ");
    Ok(format!("{this_name}{sep}{properties}{schema}"))
}

// py: generators/clickhouse.py::ClickHouseGenerator.create_sql
fn create_sql(g: &mut Generator, id: NodeId) -> Sql {
    // The comment property comes last in CTAS statements, i.e. after the query
    let mut comment = None;
    if let Some(query) = g.ast.child(id, "expression")
        && g.ast.is(query, Kind::Query)
    {
        comment = g.ast.find(id, &[Kind::SchemaCommentProperty], true);
        if let Some(comment) = comment {
            g.ast.pop(comment);
            if !g.ast.is(query, Kind::Subquery) {
                let paren = g.ast.paren(query, true);
                g.ast.replace(query, paren);
            }
        }
    }

    let create_sql = g.create_sql(id)?;
    let comment_sql = match comment {
        Some(comment) => g.sql(comment)?,
        None => String::new(),
    };
    Ok(match comment_sql.is_empty() {
        true => create_sql,
        false => format!("{create_sql} {comment_sql}"),
    })
}

// py: generators/clickhouse.py::ClickHouseGenerator.prewhere_sql
fn prewhere_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let this = g.indent(&this, 0, None, false, false);
    Ok(format!("{}{}{this}", g.seg("PREWHERE", " "), g.sep(" ")))
}

// py: generators/clickhouse.py::ClickHouseGenerator.indexcolumnconstraint_sql
fn indexcolumnconstraint_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = prefixed(g, id, " ", "this")?;
    let expression = prefixed(g, id, " ", "expression")?;
    let index_type = prefixed(g, id, " TYPE ", "index_type")?;
    let granularity = prefixed(g, id, " GRANULARITY ", "granularity")?;
    Ok(format!("INDEX{this}{expression}{index_type}{granularity}"))
}

// py: generators/clickhouse.py::ClickHouseGenerator.partition_sql
fn partition_sql(g: &mut Generator, id: NodeId) -> Sql {
    let expressions = g.expressions(id, Expressions::flat("expressions"))?;
    Ok(format!("PARTITION {expressions}"))
}

// py: generators/clickhouse.py::ClickHouseGenerator.partitionid_sql
fn partitionid_sql(g: &mut Generator, id: NodeId) -> Sql {
    Ok(format!("ID {}", g.sql_key(id, "this")?))
}

// py: generators/clickhouse.py::ClickHouseGenerator.replacepartition_sql
fn replacepartition_sql(g: &mut Generator, id: NodeId) -> Sql {
    let expression = g.sql_key(id, "expression")?;
    let source = g.sql_key(id, "source")?;
    Ok(format!("REPLACE {expression} FROM {source}"))
}

// py: generators/clickhouse.py::ClickHouseGenerator.projectiondef_sql
fn projectiondef_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let expression = required(g, id, "expression")?;
    Ok(format!("PROJECTION {this} {}", g.wrap(expression)?))
}

// py: generators/clickhouse.py::ClickHouseGenerator.is_sql
fn is_sql(g: &mut Generator, id: NodeId) -> Sql {
    let is_sql = g.is_sql(id)?;
    // value IS NOT NULL -> NOT (value IS NULL)
    let negated = g.ast[id]
        .parent
        .is_some_and(|parent| g.ast.is(parent, Kind::Not));
    Ok(match negated {
        true => g.wrap_sql(&is_sql),
        false => is_sql,
    })
}

// py: generators/clickhouse.py::ClickHouseGenerator.in_sql
fn in_sql(g: &mut Generator, id: NodeId) -> Sql {
    let in_sql = g.in_sql(id)?;
    let negated = g.ast[id]
        .parent
        .is_some_and(|parent| g.ast.is(parent, Kind::Not));
    Ok(match negated && g.flag(id, "is_global") {
        true => in_sql.replacen("GLOBAL IN", "GLOBAL NOT IN", 1),
        false => in_sql,
    })
}

// py: generators/clickhouse.py::ClickHouseGenerator.not_sql
fn not_sql(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(this) = g.ast.child(id, "this")
        && g.ast.is(this, Kind::In)
    {
        if g.flag(this, "is_global") {
            // let `GLOBAL IN` child interpose `NOT`
            return g.sql(this);
        }
        let paren = g.ast.paren(this, false);
        g.ast.set(id, "this", paren);
    }
    g.not_sql(id)
}

// py: generators/clickhouse.py::ClickHouseGenerator.values_sql
fn values_sql(g: &mut Generator, id: NodeId) -> Sql {
    // If the VALUES clause contains tuples of expressions, we need to treat it
    // as a table since Clickhouse will automatically alias it as such.
    let alias = g.ast.child(id, "alias");
    let rows = g.nodes(id, "expressions");
    let mut values_as_table = true;
    if let Some(alias) = alias
        && g.flag(alias, "columns")
        && let Some(&first) = rows.first()
    {
        let values = g.nodes(first, "expressions");
        values_as_table = values.iter().any(|&value| g.ast.is(value, Kind::Tuple));
    }

    // An unparenthesized VALUES in FROM is the values() table function, which takes a single
    // argument list, so a multi-row VALUES relation must be parenthesized to parse
    let relation = alias.is_some()
        || g.ast[id].parent.is_some_and(|parent| {
            g.ast
                .is_any(parent, &[Kind::From, Kind::Join, Kind::Table])
        });
    if values_as_table && rows.len() > 1 && relation {
        let rows = g.expressions(id, Expressions::default())?;
        let values = format!("(VALUES{}{rows})", g.seg("", " "));
        let values = g.query_modifiers(id, vec![values])?;
        let pivots = Expressions {
            sep: "",
            ..Expressions::flat("pivots")
        };
        let pivots = g.expressions(id, pivots)?;
        let alias = g.sql_key(id, "alias")?;
        return Ok(match alias.is_empty() {
            true => format!("{values}{pivots}"),
            false => format!("{values} AS {alias}{pivots}"),
        });
    }

    g.values_sql_as(id, values_as_table)
}

// py: generators/clickhouse.py::ClickHouseGenerator.timestamptrunc_sql
// py: generators/clickhouse.py::ClickHouseGenerator.datetrunc_sql
fn timestamptrunc_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut unit = helpers::weekstart_unit_to_str(g, id, "DAY", false)?;
    // https://clickhouse.com/docs/whats-new/changelog/2023#improvement
    let (major, minor, _) = g.dialect.version;
    if (major, minor) < (23, 12)
        && let Some(found) = unit
        && g.ast.is_string(found)
    {
        let name = g.ast.name(found).to_lowercase();
        unit = Some(g.ast.literal_string(&name));
    }
    let args = [unit.into(), arg(g, id, "this"), arg(g, id, "zone")];
    g.func("dateTrunc", &args)
}
