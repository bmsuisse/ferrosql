//! Port of `sqlglot/generators/exasol.py`.

use super::GeneratorPort;
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::helpers::{self, GroupConcat, StrPosition};
use crate::dialects::NormalizationStrategy;
use crate::errors::SqlglotError;
use crate::generator::{Generator, Sql, SqlFn};
use crate::transforms;

pub const PORT: GeneratorPort = GeneratorPort {
    method,
    transform,
    ..GeneratorPort::NONE
};

fn method(kind: Kind) -> Option<SqlFn> {
    let method: SqlFn = match kind {
        Kind::Collate => |g, id| g.sql_key(id, "this"),
        Kind::ConvertTimezone => |g, id| {
            let keys = ["timestamp", "source_tz", "target_tz", "options"];
            let args = keys.map(|key| g.ast.get(id, key).clone());
            g.func("CONVERT_TZ", &args)
        },
        Kind::DataType => |g, id| {
            // Exasol does not allow a custom precision here
            if g.ast.is_type(id, &[DType::TIMESTAMPLTZ]) {
                return Ok("TIMESTAMP WITH LOCAL TIME ZONE".to_owned());
            }
            g.datatype_sql(id)
        },
        Kind::DateTrunc => datetrunc,
        Kind::If => |g, id| {
            let this = g.sql_key(id, "this")?;
            let then = g.sql_key(id, "true")?;
            let other = g.sql_key(id, "false")?;
            Ok(format!("IF {this} THEN {then} ELSE {other} ENDIF"))
        },
        Kind::JSONExtract => jsonextract,
        Kind::RegexpLike => regexplike,
        Kind::Select => select,
        Kind::Show => show,
        Kind::Use => |g, id| {
            let kind = g.sql_key(id, "kind")?;
            if !kind.is_empty() && !kind.eq_ignore_ascii_case("SCHEMA") {
                g.unsupported(&format!("'USE {kind}' is not supported in Exasol"))?;
                return g.use_sql(id);
            }
            Ok(format!("OPEN SCHEMA {}", g.sql_key(id, "this")?))
        },
        _ => return None,
    };
    Some(method)
}

fn value(g: &Generator, id: NodeId, key: &str) -> Value {
    g.ast.get(id, key).clone()
}

// py: generators/exasol.py::ExasolGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::CurrentSchema => |_, _| Ok("CURRENT_SCHEMA".to_owned()),
        Kind::DateDiff | Kind::TsOrDsDiff => date_diff,
        Kind::DateAdd | Kind::TsOrDsAdd | Kind::DateSub => add_date,
        Kind::DatetimeTrunc => |g, id| helpers::timestamptrunc_sql(g, id, "DATE_TRUNC", false),
        Kind::GroupConcat => |g, id| {
            let options = GroupConcat {
                on_overflow: true,
                ..GroupConcat::default()
            };
            helpers::groupconcat_sql(g, id, options)
        },
        Kind::Levenshtein => |g, id| {
            let names = ["ins_cost", "del_cost", "sub_cost", "max_dist"];
            helpers::unsupported_args(g, id, &names)?;
            g.rename_func_sql("EDIT_DISTANCE", id)
        },
        Kind::Mod => helpers::mod_func_sql,
        Kind::UnixToTime => |g, id| {
            let this = value(g, id, "this");
            g.func("FROM_POSIX_TIME", &[this])
        },
        Kind::Rank => |g, id| {
            helpers::unsupported_args(g, id, &["expressions"])?;
            Ok("RANK()".to_owned())
        },
        Kind::DenseRank => |g, id| {
            helpers::unsupported_args(g, id, &["expressions"])?;
            Ok("DENSE_RANK()".to_owned())
        },
        Kind::RegexpExtract => |g, id| {
            helpers::unsupported_args(g, id, &["parameters", "group"])?;
            g.rename_func_sql("REGEXP_SUBSTR", id)
        },
        Kind::RegexpReplace => |g, id| {
            helpers::unsupported_args(g, id, &["modifiers"])?;
            g.rename_func_sql("REGEXP_REPLACE", id)
        },
        Kind::ApproxDistinct => |g, id| {
            helpers::unsupported_args(g, id, &["accuracy"])?;
            g.rename_func_sql("APPROXIMATE_COUNT_DISTINCT", id)
        },
        Kind::TimeToStr | Kind::ToChar => |g, id| with_format(g, id, "TO_CHAR"),
        Kind::TsOrDsToDate | Kind::StrToTime => |g, id| with_format(g, id, "TO_DATE"),
        Kind::TimeStrToTime => |g, id| helpers::timestrtotime_sql(g, id, false),
        Kind::TimestampTrunc => |g, id| trunc(g, id, "TIMESTAMP"),
        Kind::CurrentUser => |_, _| Ok("CURRENT_USER".to_owned()),
        Kind::AtTimeZone => |g, id| {
            let (this, zone) = (value(g, id, "this"), value(g, id, "zone"));
            g.func("CONVERT_TZ", &[this, "'UTC'".into(), zone])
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
        Kind::SHA2 => |g, id| {
            let name = match g.ast.text(id, "length") {
                "256" => "HASH_SHA256",
                _ => "HASH_SHA512",
            };
            let this = value(g, id, "this");
            g.func(name, &[this])
        },
        Kind::CommentColumnConstraint => {
            |g, id| Ok(format!("COMMENT IS {}", g.sql_key(id, "this")?))
        }
        Kind::SubstringIndex => substring_index,
        Kind::Quarter => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("CEIL(MONTH(TO_DATE({this}))/3)"))
        },
        Kind::LastDay => helpers::no_last_day_sql,
        _ => return None,
    };
    Some(entry)
}

