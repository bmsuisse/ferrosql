pub(crate) fn is_missing(ast: &Ast, id: NodeId) -> bool {
    ast.is(id, Kind::Var) && ast.get(id, "this").is_none()
}

macro_rules! hooks {
    ($field:ident; $($name:ident => $base:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
        #[derive(Clone, Copy)]
        pub struct Hooks {
            $(pub $name: fn(&mut Generator $(, $ty)*) -> $ret,)*
        }

        pub const HOOKS: Hooks = Hooks {
            $($name: Generator::$base,)*
        };

        impl Generator {
            $(pub fn $name(&mut self $(, $arg: $ty)*) -> $ret {
                (self.hooks.$field.$name)(self $(, $arg)*)
            })*
        }
    };
}

mod commands;
mod ddl;
mod dml;
mod expr;
mod extras;
mod fixes;
pub(crate) mod fixes_duckdb;
mod fixes_duckdb_time;
mod from_duckdb;
pub(crate) use expr::INTEGER_TYPES;
mod hive_base;
mod jsonpath;
mod misc;
mod ml;
mod nodes;
pub mod port;
mod properties;
mod push;
mod query;
mod types;

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use crate::ast::{Ast, KIND_INFO, Kind, NO_LAMBDAS, NodeId, Value};
use crate::dialects::{Dialect, Entry, Flags, GeneratorClass, Identify};
use crate::errors::{ErrorLevel, SqlglotError, concat_messages};
use crate::not_ported;
use crate::overrides::Overrides;
use crate::trie::FastSet;
use crate::unported::Unported;

/// The result of every generating method.
pub type Sql = Result<String, SqlglotError>;
pub type SqlFn = fn(&mut Generator, NodeId) -> Sql;

#[derive(Clone, Copy)]
pub struct GeneratorHooks {
    pub expr: expr::Hooks,
    pub query: query::Hooks,
}

impl GeneratorHooks {
    pub const BASE: Self = Self {
        expr: expr::HOOKS,
        query: query::HOOKS,
    };
}

#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct GeneratorOptions {
    pub pretty: bool,
    pub identify: Identify,
    pub normalize: bool,
    pub pad: usize,
    pub indent: usize,
    pub normalize_functions: Option<String>,
    pub unsupported_level: ErrorLevel,
    pub max_unsupported: i64,
    pub leading_comma: bool,
    pub max_text_width: usize,
    pub comments: bool,
}

impl Default for GeneratorOptions {
    fn default() -> Self {
        Self {
            pretty: false,
            identify: Identify::Never,
            normalize: false,
            pad: 2,
            indent: 2,
            normalize_functions: None,
            unsupported_level: ErrorLevel::Warn,
            max_unsupported: 3,
            leading_comma: false,
            max_text_width: 80,
            comments: true,
        }
    }
}

const MAX_DEPTH: usize = 2000;

/// Nodes a generation may add to the tree: this many, and this many per node it has, fewer if the
/// tree is deep. Some functions are written with dozens of copies of their arguments, which a wide
/// statement multiplies; a rewrite which copies a subtree at every level of a deep tree is
/// quadratic, and runs out of this before it runs out of memory.
const COPY_BUDGET: usize = 4_000_000;
const COPIES_PER_NODE: usize = 200;
const COPIES_PER_DEEP_NODE: usize = 20;
/// Below this many nodes the depth makes no difference worth a walk.
const SMALL_TREE: usize = 5_000;

/// Whether the tree is more than half as deep as SQL can be generated.
fn is_deep(ast: &Ast, root: NodeId) -> bool {
    let mut stack = vec![(root, 0)];
    while let Some((node, depth)) = stack.pop() {
        if depth > MAX_DEPTH / 2 {
            return true;
        }
        // A chain of set operations or of AND and OR is written in a loop, however long.
        let step = usize::from(!ast.is_any(node, &[Kind::SetOperation, Kind::Connector]));
        stack.extend(
            ast.iter_expressions(node)
                .map(|child| (child, depth + step)),
        );
    }
    false
}

fn too_deep() -> SqlglotError {
    SqlglotError::Value("maximum recursion depth exceeded".to_owned())
}

