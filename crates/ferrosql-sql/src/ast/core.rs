//! Expression operations on the node arena.

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hasher};

use super::{
    Args, Ast, CachedHash, DType, Key, Kind, Meta, Node, NodeId, Signature, Slot,
    UNABBREVIATED_UNIT_NAME, UnexpectedKeyword, Value, Walk, is_space,
};

const SQLGLOT_META: &str = "sqlglot.meta";
const POSITION_META_KEYS: [&str; 4] = ["line", "col", "start", "end"];

/// Iteration order of CPython's set under PYTHONHASHSEED=0, so error messages match sqlglot.
fn set_order<'a>(keys: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let keys: Vec<&str> = keys.collect();
    // CPython resizes a set once it is three fifths full
    let mut table = vec![None; if keys.len() < 5 { 8 } else { 32 }];
    let mask = table.len() - 1;
    for key in keys {
        let mut hasher = DefaultHasher::new();
        hasher.write(key.as_bytes());
        let mut perturb = hasher.finish() as usize;
        let mut slot = perturb & mask;
        while table[slot].is_some() {
            perturb >>= 5;
            slot = (slot * 5 + 1 + perturb) & mask;
        }
        table[slot] = Some(key);
    }
    table.into_iter().flatten().collect()
}

impl Ast {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops the nodes made since the arena had `nodes`; nothing older may refer to them.
    pub(crate) fn truncate(&mut self, nodes: usize) {
        self.nodes.truncate(nodes);
    }

    pub(crate) fn reserve(&mut self, nodes: usize) {
        self.nodes.reserve(nodes);
    }

    /// A detached node with no args.
    // Inlined into every `make!` it adds 220 KB to the library.
    #[inline(never)]
    pub fn push(&mut self, kind: Kind) -> NodeId {
        let id = NodeId::from_idx(self.nodes.len());
        self.rare_kinds |= super::rare(kind);
        self.nodes.push(Node {
            kind,
            args: Args::default(),
            parent: None,
            arg_key: None,
            index: None,
            comments: Vec::new(),
            empty_comments: false,
            empty_meta: false,
            in_tuple: false,
            subclass: None,
            dtype: None,
            meta: Meta::default(),
            hash: CachedHash::default(),
        });
        id
    }

