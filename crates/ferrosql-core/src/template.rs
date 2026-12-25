//! Safe SQL templating, a ferrosql extra: the template is parsed with a placeholder per slot, then
//! each placeholder node is replaced by a node built from its value. A value is never written into
//! the SQL text, so a string is always a literal (or, with a spec, a quoted name).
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
    Table,
    Column,
}

#[derive(Debug)]
struct Slot {
    name: String,
    spec: Spec,
    placeholder: String,
}

/// A template checked against a dialect's tokenizer: parse [`Template::sql`], then [`Template::fill`]
/// the tree. [`sql`] does all of it.
#[derive(Debug)]
pub struct Template {
    sql: String,
    /// What every placeholder starts with, and nothing in the template's own text.
    prefix: String,
    slots: Vec<Slot>,
}

impl Template {
    /// `texts` surround the `slots`, each a name (for messages) and a format spec, so there is one
    /// text more than slots, as in a Python `Template`.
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
            sql: String::new(),
            prefix,
            slots: Vec::new(),
        };
        for (at, &(name, spec)) in slots.iter().enumerate() {
            let spec = match spec {
                "" => Spec::Value,
                "ident" => Spec::Ident,
                "table" => Spec::Table,
                "column" => Spec::Column,
                _ => {
                    return invalid(format!(
                        "Unknown format spec {spec:?} on {{{name}}}: use ident, table or column"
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

    /// Replaces the placeholders in the tree parsed from [`Template::sql`] with `args`, one per
    /// slot. Returns the root, which is new when the template is a single slot.
    pub fn fill(&self, ast: &mut Ast, root: NodeId, args: &[Arg]) -> Res<NodeId> {
        if args.len() != self.slots.len() {
            return invalid("A template needs one value per slot");
        }
        let found: Vec<(NodeId, usize)> = ast
            .dfs(root)
            .filter(|&id| ast.is(id, Kind::Identifier))
            .filter_map(|id| Some((id, self.slot_of(ast.this(id).as_str()?)?)))
            .collect();
        // The placeholder the parser turned into something else, before any value goes in
        let left = ast.dfs(root).any(|id| {
            let node = &ast[id];
            !found.iter().any(|&(slot, _)| slot == id)
                && (node.args.iter().any(|(_, value)| self.holds(value))
                    || node.comments.iter().any(|text| text.contains(&self.prefix)))
        });
        // or dropped
        let unused = (0..self.slots.len()).find(|&at| found.iter().all(|&(_, slot)| slot != at));
        if left || unused.is_some() {
            let name = unused.map_or(String::new(), |at| format!(" {{{}}}", self.slots[at].name));
            return invalid(format!(
                "A value cannot be used where the placeholder{name} stands in this statement"
            ));
        }
        if args.iter().any(has_text) {
            self.check_written(ast, root, &found, args)?;
        }
        self.fill_found(ast, root, &found, args)
    }

    fn fill_found(
        &self,
        ast: &mut Ast,
        root: NodeId,
        found: &[(NodeId, usize)],
        args: &[Arg],
    ) -> Res<NodeId> {
        let mut root = root;
        for &(id, at) in found {
            if let Some((old, new)) = fill_slot(ast, id, &self.slots[at], &args[at])?
                && old == root
            {
                root = new;
            }
        }
        Ok(root)
    }

    /// Not every generator escapes every node's text: some write a function name, a collation or
    /// a JSON key as it is. So the tree is first filled with hostile text and written in every
    /// dialect, and the text must stay inside quotes in all of them. Positions are what matter,
    /// so the caller's own text is never needed here.
    fn check_written(
        &self,
        ast: &Ast,
        root: NodeId,
        found: &[(NodeId, usize)],
        args: &[Arg],
    ) -> Res<()> {
        let probes: Vec<_> = args.iter().map(probe).collect();
        let mut ast = ast.clone();
        let root = self.fill_found(&mut ast, root, found, &probes)?;
        let options = GeneratorOptions {
            unsupported_level: ErrorLevel::Ignore,
            ..GeneratorOptions::default()
        };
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

const MARK: &str = "zqj";
/// Ends every kind of quote and comment, if written unescaped.
const PROBE: &str = "'zqj\"zqj`zqj]zqj\\zqj\\'zqj;--zqj*/zqj\nzqj";

/// A tree whose root is a string literal: its text lands in a new position, like a str.
fn is_text(ast: &Ast, id: NodeId) -> bool {
    ast.is(id, Kind::Literal) && ast.is_string(id)
}

fn has_text(arg: &Arg) -> bool {
    match arg {
        Arg::Str(_) => true,
        Arg::Expr(ast, id) => is_text(ast, *id),
        Arg::List(items) => items.iter().any(has_text),
        _ => false,
    }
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
        Arg::Expr(ast, id) if is_text(ast, *id) => Arg::Str(PROBE.into()),
        other => other.clone(),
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

fn fill_slot(ast: &mut Ast, id: NodeId, slot: &Slot, arg: &Arg) -> Res<Option<(NodeId, NodeId)>> {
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
        Spec::Value => match (column, table, arg) {
            (Some(column), _, _) => fill_value(ast, column, arg, name),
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
            // An Identifier node may go wherever a name does
            (None, _, Arg::Expr(source, node)) if source.is(*node, Kind::Identifier) => {
                let new = ast.copy_from(source, *node);
                Ok(swap(ast, id, new))
            }
            _ => invalid(format!(
                "{{{name}}} is a name here, not a value: use :ident, :table or :column"
            )),
        },
    }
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
            Arg::List(items) => items_of(ast, items, name)?,
            _ => vec![value_node(ast, arg, name)?],
        };
        ast.set(parent, "field", Value::None);
        ast.set(parent, "expressions", list(&items));
        return Ok(None);
    }
    if let Arg::List(items) = arg {
        // `x IN ({v})`
        let Some(parent) = in_list else {
            return invalid(format!("{{{name}}} is a list, which only goes after IN"));
        };
        let items = items_of(ast, items, name)?;
        ast.replace(column, list(&items));
        debug_assert!(ast[column].parent != Some(parent));
        return Ok(None);
    }
    let new = value_node(ast, arg, name)?;
    let new = parenthesized(ast, new, parent);
    Ok(swap(ast, column, new))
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

fn items_of(ast: &mut Ast, items: &[Arg], name: &str) -> Res<Vec<NodeId>> {
    if items.is_empty() {
        return invalid(format!("{{{name}}} is an empty list, and IN () is not SQL"));
    }
    items
        .iter()
        .map(|item| value_node(ast, item, name))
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

/// Parses `template`, whose `{name}`, `{name:ident}`, `{name:table}` and `{name:column}` slots
/// take the value of that name in `args`. See also the [`sql!`](crate::sql!) macro.
pub fn sql(dialect: &str, template: &str, args: &[(&str, Arg)]) -> Res<(Ast, NodeId)> {
    let dialect = Dialect::get_or_raise(dialect)?;
    let (texts, slots) = split_named(template)?;
    let texts: Vec<_> = texts.iter().map(String::as_str).collect();
    if let Some((name, _)) = args
        .iter()
        .find(|(name, _)| slots.iter().all(|s| s.0 != *name))
    {
        return invalid(format!("No {{{name}}} in the template"));
    }
    let values = slots
        .iter()
        .map(|(name, _)| match args.iter().find(|arg| arg.0 == *name) {
            Some((_, value)) => Ok(value.clone()),
            None => invalid(format!("No value for {{{name}}}")),
        })
        .collect::<Res<Vec<_>>>()?;
    let template = Template::new(&texts, &slots, &dialect)?;
    let (mut ast, root) = dialect.parse_one(template.sql(), ParserOptions::default())?;
    let root = template.fill(&mut ast, root, &values)?;
    Ok((ast, root))
}

/// [`sql`](crate::template::sql) with the values written by name:
/// `sql!(dialect, "SELECT * FROM {t:table} WHERE a = {a}", t = "s.t", a = input)`.
#[macro_export]
macro_rules! sql {
    ($dialect:expr, $template:expr $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::template::sql(
            $dialect,
            $template,
            &[$((stringify!($name), $crate::template::Arg::from($value))),*],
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
        ] {
            let found = written(template, &args);
            assert!(
                matches!(found, Err(TemplateError::Invalid(_))),
                "{template}: {found:?}"
            );
        }
    }
}
