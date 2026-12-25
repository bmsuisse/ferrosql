//! `sqlglot/diff.py`: the Change Distiller edit script between two trees of one arena.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::rc::Rc;

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::generator::{Generator, GeneratorOptions};

// py: diff.py::Insert, Remove, Move, Update, Keep
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Insert(NodeId),
    Remove(NodeId),
    Move { source: NodeId, target: NodeId },
    Update { source: NodeId, target: NodeId },
    Keep { source: NodeId, target: NodeId },
}

#[derive(Debug)]
#[non_exhaustive]
pub enum DiffError {
    /// Python's `KeyError`: a pre-matched node which is not part of its tree.
    UnknownNode,
    Sql(SqlglotError),
}

impl fmt::Display for DiffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiffError::UnknownNode => f.write_str("matched node is not part of the tree"),
            DiffError::Sql(error) => error.fmt(f),
        }
    }
}

impl Error for DiffError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            DiffError::Sql(error) => Some(error),
            DiffError::UnknownNode => None,
        }
    }
}

impl From<SqlglotError> for DiffError {
    fn from(error: SqlglotError) -> Self {
        DiffError::Sql(error)
    }
}

/// The keyword arguments of `ChangeDistiller.__init__`.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct DiffOptions<'a> {
    pub f: f64,
    pub t: f64,
    pub dialect: &'a str,
}

impl Default for DiffOptions<'_> {
    fn default() -> Self {
        Self {
            f: 0.6,
            t: 0.6,
            dialect: "",
        }
    }
}

/// The edits which turn `source` into `target`. Their nodes live in `ast`, which may have grown:
/// trees which share nodes are copied first.
// py: diff.py::diff
pub fn diff(
    ast: &mut Ast,
    mut source: NodeId,
    mut target: NodeId,
    matchings: &[(NodeId, NodeId)],
    delta_only: bool,
    options: DiffOptions,
) -> Result<Vec<Edit>, DiffError> {
    let mut matchings = matchings.to_vec();
    let source_nodes: Vec<NodeId> = ast.walk(source, true).collect();
    let target_nodes: Vec<NodeId> = ast.walk(target, true).collect();
    let source_ids: HashSet<NodeId> = source_nodes.iter().copied().collect();
    let target_ids: HashSet<NodeId> = target_nodes.iter().copied().collect();

    let copy = source_nodes.len() != source_ids.len()
        || target_nodes.len() != target_ids.len()
        || !source_ids.is_disjoint(&target_ids);

    if copy {
        source = ast.copy(source);
        target = ast.copy(target);
        if !matchings.is_empty() {
            let source_mapping = compute_node_mappings(ast, &source_nodes, source);
            let target_mapping = compute_node_mappings(ast, &target_nodes, target);
            for (s, t) in &mut matchings {
                *s = *source_mapping.get(s).ok_or(DiffError::UnknownNode)?;
                *t = *target_mapping.get(t).ok_or(DiffError::UnknownNode)?;
            }
        }
    }

    let mut generator_options = GeneratorOptions::default();
    generator_options.comments = false;
    let dialect = Dialect::get_or_raise(options.dialect)?;
    let generator = Generator::new(dialect, generator_options, std::mem::take(ast))?;
    let mut distiller = ChangeDistiller::new(generator, options.f, options.t);
    let edit_script = distiller.diff(source, target, &matchings, delta_only);
    *ast = distiller.generator.ast;
    edit_script
}

// py: diff.py::diff (compute_node_mappings)
fn compute_node_mappings(
    ast: &Ast,
    old_nodes: &[NodeId],
    new_root: NodeId,
) -> HashMap<NodeId, NodeId> {
    let new_nodes: Vec<NodeId> = ast.walk(new_root, true).collect();
    let pairs = old_nodes.iter().rev().zip(new_nodes.iter().rev());
    pairs.map(|(old, new)| (*old, *new)).collect()
}

fn is_updatable(ast: &Ast, id: NodeId) -> bool {
    // py: diff.py::UPDATABLE_EXPRESSION_TYPES
    ast.is_any(
        id,
        &[
            Kind::Alias,
            Kind::Boolean,
            Kind::Column,
            Kind::DataType,
            Kind::Lambda,
            Kind::Literal,
            Kind::Table,
            Kind::Window,
        ],
    )
}

