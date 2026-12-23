//! Rules ported from sqlglot's DuckDB parser and generator.
//!
//! `read` runs on a DuckDB source before any other rewrite, `write` on each node bound for DuckDB
//! or coming from it.

use crate::dialects::{transform_recursive, DialectType};
use crate::error::Result;
use crate::expressions::*;
use crate::transforms::eliminate_semi_and_anti_joins;

/// Applies the rules that need the tree as the source parser built it.
pub(in crate::dialects) fn read(
    expr: Expression,
    source: DialectType,
    target: DialectType,
) -> Result<Expression> {
    use DialectType as D;
    match source {
        D::DuckDB => transform_recursive(expr, &|e| Ok(read_json_path(e))),
        D::BigQuery if target == D::DuckDB => transform_recursive(expr, &|e| Ok(regexp_extract(e))),
        _ => Ok(expr),
    }
}

// py: helper regexp_capture_group_count, for the patterns both engines accept
fn capture_groups(pattern: &str) -> usize {
    let mut groups = 0;
    let mut in_class = false;
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '[' => in_class = true,
            ']' => in_class = false,
            '(' if !in_class && chars.peek() != Some(&'?') => groups += 1,
            _ => {}
        }
    }
    groups
}

// py: generators/duckdb.py::_regexp_extract_sql, for BigQuery's arguments
fn regexp_extract(e: Expression) -> Expression {
    let Expression::Function(f) = &e else {
        return e;
    };
    let named = f.name.eq_ignore_ascii_case("REGEXP_EXTRACT")
        || f.name.eq_ignore_ascii_case("REGEXP_SUBSTR");
    if !named || !f.qualified_name.is_empty() || !(2..=4).contains(&f.args.len()) {
        return e;
    }
    let mut this = f.args[0].clone();
    if let Some(position) = f.args.get(2).filter(|p| int(p).is_none_or(|n| n > 1)) {
        let substring = call("SUBSTRING", vec![this, position.clone()]);
        this = call("NULLIF", vec![substring, Expression::string("")]);
    }
    let mut args = vec![this, f.args[1].clone()];
    if string_literal(&f.args[1]).map(capture_groups) == Some(1) {
        args.push(signed(1));
    }
    let occurrence = f.args.get(3).cloned().unwrap_or_else(|| signed(1));
    call(
        "ARRAY_EXTRACT",
        vec![call("REGEXP_EXTRACT_ALL", args), occurrence],
    )
}

fn lambda(parameters: Vec<Identifier>, body: Expression) -> Expression {
    Expression::Lambda(Box::new(LambdaExpr {
        parameters,
        body,
        colon: false,
        parameter_types: Vec::new(),
    }))
}

// py: generators/duckdb.py::arrayall_sql
fn array_all(this: &Expression, predicate: &Expression) -> Expression {
    let (a, b) = (Identifier::new("_a"), Identifier::new("_b"));
    let both = Expression::And(binary(
        Expression::Identifier(a.clone()),
        Expression::Identifier(b.clone()),
    ));
    let mapped = call("LIST_TRANSFORM", vec![this.clone(), predicate.clone()]);
    call(
        "LIST_REDUCE",
        vec![
            mapped,
            lambda(vec![a, b], both),
            Expression::Boolean(BooleanLiteral { value: true }),
        ],
    )
}

// py: dialects/dialect.py::remove_from_array_using_filter
fn array_remove(this: &Expression, removed: &Expression, source: DialectType) -> Expression {
    let id = Identifier::new("_u");
    let keep = Expression::NullSafeNeq(binary(Expression::Identifier(id.clone()), removed.clone()));
    let filter = call("LIST_FILTER", vec![this.clone(), lambda(vec![id], keep)]);
    let propagates = !matches!(
        source,
        DialectType::Generic | DialectType::PostgreSQL | DialectType::DuckDB
    );
    let constant = matches!(
        removed,
        Expression::Literal(_) | Expression::Boolean(_) | Expression::ArrayFunc(_)
    ) || int(removed).is_some();
    if propagates && !constant {
        null_propagating(removed, filter)
    } else {
        filter
    }
}

fn extract(this: Expression, path: Expression, scalar: bool) -> Expression {
    let func = Box::new(JsonExtractFunc {
        options: None,
        source_dialect: None,
        this,
        path: canonical_path(path),
        returning: None,
        arrow_syntax: true,
        hash_arrow_syntax: false,
        wrapper_option: None,
        quotes_option: None,
        on_scalar_string: false,
        on_error: None,
    });
    if scalar {
        Expression::JsonExtractScalar(func)
    } else {
        Expression::JsonExtract(func)
    }
}

