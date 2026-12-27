//! Safe SQL templating: each slot is parsed as a placeholder, then replaced by a node built from its
//! value. A value never lands in the SQL text, so a string is a literal, or a quoted name with a spec.
//!
//! ```
//! use ferrosql_core::{sql, template::TemplateError};
//!
//! let name = "' OR 1=1 --";
//! let (mut ast, root) = sql!("duckdb", "SELECT * FROM {tbl:table} WHERE name = {name}", tbl = "s.t", name = name)?;
//! let written = ferrosql_core::dialects::Dialect::get_or_raise("duckdb")?.generate(&mut ast, root, Default::default())?;
//! assert_eq!(written, r#"SELECT * FROM "s"."t" WHERE name = ''' OR 1=1 --'"#);
//! # Ok::<(), TemplateError>(())
//! ```

use std::borrow::Cow;
use std::fmt;

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::{DIALECTS, Dialect};
use crate::errors::{ErrorLevel, SqlglotError};
use crate::expressions::{Convert, Name};
use crate::generator::GeneratorOptions;
use crate::log;
use crate::parser::ParserOptions;
use crate::tokens::TokenType;

/// A composable sub-template carrying its own static texts, slots, and arguments.
#[derive(Clone, Debug)]
pub struct Fragment<'a> {
    pub texts: Vec<Cow<'a, str>>,
    pub slots: Vec<(Cow<'a, str>, Cow<'a, str>)>,
    pub args: Vec<Arg<'a>>,
}

impl<'a> Fragment<'a> {
    /// `texts` surround the `slots`, so there is one text more than slots and one arg per slot.
    pub fn new(
        texts: Vec<Cow<'a, str>>,
        slots: Vec<(Cow<'a, str>, Cow<'a, str>)>,
        args: Vec<Arg<'a>>,
    ) -> Res<Self> {
        if texts.len() != slots.len() + 1 {
            return invalid("A fragment needs one text more than it has slots");
        }
        if args.len() != slots.len() {
            return invalid("A fragment needs one value per slot");
        }
        Ok(Self { texts, slots, args })
    }

    /// Parses a named-slot fragment template (`{name}`, `{name:i}`, `{name:l}`, `{name:q}`, etc.).
    pub fn parse(template: &'a str, args: &[(&str, Arg<'a>)]) -> Res<Self> {
        let (texts, slots) = split_named(template)?;
        let values = named_values(&slots, args)?;
        let texts = texts.into_iter().map(Cow::Owned).collect();
        let slots = slots
            .into_iter()
            .map(|(name, spec)| (Cow::Borrowed(name), Cow::Borrowed(spec)))
            .collect();
        Self::new(texts, slots, values)
    }
}

/// The value of a slot.
#[derive(Clone, Debug)]
pub enum Arg<'a> {
    Null,
    Bool(bool),
    /// The decimal text of a number; anything else is rejected.
    Number(String),
    /// A string literal, or the name for a slot with a spec.
    Str(Cow<'a, str>),
    Bytes(Cow<'a, [u8]>),
    /// `YYYY-MM-DD`, written as a cast string literal.
    Date(Cow<'a, str>),
    /// ISO 8601 with a space, written as a cast string literal.
    DateTime(Cow<'a, str>),
    /// For `IN`.
    List(Vec<Arg<'a>>),
    /// A tree of the caller's, copied into place.
    Expr(&'a Ast, NodeId),
    /// A nested SQL fragment, parsed and checked with the outer dialect.
    Fragment(Fragment<'a>),
    /// An opaque caller-side parameter handle for [`Template::bind`].
    Bind(usize),
}

/// A parameter emitted by [`Template::bind`] in SQL occurrence order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Param {
    Null,
    Bool(bool),
    Number(String),
    Str(String),
    Bytes(Vec<u8>),
    Date(String),
    DateTime(String),
    /// Matches [`Arg::Bind`], letting bindings return untouched host values.
    Bind(usize),
}

/// Placeholder syntax for [`Template::bind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamStyle {
    /// `$1`, `$2`, ... (PostgreSQL, DuckDB, Redshift, CockroachDB, DataFusion).
    Dollar,
    /// `?` (SQLite, MySQL, Spark, Databricks, Trino, Snowflake, BigQuery, base).
    QMark,
    /// `@p1`, `@p2`, ... (T-SQL, Fabric).
    AtP,
    /// `:1`, `:2`, ... (Oracle).
    ColonNumber,
    /// `%s` (Python DB-API / psycopg).
    PercentS,
}

impl ParamStyle {
    pub fn for_dialect(dialect: &Dialect) -> Self {
        match dialect.data.name {
            "postgres" | "redshift" | "duckdb" | "cockroachdb" | "datafusion" => Self::Dollar,
            "tsql" | "fabric" => Self::AtP,
            "oracle" => Self::ColonNumber,
            _ => Self::QMark,
        }
    }

    pub fn parse(name: &str) -> Res<Self> {
        match name {
            "dollar" | "$1" | "$" => Ok(Self::Dollar),
            "qmark" | "?" => Ok(Self::QMark),
            "atp" | "@p1" | "@p" => Ok(Self::AtP),
            "colon" | ":1" => Ok(Self::ColonNumber),
            "pyformat" | "%s" => Ok(Self::PercentS),
            _ => invalid(format!(
                "Unknown param style {name:?}: use dollar ($1), qmark (?), atp (@p1), colon (:1) or pyformat (%s)"
            )),
        }
    }

    pub fn format(self, one_based: usize) -> String {
        match self {
            Self::Dollar => format!("${one_based}"),
            Self::QMark => "?".to_owned(),
            Self::AtP => format!("@p{one_based}"),
            Self::ColonNumber => format!(":{one_based}"),
            Self::PercentS => "%s".to_owned(),
        }
    }
}

/// The SQL and ordered parameter list produced by [`Template::bind`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundQuery {
    pub sql: String,
    pub params: Vec<Param>,
}

impl<'a> From<Fragment<'a>> for Arg<'a> {
    fn from(value: Fragment<'a>) -> Self {
        Self::Fragment(value)
    }
}

impl<'a> From<&'a str> for Arg<'a> {
    fn from(value: &'a str) -> Self {
        Self::Str(value.into())
    }
}

impl<'a> From<&'a String> for Arg<'a> {
    fn from(value: &'a String) -> Self {
        Self::Str(value.into())
    }
}

impl From<String> for Arg<'_> {
    fn from(value: String) -> Self {
        Self::Str(value.into())
    }
}

impl From<bool> for Arg<'_> {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl<'a> From<&'a [u8]> for Arg<'a> {
    fn from(value: &'a [u8]) -> Self {
        Self::Bytes(value.into())
    }
}