#[derive(Clone, Copy)]
enum DispatchTransform {
    None,
    Rename(&'static str),
    Fn(SqlFn),
    MissingPorted(GeneratorClass),
    MissingEntry(Entry<GeneratorClass>),
}

#[derive(Clone, Copy)]
enum DispatchMethod {
    None,
    Fn(SqlFn),
    Binary(&'static str),
    Prefixed(&'static str),
    Constant(&'static str),
    Missing(GeneratorClass),
}

#[derive(Clone, Copy)]
pub(crate) enum PushKind {
    Fallback,
    Constant,
    Prefixed,
    Binary,
    Identifier,
    Literal,
    Column,
    Null,
    Boolean,
    Connector,
    Paren,
    Neg,
    Dot,
    Star,
    Alias,
    From,
    SparkFrom,
    Where,
    Having,
    Qualify,
    Group,
    Ordered,
    Like,
    Is,
    Select,
    DuckDbSelect,
    Table,
    HiveTable,
    TableAlias,
    Subquery,
    Join,
    DuckDbJoin,
    Order,
    Limit,
    Between,
    In,
    DuckDbIn,
    Case,
    If,
    Not,
    Tuple,
    Cast,
    SparkCast,
    DataTypeParam,
    DataType,
    DuckDbDataType,
    HiveDataType,
    DatabricksDataType,
    With,
    NoRecursiveWith,
    Cte,
    Func,
}

struct ClassTable {
    kinds: Vec<(DispatchTransform, DispatchMethod)>,
    push_kinds: Vec<PushKind>,
    missing: Arc<[(&'static str, GeneratorClass)]>,
    hooks: GeneratorHooks,
    is_bigquery: bool,
    base_offset_limit: bool,
    base_after_limit: bool,
    duckdb_after_limit: bool,
    base_options_modifier: bool,
    base_function_name: bool,
    reserved_keywords: FastSet<&'static str>,
}

fn class_table(class: GeneratorClass) -> &'static ClassTable {
    const _: () = assert!((GeneratorClass::Teradata as usize) < 64);
    static CACHE: [OnceLock<Box<ClassTable>>; 64] = [const { OnceLock::new() }; 64];
    CACHE[class as usize].get_or_init(|| {
        let owner = |kind: Kind| {
            class.lineage().iter().rev().find_map(|class| {
                let methods = class.methods();
                let at = methods.binary_search_by_key(&kind, |(kind, _)| *kind);
                Some(methods[at.ok()?].1)
            })
        };
        let mut hooks = GeneratorHooks::BASE;
        for c in class.lineage() {
            (crate::generators::port(*c).hooks)(&mut hooks);
        }
        let base_column_parts =
            std::ptr::fn_addr_eq(hooks.expr.column_parts, expr::HOOKS.column_parts);
        let base_table_parts =
            std::ptr::fn_addr_eq(hooks.query.table_parts, query::HOOKS.table_parts);
        let base_offset_limit = std::ptr::fn_addr_eq(
            hooks.query.offset_limit_modifiers,
            query::HOOKS.offset_limit_modifiers,
        );
        let base_after_limit = std::ptr::fn_addr_eq(
            hooks.query.after_limit_modifiers,
            query::HOOKS.after_limit_modifiers,
        );
        let duckdb_after_limit =
            crate::generators::duckdb::is_after_limit_hook(hooks.query.after_limit_modifiers);
        let base_options_modifier =
            std::ptr::fn_addr_eq(hooks.query.options_modifier, query::HOOKS.options_modifier);
        let base_function_name =
            std::ptr::fn_addr_eq(hooks.expr.function_name, expr::HOOKS.function_name);
        let base_join = std::ptr::fn_addr_eq(hooks.query.join_sql, query::HOOKS.join_sql);
        let duckdb_join = crate::generators::duckdb::is_join_hook(hooks.query.join_sql);
        let base_order = std::ptr::fn_addr_eq(hooks.query.order_sql, query::HOOKS.order_sql);
        let base_limit = std::ptr::fn_addr_eq(hooks.query.limit_sql, query::HOOKS.limit_sql);
        let base_case = std::ptr::fn_addr_eq(hooks.expr.case_sql, expr::HOOKS.case_sql);
        let base_cast = std::ptr::fn_addr_eq(hooks.expr.cast_sql, expr::HOOKS.cast_sql);
        let spark_cast = crate::generators::spark2::is_cast_hook(hooks.expr.cast_sql);

        let kinds: Vec<(DispatchTransform, DispatchMethod)> = KIND_INFO
            .iter()
            .map(|info| {
                let kind = info.kind;
                let transform = match class.entry(|flags| flags.transforms, &kind) {
                    Some(Entry::Rename(name)) => DispatchTransform::Rename(name),
                    Some(Entry::Ported(c)) => match (crate::generators::port(c).transform)(kind)
                        .or_else(|| crate::transforms::composed(c, kind))
                    {
                        Some(fun) => DispatchTransform::Fn(fun),
                        None => DispatchTransform::MissingPorted(c),
                    },
                    Some(Entry::Null) | None => DispatchTransform::None,
                    Some(entry) => DispatchTransform::MissingEntry(entry),
                };
                let method = match owner(kind) {
                    Some(GeneratorClass::Root) => {
                        if let Some(op) = port::lookup(port::BINARY, kind) {
                            DispatchMethod::Binary(op)
                        } else if let Some(prefix) = port::lookup(port::PREFIXED, kind) {
                            DispatchMethod::Prefixed(prefix)
                        } else if let Some(text) = port::lookup(port::CONSTANT, kind) {
                            DispatchMethod::Constant(text)
                        } else {
                            match (crate::generators::port(GeneratorClass::Root).method)(kind) {
                                Some(fun) => DispatchMethod::Fn(fun),
                                None => DispatchMethod::Missing(GeneratorClass::Root),
                            }
                        }
                    }
                    Some(owner) => match (crate::generators::port(owner).method)(kind) {
                        Some(fun) => DispatchMethod::Fn(fun),
                        None => DispatchMethod::Missing(owner),
                    },
                    None => DispatchMethod::None,
                };
                (transform, method)
            })
            .collect();

        let push_kinds = KIND_INFO
            .iter()
            .zip(&kinds)
            .map(|(info, &(transform, method))| match (transform, method) {
                (DispatchTransform::Fn(tf), DispatchMethod::Fn(fun))
                    if crate::generators::duckdb::is_select_transform(tf)
                        && std::ptr::fn_addr_eq(fun, Generator::select_sql as SqlFn) =>
                {
                    PushKind::DuckDbSelect
                }
                (DispatchTransform::Fn(tf), DispatchMethod::Fn(fun))
                    if base_table_parts
                        && crate::generators::hive::is_table_transform(tf)
                        && std::ptr::fn_addr_eq(fun, Generator::table_sql as SqlFn) =>
                {
                    PushKind::HiveTable
                }
                (DispatchTransform::Fn(tf), DispatchMethod::Fn(fun))
                    if crate::generators::spark2::is_from_transform(tf)
                        && std::ptr::fn_addr_eq(fun, Generator::from_sql as SqlFn) =>
                {
                    PushKind::SparkFrom
                }
                (DispatchTransform::None, DispatchMethod::Constant(_)) => PushKind::Constant,
                (DispatchTransform::None, DispatchMethod::Prefixed(_)) => PushKind::Prefixed,
                (DispatchTransform::None, DispatchMethod::Binary(_)) => PushKind::Binary,
                (DispatchTransform::None, DispatchMethod::None)
                    if info.kind.is_subclass(Kind::Func) =>
                {
                    PushKind::Func
                }
                (DispatchTransform::None, DispatchMethod::Fn(fun)) => {
                    if std::ptr::fn_addr_eq(fun, Generator::identifier_sql as SqlFn) {
                        PushKind::Identifier
                    } else if std::ptr::fn_addr_eq(fun, Generator::literal_sql as SqlFn) {
                        PushKind::Literal
                    } else if base_column_parts
                        && std::ptr::fn_addr_eq(fun, Generator::column_sql as SqlFn)
                    {
                        PushKind::Column
                    } else if std::ptr::fn_addr_eq(fun, Generator::null_sql as SqlFn) {
                        PushKind::Null
                    } else if std::ptr::fn_addr_eq(fun, Generator::boolean_sql as SqlFn) {
                        PushKind::Boolean
                    } else if std::ptr::fn_addr_eq(fun, Generator::connector_sql as SqlFn) {
                        PushKind::Connector
                    } else if std::ptr::fn_addr_eq(fun, Generator::paren_sql as SqlFn) {
                        PushKind::Paren
                    } else if std::ptr::fn_addr_eq(fun, Generator::neg_sql as SqlFn) {
                        PushKind::Neg
                    } else if std::ptr::fn_addr_eq(fun, Generator::dot_sql as SqlFn) {
                        PushKind::Dot
                    } else if std::ptr::fn_addr_eq(fun, Generator::star_sql as SqlFn) {
                        PushKind::Star
                    } else if std::ptr::fn_addr_eq(fun, Generator::alias_sql as SqlFn) {
                        PushKind::Alias
                    } else if std::ptr::fn_addr_eq(fun, Generator::from_sql as SqlFn) {
                        PushKind::From
                    } else if std::ptr::fn_addr_eq(fun, Generator::where_sql as SqlFn) {
                        PushKind::Where
                    } else if std::ptr::fn_addr_eq(fun, Generator::having_sql as SqlFn) {
                        PushKind::Having
                    } else if std::ptr::fn_addr_eq(fun, Generator::qualify_sql as SqlFn) {
                        PushKind::Qualify
                    } else if std::ptr::fn_addr_eq(fun, Generator::group_sql as SqlFn) {
                        PushKind::Group
                    } else if std::ptr::fn_addr_eq(fun, Generator::ordered_sql as SqlFn) {
                        PushKind::Ordered
                    } else if std::ptr::fn_addr_eq(fun, Generator::like_sql as SqlFn) {
                        PushKind::Like
                    } else if std::ptr::fn_addr_eq(fun, Generator::is_sql as SqlFn) {
                        PushKind::Is
                    } else if std::ptr::fn_addr_eq(fun, Generator::select_sql as SqlFn) {
                        PushKind::Select
                    } else if base_table_parts
                        && std::ptr::fn_addr_eq(fun, Generator::table_sql as SqlFn)
                    {
                        PushKind::Table
                    } else if std::ptr::fn_addr_eq(fun, Generator::tablealias_sql as SqlFn) {
                        PushKind::TableAlias
                    } else if std::ptr::fn_addr_eq(fun, Generator::subquery_sql as SqlFn) {
                        PushKind::Subquery
                    } else if std::ptr::fn_addr_eq(fun, Generator::join_entry as SqlFn) {
                        if base_join {
                            PushKind::Join
                        } else if duckdb_join {
                            PushKind::DuckDbJoin
                        } else {
                            PushKind::Fallback
                        }
                    } else if base_order
                        && std::ptr::fn_addr_eq(fun, Generator::order_entry as SqlFn)
                    {
                        PushKind::Order
                    } else if base_limit
                        && std::ptr::fn_addr_eq(fun, Generator::limit_entry as SqlFn)
                    {
                        PushKind::Limit
                    } else if std::ptr::fn_addr_eq(fun, Generator::between_sql as SqlFn) {
                        PushKind::Between
                    } else if std::ptr::fn_addr_eq(fun, Generator::in_sql as SqlFn) {
                        PushKind::In
                    } else if crate::generators::duckdb::is_in_sql(fun) {
                        PushKind::DuckDbIn
                    } else if base_case && std::ptr::fn_addr_eq(fun, Generator::case_entry as SqlFn)
                    {
                        PushKind::Case
                    } else if base_case && std::ptr::fn_addr_eq(fun, Generator::if_sql as SqlFn) {
                        PushKind::If
                    } else if std::ptr::fn_addr_eq(fun, Generator::not_sql as SqlFn) {
                        PushKind::Not
                    } else if std::ptr::fn_addr_eq(fun, Generator::tuple_sql as SqlFn) {
                        PushKind::Tuple
                    } else if std::ptr::fn_addr_eq(fun, Generator::cast_entry as SqlFn) {
                        if base_cast {
                            PushKind::Cast
                        } else if spark_cast {
                            PushKind::SparkCast
                        } else {
                            PushKind::Fallback
                        }
                    } else if std::ptr::fn_addr_eq(fun, Generator::datatypeparam_sql as SqlFn) {
                        PushKind::DataTypeParam
                    } else if std::ptr::fn_addr_eq(fun, Generator::datatype_sql as SqlFn) {
                        PushKind::DataType
                    } else if crate::generators::duckdb::is_datatype_sql(fun) {
                        PushKind::DuckDbDataType
                    } else if crate::generators::hive::is_datatype_sql(fun) {
                        PushKind::HiveDataType
                    } else if crate::generators::databricks::is_datatype_sql(fun) {
                        PushKind::DatabricksDataType
                    } else if std::ptr::fn_addr_eq(fun, Generator::with_sql as SqlFn) {
                        PushKind::With
                    } else if std::ptr::fn_addr_eq(
                        fun,
                        crate::dialects::helpers::no_recursive_cte_sql as SqlFn,
                    ) {
                        PushKind::NoRecursiveWith
                    } else if std::ptr::fn_addr_eq(fun, Generator::cte_sql as SqlFn) {
                        PushKind::Cte
                    } else if std::ptr::fn_addr_eq(fun, Generator::function_fallback_sql as SqlFn) {
                        PushKind::Func
                    } else {
                        PushKind::Fallback
                    }
                }
                _ => PushKind::Fallback,
            })
            .collect();

        Box::new(ClassTable {
            kinds,
            push_kinds,
            missing: Unported::new(class.lineage(), GeneratorClass::overrides, is_ported).missing,
            hooks,
            is_bigquery: class.lineage().contains(&GeneratorClass::BigQuery),
            base_offset_limit,
            base_after_limit,
            duckdb_after_limit,
            base_options_modifier,
            base_function_name,
            reserved_keywords: class.flags().reserved_keywords.iter().copied().collect(),
        })
    })
}

// py: generator.py::Generator
pub struct Generator {
    pub dialect: Dialect,
    pub class: GeneratorClass,
    pub flags: Flags,
    table: &'static ClassTable,
    fixed_kinds: &'static [bool; KIND_INFO.len()],
    fix_dialect: fixes::FixDialect,
    literal_escape_mask: [u64; 2],
    literal_complex_escapes: bool,
    pub options: GeneratorOptions,
    pub ast: Ast,
    pub unsupported_messages: Vec<String>,
    /// The warnings of this statement already logged by `warn_once`.
    warned: Vec<&'static str>,
    pub user: Option<Arc<dyn Overrides>>,
    pub(crate) hooks: GeneratorHooks,
    normalize_functions: Cow<'static, str>,
    escaped_quote_end: Cow<'static, str>,
    pub(crate) quote_json_path_keys: bool,
    pub(crate) escaped_identifier_end: Cow<'static, str>,
    next_name: usize,
    depth: usize,
    /// Whether the ancestors of `CURRENT_DATE` are marked, which only T-SQL asks for.
    pub(super) dates_marked: bool,
    unported: Unported<GeneratorClass>,
    /// Where an [`Overrides`](crate::overrides::Overrides) keeps what it derived from the tree.
    pub shown: Option<Box<dyn std::any::Any + Send>>,
}

impl Generator {
    // py: generator.py::Generator.__init__
    pub fn new(
        dialect: Dialect,
        options: GeneratorOptions,
        ast: Ast,
    ) -> Result<Self, SqlglotError> {
        let class = dialect.data.generator;
        Self::with_class(dialect, class, options, ast)
    }

    /// A generator whose class is not its dialect's, as Athena builds them.
    pub(crate) fn with_class(
        dialect: Dialect,
        class: GeneratorClass,
        options: GeneratorOptions,
        ast: Ast,
    ) -> Result<Self, SqlglotError> {
        let normalize_functions: Cow<'static, str> = match &options.normalize_functions {
            Some(value) => Cow::Owned(value.clone()),
            None => Cow::Borrowed(dialect.normalize_functions.unwrap_or("")),
        };
        let escape = dialect.tokenizer_config()?.string_escapes.first();
        let esc = escape.map_or("", String::as_str);
        let escaped_quote_end: Cow<'static, str> = match (esc, dialect.quote_end) {
            ("", "") => Cow::Borrowed(""),
            ("", "'") => Cow::Borrowed("'"),
            ("", "\"") => Cow::Borrowed("\""),
            ("'", "'") => Cow::Borrowed("''"),
            ("\\", "'") => Cow::Borrowed("\\'"),
            ("\"", "\"") => Cow::Borrowed("\"\""),
            ("\\", "\"") => Cow::Borrowed("\\\""),
            (a, b) => {
                let mut s = String::with_capacity(a.len() + b.len());
                s.push_str(a);
                s.push_str(b);
                Cow::Owned(s)
            }
        };
        let table = class_table(class);
        let fix_dialect = fixes::FixDialect::of(dialect.data.name);
        let fixed_kinds = fixes::fixed_kinds(fix_dialect);
        let mut literal_escape_mask = [0u64; 2];
        let mut literal_complex_escapes = false;
        if dialect.strings_support_escaped_sequences {
            for (from, _) in dialect.escaped_sequences {
                if from.len() == 1 && from.is_ascii() {
                    let b = from.as_bytes()[0];
                    literal_escape_mask[(b >> 6) as usize] |= 1u64 << (b & 63);
                } else {
                    literal_complex_escapes = true;
                }
            }
        }
        // py: generators/bigquery.py::BigQueryGenerator.__init__
        let escaped_identifier_end: Cow<'static, str> = match table.is_bigquery {
            true => Cow::Borrowed(r"\`"),
            false => match dialect.identifier_end {
                "" => Cow::Borrowed(""),
                "\"" => Cow::Borrowed("\"\""),
                "`" => Cow::Borrowed("``"),
                "]" => Cow::Borrowed("]]"),
                end => Cow::Owned(end.repeat(2)),
            },
        };
        let flags = match dialect.data.generator == class {
            true => dialect.generator_flags(),
            false => Flags::Class(class.flags()),
        };
        Ok(Self {
            hooks: table.hooks,
            flags,
            table,
            fixed_kinds,
            fix_dialect,
            literal_escape_mask,
            literal_complex_escapes,
            user: dialect.user.clone(),
            dialect,
            class,
            options,
            ast,
            shown: None,
            unsupported_messages: Vec::new(),
            warned: Vec::new(),
            normalize_functions,
            escaped_quote_end,
            quote_json_path_keys: true,
            escaped_identifier_end,
            next_name: 0,
            depth: 0,
            dates_marked: false,
            unported: Unported::of(table.missing.clone()),
        })
    }

    // py: generator.py::Generator.generate
    pub fn generate(&mut self, root: NodeId) -> Sql {
        self.generate_as(root, true)
    }

    pub fn generate_in_place(&mut self, root: NodeId) -> Sql {
        self.generate_as(root, false)
    }

    pub(crate) fn generate_as(&mut self, root: NodeId, copy: bool) -> Sql {
        let nodes = self.ast.node_count();
        let per_node = match nodes > SMALL_TREE && is_deep(&self.ast, root) {
            true => COPIES_PER_DEEP_NODE,
            false => COPIES_PER_NODE,
        };
        self.dates_marked = false;
        let budget = nodes
            .saturating_mul(per_node + 1)
            .saturating_add(COPY_BUDGET);
        let limit = self.ast.set_limit(budget);
        let mut sql = self.generate_any(root, copy);
        // Copies past the limit are empty
        if self.ast.over_limit() {
            sql = Err(too_deep());
        }
        self.ast.set_limit(limit);
        // What was made for a copied tree is garbage now: without this it piles up in the arena
        if copy && self.class == GeneratorClass::Athena {
            self.ast.truncate(nodes);
        }
        sql
    }

    fn generate_any(&mut self, root: NodeId, copy: bool) -> Sql {
        self.reach("generate");
        if self.class == GeneratorClass::Athena {
            return crate::generators::athena::generate(self, root, copy);
        }
        if !copy {
            let sql = self.generate_unchecked(root);
            return self.unported.finish("Generator", sql);
        }
        // Record in-place mutations in the arena undo log so `copy=True` skips deep-cloning the
        // entire AST (and rolls back even on error).
        let nodes = self.ast.node_count();
        let state = self.ast.begin_undo();
        if self.ast[root].parent.is_some() {
            self.ast[root].parent = None;
            self.ast[root].arg_key = None;
            self.ast[root].index = None;
        }
        let mut sql = self.generate_unchecked(root);
        // Check before `end_undo` truncates newly pushed nodes back down.
        if self.ast.over_limit() {
            sql = Err(too_deep());
        }
        self.ast.end_undo(state, nodes);
        self.unported.finish("Generator", sql)
    }

    /// The base method `name` is running: see [`Unported`].
    pub(crate) fn reach(&self, name: &str) {
        self.unported.reach(name);
    }

    fn generate_unchecked(&mut self, root: NodeId) -> Sql {
        let expression = self.preprocess(root)?;
        self.unsupported_messages.clear();
        self.warned.clear();
        let sql = if !self.options.pretty
            && self.user.is_none()
            && !(self.options.comments && !self.ast[expression].comments.is_empty())
        {
            let mut out = String::with_capacity(self.ast.node_count() * 8);
            self.push_sql(expression, &mut out)?;
            out
        } else {
            self.sql(expression)?
        };
        let bytes = sql.as_bytes();
        let needs_trim = bytes.first().is_some_and(|&b| b <= 0x20 || b >= 0x7f)
            || bytes.last().is_some_and(|&b| b <= 0x20 || b >= 0x7f);
        let mut sql = if !needs_trim {
            sql
        } else {
            let trimmed = if self.ast.is(expression, Kind::Command) {
                sql.trim_start_matches(is_space)
            } else {
                sql.trim_matches(is_space)
            };
            if trimmed.len() == sql.len() {
                sql
            } else {
                trimmed.to_owned()
            }
        };

        if self.options.pretty {
            sql = sql.replace(self.flags.sentinel_line_break, "\n");
        }

        // A function which reports itself says enough, and its messages are sqlglot's
        if self.unsupported_messages.len() > 1 {
            self.unsupported_messages
                .retain(|message| message != NO_LAMBDAS);
        }

        if self.options.unsupported_level == ErrorLevel::Warn {
            for message in &self.unsupported_messages {
                crate::log::log(crate::log::Source::GeneratorWarning, message);
            }
        }
        if self.options.unsupported_level == ErrorLevel::Raise
            && !self.unsupported_messages.is_empty()
        {
            let messages: Vec<_> = self
                .unsupported_messages
                .iter()
                .map(|message| SqlglotError::Unsupported(message.clone()))
                .collect();
            return Err(SqlglotError::Unsupported(concat_messages(
                &messages,
                self.options.max_unsupported,
            )));
        }
        Ok(sql)
    }

    // py: generator.py::Generator.preprocess
    fn preprocess(&mut self, expression: NodeId) -> Result<NodeId, SqlglotError> {
        // py: generator.py::Generator._move_ctes_to_top_level
        // Not out of a procedure's body: `WITH` cannot stand before `CREATE PROCEDURE`
        if self.ast.may_hold(Kind::With) && self.ast[expression].parent.is_none() {
            let module = self.ast.is(expression, Kind::Create)
                && ["FUNCTION", "PROCEDURE", "PROC", "TRIGGER"]
                    .iter()
                    .any(|kind| self.ast.text(expression, "kind").eq_ignore_ascii_case(kind));
            if !module
                && self
                    .flags
                    .expressions_without_nested_ctes
                    .contains(&self.ast[expression].kind)
                && self
                    .ast
                    .find_all(expression, &[Kind::With], true)
                    .any(|node| self.ast[node].parent != Some(expression))
            {
                return crate::transforms::move_ctes_to_top_level(&mut self.ast, expression)
                    .and_then(|root| self.finish_preprocess(root));
            }
        }
        self.finish_preprocess(expression)
    }

    fn finish_preprocess(&mut self, expression: NodeId) -> Result<NodeId, SqlglotError> {
        self.string_json_for_colon_access(expression);
        if self.class == GeneratorClass::SQLite {
            crate::generators::sqlite::parenthesize(&mut self.ast, expression);
        }
        match self.flags.ensure_bools {
            true => crate::transforms::ensure_bools(&mut self.ast, expression),
            false => Ok(expression),
        }
    }

    pub fn flag(&self, id: NodeId, key: &str) -> bool {
        self.ast.get(id, key).truthy()
    }

    /// The nodes of a list argument.
    pub fn nodes(&self, id: NodeId, key: &str) -> Vec<NodeId> {
        let items = self.ast.get(id, key).items();
        items.iter().filter_map(Value::as_node).collect()
    }

    pub(crate) fn dispatch(&mut self, id: NodeId) -> Sql {
        match self.ast[id].kind {
            Kind::Create => self.create_reporting_dropped(id),
            _ => self.dispatch_node(id),
        }
    }

    pub(super) fn dispatch_node(&mut self, id: NodeId) -> Sql {
        let kind = self.ast[id].kind;
        if let Some(user) = self.user.clone()
            && let Some(sql) = user.transform(self, id)
        {
            return sql;
        }
        if self.fixed_kinds[kind as usize]
            && let Some(sql) = self.fixed_sql(id)
        {
            return sql;
        }
        match self.table.kinds[kind as usize].0 {
            DispatchTransform::Fn(fun) => return fun(self, id),
            DispatchTransform::Rename(name) => return self.rename_func_sql(name, id),
            DispatchTransform::None => {}
            DispatchTransform::MissingPorted(class) => {
                return Err(not_ported(&format!(
                    "generator TRANSFORMS[{}] of {class:?}",
                    kind.info().name
                )));
            }
            DispatchTransform::MissingEntry(entry) => {
                return Err(not_ported(&format!("generator TRANSFORMS entry {entry:?}")));
            }
        }

        if let Some(sql) = self.method_sql(id) {
            return sql;
        }

        if self.ast.is(id, Kind::Func) {
            self.function_fallback_sql(id)
        } else if self.ast.is(id, Kind::Property) {
            self.property_sql(id)
        } else {
            Err(SqlglotError::Value(format!(
                "Unsupported expression type {}",
                kind.info().name
            )))
        }
    }

    /// The `<key>_sql` method of the node, if its class or one it derives from has one.
    pub(crate) fn method_sql(&mut self, id: NodeId) -> Option<Sql> {
        let kind = self.ast[id].kind;
        if let Some(user) = self.user.clone()
            && let Some(sql) = user.method(self, id)
        {
            return Some(sql);
        }
        self.class_method_sql(kind, id)
    }

    pub(crate) fn prefixed_sql(&mut self, id: NodeId, prefix: &str) -> Sql {
        let this = self.sql_key(id, "this")?;
        // `~~` is LIKE and `~-` one operator to DuckDB and Postgres
        let sep = if prefix == "~" && this.starts_with(['~', '-']) {
            " "
        } else {
            ""
        };
        let mut out = String::with_capacity(prefix.len() + sep.len() + this.len());
        out.push_str(prefix);
        out.push_str(sep);
        out.push_str(&this);
        Ok(out)
    }

    pub(crate) fn class_method_sql(&mut self, kind: Kind, id: NodeId) -> Option<Sql> {
        match self.table.kinds[kind as usize].1 {
            DispatchMethod::Fn(method) => Some(method(self, id)),
            DispatchMethod::Binary(op) => Some(self.binary(id, op)),
            DispatchMethod::Prefixed(prefix) => Some(self.prefixed_sql(id, prefix)),
            DispatchMethod::Constant(text) => Some(Ok(text.to_owned())),
            DispatchMethod::None => None,
            DispatchMethod::Missing(owner) => Some(Err(not_ported(&format!(
                "{owner:?}Generator.{}_sql",
                kind.info().key
            )))),
        }
    }

    // py: generator.py::Generator.sql
    pub fn sql(&mut self, id: NodeId) -> Sql {
        self.sql_comment(id, true)
    }

    pub fn sql_comment(&mut self, id: NodeId, comment: bool) -> Sql {
        ferrosql_base::helper::maybe_grow(|| {
            if self.depth >= MAX_DEPTH || self.ast.over_limit() {
                return Err(too_deep());
            }
            let warnings = self.unsupported_messages.len();
            self.depth += 1;
            let sql = self.dispatch(id);
            self.depth -= 1;
            let mut sql = sql?;
            // a function the target cannot write stays a call: never a gap in the list around it
            if sql.is_empty()
                && self.unsupported_messages.len() > warnings
                && self.user.is_none()
                && self.ast[id].parent.is_some()
                && self.ast.is(id, Kind::Func)
            {
                sql = self.function_fallback_sql(id)?;
            }
            if self.options.comments && comment && !self.ast[id].comments.is_empty() {
                return Ok(self.maybe_comment(sql, id));
            }
            Ok(sql)
        })
    }

    pub fn sql_value(&mut self, value: &Value) -> Sql {
        if !value.truthy() {
            return Ok(String::new());
        }
        match value {
            Value::Node(id) => self.sql(*id),
            Value::Str(text) => Ok(text.to_string()),
            other => Err(SqlglotError::Value(format!(
                "Unsupported expression type {other:?}"
            ))),
        }
    }

    pub(crate) fn str_of(&mut self, id: NodeId, key: &str) -> Sql {
        match self.ast.child(id, key) {
            Some(child) => Dialect::get_or_raise("")?.generate(
                &mut self.ast,
                child,
                GeneratorOptions::default(),
            ),
            None => self.sql_key(id, key),
        }
    }

    pub fn sql_key(&mut self, id: NodeId, key: &str) -> Sql {
        match self.ast.get(id, key) {
            Value::None => Ok(String::new()),
            Value::Node(child) => self.sql(*child),
            Value::Str(text) => Ok(text.to_string()),
            other => {
                let value = other.clone();
                self.sql_value(&value)
            }
        }
    }

    /// Makes a node of a string given for an operand, which sqlglot writes as it is. Anything else
    /// which is no node is refused, as writing the operands alone would drop it.
    pub(crate) fn text_operands(
        &mut self,
        id: NodeId,
        keys: &[&'static str],
    ) -> Result<(), SqlglotError> {
        for &key in keys {
            crate::dialects::helpers::text_to_node(&mut self.ast, id, key);
            // Anything else which is no node
            if !matches!(self.ast.get(id, key), Value::Node(_)) {
                let other = self.ast.get(id, key).clone();
                self.sql_value(&other)?;
            }
        }
        Ok(())
    }

    pub(crate) fn prefixed_key(&mut self, id: NodeId, prefix: &str, key: &str) -> Sql {
        Ok(prefixed(prefix, self.sql_key(id, key)?))
    }

    // py: generator.py::Generator.unsupported
    pub fn unsupported(&mut self, message: &str) -> Result<(), SqlglotError> {
        if self.options.unsupported_level == ErrorLevel::Immediate {
            return Err(SqlglotError::Unsupported(message.to_owned()));
        }
        self.unsupported_messages.push(message.to_owned());
        Ok(())
    }

    /// Logs a warning which many nodes of a statement share, unless warnings are ignored.
    pub(crate) fn warn_once(&mut self, message: &'static str) {
        if self.options.unsupported_level != ErrorLevel::Ignore && !self.warned.contains(&message) {
            self.warned.push(message);
            crate::log::log(crate::log::Source::GeneratorWarning, message);
        }
    }

    // py: generator.py::Generator.sep
    pub fn sep(&self, sep: &str) -> String {
        match self.options.pretty {
            true => format!("{}\n", sep.trim_matches(is_space)),
            false => sep.to_owned(),
        }
    }

    // py: generator.py::Generator.seg
    pub fn seg(&self, sql: &str, sep: &str) -> String {
        if !self.options.pretty {
            let mut found = String::with_capacity(sep.len() + sql.len());
            found.push_str(sep);
            found.push_str(sql);
            return found;
        }
        let mut found = self.sep(sep);
        found.push_str(sql);
        found
    }

    // py: generator.py::Generator.sanitize_comment
    pub fn sanitize_comment(&self, comment: &str) -> String {
        let mut result = comment.to_owned();
        if comment.chars().next().is_some_and(|c| !is_space(c)) {
            result.insert(0, ' ');
        }
        if result.chars().last().is_some_and(|c| !is_space(c)) {
            result.push(' ');
        }
        result.replace("*/", "* /").replace("/*", "/ *")
    }

    // py: generator.py::Generator.maybe_comment
    pub fn maybe_comment(&self, sql: String, id: NodeId) -> String {
        self.comment_with(sql, Some(id), &self.ast[id].comments, false)
    }

    pub fn comment_with(
        &self,
        sql: String,
        id: Option<NodeId>,
        comments: &[String],
        separated: bool,
    ) -> String {
        let excluded = |kinds: &[Kind]| id.is_some_and(|id| self.ast.is_any(id, kinds));
        if !self.options.comments || comments.is_empty() || excluded(self.flags.exclude_comments) {
            return sql;
        }
        let comments: Vec<String> = comments
            .iter()
            .filter(|comment| !comment.is_empty())
            .map(|comment| {
                format!(
                    "/*{}*/",
                    self.replace_line_breaks(&self.sanitize_comment(comment))
                )
            })
            .collect();
        if comments.is_empty() {
            return sql;
        }
        if separated || excluded(self.flags.with_separated_comments) {
            let sep = self.sep(" ");
            let joined = comments.join(&sep);
            return match sql.chars().next() {
                Some(first) if !is_space(first) => format!("{joined}{sep}{sql}"),
                _ => format!("{sep}{joined}{sql}"),
            };
        }
        format!("{sql} {}", comments.join(" "))
    }

    // py: generator.py::Generator.wrap
    pub fn wrap(&mut self, id: NodeId) -> Sql {
        let this_sql = if self.ast.is_any(id, &[Kind::Select, Kind::SetOperation]) {
            self.sql(id)?
        } else {
            self.sql_key(id, "this")?
        };
        Ok(self.wrap_sql(&this_sql))
    }

    /// The part of `wrap` after the inner SQL is known.
    pub fn wrap_sql(&self, this_sql: &str) -> String {
        if this_sql.is_empty() {
            return "()".to_owned();
        }
        if !self.options.pretty {
            let mut out = String::with_capacity(this_sql.len() + 2);
            out.push('(');
            out.push_str(this_sql);
            out.push(')');
            return out;
        }
        let inner = self.indent(this_sql, 1, Some(0), false, false);
        format!("({}{inner}{}", self.sep(""), self.seg(")", ""))
    }

    // py: generator.py::Generator.indent
    pub fn indent(
        &self,
        sql: &str,
        level: usize,
        pad: Option<usize>,
        skip_first: bool,
        skip_last: bool,
    ) -> String {
        if !self.options.pretty || sql.is_empty() {
            return sql.to_owned();
        }
        let pad = " ".repeat(level * self.options.indent + pad.unwrap_or(self.options.pad));
        let last = sql.bytes().filter(|&byte| byte == b'\n').count();
        let mut indented = String::with_capacity(sql.len() + (last + 1) * pad.len());
        for (i, line) in sql.split('\n').enumerate() {
            if i > 0 {
                indented.push('\n');
            }
            if !((skip_first && i == 0) || (skip_last && i == last)) {
                indented.push_str(&pad);
            }
            indented.push_str(line);
        }
        indented
    }

    // py: generator.py::Generator._replace_line_breaks
    pub fn replace_line_breaks(&self, string: &str) -> String {
        match self.options.pretty {
            true => string.replace('\n', self.flags.sentinel_line_break),
            false => string.to_owned(),
        }
    }

    // py: generator.py::Generator.normalize_func
    pub fn normalize_func(&self, name: &str) -> String {
        self.normalize_func_cow(name).into_owned()
    }

    pub(crate) fn normalize_func_cow<'a>(&self, name: &'a str) -> Cow<'a, str> {
        match self.normalize_functions.as_ref() {
            "upper"
                if name
                    .bytes()
                    .any(|b| b.is_ascii_lowercase() || !b.is_ascii()) =>
            {
                Cow::Owned(name.to_uppercase())
            }
            "lower"
                if name
                    .bytes()
                    .any(|b| b.is_ascii_uppercase() || !b.is_ascii()) =>
            {
                Cow::Owned(name.to_lowercase())
            }
            _ => Cow::Borrowed(name),
        }
    }

