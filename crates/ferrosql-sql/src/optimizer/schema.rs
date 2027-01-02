//! A schema owns the arena of its data types; a caller copies the type it looks up.

use std::sync::Arc;

use super::normalize_identifiers::normalize_identifier;
use crate::ast::{Ast, DType, Kind, NodeId, Value, str_repr};
use crate::dialects::{Dialect, NormalizationStrategy};
use crate::errors::{ErrorLevel, ParseError, SqlglotError};
use crate::parser::ParserOptions;
use crate::trie::FastMap as HashMap;

type Res<T> = Result<T, SqlglotError>;

/// The columns of one table and their types, nodes of `MappingSchema::types`.
pub type Columns = Vec<(String, Option<NodeId>)>;

pub const TABLE_PARTS: [&str; 3] = ["this", "db", "catalog"];

/// One value of the nested schema dict.
#[derive(Debug, Clone, Default)]
pub enum Mapping {
    Dict(Vec<(String, Mapping)>),
    /// A column type in SQL.
    Type(String),
    /// A column type already built, in `MappingSchema::types`.
    DataType(NodeId),
    #[default]
    Other,
}

impl<K: Into<String>> FromIterator<(K, Mapping)> for Mapping {
    fn from_iter<I: IntoIterator<Item = (K, Mapping)>>(entries: I) -> Self {
        let entries = entries.into_iter();
        Mapping::Dict(entries.map(|(key, value)| (key.into(), value)).collect())
    }
}

impl From<&str> for Mapping {
    fn from(sql: &str) -> Self {
        Mapping::Type(sql.to_owned())
    }
}

impl Mapping {
    pub fn get(&self, key: &str) -> Option<&Mapping> {
        match self {
            Mapping::Dict(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn entries(&self) -> &[(String, Mapping)] {
        match self {
            Mapping::Dict(entries) => entries,
            _ => &[],
        }
    }

    fn is_dict(&self) -> bool {
        matches!(self, Mapping::Dict(_))
    }

    // py: helper.py::dict_depth
    fn depth(&self) -> usize {
        ferrosql_base::helper::maybe_grow(|| match self {
            Mapping::Dict(entries) => 1 + entries.first().map_or(0, |(_, value)| value.depth()),
            _ => 0,
        })
    }

    // py: schema.py::nested_set
    fn set(&mut self, keys: &[String], value: Mapping) {
        ferrosql_base::helper::maybe_grow(|| {
            let Some((first, rest)) = keys.split_first() else {
                return;
            };
            if !self.is_dict() {
                *self = Mapping::Dict(Vec::new());
            }
            let Mapping::Dict(entries) = self else { return };
            let at = entries.iter().position(|(k, _)| k == first);
            let at = at.unwrap_or_else(|| {
                entries.push((first.clone(), Mapping::Dict(Vec::new())));
                entries.len() - 1
            });
            match rest.is_empty() {
                true => entries[at].1 = value,
                false => entries[at].1.set(rest, value),
            }
        })
    }
}

/// The columns of `"a: INT, b: TEXT"`, the string form of a column mapping.
// py: schema.py::ensure_column_mapping
pub fn column_mapping(columns: &str) -> Res<Vec<(String, Mapping)>> {
    columns
        .split(',')
        .map(|column| {
            let (name, kind) = column
                .split_once(':')
                .ok_or_else(|| SqlglotError::Value("list index out of range".to_owned()))?;
            let kind = kind.split(':').next().unwrap_or_default();
            Ok((name.trim().to_owned(), Mapping::from(kind.trim())))
        })
        .collect()
}

// py: schema.py::flatten_schema
fn flatten_schema(schema: &Mapping, depth: usize, keys: &[String], out: &mut Vec<Vec<String>>) {
    ferrosql_base::helper::maybe_grow(|| {
        for (key, value) in schema.entries() {
            let mut path = keys.to_vec();
            path.push(key.clone());
            if depth == 1 || !value.is_dict() {
                out.push(path);
            } else if depth >= 2 {
                flatten_schema(value, depth - 1, &path, out);
            }
        }
    })
}

fn flattened(schema: &Mapping, depth: usize) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    flatten_schema(schema, depth, &[], &mut out);
    out
}

/// The paths of a `mapping_trie`: the table name first.
#[derive(Clone, Debug, Default)]
struct Paths(Vec<Vec<String>>);

impl Paths {
    fn new(mapping: &Mapping, depth: usize) -> Self {
        let paths = flattened(mapping, depth).into_iter();
        Self(
            paths
                .map(|mut path| {
                    path.reverse();
                    path
                })
                .collect(),
        )
    }

    // py: schema.py::AbstractMappingSchema._find_in_trie
    fn find(&self, mut parts: Vec<String>, raise_on_missing: bool) -> Res<Option<Vec<String>>> {
        // `in_trie` fails for an empty key
        if parts.is_empty() {
            return Ok(None);
        }
        let below: Vec<&Vec<String>> = self.0.iter().filter(|p| p.starts_with(&parts)).collect();
        if below.is_empty() {
            return Ok(None);
        }
        if below.iter().any(|path| path.len() == parts.len()) {
            return Ok(Some(parts));
        }
        if let [only] = below[..] {
            parts.extend_from_slice(&only[parts.len()..]);
            return Ok(Some(parts));
        }
        if raise_on_missing {
            let possibilities: Vec<String> =
                below.iter().map(|p| p[parts.len()..].join(".")).collect();
            return Err(SqlglotError::Schema(format!(
                "Ambiguous mapping for {}: {}.",
                parts.join("."),
                possibilities.join(", ")
            )));
        }
        Ok(None)
    }
}

// py: schema.py::nested_get
fn nested_get<'a>(
    mapping: &'a Mapping,
    names: &[&str],
    keys: &[String],
    raise_on_missing: bool,
) -> Res<Option<&'a Mapping>> {
    let mut result = mapping;
    for (name, key) in names.iter().zip(keys) {
        match result.get(key) {
            Some(found) => result = found,
            None if raise_on_missing => {
                let name = if *name == "this" { "table" } else { name };
                return Err(SqlglotError::Value(format!("Unknown {name}: {key}")));
            }
            None => return Ok(None),
        }
    }
    Ok(Some(result))
}