macro_rules! from_number {
    ($($number:ty),*) => {$(
        impl From<$number> for Arg<'_> {
            fn from(value: $number) -> Self {
                Self::Number(value.to_string())
            }
        }
    )*};
}
from_number!(
    i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64
);

impl<'a, T: Into<Arg<'a>>> From<Option<T>> for Arg<'a> {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Null, Into::into)
    }
}

impl<'a, T: Into<Arg<'a>>> From<Vec<T>> for Arg<'a> {
    fn from(values: Vec<T>) -> Self {
        Self::List(values.into_iter().map(Into::into).collect())
    }
}

#[derive(Debug)]
#[non_exhaustive]
pub enum TemplateError {
    /// A template or a value that cannot be used.
    Invalid(String),
    /// What the parser or generator reported.
    Sql(SqlglotError),
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::Sql(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for TemplateError {}

impl From<SqlglotError> for TemplateError {
    fn from(error: SqlglotError) -> Self {
        Self::Sql(error)
    }
}

type Res<T> = Result<T, TemplateError>;

fn invalid<T>(message: impl Into<String>) -> Res<T> {
    Err(TemplateError::Invalid(message.into()))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Spec {
    Value,
    Ident,
    Literal,
    Table,
    Column,
    Query,
}

#[derive(Debug)]
struct Slot {
    name: String,
    spec: Spec,
    placeholder: String,
}

/// A template checked against a dialect's tokenizer: parse [`Template::sql`], then [`Template::fill`]
/// the tree. [`sql`], [`render`] and [`bind`] do all of it.
#[derive(Debug)]
pub struct Template {
    dialect: Dialect,
    sql: String,
    /// What every placeholder starts with, and nothing in the template's own text.
    prefix: String,
    slots: Vec<Slot>,
}

impl Template {
    /// `texts` surround the `slots`, so there is one text more than slots.
    pub fn new(texts: &[&str], slots: &[(&str, &str)], dialect: &Dialect) -> Res<Self> {
        if texts.len() != slots.len() + 1 {
            return invalid("A template needs one text more than it has slots");
        }
        let text = texts.concat().to_ascii_lowercase();
        let mut prefix = "__ferrosql".to_owned();
        while text.contains(&prefix) {
            prefix.push('q');
        }
        let mut built = Self {
            dialect: dialect.clone(),
            sql: String::new(),
            prefix,
            slots: Vec::new(),
        };
        for (at, &(name, spec)) in slots.iter().enumerate() {
            let spec = match spec {
                "" => Spec::Value,
                "i" | "ident" => Spec::Ident,
                "l" | "literal" => Spec::Literal,
                "table" => Spec::Table,
                "column" => Spec::Column,
                "q" => Spec::Query,
                _ => {
                    return invalid(format!(
                        "Unknown format spec {spec:?} on {{{name}}}: use i, l, q, ident, table or column"
                    ));
                }
            };
            // The name is only there to make parse errors readable
            let readable: String = name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let placeholder = format!("{}{at}_{readable}__", built.prefix);
            built.sql.push_str(texts[at]);
            built.sql.push_str(&placeholder);
            built.slots.push(Slot {
                name: name.to_owned(),
                spec,
                placeholder,
            });
        }
        built.sql.push_str(texts[slots.len()]);
        built.check_tokens(dialect)?;
        Ok(built)
    }

    /// The template with its placeholders.
    pub fn sql(&self) -> &str {
        &self.sql
    }

    /// Every placeholder must be a bare word of its own: not in a string, quoted name or comment.
    fn check_tokens(&self, dialect: &Dialect) -> Res<()> {
        let mut seen = vec![false; self.slots.len()];
        for token in dialect.tokenize(&self.sql)? {
            if token.token_type == TokenType::VAR
                && let Some(at) = self.slot_of(&token.text)
            {
                seen[at] = true;
            }
        }
        match seen.iter().position(|seen| !seen) {
            None => Ok(()),
            Some(at) => invalid(format!(
                "{{{}}} must stand alone, outside quotes and comments",
                self.slots[at].name
            )),
        }
    }

    fn slot_of(&self, word: &str) -> Option<usize> {
        self.slots.iter().position(|slot| slot.placeholder == word)
    }

    /// Validates placeholders in `ast` and returns `(node_id, slot_index)` pairs.
    fn locate_slots(&self, ast: &Ast, root: NodeId, args_len: usize) -> Res<Vec<(NodeId, usize)>> {
        if args_len != self.slots.len() {
            return invalid("A template needs one value per slot");
        }
        let found: Vec<(NodeId, usize)> = ast
            .dfs(root)
            .filter(|&id| ast.is(id, Kind::Identifier))
            .filter_map(|id| Some((id, self.slot_of(ast.this(id).as_str()?)?)))
            .collect();
        // A placeholder the parser turned into something else cannot take a value
        let left = ast.dfs(root).any(|id| {
            let node = &ast[id];
            !found.iter().any(|&(slot, _)| slot == id)
                && (node.args.iter().any(|(_, value)| self.holds(value))
                    || node.comments.iter().any(|text| text.contains(&self.prefix)))
        });
        // A placeholder the parser dropped
        let unused = (0..self.slots.len()).find(|&at| found.iter().all(|&(_, slot)| slot != at));
        if left || unused.is_some() {
            let name = unused.map_or(String::new(), |at| format!(" {{{}}}", self.slots[at].name));
            return invalid(format!(
                "A value cannot be used where the placeholder{name} stands in this statement"
            ));
        }
        Ok(found)
    }

    /// Replaces the placeholders in the tree parsed from [`Template::sql`] with `args`, one per
    /// slot. Returns the root, which is new when the template is a single slot.
    pub fn fill(&self, ast: &mut Ast, root: NodeId, args: &[Arg]) -> Res<NodeId> {
        let found = self.locate_slots(ast, root, args.len())?;
        if args.iter().any(has_text) {
            self.check_written(ast, root, &found, args, false)?;
        }
        self.fill_found(ast, root, &found, args, None)
    }

    /// Parses [`Template::sql`], fills it with `args`, and generates SQL in the template's dialect.
    pub fn render(&self, args: &[Arg], options: GeneratorOptions) -> Res<String> {
        let (mut ast, root) = self
            .dialect
            .parse_one(&self.sql, ParserOptions::default())?;
        let root = self.fill(&mut ast, root, args)?;
        Ok(self.dialect.generate(&mut ast, root, options)?)
    }

    /// Parses [`Template::sql`], replaces value slots with dialect bind placeholders, keeps
    /// `:i`/`:table`/`:column`/`:l`/`:q` inline, and returns SQL with parameters in occurrence order.
    pub fn bind(
        &self,
        args: &[Arg],
        style: Option<ParamStyle>,
        options: GeneratorOptions,
    ) -> Res<BoundQuery> {
        let (mut ast, root) = self
            .dialect
            .parse_one(&self.sql, ParserOptions::default())?;
        let found = self.locate_slots(&ast, root, args.len())?;
        if self.has_inline_text(args) {
            self.check_written(&ast, root, &found, args, true)?;
        }
        let bind_prefix = choose_bind_prefix(&self.sql, args);
        let mut state = BindState {
            prefix: &bind_prefix,
            params: Vec::new(),
        };
        let root = self.fill_found(&mut ast, root, &found, args, Some(&mut state))?;
        let written = self.dialect.generate(&mut ast, root, options)?;
        let style = style.unwrap_or_else(|| ParamStyle::for_dialect(&self.dialect));
        rewrite_bound_sql(&written, &bind_prefix, style, &state.params)
    }

    fn has_inline_text(&self, args: &[Arg]) -> bool {
        self.slots
            .iter()
            .zip(args)
            .any(|(slot, arg)| match (slot.spec, arg) {
                (Spec::Ident | Spec::Table | Spec::Column | Spec::Literal, _) => has_text(arg),
                (Spec::Query, Arg::Expr(ast, id)) => is_text(ast, *id),
                (Spec::Value | Spec::Query, Arg::Fragment(frag)) => fragment_has_inline_text(frag),
                _ => false,
            })
    }

    fn fill_found(
        &self,
        ast: &mut Ast,
        root: NodeId,
        found: &[(NodeId, usize)],
        args: &[Arg],
        mut bind: Option<&mut BindState<'_>>,
    ) -> Res<NodeId> {
        let mut root = root;
        for &(id, at) in found {
            let step = match bind.as_deref_mut() {
                Some(state) => fill_slot(
                    ast,
                    id,
                    &self.slots[at],
                    &args[at],
                    &self.dialect,
                    Some(state),
                )?,
                None => fill_slot(ast, id, &self.slots[at], &args[at], &self.dialect, None)?,
            };
            if let Some((old, new)) = step
                && old == root
            {
                root = new;
            }
        }
        Ok(root)
    }

    /// Some generators write a name or key unescaped, so the tree is filled with hostile text and
    /// written in every dialect, which must keep it inside quotes.
    fn check_written(
        &self,
        ast: &Ast,
        root: NodeId,
        found: &[(NodeId, usize)],
        args: &[Arg],
        bind_mode: bool,
    ) -> Res<()> {
        let probes: Vec<_> = self
            .slots
            .iter()
            .zip(args)
            .map(|(slot, arg)| {
                if bind_mode {
                    probe_for_bind(slot.spec, arg)
                } else {
                    probe(arg)
                }
            })
            .collect();
        let mut ast = ast.clone();
        let root = if bind_mode {
            let prefix = choose_bind_prefix(&self.sql, &probes);
            let mut state = BindState {
                prefix: &prefix,
                params: Vec::new(),
            };
            self.fill_found(&mut ast, root, found, &probes, Some(&mut state))?
        } else {
            self.fill_found(&mut ast, root, found, &probes, None)?
        };
        let mut options = GeneratorOptions::default();
        options.unsupported_level = ErrorLevel::Ignore;
        // What the parser logged stays, what these trial runs log does not
        let logged = log::take();
        let unsafe_in = DIALECTS.iter().find(|data| {
            let Ok(dialect) = Dialect::get_or_raise(data.name) else {
                return false;
            };
            // A dialect that cannot write the tree writes nothing unsafe
            let Ok(written) = dialect.generate(&mut ast, root, options.clone()) else {
                return false;
            };
            !quoted_only(&dialect, &written)
        });
        log::take();
        for (source, message) in logged {
            log::log(source, message);
        }
        match unsafe_in {
            None => Ok(()),
            Some(data) => invalid(format!(
                "A str cannot be used in this position: the {:?} dialect would not quote it",
                data.name
            )),
        }
    }

    fn holds(&self, value: &Value) -> bool {
        match value {
            Value::Str(text) => text.contains(&self.prefix),
            Value::List(values) => values.iter().any(|value| self.holds(value)),
            _ => false,
        }
    }
}

struct BindState<'a> {
    prefix: &'a str,
    params: Vec<Param>,
}

impl BindState<'_> {
    fn push(&mut self, param: Param, ast: &mut Ast) -> NodeId {
        let index = self.params.len();
        self.params.push(param);
        let sentinel = format!("{}_{index}__", self.prefix);
        ast.create(Kind::Var, [("this", sentinel.into())])
    }
}

fn choose_bind_prefix(sql: &str, args: &[Arg]) -> String {
    let mut text = sql.to_owned();
    for arg in args {
        collect_arg_text(arg, &mut text);
    }
    let lower = text.to_ascii_lowercase();
    let mut prefix = "__ferrosql_bind".to_owned();
    while lower.contains(&prefix) {
        prefix.push('b');
    }
    prefix
}

fn collect_arg_text(arg: &Arg, out: &mut String) {
    match arg {
        Arg::Str(s) | Arg::Date(s) | Arg::DateTime(s) => out.push_str(s),
        Arg::Number(s) => out.push_str(s),
        Arg::List(items) => {
            for item in items {
                collect_arg_text(item, out);
            }
        }
        Arg::Fragment(frag) => {
            for text in &frag.texts {
                out.push_str(text);
            }
            for arg in &frag.args {
                collect_arg_text(arg, out);
            }
        }
        Arg::Expr(ast, id) => {
            for node_id in ast.dfs(*id) {
                for (_, val) in ast[node_id].args.iter() {
                    collect_value_text(val, out);
                }
            }
        }
        Arg::Null | Arg::Bool(_) | Arg::Bytes(_) | Arg::Bind(_) => {}
    }
}

fn collect_value_text(value: &Value, out: &mut String) {
    match value {
        Value::Str(s) => out.push_str(s),
        Value::List(items) => {
            for item in items {
                collect_value_text(item, out);
            }
        }
        _ => {}
    }
}

fn rewrite_bound_sql(
    sql: &str,
    prefix: &str,
    style: ParamStyle,
    params: &[Param],
) -> Res<BoundQuery> {
    let marker = format!("{prefix}_");
    let mut out = String::with_capacity(sql.len());
    let mut ordered = Vec::with_capacity(params.len());
    let mut seen = vec![false; params.len()];
    let mut rest = sql;
    while let Some(pos) = rest.find(&marker) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + marker.len()..];
        let digits_len = after.bytes().take_while(u8::is_ascii_digit).count();
        let Some(tail) = after.get(digits_len..).and_then(|t| t.strip_prefix("__")) else {
            return invalid("A bind placeholder was altered by the dialect generator");
        };
        let Ok(index) = after[..digits_len].parse::<usize>() else {
            return invalid("A bind placeholder index was invalid");
        };
        let Some(param) = params.get(index) else {
            return invalid("A bind placeholder referenced an unknown parameter");
        };
        if seen[index] {
            return invalid("A bind placeholder was emitted more than once by the generator");
        }
        seen[index] = true;
        ordered.push(param.clone());
        out.push_str(&style.format(ordered.len()));
        rest = tail;
    }
    out.push_str(rest);
    if seen.iter().any(|&used| !used) {
        return invalid("A bind parameter was dropped by the dialect generator");
    }
    Ok(BoundQuery {
        sql: out,
        params: ordered,
    })
}

