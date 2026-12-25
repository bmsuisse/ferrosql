//! `Parser(schema=...)`: types inferred from a schema, carried back to the tree as parsed.

use std::collections::{HashMap, HashSet};

use crate::ast::{Ast, Key, Kind, NodeId, Value};
use crate::dialects::{Dialect, first_parsed};
use crate::errors::SqlglotError;
use crate::optimizer::annotate_types::annotate_types;
use crate::optimizer::qualify::{self, qualify};
use crate::optimizer::qualify_columns;
use crate::optimizer::schema::MappingSchema;
use crate::parser::{ParserOptions, into_error};

/// A node of the parsed tree, its twin in the copy, and where the twin was before `qualify`.
struct Twin {
    node: NodeId,
    twin: NodeId,
    this: Option<NodeId>,
    parent: Option<NodeId>,
    arg_key: Option<Key>,
    index: Option<usize>,
}

type ListKey = (NodeId, Key);

/// The list arg of a column before `qualify`: its nodes, and which of them are stars.
type Snapshot = (Vec<NodeId>, Vec<bool>);

/// What [`parse_typed`] reads.
#[derive(Clone, Copy, Debug)]
pub enum Target<'a> {
    /// `parse`.
    Statements,
    /// `parse_into` one type.
    One(Kind),
    /// `parse_into` a collection of types; `true` for a tuple, as the error message writes it.
    Any(&'a [Kind], bool),
}

/// `Parser(schema=schema).parse(...)` or `.parse_into(...)`: the one way to parse with a schema.
// py: parser.py::Parser._parse
pub fn parse_typed(
    dialect: &Dialect,
    sql: &str,
    options: ParserOptions,
    target: Target<'_>,
    mut schema: Option<&mut MappingSchema>,
) -> Result<(Ast, Vec<Option<NodeId>>), SqlglotError> {
    let mut attempt = |kind: Option<Kind>| {
        let (mut ast, statements) = dialect.parse_with(kind, sql, options, schema.as_deref())?;
        if let Some(schema) = schema.as_deref_mut() {
            let max_nodes = options.max_nodes;
            let inferred = infer_types(&mut ast, &statements, dialect, schema, sql, max_nodes);
            // `parse_into` wraps the errors of inference too
            inferred.map_err(|error| match kind {
                Some(kind) => into_error(kind, sql, error),
                None => error,
            })?;
        }
        Ok((ast, statements))
    };
    match target {
        Target::Statements => attempt(None),
        Target::One(kind) => attempt(Some(kind)),
        Target::Any(kinds, tuple) => first_parsed(kinds, tuple, sql, |kind| attempt(Some(kind))),
    }
}

/// The last step of `Parser._parse` when the parser has a schema.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::schema::{Mapping, MappingSchema};
/// use ferrosql_core::parser::schema::infer_types;
///
/// let tables = Mapping::from_iter([("t", Mapping::from_iter([("n", "INT".into())]))]);
/// let dialect = Dialect::get_or_raise("")?;
/// let mut schema = MappingSchema::from_mapping(tables, dialect.clone(), true)?;
/// let sql = "SELECT n FROM t";
/// let (mut ast, root) = dialect.parse_one(sql, Default::default())?;
/// infer_types(&mut ast, &[Some(root)], &dialect, &mut schema, sql, -1)?;
/// assert!(ast.type_of(ast.expressions(root)[0].as_node().unwrap()).is_some());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: parser.py::Parser._parse
pub fn infer_types(
    ast: &mut Ast,
    statements: &[Option<NodeId>],
    dialect: &Dialect,
    schema: &mut MappingSchema,
    sql: &str,
    max_nodes: i64,
) -> Result<(), SqlglotError> {
    for &statement in statements.iter().flatten() {
        // Qualify runs on a copy, so the parsed SQL stays as written
        let copy = ast.copy(statement);
        let pairs: Vec<_> = ast
            .walk(statement, true)
            .zip(ast.walk(copy, true))
            .collect();
        let mut lists: HashMap<ListKey, Snapshot> = HashMap::new();
        let mut twins = Vec::with_capacity(pairs.len());
        for (node, twin) in pairs {
            let (parent, arg_key) = (ast[twin].parent, ast[twin].arg_key.clone());
            if let (true, Some(parent), Some(key)) = (ast.is(twin, Kind::Column), parent, &arg_key)
                && !lists.contains_key(&(parent, key.clone()))
                && let Some(siblings) = list(ast, parent, key)
            {
                let stars = siblings.iter().map(|&id| ast.is_star(id)).collect();
                lists.insert((parent, key.clone()), (siblings, stars));
            }
            twins.push(Twin {
                node,
                twin,
                this: ast.child(twin, "this"),
                parent,
                arg_key,
                index: ast[twin].index,
            });
        }

        let options = qualify::Options {
            columns: qualify_columns::Options {
                max_nodes: usize::try_from(max_nodes).ok(),
                ..Default::default()
            },
            identify: false,
            validate_qualify_columns: false,
            sql: Some(sql),
            ..Default::default()
        };
        let qualified = qualify(ast, copy, dialect, schema, options)?;
        annotate_types(ast, qualified, schema, true)?;
        carry_types(ast, qualified, &twins, &lists);
    }
    Ok(())
}