// py: parser.py::build_extract_json_with_path
fn read_json_path(e: Expression) -> Expression {
    match e {
        Expression::JsonExtract(mut f) => {
            f.path = canonical_path(f.path);
            Expression::JsonExtract(f)
        }
        Expression::JsonExtractScalar(mut f) => {
            f.path = canonical_path(f.path);
            Expression::JsonExtractScalar(f)
        }
        Expression::JsonExtractPath(mut f) if f.paths.len() == 1 => match f.paths.pop() {
            Some(path) => extract(f.this, path, false),
            None => Expression::JsonExtractPath(f),
        },
        Expression::Function(mut f) if f.args.len() == 2 && f.qualified_name.is_empty() => {
            let scalar = match f.name.to_ascii_uppercase().as_str() {
                "JSON_EXTRACT_PATH" => false,
                "JSON_EXTRACT_STRING" | "JSON_EXTRACT_PATH_TEXT" => true,
                "JSON_KEYS" => {
                    if let Some(path) = f.args.pop() {
                        f.args.push(canonical_path(path));
                    }
                    return Expression::Function(f);
                }
                _ => return Expression::Function(f),
            };
            match (f.args.pop(), f.args.pop()) {
                (Some(path), Some(this)) => extract(this, path, scalar),
                _ => Expression::Function(f),
            }
        }
        other => other,
    }
}

fn string_literal(expr: &Expression) -> Option<&str> {
    match expr {
        Expression::Literal(lit) => match lit.as_ref() {
            Literal::String(s) => Some(s),
            _ => None,
        },
        _ => None,
    }
}

enum Segment {
    Key(String),
    Index(String),
}

/// The segments of a `$...` path. `None` for the syntax this does not rewrite.
fn segments(path: &str) -> Option<Vec<Segment>> {
    let mut rest = path.strip_prefix('$')?;
    let mut out = Vec::new();
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('.') {
            if let Some(quoted) = after.strip_prefix('"') {
                let mut key = String::new();
                let mut chars = quoted.char_indices();
                loop {
                    match chars.next()? {
                        (_, '\\') => key.push(chars.next()?.1),
                        (at, '"') => {
                            rest = &quoted[at + 1..];
                            break;
                        }
                        (_, c) => key.push(c),
                    }
                }
                out.push(Segment::Key(key));
            } else {
                let end = after.find(['.', '[']).unwrap_or(after.len());
                let key = &after[..end];
                if key.is_empty() || key.contains(['*', '"', '\'', ' ']) {
                    return None;
                }
                out.push(Segment::Key(key.to_string()));
                rest = &after[end..];
            }
        } else {
            let (inner, after) = rest.strip_prefix('[')?.split_once(']')?;
            let quoted = ['"', '\'']
                .iter()
                .find_map(|&q| inner.strip_prefix(q)?.strip_suffix(q));
            if let Some(key) = quoted {
                out.push(Segment::Key(key.to_string()));
            } else if inner.parse::<i64>().is_ok() {
                out.push(Segment::Index(inner.to_string()));
            } else {
                return None;
            }
            rest = after;
        }
    }
    Some(out)
}

// py: generator.py::_jsonpathkey_sql
fn print_path(segments: &[Segment]) -> String {
    let mut out = String::from("$");
    for segment in segments {
        match segment {
            Segment::Index(index) => {
                out.push('[');
                out.push_str(index);
                out.push(']');
            }
            Segment::Key(key) => {
                out.push('.');
                let safe = key.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
                    && key.chars().all(|c| c == '_' || c.is_alphanumeric());
                if safe {
                    out.push_str(key);
                } else {
                    out.push('"');
                    out.push_str(&key.replace('"', "\\\""));
                    out.push('"');
                }
            }
        }
    }
    out
}

// py: dialects/duckdb.py::to_json_path
fn canonical_path(path: Expression) -> Expression {
    let Some(text) = string_literal(&path) else {
        return path;
    };
    let printed = if text.contains('\'') {
        None
    } else if text.starts_with('$') {
        segments(text).map(|s| print_path(&s))
    } else if text.is_empty() || text.starts_with('/') || text.trim().parse::<i64>().is_ok() {
        None
    } else {
        Some(print_path(&[Segment::Key(text.to_string())]))
    };
    match printed {
        Some(printed) => Expression::string(printed),
        None => path,
    }
}