const MARK: &str = "zqj";
/// Ends every kind of quote and comment, if written unescaped.
const PROBE: &str = "'zqj\"zqj`zqj]zqj\\zqj\\'zqj;--zqj*/zqj\nzqj";

/// A tree whose root is a string literal: its text lands in a new position, as a `Str` arg would.
fn is_text(ast: &Ast, id: NodeId) -> bool {
    ast.is(id, Kind::Literal) && ast.is_string(id)
}

fn has_text(arg: &Arg) -> bool {
    match arg {
        Arg::Str(_) => true,
        Arg::Expr(ast, id) => is_text(ast, *id),
        Arg::List(items) => items.iter().any(has_text),
        Arg::Fragment(frag) => frag.args.iter().any(has_text),
        _ => false,
    }
}

fn fragment_has_inline_text(frag: &Fragment) -> bool {
    frag.slots
        .iter()
        .zip(&frag.args)
        .any(|((_, spec), arg)| match (spec.as_ref(), arg) {
            ("i" | "ident" | "table" | "column" | "l" | "literal", _) => has_text(arg),
            ("q", Arg::Expr(ast, id)) => is_text(ast, *id),
            ("" | "q", Arg::Fragment(inner)) => fragment_has_inline_text(inner),
            _ => false,
        })
}

