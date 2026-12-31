//! Scopes taint from a table-reading SQL UDF to the output columns that actually invoke it
//! (or to the whole query when called in a filter, join, grouping, ordering, or window clause).

use std::collections::{HashMap, HashSet};

use ferrosql::ast::{Ast, Kind, NodeId, nodes};

use crate::analyze::{last_part, query_root};

pub(crate) enum UdfTaint {
    None,
    All,
    Columns {
        indices: HashSet<usize>,
        names: HashSet<String>,
    },
}

#[derive(Clone, Default)]
struct SourceTaint {
    all: bool,
    cols: HashSet<String>,
}

struct SelectTaint {
    all: bool,
    indices: HashSet<usize>,
    names: HashSet<String>,
}

impl SelectTaint {
    fn all() -> Self {
        Self {
            all: true,
            indices: HashSet::new(),
            names: HashSet::new(),
        }
    }

    fn into_source(self) -> SourceTaint {
        SourceTaint {
            all: self.all,
            cols: self.names,
        }
    }
}

pub(crate) fn analyze_udf_taint(ast: &Ast, stmt: NodeId, fn_names: &HashSet<String>) -> UdfTaint {
    if fn_names.is_empty() {
        return UdfTaint::None;
    }
    let fn_kinds: HashSet<Kind> = fn_names
        .iter()
        .filter_map(|name| {
            Kind::from_function_name(&name.to_ascii_uppercase())
                .or_else(|| Kind::from_function_name(name))
        })
        .collect();
    let mut ctes = HashMap::new();
    if let Some(with) = ast.child(stmt, "with_") {
        eval_with(ast, with, fn_names, &fn_kinds, &mut ctes);
    }
    let Some(root) = query_root(ast, stmt) else {
        return if expr_calls_udf(ast, stmt, fn_names, &fn_kinds) {
            UdfTaint::All
        } else {
            UdfTaint::None
        };
    };
    let taint = eval_query(ast, root, fn_names, &fn_kinds, &ctes);
    if taint.all {
        UdfTaint::All
    } else if taint.indices.is_empty() && taint.names.is_empty() {
        UdfTaint::None
    } else {
        UdfTaint::Columns {
            indices: taint.indices,
            names: taint.names,
        }
    }
}

fn eval_with(
    ast: &Ast,
    with: NodeId,
    fn_names: &HashSet<String>,
    fn_kinds: &HashSet<Kind>,
    ctes: &mut HashMap<String, SourceTaint>,
) {
    for cte in nodes(ast, with, "expressions") {
        let alias = ast.alias(cte).to_lowercase();
        let body = ast.child(cte, "this").map(|b| ast.unnest(b));
        let taint = match body {
            Some(b) => eval_query(ast, b, fn_names, fn_kinds, ctes).into_source(),
            None => SourceTaint::default(),
        };
        if !alias.is_empty() {
            ctes.insert(alias, taint);
        }
    }
}