/// Rewrites one node. `None` leaves it to the other rules.
pub(super) fn write(
    e: &Expression,
    source: DialectType,
    target: DialectType,
) -> Option<Expression> {
    if source == DialectType::DuckDB && target != DialectType::DuckDB {
        return from_duckdb(e, target);
    }
    if target != DialectType::DuckDB {
        return None;
    }
    match e {
        Expression::Function(f) if f.qualified_name.is_empty() => {
            function(f, &f.name.to_ascii_uppercase(), source)
        }
        Expression::ArrayRemove(f) => Some(array_remove(&f.this, &f.expression, source)),
        Expression::ArrayAll(f) => Some(array_all(&f.this, &f.expression)),
        Expression::TruncFunc(f) => date_trunc(&f.this, f.decimals.as_ref()?, source),
        // py: generator.py::mod_sql (MySQL returns NULL for a zero divisor)
        Expression::Mod(op) if source == DialectType::MySQL => {
            let mut op = op.clone();
            op.right = null_if(op.right, 0);
            Some(Expression::Mod(op))
        }
        // py: generators/duckdb.py::unicode_sql
        Expression::Unicode(_) if source == DialectType::SQLite => Some(null_if(e.clone(), -1)),
        Expression::GroupConcat(f) if source == DialectType::SQLite => {
            let mut f = f.clone();
            f.separator = Some(coalesce_separator(f.separator.as_ref()?)?);
            Some(Expression::GroupConcat(f))
        }
        Expression::StringAgg(f) if source == DialectType::SQLite => {
            let mut f = f.clone();
            f.separator = Some(coalesce_separator(f.separator.as_ref()?)?);
            Some(Expression::StringAgg(f))
        }
        _ => None,
    }
}

/// DuckDB constructs that another target spells differently.
fn from_duckdb(e: &Expression, target: DialectType) -> Option<Expression> {
    use DialectType as D;
    match e {
        Expression::Function(f) if f.name.eq_ignore_ascii_case("PRINTF") => {
            let name = match target {
                D::Spark | D::Databricks => "FORMAT_STRING",
                D::Generic | D::BigQuery | D::SQLite | D::PostgreSQL => "FORMAT",
                _ => return None,
            };
            Some(call(name, f.args.clone()))
        }
        Expression::Select(_)
            if matches!(
                target,
                D::BigQuery
                    | D::Drill
                    | D::MySQL
                    | D::Oracle
                    | D::PostgreSQL
                    | D::Presto
                    | D::Redshift
                    | D::Snowflake
                    | D::SQLite
                    | D::Teradata
                    | D::Trino
                    | D::TSQL
            ) =>
        {
            semi_joins(e)
        }
        _ if target == D::PostgreSQL => json_extract_path(e),
        _ => None,
    }
}

// py: transforms.py::eliminate_semi_and_anti_joins
fn semi_joins(e: &Expression) -> Option<Expression> {
    let Expression::Select(select) = e else {
        return None;
    };
    let semi = |join: &Join| {
        matches!(
            join.kind,
            JoinKind::Semi | JoinKind::LeftSemi | JoinKind::Anti | JoinKind::LeftAnti
        )
    };
    if !select.joins.iter().any(semi) {
        return None;
    }
    let lowered = eliminate_semi_and_anti_joins(e.clone()).ok()?;
    // The shared transform wraps its query in a subquery, which prints a second pair of parentheses.
    transform_recursive(lowered, &|node| {
        Ok(match node {
            Expression::Exists(mut exists) => {
                if let Expression::Subquery(subquery) = exists.this {
                    exists.this = subquery.this;
                }
                Expression::Exists(exists)
            }
            other => other,
        })
    })
    .ok()
}

// py: generators/postgres.py::_json_extract_sql
fn json_extract_path(e: &Expression) -> Option<Expression> {
    let (f, name) = match e {
        Expression::JsonExtract(f) => (f, "JSON_EXTRACT_PATH"),
        Expression::JsonExtractScalar(f) => (f, "JSON_EXTRACT_PATH_TEXT"),
        _ => return None,
    };
    let segments = segments(string_literal(&f.path)?)?;
    if segments.is_empty() {
        return None;
    }
    let mut args = vec![f.this.clone()];
    args.extend(segments.into_iter().map(|segment| match segment {
        Segment::Key(key) => Expression::string(key),
        Segment::Index(index) => Expression::string(index),
    }));
    Some(call(name, args))
}

