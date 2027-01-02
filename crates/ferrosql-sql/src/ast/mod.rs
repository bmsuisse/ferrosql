//! Syntax tree: an arena of uniform nodes.
//! [`Ast`] owns every node; a [`NodeId`] stays valid for the arena's whole life.
//! Detaching a node never frees or moves it; a [`Handle`] survives moves between arenas.
//! A node may be referenced from several parents; its own `parent` names only the last one that linked it.

mod builders;
mod class;
mod core;
mod handle;
#[rustfmt::skip]
mod kinds;
mod repr;
pub(crate) use repr::str_repr;
mod walk;

use std::any::Any;
use std::borrow::{Borrow, Cow};
use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::num::NonZeroU32;
use std::ops::{Index, IndexMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use crate::tokens::Text;
pub use handle::{Handle, Session};
pub use kinds::{
    DTYPES, DType, FUNCTION_BY_NAME, KIND_INFO, Kind, KindInfo, UNABBREVIATED_UNIT_NAME,
};
pub use walk::{ArgsChanged, ChildCursor, Walk};

/// Identity of a node inside its [`Ast`]. Using it with another arena is a logic error.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct NodeId(NonZeroU32);

impl NodeId {
    pub(crate) fn idx(self) -> usize {
        (self.0.get() - 1) as usize
    }

    pub(crate) fn from_idx(i: usize) -> Self {
        Self(NonZeroU32::MIN.saturating_add(i as u32))
    }
}

/// The meta key of a `RegexpReplace` whose replacement refers to groups.
pub const GROUP_SYNTAX: &str = "group_syntax";

/// How a dialect's replacement strings refer to capture groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupSyntax {
    /// Java's `$1`.
    Dollar,
    /// `\1`.
    Backslash,
}

impl GroupSyntax {
    pub fn of(dialect: &str) -> Option<Self> {
        match dialect {
            "hive" | "spark2" | "spark" | "databricks" | "presto" | "trino" | "athena" | "dune" => {
                Some(Self::Dollar)
            }
            "duckdb" | "postgres" | "snowflake" | "bigquery" => Some(Self::Backslash),
            _ => None,
        }
    }

    pub fn mark(self) -> &'static str {
        match self {
            Self::Dollar => "$",
            Self::Backslash => "\\",
        }
    }
}

/// The property of `CREATE STREAMING TABLE t FLOW INSERT BY NAME query`.
pub const FLOW_BY_NAME: &str = "FLOW INSERT BY NAME";

/// The dialects whose engine has no lambda expressions, by the vendor's reference.
pub const WITHOUT_LAMBDAS: &[&str] = &[
    "bigquery", "fabric", "mysql", "oracle", "postgres", "redshift", "sqlite", "tsql",
];

/// The warning for them.
pub const NO_LAMBDAS: &str = "Lambda expressions are not supported";

/// The meta key of a `Lambda` which its source reads as the JSON operator `->`.
pub const JSON_ARROW: &str = "json_arrow";

/// The meta key of a call that means something else in DuckDB than in Databricks.
pub const FROM_DUCKDB: &str = "from_duckdb";

/// The same for a call or type written in Spark or Databricks.
pub const FROM_SPARK: &str = "from_spark";
/// On `TimeToStr`: the format is PostgreSQL's `TO_CHAR`, converted.
pub const FROM_POSTGRES: &str = "from_postgres";
/// On an `Unnest` written `WITH ORDINALITY`, which counts from 1.
pub const ORDINALITY: &str = "ordinality";
/// Whether T-SQL may write a value as a `date`: not Oracle's `CURRENT_DATE`, which has a time.
pub const IS_DATE: &str = "is_tsql_date";
/// A `TABLESAMPLE SYSTEM` which Databricks read, where it means blocks and not rows.
pub const BLOCK_SAMPLE: &str = "block_sample";
/// The `MASK f` of a column, which hides what it holds.
pub const MASK_CLAUSE: &str = "mask_clause";
/// A column of a pipe whose table name does not reach past a CTE.
pub const UNREACHED_TABLE: &str = "unreached_table";

