//! The column lineage of several statements, joined by the table each one writes. Not part of
//! sqlglot.
//!
//! Tables are matched by the names the statements give them, normalized by the dialect: `t` and
//! `main.t` are two tables. `USE` is not applied, and neither is the order of the statements.

use std::collections::{HashMap, HashSet};

use crate::ast::{Ast, Kind, NodeId};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::facts::TableRef;
use crate::optimizer::normalize_identifiers::normalize_identifiers;
use crate::parser::ParserOptions;
use crate::partial_lineage::{
    Lookup, MAX_BYTES, MAX_TOTAL_WORK, MAX_WORK, SourceColumn, TableSchema, Unresolved, check_size,
    check_tokens, lineage_within, size,
};

/// A column of a written table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinedColumn {
    pub table: TableRef,
    /// `*` for columns of the table whose names are not known.
    pub column: String,
    /// Columns of tables which no statement writes, and where a cycle closes.
    pub sources: Vec<SourceColumn>,
    /// The gaps of every statement on the way.
    pub unresolved: Vec<Unresolved>,
    /// Whether the column comes, through any number of tables, from itself or from one which does.
    pub cyclic: bool,
}

impl JoinedColumn {
    pub fn is_complete(&self) -> bool {
        self.unresolved.is_empty() && !self.cyclic
    }
}

/// What a statement writes, before its columns are placed.
struct Write {
    table: TableRef,
    /// The names of the output and what it comes from.
    outputs: Vec<(String, Vec<SourceColumn>, Vec<Unresolved>)>,
    place: Place,
}

/// How the outputs of a write find the columns of its table.
enum Place {
    /// By their own names: `CREATE ... AS` and `INSERT ... BY NAME`.
    Named,
    /// By position, in the column list of an `INSERT`.
    Listed(Vec<String>),
    /// By position, in the columns of the table.
    Positional,
    /// They do not.
    Nowhere(&'static str),
}

#[derive(Default)]
struct Table {
    /// In the order the statements first name them.
    columns: Vec<(String, Vec<SourceColumn>, Vec<Unresolved>)>,
    index: HashMap<String, usize>,
    /// What `columns` has, by position.
    sources: HashSet<(usize, SourceColumn)>,
    gaps: HashSet<(usize, Unresolved)>,
}

impl Table {
    fn add(&mut self, column: &str, sources: &[SourceColumn], gaps: &[Unresolved]) {
        let next = self.columns.len();
        let at = *self.index.entry(column.to_owned()).or_insert(next);
        if at == next {
            self.columns
                .push((column.to_owned(), Vec::new(), Vec::new()));
        }
        let (_, known_sources, known_gaps) = &mut self.columns[at];
        for source in sources {
            if self.sources.insert((at, source.clone())) {
                known_sources.push(source.clone());
            }
        }
        for gap in gaps {
            if self.gaps.insert((at, gap.clone())) {
                known_gaps.push(gap.clone());
            }
        }
    }
}

/// The end to end sources of every column the statements of `scripts` write, in the order they
/// first appear. `schema` is as for [`partial_lineage`](crate::partial_lineage::partial_lineage),
/// and also places an `INSERT` without a column list; a table made by `CREATE ... AS` does so too.
///
/// `CREATE TABLE`/`VIEW ... AS` and `INSERT` of a query are followed. What `UPDATE`, `MERGE`, a
/// clone or a write which cannot be read puts in a table is a gap of its column `*`. A column of a
/// table with a `*` also carries the gaps of the `*`.
///
/// Fails if a script does not parse or the result is too large.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::join_lineage::join_lineage;
///
/// let dialect = Dialect::get_or_raise("duckdb")?;
/// let scripts = ["CREATE TABLE b AS SELECT x + 1 AS y FROM a", "CREATE VIEW c AS SELECT y AS z FROM b"];
/// let found = join_lineage(&scripts, &dialect, |_, _, _| None)?;
/// assert_eq!(found[1].column, "z");
/// assert_eq!(found[1].sources[0].to_string(), "a.x");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn join_lineage(
    scripts: &[&str],
    dialect: &Dialect,
    mut schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
) -> Result<Vec<JoinedColumn>, SqlglotError> {
    let mut writes = Vec::new();
    // Limits are for each `MAX_BYTES` of SQL
    let bytes: usize = scripts.iter().map(|script| script.len()).sum();
    let share = 1 + bytes / MAX_BYTES;
    let (mut total, mut kept) = (0, 0);
    for script in scripts {
        if script.len() > MAX_BYTES {
            return Err(too_large());
        }
        check_tokens(script, dialect)?;
        let (mut ast, statements) = dialect.parse(script, ParserOptions::default())?;
        for statement in statements.into_iter().flatten() {
            let write = written(&mut ast, statement, dialect, &mut schema, &mut total);
            let outputs = write.iter().flat_map(|write| &write.outputs);
            kept += outputs
                .map(|(name, sources, gaps)| {
                    let sources = sources.iter().map(SourceColumn::size);
                    let gaps = gaps.iter().map(Unresolved::size);
                    size(name) + sources.chain(gaps).sum::<usize>()
                })
                .sum::<usize>();
            if total > MAX_TOTAL_WORK * share || kept > MAX_WORK * share {
                return Err(too_large());
            }
            writes.extend(write);
        }
    }
    let (order, tables) = place(writes, &mut schema);
    walk(&order, &tables, MAX_WORK * share)
}

