//! Port of `sqlglot/generator.py`: options, the `sql` dispatch and the layout helpers. The
//! `<key>_sql` methods are split by topic into the submodules; dialect differences live in
//! [`crate::generators`].

/// The argument-less `Var` a dialect passes where Python passes `None` on.
pub(crate) fn is_missing(ast: &Ast, id: NodeId) -> bool {
    ast.is(id, Kind::Var) && ast.get(id, "this").is_none()
}

/// Declares the methods of one topic that other methods call with extra arguments, or that are
/// not reached through a node kind: a slot per method, the base implementation as its default,
/// and the method that dispatches through the slot. A dialect overrides a slot in its `hooks`
/// function, which is how a Python subclass overrides the method.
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
pub(crate) use expr::INTEGER_TYPES;
mod hive_base;
mod jsonpath;
mod misc;
mod ml;
mod nodes;
pub mod port;
mod properties;
mod query;
mod types;

use std::sync::{Arc, OnceLock};

use crate::ast::{Ast, KIND_INFO, Kind, NodeId, Value};
use crate::dialects::{Dialect, Entry, GeneratorClass, GeneratorFlags, Identify};
use crate::errors::{ErrorLevel, SqlglotError, concat_messages};
use crate::not_ported;
use crate::overrides::Overrides;
use crate::unported::Unported;

/// The result of every generating method.
pub type Sql = Result<String, SqlglotError>;
/// A `<key>_sql` method or a `TRANSFORMS` entry.
pub type SqlFn = fn(&mut Generator, NodeId) -> Sql;

/// The overridable slots, one group per topic module.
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

/// The keyword arguments of `Generator.__init__`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct GeneratorOptions {
    pub pretty: bool,
    pub identify: Identify,
    pub normalize: bool,
    pub pad: usize,
    pub indent: usize,
    /// `None` takes the dialect's setting; `Some("")` is `False`.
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

/// Beyond this nesting sqlglot hits Python's recursion limit and Rust would overflow its stack.
const MAX_DEPTH: usize = 2000;

/// What the lineage of one class says about each [`Kind`] and each method name, searched once.
struct ClassTable {
    /// The `TRANSFORMS` entry and the class whose `<key>_sql` method applies, by `Kind`.
    kinds: Vec<(Option<Entry<GeneratorClass>>, Option<GeneratorClass>)>,
    missing: Arc<[(&'static str, GeneratorClass)]>,
}

fn class_table(class: GeneratorClass) -> &'static ClassTable {
    static CACHE: [OnceLock<ClassTable>; 64] = [const { OnceLock::new() }; 64];
    CACHE[class as usize].get_or_init(|| {
        let owner = |kind: Kind| {
            class.lineage().iter().rev().find_map(|class| {
                let methods = class.methods();
                let at = methods.binary_search_by_key(&kind, |(kind, _)| *kind);
                Some(methods[at.ok()?].1)
            })
        };
        let kinds = KIND_INFO.iter().map(|info| {
            let transform = class.entry(|flags| flags.transforms, &info.kind);
            (transform, owner(info.kind))
        });
        ClassTable {
            kinds: kinds.collect(),
            missing: Unported::new(class.lineage(), GeneratorClass::overrides, is_ported).missing,
        }
    })
}

// py: generator.py::Generator
pub struct Generator {
    pub dialect: Dialect,
    pub class: GeneratorClass,
    pub flags: &'static GeneratorFlags,
    pub options: GeneratorOptions,
    pub ast: Ast,
    pub unsupported_messages: Vec<String>,
    /// Python's subclass or table edits.
    pub user: Option<Arc<dyn Overrides>>,
    pub(crate) hooks: GeneratorHooks,
    escaped_quote_end: String,
    /// `_quote_json_path_key_using_brackets`.
    pub(crate) quote_json_path_keys: bool,
    pub(crate) escaped_identifier_end: String,
    next_name: usize,
    depth: usize,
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
        mut options: GeneratorOptions,
        ast: Ast,
    ) -> Result<Self, SqlglotError> {
        if options.normalize_functions.is_none() {
            options.normalize_functions =
                Some(dialect.normalize_functions.unwrap_or("").to_owned());
        }
        let escape = dialect.tokenizer_config()?.string_escapes.first();
        let escaped_quote_end =
            format!("{}{}", escape.map_or("", String::as_str), dialect.quote_end);
        // py: generators/bigquery.py::BigQueryGenerator.__init__
        let escaped_identifier_end = match class.lineage().contains(&GeneratorClass::BigQuery) {
            true => r"\`".to_owned(),
            false => dialect.identifier_end.repeat(2),
        };
        let mut hooks = GeneratorHooks::BASE;
        for class in class.lineage() {
            (crate::generators::port(*class).hooks)(&mut hooks);
        }
        Ok(Self {
            hooks,
            flags: class.flags(),
            user: dialect.user.clone(),
            dialect,
            class,
            options,
            ast,
            shown: None,
            unsupported_messages: Vec::new(),
            escaped_quote_end,
            quote_json_path_keys: true,
            escaped_identifier_end,
            next_name: 0,
            depth: 0,
            unported: Unported::of(class_table(class).missing.clone()),
        })
    }