// py: schema.py::MappingSchema
#[derive(Clone, Debug)]
pub struct MappingSchema {
    pub mapping: Mapping,
    pub udf_mapping: Mapping,
    pub visible: Mapping,
    pub dialect: Dialect,
    pub normalize: bool,
    /// The dialect of the schema while `call_with` uses another.
    own_dialect: Option<Dialect>,
    pub types: Ast,
    paths: Paths,
    udf_paths: Paths,
    type_cache: HashMap<String, NodeId>,
    name_cache: HashMap<(String, bool), String>,
    depth: usize,
    // py: schema.py::MappingSchema._find_cache
    find_cache: HashMap<(Vec<String>, bool), Option<Arc<Mapping>>>,
    // py: schema.py::MappingSchema._normalized_table_cache
    table_cache: HashMap<TableKey, Vec<String>>,
    table_index: HashMap<String, usize>,
    /// Pre-normalized, depth-1 internal schema created from a raw mapping without cache tracking.
    ephemeral: bool,
    /// Answers in place of the mapping.
    pub host: Option<Arc<dyn SchemaHost>>,
}

/// The names of a table with their quoting, the dialect and `normalize`.
type TableKey = (Vec<(String, Option<bool>)>, &'static str, u8, bool);

// py: schema.py::Schema
/// Lets a caller answer column lookups instead of the mapping.
pub trait SchemaHost: std::fmt::Debug + Send + Sync {
    fn column_names(&self, ast: &Ast, table: NodeId, only_visible: bool) -> Res<Vec<String>>;

    /// The type of a column in an arena of its own; `None` asks the mapping.
    fn column_type(
        &self,
        _ast: &Ast,
        _table: NodeId,
        _column: NodeId,
    ) -> Option<Res<(Ast, NodeId)>> {
        None
    }
}

/// The caches of a [`MappingSchema`].
#[derive(Clone, Copy, Debug)]
pub enum SchemaCache {
    Find,
    NormalizedTable,
}

impl MappingSchema {
    /// `types` holds the nodes that `mapping` and `udf_mapping` name.
    // py: schema.py::MappingSchema.__init__
    pub fn new(
        mapping: Mapping,
        udf_mapping: Mapping,
        types: Ast,
        dialect: Dialect,
        normalize: bool,
    ) -> Res<Self> {
        let mut schema = Self {
            mapping: Mapping::Dict(Vec::new()),
            udf_mapping: Mapping::Dict(Vec::new()),
            visible: Mapping::Dict(Vec::new()),
            dialect,
            normalize,
            own_dialect: None,
            types,
            paths: Paths::default(),
            udf_paths: Paths::default(),
            type_cache: HashMap::default(),
            name_cache: HashMap::default(),
            depth: 0,
            find_cache: HashMap::default(),
            table_cache: HashMap::default(),
            table_index: HashMap::default(),
            ephemeral: false,
            host: None,
        };
        schema.mapping = match normalize {
            true => schema.normalize_mapping(mapping)?,
            false => mapping,
        };
        schema.udf_mapping = match normalize {
            true => schema.normalize_udfs(&udf_mapping)?,
            false => udf_mapping,
        };
        let depth = schema.depth();
        schema.paths = Paths::new(&schema.mapping, depth);
        schema.rebuild_table_index();
        let udf_depth = schema.udf_mapping.depth();
        schema.udf_paths = Paths::new(&schema.udf_mapping, udf_depth);
        Ok(schema)
    }

    /// A schema from a nested mapping of names, `{catalog: {db: {table: {column: type}}}}`
    ///
    /// ```
    /// use ferrosql_core::dialects::Dialect;
    /// use ferrosql_core::optimizer::schema::{Mapping, MappingSchema};
    ///
    /// let columns = Mapping::from_iter([("a", "INT".into()), ("b", "TEXT".into())]);
    /// let tables = Mapping::from_iter([("x", columns)]);
    /// let dialect = Dialect::get_or_raise("")?;
    /// let mut schema = MappingSchema::from_mapping(tables, dialect, true)?;
    /// assert_eq!(schema.depth(), 1);
    ///
    /// let (mut ast, table) = schema.parse_table("X")?;
    /// assert_eq!(schema.column_names(&mut ast, table, false)?, ["a", "b"]);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    // py: schema.py::ensure_schema
    pub fn from_mapping(mapping: Mapping, dialect: Dialect, normalize: bool) -> Res<Self> {
        let none = Mapping::Dict(Vec::new());
        Self::new(mapping, none, Ast::new(), dialect, normalize)
    }

    /// Creates a pre-normalized depth-1 schema directly without building path lists or
    /// normalizing entries. Used for ephemeral per-call schemas ingested from raw dicts.
    pub fn from_ephemeral_mapping(mapping: Mapping, dialect: Dialect) -> Self {
        let depth = usize::from(!mapping.entries().is_empty());
        let mut schema = Self {
            mapping,
            udf_mapping: Mapping::Dict(Vec::new()),
            visible: Mapping::Dict(Vec::new()),
            dialect,
            normalize: false,
            own_dialect: None,
            types: Ast::new(),
            paths: Paths::default(),
            udf_paths: Paths::default(),
            type_cache: HashMap::default(),
            name_cache: HashMap::default(),
            depth,
            find_cache: HashMap::default(),
            table_cache: HashMap::default(),
            table_index: HashMap::default(),
            ephemeral: true,
            host: None,
        };
        schema.rebuild_table_index();
        schema
    }

    /// A table given as SQL, in an arena of its own.
    // py: schema.py::MappingSchema._normalize_table_parts
    pub fn parse_table(&self, table: &str) -> Res<(Ast, NodeId)> {
        let options = ParserOptions::default();
        let (ast, statements) = self.dialect.parse_into(Kind::Table, table, options)?;
        match statements[..] {
            [Some(root)] => Ok((ast, root)),
            _ => Err(SqlglotError::Schema(format!("Not a table: {table}"))),
        }
    }

    /// A column name given as SQL, as an identifier in `ast`.
    // py: expressions/builders.py::parse_identifier
    pub fn parse_column(&self, ast: &mut Ast, column: &str) -> Res<NodeId> {
        if self.dialect.user.is_none()
            && is_plain_ascii_ident(column)
            && !matches!(
                column.to_ascii_uppercase().as_str(),
                "TRUE" | "FALSE" | "NULL" | "CURRENT_DATE" | "CURRENT_TIME" | "CURRENT_TIMESTAMP"
            )
        {
            return Ok(ast.identifier(column, Some(false)));
        }
        let options = ParserOptions {
            error_level: ErrorLevel::Immediate,
            ..Default::default()
        };
        Ok(
            match self.dialect.parse_into(Kind::Identifier, column, options) {
                Ok((parsed, statements)) => match statements[..] {
                    [Some(only)] => ast.copy_from(&parsed, only),
                    _ => ast.identifier(column, None),
                },
                Err(_) => ast.identifier(column, None),
            },
        )
    }

    /// A UDF given as SQL, e.g. `db.my_func()`, as its `Anonymous` node.
    // py: schema.py::MappingSchema._normalize_udf
    pub fn parse_udf(&self, udf: &str) -> Res<(Ast, NodeId)> {
        let (ast, root) = self.dialect.parse_one(udf, ParserOptions::default())?;
        if ast.is(root, Kind::Anonymous) {
            return Ok((ast, root));
        }
        let right = ast
            .child(root, "expression")
            .filter(|_| ast.is(root, Kind::Dot));
        match right.filter(|right| ast.is(*right, Kind::Anonymous)) {
            Some(call) => Ok((ast, call)),
            None => Err(SqlglotError::Schema(format!(
                "Unable to parse UDF from: {}",
                str_repr(udf)
            ))),
        }
    }

    /// Runs `call` with another dialect or `normalize`, as the arguments of one method call.
    pub fn call_with<T>(
        &mut self,
        dialect: Option<Dialect>,
        normalize: Option<bool>,
        call: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let swapped = dialect.is_some();
        if let Some(dialect) = dialect {
            self.own_dialect = Some(std::mem::replace(&mut self.dialect, dialect));
        }
        let normalize =
            normalize.map(|normalize| std::mem::replace(&mut self.normalize, normalize));
        let names = std::mem::take(&mut self.name_cache);
        let types = std::mem::take(&mut self.type_cache);
        let result = call(self);
        self.name_cache = names;
        self.type_cache = types;
        if swapped && let Some(dialect) = self.own_dialect.take() {
            self.dialect = dialect;
        }
        self.normalize = normalize.unwrap_or(self.normalize);
        result
    }

    pub fn empty(dialect: Dialect) -> Res<Self> {
        let none = || Mapping::Dict(Vec::new());
        Self::new(none(), none(), Ast::new(), dialect, true)
    }

    pub fn cache_len(&self, cache: SchemaCache) -> usize {
        match cache {
            SchemaCache::Find => self.find_cache.len(),
            SchemaCache::NormalizedTable => self.table_cache.len(),
        }
    }

    pub fn clear_cache(&mut self, cache: SchemaCache) {
        match cache {
            SchemaCache::Find => self.find_cache.clear(),
            SchemaCache::NormalizedTable => self.table_cache.clear(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.mapping.entries().is_empty()
    }

    // py: schema.py::MappingSchema.depth
    pub fn depth(&mut self) -> usize {
        ferrosql_base::helper::maybe_grow(|| {
            if !self.is_empty() && self.depth == 0 {
                self.depth = self.mapping.depth().saturating_sub(1);
            }
            self.depth
        })
    }

    // py: schema.py::AbstractMappingSchema.supported_table_args
    pub fn supported_table_args(&mut self) -> Res<&'static [&'static str]> {
        if self.is_empty() {
            return Ok(&[]);
        }
        match self.depth() {
            depth @ 0..=3 => Ok(&TABLE_PARTS[..depth]),
            depth => Err(SqlglotError::Schema(format!(
                "Invalid mapping shape. Depth: {depth}"
            ))),
        }
    }

    // py: schema.py::MappingSchema._normalize
    fn normalize_mapping(&mut self, schema: Mapping) -> Res<Mapping> {
        let depth = schema.depth();
        if depth == 0 && schema.entries().is_empty() {
            return Ok(Mapping::Dict(Vec::new()));
        }
        if depth >= 2 && is_uniform_mapping(&schema, depth - 1) {
            return Ok(self.normalize_level(schema, depth - 1));
        }
        self.normalize_mapping_slow(&schema)
    }

    fn normalize_level(&mut self, schema: Mapping, remaining: usize) -> Mapping {
        ferrosql_base::helper::maybe_grow(|| {
            let Mapping::Dict(mut entries) = schema else {
                return schema;
            };
            let is_table = remaining > 0;
            let mut has_dup = false;
            for (key, value) in &mut entries {
                let owned = std::mem::take(key);
                *key = self.normalize_name_owned(owned, is_table);
                if is_table {
                    let child = std::mem::take(value);
                    *value = self.normalize_level(child, remaining - 1);
                }
            }
            if entries.len() <= 16 {
                'outer: for i in 0..entries.len() {
                    for j in (i + 1)..entries.len() {
                        if entries[i].0 == entries[j].0 {
                            has_dup = true;
                            break 'outer;
                        }
                    }
                }
            } else {
                let mut seen = HashMap::with_capacity_and_hasher(entries.len(), Default::default());
                for (key, _) in &entries {
                    if seen.insert(key.as_str(), ()).is_some() {
                        has_dup = true;
                        break;
                    }
                }
            }
            if !has_dup {
                return Mapping::Dict(entries);
            }
            // Preserve first-seen key order with last-write-wins (or recursive dict merge), matching
            // `nested_set`.
            let mut out: Vec<(String, Mapping)> = Vec::with_capacity(entries.len());
            for (key, value) in entries {
                if let Some((_, existing)) = out.iter_mut().find(|(k, _)| k == &key) {
                    if is_table {
                        merge_mapping(existing, value, remaining - 1);
                    } else {
                        *existing = value;
                    }
                } else {
                    out.push((key, value));
                }
            }
            Mapping::Dict(out)
        })
    }

    // Slow path for empty, non-dict, or ragged schemas so error messages match sqlglot verbatim.
    fn normalize_mapping_slow(&mut self, schema: &Mapping) -> Res<Mapping> {
        let mut normalized = Mapping::Dict(Vec::new());
        let flat = flattened(schema, schema.depth().saturating_sub(1));
        let level = flat.first().map_or(0, Vec::len);
        let mismatch = |name: String| {
            SqlglotError::Schema(format!(
                "Table {name} must match the schema's nesting level: {level}."
            ))
        };
        for keys in &flat {
            let names = vec![""; keys.len()];
            let columns = nested_get(schema, &names, keys, true)?;
            let prefix = || keys[..keys.len() - 1].join(".");
            let Some(columns) = columns.filter(|columns| columns.is_dict()) else {
                return Err(mismatch(prefix()));
            };
            let Some((_, first)) = columns.entries().first() else {
                return Err(SqlglotError::Schema(format!(
                    "Table {} must have at least one column",
                    prefix()
                )));
            };
            if first.is_dict() {
                let mut path = keys.clone();
                let below = flattened(columns, columns.depth().saturating_sub(1));
                path.extend(below.into_iter().next().unwrap_or_default());
                return Err(mismatch(path.join(".")));
            }
            let mut path: Vec<String> = keys.iter().map(|k| self.normalize_name(k, true)).collect();
            for (column, kind) in columns.entries() {
                path.push(self.normalize_name(column, false));
                normalized.set(&path, kind.clone());
                path.pop();
            }
        }
        Ok(normalized)
    }

    // py: schema.py::MappingSchema._normalize_udfs
    fn normalize_udfs(&mut self, udfs: &Mapping) -> Res<Mapping> {
        let mut normalized = Mapping::Dict(Vec::new());
        for keys in flattened(udfs, udfs.depth()) {
            let names = vec![""; keys.len()];
            let udf_type = nested_get(udfs, &names, &keys, true)?.cloned();
            let path: Vec<String> = keys.iter().map(|k| self.normalize_name(k, true)).collect();
            normalized.set(&path, udf_type.unwrap_or_default());
        }
        Ok(normalized)
    }

    // py: schema.py::MappingSchema._normalize_name
    /// Normalizes a name as an identifier of the dialect.
    pub fn normalize_name(&mut self, name: &str, is_table: bool) -> String {
        // Plain ASCII identifiers parse to `Identifier(this=name, quoted=false)` without invoking
        // the full tokenizer, parser, or `name_cache`.
        if self.dialect.user.is_none() && is_plain_ascii_ident(name) {
            return match self.normalize {
                true => fold_identifier_name(name, false, is_table, &self.dialect),
                false => name.to_owned(),
            };
        }
        if let Some(found) = self.name_cache.get(&(name.to_owned(), is_table)) {
            return found.clone();
        }
        let options = ParserOptions {
            error_level: ErrorLevel::Immediate,
            ..Default::default()
        };
        // py: expressions/builders.py::parse_identifier
        let parsed = self.dialect.parse_into(Kind::Identifier, name, options);
        let (mut ast, root) = match parsed {
            Ok((ast, statements)) if matches!(statements[..], [Some(_)]) => {
                let root = statements[0];
                (ast, root)
            }
            _ => (Ast::new(), None),
        };
        let root = root.unwrap_or_else(|| ast.identifier(name, None));
        let result = match self.normalize {
            true => self.normalize_node(&ast, root, is_table),
            false => ast.name(root).to_owned(),
        };
        self.name_cache
            .insert((name.to_owned(), is_table), result.clone());
        result
    }

    fn normalize_name_owned(&mut self, mut name: String, is_table: bool) -> String {
        if self.dialect.user.is_none() && is_plain_ascii_ident(&name) {
            if self.normalize {
                fold_identifier_in_place(&mut name, false, is_table, &self.dialect);
            }
            return name;
        }
        self.normalize_name(&name, is_table)
    }

    // py: schema.py::normalize_name
    fn normalize_node(&self, ast: &Ast, identifier: NodeId, is_table: bool) -> String {
        if !ast.is(identifier, Kind::Identifier) {
            return ast.name(identifier).to_owned();
        }
        let quoted = ast.get(identifier, "quoted").truthy();
        let is_table = is_table || ast[identifier].meta.get("is_table").truthy();
        match ast.this(identifier).as_str() {
            Some(text) => fold_identifier_name(text, quoted, is_table, &self.dialect),
            None => ast.name(identifier).to_owned(),
        }
    }

    /// The parts of a table of `ast`, table name first.
    // py: schema.py::MappingSchema._normalize_table_parts
    fn table_parts(&mut self, ast: &mut Ast, table: NodeId) -> Res<Vec<String>> {
        let parts = ast.parts(table).map_err(super::scope::expr_error)?;
        let key: TableKey = (
            parts
                .iter()
                .map(|&part| {
                    let quoted = ast.is(part, Kind::Identifier);
                    let quoted = quoted.then(|| ast.get(part, "quoted").truthy());
                    (ast.name(part).to_owned(), quoted)
                })
                .collect(),
            self.dialect.data.class_name,
            self.dialect.normalization_strategy as u8,
            self.normalize,
        );
        if let Some(found) = self.table_cache.get(&key) {
            return Ok(found.clone());
        }
        let names: Vec<String> = parts
            .into_iter()
            .rev()
            .map(
                |part| match self.normalize && ast.is(part, Kind::Identifier) {
                    true => self.normalize_node(ast, part, true),
                    false => ast.name(part).to_owned(),
                },
            )
            .collect();
        self.table_cache.insert(key, names.clone());
        Ok(names)
    }

    /// The columns of a table as the mapping holds them.
    // py: schema.py::AbstractMappingSchema.find
    pub fn find_mapping(
        &mut self,
        ast: &Ast,
        table: NodeId,
        raise_on_missing: bool,
    ) -> Res<Option<Mapping>> {
        let parts = ast.clone_parts(table)?;
        let found = self.find_parts(parts, raise_on_missing, false)?;
        Ok(found.map(|found| (*found).clone()))
    }

    // py: schema.py::AbstractMappingSchema._find
    fn find_parts(
        &mut self,
        mut parts: Vec<String>,
        raise_on_missing: bool,
        ensure_data_types: bool,
    ) -> Res<Option<Arc<Mapping>>> {
        let key = (parts.clone(), ensure_data_types);
        if let Some(Some(found)) = self.find_cache.get(&key) {
            return Ok(Some(found.clone()));
        }
        let found = self.find_uncached(&mut parts, raise_on_missing)?;
        let found = found.map(Arc::new);
        self.find_cache.insert(key, found.clone());
        Ok(found)
    }

    fn find_uncached(
        &mut self,
        parts: &mut Vec<String>,
        raise_on_missing: bool,
    ) -> Res<Option<Mapping>> {
        let args = self.supported_table_args()?;
        parts.truncate(args.len());
        if self.ephemeral && self.depth == 1 {
            let Some(name) = parts.first() else {
                return Ok(None);
            };
            let Mapping::Dict(entries) = &self.mapping else {
                return Ok(None);
            };
            let found = if !self.table_index.is_empty() {
                self.table_index
                    .get(name)
                    .and_then(|&idx| entries.get(idx).map(|(_, v)| v.clone()))
            } else {
                entries
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.clone())
            };
            return Ok(found);
        }
        let Some(mut resolved) = self.paths.find(parts.clone(), raise_on_missing)? else {
            return Ok(None);
        };
        resolved.reverse();
        Ok(nested_get(&self.mapping, args, &resolved, raise_on_missing)?.cloned())
    }

    /// The columns of a table node with their types built.
    // py: schema.py::AbstractMappingSchema.find
    pub fn find(
        &mut self,
        ast: &Ast,
        table: NodeId,
        raise_on_missing: bool,
    ) -> Res<Option<Columns>> {
        let parts = ast.clone_parts(table)?;
        let Some(columns) = self.find_parts(parts, raise_on_missing, true)? else {
            return Ok(None);
        };
        let mut found = Vec::new();
        for (name, value) in columns.entries() {
            let kind = match value {
                Mapping::Type(sql) => Some(self.to_data_type(sql)?),
                Mapping::DataType(node) => Some(*node),
                _ => None,
            };
            found.push((name.clone(), kind));
        }
        Ok(Some(found))
    }

    // py: schema.py::MappingSchema.add_table
    pub fn add_table(
        &mut self,
        ast: &mut Ast,
        table: NodeId,
        columns: Vec<(String, Mapping)>,
        match_depth: bool,
    ) -> Res<()> {
        let parts = self.table_parts(ast, table)?;
        if match_depth && !self.is_empty() && parts.len() != self.depth() {
            // The message names the table with its normalized parts
            let table = ast.copy(table);
            let written = ast.parts(table).map_err(super::scope::expr_error)?;
            for (part, name) in written.into_iter().rev().zip(&parts) {
                if ast.is(part, Kind::Identifier) {
                    ast.set(part, "this", Value::Str(name.as_str().into()));
                }
            }
            let own = self.own_dialect.as_ref().unwrap_or(&self.dialect);
            let sql = own.generate(ast, table, Default::default())?;
            return Err(SqlglotError::Schema(format!(
                "Table {sql} must match the schema's nesting level: {}.",
                self.depth()
            )));
        }
        let columns: Vec<(String, Mapping)> = columns
            .into_iter()
            .map(|(key, value)| (self.normalize_name(&key, false), value))
            .collect();
        let known = self.find_parts(parts.clone(), false, false)?;
        if known.is_some_and(|known| !known.entries().is_empty()) && columns.is_empty() {
            return Ok(());
        }
        let keys: Vec<String> = parts.iter().rev().cloned().collect();
        self.mapping.set(&keys, Mapping::Dict(columns));
        if !self.paths.0.contains(&parts) {
            self.paths.0.push(parts);
        }
        self.find_cache.clear();
        self.table_index.clear();
        Ok(())
    }

    fn rebuild_table_index(&mut self) {
        self.table_index.clear();
        if self.depth == 1
            && let Mapping::Dict(entries) = &self.mapping
            && entries.len() > 8
        {
            self.table_index.reserve(entries.len());
            for (i, (name, _)) in entries.iter().enumerate() {
                self.table_index.insert(name.clone(), i);
            }
        }
    }

    fn single_part_table(&self, ast: &Ast, table: NodeId) -> Option<&Mapping> {
        if self.depth != 1 || self.host.is_some() || self.dialect.user.is_some() {
            return None;
        }
        if ast.child(table, "catalog").is_some() || ast.child(table, "db").is_some() {
            return None;
        }
        let this = ast.child(table, "this")?;
        if !ast.is(this, Kind::Identifier) {
            return None;
        }
        let name = ast.this(this).as_str()?;
        if !is_plain_ascii_ident(name) || (self.normalize && name.len() > 64) {
            return None;
        }
        let mut buf = [0u8; 64];
        let folded = if self.normalize {
            let quoted = ast.get(this, "quoted").truthy();
            fold_ascii_buf(name, quoted, true, self.normalize, &self.dialect, &mut buf)
        } else {
            name
        };
        let Mapping::Dict(entries) = &self.mapping else {
            return None;
        };
        if !self.table_index.is_empty() {
            let &idx = self.table_index.get(folded)?;
            return entries.get(idx).map(|(_, v)| v);
        }
        entries.iter().find(|(k, _)| k == folded).map(|(_, v)| v)
    }

    pub(crate) fn has_columns(&mut self, ast: &mut Ast, table: NodeId) -> Res<bool> {
        if let Some(Mapping::Dict(entries)) = self.single_part_table(ast, table) {
            return Ok(!entries.is_empty());
        }
        Ok(!self.column_names(ast, table, false)?.is_empty())
    }

    // py: schema.py::MappingSchema.column_names
    pub fn column_names(
        &mut self,
        ast: &mut Ast,
        table: NodeId,
        only_visible: bool,
    ) -> Res<Vec<String>> {
        if let Some(host) = &self.host {
            return host.column_names(ast, table, only_visible);
        }
        if self.ephemeral
            && (!only_visible || self.visible.entries().is_empty())
            && let Some(Mapping::Dict(entries)) = self.single_part_table(ast, table)
        {
            return Ok(entries.iter().map(|(k, _)| k.clone()).collect());
        }
        let parts = self.table_parts(ast, table)?;
        let Some(schema) = self.find_parts(parts.clone(), true, false)? else {
            return Ok(Vec::new());
        };
        let mut names: Vec<String> = schema.entries().iter().map(|(k, _)| k.clone()).collect();
        if only_visible && !self.visible.entries().is_empty() {
            let args = self.supported_table_args()?;
            let keys: Vec<String> = parts.into_iter().rev().collect();
            let visible = nested_get(&self.visible, args, &keys, true)?;
            names.retain(|name| visible.is_some_and(|visible| visible.get(name).is_some()));
        }
        Ok(names)
    }

    fn column_entry(
        &mut self,
        ast: &mut Ast,
        table: NodeId,
        column: NodeId,
    ) -> Res<Option<Mapping>> {
        if self.ephemeral
            && let Some(schema) = self.single_part_table(ast, table)
        {
            let identifier = match ast.is(column, Kind::Column) {
                true => ast.child(column, "this"),
                false => Some(column),
            };
            let name = identifier.map_or("", |id| ast.name(id));
            return Ok(schema.get(name).cloned());
        }
        let parts = self.table_parts(ast, table)?;
        let identifier = match ast.is(column, Kind::Column) {
            true => ast.child(column, "this"),
            false => Some(column),
        };
        let name = match identifier {
            Some(identifier) if self.normalize => self.normalize_node(ast, identifier, false),
            Some(identifier) => ast.name(identifier).to_owned(),
            None => String::new(),
        };
        let schema = self.find_parts(parts, false, false)?;
        Ok(schema.and_then(|schema| schema.get(&name).cloned()))
    }

    /// The type of `column`, a node of `self.types`; `None` is UNKNOWN.
    // py: schema.py::MappingSchema.get_column_type
    pub fn get_column_type(
        &mut self,
        ast: &mut Ast,
        table: NodeId,
        column: NodeId,
    ) -> Res<Option<NodeId>> {
        if let Some(host) = &self.host
            && let Some(found) = host.column_type(ast, table, column)
        {
            let (types, root) = found?;
            return Ok(Some(self.types.copy_from(&types, root)));
        }
        if self.ephemeral
            && self.host.is_none()
            && let Some(schema) = self.single_part_table(ast, table)
        {
            let identifier = match ast.is(column, Kind::Column) {
                true => ast.child(column, "this"),
                false => Some(column),
            };
            let name = identifier.map_or("", |id| ast.name(id));
            return match schema.get(name) {
                Some(Mapping::DataType(node)) => Ok(Some(*node)),
                Some(Mapping::Type(sql)) => {
                    if let Some(&node) = self.type_cache.get(sql) {
                        return Ok(Some(node));
                    }
                    let owned = sql.clone();
                    Ok(Some(self.to_data_type(&owned)?))
                }
                _ => Ok(None),
            };
        }
        Ok(match self.column_entry(ast, table, column)? {
            Some(Mapping::DataType(node)) => Some(node),
            Some(Mapping::Type(sql)) => Some(self.to_data_type(&sql)?),
            _ => None,
        })
    }

    // py: schema.py::MappingSchema.has_column
    pub fn has_column(&mut self, ast: &mut Ast, table: NodeId, column: NodeId) -> Res<bool> {
        Ok(self.column_entry(ast, table, column)?.is_some())
    }

    /// The type of the UDF an `Anonymous` node calls; `None` is UNKNOWN.
    // py: schema.py::MappingSchema.get_udf_type
    pub fn get_udf_type(&mut self, ast: &mut Ast, udf: NodeId) -> Res<Option<NodeId>> {
        // py: schema.py::AbstractMappingSchema.udf_parts
        let mut parts = match ast[udf].parent.filter(|p| ast.is(*p, Kind::Dot)) {
            Some(dot) => ast
                .flatten(dot, true)
                .map(|part| ast.name(part).to_owned())
                .collect(),
            None => vec![ast.name(udf).to_owned()],
        };
        parts.reverse();
        parts.truncate(self.udf_mapping.depth());
        if self.normalize {
            parts = parts
                .iter()
                .map(|part| self.normalize_name(part, true))
                .collect();
        }
        let Some(resolved) = self.udf_paths.find(parts, false)? else {
            return Ok(None);
        };
        let keys: Vec<String> = resolved.into_iter().rev().collect();
        let names = vec![""; keys.len()];
        Ok(
            match nested_get(&self.udf_mapping, &names, &keys, false)?.cloned() {
                Some(Mapping::DataType(node)) => Some(node),
                Some(Mapping::Type(sql)) => Some(self.to_data_type(&sql)?),
                _ => None,
            },
        )
    }

    // py: schema.py::MappingSchema._to_data_type
    pub fn to_data_type(&mut self, schema_type: &str) -> Res<NodeId> {
        if let Some(&node) = self.type_cache.get(schema_type) {
            return Ok(node);
        }
        let fast_eligible = self.dialect.is_stock() && schema_type.len() <= 32;
        if fast_eligible {
            use std::cell::RefCell;
            type BareTypeCache = HashMap<(&'static str, bool), HashMap<String, Option<DType>>>;
            thread_local! {
                static BARE_TYPES: RefCell<BareTypeCache> = RefCell::new(HashMap::default());
            }
            let udt = self.dialect.supports_user_defined_types;
            let bucket_key = (self.dialect.data.name, udt);
            let cached = BARE_TYPES.with(|cell| {
                cell.borrow()
                    .get(&bucket_key)
                    .and_then(|m| m.get(schema_type))
                    .copied()
            });
            if let Some(Some(dt)) = cached {
                let node = self.types.data_type(dt);
                self.type_cache.insert(schema_type.to_owned(), node);
                return Ok(node);
            }
            if cached.is_none() {
                let (mut ast, root) = parse_data_type(&self.dialect, schema_type, udt)?;
                let nodes: Vec<NodeId> = ast.walk(root, true).collect();
                for node in nodes {
                    normalize_identifier(&mut ast, node, &self.dialect);
                }
                let bare = bare_data_type(&ast, root);
                BARE_TYPES.with(|cell| {
                    cell.borrow_mut()
                        .entry(bucket_key)
                        .or_default()
                        .insert(schema_type.to_owned(), bare);
                });
                let node = self.types.copy_from(&ast, root);
                self.type_cache.insert(schema_type.to_owned(), node);
                return Ok(node);
            }
        }
        let udt = self.dialect.supports_user_defined_types;
        let (mut ast, root) = parse_data_type(&self.dialect, schema_type, udt)?;
        let nodes: Vec<NodeId> = ast.walk(root, true).collect();
        for node in nodes {
            normalize_identifier(&mut ast, node, &self.dialect);
        }
        let node = self.types.copy_from(&ast, root);
        self.type_cache.insert(schema_type.to_owned(), node);
        Ok(node)
    }
}

fn bare_data_type(ast: &Ast, root: NodeId) -> Option<DType> {
    let node = &ast[root];
    if node.kind != Kind::DataType
        || !node.comments.is_empty()
        || !node.meta.is_empty()
        || node.dtype.is_some()
        || node.subclass.is_some()
    {
        return None;
    }
    let mut found = None;
    for (k, v) in node.args.iter() {
        match (k, v) {
            ("this", Value::DType(dt)) => found = Some(*dt),
            ("nested", Value::Bool(false)) => {}
            _ => return None,
        }
    }
    found
}

impl Ast {
    /// The names of `table.parts`, table name first, without changing the tree.
    fn clone_parts(&self, table: NodeId) -> Res<Vec<String>> {
        let mut parts = Vec::new();
        for key in ["this", "db", "catalog"] {
            let Some(part) = self.child(table, key) else {
                continue;
            };
            if self.is(part, Kind::Dot) {
                let flat: Vec<NodeId> = self.flatten(part, true).collect();
                parts.extend(flat.into_iter().rev().map(|p| self.name(p).to_owned()));
            } else {
                parts.push(self.name(part).to_owned());
            }
        }
        Ok(parts)
    }
}

/// Plain ASCII identifier that `parse_into(Kind::Identifier)` always reads as unquoted text.
fn is_plain_ascii_ident(name: &str) -> bool {
    let bytes = name.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && rest.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_uniform_mapping(mapping: &Mapping, remaining: usize) -> bool {
    ferrosql_base::helper::maybe_grow(|| {
        let Mapping::Dict(entries) = mapping else {
            return false;
        };
        if entries.is_empty() {
            return false;
        }
        if remaining == 0 {
            entries.iter().all(|(_, value)| !value.is_dict())
        } else {
            entries
                .iter()
                .all(|(_, value)| is_uniform_mapping(value, remaining - 1))
        }
    })
}

fn merge_mapping(dst: &mut Mapping, src: Mapping, remaining: usize) {
    ferrosql_base::helper::maybe_grow(|| {
        let (Mapping::Dict(dst_entries), Mapping::Dict(src_entries)) = (dst, src) else {
            return;
        };
        for (key, value) in src_entries {
            if let Some((_, existing)) = dst_entries.iter_mut().find(|(k, _)| k == &key) {
                if remaining > 0 {
                    merge_mapping(existing, value, remaining - 1);
                } else {
                    *existing = value;
                }
            } else {
                dst_entries.push((key, value));
            }
        }
    })
}

/// Stack-buffer variant of [`fold_identifier_name`] for plain ASCII identifiers up to 64 bytes.
fn fold_ascii_buf<'a>(
    text: &'a str,
    quoted: bool,
    is_table: bool,
    normalize: bool,
    dialect: &Dialect,
    buf: &'a mut [u8; 64],
) -> &'a str {
    use NormalizationStrategy as Strategy;
    if !normalize {
        return text;
    }
    let strategy = dialect.normalization_strategy;
    match strategy {
        Strategy::CaseSensitive => return text,
        Strategy::CaseInsensitiveExceptTables if is_table => return text,
        Strategy::CaseInsensitive
        | Strategy::CaseInsensitiveUppercase
        | Strategy::CaseInsensitiveExceptTables => {}
        _ if quoted => return text,
        _ => {}
    }
    let upper = matches!(
        strategy,
        Strategy::Uppercase | Strategy::CaseInsensitiveUppercase
    );
    let bytes = text.as_bytes();
    for (dst, &src) in buf[..bytes.len()].iter_mut().zip(bytes) {
        *dst = if upper {
            src.to_ascii_uppercase()
        } else {
            src.to_ascii_lowercase()
        };
    }
    std::str::from_utf8(&buf[..bytes.len()]).unwrap_or(text)
}

