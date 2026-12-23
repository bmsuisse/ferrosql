//! Traversal, from `sqlglot/expressions/core.py`.

use std::collections::VecDeque;
use std::slice;

use super::{Ast, Kind, NodeId, Value};

/// Resumable traversal with the laziness of sqlglot's generators: a node's children are read only
/// when the next node is requested, so the tree may be edited between calls to [`Walk::next`].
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
            if self.bfs {
                self.pending.extend(ast.iter_expressions(last));
            } else {
                self.pending.extend(ast.iter_expressions(last).rev());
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

impl Ast {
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