// py: diff.py::IGNORED_LEAF_EXPRESSION_TYPES
fn is_ignored_leaf(ast: &Ast, id: NodeId) -> bool {
    ast.is(id, Kind::Identifier)
}

/// The nodes of one tree in `bfs` order, without the ignored leaves.
struct NodeIndex {
    order: Vec<NodeId>,
    members: HashSet<NodeId>,
}

impl NodeIndex {
    fn new(ast: &Ast, root: NodeId) -> Self {
        let order: Vec<NodeId> = ast
            .bfs(root)
            .filter(|id| !is_ignored_leaf(ast, *id))
            .collect();
        let members = order.iter().copied().collect();
        Self { order, members }
    }
}

type Histogram = HashMap<(char, char), usize>;

// py: diff.py::ChangeDistiller
struct ChangeDistiller {
    f: f64,
    t: f64,
    /// Holds the arena of both trees.
    generator: Generator,
    unmatched_source_nodes: HashSet<NodeId>,
    unmatched_target_nodes: HashSet<NodeId>,
    bigram_histo_cache: HashMap<NodeId, Rc<Histogram>>,
}

impl ChangeDistiller {
    // py: diff.py::ChangeDistiller.__init__
    fn new(generator: Generator, f: f64, t: f64) -> Self {
        Self {
            f,
            t,
            generator,
            unmatched_source_nodes: HashSet::new(),
            unmatched_target_nodes: HashSet::new(),
            bigram_histo_cache: HashMap::new(),
        }
    }

    // py: diff.py::ChangeDistiller.diff
    fn diff(
        &mut self,
        source: NodeId,
        target: NodeId,
        matchings: &[(NodeId, NodeId)],
        delta_only: bool,
    ) -> Result<Vec<Edit>, DiffError> {
        let pre_matched_nodes: HashMap<NodeId, NodeId> = matchings.iter().copied().collect();
        let pre_matched_targets: HashSet<NodeId> = pre_matched_nodes.values().copied().collect();

        let source_index = NodeIndex::new(&self.generator.ast, source);
        let target_index = NodeIndex::new(&self.generator.ast, target);
        self.unmatched_source_nodes = source_index
            .order
            .iter()
            .filter(|id| !pre_matched_nodes.contains_key(id))
            .copied()
            .collect();
        self.unmatched_target_nodes = target_index
            .order
            .iter()
            .filter(|id| !pre_matched_targets.contains(id))
            .copied()
            .collect();

        let mut matching_set = self.compute_matching_set(source, target)?;
        matching_set.extend(pre_matched_nodes);
        self.generate_edit_script(&source_index, &target_index, &matching_set, delta_only)
    }

    // py: diff.py::ChangeDistiller._generate_edit_script
    fn generate_edit_script(
        &self,
        source_index: &NodeIndex,
        target_index: &NodeIndex,
        matchings: &HashMap<NodeId, NodeId>,
        delta_only: bool,
    ) -> Result<Vec<Edit>, DiffError> {
        let ast = &self.generator.ast;
        let mut edit_script = Vec::new();

        let removed = source_index.order.iter();
        let removed = removed.filter(|id| self.unmatched_source_nodes.contains(id));
        edit_script.extend(removed.map(|id| Edit::Remove(*id)));
        let inserted = target_index.order.iter();
        let inserted = inserted.filter(|id| self.unmatched_target_nodes.contains(id));
        edit_script.extend(inserted.map(|id| Edit::Insert(*id)));

        for &source in &source_index.order {
            let Some(&target) = matchings.get(&source) else {
                continue;
            };
            if !target_index.members.contains(&target) {
                return Err(DiffError::UnknownNode);
            }

            let identical_nodes = ast.eq(source, target);

            if !is_updatable(ast, source) || identical_nodes {
                if identical_nodes {
                    let moved = match (ast[source].parent, ast[target].parent) {
                        (None, None) => false,
                        (Some(source_parent), Some(target_parent)) => {
                            matchings.get(&source_parent) != Some(&target_parent)
                        }
                        _ => true,
                    };
                    if moved {
                        edit_script.push(Edit::Move { source, target });
                    }
                } else {
                    self.generate_move_edits(
                        source,
                        target,
                        source_index,
                        matchings,
                        &mut edit_script,
                    )?;
                }

                if !same_non_expression_leaves(ast, source, target) {
                    edit_script.push(Edit::Update { source, target });
                } else if !delta_only {
                    edit_script.push(Edit::Keep { source, target });
                }
            } else {
                edit_script.push(Edit::Update { source, target });
            }
        }

        Ok(edit_script)
    }

