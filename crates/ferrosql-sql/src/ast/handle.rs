//! Node references that survive moves between arenas.
//! A [`Handle`] owns the tree it points into; merges and collects renumber nodes, so a [`NodeId`] must not outlive the [`Handle::with`] call that supplied it.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError, Weak};

use super::{Ast, Node, NodeId};
use crate::trie::FastMap;

/// Below this many nodes an arena is not worth collecting.
const MIN_LIMIT: usize = 1024;

thread_local! {
    static HELD: RefCell<Vec<*const Mutex<Tree>>> = const { RefCell::new(Vec::new()) };
}

/// Forgets the last of [`HELD`], also if a panic unwinds.
struct Held;

impl Drop for Held {
    fn drop(&mut self) {
        HELD.with_borrow_mut(Vec::pop);
    }
}

/// A shared reference to one node; handles are equal when they name the same node.
#[derive(Clone, Debug)]
pub struct Handle(Arc<Mutex<Place>>);

/// Where a node lives now; changes only while `tree` is locked.
#[derive(Debug)]
struct Place {
    tree: Arc<Mutex<Tree>>,
    id: NodeId,
}

/// Lock order: trees by address, then places, one at a time.
#[derive(Debug, Default)]
struct Tree {
    ast: Ast,
    /// The one handle of each node that has any; these are the roots of a collection.
    handles: FastMap<NodeId, Weak<Mutex<Place>>>,
    /// Collect once the arena has more nodes than this.
    limit: usize,
}

/// Exclusive access to an arena that handles point into.
#[derive(Debug)]
pub struct Session<'a> {
    pub ast: &'a mut Ast,
    handles: &'a mut FastMap<NodeId, Weak<Mutex<Place>>>,
    tree: &'a Arc<Mutex<Tree>>,
}

impl Session<'_> {
    pub fn live_handle(&self, id: NodeId) -> Option<Handle> {
        self.handles.get(&id).and_then(Weak::upgrade).map(Handle)
    }

    /// The current id of a node of this arena, without passing it to [`Handle::with`].
    ///
    /// ```
    /// use ferrosql_core::ast::{Ast, Handle, Kind};
    ///
    /// let mut ast = Ast::new();
    /// let id = ast.create(Kind::Var, []);
    /// let node = Handle::new(ast, id);
    /// node.with(&[], |tree, id, _| assert_eq!(tree.id_of(&node), id));
    /// ```
    pub fn id_of(&self, handle: &Handle) -> NodeId {
        handle.id()
    }

    /// Returns the existing handle while any clone of it is alive.
    pub fn handle(&mut self, id: NodeId) -> Handle {
        if let Some(found) = self.live_handle(id) {
            return found;
        }
        let tree = Arc::clone(self.tree);
        let place = Arc::new(Mutex::new(Place { tree, id }));
        self.handles.insert(id, Arc::downgrade(&place));
        Handle(place)
    }
}

impl Handle {
    pub fn new(ast: Ast, id: NodeId) -> Self {
        let mut handles = FastMap::with_capacity_and_hasher(1, Default::default());
        let mut tree = Tree {
            ast,
            handles: FastMap::default(),
            limit: 0,
        };
        tree.set_limit();
        let tree = Arc::new(Mutex::new(tree));
        let place = Arc::new(Mutex::new(Place {
            tree: Arc::clone(&tree),
            id,
        }));
        handles.insert(id, Arc::downgrade(&place));
        lock(&tree).handles = handles;
        Handle(place)
    }

    /// Runs `fun` with the arena of this node and `others`, merging arenas as needed.
    pub fn with<R>(
        &self,
        others: &[Handle],
        fun: impl FnOnce(&mut Session, NodeId, &[NodeId]) -> R,
    ) -> R {
        // Arenas never split, so what is merged here stays together
        self.assert_free();
        for other in others {
            other.assert_free();
            self.merge(other);
        }
        loop {
            let tree = self.tree();
            let mut guard = lock(&tree);
            if !self.is_in(&tree) {
                continue;
            }
            let ids: Vec<_> = others.iter().map(Self::id).collect();
            let Tree { ast, handles, .. } = &mut *guard;
            HELD.with_borrow_mut(|held| held.push(Arc::as_ptr(&tree)));
            let held = Held;
            let tree = &tree;
            let result = fun(&mut Session { ast, handles, tree }, self.id(), &ids);
            drop(held);
            if guard.ast.nodes.len() > guard.limit {
                guard.collect();
            }
            return result;
        }
    }