/// `self.func(name, e.this, self.format_time(e))`.
fn with_format(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let this = value(g, id, "this");
    let format = helpers::generator_format_time(g, id)?;
    g.func(name, &[this, format.map_or(Value::None, Value::Str)])
}

pub(crate) const DATE_UNITS: [&str; 7] = ["DAY", "WEEK", "MONTH", "YEAR", "HOUR", "MINUTE", "SECOND"];

fn unit_of(g: &Generator, id: NodeId) -> String {
    match g.ast.text(id, "unit").to_uppercase() {
        unit if unit.is_empty() => "DAY".to_owned(),
        unit => unit,
    }
}

// py: generators/exasol.py::_date_diff_sql
fn date_diff(g: &mut Generator, id: NodeId) -> Sql {
    let unit = unit_of(g, id);
    if !DATE_UNITS.contains(&unit.as_str()) {
        g.unsupported(&format!("'{unit}' is not supported in Exasol."))?;
        return g.function_fallback_sql(id);
    }
    let args = [value(g, id, "this"), value(g, id, "expression")];
    g.func(&format!("{unit}S_BETWEEN"), &args)
}

// py: generators/exasol.py::_add_date_sql
fn add_date(g: &mut Generator, id: NodeId) -> Sql {
    let interval = g
        .ast
        .child(id, "expression")
        .filter(|&e| g.ast.is(e, Kind::Interval));
    let unit = unit_of(g, interval.unwrap_or(id));
    if !DATE_UNITS.contains(&unit.as_str()) {
        g.unsupported(&format!("'{unit}' is not supported in Exasol."))?;
        return g.function_fallback_sql(id);
    }
    let mut offset = match interval {
        Some(interval) => value(g, interval, "this"),
        None => value(g, id, "expression"),
    };
    if g.ast.is(id, Kind::DateSub) {
        offset = g.ast.create(Kind::Neg, [("this", offset)]).into();
    }
    let this = value(g, id, "this");
    g.func(&format!("ADD_{unit}S"), &[this, offset])
}

// py: generators/exasol.py::_trunc_sql
// py: generators/exasol.py::_timestamp_trunc_sql
fn trunc(g: &mut Generator, id: NodeId, kind: &str) -> Sql {
    let unit = helpers::weekstart_unit_to_str(g, id, "DAY", false)?;
    let Some(this) = g.ast.child(id, "this") else {
        return Err(SqlglotError::Value("'this'".to_owned()));
    };
    let node = match g.ast.is(this, Kind::Cast) {
        true => g.ast.child(this, "this").unwrap_or(this),
        false => this,
    };
    let mut expression = g.sql(node)?;
    if g.ast.is(node, Kind::Literal) && g.ast.is_string(node) {
        let name = g.ast.name(node).to_owned();
        let text = match kind {
            "TIMESTAMP" => name.replace('T', " "),
            _ => name,
        };
        let literal = g.ast.string(&text);
        expression = format!("{kind} {}", g.sql(literal)?);
    }
    let unit = match unit {
        Some(unit) => g.sql(unit)?,
        None => String::new(),
    };
    Ok(format!("DATE_TRUNC({unit}, {expression})"))
}