    /// Creates a node, normalising the units of `TimeUnit` and `DateTrunc`.
    pub fn create(
        &mut self,
        kind: Kind,
        args: impl IntoIterator<Item = (&'static str, Value)>,
    ) -> NodeId {
        let id = self.push(kind);
        self.init(id, args);
        id
    }

    /// Non-generic slice entry point used by `make!` so 1,200+ call sites share one copy.
    #[inline(never)]
    pub(crate) fn create_from_slice(
        &mut self,
        kind: Kind,
        args: &mut [(&'static str, Value)],
    ) -> NodeId {
        let id = self.push(kind);
        self.init_from_slice(id, args);
        id
    }

    #[inline(never)]
    fn init_from_slice(&mut self, id: NodeId, args: &mut [(&'static str, Value)]) {
        let kind = self[id].kind;
        let own = &mut self.node_mut(id).args;
        if own.0.capacity() == 0 {
            own.0 = Vec::with_capacity(args.len());
        } else {
            own.0.reserve_exact(args.len());
        }
        let mut has_child = false;
        for (key, value) in args.iter_mut() {
            let value = std::mem::take(value);
            has_child |= matches!(value, Value::Node(_) | Value::List(_));
            if own.0.is_empty() {
                own.0.push((Cow::Borrowed(*key), value));
            } else {
                own.insert(Cow::Borrowed(*key), value);
            }
        }
        self.finish_init(id, kind, has_child);
    }

    // py: expressions/core.py::Expression.__init__
    pub fn init<K: Into<Key>>(&mut self, id: NodeId, args: impl IntoIterator<Item = (K, Value)>) {
        let kind = self[id].kind;
        let args = args.into_iter();
        let own = &mut self.node_mut(id).args;
        if own.0.capacity() == 0 {
            own.0 = Vec::with_capacity(args.size_hint().0);
        } else {
            own.0.reserve_exact(args.size_hint().0);
        }
        let mut has_child = false;
        for (key, value) in args {
            has_child |= matches!(value, Value::Node(_) | Value::List(_));
            let key = key.into();
            if own.0.is_empty() {
                own.0.push((key, value));
            } else {
                own.insert(key, value);
            }
        }
        self.finish_init(id, kind, has_child);
    }

    fn finish_init(&mut self, id: NodeId, kind: Kind, has_child: bool) {
        if kind.is_subclass(Kind::DateTrunc) {
            self.init_date_trunc(id);
        }
        if !kind.info().is_primitive && has_child {
            let args = std::mem::take(&mut self.node_mut(id).args);
            for (key, value) in &args.0 {
                if matches!(value, Value::Node(_) | Value::List(_)) {
                    self.set_parent(id, key, value, None);
                }
            }
            self.node_mut(id).args = args;
        }
        if kind.is_subclass(Kind::TimeUnit) {
            self.init_time_unit(id);
        }
    }

    // py: expressions/core.py::TimeUnit.__init__
    fn init_time_unit(&mut self, id: NodeId) {
        let Some(unit) = self.child(id, "unit") else {
            return;
        };
        let kind = self[unit].kind;
        if matches!(kind, Kind::Column | Kind::Literal | Kind::Var) && !self.is_qualified(unit) {
            let name = self.name(unit);
            let name = unabbreviate(name).unwrap_or(name).to_uppercase();
            let var = make!(self, Kind::Var, this = name);
            self.node_mut(id).args.insert("unit".into(), var);
            self.set_parent(id, &"unit".into(), &var.into(), None);
        } else if kind == Kind::Week {
            let name = self.child(unit, "this").map_or("", |this| self.name(this));
            let name = name.to_uppercase();
            let var = make!(self, Kind::Var, this = name);
            self.set(unit, "this", var);
        }
    }

    // py: expressions/temporal.py::DateTrunc.__init__
    fn init_date_trunc(&mut self, id: NodeId) {
        let args = &self[id].args;
        let keep = args.contains_key("unabbreviate") && !args.get("unabbreviate").truthy();
        self.node_mut(id).args.remove("unabbreviate");
        let Some(unit) = self.child(id, "unit") else {
            return;
        };
        if self.is_any(unit, &[Kind::Column, Kind::Literal, Kind::Var]) && !self.is_qualified(unit)
        {
            let mut name = self.name(unit).to_uppercase();
            if !keep && let Some(full) = unabbreviate(&name) {
                name = full.to_owned();
            }
            let literal = make!(self, Kind::Literal, this = name, is_string = true);
            self.node_mut(id).args.insert("unit".into(), literal);
        }
    }

    /// A column with more than one part.
    fn is_qualified(&self, id: NodeId) -> bool {
        let is_part = |key: &&str| self.get(id, key).truthy();
        self.is(id, Kind::Column)
            && ["catalog", "db", "table", "this"]
                .iter()
                .filter(|key| is_part(key))
                .count()
                != 1
    }

    /// Builds a function from positional arguments.
    ///
    /// ```
    /// use ferrosql_core::ast::{Ast, Kind};
    ///
    /// let mut ast = Ast::new();
    /// let count = ast.from_arg_list(Kind::Abs, vec![1.into()]);
    /// assert_eq!(ast.repr(count), "Abs(this=1)");
    /// ```
    // py: expressions/core.py::Func.from_arg_list
    pub fn from_arg_list(&mut self, kind: Kind, args: Vec<Value>) -> NodeId {
        let args = kind.signature().split_arg_list(args);
        let args = args.into_iter().map(|(key, slot)| match slot {
            Slot::One(value) => (key, value),
            Slot::Rest(values) => (key, Value::List(values)),
        });
        self.create(kind, args)
    }

    pub fn is(&self, id: NodeId, kind: Kind) -> bool {
        self[id].kind.is_subclass(kind)
    }

    pub fn is_any(&self, id: NodeId, kinds: &[Kind]) -> bool {
        kinds.iter().any(|kind| self.is(id, *kind))
    }

    /// An absent arg reads as [`Value::None`].
    pub fn get(&self, id: NodeId, key: &str) -> &Value {
        self[id].args.get(key)
    }

    pub fn child(&self, id: NodeId, key: &str) -> Option<NodeId> {
        self.get(id, key).as_node()
    }

    // py: expressions/core.py::Expression.this
    pub fn this(&self, id: NodeId) -> &Value {
        self.get(id, "this")
    }

    // py: expressions/core.py::Expression.expression
    pub fn expression(&self, id: NodeId) -> &Value {
        self.get(id, "expression")
    }

    // py: expressions/core.py::Expression.expressions
    pub fn expressions(&self, id: NodeId) -> &[Value] {
        self.get(id, "expressions").items()
    }

    // py: expressions/core.py::Expression.text
    // Not `#[recursive]`: this runs often, and `name` only recurses for Star and Null, which answer at once.
    pub fn text(&self, id: NodeId, key: &str) -> &str {
        match self.get(id, key) {
            Value::Str(text) => text,
            Value::Node(field)
                if self.is_any(*field, &[Kind::Identifier, Kind::Literal, Kind::Var]) =>
            {
                self.this(*field).as_str().unwrap_or("")
            }
            Value::Node(field) if self.is_any(*field, &[Kind::Star, Kind::Null]) => {
                self.name(*field)
            }
            _ => "",
        }
    }

    /// Dispatches over every override of `name`.
    // py: expressions/core.py::Expression.name
    pub fn name(&self, mut id: NodeId) -> &str {
        loop {
            let this = self.this(id);
            let next = match self[id].kind.info().name_owner {
                Kind::Null => return "NULL",
                Kind::Star => return "*",
                Kind::Placeholder => {
                    let text = self.text(id, "this");
                    return if text.is_empty() { "?" } else { text };
                }
                Kind::Anonymous if this.as_str().is_some() => return this.as_str().unwrap_or(""),
                Kind::Table
                    if this.as_node().is_some_and(|this| {
                        self.is(this, Kind::Func) && !self.is(this, Kind::DynamicIdentifier)
                    }) =>
                {
                    return "";
                }
                Kind::Dot => self.expression(id),
                Kind::Expression | Kind::Expr => return self.text(id, "this"),
                _ => this,
            };
            match next.as_node() {
                Some(next) => id = next,
                None => return "",
            }
        }
    }

    // py: expressions/core.py::Expression.alias
    pub fn alias(&self, id: NodeId) -> &str {
        match self.child(id, "alias") {
            Some(alias) => self.name(alias),
            None => self.text(id, "alias"),
        }
    }

    // py: expressions/core.py::Expression.alias_column_names
    pub fn alias_column_names(&self, id: NodeId) -> Vec<&str> {
        let alias = self.child(id, "alias");
        let columns = alias.map_or(&[][..], |alias| self.get(alias, "columns").items());
        let columns = columns.iter().filter_map(Value::as_node);
        columns.map(|column| self.name(column)).collect()
    }

    // py: expressions/core.py::Expression.alias_or_name
    pub fn alias_or_name(&self, mut id: NodeId) -> &str {
        while matches!(
            self[id].kind.info().alias_or_name_owner,
            Kind::From | Kind::Join
        ) {
            match self.child(id, "this") {
                Some(this) => id = this,
                None => return "",
            }
        }
        match self.alias(id) {
            "" => self.name(id),
            alias => alias,
        }
    }

    /// Dispatches over every override of `output_name`.
    // py: expressions/core.py::Expression.output_name
    pub fn output_name(&self, mut id: NodeId) -> &str {
        loop {
            let expressions = self.expressions(id);
            let next = match self[id].kind.info().output_name_owner {
                Kind::Expression | Kind::Expr => return "",
                Kind::Alias | Kind::Subquery => return self.alias(id),
                Kind::Agg | Kind::Paren => {
                    return self.child(id, "this").map_or("", |this| self.name(this));
                }
                Kind::JSONPath => {
                    let last = expressions.last().and_then(Value::as_node);
                    return last.and_then(|last| self.this(last).as_str()).unwrap_or("");
                }
                Kind::Bracket if expressions.len() == 1 => &expressions[0],
                Kind::Bracket => return "",
                Kind::JSONExtract if !expressions.is_empty() => return "",
                Kind::JSONExtract | Kind::JSONExtractScalar => self.expression(id),
                Kind::FormatPhrase | Kind::TeradataConversion | Kind::TeradataTitle => {
                    self.this(id)
                }
                _ => return self.name(id),
            };
            match next.as_node() {
                Some(next) => id = next,
                None => return "",
            }
        }
    }

    // py: expressions/core.py::Expression.is_string
    pub fn is_string(&self, id: NodeId) -> bool {
        self.is(id, Kind::Literal) && self.get(id, "is_string").truthy()
    }

    /// The literal below any number of `Neg`s, if it is numeric.
    fn number_literal(&self, mut id: NodeId) -> Option<NodeId> {
        while self.is(id, Kind::Neg) {
            id = self.child(id, "this")?;
        }
        (self.is(id, Kind::Literal) && !self.is_string(id)).then_some(id)
    }

    // py: expressions/core.py::Expression.is_number
    pub fn is_number(&self, id: NodeId) -> bool {
        self.number_literal(id).is_some()
    }

    // py: expressions/core.py::Expression.is_int
    pub fn is_int(&self, id: NodeId) -> bool {
        let literal = self.number_literal(id);
        literal.is_some_and(|literal| match self.this(literal) {
            Value::Str(text) => is_int_literal(text),
            value => matches!(value, Value::Int(_) | Value::BigInt(_) | Value::Bool(_)),
        })
    }

    /// Dispatches over every override of `is_star`.
    // py: expressions/core.py::Expression.is_star
    pub fn is_star(&self, id: NodeId) -> bool {
        let mut stack = vec![id];
        while let Some(id) = stack.pop() {
            let this = self.child(id, "this");
            match self[id].kind.info().is_star_owner {
                Kind::Dot => stack.extend(self.child(id, "expression")),
                Kind::Select => {
                    stack.extend(self.expressions(id).iter().filter_map(Value::as_node));
                }
                Kind::SetOperation => {
                    stack.extend(this);
                    stack.extend(self.child(id, "expression"));
                }
                Kind::Subquery => stack.extend(this),
                _ => {
                    if self.is(id, Kind::Star)
                        || (self.is(id, Kind::Column)
                            && this.is_some_and(|this| self.is(this, Kind::Star)))
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    // py: expressions/core.py::Expression.type
    /// The type the node computes, which can differ from its raw `dtype` slot.
    pub fn type_of(&self, id: NodeId) -> Option<NodeId> {
        let info = self[id].kind.info();
        if info.is_data_type {
            return Some(id);
        }
        let to = || info.is_cast.then(|| self.child(id, "to")).flatten();
        self[id].dtype.or_else(to)
    }

    // py: expressions/datatypes.py::DataType.is_type
    /// Whether the node has one of the given data types.
    pub fn is_type(&self, id: NodeId, dtypes: &[DType]) -> bool {
        let mut data_type = id;
        while !self[data_type].kind.info().is_data_type {
            let next = match self[data_type].kind.info().is_cast {
                true => self.child(data_type, "to"),
                false => self[data_type].dtype,
            };
            match next {
                Some(next) => data_type = next,
                None => return false,
            }
        }
        let this = self.this(data_type).as_dtype();
        // USERDEFINED types compare structurally, against a DataType that has no other args
        let is_bare = || {
            let mut args = self[data_type].args.iter();
            self[data_type].kind == Kind::DataType
                && args.all(|(key, value)| {
                    key == "this"
                        || matches!(value, Value::None | Value::Bool(false))
                        || matches!(value, Value::List(items) if items.is_empty())
                })
        };
        dtypes
            .iter()
            .any(|dtype| this == Some(*dtype) && (*dtype != DType::USERDEFINED || is_bare()))
    }

    // py: expressions/core.py::Expression.is_leaf
    pub fn is_leaf(&self, id: NodeId) -> bool {
        !self[id]
            .args
            .iter()
            .any(|(_, value)| matches!(value, Value::Node(_) | Value::List(_)) && value.truthy())
    }

    // py: expressions/core.py::Expression.unnest
    // py: expressions/query.py::Subquery.unnest
    pub fn unnest(&self, mut id: NodeId) -> NodeId {
        let is_subquery = self.is(id, Kind::Subquery);
        while if is_subquery {
            self.is(id, Kind::Subquery)
        } else {
            self[id].kind == Kind::Paren
        } {
            match self.child(id, "this") {
                Some(this) => id = this,
                None => break,
            }
        }
        id
    }

    // py: expressions/core.py::Expression.unalias
    pub fn unalias(&self, id: NodeId) -> NodeId {
        let this = self.child(id, "this");
        this.filter(|_| self.is(id, Kind::Alias)).unwrap_or(id)
    }

    // py: expressions/core.py::Expression.unnest_operands
    pub fn unnest_operands(&self, id: NodeId) -> Vec<NodeId> {
        self.iter_expressions(id)
            .map(|arg| self.unnest(arg))
            .collect()
    }

    /// Deep copy into the same arena; the result is detached.
    // py: expressions/core.py::Expression.__deepcopy__
    pub fn copy(&mut self, id: NodeId) -> NodeId {
        if self.over_limit() {
            return self.push(self[id].kind);
        }
        let mut stack = Vec::new();
        let root = self.copy_later(id, &mut stack);

        while let Some((node, copy)) = stack.pop() {
            // Types share nodes, so a small one may be a large tree
            if self.over_limit() {
                break;
            }
            self.node_mut(copy).comments = self[node].comments.clone();
            self.node_mut(copy).empty_comments = self[node].empty_comments;
            self.node_mut(copy).empty_meta = self[node].empty_meta;
            self.node_mut(copy).dtype = self[node]
                .dtype
                .map(|dtype| self.copy_later(dtype, &mut stack));
            let mut meta = self[node].meta.clone();
            for (_, value) in &mut meta.0 {
                value.each_node_mut(&mut |id| *id = self.copy_later(*id, &mut stack));
            }
            self.node_mut(copy).meta = meta;
            // The args are built in place: what `set` and `append` per child would leave
            let mut args = self[node].args.clone();
            // Those would also drop the hash, unless there is nothing to set or append
            let mut changed = false;
            for (key, value) in &mut args.0 {
                match value {
                    Value::Node(child) => {
                        changed = true;
                        *child = self.copy_later(*child, &mut stack);
                        self.set_parent(copy, key, value, None);
                    }
                    Value::List(values) => {
                        changed |= !values.is_empty();
                        for value in values.iter_mut() {
                            match value {
                                Value::Node(child) => {
                                    *child = self.copy_later(*child, &mut stack);
                                }
                                value => self.set_parent(copy, key, value, None),
                            }
                        }
                        self.set_parent(copy, key, value, None);
                    }
                    _ => {}
                }
            }
            self.node_mut(copy).args = args;
            if !changed {
                self.node_mut(copy).hash = self[node].hash.clone();
            }
        }
        root
    }

    fn copy_later(&mut self, id: NodeId, stack: &mut Vec<(NodeId, NodeId)>) -> NodeId {
        let copy = self.push(self[id].kind);
        self.node_mut(copy).subclass = self[id].subclass;
        stack.push((id, copy));
        copy
    }

    // py: expressions/core.py::Expression.add_comments
    pub fn add_comments(&mut self, id: NodeId, comments: &[String], prepend: bool) {
        for comment in comments {
            let mut parts = comment.split(SQLGLOT_META).skip(1).peekable();
            if parts.peek().is_none() {
                continue;
            }
            for pair in parts.collect::<String>().split(',') {
                let mut pair = pair.split('=').map(|part| part.trim_matches(is_space));
                let key = pair.next().unwrap_or("").to_owned();
                let value = match pair.next() {
                    None => Value::Bool(true),
                    Some(value) => match value.to_lowercase().as_str() {
                        "true" | "1" => Value::Bool(true),
                        "false" | "0" => Value::Bool(false),
                        _ => value.into(),
                    },
                };
                self.node_mut(id).meta.insert(Cow::Owned(key), value);
            }
        }
        let position = if prepend { 0 } else { self[id].comments.len() };
        self[id]
            .comments
            .splice(position..position, comments.iter().cloned());
    }

    // py: expressions/core.py::Expression.pop_comments
    pub fn pop_comments(&mut self, id: NodeId) -> Vec<String> {
        std::mem::take(&mut self.node_mut(id).comments)
    }

    pub fn cached_hash(&self, id: NodeId) -> Option<u64> {
        self[id].hash.get()
    }

    /// Clears the cached hash of the node and of its hashed ancestors.
    fn invalidate_hash(&mut self, id: NodeId) {
        let mut node = Some(id);
        while let Some(id) = node.filter(|id| self[*id].hash.get().is_some()) {
            self[id].hash.take();
            node = self[id].parent;
        }
    }

    /// Appends to a list arg, replacing any arg that is not a list.
    // py: expressions/core.py::Expression.append
    pub fn append(&mut self, id: NodeId, key: impl Into<Key>, value: impl Into<Value>) {
        let key = key.into();
        let value = value.into();
        self.invalidate_hash(id);
        let len = match self.get(id, &key) {
            Value::List(values) => values.len(),
            _ => {
                self.node_mut(id)
                    .args
                    .insert(key.clone(), Value::List(Vec::new()));
                0
            }
        };
        self.set_parent(id, &key, &value, Some(len));
        if let Some(Value::List(values)) = self.node_mut(id).args.get_mut(&key) {
            values.push(value);
        }
    }

    // py: expressions/core.py::Expression.set
    /// [`Value::None`] removes the arg.
    pub fn set(&mut self, id: NodeId, key: impl Into<Key>, value: impl Into<Value>) {
        let key = key.into();
        let value = value.into();
        self.invalidate_hash(id);
        if value.is_none() {
            self.node_mut(id).args.remove(&key);
            return;
        }
        self.set_parent(id, &key, &value, None);
        self.node_mut(id).args.insert(key, value);
    }

    // py: expressions/core.py::Expression.set
    /// Edits one list entry; a negative `index` counts from the end, and [`Value::None`] removes it.
    pub fn set_at(
        &mut self,
        id: NodeId,
        key: impl Into<Key>,
        value: impl Into<Value>,
        index: isize,
        overwrite: bool,
    ) {
        let key = key.into();
        self.invalidate_hash(id);
        let Some(Value::List(values)) = self.node_mut(id).args.get_mut(&key) else {
            return;
        };
        let Some(at) = py_index(values.len(), index) else {
            return;
        };
        if values[at].is_none() {
            return;
        }
        match value.into() {
            Value::None => {
                values.remove(at);
                let start = py_start(values.len(), index);
                let moved: Vec<_> = values[start..].iter().filter_map(Value::as_node).collect();
                for node in moved {
                    self.node_mut(node).index =
                        self[node].index.and_then(|index| index.checked_sub(1));
                }
                return;
            }
            Value::List(items) => {
                values.remove(at);
                let start = py_start(values.len(), index);
                values.splice(start..start, items);
            }
            value if overwrite => values[at] = value,
            value => {
                let start = py_start(values.len(), index);
                values.insert(start, value);
            }
        }
        let values = Value::List(std::mem::take(values));
        self.set_parent(id, &key, &values, None);
        self.node_mut(id).args.insert(key, values);
    }

    // py: expressions/core.py::Expression._set_parent
    pub(crate) fn set_parent(
        &mut self,
        id: NodeId,
        key: &Key,
        value: &Value,
        index: Option<usize>,
    ) {
        let mut link = |child: &Value, index| {
            if let Value::Node(child) = child {
                let child = &mut self.node_mut(*child);
                child.parent = Some(id);
                child.arg_key = Some(key.clone());
                child.index = index;
            }
        };
        match value {
            Value::List(values) => {
                for (index, value) in values.iter().enumerate() {
                    link(value, Some(index));
                }
            }
            value => link(value, index),
        }
    }

    // py: expressions/core.py::Expression.replace
    /// Puts `value` where the node is: [`Value::None`] removes it, a list is spliced in.
    pub fn replace(&mut self, id: NodeId, value: impl Into<Value>) -> Value {
        ferrosql_base::helper::maybe_grow(|| {
            let value = value.into();
            let returned = value.clone();
            let Some(parent) = self[id]
                .parent
                .filter(|parent| value != Value::Node(*parent))
            else {
                return returned;
            };
            let is_self = value == Value::Node(id);
            if let Some(key) = self[id].arg_key.clone() {
                match (&value, self.child(parent, &key)) {
                    // `old.parent.replace(value)`: the parent of the old child is `parent`
                    (Value::List(_), Some(_)) => {
                        self.replace(parent, value);
                    }
                    _ => match self[id].index {
                        Some(index) => self.set_at(parent, key, value, index as isize, true),
                        None => self.set(parent, key, value),
                    },
                }
            }
            if !is_self {
                self.multi_root = true;
                let node = &mut self.node_mut(id);
                node.parent = None;
                node.arg_key = None;
                node.index = None;
            }
            returned
        })
    }

    // py: expressions/core.py::Expression.pop
    /// Detaches the node from its parent; the id stays usable.
    pub fn pop(&mut self, id: NodeId) {
        self.replace(id, Value::None);
    }

    // py: expressions/core.py::Expression.transform
    /// Applies `fun` to each node, depth first; [`Value::None`] removes the node.
    pub fn transform(
        &mut self,
        id: NodeId,
        mut fun: impl FnMut(&mut Ast, NodeId) -> Value,
    ) -> Value {
        let mut root = Value::None;
        let mut walk = Walk::new(id, false);
        while let Some(node) = walk.next(self) {
            let Node {
                parent,
                ref arg_key,
                index,
                ..
            } = self[node];
            let arg_key = arg_key.clone();
            let new_node = fun(self, node);
            let is_same = new_node == Value::Node(node);
            if !root.truthy() {
                root = new_node;
            } else if let (Some(parent), Some(key), false) = (parent, arg_key, is_same) {
                match index {
                    Some(index) => self.set_at(parent, key, new_node, index as isize, true),
                    None => self.set(parent, key, new_node),
                }
            }
            if !is_same {
                walk.prune();
            }
        }
        root
    }

    /// The attributes of the node's class that say which args it takes.
    pub fn signature(&self, id: NodeId) -> Signature<'static> {
        match self[id].subclass {
            Some(class) => Signature {
                arg_types: &class.arg_types,
                var_len_arg_key: class.var_len_arg_key,
            },
            None => self[id].kind.signature(),
        }
    }

    fn class_repr(&self, id: NodeId) -> String {
        let info = self[id].kind.info();
        match self[id].subclass {
            Some(class) => format!("<class '{}'>", class.path),
            None => format!(
                "<class 'sqlglot.expressions.{}.{}'>",
                info.module, info.name
            ),
        }
    }

    /// Fails on the first arg the class does not declare.
    ///
    /// ```
    /// use ferrosql_core::ast::{Ast, Kind};
    ///
    /// let mut ast = Ast::new();
    /// let var = ast.create(Kind::Var, [("nope", 1.into())]);
    /// assert!(ast.check_args(var).is_err());
    /// ```
    // py: expressions/core.py::Expression.error_messages
    pub fn check_args(&self, id: NodeId) -> Result<(), UnexpectedKeyword> {
        let arg_types = self.signature(id).arg_types;
        let mut keys = self[id].args.0.iter().map(|(key, _)| key);
        match keys.find(|key| arg_types.iter().all(|(known, _)| known != key)) {
            Some(key) => Err(UnexpectedKeyword {
                key: key.clone(),
                class: self.class_repr(id),
            }),
            None => Ok(()),
        }
    }

    /// Messages for missing required args, and for too many positional ones when `args_len` is given.
    ///
    /// ```
    /// use ferrosql_core::ast::{Ast, Kind};
    ///
    /// let mut ast = Ast::new();
    /// let paren = ast.create(Kind::Paren, []);
    /// let expected = "Required keyword: 'this' missing for <class 'sqlglot.expressions.core.Paren'>";
    /// assert_eq!(ast.error_messages(paren, None), [expected]);
    /// ```
    /// Fast zero-allocation check matching [`Self::error_messages`] being non-empty.
    pub(crate) fn has_error_messages(&self, id: NodeId, args_len: Option<usize>) -> bool {
        let info = self[id].kind.info();
        let is_missing = |key: &str| match self.get(id, key) {
            Value::List(values) => values.is_empty(),
            value => value.is_none(),
        };
        if info
            .arg_types
            .iter()
            .any(|&(key, required)| required && is_missing(key))
        {
            return true;
        }
        args_len.is_some_and(|len| {
            len > info.arg_types.len() && !info.is_var_len_args && self.is(id, Kind::Func)
        })
    }

    // py: expressions/core.py::Expression.error_messages
    pub fn error_messages(&self, id: NodeId, args_len: Option<usize>) -> Vec<String> {
        let signature = self.signature(id);
        let is_missing = |key: &str| match self.get(id, key) {
            Value::List(values) => values.is_empty(),
            value => value.is_none(),
        };
        let required = signature.arg_types.iter().filter(|(_, required)| *required);
        let required = required.map(|(key, _)| *key);
        // Ordering the keys as CPython does costs more than finding that none is missing
        let mut errors: Vec<_> = match required.clone().any(is_missing) {
            false => Vec::new(),
            true => set_order(required)
                .into_iter()
                .filter(|key| is_missing(key))
                .map(|key| {
                    let class = self.class_repr(id);
                    format!("Required keyword: '{key}' missing for {class}")
                })
                .collect(),
        };
        let max = signature.arg_types.len();
        if let Some(len) = args_len.filter(|len| *len > max)
            && self.is(id, Kind::Func)
            && signature.var_len_arg_key.is_none()
        {
            errors.push(format!(
                "The number of provided arguments ({len}) is greater than \
                 the maximum number of supported arguments ({max})"
            ));
        }
        errors
    }

    /// Sets the four position entries of `meta`, in that order.
    ///
    /// ```
    /// use ferrosql_core::ast::{Ast, Kind, Value};
    ///
    /// let mut ast = Ast::new();
    /// let var = ast.create(Kind::Var, []);
    /// ast.update_positions(var, [1, 2, 0, 5]);
    /// assert_eq!(ast[var].meta.get("col"), &Value::from(2));
    /// ```
    // py: expressions/core.py::Expression.update_positions
    pub fn update_positions<T: Into<Value>>(&mut self, id: NodeId, positions: [T; 4]) {
        let entries = POSITION_META_KEYS.into_iter().zip(positions);
        let entries = entries.map(|(key, position)| (Cow::Borrowed(key), position.into()));
        self.node_mut(id).meta.extend(entries);
    }

    /// Copies the positions of another expression.
    ///
    /// ```
    /// use ferrosql_core::ast::{Ast, Kind, Value};
    ///
    /// let mut ast = Ast::new();
    /// let [from, to] = [Kind::Var; 2].map(|kind| ast.create(kind, []));
    /// ast.update_positions(from, [1, 2, 0, 5]);
    /// ast.copy_positions(to, from);
    /// assert_eq!(ast[to].meta.get("end"), &Value::from(5));
    /// ```
    // py: expressions/core.py::Expression.update_positions
    pub fn copy_positions(&mut self, id: NodeId, other: NodeId) {
        let has_meta = self[other].meta.iter().len() > 0;
        self[id].empty_meta |= has_meta;
        for key in POSITION_META_KEYS {
            if self[other].meta.contains_key(key) {
                let position = self[other].meta.get(key).clone();
                self.node_mut(id).meta.insert(Cow::Borrowed(key), position);
            }
        }
    }

    /// `self == other`: same class and same structural hash.
    // py: expressions/core.py::Expression.__eq__
    pub fn eq(&self, id: NodeId, other: NodeId) -> bool {
        let class = |id: NodeId| (self[id].kind, self[id].subclass);
        id == other || (class(id) == class(other) && self.hash(id) == self.hash(other))
    }

    // py: expressions/core.py::Expression.__hash__
    /// Structural hash, stable across arenas of one build; the values differ from sqlglot's.
    pub fn hash(&self, id: NodeId) -> u64 {
        if let Some(hash) = self[id].hash.get() {
            return hash;
        }
        let mut nodes = Vec::new();
        let mut stack = vec![id];
        while let Some(id) = stack.pop() {
            nodes.push(id);
            let children = self.iter_expressions(id);
            stack.extend(children.filter(|child| self[*child].hash.get().is_none()));
        }
        // Reversed, this is a post-order
        for id in nodes.iter().rev() {
            // Another thread may have set it, to the same value
            self[*id].hash.set(self.hash_node(*id));
        }
        self[id].hash.get().unwrap_or_default()
    }

    fn hash_node(&self, id: NodeId) -> u64 {
        let info = self[id].kind.info();
        let key = self[id].subclass.map_or(info.key, |class| &class.key);
        let mut hash = hash_str(key);
        let entries = self[id].args.entries();
        let hash_entry = |hash: u64, name: &str, value: &Value| -> u64 {
            if info.hash_raw_args {
                return if value.truthy() {
                    hash_arg(hash, name, Some(self.hash_value(value)))
                } else {
                    hash
                };
            }
            let lowered = |value: &Value| match value {
                Value::Str(text) => hash_str_lower(text),
                value => self.hash_value(value),
            };
            match value {
                Value::List(values) => {
                    let mut h = hash;
                    for value in values {
                        h = match value {
                            Value::None | Value::Bool(false) => hash_arg(h, name, None),
                            value => hash_arg(h, name, Some(lowered(value))),
                        };
                    }
                    h
                }
                Value::None | Value::Bool(false) => hash,
                value => hash_arg(hash, name, Some(lowered(value))),
            }
        };
        match entries {
            [] => {}
            [(k, v)] => {
                hash = hash_entry(hash, k, v);
            }
            [(k0, v0), (k1, v1)] => {
                if k0 <= k1 {
                    hash = hash_entry(hash, k0, v0);
                    hash = hash_entry(hash, k1, v1);
                } else {
                    hash = hash_entry(hash, k1, v1);
                    hash = hash_entry(hash, k0, v0);
                }
            }
            _ => {
                // In key order, picked one at a time: nodes have few args, and sorting needs a list
                let mut last = None;
                while let Some((name, value)) = self[id]
                    .args
                    .iter()
                    .filter(|(key, _)| last.is_none_or(|last| *key > last))
                    .min_by_key(|(key, _)| *key)
                {
                    last = Some(name);
                    hash = hash_entry(hash, name, value);
                }
            }
        }
        hash
    }

    /// Hashes a value so that `True` and `1`, and `""` and `0`, hash alike.
    fn hash_value(&self, value: &Value) -> u64 {
        ferrosql_base::helper::maybe_grow(|| {
            match value {
                Value::None => hash_tuple(&[]),
                Value::Bool(value) => u64::from(*value),
                Value::Int(value) => hash_int(*value),
                Value::Str(value) => hash_str(value),
                Value::BigInt(value) => hash_str(value),
                Value::DType(value) => hash_str(value.name()),
                // `hash` itself for a node in a tuple, which no walk has hashed
                Value::Node(id) => self.hash(*id),
                Value::Host(host) => host.hash,
                Value::List(values) | Value::Tuple(values) => {
                    let hashes: Vec<_> =
                        values.iter().map(|value| self.hash_value(value)).collect();
                    hash_tuple(&hashes)
                }
            }
        })
    }
}

fn unabbreviate(unit: &str) -> Option<&'static str> {
    let entry = UNABBREVIATED_UNIT_NAME
        .iter()
        .find(|(short, _)| *short == unit);
    entry.map(|(_, full)| *full)
}

/// Whether the text is an integer literal Python accepts: ASCII digits only.
fn is_int_literal(text: &str) -> bool {
    let text = text.trim_matches(is_space);
    let text = text.strip_prefix(['+', '-']).unwrap_or(text);
    let is_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    // CPython refuses to parse integers of more than 4300 digits
    text.split('_').all(is_digits) && text.len() - text.matches('_').count() <= 4300
}

fn hash_int(value: i64) -> u64 {
    const MODULUS: i64 = (1 << 61) - 1;
    match value % MODULUS {
        -1 => -2_i64 as u64,
        hash => hash as u64,
    }
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut acc = bytes.len() as u64 ^ 0x517c_c1b7_2722_0a95;
    let (chunks, rem) = bytes.as_chunks::<8>();
    for &chunk in chunks {
        acc = acc.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ u64::from_le_bytes(chunk);
    }
    if !rem.is_empty() {
        let mut tail = 0u64;
        for (i, &b) in rem.iter().enumerate() {
            tail |= u64::from(b) << (i * 8);
        }
        acc = acc.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ tail;
    }
    mix64(acc)
}

fn hash_str(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    hash_bytes(text.as_bytes())
}

fn hash_str_lower(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    if text.is_ascii() {
        let bytes = text.as_bytes();
        let mut acc = bytes.len() as u64 ^ 0x517c_c1b7_2722_0a95;
        let (chunks, rem) = bytes.as_chunks::<8>();
        for &chunk in chunks {
            let mut lower = chunk;
            for b in &mut lower {
                *b = b.to_ascii_lowercase();
            }
            acc = acc.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ u64::from_le_bytes(lower);
        }
        if !rem.is_empty() {
            let mut tail = 0u64;
            for (i, &b) in rem.iter().enumerate() {
                tail |= u64::from(b.to_ascii_lowercase()) << (i * 8);
            }
            acc = acc.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ tail;
        }
        return mix64(acc);
    }
    hash_str(&text.to_lowercase())
}

fn hash_arg(hash: u64, key: &str, value: Option<u64>) -> u64 {
    let mut acc = hash.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ hash_bytes(key.as_bytes());
    let tag = match value {
        None => 0x243f_6a88_85a3_08d3,
        Some(v) => v.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x1319_8a2e_0370_7344,
    };
    acc = acc.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ tag;
    mix64(acc)
}

fn hash_tuple(hashes: &[u64]) -> u64 {
    let mut acc = hashes.len() as u64 ^ 0xa409_3822_299f_31d0;
    for &h in hashes {
        acc = acc.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ h;
    }
    mix64(acc)
}

/// Position for a possibly negative `index`, or `None` when out of range.
fn py_index(len: usize, index: isize) -> Option<usize> {
    let at = if index < 0 {
        index + len as isize
    } else {
        index
    };
    usize::try_from(at).ok().filter(|at| *at < len)
}

/// Start of a slice from `index`, clamped to `0..=len`; a negative index counts from the end.
fn py_start(len: usize, index: isize) -> usize {
    let at = if index < 0 {
        (index + len as isize).max(0)
    } else {
        index.min(len as isize)
    };
    at as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(ast: &mut Ast, name: &str) -> NodeId {
        make!(ast, Kind::Var, this = name)
    }

    fn select(ast: &mut Ast, names: &[&str]) -> (NodeId, Vec<NodeId>) {
        let children: Vec<NodeId> = names.iter().map(|name| var(ast, name)).collect();
        let list = children.iter().map(|id| Value::Node(*id)).collect();
        let parent = make!(ast, Kind::Select, expressions = Value::List(list));
        (parent, children)
    }

    fn names(ast: &Ast, parent: NodeId) -> Vec<String> {
        let values = ast.get(parent, "expressions").items().iter();
        let nodes = values.filter_map(Value::as_node);
        nodes.map(|id| ast.name(id).to_owned()).collect()
    }

    fn indexes(ast: &Ast, parent: NodeId) -> Vec<Option<usize>> {
        let values = ast.get(parent, "expressions").items().iter();
        let nodes = values.filter_map(Value::as_node);
        nodes.map(|id| ast[id].index).collect()
    }

    #[test]
    fn replace_returns_the_new_value_like_python() {
        let mut ast = Ast::new();
        let (parent, children) = select(&mut ast, &["a", "b"]);
        let new = var(&mut ast, "c");
        assert_eq!(ast.replace(children[0], new), Value::Node(new));
        assert_eq!(names(&ast, parent), ["c", "b"]);
        let list = Value::List(vec![Value::Node(new)]);
        assert_eq!(ast.replace(children[1], list.clone()), list);
    }

    #[test]
    fn set_at_negative_index_counts_from_the_end() {
        let mut ast = Ast::new();
        let (parent, _) = select(&mut ast, &["a", "b", "c"]);
        let x = var(&mut ast, "x");
        ast.set_at(parent, "expressions", x, -1, true);
        assert_eq!(names(&ast, parent), ["a", "b", "x"]);
        assert_eq!(indexes(&ast, parent), [Some(0), Some(1), Some(2)]);

        let (parent, _) = select(&mut ast, &["a", "b", "c"]);
        let x = var(&mut ast, "x");
        ast.set_at(parent, "expressions", x, -1, false);
        assert_eq!(names(&ast, parent), ["a", "b", "x", "c"]);
        assert_eq!(indexes(&ast, parent), [Some(0), Some(1), Some(2), Some(3)]);

        let (parent, _) = select(&mut ast, &["a", "b", "c"]);
        ast.set_at(parent, "expressions", Value::None, -1, true);
        assert_eq!(names(&ast, parent), ["a", "b"]);
        // The moved tail keeps index 0
        assert_eq!(indexes(&ast, parent), [Some(0), Some(0)]);

        let (parent, _) = select(&mut ast, &["a", "b", "c"]);
        let (p, q) = (var(&mut ast, "p"), var(&mut ast, "q"));
        ast.set_at(
            parent,
            "expressions",
            Value::List(vec![Value::Node(p), Value::Node(q)]),
            -2,
            true,
        );
        assert_eq!(names(&ast, parent), ["p", "q", "a", "c"]);

        let (parent, _) = select(&mut ast, &["a", "b", "c"]);
        let x = var(&mut ast, "x");
        ast.set_at(parent, "expressions", x, -4, true);
        assert_eq!(names(&ast, parent), ["a", "b", "c"]);
    }

    #[test]
    fn no_way_in_hides_a_with_or_any() {
        let mut ast = Ast::new();
        let node = var(&mut ast, "a");
        assert!(!ast.may_hold(Kind::With) && !ast.may_hold(Kind::Any));
        // `kind` is public: written through `&mut Node`, then seen at once and after other borrows
        ast[node].kind = Kind::With;
        assert!(ast.may_hold(Kind::With));
        ast[node].kind = Kind::Var;
        assert!(ast.may_hold(Kind::With) || !ast.may_hold(Kind::Any));
        let other = var(&mut ast, "b");
        ast[node].kind = Kind::Any;
        let _ = &mut ast[other];
        assert!(ast.may_hold(Kind::Any) && ast.clone().may_hold(Kind::Any));

        let mut moved = Ast::new();
        let written = var(&mut moved, "c");
        moved[written].kind = Kind::With;
        let mut host = Ast::new();
        let _ = host.absorb(moved);
        assert!(host.may_hold(Kind::With));
        let mut host = Ast::new();
        let _ = host.absorb(ast);
        assert!(host.may_hold(Kind::Any));
    }
}