    /// Runs `fun` without blocking when the arena is uncontended and has at most `max_nodes`.
    /// Callers holding a Python GIL can use this to avoid a detach/reattach round-trip on small
    /// trees while falling back to a detached [`Handle::with`] when locked or large.
    pub fn try_with_small<R>(
        &self,
        max_nodes: usize,
        fun: impl FnOnce(&mut Session, NodeId) -> R,
    ) -> Option<R> {
        let tree = {
            let place = lock(&self.0);
            let ptr = Arc::as_ptr(&place.tree);
            assert!(
                !HELD.with_borrow(|held| held.contains(&ptr)),
                "Handle::with re-entered for a locked tree"
            );
            Arc::clone(&place.tree)
        };
        let mut guard = tree.try_lock().ok()?;
        if guard.ast.nodes.len() > max_nodes {
            return None;
        }
        let id = {
            let place = lock(&self.0);
            if !Arc::ptr_eq(&place.tree, &tree) {
                return None;
            }
            place.id
        };
        let Tree { ast, handles, .. } = &mut *guard;
        HELD.with_borrow_mut(|held| held.push(Arc::as_ptr(&tree)));
        let held = Held;
        let tree = &tree;
        let result = fun(&mut Session { ast, handles, tree }, id);
        drop(held);
        if guard.ast.nodes.len() > guard.limit {
            guard.collect();
        }
        Some(result)
    }

    /// Frees nodes no handle reaches; the arena does this by itself as it grows.
    pub fn collect(&self) {
        self.assert_free();
        loop {
            let tree = self.tree();
            let mut guard = lock(&tree);
            if self.is_in(&tree) {
                return guard.collect();
            }
        }
    }

    /// Whether a `with` further up this thread holds the arena locked, when code reenters it.
    pub fn is_held(&self) -> bool {
        let tree = Arc::as_ptr(&self.tree());
        HELD.with_borrow(|held| held.contains(&tree))
    }

    /// Whether the arena is locked right now, so `with` would wait.
    pub fn is_busy(&self) -> bool {
        matches!(self.tree().try_lock(), Err(TryLockError::WouldBlock))
    }

    fn assert_free(&self) {
        assert!(!self.is_held(), "Handle::with re-entered for a locked tree");
    }

    fn id(&self) -> NodeId {
        lock(&self.0).id
    }

    fn tree(&self) -> Arc<Mutex<Tree>> {
        Arc::clone(&lock(&self.0).tree)
    }

    /// Another thread may have merged `tree` away before it was locked.
    fn is_in(&self, tree: &Arc<Mutex<Tree>>) -> bool {
        Arc::ptr_eq(&lock(&self.0).tree, tree)
    }

    /// Moves the smaller of the two arenas into the larger one.
    fn merge(&self, other: &Self) {
        loop {
            let (a, b) = (self.tree(), other.tree());
            if Arc::ptr_eq(&a, &b) {
                return;
            }
            let is_ordered = Arc::as_ptr(&a) < Arc::as_ptr(&b);
            let (first, second) = if is_ordered { (&a, &b) } else { (&b, &a) };
            let (mut to, mut from) = ((first, lock(first)), (second, lock(second)));
            if !self.is_in(&a) || !other.is_in(&b) {
                continue;
            }
            if to.1.ast.nodes.len() < from.1.ast.nodes.len() {
                mem::swap(&mut to, &mut from);
            }
            let Tree { ast, handles, .. } = mem::take(&mut *from.1);
            let moved = to.1.ast.absorb(ast);
            for (id, place) in handles {
                if let Some(live) = place.upgrade() {
                    let (tree, id) = (Arc::clone(to.0), moved(id));
                    *lock(&live) = Place { tree, id };
                    to.1.handles.insert(id, place);
                }
            }
            return;
        }
    }
}

impl PartialEq for Handle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Handle {}

impl Hash for Handle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}

impl Tree {
    /// Collecting each time an arena doubles keeps the cost per added node constant.
    fn set_limit(&mut self) {
        self.limit = MIN_LIMIT.max(2 * self.ast.nodes.len());
    }

    fn collect(&mut self) {
        self.handles.retain(|_, place| place.strong_count() > 0);
        let moved = self.ast.retain_reachable(self.handles.keys().copied());
        let handles = mem::take(&mut self.handles).into_iter();
        self.handles = handles
            .filter_map(|(id, place)| {
                let id = moved[id.idx()]?;
                lock(&*place.upgrade()?).id = id;
                Some((id, place))
            })
            .collect();
        self.set_limit();
    }
}

impl Ast {
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Frees the nodes `root` no longer reaches and returns its new id; other ids are invalid afterwards.
    pub fn compact(&mut self, root: NodeId) -> NodeId {
        let moved = self.retain_reachable([root].into_iter());
        moved[root.idx()].unwrap_or(root)
    }