fn too_large() -> SqlglotError {
    SqlglotError::Other("Cannot join lineage, the statements are too large".to_owned())
}

/// What `statement` writes, if it writes a table's rows.
fn written(
    ast: &mut Ast,
    statement: NodeId,
    dialect: &Dialect,
    schema: &mut Lookup<'_>,
    total: &mut usize,
) -> Option<Write> {
    let create = ast.is(statement, Kind::Create);
    let insert = ast.is(statement, Kind::Insert);
    let changes = ast.is_any(statement, &[Kind::Update, Kind::Merge]);
    if !(create || insert || changes) {
        return None;
    }
    if create {
        let kind = ast.text(statement, "kind").to_ascii_uppercase();
        let body = ast.child(statement, "expression").is_some();
        if !matches!(kind.as_str(), "TABLE" | "VIEW")
            || !(body || ast.child(statement, "clone").is_some())
        {
            return None;
        }
    }
    let mut target = ast.child(statement, "this")?;
    let mut listed = Vec::new();
    if ast.is(target, Kind::Schema) {
        for column in ast.expressions(target).to_vec() {
            if let Some(column) = column.as_node() {
                listed.push(normalized(ast, column, dialect));
            }
        }
        target = ast.child(target, "this")?;
    }
    if !ast.is(target, Kind::Table) {
        return None;
    }
    let mut copy = Ast::new();
    let root = copy.copy_from(ast, target);
    let root = normalize_identifiers(&mut copy, root, dialect, false);
    let part = |key| Some(copy.text(root, key).to_owned()).filter(|part| !part.is_empty());
    let table = TableRef {
        catalog: part("catalog"),
        db: part("db"),
        name: copy.name(root).to_owned(),
    };
    let unread = |why| Write {
        table: table.clone(),
        outputs: Vec::new(),
        place: Place::Nowhere(why),
    };
    if changes {
        return Some(unread("UPDATE and MERGE"));
    }
    // Rows of constants come from no column
    let body = ast.child(statement, "expression");
    if insert
        && body.is_some_and(|body| {
            ast.is(body, Kind::Values) && ast.walk(body, true).all(|n| !ast.is(n, Kind::Select))
        })
    {
        return None;
    }
    let found = check_size(ast, statement).and_then(|_| {
        let mut tree = Ast::new();
        let root = tree.copy_from(ast, statement);
        lineage_within(tree, root, dialect, schema, total)
    });
    let Ok(found) = found else {
        return Some(unread("a write which cannot be read"));
    };
    let outputs: Vec<_> = found
        .columns
        .into_iter()
        .map(|column| (column.name, column.sources, column.unresolved))
        .collect();
    let place = if insert && ast.child(statement, "conflict").is_some() {
        Place::Nowhere("INSERT ... ON CONFLICT")
    } else if create || ast.get(statement, "by_name").truthy() {
        Place::Named
    } else if listed.is_empty() {
        Place::Positional
    } else {
        Place::Listed(listed)
    };
    Some(Write {
        table,
        outputs,
        place,
    })
}

/// The name of a column in a column list, as the lineage spells it.
fn normalized(ast: &mut Ast, column: NodeId, dialect: &Dialect) -> String {
    let identifier = match ast.is(column, Kind::Identifier) {
        true => Some(column),
        false => ast.child(column, "this"),
    };
    let mut copy = Ast::new();
    let root = copy.copy_from(ast, identifier.unwrap_or(column));
    let root = normalize_identifiers(&mut copy, root, dialect, false);
    copy.name(root).to_owned()
}