    // py: generator.py::Generator.too_wide
    pub fn too_wide(&self, args: &[String]) -> bool {
        let width: usize = args.iter().map(|arg| arg.chars().count()).sum();
        width > self.options.max_text_width
    }

    // py: generator.py::Generator.func
    pub fn func(&mut self, name: &str, args: &[Value]) -> Sql {
        if !self.options.pretty {
            let norm = self.normalize_func_cow(name);
            let mut out = String::with_capacity(norm.len() + 2 + args.len() * 6);
            out.push_str(&norm);
            drop(norm);
            out.push('(');
            self.push_format_args(args, ", ", &mut out)?;
            out.push(')');
            return Ok(out);
        }
        let name = self.normalize_func_cow(name).into_owned();
        self.call(&name, args)
    }

    pub fn call(&mut self, name: &str, args: &[Value]) -> Sql {
        if !self.options.pretty {
            let mut out = String::with_capacity(name.len() + 2 + args.len() * 6);
            out.push_str(name);
            out.push('(');
            self.push_format_args(args, ", ", &mut out)?;
            out.push(')');
            return Ok(out);
        }
        let args = self.format_args(args, ", ")?;
        let mut out = String::with_capacity(name.len() + 2 + args.len());
        out.push_str(name);
        out.push('(');
        out.push_str(&args);
        out.push(')');
        Ok(out)
    }