    /// Moves every node of `other` in; returns the map from its old ids to the new.
    pub fn absorb(&mut self, mut other: Ast) -> impl Fn(NodeId) -> NodeId + use<> {
        let offset = self.nodes.len();
        let moved = move |id: NodeId| NodeId::from_idx(id.idx() + offset);
        for node in &mut other.nodes {
            node.each_node_mut(&mut |id| *id = moved(*id));
        }
        self.rare_kinds |= other.rare_kinds_now();
        self.nodes.append(&mut other.nodes);
        // Past what either arena had, so that no earlier `revision` comes back
        self.revision += other.revision + 1;
        moved
    }

    /// Frees the nodes unreachable from `roots`, keeping args, type, meta and parent alive.
    fn retain_reachable(&mut self, roots: impl Iterator<Item = NodeId>) -> Vec<Option<NodeId>> {
        let mut is_live = vec![false; self.nodes.len()];
        let mut stack: Vec<_> = roots.collect();
        while let Some(id) = stack.pop() {
            if !mem::replace(&mut is_live[id.idx()], true) {
                self[id].each_node_mut(&mut |id| stack.push(*id));
            }
        }
        let mut ids = (0..).map(NodeId::from_idx);
        let moved: Vec<_> = is_live
            .iter()
            .map(|is_live| is_live.then(|| ids.next()).flatten())
            .collect();
        let mut is_live = is_live.into_iter();
        self.nodes.retain(|_| is_live.next().unwrap_or(false));
        self.nodes.shrink_to_fit();
        for node in &mut self.nodes {
            node.each_node_mut(&mut |id| *id = moved[id.idx()].unwrap_or(*id));
        }
        moved
    }
}

impl Node {
    fn each_node_mut(&mut self, fun: &mut impl FnMut(&mut NodeId)) {
        self.parent.iter_mut().for_each(&mut *fun);
        self.dtype.iter_mut().for_each(&mut *fun);
        let args = self.args.0.iter_mut().map(|(_, value)| value);
        let meta = self.meta.0.iter_mut().map(|(_, value)| value);
        args.chain(meta).for_each(|value| value.each_node_mut(fun));
    }
}

