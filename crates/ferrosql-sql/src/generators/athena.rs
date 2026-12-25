//! Port of `sqlglot/generators/athena.py`. `AthenaTrinoGenerator` is a class of its own;
//! `AthenaGenerator` hands each statement to it or to Hive's.

use super::GeneratorPort;
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::{Dialect, GeneratorClass};
use crate::generator::{Generator, Sql, SqlFn};

pub const ATHENA_TRINO: GeneratorPort = GeneratorPort {
    transform,
    ..GeneratorPort::NONE
};
pub const ATHENA: GeneratorPort = GeneratorPort {
    ported: &["generate"],
    ..GeneratorPort::NONE
};

// py: generators/athena.py::AthenaTrinoGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        // py: generators/athena.py::_partitioned_by_property_sql
        Kind::PartitionedByProperty => |g, id| {
            table_property(g, id, "partitioned_by", "partitioning")
        },
        // py: generators/athena.py::_location_property_sql
        Kind::LocationProperty => |g, id| table_property(g, id, "external_location", "location"),
        _ => return None,
    })
}

// py: generators/athena.py::_is_iceberg_table
fn is_iceberg_table(ast: &Ast, properties: NodeId) -> bool {
    for p in ast.expressions(properties).iter().filter_map(Value::as_node) {
        if ast.is(p, Kind::Property) && ast.name(p) == "table_type" {
            return ast.text(p, "value").to_lowercase() == "iceberg";
        }
    }
    false
}

/// A table property whose name depends on `table_type`.
fn table_property(g: &mut Generator, id: NodeId, hive: &str, iceberg: &str) -> Sql {
    let is_iceberg = g.ast[id].parent.is_some_and(|parent| {
        g.ast.is(parent, Kind::Properties) && is_iceberg_table(&g.ast, parent)
    });
    let name = if is_iceberg { iceberg } else { hive };
    Ok(format!("{name}={}", g.sql_key(id, "this")?))
}

// py: generators/athena.py::_generate_as_hive
fn generate_as_hive(ast: &Ast, id: NodeId) -> bool {
    let kind = ast.text(id, "kind");
    if ast.is(id, Kind::Create) {
        if kind != "TABLE" {
            // CREATE VIEW is Trino, but CREATE SCHEMA, CREATE DATABASE, etc, is Hive
            return kind != "VIEW";
        }
        // CREATE EXTERNAL TABLE is Hive
        let external = ast.child(id, "properties").is_some_and(|properties| {
            ast.find(properties, &[Kind::ExternalProperty], true)
                .is_some()
        });
        if external {
            return true;
        }
        // Any CREATE TABLE other than CREATE TABLE ... AS <query> is Hive, but CTAS with a
        // leading USING EXTERNAL FUNCTION clause is Trino
        return ast.child(id, "expression").is_none_or(|query| {
            !ast.is(query, Kind::Query)
                && !(ast.is(query, Kind::Command)
                    && ast.text(query, "this").to_uppercase() == "USING")
        });
    }
    if ast.is_any(id, &[Kind::Alter, Kind::Drop, Kind::Describe, Kind::Show]) {
        // DROP VIEW is Trino, because CREATE VIEW is as well
        return !(ast.is(id, Kind::Drop) && kind == "VIEW");
    }
    false
}

// py: generators/athena.py::_HiveGenerator.alter_sql
fn wrap_added_columns(ast: &mut Ast, root: NodeId) {
    let alters: Vec<NodeId> = ast.find_all(root, &[Kind::Alter], true).collect();
    for alter in alters {
        let actions: Vec<NodeId> = ast
            .get(alter, "actions")
            .items()
            .iter()
            .filter_map(Value::as_node)
            .collect();
        if ast.text(alter, "kind") == "TABLE"
            && actions.first().is_some_and(|&a| ast.is(a, Kind::ColumnDef))
        {
            let schema = ast.create(Kind::Schema, [("expressions", actions.into())]);
            ast.set(alter, "actions", vec![schema]);
        }
    }
}

// py: generators/athena.py::AthenaGenerator.generate
#[recursive::recursive]
pub(crate) fn generate(g: &mut Generator, root: NodeId, copy: bool) -> Sql {
    let hive = generate_as_hive(&g.ast, root);
    let (name, class) = match hive {
        true => ("hive", GeneratorClass::Hive),
        false => ("trino", GeneratorClass::AthenaTrino),
    };
    let dialect = Dialect::get_or_raise(name)?;
    let root = match hive {
        true => {
            // `copy=False` rewrites the caller's tree here too
            let wrapped = g.ast.maybe_copy(root, copy);
            wrap_added_columns(&mut g.ast, wrapped);
            wrapped
        }
        false => root,
    };
    let ast = std::mem::take(&mut g.ast);
    let mut inner = Generator::with_class(dialect, class, g.options.clone(), ast)?;
    let sql = inner.generate_as(root, copy);
    g.ast = inner.ast;
    sql
}