/// The meta key of an unquoted name which PostgreSQL reads as a value: `true` where the source
/// reads a name, `false` where that is not known (docs/fixes.md).
pub const VALUE_WORD: &str = "value_word";

/// The words which PostgreSQL reads as values.
pub const VALUE_WORDS: &[&str] = &[
    "current_catalog",
    "current_date",
    "current_role",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "default",
    "localtime",
    "localtimestamp",
    "session_user",
    "system_user",
    "user",
];

/// The meta key of a bitwise operation written as a function call, or of parentheses which the
/// parser added for Spark's precedence.
pub const GROUPED: &str = "grouped";

/// The meta key of a truncation whose unit Spark wrote as a string: whether Spark knows it.
pub const KNOWN_UNIT: &str = "known_unit";

/// The meta key of a `LIKE` whose pattern has a backslash: `true` where it escapes by default.
pub const LIKE_ESCAPE: &str = "like_escape";

impl Kind {
    /// How tightly Spark and Databricks bind a bitwise operator, which others read left to right.
    pub(crate) fn spark_bitwise_level(self) -> Option<u8> {
        match self {
            Kind::BitwiseOr => Some(0),
            Kind::BitwiseXor => Some(1),
            Kind::BitwiseAnd => Some(2),
            Kind::BitwiseLeftShift | Kind::BitwiseRightShift => Some(3),
            _ => None,
        }
    }

    pub fn is_bitwise_binary(self) -> bool {
        matches!(
            self,
            Self::BitwiseAnd
                | Self::BitwiseOr
                | Self::BitwiseXor
                | Self::BitwiseLeftShift
                | Self::BitwiseRightShift
        )
    }
}

/// An argument or meta value, as stored in a node's args and meta.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    None,
    Bool(bool),
    Int(i64),
    /// An `int` beyond `i64`, as its canonical decimal digits.
    BigInt(String),
    Str(Text),
    DType(DType),
    Node(NodeId),
    List(Vec<Value>),
    /// A Python `tuple`: read like a list, but its nodes get no parent and no walk enters it.
    Tuple(Vec<Value>),
    /// Any other object a host language put in the tree.
    Host(Arc<Host>),
}

/// A value only the host language understands; its facts are read at store time, so no host code runs in an arena.
#[derive(Debug)]
pub struct Host {
    pub object: Box<dyn Any + Send + Sync>,
    pub hash: u64,
    pub text: String,
    pub truthy: bool,
}

impl PartialEq for Host {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

/// A class that a user derived from a [`Kind`]'s class; see [`Subclass::new`].
#[derive(Debug, Eq, PartialEq)]
pub struct Subclass {
    /// Set by [`Subclass::register`].
    id: usize,
    /// The class it derives from.
    pub base: Kind,
    pub name: String,
    pub key: String,
    /// Module and qualified name of the class.
    pub path: String,
    pub arg_types: Vec<(&'static str, bool)>,
    /// `var_len_arg_key` when `is_var_len_args`.
    pub var_len_arg_key: Option<&'static str>,
    /// The SQL name of a function.
    pub sql_name: Option<String>,
}

/// The class attributes that say which args a node takes.
#[derive(Clone, Copy, Debug)]
pub struct Signature<'a> {
    /// `(arg key, required)` in declaration order.
    pub arg_types: &'a [(&'static str, bool)],
    pub var_len_arg_key: Option<&'static str>,
}

/// What [`Signature::split_arg_list`] puts under one key.
#[derive(Clone, Debug, PartialEq)]
pub enum Slot<T> {
    One(T),
    /// The variable length tail.
    Rest(Vec<T>),
}

impl Signature<'_> {
    /// Keyword arguments the class is built with from a positional list.
    ///
    /// ```
    /// use ferrosql_core::ast::{Kind, Slot};
    ///
    /// let split = Kind::Coalesce.signature().split_arg_list(vec![1, 2, 3]);
    /// assert_eq!(split, [("this", Slot::One(1)), ("expressions", Slot::Rest(vec![2, 3]))]);
    /// ```
    // py: expressions/core.py::Func.from_arg_list
    pub fn split_arg_list<T>(self, mut args: Vec<T>) -> Vec<(&'static str, Slot<T>)> {
        let keys = self.arg_types.iter().map(|(key, _)| *key);
        let Some(var_len) = self.var_len_arg_key else {
            return keys.zip(args.into_iter().map(Slot::One)).collect();
        };
        let fixed = keys.take_while(|key| *key != var_len);
        let split = fixed.clone().count().min(args.len());
        let rest = (var_len, Slot::Rest(args.split_off(split)));
        let found = fixed.zip(args.into_iter().map(Slot::One));
        found.chain([rest]).collect()
    }
}

