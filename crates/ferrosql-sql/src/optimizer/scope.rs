//! Scopes live in a [`Scopes`] arena and refer to each other by [`ScopeId`]; the tree is passed to
//! the methods that read it, so that a caller can rewrite it while it holds scopes.

use crate::ast::nodes;
use crate::trie::{FastMap, FastSet};
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

use crate::ast::{Ast, KIND_INFO, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::expressions::ExprError;
use crate::log::Source as LogSource;
use std::sync::OnceLock;

type Res<T> = Result<T, SqlglotError>;

/// Up to this many keys a scan per key is cheaper than an index of them.
const SCANNED: usize = 32;

/// A string-keyed map whose insertion order is observable.
#[derive(Debug, Clone)]
pub struct Dict<V>(pub Vec<(String, V)>);

impl<V> Default for Dict<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<V: Clone> Dict<V> {
    pub fn get(&self, key: &str) -> Option<&V> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn set(&mut self, key: &str, value: V) {
        match self.0.iter_mut().find(|(k, _)| k == key) {
            Some((_, old)) => *old = value,
            None => self.0.push((key.to_owned(), value)),
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<V> {
        let at = self.0.iter().position(|(k, _)| k == key)?;
        Some(self.0.remove(at).1)
    }

    pub fn update(&mut self, other: &Dict<V>) {
        // Its keys are unique already
        if self.0.is_empty() {
            self.0.clone_from(&other.0);
            return;
        }
        if other.0.len() <= SCANNED {
            for (key, value) in &other.0 {
                self.set(key, value.clone());
            }
            return;
        }
        // A scan per key adds up over the scopes of a long chain of CTEs
        let known = self.0.iter().map(|(key, _)| key.clone()).zip(0..);
        let known: FastMap<String, usize> = known.collect();
        for (key, value) in &other.0 {
            match known.get(key) {
                Some(&at) => self.0[at].1 = value.clone(),
                None => self.0.push((key.clone(), value.clone())),
            }
        }
    }

    pub(crate) fn merge_from(&mut self, other: Dict<V>) {
        if other.0.is_empty() {
            return;
        }
        if self.0.is_empty() {
            self.0 = other.0;
            return;
        }
        if other.0.len() <= SCANNED {
            for (key, value) in other.0 {
                match self.0.iter_mut().find(|(k, _)| k == &key) {
                    Some((_, old)) => *old = value,
                    None => self.0.push((key, value)),
                }
            }
            return;
        }
        let known: FastMap<String, usize> =
            self.0.iter().map(|(key, _)| key.clone()).zip(0..).collect();
        for (key, value) in other.0 {
            match known.get(&key) {
                Some(&at) => self.0[at].1 = value,
                None => self.0.push((key, value)),
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeId(pub usize);

/// A table or a scope source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    Table(NodeId),
    Scope(ScopeId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeType {
    Root,
    Subquery,
    DerivedTable,
    Cte,
    SetOperation,
    Udtf,
}

/// A set of nodes. SipHash, the default, is wasted on arena indexes.
pub type NodeSet = HashSet<NodeId, BuildHasherDefault<NodeHasher>>;

#[derive(Default)]
pub struct NodeHasher(u64);

impl Hasher for NodeHasher {
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u32(u32::from(byte));
        }
    }

    fn write_u32(&mut self, value: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(value)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

#[derive(Debug, Default)]
pub struct Collected {
    pub raw_columns: Vec<NodeId>,
    pub table_columns: Vec<NodeId>,
    pub stars: Vec<NodeId>,
    pub derived_tables: Vec<NodeId>,
    pub udtfs: Vec<NodeId>,
    pub tables: Vec<NodeId>,
    pub table_arguments: Vec<(NodeId, Option<String>)>,
    pub ordered_sources: Vec<NodeId>,
    pub ctes: Vec<NodeId>,
    pub subqueries: Vec<NodeId>,
    pub join_hints: Vec<NodeId>,
    pub comprehensions: Vec<NodeId>,
    pub semi_anti_join_tables: FastSet<String>,
    column_index: Option<NodeSet>,
    pub scans_all_subscope_columns: bool,
}

// py: optimizer/scope.py::Scope
#[derive(Debug)]
pub struct Scope {
    pub expression: NodeId,
    pub sources: Dict<Source>,
    pub lateral_sources: Dict<Source>,
    pub cte_sources: Dict<Source>,
    pub outer_columns: Vec<String>,
    pub parent: Option<ScopeId>,
    pub scope_type: ScopeType,
    pub subquery_scopes: Vec<ScopeId>,
    pub derived_table_scopes: Vec<ScopeId>,
    pub table_scopes: Vec<ScopeId>,
    pub cte_scopes: Vec<ScopeId>,
    pub set_operation_scopes: Vec<ScopeId>,
    pub udtf_scopes: Vec<ScopeId>,
    pub can_be_correlated: bool,
    collected: Option<Collected>,
    selected_sources: Option<Dict<(NodeId, Source)>>,
    join_nullability: Option<FastMap<String, bool>>,
    columns: Option<Vec<NodeId>>,
    external_columns: Option<Vec<NodeId>>,
    local_columns: Option<Vec<NodeId>>,
    pivots: Option<Vec<NodeId>>,
    references: Option<Vec<(String, NodeId)>>,
}

impl Scope {
    fn new(expression: NodeId, cte_sources: Dict<Source>) -> Self {
        let sources = cte_sources.clone();
        Self {
            expression,
            sources,
            lateral_sources: Dict::default(),
            cte_sources,
            outer_columns: Vec::new(),
            parent: None,
            scope_type: ScopeType::Root,
            subquery_scopes: Vec::new(),
            derived_table_scopes: Vec::new(),
            table_scopes: Vec::new(),
            cte_scopes: Vec::new(),
            set_operation_scopes: Vec::new(),
            udtf_scopes: Vec::new(),
            can_be_correlated: false,
            collected: None,
            selected_sources: None,
            join_nullability: None,
            columns: None,
            external_columns: None,
            local_columns: None,
            pivots: None,
            references: None,
        }
    }

    // py: optimizer/scope.py::Scope.clear_column_cache
    pub fn clear_column_cache(&mut self) {
        self.columns = None;
        self.external_columns = None;
        self.local_columns = None;
    }

    // py: optimizer/scope.py::Scope.clear_cache
    pub fn clear_cache(&mut self) {
        self.collected = None;
        self.selected_sources = None;
        self.join_nullability = None;
        self.pivots = None;
        self.references = None;
        self.clear_column_cache();
    }

    // py: optimizer/scope.py::Scope.rename_source
    pub fn rename_source(&mut self, old_name: &str, new_name: &str) {
        if let Some(source) = self.sources.remove(old_name) {
            self.sources.set(new_name, source);
        }
        if let Some(collected) = &mut self.collected
            && collected.semi_anti_join_tables.remove(old_name)
        {
            collected.semi_anti_join_tables.insert(new_name.to_owned());
        }
    }

    // py: optimizer/scope.py::Scope.add_source
    pub fn add_source(&mut self, name: &str, source: Source) {
        self.sources.set(name, source);
        self.clear_cache();
    }

    // py: optimizer/scope.py::Scope.remove_source
    pub fn remove_source(&mut self, name: &str) {
        self.sources.remove(name);
        self.clear_cache();
    }
}

/// All scopes of one tree.
#[derive(Debug, Default)]
pub struct Scopes {
    list: Vec<Scope>,
}

impl std::ops::Index<ScopeId> for Scopes {
    type Output = Scope;
    fn index(&self, id: ScopeId) -> &Scope {
        &self.list[id.0]
    }
}

impl std::ops::IndexMut<ScopeId> for Scopes {
    fn index_mut(&mut self, id: ScopeId) -> &mut Scope {
        &mut self.list[id.0]
    }
}

/// Whether the node is one of the query kinds that unwrap.
pub fn is_unwrapped_query(ast: &Ast, id: NodeId) -> bool {
    ast.is_any(id, &[Kind::Select, Kind::SetOperation])
}

impl Scopes {
    fn push(&mut self, scope: Scope) -> ScopeId {
        self.list.push(scope);
        ScopeId(self.list.len() - 1)
    }

    // py: optimizer/scope.py::Scope.branch
    fn branch(&mut self, ast: &Ast, from: ScopeId, branch: Branch<'_>) -> ScopeId {
        let parent = &self[from];
        let mut cte_sources = parent.cte_sources.clone();
        if let Some(extra) = branch.cte_sources {
            cte_sources.update(extra);
        }
        let lateral_sources = branch.lateral_sources.cloned().unwrap_or_default();
        let sources = match (branch.sources, branch.lateral_sources) {
            (None, None) => cte_sources.clone(),
            (src, _) => {
                let mut sources = src.cloned().unwrap_or_default();
                sources.update(&lateral_sources);
                sources.update(&cte_sources);
                sources
            }
        };
        let can_be_correlated = parent.can_be_correlated
            || matches!(branch.scope_type, ScopeType::Subquery | ScopeType::Udtf);
        let scope = Scope {
            expression: ast.unnest(branch.expression),
            sources,
            lateral_sources,
            cte_sources,
            outer_columns: branch.outer_columns,
            parent: Some(from),
            scope_type: branch.scope_type,
            subquery_scopes: Vec::new(),
            derived_table_scopes: Vec::new(),
            table_scopes: Vec::new(),
            cte_scopes: Vec::new(),
            set_operation_scopes: Vec::new(),
            udtf_scopes: Vec::new(),
            can_be_correlated,
            collected: None,
            selected_sources: None,
            join_nullability: None,
            columns: None,
            external_columns: None,
            local_columns: None,
            pivots: None,
            references: None,
        };
        self.push(scope)
    }

    /// Replaces `old` with `new` and drops what was collected from the old tree.
    // py: optimizer/scope.py::Scope.replace
    pub fn replace(&mut self, ast: &mut Ast, id: ScopeId, old: NodeId, new: NodeId) {
        ast.replace(old, new);
        self[id].clear_cache();
    }

    pub fn collected(&mut self, ast: &Ast, id: ScopeId) -> &Collected {
        let scope = &mut self.list[id.0];
        let expression = scope.expression;
        scope
            .collected
            .get_or_insert_with(|| collect(ast, expression))
    }

    pub fn collected_has_column(&mut self, ast: &Ast, id: ScopeId, column: NodeId) -> bool {
        let scope = &mut self.list[id.0];
        let expression = scope.expression;
        let collected = scope
            .collected
            .get_or_insert_with(|| collect(ast, expression));
        let index = collected.column_index.get_or_insert_with(|| {
            let mut set = NodeSet::with_capacity_and_hasher(
                collected.raw_columns.len() + collected.stars.len(),
                Default::default(),
            );
            set.extend(collected.raw_columns.iter().copied());
            for &star in &collected.stars {
                let kind = ast[star].kind;
                if kind == Kind::Column
                    || (kind == Kind::Pseudocolumn
                        && !ast.text(star, "table").is_empty()
                        && ast[star].meta.get("table_pseudocolumn").truthy())
                {
                    set.insert(star);
                }
            }
            set
        });
        index.contains(&column)
    }

    pub fn ensure_columns(&mut self, ast: &mut Ast, id: ScopeId) -> Res<&[NodeId]> {
        if self.list[id.0].columns.is_some() {
            return Ok(self.list[id.0].columns.as_deref().unwrap_or(&[]));
        }
        let mut columns = self.collected(ast, id).raw_columns.clone();
        let scope = &self[id];
        if !scope.subquery_scopes.is_empty()
            || !scope.udtf_scopes.is_empty()
            || scope
                .derived_table_scopes
                .iter()
                .any(|child| self[*child].can_be_correlated)
        {
            let correlated = scope.derived_table_scopes.iter().copied();
            let children: Vec<ScopeId> = scope
                .subquery_scopes
                .iter()
                .chain(&scope.udtf_scopes)
                .copied()
                .chain(correlated.filter(|child| self[*child].can_be_correlated))
                .collect();
            for child in children {
                columns.extend(self.ensure_external_columns(ast, child)?);
            }
        }
        let expression = self[id].expression;
        let is_query = ast.is(expression, Kind::Query);
        let mut named_selects: Option<FastSet<String>> = None;
        let mut keep = 0;
        for i in 0..columns.len() {
            let column = columns[i];
            if is_scope_column(ast, column, expression, is_query, &mut named_selects)? {
                columns[keep] = column;
                keep += 1;
            }
        }
        columns.truncate(keep);
        Ok(self.list[id.0].columns.insert(columns).as_slice())
    }

    // py: optimizer/scope.py::Scope.columns
    pub fn columns(&mut self, ast: &mut Ast, id: ScopeId) -> Res<Vec<NodeId>> {
        Ok(self.ensure_columns(ast, id)?.to_vec())
    }

    pub fn ensure_selected_sources(
        &mut self,
        ast: &mut Ast,
        id: ScopeId,
    ) -> Res<&Dict<(NodeId, Source)>> {
        if self.list[id.0].selected_sources.is_none() {
            self.ensure_references(ast, id);
            let scope = &mut self.list[id.0];
            let expression = scope.expression;
            let collected = scope
                .collected
                .get_or_insert_with(|| collect(ast, expression));
            let mut result = Dict::default();
            if let Some(references) = scope.references.as_deref() {
                for (name, node) in references {
                    if collected.semi_anti_join_tables.contains(name) {
                        continue;
                    }
                    if result.contains(name) {
                        return Err(SqlglotError::Optimize(format!(
                            "Alias already used: {name}"
                        )));
                    }
                    if let Some(&source) = scope.sources.get(name) {
                        result.set(name, (*node, source));
                    }
                }
            }
            self.list[id.0].selected_sources = Some(result);
        }
        self.list[id.0]
            .selected_sources
            .as_ref()
            .ok_or_else(|| SqlglotError::Optimize("missing selected_sources".to_owned()))
    }

    // py: optimizer/scope.py::Scope.selected_sources
    pub fn selected_sources(&mut self, ast: &mut Ast, id: ScopeId) -> Res<Dict<(NodeId, Source)>> {
        Ok(self.ensure_selected_sources(ast, id)?.clone())
    }

    // py: optimizer/scope.py::Scope.table_argument_sources
    pub fn table_argument_sources(&mut self, ast: &Ast, id: ScopeId) -> Vec<(NodeId, Source)> {
        let scope = &mut self.list[id.0];
        let expression = scope.expression;
        let collected = scope
            .collected
            .get_or_insert_with(|| collect(ast, expression));
        let cte_sources = &scope.cte_sources;
        collected
            .table_arguments
            .iter()
            .map(|(table, cte_name)| {
                let source = cte_name
                    .as_deref()
                    .and_then(|name| cte_sources.get(name).copied());
                (*table, source.unwrap_or(Source::Table(*table)))
            })
            .collect()
    }

    /// References in `SEMI`/`ANTI` joins, excluded from `selected_sources`.
    pub fn semi_anti_sources(&mut self, ast: &Ast, id: ScopeId) -> Vec<(NodeId, Source)> {
        let scope = &mut self.list[id.0];
        let expression = scope.expression;
        let collected = scope
            .collected
            .get_or_insert_with(|| collect(ast, expression));
        if collected.semi_anti_join_tables.is_empty() {
            return Vec::new();
        }
        let collected = &*collected;
        let refs = scope.references.get_or_insert_with(|| {
            collected
                .ordered_sources
                .iter()
                .map(|&expression| reference(ast, expression))
                .collect()
        });
        refs.iter()
            .filter(|(name, _)| collected.semi_anti_join_tables.contains(name))
            .filter_map(|(name, node)| scope.sources.get(name).map(|&source| (*node, source)))
            .collect()
    }

    // py: optimizer/scope.py::Scope.is_null_extended
    pub fn is_null_extended(&mut self, ast: &Ast, id: ScopeId, source_name: &str) -> bool {
        let mut scope = Some(id);
        while let Some(id) = scope {
            let found = &mut self.list[id.0];
            let expression = found.expression;
            let nullability = found
                .join_nullability
                .get_or_insert_with(|| get_join_nullability(ast, expression));
            if let Some(&nullable) = nullability.get(source_name) {
                return nullable;
            }
            scope = found.parent;
        }
        false
    }

    pub fn ensure_references(&mut self, ast: &Ast, id: ScopeId) -> &[(String, NodeId)] {
        let scope = &mut self.list[id.0];
        let expression = scope.expression;
        let collected = scope
            .collected
            .get_or_insert_with(|| collect(ast, expression));
        scope
            .references
            .get_or_insert_with(|| {
                collected
                    .ordered_sources
                    .iter()
                    .map(|&expression| reference(ast, expression))
                    .collect()
            })
            .as_slice()
    }

    // py: optimizer/scope.py::Scope.references
    pub fn references(&mut self, ast: &Ast, id: ScopeId) -> Vec<(String, NodeId)> {
        self.ensure_references(ast, id).to_vec()
    }

    // py: optimizer/scope.py::Scope.external_columns
    pub fn ensure_external_columns(&mut self, ast: &mut Ast, id: ScopeId) -> Res<&[NodeId]> {
        ferrosql_base::helper::maybe_grow(|| {
            if self.list[id.0].external_columns.is_some() {
                return Ok(self.list[id.0].external_columns.as_deref().unwrap_or(&[]));
            }
            let external = if ast.is(self[id].expression, Kind::SetOperation) {
                let [left, right] = self[id].set_operation_scopes[..] else {
                    return Err(SqlglotError::Value(
                        "not enough values to unpack (expected 2)".to_owned(),
                    ));
                };
                let mut columns = self.ensure_external_columns(ast, left)?.to_vec();
                columns.extend(self.ensure_external_columns(ast, right)?);
                columns
            } else {
                self.ensure_references(ast, id);
                self.ensure_columns(ast, id)?;
                let scope = &mut self.list[id.0];
                let expression = scope.expression;
                let collected = scope
                    .collected
                    .get_or_insert_with(|| collect(ast, expression));
                let semi = &collected.semi_anti_join_tables;
                let refs = scope.references.as_deref().unwrap_or(&[]);
                let columns = scope.columns.as_deref().unwrap_or(&[]);
                if refs.len() <= SCANNED {
                    columns
                        .iter()
                        .copied()
                        .filter(|&column| {
                            let table = ast.text(column, "table");
                            !refs.iter().any(|(name, _)| name == table) && !semi.contains(table)
                        })
                        .collect()
                } else {
                    let local: FastSet<&str> = refs.iter().map(|(name, _)| name.as_str()).collect();
                    columns
                        .iter()
                        .copied()
                        .filter(|&column| {
                            let table = ast.text(column, "table");
                            !local.contains(table) && !semi.contains(table)
                        })
                        .collect()
                }
            };
            Ok(self.list[id.0].external_columns.insert(external).as_slice())
        })
    }

    // py: optimizer/scope.py::Scope.external_columns
    pub fn external_columns(&mut self, ast: &mut Ast, id: ScopeId) -> Res<Vec<NodeId>> {
        Ok(self.ensure_external_columns(ast, id)?.to_vec())
    }

    // py: optimizer/scope.py::Scope.local_columns
    pub fn local_columns(&mut self, ast: &mut Ast, id: ScopeId) -> Res<Vec<NodeId>> {
        if let Some(found) = &self[id].local_columns {
            return Ok(found.clone());
        }
        self.ensure_external_columns(ast, id)?;
        self.ensure_columns(ast, id)?;
        let scope = &self.list[id.0];
        let ext = scope.external_columns.as_deref().unwrap_or(&[]);
        let cols = scope.columns.as_deref().unwrap_or(&[]);
        let columns: Vec<NodeId> = if ext.is_empty() {
            cols.to_vec()
        } else {
            let external: NodeSet = ext.iter().copied().collect();
            cols.iter()
                .copied()
                .filter(|column| !external.contains(column))
                .collect()
        };
        Ok(self.list[id.0].local_columns.insert(columns).clone())
    }

    // py: optimizer/scope.py::Scope.unqualified_columns
    pub fn unqualified_columns(&mut self, ast: &mut Ast, id: ScopeId) -> Res<Vec<NodeId>> {
        let columns = self.ensure_columns(ast, id)?;
        Ok(columns
            .iter()
            .copied()
            .filter(|&column| ast.text(column, "table").is_empty())
            .collect())
    }

    // py: optimizer/scope.py::Scope.source_columns
    pub fn source_columns(
        &mut self,
        ast: &mut Ast,
        id: ScopeId,
        source_name: &str,
    ) -> Res<Vec<NodeId>> {
        let columns = self.ensure_columns(ast, id)?;
        Ok(columns
            .iter()
            .copied()
            .filter(|&column| ast.text(column, "table") == source_name)
            .collect())
    }

    pub fn ensure_pivots(&mut self, ast: &Ast, id: ScopeId) -> &[NodeId] {
        self.ensure_references(ast, id);
        let scope = &mut self.list[id.0];
        let references = scope.references.as_deref().unwrap_or(&[]);
        scope
            .pivots
            .get_or_insert_with(|| {
                references
                    .iter()
                    .flat_map(|(_, node)| {
                        ast.get(*node, "pivots")
                            .items()
                            .iter()
                            .filter_map(Value::as_node)
                    })
                    .collect()
            })
            .as_slice()
    }

    // py: optimizer/scope.py::Scope.pivots
    pub fn pivots(&mut self, ast: &Ast, id: ScopeId) -> Vec<NodeId> {
        self.ensure_pivots(ast, id).to_vec()
    }

    // py: optimizer/scope.py::Scope.is_correlated_subquery
    pub fn is_correlated_subquery(&mut self, ast: &mut Ast, id: ScopeId) -> Res<bool> {
        if !self[id].can_be_correlated {
            return Ok(false);
        }
        Ok(!self.ensure_external_columns(ast, id)?.is_empty())
    }

    /// The scopes below `id` and `id` itself, children first.
    // py: optimizer/scope.py::Scope.traverse
    pub fn traverse(&self, id: ScopeId) -> Vec<ScopeId> {
        let mut stack = vec![id];
        let mut result = Vec::new();
        while let Some(id) = stack.pop() {
            result.push(id);
            let scope = &self[id];
            stack.extend(&scope.cte_scopes);
            stack.extend(&scope.set_operation_scopes);
            stack.extend(&scope.table_scopes);
            stack.extend(&scope.subquery_scopes);
        }
        result.reverse();
        result
    }

    // py: optimizer/scope.py::Scope.ref_count
    pub fn ref_count(&mut self, ast: &mut Ast, id: ScopeId) -> Res<HashMap<Source, usize>> {
        let mut counts = HashMap::new();
        for scope in self.traverse(id) {
            self.ensure_selected_sources(ast, scope)?;
            let s = &mut self.list[scope.0];
            if let Some(selected) = s.selected_sources.as_ref() {
                for &(_, (_, source)) in &selected.0 {
                    *counts.entry(source).or_default() += 1;
                }
            }
            let expression = s.expression;
            let collected = s.collected.get_or_insert_with(|| collect(ast, expression));
            let cte_sources = &s.cte_sources;
            for (table, cte_name) in &collected.table_arguments {
                let source = cte_name
                    .as_deref()
                    .and_then(|name| cte_sources.get(name).copied())
                    .unwrap_or(Source::Table(*table));
                *counts.entry(source).or_default() += 1;
            }
            if !collected.semi_anti_join_tables.is_empty()
                && let Some(references) = s.references.as_deref()
            {
                for (name, _) in references {
                    if collected.semi_anti_join_tables.contains(name)
                        && let Some(&source) = s.sources.get(name)
                    {
                        *counts.entry(source).or_default() += 1;
                    }
                }
            }
        }
        Ok(counts)
    }

    // py: optimizer/scope.py::_traverse_scope
    fn traverse_from(&mut self, ast: &mut Ast, id: ScopeId, out: &mut Vec<ScopeId>) -> Res<()> {
        ferrosql_base::helper::maybe_grow(|| {
            let expression = self[id].expression;
            if ast.is(expression, Kind::Select) {
                self.traverse_select(ast, id, out)?;
            } else if ast.is(expression, Kind::SetOperation) {
                self.traverse_ctes(ast, id, out)?;
                return self.traverse_set_operation(ast, id, out);
            } else if ast.is(expression, Kind::Subquery) {
                if self[id].scope_type == ScopeType::Root {
                    self.traverse_select(ast, id, out)?;
                } else {
                    self.traverse_subqueries(ast, id, out)?;
                }
            } else if ast.is(expression, Kind::Table) {
                self.traverse_tables(ast, id, out)?;
            } else if ast.is(expression, Kind::UDTF) {
                self.traverse_udtfs(ast, id, out)?;
            } else if ast.is(expression, Kind::DDL) {
                let body = ast.child(expression, "expression");
                if let Some(body) = body.filter(|body| ast.is(*body, Kind::Query)) {
                    self.traverse_ctes(ast, id, out)?;
                    let child = Scope::new(body, self[id].cte_sources.clone());
                    let child = self.push(child);
                    self.traverse_from(ast, child, out)?;
                }
                return Ok(());
            } else if ast.is(expression, Kind::DML) {
                return self.traverse_dml(ast, id, out);
            } else {
                let sql =
                    Dialect::get_or_raise("")?.generate(ast, expression, Default::default())?;
                crate::log::log(LogSource::ScopeWarning(ast[expression].kind), sql);
                return Ok(());
            }
            out.push(id);
            Ok(())
        })
    }

    fn traverse_dml(&mut self, ast: &mut Ast, id: ScopeId, out: &mut Vec<ScopeId>) -> Res<()> {
        let expression = self[id].expression;
        self.traverse_ctes(ast, id, out)?;
        let mut relations = Vec::new();
        if let Some(from) = ast.child(expression, "from_")
            && ast.is(from, Kind::From)
        {
            relations.extend(ast.child(from, "this"));
        }
        match ast.get(expression, "using") {
            Value::Node(using) => relations.push(*using),
            Value::List(items) => relations.extend(items.iter().filter_map(Value::as_node)),
            _ => {}
        }
        for relation in relations {
            if ast.is(relation, Kind::Table) {
                let child = Scope::new(relation, self[id].cte_sources.clone());
                let child = self.push(child);
                self.traverse_from(ast, child, out)?;
            }
        }
        for query in find_all_in_scope(ast, expression, Kind::Query) {
            let parent = ast[query].parent;
            if parent.is_some_and(|p| ast.is_any(p, &[Kind::CTE, Kind::Subquery])) {
                continue;
            }
            if is_from_or_join(ast, query) {
                if let Some(parent) = parent
                    && ast.is(parent, Kind::Join)
                    && ast[parent]
                        .parent
                        .is_some_and(|p| ast.is_any(p, &[Kind::Subquery, Kind::Table]))
                {
                    continue;
                }
                let child = Scope::new(query, self[id].cte_sources.clone());
                let child = self.push(child);
                self.traverse_from(ast, child, out)?;
            } else {
                let child = self.branch(ast, id, Branch::new(query, ScopeType::Subquery));
                self.traverse_from(ast, child, out)?;
            }
        }
        Ok(())
    }

    // py: optimizer/scope.py::_traverse_select
    fn traverse_select(&mut self, ast: &mut Ast, id: ScopeId, out: &mut Vec<ScopeId>) -> Res<()> {
        self.traverse_ctes(ast, id, out)?;
        self.traverse_tables(ast, id, out)?;
        self.traverse_subqueries(ast, id, out)
    }

    /// Traverses a child and returns the last scope it visited.
    fn traverse_child(
        &mut self,
        ast: &mut Ast,
        child: ScopeId,
        out: &mut Vec<ScopeId>,
    ) -> Res<Option<ScopeId>> {
        ferrosql_base::helper::maybe_grow(|| {
            let before = out.len();
            self.traverse_from(ast, child, out)?;
            Ok(out[before..].last().copied())
        })
    }

    // py: optimizer/scope.py::_traverse_set_operation
    fn traverse_set_operation(
        &mut self,
        ast: &mut Ast,
        root: ScopeId,
        out: &mut Vec<ScopeId>,
    ) -> Res<()> {
        let mut prev_scope: Option<ScopeId> = None;
        let mut set_op_scope_stack = vec![root];
        let set_op = self[root].expression;
        let operand = |ast: &Ast, id: NodeId, key: &str| {
            ast.child(id, key)
                .ok_or_else(|| SqlglotError::Value("set operation without operand".to_owned()))
        };
        let mut expression_stack = vec![
            operand(ast, set_op, "expression")?,
            operand(ast, set_op, "this")?,
        ];
        let mut by_name_col_map: Option<HashMap<String, String>> = None;
        while let Some(expression) = expression_stack.pop() {
            let Some(&set_op_scope) = set_op_scope_stack.last() else {
                break;
            };
            let mut outer = self[set_op_scope].outer_columns.clone();
            let set_op_expr = self[set_op_scope].expression;
            if !outer.is_empty()
                && prev_scope.is_some()
                && ast.is(set_op_expr, Kind::SetOperation)
                && ast.get(set_op_expr, "by_name").truthy()
            {
                if by_name_col_map.is_none() {
                    let names = ast.named_selects(set_op).map_err(expr_error)?;
                    by_name_col_map = Some(match names.iter().any(|name| name == "*") {
                        true => HashMap::new(),
                        false => names
                            .into_iter()
                            .zip(self[root].outer_columns.iter().cloned())
                            .collect(),
                    });
                }
                if let Some(map) = by_name_col_map.as_ref().filter(|map| !map.is_empty()) {
                    let arm = ast.unnest(expression);
                    let names = match ast.is(arm, Kind::Query) {
                        true => ast.named_selects(arm).map_err(expr_error)?,
                        false => Vec::new(),
                    };
                    outer = names
                        .iter()
                        .map(|name| map.get(name).cloned().unwrap_or_default())
                        .collect();
                }
            }
            let mut branch = Branch::new(expression, ScopeType::SetOperation);
            branch.outer_columns = outer;
            let new_scope = self.branch(ast, set_op_scope, branch);
            let inner = self[new_scope].expression;
            if prev_scope.is_none() && ast.is(inner, Kind::SetOperation) {
                self.traverse_ctes(ast, new_scope, out)?;
                set_op_scope_stack.push(new_scope);
                expression_stack.push(operand(ast, inner, "expression")?);
                expression_stack.push(operand(ast, inner, "this")?);
                continue;
            }
            let Some(branch_scope) = self.traverse_child(ast, new_scope, out)? else {
                return Err(SqlglotError::Optimize(
                    "Cannot build a scope for set operation operand".to_owned(),
                ));
            };
            if let Some(prev) = prev_scope {
                set_op_scope_stack.pop();
                self[set_op_scope].set_operation_scopes = vec![prev, branch_scope];
                prev_scope = Some(set_op_scope);
                out.push(set_op_scope);
            } else {
                prev_scope = Some(branch_scope);
            }
        }
        Ok(())
    }

    // py: optimizer/scope.py::_traverse_ctes
    fn traverse_ctes(&mut self, ast: &mut Ast, id: ScopeId, out: &mut Vec<ScopeId>) -> Res<()> {
        let cte_count = self.collected(ast, id).ctes.len();
        if cte_count == 0 {
            return Ok(());
        }
        let mut sources = Dict::default();
        for i in 0..cte_count {
            let Some(cte) = self.list[id.0].collected.as_ref().map(|c| c.ctes[i]) else {
                break;
            };
            let cte_name = ast.alias(cte).to_owned();
            let expression = self[id].expression;
            let recursive = ast
                .child(expression, "with_")
                .is_some_and(|with| ast.recursive(with));
            let body = ast
                .child(cte, "this")
                .ok_or_else(|| SqlglotError::Value("CTE without a query".to_owned()))?;
            if recursive
                && ast.is(body, Kind::SetOperation)
                && let Some(first) = ast.child(body, "this")
            {
                let child = self.branch(ast, id, Branch::new(first, ScopeType::Cte));
                sources.set(&cte_name, Source::Scope(child));
            }
            let mut branch = Branch::new(body, ScopeType::Cte);
            branch.cte_sources = Some(&sources);
            branch.outer_columns = owned(ast.alias_column_names(cte));
            let child = self.branch(ast, id, branch);
            if let Some(last) = self.traverse_child(ast, child, out)? {
                sources.set(&cte_name, Source::Scope(last));
                self[id].cte_scopes.push(last);
            }
        }
        self[id].sources.update(&sources);
        self[id].cte_sources.merge_from(sources);
        Ok(())
    }

    // py: optimizer/scope.py::_traverse_tables
    fn traverse_tables(&mut self, ast: &mut Ast, id: ScopeId, out: &mut Vec<ScopeId>) -> Res<()> {
        let mut sources: Dict<Source> = Dict::default();
        let root = self[id].expression;
        let mut expressions = Vec::new();
        if let Some(from) = ast.child(root, "from_") {
            expressions.extend(ast.child(from, "this"));
        }
        for item in ast.get(root, "joins").items() {
            if let Some(join) = item.as_node() {
                expressions.extend(ast.child(join, "this"));
            }
        }
        if ast.is_any(root, &[Kind::Table, Kind::Subquery]) {
            expressions.push(root);
        }
        expressions.extend(
            ast.get(root, "laterals")
                .items()
                .iter()
                .filter_map(Value::as_node),
        );
        let push_joined = |ast: &Ast, node: NodeId, out: &mut Vec<NodeId>| {
            for item in ast.get(node, "joins").items() {
                if let Some(join) = item.as_node() {
                    out.extend(ast.child(join, "this"));
                }
            }
        };
        let mut at = 0;
        while at < expressions.len() {
            let mut expression = expressions[at];
            at += 1;
            if ast.is(expression, Kind::Final) {
                let Some(this) = ast.child(expression, "this") else {
                    continue;
                };
                expression = this;
            }
            if ast.is(expression, Kind::Table) && expression != root {
                push_joined(ast, expression, &mut expressions);
            }
            let node = expression;
            if ast.is(expression, Kind::Table) {
                let this = ast.child(expression, "this");
                if let Some(search) = this.filter(|this| ast.is(*this, Kind::VectorSearch)) {
                    expression = search;
                } else {
                    let table_name = ast.name(expression);
                    let source_name = ast.alias_or_name(expression);
                    let known = self[id].sources.get(table_name).copied();
                    if let Some(known) = known.filter(|_| ast.text(expression, "db").is_empty()) {
                        sources.set(source_name, known);
                        if let Some(pivot) = ast
                            .get(expression, "pivots")
                            .items()
                            .last()
                            .and_then(Value::as_node)
                        {
                            sources.set(ast.alias(pivot), Source::Table(expression));
                        }
                    } else if sources.contains(source_name) {
                        let name = find_new_name(&sources, table_name);
                        sources.set(&name, Source::Table(expression));
                    } else {
                        sources.set(source_name, Source::Table(expression));
                    }
                    continue;
                }
            }
            if !ast.is(expression, Kind::DerivedTable) {
                continue;
            }
            let is_udtf = ast.is(expression, Kind::UDTF);
            let scope_type = if is_udtf {
                ScopeType::Udtf
            } else if is_derived_table(ast, expression) {
                if node != root {
                    push_joined(ast, node, &mut expressions);
                }
                ScopeType::DerivedTable
            } else {
                expressions.extend(ast.child(node, "this"));
                if node != root {
                    push_joined(ast, node, &mut expressions);
                }
                continue;
            };
            let mut branch = Branch::new(expression, scope_type);
            branch.lateral_sources = is_udtf.then_some(&sources);
            branch.outer_columns = owned(ast.alias_column_names(node));
            let child = self.branch(ast, id, branch);
            let before = out.len();
            self.traverse_from(ast, child, out)?;
            let alias = get_source_alias(ast, node);
            for &child in &out[before..] {
                sources.set(alias, Source::Scope(child));
            }
            if let Some(&last) = out[before..].last() {
                match is_udtf {
                    true => self[id].udtf_scopes.push(last),
                    false => self[id].derived_table_scopes.push(last),
                }
                self[id].table_scopes.push(last);
            }
        }
        self[id].sources.merge_from(sources);
        Ok(())
    }

    // py: optimizer/scope.py::_traverse_subqueries
    fn traverse_subqueries(
        &mut self,
        ast: &mut Ast,
        id: ScopeId,
        out: &mut Vec<ScopeId>,
    ) -> Res<()> {
        let count = self.collected(ast, id).subqueries.len();
        for i in 0..count {
            let Some(subquery) = self.list[id.0].collected.as_ref().map(|c| c.subqueries[i]) else {
                break;
            };
            let child = self.branch(ast, id, Branch::new(subquery, ScopeType::Subquery));
            if let Some(top) = self.traverse_child(ast, child, out)? {
                self[id].subquery_scopes.push(top);
            }
        }
        Ok(())
    }

    // py: optimizer/scope.py::_traverse_udtfs
    fn traverse_udtfs(&mut self, ast: &mut Ast, id: ScopeId, out: &mut Vec<ScopeId>) -> Res<()> {
        let root = self[id].expression;
        let udtf_expressions = if ast.is(root, Kind::Unnest) {
            nodes(ast, root, "expressions")
        } else if ast.is(root, Kind::Lateral) {
            ast.child(root, "this").into_iter().collect()
        } else {
            Vec::new()
        };
        let mut sources = Dict::default();
        for expression in udtf_expressions {
            if !ast.is(expression, Kind::Subquery) {
                continue;
            }
            let mut branch = Branch::new(expression, ScopeType::Subquery);
            branch.outer_columns = owned(ast.alias_column_names(expression));
            let child = self.branch(ast, id, branch);
            let before = out.len();
            self.traverse_from(ast, child, out)?;
            let alias = get_source_alias(ast, expression);
            for &child in &out[before..] {
                sources.set(alias, Source::Scope(child));
            }
            if let Some(&top) = out[before..].last() {
                self[id].subquery_scopes.push(top);
            }
        }
        self.traverse_subqueries(ast, id, out)?;
        self[id].sources.merge_from(sources);
        Ok(())
    }
}

struct Branch<'a> {
    expression: NodeId,
    scope_type: ScopeType,
    sources: Option<&'a Dict<Source>>,
    cte_sources: Option<&'a Dict<Source>>,
    lateral_sources: Option<&'a Dict<Source>>,
    outer_columns: Vec<String>,
}

impl Branch<'_> {
    fn new(expression: NodeId, scope_type: ScopeType) -> Self {
        Self {
            expression,
            scope_type,
            sources: None,
            cte_sources: None,
            lateral_sources: None,
            outer_columns: Vec::new(),
        }
    }
}

fn owned(names: Vec<&str>) -> Vec<String> {
    names.into_iter().map(str::to_owned).collect()
}

pub fn expr_error(error: ExprError) -> SqlglotError {
    SqlglotError::Value(error.to_string())
}

// py: helper.py::find_new_name
pub fn find_new_name<V: Clone>(taken: &Dict<V>, base: &str) -> String {
    if !taken.contains(base) {
        return base.to_owned();
    }
    let mut i = 2;
    loop {
        let name = format!("{base}_{i}");
        if !taken.contains(&name) {
            return name;
        }
        i += 1;
    }
}

fn collectible_lut() -> &'static [bool; KIND_INFO.len()] {
    static LUT: OnceLock<[bool; KIND_INFO.len()]> = OnceLock::new();
    LUT.get_or_init(|| {
        let collectible = [
            Kind::Column,
            Kind::Dot,
            Kind::Table,
            Kind::Query,
            Kind::UDTF,
            Kind::CTE,
            Kind::Star,
            Kind::TableColumn,
            Kind::JoinHint,
            Kind::Comprehension,
        ];
        let mut lut = [false; KIND_INFO.len()];
        for info in &KIND_INFO {
            lut[info.kind as usize] = collectible.iter().any(|&k| info.kind.is_subclass(k));
        }
        lut
    })
}

const WALK_CTE_OR_QUERY: u8 = 1;
const WALK_UDTF: u8 = 2;
const WALK_SUBQUERY_OR_UDTF: u8 = 4;
const WALK_PRIMITIVE: u8 = 8;

fn walk_flags_lut() -> &'static [u8; KIND_INFO.len()] {
    static LUT: OnceLock<[u8; KIND_INFO.len()]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut lut = [0u8; KIND_INFO.len()];
        for info in &KIND_INFO {
            let mut flags = 0u8;
            if info.kind.is_subclass(Kind::CTE) || info.kind.is_subclass(Kind::Query) {
                flags |= WALK_CTE_OR_QUERY;
            }
            if info.kind.is_subclass(Kind::UDTF) {
                flags |= WALK_UDTF | WALK_SUBQUERY_OR_UDTF;
            } else if info.kind.is_subclass(Kind::Subquery) {
                flags |= WALK_SUBQUERY_OR_UDTF;
            }
            if info.is_primitive {
                flags |= WALK_PRIMITIVE;
            }
            lut[info.kind as usize] = flags;
        }
        lut
    })
}

// py: optimizer/scope.py::Scope._collect
fn collect(ast: &Ast, root: NodeId) -> Collected {
    let mut found = Collected::default();
    let inner_query = ast.is(root, Kind::Subquery).then(|| ast.unnest(root));
    let collectible = collectible_lut();
    walk_scope_visit(ast, root, false, &|_| false, &mut |node| {
        if node == root || !collectible[ast[node].kind as usize] {
            return true;
        }
        let kind = ast[node].kind;
        let parent = ast[node].parent;
        let parent_is = |kind| parent.is_some_and(|parent| ast.is(parent, kind));
        let mut semi = false;
        if kind.is_subclass(Kind::Dot) && ast.is_star(node) {
            found.stars.push(node);
        } else if kind == Kind::Column
            || (kind == Kind::Pseudocolumn
                && !ast.text(node, "table").is_empty()
                && ast[node].meta.get("table_pseudocolumn").truthy())
        {
            if ast
                .child(node, "this")
                .is_some_and(|this| ast.is(this, Kind::Star))
            {
                found.stars.push(node);
            } else {
                found.raw_columns.push(node);
            }
        } else if ast.is(node, Kind::Table) && !parent_is(Kind::JoinHint) {
            semi = is_semi_or_anti_join_rhs(ast, node);
            found.tables.push(node);
            if parent_is(Kind::TableArgument) {
                let name = ast.text(node, "db").is_empty();
                let name = name.then(|| ast.name(node).to_owned());
                found.table_arguments.push((node, name));
            } else {
                found.ordered_sources.push(node);
            }
        } else if ast.is(node, Kind::JoinHint) {
            found.join_hints.push(node);
        } else if kind == Kind::Lateral
            || (ast.is(node, Kind::UDTF) && (parent_is(Kind::From) || parent_is(Kind::Join)))
        {
            semi = is_semi_or_anti_join_rhs(ast, node);
            found.udtfs.push(node);
            found.ordered_sources.push(node);
        } else if ast.is(node, Kind::CTE) {
            found.ctes.push(node);
        } else if is_derived_table(ast, node) && is_from_or_join(ast, node) {
            semi = is_semi_or_anti_join_rhs(ast, node);
            found.derived_tables.push(node);
            found.ordered_sources.push(node);
        } else if is_unwrapped_query(ast, node)
            && !is_from_or_join(ast, node)
            && Some(node) != inner_query
        {
            found.subqueries.push(node);
        } else if ast.is(node, Kind::TableColumn) {
            found.table_columns.push(node);
        } else if ast.is(node, Kind::Comprehension) {
            found.comprehensions.push(node);
        } else if ast.is(node, Kind::Star)
            && (ast.get(node, "except_").truthy() || !parent_is(Kind::Count))
        {
            found.scans_all_subscope_columns = true;
        }
        if semi {
            found
                .semi_anti_join_tables
                .insert(ast.alias_or_name(node).to_owned());
        }
        true
    });
    found
}

fn is_scope_column(
    ast: &mut Ast,
    column: NodeId,
    expression: NodeId,
    is_query: bool,
    named_selects: &mut Option<FastSet<String>>,
) -> Res<bool> {
    // Star RENAME sources are column labels, not references
    if ast[column].parent.is_some_and(|parent| {
        ast.is(parent, Kind::Alias) && ast[parent].arg_key.as_deref() == Some("rename")
    }) {
        return Ok(false);
    }
    let ancestor = ast.find_ancestor(
        column,
        &[
            Kind::Select,
            Kind::Qualify,
            Kind::Order,
            Kind::Cluster,
            Kind::Having,
            Kind::Hint,
            Kind::Table,
            Kind::Star,
            Kind::Distinct,
        ],
    );
    let Some(ancestor) = ancestor else {
        return Ok(true);
    };
    if !ast.text(column, "table").is_empty() || ast.is(ancestor, Kind::Select) {
        return Ok(true);
    }
    if ast.is(ancestor, Kind::Table)
        && !ast
            .child(ancestor, "this")
            .is_some_and(|this| ast.is(this, Kind::Func))
    {
        return Ok(true);
    }
    if ast.is_any(ancestor, &[Kind::Order, Kind::Cluster, Kind::Distinct]) {
        let parent = ast[ancestor].parent;
        if parent.is_some_and(|p| ast.is_any(p, &[Kind::Window, Kind::WithinGroup]))
            || !parent.is_some_and(|p| ast.is(p, Kind::Select))
        {
            return Ok(true);
        }
        let selects = match named_selects {
            Some(set) => set,
            None => {
                let set: FastSet<String> = match is_query {
                    true => ast
                        .named_selects(expression)
                        .map_err(expr_error)?
                        .into_iter()
                        .collect(),
                    false => FastSet::default(),
                };
                named_selects.insert(set)
            }
        };
        if !selects.contains(ast.name(column)) {
            return Ok(true);
        }
    }
    Ok(ast.is(ancestor, Kind::Star) && ast[column].arg_key.as_deref() != Some("except_"))
}

fn reference(ast: &Ast, expression: NodeId) -> (String, NodeId) {
    if ast.is(expression, Kind::Table) {
        return (ast.alias_or_name(expression).to_owned(), expression);
    }
    let node = match ast.get(expression, "pivots").truthy() {
        true => expression,
        false => ast.unnest(expression),
    };
    (get_source_alias(ast, expression).to_owned(), node)
}

// py: optimizer/scope.py::Scope.references
pub fn source_names(ast: &Ast, expression: NodeId) -> Vec<String> {
    collect(ast, expression)
        .ordered_sources
        .into_iter()
        .map(|source| reference(ast, source).0)
        .collect()
}

// py: optimizer/scope.py::_is_derived_table
pub fn is_derived_table(ast: &Ast, id: NodeId) -> bool {
    ast.is(id, Kind::Subquery)
        && (!ast.alias(id).is_empty()
            || ast.get(id, "pivots").truthy()
            || ast
                .child(id, "this")
                .is_some_and(|this| is_unwrapped_query(ast, this)))
}

// py: optimizer/scope.py::_get_join_nullability
fn get_join_nullability(ast: &Ast, expression: NodeId) -> FastMap<String, bool> {
    let mut sources = FastMap::default();
    let mut stack = vec![(expression, false)];
    while let Some((node, mut nullable)) = stack.pop() {
        for item in ast.get(node, "laterals").items() {
            if let Some(lateral) = item.as_node() {
                stack.push((lateral, nullable));
            }
        }
        for item in ast.get(node, "joins").items().iter().rev() {
            let Some(join) = item.as_node() else {
                continue;
            };
            let is_positional = ast.text(join, "method").eq_ignore_ascii_case("POSITIONAL");
            let side = if is_positional {
                "FULL"
            } else if ast.is_semi_or_anti_join(join) {
                ""
            } else {
                ast.text(join, "side")
            };
            let is_left = side.eq_ignore_ascii_case("LEFT");
            let is_right = side.eq_ignore_ascii_case("RIGHT");
            let is_full = side.eq_ignore_ascii_case("FULL");
            if let Some(this) = ast.child(join, "this") {
                stack.push((this, nullable || is_left || is_full));
            }
            nullable = nullable || is_right || is_full;
        }
        if ast.is(node, Kind::Select) {
            if let Some(from) = ast.child(node, "from_") {
                stack.extend(ast.child(from, "this").map(|this| (this, nullable)));
            }
        } else if ast.is(node, Kind::Final)
            || (ast.is(node, Kind::Subquery) && !is_derived_table(ast, node))
        {
            stack.extend(ast.child(node, "this").map(|this| (this, nullable)));
        } else if node != expression || ast.is_any(node, &[Kind::Table, Kind::Subquery]) {
            if ast.is(node, Kind::Lateral) {
                nullable = nullable
                    || ast.get(node, "outer").truthy()
                    || *ast.get(node, "cross_apply") == Value::Bool(false);
            }
            let name = match ast.is(node, Kind::Table) {
                true => ast.alias_or_name(node),
                false => get_source_alias(ast, node),
            };
            sources.insert(name.to_owned(), nullable);
            for item in ast.get(node, "pivots").items() {
                if let Some(pivot) = item.as_node() {
                    sources.insert(ast.alias_or_name(pivot).to_owned(), nullable);
                }
            }
        }
    }
    sources
}

// py: optimizer/scope.py::_is_from_or_join
pub fn is_from_or_join(ast: &Ast, id: NodeId) -> bool {
    let mut parent = ast[id].parent;
    while let Some(node) = parent.filter(|node| ast[*node].kind == Kind::Subquery) {
        parent = ast[node].parent;
    }
    parent.is_some_and(|node| matches!(ast[node].kind, Kind::From | Kind::Join))
}

// py: optimizer/scope.py::_is_semi_or_anti_join_rhs
fn is_semi_or_anti_join_rhs(ast: &Ast, node: NodeId) -> bool {
    ast[node]
        .parent
        .is_some_and(|parent| ast.is(parent, Kind::Join) && ast.is_semi_or_anti_join(parent))
}

// py: optimizer/scope.py::_get_source_alias
pub fn get_source_alias(ast: &Ast, expression: NodeId) -> &str {
    let name = ast.alias(expression);
    if name.is_empty()
        && let Some(alias) = ast.child(expression, "alias")
        && ast.is(alias, Kind::TableAlias)
        && let [column] = ast.get(alias, "columns").items()
        && let Some(column) = column.as_node()
    {
        return ast.name(column);
    }
    name
}

/// The nodes of the scope rooted at `expression`, without those of child scopes.
// py: optimizer/scope.py::walk_in_scope
pub fn walk_in_scope(ast: &Ast, expression: NodeId) -> Vec<NodeId> {
    walk_in_scope_pruned(ast, expression, &|_| false)
}

/// `walk_in_scope(expression, prune)`: the children of a pruned node are left out.
pub fn walk_in_scope_pruned(
    ast: &Ast,
    expression: NodeId,
    prune: &dyn Fn(NodeId) -> bool,
) -> Vec<NodeId> {
    walk_scope(ast, expression, false, prune)
}

// py: optimizer/scope.py::walk_in_scope
fn walk_scope_visit(
    ast: &Ast,
    expression: NodeId,
    include_udtfs: bool,
    prune: &dyn Fn(NodeId) -> bool,
    visit: &mut impl FnMut(NodeId) -> bool,
) -> bool {
    ferrosql_base::helper::maybe_grow(|| {
        if !visit(expression) {
            return false;
        }
        if prune(expression) {
            return true;
        }
        let mut children = ast.iter_expressions(expression);
        let Some(first) = children.next() else {
            return true;
        };
        let mut stack = Vec::with_capacity(16);
        stack.push(first);
        children.for_each(|child| stack.push(child));
        stack.reverse();
        let walk_flags = walk_flags_lut();
        while let Some(node) = stack.pop() {
            if !visit(node) {
                return false;
            }
            let flags = walk_flags[ast[node].kind as usize];
            let parent = ast[node].parent;
            let parent_is = |kind| parent.is_some_and(|parent| ast.is(parent, kind));
            if flags & WALK_CTE_OR_QUERY != 0
                && (ast.is(node, Kind::CTE)
                    || ((parent_is(Kind::From) || parent_is(Kind::Join))
                        && is_derived_table(ast, node))
                    || parent_is(Kind::Lateral)
                    || (parent.is_some_and(|parent| {
                        ast.is(parent, Kind::Unnest) && is_from_or_join(ast, parent)
                    }))
                    || is_unwrapped_query(ast, node))
            {
                if flags & WALK_SUBQUERY_OR_UDTF != 0 {
                    for key in ["joins", "laterals", "pivots"] {
                        for item in ast.get(node, key).items() {
                            if let Some(arg) = item.as_node()
                                && !walk_scope_visit(ast, arg, include_udtfs, &|_| false, visit)
                            {
                                return false;
                            }
                        }
                    }
                }
                continue;
            }
            if !include_udtfs
                && flags & WALK_UDTF != 0
                && (ast[node].kind == Kind::Lateral
                    || parent_is(Kind::From)
                    || parent_is(Kind::Join)
                    || (ast.is(node, Kind::VectorSearch) && parent_is(Kind::Table)))
            {
                continue;
            }
            if prune(node) || flags & WALK_PRIMITIVE != 0 {
                continue;
            }
            let from = stack.len();
            // `for_each` folds the flattened args, which `extend` steps through one `next` at a time
            ast.iter_expressions(node)
                .for_each(|child| stack.push(child));
            stack[from..].reverse();
        }
        true
    })
}

// py: optimizer/scope.py::walk_in_scope
pub(crate) fn walk_scope(
    ast: &Ast,
    expression: NodeId,
    include_udtfs: bool,
    prune: &dyn Fn(NodeId) -> bool,
) -> Vec<NodeId> {
    let mut found = Vec::with_capacity(32);
    walk_scope_visit(ast, expression, include_udtfs, prune, &mut |node| {
        found.push(node);
        true
    });
    found
}

// py: optimizer/scope.py::find_all_in_scope
pub fn find_all_in_scope(ast: &Ast, expression: NodeId, kind: Kind) -> Vec<NodeId> {
    let mut found = Vec::new();
    walk_scope_visit(ast, expression, false, &|_| false, &mut |node| {
        if ast.is(node, kind) {
            found.push(node);
        }
        true
    });
    found
}

// py: optimizer/scope.py::find_in_scope
pub fn find_in_scope(ast: &Ast, expression: NodeId, kind: Kind) -> Option<NodeId> {
    let mut found = None;
    walk_scope_visit(ast, expression, false, &|_| false, &mut |node| {
        if ast.is(node, kind) {
            found = Some(node);
            return false;
        }
        true
    });
    found
}

/// Every scope of `expression`, children first and the root last.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::scope::{build_scope, traverse_scope};
///
/// let dialect = Dialect::get_or_raise("")?;
/// let sql = "SELECT a FROM (SELECT a FROM t) AS s";
/// let (mut ast, root) = dialect.parse_one(sql, Default::default())?;
/// let (scopes, order) = traverse_scope(&mut ast, root)?;
/// assert_eq!(order.len(), 2);
/// assert_eq!(scopes[order[1]].expression, root);
/// let (mut scopes, top) = build_scope(&mut ast, root)?.ok_or("no scope")?;
/// assert_eq!(scopes.columns(&mut ast, top)?.len(), 1);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/scope.py::traverse_scope
pub fn traverse_scope(ast: &mut Ast, expression: NodeId) -> Res<(Scopes, Vec<ScopeId>)> {
    let mut scopes = Scopes::default();
    let mut order = Vec::new();
    if ast.is_any(expression, &[Kind::Query, Kind::DDL, Kind::DML]) {
        let root = scopes.push(Scope::new(expression, Dict::default()));
        scopes.traverse_from(ast, root, &mut order)?;
    }
    Ok((scopes, order))
}

// py: optimizer/scope.py::build_scope
pub fn build_scope(ast: &mut Ast, expression: NodeId) -> Res<Option<(Scopes, ScopeId)>> {
    let (scopes, order) = traverse_scope(ast, expression)?;
    Ok(order.last().map(|&root| (scopes, root)))
}
