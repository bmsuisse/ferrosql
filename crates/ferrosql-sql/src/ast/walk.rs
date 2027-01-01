//! Traversal of expression trees.

use std::collections::VecDeque;
use std::error::Error;
use std::fmt;
use std::slice;

use super::{Ast, Key, Kind, NodeId, Value};
use crate::trie::FastSet;

/// Resumable traversal: a node's children are read only when the next node is asked for, so the tree may be edited between calls.
#[derive(Clone, Debug)]
pub struct Walk {
    pending: VecDeque<NodeId>,
    last: Option<NodeId>,
    bfs: bool,
}

impl Walk {
    pub fn new(root: NodeId, bfs: bool) -> Self {
        Self {
            pending: VecDeque::from([root]),
            last: None,
            bfs,
        }
    }

    pub fn next(&mut self, ast: &Ast) -> Option<NodeId> {
        if let Some(last) = self.last.take() {
            // `for_each`, not `extend`: a `flat_map` is far cheaper driven from inside
            let push = |child| self.pending.push_back(child);
            if self.bfs {
                ast.iter_expressions(last).for_each(push);
            } else {
                ast.iter_expressions(last).rev().for_each(push);
            }
        }
        self.last = if self.bfs {
            self.pending.pop_front()
        } else {
            self.pending.pop_back()
        };
        self.last
    }

    /// Do not descend into the node returned last (`prune` returning true).
    pub fn prune(&mut self) {
        self.last = None;
    }
}

/// Holds positions rather than borrows, so the tree may be edited between steps.
#[derive(Clone, Debug, Default)]
pub struct ChildCursor {
    reverse: bool,
    args_done: usize,
    /// How many args there were at the start.
    len: Option<usize>,
    /// The list being read and the next index in it.
    list: Option<(Key, usize)>,
}

impl ChildCursor {
    pub fn new(reverse: bool) -> Self {
        Self {
            reverse,
            ..Self::default()
        }
    }
}

/// An arg was added or removed during the loop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ArgsChanged;

impl fmt::Display for ArgsChanged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("dictionary changed size during iteration")
    }
}

impl Error for ArgsChanged {}

impl Ast {
    /// The next child for a loop that edits the tree as it goes; removing a child from a list skips the one after.
    ///
    /// ```
    /// use ferrosql_core::ast::{Ast, ChildCursor, Kind};
    ///
    /// let mut ast = Ast::new();
    /// let items = ["a", "b", "c"].map(|name| ast.create(Kind::Var, [("this", name.into())]));
    /// let tuple = ast.create(Kind::Tuple, [("expressions", items.to_vec().into())]);
    /// let mut cursor = ChildCursor::new(false);
    /// let mut seen = Vec::new();
    /// while let Some(child) = ast.next_expression(tuple, &mut cursor)? {
    ///     seen.push(ast.name(child).to_owned());
    ///     if seen.len() == 2 {
    ///         ast.pop(child);
    ///     }
    /// }
    /// assert_eq!(seen, ["a", "b"]);
    /// # Ok::<(), ferrosql_core::ast::ArgsChanged>(())
    /// ```
    // py: expressions/core.py::Expression.iter_expressions
    pub fn next_expression(
        &self,
        id: NodeId,
        cursor: &mut ChildCursor,
    ) -> Result<Option<NodeId>, ArgsChanged> {
        let args = &self[id].args;
        loop {
            if let Some((key, at)) = cursor.list.take() {
                let items = self.get(id, &key).items();
                let Some(item) = items.get(at) else {
                    continue;
                };
                let next = match cursor.reverse {
                    true => at.checked_sub(1),
                    false => Some(at + 1),
                };
                cursor.list = next.map(|next| (key, next));
                match item.as_node() {
                    Some(child) => return Ok(Some(child)),
                    None => continue,
                }
            }
            let len = args.entries().len();
            if *cursor.len.get_or_insert(len) != len {
                return Err(ArgsChanged);
            }
            let at = match cursor.reverse {
                true => len.checked_sub(cursor.args_done + 1),
                false => Some(cursor.args_done),
            };
            let Some((key, value)) = at.and_then(|at| args.entries().get(at)) else {
                return Ok(None);
            };
            cursor.args_done += 1;
            match value {
                Value::List(items) => {
                    let start = match cursor.reverse {
                        true => items.len().checked_sub(1),
                        false => Some(0),
                    };
                    cursor.list = start.map(|start| (key.clone(), start));
                }
                value => {
                    if let Some(child) = value.as_node() {
                        return Ok(Some(child));
                    }
                }
            }
        }
    }