/// Raised for an arg the class does not declare.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnexpectedKeyword {
    pub key: Key,
    /// The node's class, as its repr shows it.
    pub class: String,
}

impl fmt::Display for UnexpectedKeyword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { key, class } = self;
        write!(f, "Unexpected keyword: '{key}' for {class}")
    }
}

impl Error for UnexpectedKeyword {}

static NONE: Value = Value::None;

impl Value {
    pub fn is_none(&self) -> bool {
        matches!(self, Value::None)
    }

    /// Truthiness of a value: empty lists and `None` are false.
    pub fn truthy(&self) -> bool {
        match self {
            Value::None => false,
            Value::Bool(value) => *value,
            Value::Int(value) => *value != 0,
            Value::Str(value) => !value.is_empty(),
            Value::BigInt(_) | Value::DType(_) | Value::Node(_) => true,
            Value::List(values) | Value::Tuple(values) => !values.is_empty(),
            Value::Host(host) => host.truthy,
        }
    }

    pub fn as_node(&self) -> Option<NodeId> {
        match self {
            Value::Node(id) => Some(*id),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_dtype(&self) -> Option<DType> {
        match self {
            Value::DType(value) => Some(*value),
            _ => None,
        }
    }

    /// The items of a list or tuple; empty for anything else.
    pub fn items(&self) -> &[Value] {
        match self {
            Value::List(values) | Value::Tuple(values) => values,
            _ => &[],
        }
    }

    fn each_node_mut(&mut self, fun: &mut impl FnMut(&mut NodeId)) {
        match self {
            Value::Node(id) => fun(id),
            Value::List(values) | Value::Tuple(values) => {
                values.iter_mut().for_each(|v| v.each_node_mut(fun));
            }
            _ => {}
        }
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Value::Bool(value)
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Value::Int(value)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Value::Str(value.into())
    }
}

impl From<String> for Value {
    fn from(value: String) -> Self {
        Value::Str(value.into())
    }
}

impl From<Text> for Value {
    fn from(value: Text) -> Self {
        Value::Str(value)
    }
}

impl From<DType> for Value {
    fn from(value: DType) -> Self {
        Value::DType(value)
    }
}

impl From<NodeId> for Value {
    fn from(value: NodeId) -> Self {
        Value::Node(value)
    }
}

impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(values: Vec<T>) -> Self {
        Value::List(values.into_iter().map(Into::into).collect())
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(value: Option<T>) -> Self {
        value.map_or(Value::None, Into::into)
    }
}

/// A small map that keeps insertion order.
#[derive(Clone, Debug, PartialEq)]
pub struct Dict<K>(Vec<(K, Value)>);

/// Borrowed when known at compile time, else owned so that keys read from data are freed with their tree.
pub type Key = Cow<'static, str>;
pub type Args = Dict<Key>;
pub type Meta = Dict<Key>;

/// `key` as an [`Args`] key: the static name when some class declares it, else an owned copy.
pub fn arg_key(key: &str) -> Key {
    static DECLARED: LazyLock<HashSet<&str>> = LazyLock::new(|| {
        let args = KIND_INFO.iter().flat_map(|info| info.arg_types);
        args.map(|(name, _)| *name).collect()
    });
    match DECLARED.get(key) {
        Some(name) => Cow::Borrowed(name),
        None => Cow::Owned(key.to_owned()),
    }
}

impl<K> Default for Dict<K> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<K> Dict<K> {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<K: Borrow<str>> Dict<K> {
    /// `dict.get(key)`: an absent key reads as [`Value::None`].
    pub fn get(&self, key: &str) -> &Value {
        self.iter()
            .find(|(k, _)| *k == key)
            .map_or(&NONE, |(_, value)| value)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.0
            .iter_mut()
            .find(|(k, _)| Borrow::<str>::borrow(k) == key)
            .map(|(_, value)| value)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.iter().any(|(k, _)| k == key)
    }

    /// `dict[key] = value`: an existing key keeps its position.
    pub fn insert(&mut self, key: K, value: impl Into<Value>) {
        let value = value.into();
        match self.get_mut(key.borrow()) {
            Some(slot) => *slot = value,
            None => self.0.push((key, value)),
        }
    }

    /// `dict.update(entries)` with distinct keys, without a search while the dict is empty.
    fn extend(&mut self, entries: impl ExactSizeIterator<Item = (K, Value)>) {
        if self.0.is_empty() {
            let mut own = Vec::with_capacity(entries.len());
            own.extend(entries);
            self.0 = own;
        } else {
            for (key, value) in entries {
                self.insert(key, value);
            }
        }
    }

    pub fn remove(&mut self, key: &str) -> Value {
        let position = self.iter().position(|(k, _)| k == key);
        match position {
            Some(position) => self.0.remove(position).1,
            None => Value::None,
        }
    }

    /// The entries with the stored keys, which [`Ast::set`] takes back.
    pub fn entries(&self) -> &[(K, Value)] {
        &self.0
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&str, &Value)> + ExactSizeIterator {
        self.0.iter().map(|(key, value)| (key.borrow(), value))
    }

    pub(crate) fn retain(&mut self, mut f: impl FnMut(&K, &Value) -> bool) {
        self.0.retain(|(key, value)| f(key, value));
    }
}

/// Cached structural hash packed into 8 bytes; `0` means unset, computed `0` is stored as `1`.
#[derive(Default)]
struct CachedHash(AtomicU64);

impl CachedHash {
    fn get(&self) -> Option<u64> {
        let value = self.0.load(Ordering::Acquire);
        (value != 0).then_some(value)
    }

    fn set(&self, hash: u64) {
        self.0.store(hash.max(1), Ordering::Release);
    }

    fn take(&self) {
        self.0.store(0, Ordering::Release);
    }
}

impl Clone for CachedHash {
    fn clone(&self) -> Self {
        Self(AtomicU64::new(self.0.load(Ordering::Acquire)))
    }
}

impl fmt::Debug for CachedHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CachedHash").field(&self.get()).finish()
    }
}

/// Writing `args` directly skips parent links and hash invalidation; use [`Ast::set`] and [`Ast::append`].
#[derive(Clone, Debug)]
pub struct Node {
    pub kind: Kind,
    pub args: Args,
    pub parent: Option<NodeId>,
    pub arg_key: Option<Key>,
    pub index: Option<usize>,
    pub comments: Vec<String>,
    /// `comments` is `[]` rather than `None`; only meaningful while it is empty.
    pub empty_comments: bool,
    pub subclass: Option<&'static Subclass>,
    /// `_type`: the inferred DataType, a detached node. Read it through [`Ast::type_of`].
    pub dtype: Option<NodeId>,
    pub meta: Meta,
    /// Distinguishes an empty `meta` from an absent one, which only `dump` can tell apart.
    pub empty_meta: bool,
    /// A tuple holds the node; see [`Ast::mark_tupled`].
    pub in_tuple: bool,
    /// Atomic so a tree can be shared between threads.
    hash: CachedHash,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Node>() == 144);

#[derive(Debug, Default)]
pub struct Ast {
    nodes: Vec<Node>,
    revision: u64,
    /// See [`Ast::set_limit`]; 0 is none.
    limit: usize,
    /// The [`rare`] bits of the kinds the nodes may have; see [`Ast::may_hold`].
    rare_kinds: u8,
    /// True once a node has been detached via `replace`/`pop` so `clone_root` falls back to `copy_from`.
    multi_root: bool,
    /// The node last borrowed to be edited, whose `kind` may have been written since.
    touched: usize,
    /// While > 0, mutations to nodes with `idx < frozen_before` record an undo entry so
    /// `generate(copy=True)` can mutate in place and roll back cleanly.
    frozen_before: usize,
    undo: Vec<(NodeId, Node)>,
}

impl Clone for Ast {
    fn clone(&self) -> Self {
        Self {
            nodes: self.nodes.clone(),
            revision: self.revision,
            limit: self.limit,
            rare_kinds: self.rare_kinds,
            multi_root: self.multi_root,
            touched: self.touched,
            frozen_before: 0,
            undo: Vec::new(),
        }
    }
}

impl Ast {
    /// Changes whenever a node is borrowed to be edited; an equal value means no tree of the arena has changed.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn kind_at(&self, idx: usize) -> Kind {
        self.nodes[idx].kind
    }

