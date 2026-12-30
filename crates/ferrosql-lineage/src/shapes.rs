//! What statements say about the columns of tables, for `check`. It reports only what is certain,
//! so whatever is not followed here leaves the columns of a table unknown.

use std::collections::{BTreeMap, BTreeSet};

use ferrosql::ast::{Ast, Kind, NodeId, Value, nodes};
use ferrosql::partial_lineage::TableSchema;

use crate::analyze::last_part;
use crate::writes::{self, Effect, table_name};

#[derive(Clone, Default)]
pub(crate) struct Shape {
    /// The columns a `CREATE TABLE (..)` or `CREATE VIEW (..)` lists.
    declared: Option<BTreeSet<String>>,
    added: BTreeSet<String>,
    /// A query gives the table its columns.
    query: bool,
    unknown: bool,
}

impl Shape {
    /// Written or altered by what is not followed.
    pub(crate) fn unknown() -> Self {
        Self {
            unknown: true,
            ..Self::default()
        }
    }

    pub(crate) fn merge(&mut self, other: Shape) {
        if let Some(columns) = other.declared {
            self.declared.get_or_insert_default().extend(columns);
        }
        self.added.extend(other.added);
        self.query |= other.query;
        self.unknown |= other.unknown;
    }

    /// Changed otherwise than by creating it.
    pub(crate) fn doubtful(&self) -> bool {
        self.unknown || !self.added.is_empty()
    }

    /// Whether it declares the columns.
    pub(crate) fn declares(&self) -> bool {
        self.declared.is_some()
    }

    /// Whether it is more than a name which some statement mentions.
    pub(crate) fn changes(&self) -> bool {
        self.unknown || self.query || self.declared.is_some() || !self.added.is_empty()
    }

    /// The columns, where `found` are those the query which defines the table gives it.
    pub(crate) fn schema(&self, found: Option<TableSchema>) -> TableSchema {
        let base = match (&self.declared, self.query) {
            _ if self.unknown => None,
            (Some(columns), false) => Some(TableSchema {
                columns: columns.iter().map(|c| (c.clone(), None)).collect(),
                complete: true,
            }),
            (Some(_), true) => None,
            (None, _) => found,
        };
        let Some(mut schema) = base else {
            return TableSchema::default();
        };
        let mut added = self.added.clone();
        for (name, _) in &schema.columns {
            added.remove(name);
        }
        schema
            .columns
            .extend(added.into_iter().map(|name| (name, None)));
        schema
    }
}

/// The names a column list declares, or `None` if it may bring others too.
fn listed(ast: &Ast, schema: NodeId) -> Option<Vec<String>> {
    let mut columns = Vec::new();
    for part in nodes(ast, schema, "expressions") {
        if ast.is_any(part, &[Kind::ColumnDef, Kind::Identifier]) {
            columns.push(ast.name(part).to_owned());
        } else if !ast.is_any(
            part,
            &[
                Kind::Constraint,
                Kind::PrimaryKey,
                Kind::ForeignKey,
                Kind::UniqueColumnConstraint,
                Kind::CheckColumnConstraint,
                Kind::IndexColumnConstraint,
            ],
        ) {
            return None;
        }
    }
    Some(columns)
}

fn created(ast: &Ast, stmt: NodeId) -> Shape {
    let view = ast.text(stmt, "kind").eq_ignore_ascii_case("view");
    let query = ast.child(stmt, "expression").is_some();
    let other_columns = ast.walk(stmt, true).any(|n| {
        ast.is_any(
            n,
            &[
                Kind::LikeProperty,
                Kind::InheritsProperty,
                Kind::PartitionedOfProperty,
                // Snowflake: an external table has a column `VALUE` too
                Kind::ExternalProperty,
            ],
        )
    });
    if writes::is_temporary(ast, stmt) || other_columns || ast.child(stmt, "clone").is_some() {
        return Shape::unknown();
    }
    let Some(schema) = ast.child(stmt, "this").filter(|&t| ast.is(t, Kind::Schema)) else {
        return match query {
            true => Shape {
                query: true,
                ..Shape::default()
            },
            false => Shape::unknown(),
        };
    };
    // a table made from a query may have more columns than it lists
    let Some(mut columns) = listed(ast, schema).filter(|_| view || !query) else {
        return Shape::unknown();
    };
    // `CREATE MATERIALIZED VIEW v (CONSTRAINT ..) AS SELECT ..` lists no column
    if columns.is_empty() && query {
        return Shape {
            query: true,
            ..Shape::default()
        };
    }
    // Hive and Spark: `PARTITIONED BY (day STRING)` is one more column
    for node in ast.walk(stmt, true) {
        if ast.is(node, Kind::PartitionedByProperty)
            && let Some(partition) = ast.child(node, "this")
        {
            let defined = nodes(ast, partition, "expressions")
                .into_iter()
                .filter(|&c| ast.is(c, Kind::ColumnDef));
            columns.extend(defined.map(|c| ast.name(c).to_owned()));
        }
    }
    Shape {
        declared: Some(columns.into_iter().collect()),
        ..Shape::default()
    }
}