/// A panic inside [`Handle::with`] may leave its tree half edited, never this module's own state.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::super::{Kind, Value};
    use super::*;

    /// Test-only mirror of the bindings' expression class, where `==` is identity.
    #[derive(Clone, Debug, PartialEq)]
    struct Py(Handle);

    impl Py {
        fn new(kind: Kind, this: impl Into<Value>) -> Self {
            let mut ast = Ast::new();
            let id = ast.create(kind, [("this", this.into())]);
            Self(Handle::new(ast, id))
        }

        fn paren(name: &str) -> Self {
            let paren = Self::new(Kind::Paren, Value::None);
            paren.set("this", &Self::new(Kind::Var, name));
            paren
        }

        fn get(&self, key: &str) -> Option<Self> {
            self.0.with(&[], |tree, id, _| {
                let child = tree.ast.child(id, key)?;
                Some(Self(tree.handle(child)))
            })
        }

        fn this(&self) -> Self {
            self.get("this").unwrap()
        }

        fn parent(&self) -> Option<Self> {
            self.0.with(&[], |tree, id, _| {
                let parent = tree.ast[id].parent?;
                Some(Self(tree.handle(parent)))
            })
        }

        fn set(&self, key: &'static str, value: &Self) {
            let others = [value.0.clone()];
            self.0
                .with(&others, |tree, id, others| tree.ast.set(id, key, others[0]));
        }

        fn replace(&self, value: &Self) {
            let others = [value.0.clone()];
            self.0
                .with(&others, |tree, id, others| tree.ast.replace(id, others[0]));
        }

        fn name(&self) -> String {
            self.0.with(&[], |tree, id, _| tree.ast.name(id).to_owned())
        }

        fn children_reversed(&self) -> Vec<Self> {
            self.0.with(&[], |tree, id, _| {
                let children: Vec<_> = tree.ast.iter_expressions(id).rev().collect();
                children
                    .into_iter()
                    .map(|id| Self(tree.handle(id)))
                    .collect()
            })
        }

        /// `==` must not merge the trees it compares.
        fn equals(&self, other: &Self) -> bool {
            let key = |node: &Self| {
                node.0
                    .with(&[], |tree, id, _| (tree.ast[id].kind, tree.ast.hash(id)))
            };
            key(self) == key(other)
        }

        fn arena_len(&self) -> usize {
            lock(&self.0.tree()).ast.nodes.len()
        }
    }

    #[test]
    fn nodes_move_between_trees_like_python_objects() {
        let (a, b) = (Py::paren("a"), Py::paren("b"));
        let (x, y) = (a.this(), b.this());
        assert_eq!(a.this(), x);
        assert!(!a.equals(&b) && !b.0.is_in(&a.0.tree()));

        b.set("this", &x);
        assert_eq!((b.this(), a.this()), (x.clone(), x.clone()));
        assert_eq!((x.parent(), y.parent()), (Some(b.clone()), Some(b.clone())));
        assert_eq!(y.name(), "b");

        // An edit through one reference shows through all of them
        x.0.with(&[], |tree, id, _| tree.ast.set(id, "this", "z"));
        assert_eq!((a.this().name(), b.this().name()), ("z".into(), "z".into()));
        assert!(!a.equals(&b) && a.equals(&Py::paren("a")));

        let c = Py::paren("c");
        let z = c.this();
        z.replace(&x);
        assert_eq!((c.this(), b.this()), (x.clone(), x.clone()));
        assert_eq!((x.parent(), z.parent()), (Some(c.clone()), None));

        let w = Py::new(Kind::Paren, Value::None);
        w.set("this", &c);
        assert_eq!(x.parent().and_then(|c| c.parent()), Some(w));
    }

    /// A suspended traversal must hold handles, not ids.
    #[test]
    fn walk_survives_a_graft() {
        let root = Py::new(Kind::And, Value::None);
        root.set("this", &Py::paren("p"));
        root.set("expression", &Py::paren("q"));
        // Large enough that `root`'s arena is the one that moves
        let new = Py::paren("new");
        new.0.with(&[], |tree, _, _| {
            for _ in 0..50 {
                make!(tree.ast, Kind::Var);
            }
        });

        let (mut stack, mut seen) = (vec![root.clone()], Vec::new());
        while let Some(node) = stack.pop() {
            seen.push(node.name());
            if node == root.this() {
                node.set("this", &new);
            }
            stack.extend(node.children_reversed());
        }
        assert_eq!(seen, ["", "p", "new", "new", "q", "q"]);
        assert!(root.arena_len() > 50);
    }

    #[test]
    fn a_reference_keeps_what_python_keeps() {
        let root = Py::paren("a");
        let leaf = root.this();
        let dtype = Py::new(Kind::DataType, Value::None);
        let others = [dtype.0, Py::new(Kind::Var, "m").0];
        leaf.0.with(&others, |tree, id, others| {
            tree.ast[id].dtype = Some(others[0]);
            tree.ast[id].meta.insert("m".into(), vec![others[1]]);
        });
        drop((root, others));

        // The parent, type and meta nodes are reachable from the leaf
        leaf.0.collect();
        assert_eq!(leaf.arena_len(), 4);
        assert_eq!(leaf.parent().unwrap().this(), leaf);
        leaf.0.with(&[], |tree, id, _| {
            let Value::List(items) = tree.ast[id].meta.get("m").clone() else {
                panic!("meta lost");
            };
            assert_eq!(tree.ast.name(items[0].as_node().unwrap()), "m");
            let dtype = tree.ast[id].dtype.unwrap();
            assert_eq!(tree.ast[dtype].kind, Kind::DataType);
            tree.ast.pop(id);
        });
        leaf.0.collect();
        assert_eq!((leaf.arena_len(), leaf.parent()), (3, None));
        assert_eq!(leaf.name(), "a");
    }

    /// Replaced nodes do not pile up in a tree that is edited forever.
    #[test]
    fn garbage_is_bounded() {
        let root = Py::paren("a");
        let first = root.this();
        for i in 0..20_000 {
            root.set("this", &Py::paren(&i.to_string()));
            assert!(root.arena_len() <= MIN_LIMIT);
        }
        assert_eq!(root.this().this().name(), "19999");
        assert_eq!(first.name(), "a");
        root.0.collect();
        // root, the last Paren and Var, and `first`, which still names its old parent
        assert_eq!(root.arena_len(), 4);
    }

    /// Threads graft the same nodes in opposite directions: no deadlock, no lost node.
    #[test]
    fn concurrent_grafts() {
        for _ in 0..200 {
            let nodes: Vec<_> = (0..8).map(|i| Py::paren(&i.to_string())).collect();
            std::thread::scope(|scope| {
                for thread in 0..4 {
                    let nodes = &nodes;
                    scope.spawn(move || {
                        for i in 0..8 {
                            let (a, b) = (&nodes[(i + thread) % 8], &nodes[(thread + 8 - i) % 8]);
                            a.0.with(std::slice::from_ref(&b.0), |tree, a, b| {
                                assert_eq!(tree.ast[a].kind, Kind::Paren);
                                assert_eq!(tree.ast[b[0]].kind, Kind::Paren);
                            });
                        }
                    });
                }
            });
            for (i, node) in nodes.iter().enumerate() {
                assert_eq!(node.this().name(), i.to_string());
                assert_eq!(node.this().parent().as_ref(), Some(node));
            }
        }
    }
}
