//! Which tables a statement writes. This is an allow-list: a statement which is not known to write
//! nothing, or to write only its target, writes every table it names.

use std::collections::BTreeSet;

use ferrosql::ast::{Ast, Kind, NodeId};

/// The dotted name of a table node, lower case.
pub(crate) fn table_name(ast: &Ast, mut node: NodeId) -> Option<String> {
    if ast.is(node, Kind::Schema) {
        node = ast.child(node, "this")?;
    }
    if !ast.is(node, Kind::Table) || ast.name(node).is_empty() {
        return None;
    }
    let parts = [
        ast.text(node, "catalog"),
        ast.text(node, "db"),
        ast.name(node),
    ];
    let parts: Vec<&str> = parts.into_iter().filter(|p| !p.is_empty()).collect();
    Some(parts.join(".").to_lowercase())
}

/// Whether two table names may mean the same table, as `v` and `m.v` do.
pub(crate) fn same_table(a: &str, b: &str) -> bool {
    a.split('.')
        .rev()
        .zip(b.split('.').rev())
        .all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// Whether `name` lives in a read-only system schema (catalog/metadata tables).
pub(crate) fn is_system_table(name: &str) -> bool {
    const SYSTEM_SCHEMAS: &[&str] = &[
        "information_schema",
        "pg_catalog",
        "sys",
        "system",
        "account_usage",
    ];
    let mut parts = name.split('.');
    let _last = parts.next_back();
    parts.any(|p| SYSTEM_SCHEMAS.iter().any(|s| p.eq_ignore_ascii_case(s)))
}

/// Whether two write targets match without pairing an unqualified name with a qualified one.
pub(crate) fn same_write_target(a: &str, b: &str) -> bool {
    a.contains('.') == b.contains('.') && same_table(a, b)
}

pub(crate) fn is_temporary(ast: &Ast, stmt: NodeId) -> bool {
    ast.child(stmt, "properties").is_some_and(|props| {
        ast.walk(props, true)
            .any(|n| ast.is(n, Kind::TemporaryProperty))
    })
}

/// A `CREATE TABLE (columns)` which brings no rows.
pub(crate) fn is_ddl(ast: &Ast, stmt: NodeId) -> bool {
    ast.is(stmt, Kind::Create)
        && ast.text(stmt, "kind").eq_ignore_ascii_case("table")
        && ast
            .child(stmt, "this")
            .is_some_and(|t| ast.is(t, Kind::Schema))
        && ast.child(stmt, "expression").is_none()
        && ast.child(stmt, "clone").is_none()
        && !ast.child(stmt, "properties").is_some_and(|props| {
            ast.walk(props, true)
                .any(|n| ast.is(n, Kind::LocationProperty))
        })
}

pub(crate) enum Effect {
    /// Nothing is written.
    None,
    /// The statement writes these, and reads what it names otherwise.
    Writes(Vec<String>),
    /// Not understood: it may read and write any table it names.
    Unknown(Vec<String>),
}

pub(crate) fn effect(ast: &Ast, stmt: NodeId) -> Effect {
    let target = |node| {
        ast.child(node, "this")
            .and_then(|t| table_name(ast, t))
            .into_iter()
    };
    let tables = || {
        ast.walk(stmt, true)
            .filter_map(|n| table_name(ast, n))
            .collect::<Vec<_>>()
    };
    let nothing = [
        Kind::Select,
        Kind::SetOperation,
        Kind::Subquery,
        Kind::Semicolon,
        Kind::Set,
        Kind::Use,
        Kind::Declare,
        Kind::Describe,
        Kind::Grant,
        Kind::Revoke,
        Kind::Comment,
        Kind::Analyze,
        Kind::TruncateTable,
        Kind::Drop,
        Kind::Refresh,
        Kind::Cache,
        Kind::Uncache,
        Kind::Pragma,
        Kind::Show,
        Kind::Optimize,
        Kind::Transaction,
        Kind::Commit,
        Kind::Rollback,
    ];
    if ast.is_any(stmt, &nothing) {
        Effect::None
    } else if ast.is(stmt, Kind::Create) {
        let kind = ast.text(stmt, "kind").to_ascii_uppercase();
        let no_table = ["FUNCTION", "SCHEMA", "DATABASE", "INDEX"].contains(&kind.as_str());
        if no_table || is_temporary(ast, stmt) {
            Effect::None
        } else {
            Effect::Writes(target(stmt).collect())
        }
    } else if ast.is_any(
        stmt,
        &[
            Kind::Insert,
            Kind::Merge,
            Kind::Update,
            Kind::Delete,
            Kind::Copy,
        ],
    ) {
        Effect::Writes(target(stmt).collect())
    } else if ast.is(stmt, Kind::Command) {
        let verb = ast.text(stmt, "this").to_ascii_uppercase();
        let harmless = [
            "OPTIMIZE",
            "VACUUM",
            "SHOW",
            "DESCRIBE",
            "ANALYZE",
            "REFRESH",
            "MSCK",
            "MSCK REPAIR",
            "SET",
            "USE",
            "GRANT",
            "REVOKE",
            "COMMENT",
            "RESET",
            "LIST",
            "EXPLAIN",
        ];
        if harmless.contains(&verb.as_str()) {
            Effect::None
        } else {
            Effect::Unknown(words(ast.text(stmt, "expression")))
        }
    } else {
        // ALTER (a rename writes both names), multi-table INSERT and whatever else
        Effect::Unknown(tables())
    }
}

/// Every word of a text which could name a table.
pub(crate) fn words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = text
        .split(|c: char| !(c.is_alphanumeric() || "_.`".contains(c)))
        .map(|w| w.replace('`', "").trim_matches('.').to_lowercase())
        .filter(|w| !w.is_empty() && w.split('.').count() <= 3)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The tables a text which cannot be parsed may create or alter: the names after `TABLE`, `VIEW`
/// and `RENAME TO`.
pub(crate) fn names_after_table(text: &str) -> Vec<String> {
    // word by word: the text may be a file which is too large to parse
    let found = text
        .split(|c: char| !(c.is_alphanumeric() || "_.`\"[]".contains(c)))
        .map(|w| w.replace(['`', '"', '[', ']'], "").to_lowercase())
        .filter(|w| !w.is_empty());
    let mut names = BTreeSet::new();
    let mut wanted = false;
    let mut previous = String::new();
    for word in found {
        if wanted && !["if", "not", "exists"].contains(&word.as_str()) {
            names.insert(word.clone());
            wanted = false;
        }
        let renamed = word == "to" && previous == "rename";
        wanted |= renamed || word == "table" || word == "view";
        previous = word;
    }
    names.into_iter().collect()
}

/// The words of a file which cannot be parsed, if it may write anything.
pub(crate) fn words_if_writing(sql: &str) -> Vec<String> {
    let verbs = [
        "insert", "merge", "update", "delete", "copy", "alter", "create", "replace", "restore",
        "apply",
    ];
    let found = words(sql);
    if found.iter().any(|w| verbs.contains(&w.as_str())) {
        found
    } else {
        Vec::new()
    }
}