    pub(crate) fn set_single_root(&mut self) {
        self.multi_root = false;
    }

    /// Fast clone when `id` is the sole un-detached root of this arena.
    #[doc(hidden)]
    pub fn clone_root(&self, id: NodeId) -> Option<Self> {
        if self.multi_root || self[id].parent.is_some() {
            return None;
        }
        let mut cloned = self.clone();
        cloned.limit = 0;
        Some(cloned)
    }

    pub(crate) fn begin_undo(&mut self) -> (usize, usize, u64) {
        let state = (self.frozen_before, self.undo.len(), self.revision);
        self.frozen_before = self.nodes.len();
        state
    }

    pub(crate) fn end_undo(&mut self, state: (usize, usize, u64), truncate_to: usize) {
        let (prev_frozen, prev_undo_len, prev_revision) = state;
        self.frozen_before = prev_frozen;
        self.nodes.truncate(truncate_to);
        while self.undo.len() > prev_undo_len {
            if let Some((id, node)) = self.undo.pop()
                && id.idx() < self.nodes.len()
            {
                self.nodes[id.idx()] = node;
            }
        }
        self.revision = prev_revision;
    }

    #[cold]
    #[inline(never)]
    fn save_undo(&mut self, id: NodeId) {
        if self.undo.iter().rev().take(16).any(|(s, _)| *s == id) {
            return;
        }
        let snapshot = self.nodes[id.idx()].clone();
        self.undo.push((id, snapshot));
    }