// py: generators/exasol.py::ExasolGenerator.datetrunc_sql
fn datetrunc(g: &mut Generator, id: NodeId) -> Sql {
    let week_start = g
        .ast
        .child(id, "unit")
        .filter(|&unit| {
            g.ast.is(unit, Kind::WeekStart)
                || matches!(
                    g.ast.name(unit),
                    "CENTURY" | "WEEK_OF_MONTH" | "WEEK_OF_YEAR" | "ISOYEAR"
                )
        })
        .is_some();
    match week_start {
        true => helpers::date_trunc_to_trunc_sql(g, id),
        false => trunc(g, id, "DATE"),
    }
}

fn is_case_insensitive(g: &Generator, node: NodeId) -> bool {
    g.ast.is(node, Kind::Collate)
        && g.ast
            .text(node, "expression")
            .eq_ignore_ascii_case("UTF8_LCASE")
}

// py: generators/exasol.py::_substring_index_sql
fn substring_index(g: &mut Generator, id: NodeId) -> Sql {
    let (Some(this), Some(delimiter), Some(count)) = (
        g.ast.child(id, "this"),
        g.ast.child(id, "delimiter"),
        g.ast.child(id, "count"),
    ) else {
        return Err(SqlglotError::Value("'delimiter'".to_owned()));
    };
    let count_sql = g.sql(count)?;
    // Only the sign and whether it is zero matter.
    let negative = g.ast.is(count, Kind::Neg);
    let number = match negative {
        true => g.ast.child(count, "this"),
        false => Some(count),
    };
    let zero = !number.is_some_and(|n| {
        g.ast.is_number(n) && g.ast.name(n).chars().any(|c| matches!(c, '1'..='9'))
    });

    let haystack = g.sql(this)?;
    if zero {
        return g.func(
            "SUBSTR",
            &[haystack.into(), "1".into(), "0".into()],
        );
    }

    let direction = if negative { "-1" } else { "1" };
    let occur = match negative {
        true => g.func("ABS", &[count_sql.into()])?,
        false => count_sql,
    };
    let delimiter_sql = g.sql(delimiter)?;
    let haystack_arg = match is_case_insensitive(g, this) {
        true => g.func("LOWER", &[haystack.clone().into()])?,
        false => haystack.clone(),
    };
    let delimiter_arg = match is_case_insensitive(g, delimiter) {
        true => g.func("LOWER", &[delimiter_sql.clone().into()])?,
        false => delimiter_sql.clone(),
    };
    let position = g.func(
        "INSTR",
        &[
            haystack_arg.into(),
            delimiter_arg.into(),
            direction.into(),
            occur.into(),
        ],
    )?;
    let nullable = g.func("NULLIF", &[position.into(), "0".into()])?;

    if negative {
        let length = g.func("LENGTH", &[delimiter_sql.into()])?;
        let start = g.func(
            "NVL",
            &[format!("{nullable} + {length}").into(), direction.into()],
        )?;
        return g.func("SUBSTR", &[haystack.into(), start.into()]);
    }

    let total = g.func("LENGTH", &[haystack.clone().into()])?;
    let length = g.func(
        "NVL",
        &[format!("{nullable} - 1").into(), total.into()],
    )?;
    g.func(
        "SUBSTR",
        &[haystack.into(), direction.into(), length.into()],
    )
}

/// `dialect.normalize_identifier(ident.copy()).this`.
fn key(g: &Generator, identifier: NodeId) -> String {
    let name = g.ast.name(identifier);
    let quoted = g.ast.get(identifier, "quoted").truthy();
    match g.dialect.normalization_strategy {
        NormalizationStrategy::CaseInsensitive => name.to_lowercase(),
        NormalizationStrategy::CaseInsensitiveUppercase => name.to_uppercase(),
        NormalizationStrategy::Uppercase if !quoted => name.to_uppercase(),
        NormalizationStrategy::CaseInsensitiveUppercase => name.to_uppercase(),
        NormalizationStrategy::Lowercase if !quoted => name.to_lowercase(),
        _ => name.to_owned(),
    }
}

/// Alias identifiers by normalized name; a later one replaces an earlier one.
type Aliases = Vec<(String, NodeId)>;

/// `node.transform(prefix_local)`: the new root.
fn prefix_local(g: &mut Generator, root: NodeId, aliases: &Aliases) -> NodeId {
    let columns: Vec<NodeId> = g.ast.find_all(root, &[Kind::Column], true).collect();
    let mut result = root;
    for column in columns {
        if g.ast.get(column, "table").truthy() {
            continue;
        }
        let Some(this) = g.ast.child(column, "this") else {
            continue;
        };
        let name = key(g, this);
        let Some(&(_, alias)) = aliases.iter().rfind(|(found, _)| *found == name) else {
            continue;
        };
        let alias = g.ast.copy(alias);
        let local = identifier(&mut g.ast, "LOCAL", false);
        let pairs = [("this", alias.into()), ("table", local.into())];
        let replacement = g.ast.create(Kind::Column, pairs);
        match column == root {
            true => result = replacement,
            false => {
                g.ast.replace(column, replacement);
            }
        }
    }
    result
}