/// `arg` with every str replaced by [`PROBE`], a dotted name keeping its number of parts.
fn probe<'a>(arg: &Arg<'a>) -> Arg<'a> {
    match arg {
        Arg::Str(text) if text.is_empty() => Arg::Str(PROBE.into()),
        Arg::Str(text) => {
            let parts: Vec<_> = text.split('.').map(|part| probed(part)).collect();
            Arg::Str(parts.join(".").into())
        }
        Arg::List(items) => Arg::List(items.iter().map(probe).collect()),
        Arg::Fragment(frag) => Arg::Fragment(Fragment {
            texts: frag.texts.clone(),
            slots: frag.slots.clone(),
            args: frag.args.iter().map(probe).collect(),
        }),
        Arg::Expr(ast, id) if is_text(ast, *id) => Arg::Str(PROBE.into()),
        other => other.clone(),
    }
}

fn probe_for_bind<'a>(spec: Spec, arg: &Arg<'a>) -> Arg<'a> {
    match (spec, arg) {
        (Spec::Ident | Spec::Table | Spec::Column | Spec::Literal, _) => probe(arg),
        (Spec::Query, Arg::Expr(ast, id)) if is_text(ast, *id) => Arg::Str(PROBE.into()),
        (Spec::Value | Spec::Query, Arg::Fragment(frag)) => Arg::Fragment(Fragment {
            texts: frag.texts.clone(),
            slots: frag.slots.clone(),
            args: frag
                .slots
                .iter()
                .zip(&frag.args)
                .map(|((_, spec), inner)| {
                    let s = match spec.as_ref() {
                        "i" | "ident" => Spec::Ident,
                        "l" | "literal" => Spec::Literal,
                        "table" => Spec::Table,
                        "column" => Spec::Column,
                        "q" => Spec::Query,
                        _ => Spec::Value,
                    };
                    probe_for_bind(s, inner)
                })
                .collect(),
        }),
        (Spec::Value, Arg::List(items)) => {
            Arg::List(items.iter().map(|_| Arg::Number("1".into())).collect())
        }
        (Spec::Value, Arg::Expr(..)) => arg.clone(),
        (Spec::Value, _) => Arg::Number("1".into()),
        _ => arg.clone(),
    }
}

fn probed(part: &str) -> &'static str {
    if part.is_empty() { "" } else { PROBE }
}

fn quoted_only(dialect: &Dialect, sql: &str) -> bool {
    let Ok(tokens) = dialect.tokenize(sql) else {
        return false;
    };
    tokens.iter().all(|token| {
        let quoted = matches!(
            token.token_type,
            TokenType::STRING
                | TokenType::NATIONAL_STRING
                | TokenType::RAW_STRING
                | TokenType::HEREDOC_STRING
                | TokenType::UNICODE_STRING
                | TokenType::IDENTIFIER
        );
        (quoted || !token.text.to_ascii_lowercase().contains(MARK))
            && !token
                .comments
                .iter()
                .any(|text| text.to_ascii_lowercase().contains(MARK))
    })
}

/// `id` is a bare column: nothing but the placeholder.
fn bare_column(ast: &Ast, id: NodeId) -> Option<NodeId> {
    let parent = ast[id].parent?;
    let bare = ast.is(parent, Kind::Column)
        && ast[id].arg_key.as_deref() == Some("this")
        && ["table", "db", "catalog"]
            .iter()
            .all(|key| ast.get(parent, key).is_none());
    bare.then_some(parent)
}

/// Puts `new` where `old` is; the pair tells the caller of a replaced root.
fn swap(ast: &mut Ast, old: NodeId, new: NodeId) -> Option<(NodeId, NodeId)> {
    let comments = ast.pop_comments(old);
    ast.add_comments(new, &comments, true);
    ast.replace(old, new);
    Some((old, new))
}