    /// False only if no node is of `kind`, a [`rare`] one, so that a search for it can be left out.
    pub(crate) fn may_hold(&self, kind: Kind) -> bool {
        let bit = rare(kind);
        debug_assert!(bit != 0, "{kind:?} is not tracked by rare()");
        self.rare_kinds_now() & bit != 0
    }

    fn rare_kinds_now(&self) -> u8 {
        let touched = self.nodes.get(self.touched);
        self.rare_kinds | touched.map_or(0, |node| rare(node.kind))
    }

    /// [`IndexMut`] for the hot writes which leave `kind` as it is, so [`Ast::may_hold`] has
    /// nothing to look into again.
    fn node_mut(&mut self, id: NodeId) -> &mut Node {
        self.revision += 1;
        if id.idx() < self.frozen_before {
            self.save_undo(id);
        }
        &mut self.nodes[id.idx()]
    }

    #[doc(hidden)]
    pub fn holds(&self, id: NodeId) -> bool {
        id.idx() < self.nodes.len()
    }

    /// Makes [`Ast::copy`] return a node without content once the arena holds more than `nodes`.
    /// Copies are what makes a tree grow out of proportion. The trees are of no use after that:
    /// ask [`Ast::over_limit`] before you read them.
    #[doc(hidden)]
    pub fn set_limit(&mut self, nodes: usize) -> usize {
        std::mem::replace(&mut self.limit, nodes)
    }

    #[doc(hidden)]
    pub fn over_limit(&self) -> bool {
        self.limit > 0 && self.nodes.len() > self.limit
    }
}

impl Index<NodeId> for Ast {
    type Output = Node;

    fn index(&self, id: NodeId) -> &Node {
        &self.nodes[id.idx()]
    }
}

impl IndexMut<NodeId> for Ast {
    fn index_mut(&mut self, id: NodeId) -> &mut Node {
        // `kind` is public: what the last borrow wrote is in place by now
        self.rare_kinds = self.rare_kinds_now();
        self.touched = id.idx();
        self.node_mut(id)
    }
}