fn identifier(ast: &mut Ast, name: &str, quoted: bool) -> NodeId {
    let pairs = [("this", name.into()), ("quoted", quoted.into())];
    ast.create(Kind::Identifier, pairs)
}

// py: generators/exasol.py::_add_local_prefix_for_aliases
fn add_local_prefix(g: &mut Generator, select: NodeId) {
    let selects = helpers::nodes(&g.ast, select, "expressions");
    let aliases: Aliases = selects
        .iter()
        .filter(|&&s| g.ast.is(s, Kind::Alias))
        .filter_map(|&s| g.ast.child(s, "alias"))
        .map(|alias| (key(g, alias), alias))
        .collect();

    let table = g.ast.find(select, &[Kind::Table], true);
    if let Some(name) = table.and_then(|table| g.ast.child(table, "this"))
        && g.ast.name(name).eq_ignore_ascii_case("LOCAL")
        && !g.ast.get(name, "quoted").truthy()
    {
        let quoted = identifier(&mut g.ast, "LOCAL", true);
        g.ast.replace(name, quoted);
    }

    for name in ["where", "group", "having"] {
        if let Some(clause) = g.ast.child(select, name) {
            let clause = prefix_local(g, clause, &aliases);
            g.ast.set(select, name, clause);
        }
    }

    let mut seen: Aliases = Vec::new();
    let mut new_selects = Vec::with_capacity(selects.len());
    for projection in selects {
        if g.ast.is(projection, Kind::Alias) {
            if let Some(this) = g.ast.child(projection, "this") {
                let inner = prefix_local(g, this, &seen);
                g.ast.set(projection, "this", inner);
            }
            if let Some(alias) = g.ast.child(projection, "alias") {
                seen.push((key(g, alias), alias));
            }
            new_selects.push(projection);
        } else {
            new_selects.push(prefix_local(g, projection, &seen));
        }
    }
    g.ast.set(select, "expressions", new_selects);
}

// py: generators/exasol.py::_qualify_unscoped_star
fn qualify_unscoped_star(g: &mut Generator, select: NodeId) {
    let selects = helpers::nodes(&g.ast, select, "expressions");
    let bare = |g: &Generator, e: NodeId| g.ast.is(e, Kind::Star) && g.ast.get(e, "this").is_none();
    let Some(&star) = selects.iter().find(|&&e| bare(g, e)) else {
        return;
    };
    if selects.iter().all(|&e| bare(g, e)) {
        return;
    }

    let mut sources: Vec<NodeId> = g.ast.child(select, "from_").into_iter().collect();
    sources.extend(helpers::nodes(&g.ast, select, "joins"));
    let mut names: Vec<(String, NodeId)> = Vec::new();
    for source in sources {
        let Some(source) = g.ast.child(source, "this") else {
            continue;
        };
        let name = g.ast.alias_or_name(source).to_owned();
        let table = g
            .ast
            .child(source, "this")
            .filter(|&t| g.ast.is(source, Kind::Table) && g.ast.is(t, Kind::Identifier));
        let ident = match table {
            Some(ident) => g.ast.copy(ident),
            None => {
                let safe = !name.is_empty()
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    && !name.starts_with(|c: char| c.is_ascii_digit());
                identifier(&mut g.ast, &name, !safe)
            }
        };
        match names.iter_mut().find(|(found, _)| *found == name) {
            Some(slot) => slot.1 = ident,
            None => names.push((name, ident)),
        }
    }
    if names.is_empty() {
        return;
    }

    let mut expressions = Vec::new();
    for projection in selects {
        if !bare(g, projection) {
            expressions.push(projection);
            continue;
        }
        for &(_, ident) in &names {
            let this = g.ast.copy(star);
            let ident = g.ast.copy(ident);
            let pairs = [("this", this.into()), ("table", ident.into())];
            expressions.push(g.ast.create(Kind::Column, pairs));
        }
    }
    g.ast.set(select, "expressions", expressions);
}

fn has_aggregate(g: &Generator, expression: NodeId) -> bool {
    transforms::walk_in_scope(&g.ast, expression)
        .into_iter()
        .any(|node| g.ast[node].kind.is_subclass(Kind::AggFunc))
}