    // py: expressions/core.py::Expression.iter_expressions (use `.rev()` for `reverse=True`)
    pub fn iter_expressions(&self, id: NodeId) -> impl DoubleEndedIterator<Item = NodeId> + '_ {
        self[id].args.iter().flat_map(|(_, value)| {
            let items = match value {
                Value::List(items) => items.as_slice(),
                value => slice::from_ref(value),
            };
            items.iter().filter_map(Value::as_node)
        })
    }

    // py: expressions/core.py::Expression.walk
    pub fn walk(&self, id: NodeId, bfs: bool) -> impl Iterator<Item = NodeId> + '_ {
        self.walk_pruned(id, bfs, |_| false)
    }

    /// `walk(bfs=bfs, prune=prune)`: pruned nodes are yielded, their children are not.
    pub fn walk_pruned<'a>(
        &'a self,
        id: NodeId,
        bfs: bool,
        mut prune: impl FnMut(NodeId) -> bool + 'a,
    ) -> impl Iterator<Item = NodeId> + 'a {
        let mut walk = Walk::new(id, bfs);
        std::iter::from_fn(move || {
            if walk.last.is_some_and(&mut prune) {
                walk.prune();
            }
            walk.next(self)
        })
    }

    // py: expressions/core.py::Expression.bfs
    pub fn bfs(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.walk(id, true)
    }

    // py: expressions/core.py::Expression.dfs
    pub fn dfs(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.walk(id, false)
    }

    // py: expressions/core.py::Expression.find
    pub fn find(&self, id: NodeId, kinds: &[Kind], bfs: bool) -> Option<NodeId> {
        self.walk(id, bfs).find(|node| self.is_any(*node, kinds))
    }

    // py: expressions/core.py::Expression.find_all
    pub fn find_all<'a>(
        &'a self,
        id: NodeId,
        kinds: &'a [Kind],
        bfs: bool,
    ) -> impl Iterator<Item = NodeId> + 'a {
        self.walk(id, bfs).filter(|node| self.is_any(*node, kinds))
    }

    /// Whether putting `value` under `parent` would make a node its own descendant.
    pub fn closes_cycle(&self, parent: NodeId, value: &Value) -> bool {
        let mut line = std::iter::once(parent).chain(self.ancestors(parent));
        self.is_above(parent, value)
            || (line.any(|id| self[id].in_tuple) && self.reaches(value, parent))
    }

    fn is_above(&self, parent: NodeId, value: &Value) -> bool {
        match value {
            Value::Node(id) => *id == parent || self.ancestors(parent).any(|above| above == *id),
            Value::List(values) | Value::Tuple(values) => {
                values.iter().any(|v| self.is_above(parent, v))
            }
            _ => false,
        }
    }

    /// Whether `node` or an ancestor of it is somewhere in `value`. A tuple gives its nodes no
    /// parent, so for those only this search down finds them.
    fn reaches(&self, value: &Value, node: NodeId) -> bool {
        let line: FastSet<_> = std::iter::once(node).chain(self.ancestors(node)).collect();
        let mut seen = FastSet::default();
        let mut stack = vec![value];
        while let Some(value) = stack.pop() {
            match value {
                Value::Node(id) if line.contains(id) => return true,
                Value::Node(id) if seen.insert(*id) => {
                    stack.extend(self[*id].args.iter().map(|(_, value)| value));
                }
                Value::List(values) | Value::Tuple(values) => stack.extend(values),
                _ => {}
            }
        }
        false
    }

    /// Notes the nodes which tuples in `value` hold, so that [`Ast::closes_cycle`] looks for
    /// them. Call it on a value which has tuples before the next edit.
    ///
    /// ```
    /// use ferrosql_core::ast::{Ast, Kind, Value};
    ///
    /// let mut ast = Ast::new();
    /// let (not, tuple) = (ast.push(Kind::Not), ast.push(Kind::Tuple));
    /// let held = Value::Tuple(vec![Value::Node(not)]);
    /// ast.mark_tupled(&held);
    /// ast.set(tuple, "expressions", held);
    /// assert!(ast.closes_cycle(not, &Value::Node(tuple)));
    /// ```
    pub fn mark_tupled(&mut self, value: &Value) {
        self.mark_held(value, false);
    }

    fn mark_held(&mut self, value: &Value, held: bool) {
        ferrosql_base::helper::maybe_grow(|| match value {
            Value::Node(id) if held => self[*id].in_tuple = true,
            Value::List(values) => values.iter().for_each(|v| self.mark_held(v, held)),
            Value::Tuple(values) => values.iter().for_each(|v| self.mark_held(v, true)),
            _ => {}
        })
    }

    /// The node's ancestors, nearest first.
    pub fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self[id].parent, |node| self[*node].parent)
    }

    // py: expressions/core.py::Expression.find_ancestor
    pub fn find_ancestor(&self, id: NodeId, kinds: &[Kind]) -> Option<NodeId> {
        self.ancestors(id).find(|node| self.is_any(*node, kinds))
    }

    // py: expressions/core.py::Expression.parent_select
    pub fn parent_select(&self, id: NodeId) -> Option<NodeId> {
        self.find_ancestor(id, &[Kind::Select])
    }

    // py: expressions/core.py::Expression.same_parent
    pub fn same_parent(&self, id: NodeId) -> bool {
        self[id]
            .parent
            .is_some_and(|parent| self[parent].kind == self[id].kind)
    }

    // py: expressions/core.py::Expression.root
    pub fn root(&self, id: NodeId) -> NodeId {
        self.ancestors(id).last().unwrap_or(id)
    }

    // py: expressions/core.py::Expression.depth
    pub fn depth(&self, id: NodeId) -> usize {
        self.ancestors(id).count()
    }

    // py: expressions/core.py::Expression.flatten
    pub fn flatten(&self, id: NodeId, unnest: bool) -> impl Iterator<Item = NodeId> + '_ {
        let kind = self[id].kind;
        self.walk_pruned(id, false, move |node| {
            self[node].parent.is_some() && self[node].kind != kind
        })
        .filter(move |node| self[*node].kind != kind)
        .map(move |node| {
            if unnest && !self[node].kind.info().is_subquery {
                self.unnest(node)
            } else {
                node
            }
        })
    }
}