    pub(crate) fn push_sql_value(
        &mut self,
        value: &Value,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        if !value.truthy() {
            return Ok(());
        }
        match value {
            Value::Node(id) => self.push_sql(*id, out),
            Value::Str(text) => {
                out.push_str(text);
                Ok(())
            }
            other => {
                out.push_str(&self.sql_value(other)?);
                Ok(())
            }
        }
    }

    pub(crate) fn push_format_args(
        &mut self,
        args: &[Value],
        sep: &str,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        let mut first = true;
        for arg in args {
            self.push_format_arg(arg, sep, &mut first, out)?;
        }
        Ok(())
    }

    pub(crate) fn push_format_arg(
        &mut self,
        arg: &Value,
        sep: &str,
        first: &mut bool,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        let missing = matches!(arg, Value::Node(id) if is_missing(&self.ast, *id));
        if !missing && !matches!(arg, Value::None | Value::Bool(_)) {
            if !*first {
                out.push_str(sep);
            }
            *first = false;
            self.push_sql_value(arg, out)?;
        }
        Ok(())
    }

    // py: generator.py::Generator.format_args
    pub fn format_args(&mut self, args: &[Value], sep: &str) -> Sql {
        if !self.options.pretty {
            let mut out = String::new();
            self.push_format_args(args, sep, &mut out)?;
            return Ok(out);
        }
        let mut sqls = Vec::with_capacity(args.len());
        for arg in args {
            let missing = matches!(arg, Value::Node(id) if is_missing(&self.ast, *id));
            if !missing && !matches!(arg, Value::None | Value::Bool(_)) {
                sqls.push(self.sql_value(arg)?);
            }
        }
        Ok(self.join_args(sqls, sep))
    }