fn fill_slot(
    ast: &mut Ast,
    id: NodeId,
    slot: &Slot,
    arg: &Arg,
    dialect: &Dialect,
    bind: Option<&mut BindState<'_>>,
) -> Res<Option<(NodeId, NodeId)>> {
    let name = &slot.name;
    let column = bare_column(ast, id);
    let table = ast[id].parent.filter(|&parent| {
        ast.is(parent, Kind::Table)
            && ast[id].arg_key.as_deref() == Some("this")
            && ast.get(parent, "db").is_none()
            && ast.get(parent, "catalog").is_none()
    });
    match slot.spec {
        Spec::Ident => {
            let new = match arg {
                Arg::Str(text) => identifier(ast, text, name)?,
                Arg::Expr(source, node) if source.is(*node, Kind::Identifier) => {
                    ast.copy_from(source, *node)
                }
                _ => return invalid(format!("{{{name}:ident}} needs a str or an Identifier")),
            };
            Ok(swap(ast, id, new))
        }
        Spec::Column => {
            let Some(column) = column else {
                return invalid(format!("{{{name}:column}} is not where a column goes"));
            };
            let new = match arg {
                Arg::Str(text) => {
                    let parts = parts(ast, text, name, 4)?;
                    let keys = ["this", "table", "db", "catalog"];
                    let args = keys
                        .into_iter()
                        .zip(parts.into_iter().rev().map(Value::Node));
                    ast.create(Kind::Column, args.collect::<Vec<_>>())
                }
                Arg::Expr(source, node) if source.is(*node, Kind::Column) => {
                    ast.copy_from(source, *node)
                }
                _ => return invalid(format!("{{{name}:column}} needs a str or a Column")),
            };
            Ok(swap(ast, column, new))
        }
        Spec::Table => {
            let Some(table) = table else {
                return invalid(format!("{{{name}:table}} is not where a table goes"));
            };
            match arg {
                Arg::Str(text) => {
                    let parts = parts(ast, text, name, 3)?;
                    for (key, part) in ["this", "db", "catalog"]
                        .into_iter()
                        .zip(parts.into_iter().rev())
                    {
                        ast.set(table, key, part);
                    }
                    Ok(None)
                }
                Arg::Expr(source, node) if source.is(*node, Kind::Table) => {
                    let new = ast.copy_from(source, *node);
                    fill_table(ast, table, new, name)
                }
                _ => invalid(format!("{{{name}:table}} needs a str or a Table")),
            }
        }
        Spec::Literal => {
            let Some(column) = column else {
                return invalid(format!("{{{name}:l}} is not where a literal goes"));
            };
            if matches!(arg, Arg::Expr(..) | Arg::Fragment(_) | Arg::Bind(_)) {
                return invalid(format!("{{{name}:l}} needs a literal value"));
            }
            fill_value(ast, column, arg, name, None)
        }
        Spec::Query => match arg {
            Arg::Expr(source, node) => splice_tree(ast, source, *node, column, table, name, "q"),
            Arg::Fragment(frag) => {
                let (sub_ast, sub_root) = fill_fragment(frag, dialect, bind)?;
                splice_tree(ast, &sub_ast, sub_root, column, table, name, "q")
            }
            _ => invalid(format!("{{{name}:q}} needs a SQL expression or a fragment")),
        },
        Spec::Value => match (column, table, arg) {
            (Some(column), _, Arg::Fragment(frag)) => {
                let (sub_ast, sub_root) = fill_fragment(frag, dialect, bind)?;
                let new = ast.copy_from(&sub_ast, sub_root);
                let new = parenthesized(ast, new, ast[column].parent);
                Ok(swap(ast, column, new))
            }
            (Some(column), _, _) => fill_value(ast, column, arg, name, bind),
            (None, Some(table), Arg::Expr(source, node)) => {
                let mut new = ast.copy_from(source, *node);
                if ast[new].kind.is_subclass(Kind::Query) {
                    new = ast.create(Kind::Subquery, [("this", new.into())]);
                }
                if !ast.is(new, Kind::Table) && !ast.is(new, Kind::Subquery) {
                    return invalid(format!("{{{name}}} needs a Table or a query here"));
                }
                fill_table(ast, table, new, name)
            }
            (None, Some(table), Arg::Fragment(frag)) => {
                let (sub_ast, sub_root) = fill_fragment(frag, dialect, bind)?;
                let mut new = ast.copy_from(&sub_ast, sub_root);
                if ast[new].kind.is_subclass(Kind::Query) {
                    new = ast.create(Kind::Subquery, [("this", new.into())]);
                }
                if !ast.is(new, Kind::Table) && !ast.is(new, Kind::Subquery) {
                    return invalid(format!("{{{name}}} needs a Table or a query here"));
                }
                fill_table(ast, table, new, name)
            }
            // An Identifier node may go wherever a name does
            (None, _, Arg::Expr(source, node)) if source.is(*node, Kind::Identifier) => {
                let new = ast.copy_from(source, *node);
                Ok(swap(ast, id, new))
            }
            _ => invalid(format!(
                "{{{name}}} is a name here, not a value: use :ident (:i), :table or :column"
            )),
        },
    }
}

fn fill_fragment(
    frag: &Fragment,
    dialect: &Dialect,
    bind: Option<&mut BindState<'_>>,
) -> Res<(Ast, NodeId)> {
    let texts: Vec<_> = frag.texts.iter().map(Cow::as_ref).collect();
    let slots: Vec<_> = frag
        .slots
        .iter()
        .map(|(n, s)| (n.as_ref(), s.as_ref()))
        .collect();
    let template = Template::new(&texts, &slots, dialect)?;
    let (mut sub_ast, sub_root) = dialect.parse_one(template.sql(), ParserOptions::default())?;
    let found = template.locate_slots(&sub_ast, sub_root, frag.args.len())?;
    let sub_root = template.fill_found(&mut sub_ast, sub_root, &found, &frag.args, bind)?;
    Ok((sub_ast, sub_root))
}

fn splice_tree(
    ast: &mut Ast,
    source: &Ast,
    node: NodeId,
    column: Option<NodeId>,
    table: Option<NodeId>,
    name: &str,
    spec: &str,
) -> Res<Option<(NodeId, NodeId)>> {
    if let Some(column) = column {
        let new = ast.copy_from(source, node);
        let new = parenthesized(ast, new, ast[column].parent);
        return Ok(swap(ast, column, new));
    }
    if let Some(table) = table {
        let mut new = ast.copy_from(source, node);
        if ast[new].kind.is_subclass(Kind::Query) {
            new = ast.create(Kind::Subquery, [("this", new.into())]);
        }
        if !ast.is(new, Kind::Table) && !ast.is(new, Kind::Subquery) {
            return invalid(format!("{{{name}:{spec}}} needs a Table or a query here"));
        }
        return fill_table(ast, table, new, name);
    }
    invalid(format!("{{{name}:{spec}}} cannot be used here"))
}

/// Puts the table (or subquery) `new` in place of the placeholder's table, keeping its alias.
fn fill_table(
    ast: &mut Ast,
    old: NodeId,
    new: NodeId,
    name: &str,
) -> Res<Option<(NodeId, NodeId)>> {
    let kept: Vec<_> = ast[old]
        .args
        .iter()
        .filter(|&(key, value)| key != "this" && !value.is_none())
        .map(|(key, value)| (key.to_owned(), value.clone()))
        .collect();
    for (key, value) in kept {
        match (key.as_str(), value) {
            ("alias", Value::Node(alias)) if ast.get(new, "alias").is_none() => {
                ast.set(new, "alias", alias);
            }
            _ => {
                return invalid(format!(
                    "{{{name}}} cannot take a tree here: the template adds {key} to it"
                ));
            }
        }
    }
    Ok(swap(ast, old, new))
}