    // py: diff.py::ChangeDistiller._generate_move_edits
    fn generate_move_edits(
        &self,
        source: NodeId,
        target: NodeId,
        source_index: &NodeIndex,
        matchings: &HashMap<NodeId, NodeId>,
        edit_script: &mut Vec<Edit>,
    ) -> Result<(), DiffError> {
        let ast = &self.generator.ast;
        let source_args = expression_only_args(ast, source);
        let target_args = expression_only_args(ast, target);

        let args_lcs: HashSet<NodeId> = lcs(&source_args, &target_args, |l, r| {
            matchings.get(&l) == Some(&r)
        })
        .into_iter()
        .collect();

        for a in source_args {
            if !args_lcs.contains(&a) && !self.unmatched_source_nodes.contains(&a) {
                let matched = matchings
                    .get(&a)
                    .filter(|_| source_index.members.contains(&a));
                let &target = matched.ok_or(DiffError::UnknownNode)?;
                edit_script.push(Edit::Move { source: a, target });
            }
        }
        Ok(())
    }

    // py: diff.py::ChangeDistiller._compute_matching_set
    fn compute_matching_set(
        &mut self,
        source: NodeId,
        target: NodeId,
    ) -> Result<HashMap<NodeId, NodeId>, DiffError> {
        let mut matching_set = self.compute_leaf_matching_set(source, target)?;
        let matched_target_leaves = matching_set.clone();

        let ast = &self.generator.ast;
        let ordered_unmatched_source_nodes: Vec<NodeId> = ast
            .bfs(source)
            .filter(|id| self.unmatched_source_nodes.contains(id))
            .collect();
        let mut ordered_unmatched_target_nodes: Vec<NodeId> = ast
            .bfs(target)
            .filter(|id| self.unmatched_target_nodes.contains(id))
            .collect();

        let mut target_leaf_ids_cache: HashMap<NodeId, HashSet<NodeId>> = HashMap::new();

        for source_node in ordered_unmatched_source_nodes {
            let mut source_leaves: Option<(usize, Vec<NodeId>)> = None;

            for at in 0..ordered_unmatched_target_nodes.len() {
                let target_node = ordered_unmatched_target_nodes[at];
                if !is_same_type(&self.generator.ast, source_node, target_node) {
                    continue;
                }
                let ast = &self.generator.ast;
                let (source_leaves_num, candidate_target_leaf_ids) = source_leaves
                    .get_or_insert_with(|| {
                        let source_leaf_ids: HashSet<NodeId> =
                            expression_leaves(ast, source_node).into_iter().collect();
                        let candidates = source_leaf_ids
                            .iter()
                            .filter_map(|leaf| matched_target_leaves.get(leaf))
                            .copied()
                            .collect();
                        (source_leaf_ids.len(), candidates)
                    });
                let source_leaves_num = *source_leaves_num;

                let target_leaf_ids = target_leaf_ids_cache
                    .entry(target_node)
                    .or_insert_with(|| expression_leaves(ast, target_node).into_iter().collect());

                let target_leaves_num = target_leaf_ids.len();
                let max_leaves_num = source_leaves_num.max(target_leaves_num);
                let leaf_similarity_score = if max_leaves_num > 0 {
                    let common = candidate_target_leaf_ids.iter();
                    let common = common.filter(|t| target_leaf_ids.contains(t)).count();
                    common as f64 / max_leaves_num as f64
                } else {
                    0.0
                };

                let adjusted_t = if source_leaves_num.min(target_leaves_num) > 4 {
                    self.t
                } else {
                    0.4
                };

                if leaf_similarity_score >= 0.8
                    || (leaf_similarity_score >= adjusted_t
                        && self.dice_coefficient(source_node, target_node)? >= self.f)
                {
                    matching_set.insert(source_node, target_node);
                    self.unmatched_source_nodes.remove(&source_node);
                    self.unmatched_target_nodes.remove(&target_node);
                    ordered_unmatched_target_nodes.remove(at);
                    target_leaf_ids_cache.remove(&target_node);
                    break;
                }
            }
        }

        Ok(matching_set)
    }