    pub fn join_args(&self, sqls: Vec<String>, sep: &str) -> String {
        if self.options.pretty && self.too_wide(&sqls) {
            let joined = sqls.join(&format!("{}\n", sep.trim_matches(is_space)));
            return self.indent(&format!("\n{joined}\n"), 0, None, true, true);
        }
        sqls.join(sep)
    }

    pub fn expressions(&mut self, id: NodeId, args: Expressions) -> Sql {
        let items = self.ast.get(id, args.key).items();
        if items.is_empty() {
            return Ok(String::new());
        }
        // Fast path for non-pretty lists of up to 16 nodes: avoid cloning Vec<Value>.
        if !self.options.pretty && items.len() <= 16 {
            let mut nodes = [id; 16];
            let mut all_nodes = true;
            for (slot, item) in nodes.iter_mut().zip(items.iter()) {
                match item.as_node() {
                    Some(node) => *slot = node,
                    None => {
                        all_nodes = false;
                        break;
                    }
                }
            }
            if all_nodes {
                return self.join_node_expressions(&nodes[..items.len()], args);
            }
        }
        if items.len() == 1 {
            let item = items[0].clone();
            return self.join_expressions(&[item], args);
        }
        let items = items.to_vec();
        self.join_expressions(&items, args)
    }