fn eval_query(
    ast: &Ast,
    node: NodeId,
    fn_names: &HashSet<String>,
    fn_kinds: &HashSet<Kind>,
    outer_ctes: &HashMap<String, SourceTaint>,
) -> SelectTaint {
    let inner = ast.unnest(node);
    if ast.is(inner, Kind::SetOperation) {
        let mut ctes = outer_ctes.clone();
        if let Some(with) = ast.child(inner, "with_") {
            eval_with(ast, with, fn_names, fn_kinds, &mut ctes);
        }
        let mut combined = SelectTaint {
            all: false,
            indices: HashSet::new(),
            names: HashSet::new(),
        };
        for side in ["this", "expression"] {
            if let Some(branch) = ast.child(inner, side) {
                let res = eval_query(ast, branch, fn_names, fn_kinds, &ctes);
                if res.all {
                    return SelectTaint::all();
                }
                combined.indices.extend(res.indices);
                combined.names.extend(res.names);
            }
        }
        for key in ["order", "limit", "offset"] {
            if let Some(clause) = ast.child(inner, key)
                && expr_calls_udf(ast, clause, fn_names, fn_kinds)
            {
                return SelectTaint::all();
            }
        }
        return combined;
    }
    if !ast.is(inner, Kind::Select) {
        return if expr_calls_udf(ast, inner, fn_names, fn_kinds) {
            SelectTaint::all()
        } else {
            SelectTaint {
                all: false,
                indices: HashSet::new(),
                names: HashSet::new(),
            }
        };
    }

    let mut ctes = outer_ctes.clone();
    if let Some(with) = ast.child(inner, "with_") {
        eval_with(ast, with, fn_names, fn_kinds, &mut ctes);
    }

    let mut sources: HashMap<String, SourceTaint> = HashMap::new();
    let mut from_join_targets = Vec::new();
    if let Some(from) = ast.child(inner, "from_")
        && let Some(src) = ast.child(from, "this")
    {
        from_join_targets.push(src);
    }
    let joins = nodes(ast, inner, "joins");
    for &join in &joins {
        if let Some(src) = ast.child(join, "this") {
            from_join_targets.push(src);
        }
    }
    for src in from_join_targets {
        let alias = ast.alias_or_name(src).to_lowercase();
        if ast.is(src, Kind::Subquery) {
            let taint = eval_query(ast, src, fn_names, fn_kinds, &ctes).into_source();
            if !alias.is_empty() {
                sources.insert(alias, taint);
            }
        } else if ast.is(src, Kind::Table) {
            if expr_calls_udf(ast, src, fn_names, fn_kinds) {
                return SelectTaint::all();
            }
            if ast.text(src, "catalog").is_empty()
                && ast.text(src, "db").is_empty()
                && let Some(cte_taint) = ctes.get(&ast.name(src).to_lowercase())
                && !alias.is_empty()
            {
                sources.insert(alias, cte_taint.clone());
            }
        } else if expr_calls_udf(ast, src, fn_names, fn_kinds) {
            return SelectTaint::all();
        }
    }

    for &join in &joins {
        for key in ["on", "match_condition"] {
            if let Some(clause) = ast.child(join, key)
                && (expr_calls_udf(ast, clause, fn_names, fn_kinds)
                    || expr_uses_tainted_col(ast, clause, &sources))
            {
                return SelectTaint::all();
            }
        }
        for col in nodes(ast, join, "using") {
            if expr_calls_udf(ast, col, fn_names, fn_kinds)
                || expr_uses_tainted_col(ast, col, &sources)
            {
                return SelectTaint::all();
            }
        }
    }
    for key in [
        "where", "group", "having", "qualify", "distinct", "order", "limit", "offset",
    ] {
        if let Some(clause) = ast.child(inner, key)
            && (expr_calls_udf(ast, clause, fn_names, fn_kinds)
                || expr_uses_tainted_col(ast, clause, &sources))
        {
            return SelectTaint::all();
        }
    }
    for key in ["laterals", "windows"] {
        for clause in nodes(ast, inner, key) {
            if expr_calls_udf(ast, clause, fn_names, fn_kinds)
                || expr_uses_tainted_col(ast, clause, &sources)
            {
                return SelectTaint::all();
            }
        }
    }

    let mut out = SelectTaint {
        all: false,
        indices: HashSet::new(),
        names: HashSet::new(),
    };
    for (idx, proj) in nodes(ast, inner, "expressions").into_iter().enumerate() {
        let bare_star = ast.is(proj, Kind::Star);
        let qual_star = ast.is(proj, Kind::Column)
            && ast
                .child(proj, "this")
                .is_some_and(|c| ast.is(c, Kind::Star));
        if bare_star {
            for src in sources.values() {
                if src.all {
                    return SelectTaint::all();
                }
                out.names.extend(src.cols.iter().cloned());
            }
            continue;
        }
        if qual_star {
            let qual = ast.text(proj, "table").to_lowercase();
            if let Some(src) = sources.get(&qual) {
                if src.all {
                    return SelectTaint::all();
                }
                out.names.extend(src.cols.iter().cloned());
            }
            continue;
        }
        if expr_calls_udf(ast, proj, fn_names, fn_kinds)
            || expr_uses_tainted_col(ast, proj, &sources)
        {
            out.indices.insert(idx);
            let output_name = if ast.is(proj, Kind::Alias) {
                ast.alias(proj).to_lowercase()
            } else if ast.is(proj, Kind::Column) {
                ast.name(proj).to_lowercase()
            } else {
                String::new()
            };
            if !output_name.is_empty() {
                out.names.insert(output_name);
            }
        }
    }
    out
}

fn expr_calls_udf(
    ast: &Ast,
    root: NodeId,
    fn_names: &HashSet<String>,
    fn_kinds: &HashSet<Kind>,
) -> bool {
    ast.walk(root, true).any(|node| {
        if ast.is(node, Kind::Anonymous) {
            let called = last_part(ast.text(node, "this")).to_lowercase();
            fn_names.contains(&called)
        } else if ast.is(node, Kind::UserDefinedFunction) {
            ast.child(node, "this")
                .is_some_and(|name| fn_names.contains(&last_part(ast.name(name)).to_lowercase()))
        } else {
            fn_kinds.contains(&ast[node].kind)
        }
    })
}

fn expr_uses_tainted_col(ast: &Ast, root: NodeId, sources: &HashMap<String, SourceTaint>) -> bool {
    if sources.is_empty() {
        return false;
    }
    ast.walk(root, true).any(|node| {
        if !ast.is(node, Kind::Column) {
            return false;
        }
        let col = ast.name(node).to_lowercase();
        let qual = ast.text(node, "table").to_lowercase();
        if !qual.is_empty() {
            sources
                .get(&qual)
                .is_some_and(|src| src.all || src.cols.contains(&col))
        } else {
            sources
                .values()
                .any(|src| src.all || src.cols.contains(&col))
        }
    })
}