/// The columns of each written table. A positional write goes last, as a `CREATE` may name them.
fn place(
    writes: Vec<Write>,
    schema: &mut impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
) -> (Vec<TableRef>, HashMap<TableRef, Table>) {
    let mut order = Vec::new();
    let mut tables: HashMap<TableRef, Table> = HashMap::new();
    let mut created: HashMap<TableRef, Vec<String>> = HashMap::new();
    for write in &writes {
        if !tables.contains_key(&write.table) {
            order.push(write.table.clone());
            tables.insert(write.table.clone(), Table::default());
        }
        if matches!(write.place, Place::Named) {
            let names = write.outputs.iter().map(|(name, ..)| name.clone());
            created
                .entry(write.table.clone())
                .or_insert_with(|| names.collect());
        }
    }
    for write in writes {
        let Write {
            table,
            outputs,
            place,
        } = write;
        let wide = outputs.len();
        let fits = |names: &Vec<String>| names.len() == wide && !names.iter().any(|n| n == "*");
        let open = outputs.iter().any(|(name, ..)| name == "*");
        let names = match place {
            Place::Named => Ok(outputs.iter().map(|(name, ..)| name.clone()).collect()),
            Place::Listed(names) => Some(names).filter(|n| !open && fits(n)).ok_or(""),
            Place::Positional => created
                .get(&table)
                .cloned()
                .or_else(|| {
                    let known = schema(table.catalog.as_deref(), table.db.as_deref(), &table.name)?;
                    let columns = known.complete.then_some(known.columns)?;
                    Some(columns.into_iter().map(|(name, _)| name).collect())
                })
                .filter(|n| !open && fits(n))
                .ok_or(""),
            Place::Nowhere(why) => Err(why),
        };
        let columns = tables.entry(table).or_default();
        match names {
            Ok(names) => {
                for (name, (_, sources, gaps)) in names.iter().zip(&outputs) {
                    columns.add(name, sources, gaps);
                }
            }
            Err(why) => {
                let what = match why {
                    "" => "an INSERT by position into columns which are not known",
                    why => why,
                };
                let what = what.to_owned();
                columns.add("*", &[], &[Unresolved::Unsupported { what }]);
                for (_, sources, gaps) in &outputs {
                    columns.add("*", sources, gaps);
                }
            }
        }
    }
    (order, tables)
}

/// Follows the sources of each column through the written tables.
fn walk(
    order: &[TableRef],
    tables: &HashMap<TableRef, Table>,
    max_work: usize,
) -> Result<Vec<JoinedColumn>, SqlglotError> {
    // One node per written column, with the columns it reads and those of them no statement writes
    let mut start = HashMap::new();
    let mut columns = Vec::new();
    for name in order {
        start.insert(name, columns.len());
        columns.extend(tables[name].columns.iter().map(|column| (name, column)));
    }
    let mut work = 0;
    let mut edges = Vec::with_capacity(columns.len());
    for (_, (_, sources, _)) in &columns {
        let (mut next, mut leaves) = (Vec::new(), Vec::new());
        for source in sources {
            let table = TableRef {
                catalog: source.catalog.clone(),
                db: source.db.clone(),
                name: source.table.clone(),
            };
            let (Some(found), Some(&first)) = (tables.get(&table), start.get(&table)) else {
                leaves.push(source);
                continue;
            };
            if source.column == "*" {
                next.extend(first..first + found.columns.len());
            } else {
                let exact = found.index.get(&source.column);
                let star = found.index.get("*");
                next.extend(exact.into_iter().chain(star).map(|at| first + at));
                // Not written here, so it was there before
                if exact.is_none() && star.is_none_or(|&at| found.columns[at].1.is_empty()) {
                    leaves.push(source);
                }
            }
            work += next.len();
            if work > max_work {
                return Err(too_large());
            }
        }
        edges.push((next, leaves));
    }

    let mut joined = Vec::with_capacity(columns.len());
    for (root, (table, (column, ..))) in columns.iter().enumerate() {
        let mut found = JoinedColumn {
            table: (*table).clone(),
            column: column.clone(),
            sources: Vec::new(),
            unresolved: Vec::new(),
            cyclic: false,
        };
        // Depth first; a node is `false` while it is on the path, so that a cycle is seen
        let (mut sources, mut gaps) = (HashSet::new(), HashSet::new());
        let mut done: HashMap<usize, bool> = HashMap::from([(root, false)]);
        let mut path = vec![(root, 0)];
        while let Some(&mut (node, ref mut at)) = path.last_mut() {
            let (next, leaves) = &edges[node];
            let edge = next.get(*at).copied();
            *at += 1;
            work += 1;
            if work > max_work {
                return Err(too_large());
            }
            let Some(child) = edge else {
                for &leaf in leaves {
                    work += 1;
                    if sources.insert(leaf.clone()) {
                        found.sources.push(leaf.clone());
                    }
                }
                for gap in &columns[node].1.2 {
                    if gaps.insert(gap) {
                        work += gap.size();
                        found.unresolved.push(gap.clone());
                    }
                }
                done.insert(node, true);
                path.pop();
                continue;
            };
            match done.get(&child) {
                Some(false) => {
                    let (table, (column, ..)) = columns[child];
                    let source = SourceColumn {
                        catalog: table.catalog.clone(),
                        db: table.db.clone(),
                        table: table.name.clone(),
                        column: column.clone(),
                        fields: Vec::new(),
                    };
                    if sources.insert(source.clone()) {
                        found.sources.push(source);
                    }
                    found.cyclic = true;
                }
                Some(true) => {}
                None => {
                    done.insert(child, false);
                    path.push((child, 0));
                }
            }
        }
        joined.push(found);
    }
    Ok(joined)
}