/// Folds a standalone identifier name identically to `normalize_identifier`.
fn fold_identifier_name(text: &str, quoted: bool, is_table: bool, dialect: &Dialect) -> String {
    use NormalizationStrategy as Strategy;
    let strategy = dialect.normalization_strategy;
    match strategy {
        Strategy::CaseSensitive => return text.to_owned(),
        Strategy::CaseInsensitiveExceptTables if is_table => return text.to_owned(),
        Strategy::CaseInsensitive
        | Strategy::CaseInsensitiveUppercase
        | Strategy::CaseInsensitiveExceptTables => {}
        _ if quoted => return text.to_owned(),
        _ => {}
    }
    let upper = matches!(
        strategy,
        Strategy::Uppercase | Strategy::CaseInsensitiveUppercase
    );
    match (upper, dialect.ascii_only_normalization) {
        (true, true) => text.to_ascii_uppercase(),
        (true, false) => text.to_uppercase(),
        (false, true) => text.to_ascii_lowercase(),
        (false, false) => text.to_lowercase(),
    }
}

/// In-place variant of [`fold_identifier_name`] avoiding allocation for ASCII names.
fn fold_identifier_in_place(text: &mut String, quoted: bool, is_table: bool, dialect: &Dialect) {
    use NormalizationStrategy as Strategy;
    let strategy = dialect.normalization_strategy;
    match strategy {
        Strategy::CaseSensitive => return,
        Strategy::CaseInsensitiveExceptTables if is_table => return,
        Strategy::CaseInsensitive
        | Strategy::CaseInsensitiveUppercase
        | Strategy::CaseInsensitiveExceptTables => {}
        _ if quoted => return,
        _ => {}
    }
    let upper = matches!(
        strategy,
        Strategy::Uppercase | Strategy::CaseInsensitiveUppercase
    );
    if text.is_ascii() {
        if upper {
            text.make_ascii_uppercase();
        } else {
            text.make_ascii_lowercase();
        }
    } else if upper {
        *text = if dialect.ascii_only_normalization {
            text.to_ascii_uppercase()
        } else {
            text.to_uppercase()
        };
    } else {
        *text = if dialect.ascii_only_normalization {
            text.to_ascii_lowercase()
        } else {
            text.to_lowercase()
        };
    }
}