/// The columns of an `ALTER TABLE` which only adds some or changes their types.
fn added_columns(ast: &Ast, stmt: NodeId) -> Option<(String, BTreeSet<String>)> {
    if !ast.is(stmt, Kind::Alter) {
        return None;
    }
    let mut added = BTreeSet::new();
    for action in nodes(ast, stmt, "actions") {
        if ast.is(action, Kind::ColumnDef) {
            added.insert(ast.name(action).to_owned());
        } else if !ast.is_any(
            action,
            &[Kind::AlterColumn, Kind::AddConstraint, Kind::AlterSet],
        ) {
            return None;
        }
    }
    let name = ast.child(stmt, "this").and_then(|t| table_name(ast, t))?;
    Some((name, added))
}

/// What the statements say, by the table's dotted name in lower case. A name which is only
/// written or altered by what is not followed is unknown.
pub(crate) fn shapes(ast: &Ast, statements: &[Option<NodeId>]) -> BTreeMap<String, Shape> {
    let mut found: BTreeMap<String, Shape> = BTreeMap::new();
    let mut add = |name: String, shape: Shape| found.entry(name).or_default().merge(shape);
    let target = |node: NodeId| ast.child(node, "this").and_then(|t| table_name(ast, t));
    let mut uses = false;
    for &stmt in statements.iter().flatten() {
        if ast.is(stmt, Kind::Use) {
            uses = true;
        } else if ast.is(stmt, Kind::Create) {
            let kind = ast.text(stmt, "kind").to_ascii_uppercase();
            if let Some(name) = target(stmt) {
                // a stream, a synonym and whatever else exists too
                let table = kind.ends_with("TABLE") || kind == "VIEW";
                let shape = table.then(|| created(ast, stmt));
                add(name, shape.unwrap_or_else(Shape::unknown));
            }
        } else if ast.is(stmt, Kind::Cache) {
            target(stmt)
                .into_iter()
                .for_each(|n| add(n, Shape::unknown()));
        } else if let Some((name, added)) = added_columns(ast, stmt) {
            add(
                name,
                Shape {
                    added,
                    ..Shape::default()
                },
            );
        } else if ast.is(stmt, Kind::Merge)
            && matches!(ast.get(stmt, "schema_evolution"), Value::Bool(true))
        {
            target(stmt)
                .into_iter()
                .for_each(|n| add(n, Shape::unknown()));
        } else if let Effect::Unknown(names) = writes::effect(ast, stmt) {
            // `EXEC sp_rename 't.a', ..` names the table and its column in a string
            let strings = ast.walk(stmt, true).filter(|&n| ast.is_string(n));
            for word in strings.flat_map(|n| writes::words(ast.name(n))) {
                if let Some((table, _)) = word.rsplit_once('.') {
                    add(table.to_owned(), Shape::unknown());
                }
                add(word, Shape::unknown());
            }
            // `ALTER SCHEMA s TRANSFER r.t` makes `s.t`, which it does not name
            let moved = names.iter().any(|n| n == "transfer");
            for name in names {
                if moved {
                    add(last_part(&name).to_owned(), Shape::unknown());
                }
                add(name, Shape::unknown());
            }
        }
        for node in ast.walk(stmt, true) {
            if ast.is(node, Kind::Into)
                && !ast.is(stmt, Kind::Insert)
                && let Some(name) = target(node)
            {
                add(
                    name,
                    Shape {
                        query: true,
                        ..Shape::default()
                    },
                );
            }
        }
    }
    // after a `USE` a short name means a table elsewhere
    if uses {
        for (name, shape) in &mut found {
            shape.unknown |= !name.contains('.');
        }
    }
    found
}