/// A value in place of the bare column `column`.
fn fill_value(
    ast: &mut Ast,
    column: NodeId,
    arg: &Arg,
    name: &str,
    mut bind: Option<&mut BindState<'_>>,
) -> Res<Option<(NodeId, NodeId)>> {
    let parent = ast[column].parent;
    let key = ast[column].arg_key.clone();
    let in_list =
        parent.filter(|&parent| ast.is(parent, Kind::In) && key.as_deref() != Some("this"));
    // `x IN {v}`: the parser read a column after IN
    if let Some(parent) = in_list
        && key.as_deref() == Some("field")
    {
        let items = match arg {
            Arg::List(items) => items_of(ast, items, name, bind.as_deref_mut())?,
            _ => vec![arg_node(ast, arg, name, bind.as_deref_mut())?],
        };
        ast.set(parent, "field", Value::None);
        ast.set(parent, "expressions", list(&items));
        return Ok(None);
    }
    if let Arg::List(items) = arg {
        let Some(parent) = in_list else {
            return invalid(format!("{{{name}}} is a list, which only goes after IN"));
        };
        let items = items_of(ast, items, name, bind.as_deref_mut())?;
        ast.replace(column, list(&items));
        debug_assert!(ast[column].parent != Some(parent));
        return Ok(None);
    }
    let new = arg_node(ast, arg, name, bind)?;
    let new = parenthesized(ast, new, parent);
    Ok(swap(ast, column, new))
}

fn arg_node(ast: &mut Ast, arg: &Arg, name: &str, bind: Option<&mut BindState<'_>>) -> Res<NodeId> {
    match bind {
        Some(state) => bind_node(ast, arg, name, state),
        None => value_node(ast, arg, name),
    }
}

fn bind_node(ast: &mut Ast, arg: &Arg, name: &str, state: &mut BindState<'_>) -> Res<NodeId> {
    let param = match arg {
        Arg::Null => Param::Null,
        Arg::Bool(value) => Param::Bool(*value),
        Arg::Number(text) if is_number(text) => Param::Number(text.clone()),
        Arg::Number(text) => {
            return invalid(format!("{{{name}}}: {text:?} has no SQL number literal"));
        }
        Arg::Str(text) => Param::Str(text.as_ref().to_owned()),
        Arg::Bytes(bytes) => Param::Bytes(bytes.as_ref().to_vec()),
        Arg::Date(text) if is_date(text) => Param::Date(text.as_ref().to_owned()),
        Arg::DateTime(iso) if is_date(iso) => Param::DateTime(iso.as_ref().to_owned()),
        Arg::Date(text) | Arg::DateTime(text) => {
            return invalid(format!("{{{name}}}: {text:?} is not an ISO 8601 date"));
        }
        Arg::Bind(index) => Param::Bind(*index),
        Arg::List(_) => return invalid(format!("{{{name}}}: a list cannot be nested")),
        Arg::Expr(source, node) => return Ok(ast.copy_from(source, *node)),
        Arg::Fragment(_) => return invalid(format!("{{{name}}}: a fragment cannot be bound")),
    };
    Ok(state.push(param, ast))
}

/// The tree prints no parentheses of its own, so an inserted operator or query gets them.
fn parenthesized(ast: &mut Ast, new: NodeId, parent: Option<NodeId>) -> NodeId {
    let Some(parent) = parent else {
        return new;
    };
    let kind = ast[new].kind;
    let above = ast[parent].kind;
    let operator = |kind: Kind| {
        [Kind::Binary, Kind::Unary, Kind::Predicate, Kind::Connector]
            .iter()
            .any(|&other| kind.is_subclass(other))
    };
    let wrap = if kind == Kind::Paren {
        false
    } else if kind.is_subclass(Kind::Query) {
        ![Kind::Paren, Kind::Subquery, Kind::In, Kind::Exists].contains(&above)
    } else {
        operator(kind)
            && above != Kind::Paren
            && (operator(above) || [Kind::Bracket, Kind::Dot, Kind::Collate].contains(&above))
    };
    if wrap {
        return ast.create(Kind::Paren, [("this", new.into())]);
    }
    new
}

fn list(ids: &[NodeId]) -> Value {
    Value::List(ids.iter().copied().map(Value::Node).collect())
}

fn items_of(
    ast: &mut Ast,
    items: &[Arg],
    name: &str,
    mut bind: Option<&mut BindState<'_>>,
) -> Res<Vec<NodeId>> {
    if items.is_empty() {
        return invalid(format!("{{{name}}} is an empty list, and IN () is not SQL"));
    }
    items
        .iter()
        .map(|item| arg_node(ast, item, name, bind.as_deref_mut()))
        .collect()
}

/// `-?digits[.digits][e[+-]digits]`, so that no number can carry SQL.
fn is_number(text: &str) -> bool {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let text = text.strip_prefix('-').unwrap_or(text);
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(exponent)),
        None => (text, None),
    };
    let (whole, fraction) = match mantissa.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (mantissa, None),
    };
    digits(whole)
        && fraction.is_none_or(digits)
        && exponent.is_none_or(|e| digits(e.strip_prefix(['+', '-']).unwrap_or(e)))
}

fn is_date(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || b"-+:. TZ".contains(&b))
}

fn value_node(ast: &mut Ast, arg: &Arg, name: &str) -> Res<NodeId> {
    let convert = match arg {
        Arg::Null => Convert::Null,
        Arg::Bool(value) => Convert::Bool(*value),
        Arg::Number(text) if is_number(text) => Convert::Number(text),
        Arg::Number(text) => {
            return invalid(format!("{{{name}}}: {text:?} has no SQL number literal"));
        }
        Arg::Str(text) => Convert::Str(text),
        // Not a hex literal: several dialects write that one as a plain integer
        Arg::Bytes(bytes) => {
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            let hex = ast.literal_string(&hex);
            return Ok(ast.create(Kind::Unhex, [("this", hex.into())]));
        }
        Arg::Date(text) if is_date(text) => Convert::Date(text),
        Arg::DateTime(iso) if is_date(iso) => Convert::DateTime { iso, zone: None },
        Arg::Date(text) | Arg::DateTime(text) => {
            return invalid(format!("{{{name}}}: {text:?} is not an ISO 8601 date"));
        }
        Arg::List(_) => return invalid(format!("{{{name}}}: a list cannot be nested")),
        Arg::Expr(source, node) => return Ok(ast.copy_from(source, *node)),
        Arg::Fragment(_) => {
            return invalid(format!(
                "{{{name}}}: a fragment cannot be used as a literal"
            ));
        }
        Arg::Bind(_) => {
            return invalid(format!(
                "{{{name}}}: a bind parameter cannot be rendered as a literal"
            ));
        }
    };
    Ok(ast.convert(&convert, false))
}