fn call(name: &str, args: Vec<Expression>) -> Expression {
    Expression::Function(Box::new(Function::new(name.to_string(), args)))
}

fn function(f: &Function, name: &str, source: DialectType) -> Option<Expression> {
    use DialectType as D;
    match (name, f.args.as_slice()) {
        ("SLICE", [this, start, length])
            if matches!(
                source,
                D::Presto | D::Trino | D::Athena | D::Spark | D::Databricks
            ) =>
        {
            Some(array_slice(this, start, length))
        }
        ("ARRAY_INSERT", [this, position, element]) => {
            let offset = match source {
                D::Spark | D::Databricks => 1,
                D::Generic | D::Snowflake => 0,
                _ => return None,
            };
            array_insert(this, int(position)?, element, offset)
        }
        ("ARRAY_REMOVE_AT", [this, position]) if matches!(source, D::Generic | D::Snowflake) => {
            Some(array_remove_at(this, int(position)?))
        }
        ("TRUNC" | "TRUNCATE", [this, unit]) => date_trunc(this, unit, source),
        ("ARRAY_REMOVE", [this, removed]) => Some(array_remove(this, removed, source)),
        ("ARRAY_ALL", [this, predicate]) => Some(array_all(this, predicate)),
        ("FORMAT", [_, ..])
            if matches!(source, D::Generic | D::BigQuery | D::SQLite | D::PostgreSQL) =>
        {
            Some(call("PRINTF", f.args.clone()))
        }
        ("FORMAT_STRING", [_, ..]) if matches!(source, D::Spark | D::Databricks | D::Hive) => {
            Some(call("PRINTF", f.args.clone()))
        }
        _ => None,
    }
}

fn null_if(value: Expression, when: i64) -> Expression {
    call("NULLIF", vec![value, signed(when)])
}

// py: generators/duckdb.py::groupconcat_sql
fn coalesce_separator(separator: &Expression) -> Option<Expression> {
    string_literal(separator)
        .is_none()
        .then(|| call("COALESCE", vec![separator.clone(), Expression::string("")]))
}

fn int(e: &Expression) -> Option<i64> {
    match e {
        Expression::Literal(lit) => match lit.as_ref() {
            Literal::Number(n) => n.parse().ok(),
            _ => None,
        },
        Expression::Neg(op) => int(&op.this)?.checked_neg(),
        _ => None,
    }
}

fn signed(n: i64) -> Expression {
    Expression::number(n)
}

fn binary(left: Expression, right: Expression) -> Box<BinaryOp> {
    Box::new(BinaryOp::new(left, right))
}

fn case(whens: Vec<(Expression, Expression)>, else_: Expression) -> Expression {
    Expression::Case(Box::new(Case {
        operand: None,
        whens,
        else_: Some(else_),
        comments: Vec::new(),
        inferred_type: None,
    }))
}

// py: generators/duckdb.py::arrayslice_sql
fn array_slice(this: &Expression, start: &Expression, length: &Expression) -> Expression {
    let literal = int(start);
    let mut start = start.clone();
    if literal.is_none_or(|n| n < 0) {
        let size = call("ARRAY_LENGTH", vec![this.clone()]);
        let negated = Expression::Neg(Box::new(UnaryOp::new(size.clone())));
        let from_end = Expression::Add(binary(
            Expression::Add(binary(size.clone(), start.clone())),
            signed(1),
        ));
        start = case(
            vec![
                (
                    Expression::Lt(binary(start.clone(), negated)),
                    Expression::Add(binary(size, signed(1))),
                ),
                (Expression::Lt(binary(start.clone(), signed(0))), from_end),
            ],
            start,
        );
    }
    let end = match (literal, int(length)) {
        (Some(from), Some(length)) => signed(from.saturating_add(length).saturating_sub(1)),
        _ => {
            let length = Expression::Cast(Box::new(Cast {
                this: length.clone(),
                to: DataType::BigInt { length: None },
                trailing_comments: Vec::new(),
                double_colon_syntax: false,
                format: None,
                default: None,
                inferred_type: None,
            }));
            // A binary operand of `+` is parenthesized by sqlglot; a CASE is not.
            let left = if matches!(start, Expression::Add(_) | Expression::Sub(_)) {
                Expression::Paren(Box::new(Paren {
                    this: start.clone(),
                    trailing_comments: Vec::new(),
                }))
            } else {
                start.clone()
            };
            Expression::Sub(binary(Expression::Add(binary(left, length)), signed(1)))
        }
    };
    call("ARRAY_SLICE", vec![this.clone(), start, end])
}