// py: generators/exasol.py::_group_by_all
fn group_by_all(g: &mut Generator, select: NodeId) -> Result<(), SqlglotError> {
    let Some(group) = g
        .ast
        .child(select, "group")
        .filter(|&group| g.ast.get(group, "all").truthy())
    else {
        return Ok(());
    };
    let selects = helpers::nodes(&g.ast, select, "expressions");

    if g.ast.is_star(select) {
        if selects.iter().any(|&p| has_aggregate(g, p)) {
            return Err(SqlglotError::Unsupported(
                "GROUP BY ALL with star projection and aggregates is not supported by Exasol"
                    .to_owned(),
            ));
        }
        let distinct = g.ast.create(Kind::Distinct, []);
        g.ast.set(select, "distinct", distinct);
        g.ast.set(select, "group", Value::None);
        return Ok(());
    }

    let positions: Vec<NodeId> = (1..)
        .zip(&selects)
        .filter(|&(_, &p)| !has_aggregate(g, p))
        .map(|(i, _): (usize, _)| i)
        .collect::<Vec<_>>()
        .into_iter()
        .map(|i| g.ast.number(&i.to_string()))
        .collect();

    if positions.is_empty() {
        g.ast.set(select, "group", Value::None);
        return Ok(());
    }
    g.ast.set(group, "expressions", positions);
    g.ast.set(group, "all", Value::None);
    Ok(())
}

// py: generators/exasol.py::ExasolGenerator.select_sql
fn select(g: &mut Generator, id: NodeId) -> Sql {
    qualify_unscoped_star(g, id);
    add_local_prefix(g, id);
    group_by_all(g, id)?;
    g.select_sql(id)
}

// py: generators/exasol.py::ExasolGenerator.jsonextract_sql
fn jsonextract(g: &mut Generator, id: NodeId) -> Sql {
    let mut args = vec![value(g, id, "this"), value(g, id, "expression")];
    args.extend(g.ast.expressions(id).iter().cloned());
    let sql = g.func("JSON_EXTRACT", &args)?;
    Ok(match g.sql_key(id, "emits")? {
        emits if emits.is_empty() => sql,
        emits => format!("{sql} EMITS {emits}"),
    })
}

// py: generators/exasol.py::ExasolGenerator.regexplike_sql
fn regexplike(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["flag"])?;
    if !g.flag(id, "full_match")
        && let Some(pattern) = g.ast.child(id, "expression")
    {
        let replacement = if g.ast.is_string(pattern) {
            let text = format!(".*{}.*", g.ast.name(pattern));
            g.ast.string(&text)
        } else {
            let before = g.ast.string(".*");
            let after = g.ast.string(".*");
            let items = vec![before, pattern, after];
            let concat = g.ast.create(Kind::Concat, [("expressions", items.into())]);
            g.ast.create(Kind::Paren, [("this", concat.into())])
        };
        g.ast.set(id, "expression", replacement);
    }
    g.binary(id, "REGEXP_LIKE")
}

// py: generators/exasol.py::ExasolGenerator.show_sql
fn show(g: &mut Generator, id: NodeId) -> Sql {
    let name = g.ast.name(id).to_owned();
    let (column, table) = match name.as_str() {
        "TABLES" => ("TABLE_NAME", "EXA_ALL_TABLES"),
        "DATABASES" => ("SCHEMA_NAME", "EXA_SCHEMAS"),
        _ => return Err(crate::not_ported("generator.py::Generator.show_sql")),
    };
    let column = column_of(g, column);
    let table_name = g.ast.identifier(table, None);
    let db = g.ast.identifier("SYS", None);
    let table = g
        .ast
        .create(Kind::Table, [("this", table_name.into()), ("db", db.into())]);
    let from = g.ast.create(Kind::From, [("this", table.into())]);
    let select = g.ast.create(
        Kind::Select,
        [("expressions", vec![column].into()), ("from_", from.into())],
    );
    if name == "TABLES" {
        let db_name = g.ast.text(id, "db").to_uppercase();
        let filter = match db_name.is_empty() {
            true => g.ast.create(Kind::CurrentSchema, []),
            false => g.ast.string(&db_name),
        };
        let schema = column_of(g, "TABLE_SCHEMA");
        let condition = g
            .ast
            .create(Kind::EQ, [("this", schema.into()), ("expression", filter.into())]);
        let filtered = g.ast.create(Kind::Where, [("this", condition.into())]);
        g.ast.set(select, "where", filtered);
    }
    g.sql(select)
}

fn column_of(g: &mut Generator, name: &str) -> NodeId {
    let identifier = g.ast.identifier(name, None);
    g.ast.create(Kind::Column, [("this", identifier.into())])
}