/// A node still in the qualified tree keeps its meaning, except a column whose `this` changed. A
/// replaced column is represented by what took its place. Anything else is left untyped.
// py: parser.py::Parser._parse
fn carry_types(
    ast: &mut Ast,
    qualified: NodeId,
    twins: &[Twin],
    lists: &HashMap<ListKey, Snapshot>,
) {
    let in_tree: HashSet<NodeId> = ast.walk(qualified, true).collect();
    let mut mappings: HashMap<ListKey, HashMap<usize, NodeId>> = HashMap::new();
    for found in twins {
        let is_column = ast.is(found.twin, Kind::Column);
        let mut typed = None;
        if in_tree.contains(&found.twin)
            && (!is_column || ast.child(found.twin, "this") == found.this)
        {
            typed = Some(found.twin);
        } else if ast.is(found.node, Kind::Column)
            && !ast.is_star(found.node)
            && let (Some(parent), Some(key)) = (found.parent, &found.arg_key)
            && in_tree.contains(&parent)
        {
            if let Some(current) = ast.child(parent, key) {
                typed = Some(current);
            } else if let (Some(current), Some((siblings, stars)), Some(index)) = (
                list(ast, parent, key),
                lists.get(&(parent, key.clone())),
                found.index,
            ) {
                typed = mappings
                    .entry((parent, key.clone()))
                    .or_insert_with(|| list_replacements(siblings, stars, &current))
                    .get(&index)
                    .copied();
            }
            // A literal can be a generated ordinal, e.g. in GROUP BY, not the value
            typed = typed.filter(|&id| !ast.is(id, Kind::Literal));
        }
        if let Some(dtype) = typed.and_then(|typed| ast[typed].dtype) {
            ast[found.node].dtype = Some(ast.copy(dtype));
        }
    }
}

/// The nodes of a list arg.
fn list(ast: &Ast, id: NodeId, key: &str) -> Option<Vec<NodeId>> {
    match ast.get(id, key) {
        Value::List(items) => Some(items.iter().filter_map(Value::as_node).collect()),
        _ => None,
    }
}

/// Maps positions in a list arg to the nodes that took their place in qualification.
// py: parser.py::_list_replacements
fn list_replacements(
    siblings: &[NodeId],
    stars: &[bool],
    current: &[NodeId],
) -> HashMap<usize, NodeId> {
    // Siblings still in the list anchor the alignment. Between two anchors, only stars change the
    // number of nodes, so positions are matched from a side without one.
    let positions: HashMap<NodeId, usize> = current.iter().copied().zip(0..).collect();
    let anchors = siblings
        .iter()
        .enumerate()
        .filter_map(|(i, id)| positions.get(id).map(|&at| (i as isize, at as isize)))
        .chain([(siblings.len() as isize, current.len() as isize)]);
    let mut replacements = HashMap::new();
    let (mut lo, mut lo_current) = (-1, -1);
    for (hi, hi_current) in anchors {
        let gap = lo + 1..hi;
        let is_star = |i: isize| stars[i as usize];
        let first = gap.clone().find(|&i| is_star(i));
        let last = gap.clone().rev().find(|&i| is_star(i));
        for i in gap {
            let j = match (first, last) {
                (Some(first), _) if i < first => Some(lo_current + i - lo),
                (_, Some(last)) if i > last => Some(hi_current - (hi - i)),
                (None, None) if hi - lo == hi_current - lo_current => Some(lo_current + i - lo),
                _ => None,
            };
            if let Some(j) = j.filter(|&j| lo_current < j && j < hi_current) {
                replacements.insert(i as usize, current[j as usize]);
            }
        }
        (lo, lo_current) = (hi, hi_current);
    }
    replacements
}