    pub(crate) fn push_expressions(
        &mut self,
        id: NodeId,
        args: Expressions,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        let items = self.ast.get(id, args.key).items();
        if items.is_empty() {
            return Ok(());
        }
        if !self.options.pretty && items.len() <= 16 {
            let mut nodes = [id; 16];
            let mut all_nodes = true;
            for (slot, item) in nodes.iter_mut().zip(items.iter()) {
                match item.as_node() {
                    Some(node) => *slot = node,
                    None => {
                        all_nodes = false;
                        break;
                    }
                }
            }
            if all_nodes {
                return self.join_node_expressions_into(&nodes[..items.len()], args, out);
            }
        }
        let s = self.expressions(id, args)?;
        out.push_str(&s);
        Ok(())
    }

    fn join_node_expressions(&mut self, nodes: &[NodeId], args: Expressions) -> Sql {
        if nodes.is_empty() {
            return Ok(String::new());
        }
        let mut out = String::with_capacity(nodes.len() * 8);
        self.join_node_expressions_into(nodes, args, &mut out)?;
        Ok(out)
    }

    pub(crate) fn join_node_expressions_into(
        &mut self,
        nodes: &[NodeId],
        args: Expressions,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        if nodes.is_empty() {
            return Ok(());
        }
        if args.flat {
            if nodes.len() == 1 {
                return self.push_sql(nodes[0], out);
            }
            let base = out.len();
            for &node in nodes {
                let start = out.len();
                self.push_sql(node, out)?;
                if out.len() > start && start > base {
                    out.insert_str(start, args.sep);
                }
            }
            return Ok(());
        }
        if nodes.len() == 1
            && args.prefix.is_empty()
            && !(self.options.comments && !self.ast[nodes[0]].comments.is_empty())
        {
            return self.push_sql(nodes[0], out);
        }
        let count = nodes.len();
        for (i, &node) in nodes.iter().enumerate() {
            let start = out.len();
            let has_comments = self.options.comments && !self.ast[node].comments.is_empty();
            out.push_str(args.prefix);
            let sql_start = out.len();
            if has_comments {
                out.push_str(&self.sql_comment(node, false)?);
            } else {
                self.push_sql(node, out)?;
            }
            if out.len() == sql_start {
                out.truncate(start);
                continue;
            }
            if has_comments {
                out.push_str(&self.maybe_comment(String::new(), node));
            }
            if i + 1 < count {
                out.push_str(args.sep);
            }
        }
        Ok(())
    }