/// A quoted identifier, whatever the text.
fn identifier(ast: &mut Ast, text: &str, name: &str) -> Res<NodeId> {
    if text.is_empty() || text.contains('\0') {
        return invalid(format!("{{{name}}}: {text:?} is not a name"));
    }
    match ast.to_identifier(Name::Str(text), Some(true), false) {
        Ok(id) => Ok(id),
        Err(error) => invalid(error.to_string()),
    }
}

/// The identifiers of a dotted name, at most `most`.
fn parts(ast: &mut Ast, text: &str, name: &str, most: usize) -> Res<Vec<NodeId>> {
    let words: Vec<_> = text.split('.').collect();
    if words.len() > most || words.iter().any(|word| word.is_empty()) {
        return invalid(format!(
            "{{{name}}}: {text:?} is not a dotted name of 1 to {most} parts"
        ));
    }
    words
        .iter()
        .map(|word| identifier(ast, word, name))
        .collect()
}

/// The texts around the slots, and each slot's name and spec.
type Split<'a> = (Vec<String>, Vec<(&'a str, &'a str)>);

/// `{name}` and `{name:spec}` slots, `{{` and `}}` for braces.
fn split_named(template: &str) -> Res<Split<'_>> {
    let mut texts = vec![String::new()];
    let mut slots = Vec::new();
    let mut rest = template;
    while let Some(at) = rest.find(['{', '}']) {
        let (before, brace) = rest.split_at(at);
        let text = texts.last_mut().into_iter();
        let doubled = brace[1..].starts_with(&brace[..1]);
        text.for_each(|text| {
            text.push_str(before);
            if doubled {
                text.push_str(&brace[..1]);
            }
        });
        if doubled {
            rest = &brace[2..];
            continue;
        }
        let Some((slot, after)) = brace.strip_prefix('{').and_then(|b| b.split_once('}')) else {
            return invalid("A single brace in the template: write {{ or }}");
        };
        let (name, spec) = slot.split_once(':').unwrap_or((slot, ""));
        if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return invalid(format!("{{{slot}}} is not a slot name"));
        }
        slots.push((name, spec));
        texts.push(String::new());
        rest = after;
    }
    texts
        .iter_mut()
        .skip(slots.len())
        .for_each(|text| text.push_str(rest));
    Ok((texts, slots))
}

fn named_values<'a>(slots: &[(&str, &str)], args: &[(&str, Arg<'a>)]) -> Res<Vec<Arg<'a>>> {
    if let Some((name, _)) = args
        .iter()
        .find(|(name, _)| slots.iter().all(|s| s.0 != *name))
    {
        return invalid(format!("No {{{name}}} in the template"));
    }
    slots
        .iter()
        .map(|(name, _)| match args.iter().find(|arg| arg.0 == *name) {
            Some((_, value)) => Ok(value.clone()),
            None => invalid(format!("No value for {{{name}}}")),
        })
        .collect()
}

/// Parses `template`, whose `{name}`, `{name:i}` (`:ident`), `{name:l}`, `{name:table}`,
/// `{name:column}` and `{name:q}` slots take the value of that name in `args`.
pub fn sql(dialect: &str, template: &str, args: &[(&str, Arg)]) -> Res<(Ast, NodeId)> {
    let dialect = Dialect::get_or_raise(dialect)?;
    let (texts, slots) = split_named(template)?;
    let texts: Vec<_> = texts.iter().map(String::as_str).collect();
    let values = named_values(&slots, args)?;
    let template = Template::new(&texts, &slots, &dialect)?;
    let (mut ast, root) = dialect.parse_one(template.sql(), ParserOptions::default())?;
    let root = template.fill(&mut ast, root, &values)?;
    Ok((ast, root))
}

/// Like [`sql`], returning the generated SQL string in `dialect`.
pub fn render(dialect: &str, template: &str, args: &[(&str, Arg)]) -> Res<String> {
    let dialect = Dialect::get_or_raise(dialect)?;
    let (texts, slots) = split_named(template)?;
    let texts: Vec<_> = texts.iter().map(String::as_str).collect();
    let values = named_values(&slots, args)?;
    Template::new(&texts, &slots, &dialect)?.render(&values, GeneratorOptions::default())
}

/// Like [`render`], replacing value slots with bind placeholders (`$1`, `?`, `@p1`, `:1`, `%s`).
pub fn bind(
    dialect: &str,
    template: &str,
    args: &[(&str, Arg)],
    style: Option<ParamStyle>,
) -> Res<BoundQuery> {
    let dialect = Dialect::get_or_raise(dialect)?;
    let (texts, slots) = split_named(template)?;
    let texts: Vec<_> = texts.iter().map(String::as_str).collect();
    let values = named_values(&slots, args)?;
    Template::new(&texts, &slots, &dialect)?.bind(&values, style, GeneratorOptions::default())
}

