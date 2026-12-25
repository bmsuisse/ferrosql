//! What only a Rust caller of the optimizer reaches.

use std::cell::RefCell;

use ferrosql_core::ast::{Ast, Kind, NodeId, Value};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::lineage::{self, lineage};
use ferrosql_core::optimizer::annotate_types::Memory;
use ferrosql_core::optimizer::eliminate_ctes::eliminate_ctes;
use ferrosql_core::optimizer::journal::{Journal, revert};
use ferrosql_core::optimizer::optimize_joins::reorder_joins;
use ferrosql_core::optimizer::qualify_columns::{self, qualify_columns};
use ferrosql_core::optimizer::schema::{Mapping, MappingSchema, SchemaCache, SchemaHost};
use ferrosql_core::optimizer::scope::traverse_scope;
use ferrosql_core::optimizer::{self, Rule, optimize};

type Res = Result<(), Box<dyn std::error::Error>>;

fn parse(sql: &str) -> Result<(Ast, NodeId), SqlglotError> {
    Dialect::get_or_raise("")?.parse_one(sql, Default::default())
}

fn schema() -> Result<MappingSchema, SqlglotError> {
    let columns = Mapping::from_iter([("a", "INT".into())]);
    let tables = Mapping::from_iter([("x", columns)]);
    MappingSchema::from_mapping(tables, Dialect::get_or_raise("")?, true)
}

#[test]
fn a_borrowed_annotator_is_refused() -> Res {
    let (mut ast, root) = parse("SELECT a FROM x")?;
    let memory = RefCell::new(Memory::default());
    let held = memory.borrow_mut();
    let options = qualify_columns::Options {
        memory: Some(&memory),
        ..Default::default()
    };
    assert!(qualify_columns(&mut ast, root, &mut schema()?, options).is_err());
    drop(held);
    Ok(())
}

#[derive(Debug)]
struct Columns;

impl SchemaHost for Columns {
    fn column_names(&self, _: &Ast, _: NodeId, _: bool) -> Result<Vec<String>, SqlglotError> {
        Ok(vec!["a".to_owned()])
    }
}

#[test]
fn a_host_without_types_leaves_them_to_the_mapping() -> Res {
    let (ast, root) = parse("SELECT a FROM x")?;
    assert!(Columns.column_type(&ast, root, root).is_none());
    let mut schema = schema()?;
    let (mut table, root) = schema.parse_table("x")?;
    schema.column_names(&mut table, root, false)?;
    schema.clear_cache(SchemaCache::NormalizedTable);
    assert_eq!(schema.cache_len(SchemaCache::NormalizedTable), 0);
    Ok(())
}

#[test]
fn revert_restores_the_tree() -> Res {
    let dialect = Dialect::get_or_raise("")?;
    let sql = "WITH y AS (SELECT a FROM x) SELECT a FROM z";
    let (mut ast, root) = parse(sql)?;
    let mut journal = Journal::new();
    eliminate_ctes(&mut ast, root, Some(&mut journal))?;
    revert(&mut ast, &mut journal, 0);
    assert_eq!(dialect.generate(&mut ast, root, Default::default())?, sql);
    Ok(())
}

#[test]
fn a_rule_can_be_run_alone() -> Res {
    let dialect = Dialect::get_or_raise("")?;
    for rule in [Rule::IsolateTableSelects, Rule::NormalizeIdentifiers] {
        let (mut ast, root) = parse("SELECT A FROM X")?;
        let rules = [rule];
        let mut options = optimizer::Options::default();
        options.rules = &rules;
        let root = optimize(&mut ast, root, &dialect, &mut schema()?, options)?;
        let sql = dialect.generate(&mut ast, root, Default::default())?;
        assert!(sql.eq_ignore_ascii_case("SELECT a FROM x"), "{sql}");
    }
    Ok(())
}

#[test]
fn a_lineage_walk_visits_each_node_once() -> Res {
    let dialect = Dialect::get_or_raise("")?;
    let sql = "WITH c AS (SELECT a FROM x) SELECT c.a + d.a AS s FROM c, c AS d";
    let options = lineage::Options::default();
    let found = lineage(Some("s"), sql, &mut schema()?, &dialect, options)?;
    let mut walked = found.walk(found.roots[0].1);
    assert_eq!(walked.first(), Some(&found.roots[0].1));
    let count = walked.len();
    walked.sort_unstable();
    walked.dedup();
    assert_eq!(walked.len(), count);
    Ok(())
}

#[test]
fn scopes_answer_the_same_twice() -> Res {
    let (mut ast, root) = parse("SELECT nope.a FROM (SELECT a FROM x) AS s")?;
    let (mut scopes, order) = traverse_scope(&mut ast, root)?;
    for scope in order {
        let first = scopes.local_columns(&mut ast, scope)?;
        assert_eq!(scopes.local_columns(&mut ast, scope)?, first);
        assert!(!scopes.is_null_extended(&ast, scope, "nope"));
    }
    Ok(())
}

/// A tree no parser builds, to reach the guards of the rules.
fn without(sql: &str, kind: Kind, key: &'static str) -> Result<(Ast, NodeId), SqlglotError> {
    let (mut ast, root) = parse(sql)?;
    let found: Vec<NodeId> = ast.find_all(root, &[kind], true).collect();
    for node in found {
        ast.set(node, key, Value::None);
    }
    Ok((ast, root))
}

#[test]
fn broken_trees_are_errors() -> Res {
    let union = "SELECT a FROM x UNION SELECT a FROM y";
    let (mut ast, root) = without(union, Kind::Union, "expression")?;
    assert!(traverse_scope(&mut ast, root).is_err());

    let (mut ast, root) = without(
        "WITH c AS (SELECT a FROM x) SELECT a FROM c",
        Kind::CTE,
        "this",
    )?;
    assert!(traverse_scope(&mut ast, root).is_err());

    let (mut ast, root) = parse("SELECT a FROM x")?;
    let from: Vec<NodeId> = ast.find_all(root, &[Kind::From], true).collect();
    ast.pop(from[0]);
    assert!(reorder_joins(&mut ast, from[0]).is_err());
    Ok(())
}