    // py: generator.py::Generator.expressions
    pub fn join_expressions(&mut self, items: &[Value], args: Expressions) -> Sql {
        if items.is_empty() {
            return Ok(String::new());
        }
        if args.flat {
            if items.len() == 1 {
                return self.sql_value(&items[0]);
            }
            let mut out = String::with_capacity(items.len() * 8);
            for item in items {
                let sql = self.sql_value(item)?;
                if !sql.is_empty() {
                    if !out.is_empty() {
                        out.push_str(args.sep);
                    }
                    out.push_str(&sql);
                }
            }
            return Ok(out);
        }

        let count = items.len();
        if !self.options.pretty {
            if count == 1 && args.prefix.is_empty() {
                let node = items[0].as_node();
                if node.is_none_or(|n| !(self.options.comments && !self.ast[n].comments.is_empty()))
                {
                    return match node {
                        Some(node) => self.sql_comment(node, false),
                        None => self.sql_value(&items[0]),
                    };
                }
            }
            let mut out = String::with_capacity(count * 8);
            for (i, item) in items.iter().enumerate() {
                let node = item.as_node();
                let start = out.len();
                let has_comments =
                    node.is_some_and(|n| self.options.comments && !self.ast[n].comments.is_empty());
                out.push_str(args.prefix);
                let sql_start = out.len();
                match node {
                    Some(node) if has_comments => out.push_str(&self.sql_comment(node, false)?),
                    Some(node) => self.push_sql(node, &mut out)?,
                    None => out.push_str(&self.sql_value(item)?),
                }
                if out.len() == sql_start {
                    out.truncate(start);
                    continue;
                }
                if let Some(node) = node
                    && has_comments
                {
                    out.push_str(&self.maybe_comment(String::new(), node));
                }
                if i + 1 < count {
                    out.push_str(args.sep);
                }
            }
            return Ok(out);
        }

        let mut result = Vec::with_capacity(count);
        for (i, item) in items.iter().enumerate() {
            let node = item.as_node();
            let sql = match node {
                Some(node) => self.sql_comment(node, false)?,
                None => self.sql_value(item)?,
            };
            if sql.is_empty() {
                continue;
            }
            let comments =
                node.map_or_else(String::new, |node| self.maybe_comment(String::new(), node));
            let more = i + 1 < count;
            result.push(if self.options.leading_comma {
                let sep = if i > 0 { args.sep } else { "" };
                [sep, args.prefix, &sql, &comments].concat()
            } else {
                let sep = match (more, comments.is_empty()) {
                    (false, _) => "",
                    (true, false) => args.sep.trim_end_matches(is_space),
                    (true, true) => args.sep,
                };
                [args.prefix, &sql, sep, &comments].concat()
            });
        }

        let result = if !args.dynamic || self.too_wide(&result) {
            if args.new_line {
                result.insert(0, String::new());
                result.push(String::new());
            }
            let lines: Vec<_> = result
                .iter()
                .map(|line| line.trim_end_matches(is_space))
                .collect();
            lines.join("\n")
        } else {
            result.concat()
        };

        Ok(if args.indent {
            self.indent(&result, 0, None, args.skip_first, args.skip_last)
        } else {
            result
        })
    }