    // py: diff.py::ChangeDistiller._compute_leaf_matching_set
    fn compute_leaf_matching_set(
        &mut self,
        source: NodeId,
        target: NodeId,
    ) -> Result<HashMap<NodeId, NodeId>, DiffError> {
        let mut candidate_matchings = Vec::new();
        let source_expression_leaves = expression_leaves(&self.generator.ast, source);
        let target_expression_leaves = expression_leaves(&self.generator.ast, target);
        for &source_leaf in &source_expression_leaves {
            for &target_leaf in &target_expression_leaves {
                if is_same_type(&self.generator.ast, source_leaf, target_leaf) {
                    let similarity_score = self.dice_coefficient(source_leaf, target_leaf)?;
                    if similarity_score >= self.f {
                        let parents =
                            parent_similarity_score(&self.generator.ast, source_leaf, target_leaf);
                        candidate_matchings.push((
                            similarity_score,
                            parents,
                            source_leaf,
                            target_leaf,
                        ));
                    }
                }
            }
        }

        // Pick best matchings based on the highest score; the sort is stable, which is the
        // order of Python's heap with the push count as the last key
        candidate_matchings.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)));
        let mut matching_set = HashMap::new();
        for (_, _, source_leaf, target_leaf) in candidate_matchings {
            if self.unmatched_source_nodes.contains(&source_leaf)
                && self.unmatched_target_nodes.contains(&target_leaf)
            {
                matching_set.insert(source_leaf, target_leaf);
                self.unmatched_source_nodes.remove(&source_leaf);
                self.unmatched_target_nodes.remove(&target_leaf);
            }
        }

        Ok(matching_set)
    }

    // py: diff.py::ChangeDistiller._dice_coefficient
    fn dice_coefficient(&mut self, source: NodeId, target: NodeId) -> Result<f64, DiffError> {
        let source_histo = self.bigram_histo(source)?;
        let target_histo = self.bigram_histo(target)?;

        let total_grams =
            source_histo.values().sum::<usize>() + target_histo.values().sum::<usize>();
        if total_grams == 0 {
            return Ok(f64::from(u8::from(self.generator.ast.eq(source, target))));
        }

        let overlap_len: usize = source_histo
            .iter()
            .filter_map(|(gram, count)| target_histo.get(gram).map(|other| *count.min(other)))
            .sum();

        Ok((2 * overlap_len) as f64 / total_grams as f64)
    }

    // py: diff.py::ChangeDistiller._bigram_histo
    fn bigram_histo(&mut self, expression: NodeId) -> Result<Rc<Histogram>, DiffError> {
        if let Some(histogram) = self.bigram_histo_cache.get(&expression) {
            return Ok(Rc::clone(histogram));
        }

        let expression_str: Vec<char> = self.generator.generate(expression)?.chars().collect();
        let mut bigram_histo = HashMap::new();
        for gram in expression_str.windows(2) {
            *bigram_histo.entry((gram[0], gram[1])).or_insert(0) += 1;
        }

        let bigram_histo = Rc::new(bigram_histo);
        self.bigram_histo_cache
            .insert(expression, Rc::clone(&bigram_histo));
        Ok(bigram_histo)
    }
}

// py: diff.py::_get_expression_leaves
fn expression_leaves(ast: &Ast, expression: NodeId) -> Vec<NodeId> {
    let mut leaves = Vec::new();
    let mut stack = vec![expression];
    while let Some(expression) = stack.pop() {
        let children = ast.iter_expressions(expression).rev();
        let before = stack.len();
        stack.extend(children.filter(|node| !is_ignored_leaf(ast, *node)));
        if stack.len() == before {
            leaves.push(expression);
        }
    }
    leaves
}