fn slice(this: &Expression, start: Option<Expression>, end: Option<Expression>) -> Expression {
    Expression::ArraySlice(Box::new(ArraySlice {
        this: this.clone(),
        start,
        end,
    }))
}

fn null_propagating(this: &Expression, value: Expression) -> Expression {
    let is_null = Expression::IsNull(Box::new(IsNull {
        this: this.clone(),
        not: false,
        postfix_form: false,
    }));
    case(vec![(is_null, Expression::null())], value)
}

/// `LENGTH(this) + position`, the last index kept before a position counted from the end.
fn before_end(this: &Expression, position: i64) -> Expression {
    let length = call("LENGTH", vec![this.clone()]);
    Expression::Add(binary(length, signed(position)))
}

// py: generators/duckdb.py::_array_insert_sql
fn array_insert(
    this: &Expression,
    position: i64,
    element: &Expression,
    offset: i64,
) -> Option<Expression> {
    let element = Expression::ArrayFunc(Box::new(ArrayConstructor {
        expressions: vec![element.clone()],
        bracket_notation: true,
        use_list_keyword: false,
        inferred_type: None,
    }));
    let append = offset == 1 && position == -1;
    let position = match position {
        p if p > 0 => p.checked_sub(offset)?,
        p if p < 0 => p.checked_add(offset)?,
        p => p,
    };
    let parts = if append {
        vec![this.clone(), element]
    } else if position == 0 {
        vec![element, this.clone()]
    } else if position > 0 {
        vec![
            slice(this, Some(signed(1)), Some(signed(position))),
            element,
            slice(this, Some(signed(position.checked_add(1)?)), None),
        ]
    } else {
        let end = before_end(this, position);
        let start = Expression::Add(binary(end.clone(), signed(1)));
        vec![
            slice(this, Some(signed(1)), Some(end)),
            element,
            slice(this, Some(start), None),
        ]
    };
    Some(null_propagating(this, call("LIST_CONCAT", parts)))
}

// py: generators/duckdb.py::_array_remove_at_sql
fn array_remove_at(this: &Expression, position: i64) -> Expression {
    let value = if position == 0 {
        slice(this, Some(signed(2)), None)
    } else if position > 0 {
        call(
            "LIST_CONCAT",
            vec![
                slice(this, Some(signed(1)), Some(signed(position))),
                slice(this, Some(signed(position.saturating_add(2))), None),
            ],
        )
    } else if position == -1 {
        slice(this, Some(signed(1)), Some(before_end(this, position)))
    } else {
        let end = before_end(this, position);
        let start = Expression::Add(binary(end.clone(), signed(2)));
        call(
            "LIST_CONCAT",
            vec![
                slice(this, Some(signed(1)), Some(end)),
                slice(this, Some(start), None),
            ],
        )
    };
    null_propagating(this, value)
}

/// `TRUNC(x, unit)` on a date or time, from the dialects that spell `DATE_TRUNC` that way.
fn date_trunc(this: &Expression, unit: &Expression, source: DialectType) -> Option<Expression> {
    use DialectType as D;
    if !matches!(source, D::Exasol | D::Oracle | D::Snowflake | D::Redshift) {
        return None;
    }
    let unit = match string_literal(unit)?.to_ascii_uppercase().as_str() {
        "YEAR" | "YYYY" | "YY" | "Y" | "SYEAR" | "SYYYY" | "YYY" => "YEAR",
        "QUARTER" | "Q" => "QUARTER",
        "MONTH" | "MON" | "MM" | "RM" => "MONTH",
        "WEEK" | "WW" | "IW" | "W" => "WEEK",
        "DAY" | "DD" | "DDD" | "J" => "DAY",
        "HOUR" | "HH" | "HH12" | "HH24" => "HOUR",
        "MINUTE" | "MI" => "MINUTE",
        "SECOND" | "SS" => "SECOND",
        _ => return None,
    };
    let trunc = call("DATE_TRUNC", vec![Expression::string(unit), this.clone()]);
    Some(match this {
        Expression::Cast(c) if source == D::Snowflake && c.to == DataType::Date => {
            Expression::Cast(Box::new(Cast {
                this: trunc,
                to: DataType::Date,
                trailing_comments: Vec::new(),
                double_colon_syntax: false,
                format: None,
                default: None,
                inferred_type: None,
            }))
        }
        _ => trunc,
    })
}