    pub fn next_name(&mut self) -> String {
        let name = format!("_t{}", self.next_name);
        self.next_name += 1;
        name
    }

    // py: dialects/dialect.py::rename_func
    pub(crate) fn rename_func_sql(&mut self, name: &str, id: NodeId) -> Sql {
        fn flatten(value: &Value, out: &mut Vec<Value>) {
            match value {
                Value::List(values) | Value::Tuple(values) => {
                    values.iter().for_each(|value| flatten(value, out));
                }
                value => out.push(value.clone()),
            }
        }
        let mut args = Vec::new();
        for (_, value) in self.ast[id].args.iter() {
            flatten(value, &mut args);
        }
        self.func(name, &args)
    }

    pub(crate) fn escaped_quote_end(&self) -> &str {
        self.escaped_quote_end.as_ref()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Expressions<'a> {
    pub key: &'static str,
    pub flat: bool,
    pub indent: bool,
    pub skip_first: bool,
    pub skip_last: bool,
    pub sep: &'a str,
    /// Written before every expression, except when `flat`.
    pub prefix: &'a str,
    pub dynamic: bool,
    pub new_line: bool,
}

impl Default for Expressions<'_> {
    fn default() -> Self {
        Self {
            key: "expressions",
            flat: false,
            indent: true,
            skip_first: false,
            skip_last: false,
            sep: ", ",
            prefix: "",
            dynamic: false,
            new_line: false,
        }
    }
}

impl Expressions<'_> {
    pub fn key(key: &'static str) -> Self {
        Self {
            key,
            ..Self::default()
        }
    }

    pub fn flat(key: &'static str) -> Self {
        Self {
            key,
            flat: true,
            ..Self::default()
        }
    }
}

pub(crate) fn is_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

// py: helper.py::csv
pub(crate) fn csv(parts: &[String], sep: &str) -> String {
    let mut non_empty = 0usize;
    let mut total = 0usize;
    for part in parts {
        if !part.is_empty() {
            non_empty += 1;
            total += part.len();
        }
    }
    if non_empty == 0 {
        return String::new();
    }
    if non_empty == 1 {
        return parts
            .iter()
            .find(|p| !p.is_empty())
            .cloned()
            .unwrap_or_default();
    }
    let mut out = String::with_capacity(total + sep.len() * (non_empty - 1));
    let mut first = true;
    for part in parts {
        if !part.is_empty() {
            if !first {
                out.push_str(sep);
            }
            first = false;
            out.push_str(part);
        }
    }
    out
}

fn is_ported(class: GeneratorClass, name: &str) -> bool {
    let port = crate::generators::port(class);
    let answers = |(kind, owner): &(Kind, GeneratorClass)| {
        *owner == class
            && name.strip_suffix("_sql") == Some(kind.info().key)
            && (port.method)(*kind).is_some()
    };
    port.ported.contains(&name) || class.methods().iter().any(answers)
}

pub(crate) fn spaced(sql: String) -> String {
    prefixed(" ", sql)
}

/// `prefix` and the SQL, or nothing when the SQL is empty.
pub(crate) fn prefixed(prefix: &str, sql: String) -> String {
    if sql.is_empty() {
        return sql;
    }
    let mut out = String::with_capacity(prefix.len() + sql.len());
    out.push_str(prefix);
    out.push_str(&sql);
    out
}

pub(crate) fn push_prefixed(out: &mut String, prefix: &str, sql: &str) {
    if !sql.is_empty() {
        out.push_str(prefix);
        out.push_str(sql);
    }
}

pub(crate) fn push_spaced(out: &mut String, sql: &str) {
    push_prefixed(out, " ", sql);
}