/// Parses a data type in an arena of its own; with `udt`, what the dialect cannot parse is a user defined type.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::schema::data_type_from_str;
///
/// let (ast, dtype) = data_type_from_str(&Dialect::get_or_raise("")?, "foo", true)?;
/// assert_eq!(ast.text(dtype, "kind"), "foo");
/// # Ok::<(), ferrosql_core::errors::SqlglotError>(())
/// ```
// py: expressions/datatypes.py::DataType.from_str
pub fn data_type_from_str(dialect: &Dialect, sql: &str, udt: bool) -> Res<(Ast, NodeId)> {
    built_data_type(dialect, sql, udt)?.ok_or_else(|| {
        let message = format!("No expression was parsed from '{sql}'");
        ParseError::with_errors(&message, Vec::new()).into()
    })
}

/// [`data_type_from_str`] for a schema, which reports what it cannot build as its own error.
pub(crate) fn parse_data_type(dialect: &Dialect, sql: &str, udt: bool) -> Res<(Ast, NodeId)> {
    built_data_type(dialect, sql, udt)?
        .ok_or_else(|| SqlglotError::Schema(format!("Failed to build type '{sql}'.")))
}

fn built_data_type(dialect: &Dialect, sql: &str, udt: bool) -> Res<Option<(Ast, NodeId)>> {
    let unknown = sql.to_uppercase() == "UNKNOWN";
    let mut ast = Ast::new();
    if unknown {
        let root = ast.data_type(DType::UNKNOWN);
        return Ok(Some((ast, root)));
    }
    let options = ParserOptions {
        error_level: ErrorLevel::Ignore,
        ..Default::default()
    };
    let (parsed, statements) = dialect.parse_into(Kind::DataType, sql, options)?;
    match statements[..] {
        [Some(only)] => Ok(Some((parsed, only))),
        _ if udt => {
            let root = make!(
                ast,
                Kind::DataType,
                this = DType::USERDEFINED,
                kind = Value::from(sql)
            );
            Ok(Some((ast, root)))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_paths_match_parser() {
        for dialect_name in ["", "duckdb", "databricks", "snowflake", "postgres"] {
            let dialect = Dialect::get_or_raise(dialect_name).unwrap();
            let mut schema = MappingSchema::empty(dialect.clone()).unwrap();
            for col in ["col", "_id", "Foo_1", "ORDER", "select_x"] {
                let mut fast_ast = Ast::new();
                let fast_id = schema.parse_column(&mut fast_ast, col).unwrap();
                let options = ParserOptions {
                    error_level: ErrorLevel::Immediate,
                    ..Default::default()
                };
                let (parsed_ast, stmts) =
                    dialect.parse_into(Kind::Identifier, col, options).unwrap();
                let parsed_id = stmts[0].unwrap();
                assert_eq!(fast_ast[fast_id].kind, parsed_ast[parsed_id].kind);
                assert_eq!(fast_ast.name(fast_id), parsed_ast.name(parsed_id));
                assert_eq!(
                    fast_ast.get(fast_id, "quoted").truthy(),
                    parsed_ast.get(parsed_id, "quoted").truthy()
                );
            }
            for ty in [
                "bigint",
                "double",
                "string",
                "int",
                "date",
                "decimal(10, 2)",
            ] {
                let first = schema.to_data_type(ty).unwrap();
                let mut schema2 = MappingSchema::empty(dialect.clone()).unwrap();
                let second = schema2.to_data_type(ty).unwrap();
                assert_eq!(schema.types[first].kind, schema2.types[second].kind);
                assert_eq!(
                    schema.types.this(first).as_dtype(),
                    schema2.types.this(second).as_dtype()
                );
            }
        }
    }
}