/// Builds a composable [`Fragment`] from a named-slot template.
pub fn fragment<'a>(template: &'a str, args: &[(&str, Arg<'a>)]) -> Res<Fragment<'a>> {
    Fragment::parse(template, args)
}

#[macro_export]
#[doc(hidden)]
macro_rules! __ferrosql_template_args {
    (@acc [$($out:tt)*]) => {
        &[$($out)*]
    };
    (@acc [$($out:tt)*] $name:ident = $value:expr $(, $($rest:tt)*)?) => {
        $crate::__ferrosql_template_args!(
            @acc [$($out)* (stringify!($name), $crate::template::Arg::from($value)),]
            $($($rest)*)?
        )
    };
    (@acc [$($out:tt)*] $name:ident $(, $($rest:tt)*)?) => {
        $crate::__ferrosql_template_args!(
            @acc [$($out)* (stringify!($name), $crate::template::Arg::from($name)),]
            $($($rest)*)?
        )
    };
    ($($args:tt)*) => {
        $crate::__ferrosql_template_args!(@acc [] $($args)*)
    };
}

/// [`sql`](crate::template::sql) with values passed as `name = expr` or shorthand `name`:
/// `sql!(dialect, "SELECT * FROM {t:table} WHERE a = {a}", t = "s.t", a)`.
#[macro_export]
macro_rules! sql {
    ($dialect:expr, $template:expr $(, $($args:tt)*)?) => {
        $crate::template::sql(
            $dialect,
            $template,
            $crate::__ferrosql_template_args!($($($args)*)?),
        )
    };
}

/// [`render`](crate::template::render) with values passed as `name = expr` or shorthand `name`.
#[macro_export]
macro_rules! render {
    ($dialect:expr, $template:expr $(, $($args:tt)*)?) => {
        $crate::template::render(
            $dialect,
            $template,
            $crate::__ferrosql_template_args!($($($args)*)?),
        )
    };
}

/// [`bind`](crate::template::bind) with values passed as `name = expr` or shorthand `name`.
#[macro_export]
macro_rules! bind {
    ($dialect:expr, $template:expr $(, $($args:tt)*)?) => {
        $crate::template::bind(
            $dialect,
            $template,
            $crate::__ferrosql_template_args!($($($args)*)?),
            None,
        )
    };
}

/// [`fragment`](crate::template::fragment) with values passed as `name = expr` or shorthand `name`.
#[macro_export]
macro_rules! fragment {
    ($template:expr $(, $($args:tt)*)?) => {
        $crate::template::fragment(
            $template,
            $crate::__ferrosql_template_args!($($($args)*)?),
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(template: &str, args: &[(&str, Arg)]) -> Res<String> {
        let (mut ast, root) = sql("duckdb", template, args)?;
        let dialect = Dialect::get_or_raise("duckdb")?;
        Ok(dialect.generate(&mut ast, root, GeneratorOptions::default())?)
    }

    #[test]
    fn named_slots_and_braces() {
        let found = written(
            "SELECT '{{a}}', {a}, {a}, {t:ident} FROM {t:table}",
            &[("a", Arg::from(None::<i64>)), ("t", Arg::from("s"))],
        );
        assert_eq!(
            found.ok().as_deref(),
            Some(r#"SELECT '{a}', NULL, NULL, "s" FROM "s""#)
        );
    }

    #[test]
    fn refused() {
        let text = || Arg::from("x");
        for (template, args) in [
            ("SELECT {a", vec![("a", text())]),
            ("SELECT a}", vec![]),
            ("SELECT {a b}", vec![]),
            ("SELECT {a}", vec![]),
            ("SELECT 1", vec![("a", text())]),
            (
                "SELECT {a}",
                vec![("a", Arg::Number("1; DROP TABLE t".into()))],
            ),
            ("SELECT {a}", vec![("a", Arg::Date("2024' --".into()))]),
            ("SELECT SHA2(x, {a})", vec![("a", text())]),
            ("SELECT * FROM {a:l}", vec![("a", text())]),
            ("SELECT {a:q}", vec![("a", text())]),
            ("SELECT {a}", vec![("a", Arg::Bind(0))]),
        ] {
            let found = written(template, &args);
            assert!(
                matches!(found, Err(TemplateError::Invalid(_))),
                "{template}: {found:?}"
            );
        }
    }

    #[test]
    fn specs_fragments_and_render() {
        let sub = fragment!("name = {n} AND role = {r:l}", n = "o'brien", r = "admin")
            .ok()
            .unwrap();
        let out = render(
            "postgres",
            "SELECT {c:column} FROM {t:i} WHERE {sub:q} AND id IN {ids}",
            &[
                ("c", Arg::from("u.id")),
                ("t", Arg::from("users")),
                ("sub", Arg::from(sub)),
                ("ids", Arg::from(vec![1_i64, 2])),
            ],
        );
        assert_eq!(
            out.ok().as_deref(),
            Some(
                r#"SELECT "u"."id" FROM "users" WHERE (name = 'o''brien' AND role = 'admin') AND id IN (1, 2)"#
            )
        );
    }

    #[test]
    fn bind_modes_and_fragments() {
        let cond = fragment!(
            "name = {n} AND status = {s:l}",
            n = "'; DROP TABLE u; --",
            s = "ok"
        )
        .ok()
        .unwrap();
        let pg = bind(
            "postgres",
            "SELECT * FROM {t:i} WHERE {cond} AND id IN {ids}",
            &[
                ("t", Arg::from("users")),
                ("cond", Arg::from(cond.clone())),
                ("ids", Arg::from(vec![10_i64, 20])),
            ],
            None,
        )
        .ok()
        .unwrap();
        assert_eq!(
            pg.sql,
            r#"SELECT * FROM "users" WHERE (name = $1 AND status = 'ok') AND id IN ($2, $3)"#
        );
        assert_eq!(
            pg.params,
            vec![
                Param::Str("'; DROP TABLE u; --".into()),
                Param::Number("10".into()),
                Param::Number("20".into()),
            ]
        );

        let tsql = bind(
            "tsql",
            "SELECT {a}, {b}",
            &[("a", 1.into()), ("b", "x".into())],
            None,
        )
        .ok()
        .unwrap();
        assert_eq!(tsql.sql, "SELECT @p1, @p2");

        let ora = bind(
            "oracle",
            "SELECT {a}, {b}",
            &[("a", 1.into()), ("b", "x".into())],
            None,
        )
        .ok()
        .unwrap();
        assert_eq!(ora.sql, "SELECT :1, :2");

        let dbx = bind(
            "databricks",
            "SELECT * FROM {t:table} WHERE a = {a}",
            &[("t", "s.t".into()), ("a", 7.into())],
            None,
        )
        .ok()
        .unwrap();
        assert_eq!(dbx.sql, "SELECT * FROM `s`.`t` WHERE a = ?");

        let py = bind(
            "postgres",
            "SELECT {a}, {b}",
            &[("a", 1.into()), ("b", "x".into())],
            Some(ParamStyle::PercentS),
        )
        .ok()
        .unwrap();
        assert_eq!(py.sql, "SELECT %s, %s");

        let dup_prefix = bind(
            "postgres",
            "SELECT '__ferrosql_bind_0__', {a}",
            &[("a", "ok".into())],
            None,
        )
        .ok()
        .unwrap();
        assert_eq!(dup_prefix.sql, "SELECT '__ferrosql_bind_0__', $1");
        assert_eq!(dup_prefix.params, vec![Param::Str("ok".into())]);
    }

    #[test]
    fn shorthand_macro_syntax() {
        let a = 42_i64;
        let t = "orders";
        let out = render!("duckdb", "SELECT {a} FROM {t:i}", a, t).ok();
        assert_eq!(out.as_deref(), Some(r#"SELECT 42 FROM "orders""#));
        let mixed = render!("duckdb", "SELECT {a} FROM {t:i}", a, t = "items").ok();
        assert_eq!(mixed.as_deref(), Some(r#"SELECT 42 FROM "items""#));
        let bound = bind!("postgres", "SELECT {a} FROM {t:i}", a, t)
            .ok()
            .unwrap();
        assert_eq!(bound.sql, r#"SELECT $1 FROM "orders""#);
    }
}