/// The kinds whose absence [`Ast::may_hold`] knows, one bit each. Nothing subclasses them.
const fn rare(kind: Kind) -> u8 {
    match kind {
        Kind::With => 1,
        Kind::Any => 2,
        Kind::JSONExtract => 4,
        Kind::IntDiv => 8,
        Kind::Pivot => 16,
        Kind::Star => 32,
        Kind::BitwiseNot => 64,
        Kind::Join => 128,
        _ => 0,
    }
}

/// Few kinds are anyone's ancestor, so each of those gets a bit and each kind one mask.
static ANCESTRY: ([u8; KIND_INFO.len()], [u64; KIND_INFO.len()]) = {
    let mut bit = [u8::MAX; KIND_INFO.len()];
    let mut masks = [0; KIND_INFO.len()];
    let (mut kind, mut used) = (0, 0);
    while kind < KIND_INFO.len() {
        let ancestors = KIND_INFO[kind].ancestors;
        let mut at = 0;
        while at < ancestors.len() {
            let ancestor = ancestors[at] as usize;
            if bit[ancestor] == u8::MAX {
                assert!(used < 64, "more than 64 ancestor kinds: widen the mask");
                bit[ancestor] = used;
                used += 1;
            }
            masks[kind] |= 1 << bit[ancestor];
            at += 1;
        }
        kind += 1;
    }
    (bit, masks)
};

impl Kind {
    pub fn info(self) -> &'static KindInfo {
        &KIND_INFO[self as usize]
    }

    pub fn from_name(name: &str) -> Option<Kind> {
        let position = KIND_INFO.binary_search_by_key(&name, |info| info.name);
        position.ok().map(|position| KIND_INFO[position].kind)
    }

    pub fn signature(self) -> Signature<'static> {
        let info = self.info();
        Signature {
            arg_types: info.arg_types,
            var_len_arg_key: info.is_var_len_args.then_some(info.var_len_arg_key),
        }
    }

    pub fn is_subclass(self, other: Kind) -> bool {
        let bit = ANCESTRY.0[other as usize];
        self == other || bit != u8::MAX && ANCESTRY.1[self as usize] & (1 << bit) != 0
    }

    pub fn from_function_name(name: &str) -> Option<Kind> {
        let position = FUNCTION_BY_NAME.binary_search_by_key(&name, |(name, _)| name);
        position.ok().map(|position| FUNCTION_BY_NAME[position].1)
    }
}

impl DType {
    /// Member name, e.g. `TIMESTAMP_S`.
    pub fn name(self) -> &'static str {
        DTYPES[self as usize].1
    }

    /// Member value; differs from the name only for `USER-DEFINED`.
    pub fn value(self) -> &'static str {
        DTYPES[self as usize].2
    }

    pub fn from_name(name: &str) -> Option<DType> {
        let entry = DTYPES.iter().find(|(_, member, _)| *member == name);
        entry.map(|(dtype, _, _)| *dtype)
    }

    pub fn from_value(value: &str) -> Option<DType> {
        let entry = DTYPES.iter().find(|(_, _, v)| *v == value);
        entry.map(|(dtype, _, _)| *dtype)
    }
}

/// Whitespace as Python defines it, which also counts the ASCII separators.
fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// The nodes of a list argument.
pub fn nodes(ast: &Ast, id: NodeId, key: &str) -> Vec<NodeId> {
    let items = ast.get(id, key).items();
    items.iter().filter_map(Value::as_node).collect()
}

#[cfg(test)]
mod ancestry_tests {
    use super::{KIND_INFO, Kind};

    #[test]
    fn masks_match_the_ancestor_lists() {
        for child in &KIND_INFO {
            for parent in &KIND_INFO {
                let expected = child.kind == parent.kind || child.ancestors.contains(&parent.kind);
                assert_eq!(child.kind.is_subclass(parent.kind), expected);
            }
        }
        for rare_kind in [
            Kind::With,
            Kind::Any,
            Kind::JSONExtract,
            Kind::IntDiv,
            Kind::Pivot,
            Kind::Star,
            Kind::BitwiseNot,
            Kind::Join,
        ] {
            for info in &KIND_INFO {
                assert!(
                    !info.ancestors.contains(&rare_kind),
                    "{rare_kind:?} is an ancestor of {:?}",
                    info.kind
                );
            }
        }
    }
}