/// `dict(_get_non_expression_leaves(source)) == dict(_get_non_expression_leaves(target))`.
fn same_non_expression_leaves(ast: &Ast, source: NodeId, target: NodeId) -> bool {
    let source = non_expression_leaves(ast, source);
    let target = non_expression_leaves(ast, target);
    source.len() == target.len()
        && source.iter().all(|(arg, value)| {
            let other = target.iter().find(|(other, _)| other == arg);
            other.is_some_and(|(_, other)| py_eq(ast, value, other))
        })
}

// py: diff.py::_get_non_expression_leaves
fn non_expression_leaves(ast: &Ast, expression: NodeId) -> Vec<(&str, &Value)> {
    ast[expression]
        .args
        .iter()
        .filter(|(_, value)| match value {
            Value::None | Value::Node(_) => false,
            Value::List(items) => !matches!(items.first(), Some(Value::Node(_))),
            _ => true,
        })
        .collect()
}

/// Python's `==` between two arg values: `True == 1`, and nodes compare structurally.
#[recursive::recursive]
fn py_eq(ast: &Ast, a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Node(a), Value::Node(b)) => ast.eq(*a, *b),
        (Value::Bool(a), Value::Int(b)) | (Value::Int(b), Value::Bool(a)) => i64::from(*a) == *b,
        (Value::List(a), Value::List(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| py_eq(ast, a, b))
        }
        _ => a == b,
    }
}

// py: diff.py::_is_same_type
fn is_same_type(ast: &Ast, source: NodeId, target: NodeId) -> bool {
    if ast[source].kind != ast[target].kind || ast[source].subclass != ast[target].subclass {
        return false;
    }
    if ast.is(source, Kind::Join) {
        return py_eq(ast, ast.get(source, "side"), ast.get(target, "side"));
    }
    if ast.is(source, Kind::Anonymous) {
        return py_eq(ast, ast.this(source), ast.this(target));
    }
    true
}

// py: diff.py::_parent_similarity_score
fn parent_similarity_score(ast: &Ast, source: NodeId, target: NodeId) -> usize {
    let mut pair = Some((source, target));
    let mut score = 0;
    while let Some((source, target)) = pair {
        if ast[source].kind != ast[target].kind || ast[source].subclass != ast[target].subclass {
            break;
        }
        score += 1;
        pair = ast[source].parent.zip(ast[target].parent);
    }
    score
}

// py: diff.py::_expression_only_args
fn expression_only_args(ast: &Ast, expression: NodeId) -> Vec<NodeId> {
    ast.iter_expressions(expression)
        .filter(|arg| !is_ignored_leaf(ast, *arg))
        .collect()
}

/// Longest common subsequence. Python stores the whole subsequence in each cell; the lengths
/// and a walk back over them give the same one.
// py: diff.py::_lcs
fn lcs(seq_a: &[NodeId], seq_b: &[NodeId], equal: impl Fn(NodeId, NodeId) -> bool) -> Vec<NodeId> {
    let (len_a, len_b) = (seq_a.len(), seq_b.len());
    let mut lengths = vec![vec![0usize; len_b + 1]; len_a + 1];

    for i in 1..=len_a {
        for j in 1..=len_b {
            lengths[i][j] = if equal(seq_a[i - 1], seq_b[j - 1]) {
                lengths[i - 1][j - 1] + 1
            } else {
                lengths[i - 1][j].max(lengths[i][j - 1])
            };
        }
    }

    let (mut i, mut j) = (len_a, len_b);
    let mut lcs_result = Vec::new();
    while i > 0 && j > 0 {
        if equal(seq_a[i - 1], seq_b[j - 1]) {
            lcs_result.push(seq_a[i - 1]);
            (i, j) = (i - 1, j - 1);
        } else if lengths[i - 1][j] > lengths[i][j - 1] {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    lcs_result.reverse();
    lcs_result
}