    // py: generator.py::Generator.generate
    pub fn generate(&mut self, root: NodeId) -> Sql {
        self.generate_as(root, true)
    }

    /// `generate(copy=False)`: preprocessing rewrites the tree at `root` itself.
    pub fn generate_in_place(&mut self, root: NodeId) -> Sql {
        self.generate_as(root, false)
    }

    pub(crate) fn generate_as(&mut self, root: NodeId, copy: bool) -> Sql {
        let nodes = self.ast.node_count();
        let sql = self.generate_any(root, copy);
        // What was made for a copied tree is garbage now: without this it piles up in the arena
        if copy {
            self.ast.truncate(nodes);
        }
        sql
    }

    fn generate_any(&mut self, root: NodeId, copy: bool) -> Sql {
        self.reach("generate");
        if self.class == GeneratorClass::Athena {
            return crate::generators::athena::generate(self, root, copy);
        }
        let root = self.ast.maybe_copy(root, copy);
        let sql = self.generate_unchecked(root);
        self.unported.finish("Generator", sql)
    }

    /// The base method `name` is running: see [`Unported`].
    pub(crate) fn reach(&self, name: &str) {
        self.unported.reach(name);
    }

    fn generate_unchecked(&mut self, root: NodeId) -> Sql {
        let expression = self.preprocess(root)?;
        self.unsupported_messages.clear();
        let sql = self.sql(expression)?;
        let mut sql = if self.ast.is(expression, Kind::Command) {
            sql.trim_start_matches(is_space).to_owned()
        } else {
            sql.trim_matches(is_space).to_owned()
        };

        if self.options.pretty {
            sql = sql.replace(self.flags.sentinel_line_break, "\n");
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
        if self.ast[expression].parent.is_none()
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
        self.finish_preprocess(expression)
    }

    fn finish_preprocess(&mut self, expression: NodeId) -> Result<NodeId, SqlglotError> {
        match self.flags.ensure_bools {
            true => crate::transforms::ensure_bools(&mut self.ast, expression),
            false => Ok(expression),
        }
    }

    /// `self.args.get(key)` as a condition.
    pub fn flag(&self, id: NodeId, key: &str) -> bool {
        self.ast.get(id, key).truthy()
    }

    /// The nodes of a list argument.
    pub fn nodes(&self, id: NodeId, key: &str) -> Vec<NodeId> {
        let items = self.ast.get(id, key).items();
        items.iter().filter_map(Value::as_node).collect()
    }

    /// The `TRANSFORMS` entry, else the class which defines `<key>_sql`, else the fallbacks.
    pub(crate) fn dispatch(&mut self, id: NodeId) -> Sql {
        let kind = self.ast[id].kind;
        let user = self.user.clone();
        if let Some(sql) = user.as_ref().and_then(|user| user.transform(self, id)) {
            return sql;
        }
        if let Some(sql) = self.fixed_sql(id) {
            return sql;
        }
        match class_table(self.class).kinds[kind as usize].0 {
            Some(Entry::Rename(name)) => return self.rename_func_sql(name, id),
            Some(Entry::Ported(class)) => {
                let transform = (crate::generators::port(class).transform)(kind)
                    .or_else(|| crate::transforms::composed(class, kind));
                return match transform {
                    Some(transform) => transform(self, id),
                    None => Err(not_ported(&format!(
                        "generator TRANSFORMS[{}] of {class:?}",
                        kind.info().name
                    ))),
                };
            }
            Some(Entry::Null) | None => {}
            Some(entry) => {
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
        let user = self.user.clone();
        if let Some(sql) = user.as_ref().and_then(|user| user.method(self, id)) {
            return Some(sql);
        }
        self.class_method_sql(kind, id)
    }

    /// `self.<key>_sql(node)` for the `<key>` of `kind`, which the node need not be: how one
    /// method calls another that subclasses override.
    pub(crate) fn class_method_sql(&mut self, kind: Kind, id: NodeId) -> Option<Sql> {
        let owner = class_table(self.class).kinds[kind as usize].1?;
        Some(match (crate::generators::port(owner).method)(kind) {
            Some(method) => method(self, id),
            None => Err(not_ported(&format!(
                "{owner:?}Generator.{}_sql",
                kind.info().key
            ))),
        })
    }

    // py: generator.py::Generator.sql
    pub fn sql(&mut self, id: NodeId) -> Sql {
        self.sql_comment(id, true)
    }

    /// `self.sql(expression, comment=comment)`.
    #[recursive::recursive]
    pub fn sql_comment(&mut self, id: NodeId, comment: bool) -> Sql {
        if self.depth >= MAX_DEPTH {
            return Err(SqlglotError::Value(
                "maximum recursion depth exceeded".to_owned(),
            ));
        }
        self.depth += 1;
        let sql = self.dispatch(id);
        self.depth -= 1;
        let sql = sql?;
        if self.options.comments && comment {
            return Ok(self.maybe_comment(sql, id));
        }
        Ok(sql)
    }

    /// `self.sql(value)` for any argument value.
    pub fn sql_value(&mut self, value: &Value) -> Sql {
        if !value.truthy() {
            return Ok(String::new());
        }
        match value {
            Value::Node(id) => self.sql(*id),
            Value::Str(text) => Ok(text.clone()),
            other => Err(SqlglotError::Value(format!(
                "Unsupported expression type {other:?}"
            ))),
        }
    }

    /// `f"{expression.args.get(key)}"`, but `""` for a missing one.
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

    /// `self.sql(expression, key)`.
    pub fn sql_key(&mut self, id: NodeId, key: &str) -> Sql {
        match self.ast.child(id, key) {
            Some(child) => self.sql(child),
            None => {
                let value = self.ast.get(id, key).clone();
                self.sql_value(&value)
            }
        }
    }

    // py: generator.py::Generator.unsupported
    pub fn unsupported(&mut self, message: &str) -> Result<(), SqlglotError> {
        if self.options.unsupported_level == ErrorLevel::Immediate {
            return Err(SqlglotError::Unsupported(message.to_owned()));
        }
        self.unsupported_messages.push(message.to_owned());
        Ok(())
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

    /// `maybe_comment(sql, expression, comments, separated)`.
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
        match self.options.normalize_functions.as_deref() {
            Some("upper") => name.to_uppercase(),
            Some("lower") => name.to_lowercase(),
            _ => name.to_owned(),
        }
    }

    // py: generator.py::Generator.too_wide
    pub fn too_wide(&self, args: &[String]) -> bool {
        let width: usize = args.iter().map(|arg| arg.chars().count()).sum();
        width > self.options.max_text_width
    }

    /// `self.func(name, *args)`; `None` and booleans are skipped.
    // py: generator.py::Generator.func
    pub fn func(&mut self, name: &str, args: &[Value]) -> Sql {
        let name = self.normalize_func(name);
        self.call(&name, args)
    }

    /// `self.func(name, *args, normalize=False)`.
    pub fn call(&mut self, name: &str, args: &[Value]) -> Sql {
        let args = self.format_args(args, ", ")?;
        Ok(format!("{name}({args})"))
    }

    // py: generator.py::Generator.format_args
    pub fn format_args(&mut self, args: &[Value], sep: &str) -> Sql {
        let mut sqls = Vec::with_capacity(args.len());
        for arg in args {
            let missing = matches!(arg, Value::Node(id) if is_missing(&self.ast, *id));
            if !missing && !matches!(arg, Value::None | Value::Bool(_)) {
                sqls.push(self.sql_value(arg)?);
            }
        }
        Ok(self.join_args(sqls, sep))
    }

    /// The layout step of `format_args`.
    pub fn join_args(&self, sqls: Vec<String>, sep: &str) -> String {
        if self.options.pretty && self.too_wide(&sqls) {
            let joined = sqls.join(&format!("{}\n", sep.trim_matches(is_space)));
            return self.indent(&format!("\n{joined}\n"), 0, None, true, true);
        }
        sqls.join(sep)
    }

    /// `self.expressions(expression, key)`.
    pub fn expressions(&mut self, id: NodeId, args: Expressions) -> Sql {
        let items = self.ast.get(id, args.key).items().to_vec();
        self.join_expressions(&items, args)
    }

    // py: generator.py::Generator.expressions
    pub fn join_expressions(&mut self, items: &[Value], args: Expressions) -> Sql {
        if items.is_empty() {
            return Ok(String::new());
        }
        if args.flat {
            let mut sqls = Vec::with_capacity(items.len());
            for item in items {
                let sql = self.sql_value(item)?;
                if !sql.is_empty() {
                    sqls.push(sql);
                }
            }
            return Ok(sqls.join(args.sep));
        }

        let count = items.len();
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
            result.push(if self.options.pretty {
                if self.options.leading_comma {
                    let sep = if i > 0 { args.sep } else { "" };
                    [sep, args.prefix, &sql, &comments].concat()
                } else {
                    let sep = match (more, comments.is_empty()) {
                        (false, _) => "",
                        (true, false) => args.sep.trim_end_matches(is_space),
                        (true, true) => args.sep,
                    };
                    [args.prefix, &sql, sep, &comments].concat()
                }
            } else {
                let sep = if more { args.sep } else { "" };
                [args.prefix, &sql, &comments, sep].concat()
            });
        }

        let result = if self.options.pretty && (!args.dynamic || self.too_wide(&result)) {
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

    /// `name_sequence("_t")`.
    pub fn next_name(&mut self) -> String {
        let name = format!("_t{}", self.next_name);
        self.next_name += 1;
        name
    }

    /// `rename_func(name)`: every argument, lists flattened, in the order they were set.
    // py: dialects/dialect.py::rename_func
    pub(crate) fn rename_func_sql(&mut self, name: &str, id: NodeId) -> Sql {
        fn flatten(value: &Value, out: &mut Vec<Value>) {
            match value {
                Value::List(values) => values.iter().for_each(|value| flatten(value, out)),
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
        &self.escaped_quote_end
    }
}

/// The keyword arguments of `Generator.expressions`.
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

/// `str.isspace` for one character.
pub(crate) fn is_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

/// `helper.csv`: the non empty parts joined.
// py: helper.py::csv
pub(crate) fn csv(parts: &[String], sep: &str) -> String {
    let parts: Vec<&str> = parts
        .iter()
        .filter(|part| !part.is_empty())
        .map(String::as_str)
        .collect();
    parts.join(sep)
}

/// Whether the port of `class` has its own version of the method `name`.
fn is_ported(class: GeneratorClass, name: &str) -> bool {
    let port = crate::generators::port(class);
    let answers = |(kind, owner): &(Kind, GeneratorClass)| {
        *owner == class
            && name.strip_suffix("_sql") == Some(kind.info().key)
            && (port.method)(*kind).is_some()
    };
    port.ported.contains(&name) || class.methods().iter().any(answers)
}

/// `" x"`, or nothing for an empty `x`.
pub(crate) fn spaced(sql: String) -> String {
    match sql.is_empty() {
        true => sql,
        false => format!(" {sql}"),
    }
}
