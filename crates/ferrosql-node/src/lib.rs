//! Node-API bindings over the public `ferrosql` crate. Only types are converted here; `index.js`
//! turns the thrown JSON into `FerrosqlError`.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

use std::borrow::Cow;

use ferrosql::ast::{Meta, Value};
use ferrosql::batch::Transpiler;
use ferrosql::blocks::{Block, Condition, query_blocks_with};
use ferrosql::check::check_tables;
use ferrosql::dialects::{Dialect, Identify};
use ferrosql::errors::{ErrorLevel, SqlglotError};
use ferrosql::facts::{PredicateColumn, TableRef, function_matches, query_facts_with};
use ferrosql::generator::GeneratorOptions;
use ferrosql::partial_lineage::{
    LineageOptions as CoreLineageOptions, NamedTables, TableSchema, partial_lineage_with,
};
use ferrosql::serde::{Content, DATA_TYPE, Payload, class_name, dump};
use ferrosql::template::{
    Arg, Fragment, Param, ParamStyle, Template, TemplateError, join_fragments,
};
use napi::bindgen_prelude::{AsyncTask, Env, Task};
use napi::{Error, Result};
use napi_derive::napi;
use serde_json::{Map, Value as Json, json};

/// Positions in the SQL as JavaScript counts them: UTF-16 code units.
struct Utf16<'a>(&'a str);

impl Utf16<'_> {
    fn of_byte(&self, byte: usize) -> u32 {
        let before = self.0.char_indices().take_while(|&(at, _)| at < byte);
        count(before.map(|(_, c)| c.len_utf16()).sum())
    }

    /// The offset of every code point, and of the end.
    fn of_chars(&self) -> Vec<u32> {
        let mut at = 0;
        let ends = self.0.chars().map(|c| {
            at += count(c.len_utf16());
            at
        });
        std::iter::once(0).chain(ends).collect()
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The reason of the thrown error is JSON, which `index.js` reads back.
fn thrown(error: &SqlglotError) -> Error {
    let message = error.to_string();
    let body = match error {
        SqlglotError::Parse(parse) => {
            let details: Vec<Json> = parse
                .errors
                .iter()
                .map(|e| {
                    json!({
                        "description": e.description, "line": e.line, "col": e.col,
                        "startContext": e.start_context, "highlight": e.highlight,
                        "endContext": e.end_context,
                    })
                })
                .collect();
            let first = parse.errors.first();
            json!({
                "kind": "parse", "message": message, "errors": details,
                "line": first.and_then(|e| e.line), "col": first.and_then(|e| e.col),
            })
        }
        SqlglotError::Token(_) => json!({"kind": "tokenize", "message": message}),
        SqlglotError::Unsupported(_) => json!({"kind": "unsupported", "message": message}),
        SqlglotError::Value(_) => json!({"kind": "value", "message": message}),
        _ => json!({"kind": "other", "message": message}),
    };
    Error::from_reason(body.to_string())
}

fn panicked(panic: Box<dyn Any + Send>) -> Error {
    let message = panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_default();
    Error::from_reason(json!({"kind": "panic", "message": message}).to_string())
}

/// No panic may cross into the runtime.
fn guard<T>(fun: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(fun)).unwrap_or_else(|panic| Err(panicked(panic)))
}

fn dialect(name: Option<&str>) -> Result<Dialect> {
    Dialect::get_or_raise(name.unwrap_or_default()).map_err(|error| thrown(&error))
}

#[napi(object)]
#[derive(Default)]
pub struct DialectOptions {
    /// Such as `"postgres"` or `"tsql"`; the base dialect if absent.
    pub dialect: Option<String>,
}

#[napi(object)]
#[derive(Default)]
pub struct TranspileOptions {
    pub read: Option<String>,
    pub write: Option<String>,
    pub pretty: Option<bool>,
    /// Quote every identifier.
    pub identify: Option<bool>,
    /// Throw on what the target dialect cannot express, instead of dropping it.
    pub strict: Option<bool>,
}

/// Read, write and how to write.
fn settings(options: TranspileOptions) -> Result<(Dialect, Dialect, GeneratorOptions)> {
    let mut generator = GeneratorOptions::default();
    generator.pretty = options.pretty.unwrap_or(false);
    if options.identify == Some(true) {
        generator.identify = Identify::Always;
    }
    if options.strict == Some(true) {
        generator.unsupported_level = ErrorLevel::Raise;
    }
    let read = dialect(options.read.as_deref())?;
    Ok((read, dialect(options.write.as_deref())?, generator))
}

#[napi(catch_unwind)]
pub fn transpile(sql: String, options: Option<TranspileOptions>) -> Result<Vec<String>> {
    let (read, write, generator) = settings(options.unwrap_or_default())?;
    read.transpile(&sql, &write, Default::default(), &generator)
        .map_err(|error| thrown(&error))
}

type Transpiled = std::result::Result<Vec<String>, SqlglotError>;

pub struct Batch {
    sqls: Vec<String>,
    transpiler: Transpiler,
    threads: usize,
}

#[napi(object)]
pub struct BatchItem {
    pub sql: Option<Vec<String>>,
    /// JSON; `index.js` turns it into a `FerrosqlError`.
    pub error: Option<String>,
}

impl Task for Batch {
    type Output = Vec<Transpiled>;
    type JsValue = Vec<BatchItem>;

    fn compute(&mut self) -> Result<Self::Output> {
        guard(|| {
            let found = self.transpiler.transpile_many(&self.sqls, self.threads);
            Ok(found.iter().map(|o| o.replay().clone()).collect())
        })
    }

    fn resolve(&mut self, _: Env, output: Self::Output) -> Result<Self::JsValue> {
        let items = output.into_iter().map(|result| match result {
            Ok(sql) => BatchItem {
                sql: Some(sql),
                error: None,
            },
            Err(error) => BatchItem {
                sql: None,
                error: Some(thrown(&error).reason.to_string()),
            },
        });
        Ok(items.collect())
    }
}

/// Runs off the main thread, on up to `threads` threads (0 or absent: one per CPU).
#[napi(catch_unwind, ts_return_type = "Promise<Array<BatchItem>>")]
pub fn transpile_batch(
    sqls: Vec<String>,
    options: Option<TranspileOptions>,
    threads: Option<u32>,
) -> Result<AsyncTask<Batch>> {
    let (read, write, generator) = settings(options.unwrap_or_default())?;
    let transpiler = Transpiler::new(read, write, Default::default(), generator, 0)
        .map_err(|error| thrown(&error))?;
    // More than this is only more stacks
    let threads = threads.map_or(0, |n| n.min(64) as usize);
    Ok(AsyncTask::new(Batch {
        sqls,
        transpiler,
        threads,
    }))
}

#[napi(object)]
pub struct Token {
    pub r#type: String,
    pub text: String,
    /// UTF-16 offsets, `end` exclusive: `sql.slice(start, end)` is the token as written.
    pub start: u32,
    pub end: u32,
    pub line: u32,
    pub col: u32,
    pub comments: Vec<String>,
}

#[napi(catch_unwind)]
pub fn tokenize(sql: String, options: Option<DialectOptions>) -> Result<Vec<Token>> {
    let dialect = dialect(options.unwrap_or_default().dialect.as_deref())?;
    let tokens = dialect.tokenize(&sql).map_err(|error| thrown(&error))?;
    let offsets = Utf16(&sql).of_chars();
    let at = |char: usize| offsets[char.min(offsets.len() - 1)];
    Ok(tokens
        .into_iter()
        .map(|t| Token {
            r#type: format!("{:?}", t.token_type),
            text: t.text.as_str().to_owned(),
            start: at(t.start),
            end: at(t.end + 1),
            line: count(t.line),
            col: count(t.col),
            comments: t.comments,
        })
        .collect())
}

fn plain(value: &Value) -> Json {
    match value {
        Value::None | Value::Node(_) => Json::Null,
        Value::Bool(b) => json!(b),
        // Beyond 2^53 a JavaScript number is wrong
        Value::Int(n) if n.unsigned_abs() < 1 << 53 => json!(n),
        Value::Int(n) => json!(n.to_string()),
        Value::BigInt(text) => json!(text),
        Value::Str(text) => json!(text.as_str()),
        Value::DType(dtype) => json!(dtype.value()),
        Value::List(values) => values.iter().map(plain).collect(),
        Value::Host(host) => json!(host.text),
    }
}

fn meta_json(meta: &Meta) -> Json {
    meta.iter()
        .map(|(key, value)| (key.to_string(), plain(value)))
        .collect::<Map<_, _>>()
        .into()
}

/// The keys of sqlglot's `Expression.dump()`.
fn payload_json(payload: &Payload) -> Json {
    let mut out = Map::new();
    let mut put = |key: &str, value: Json| out.insert(key.to_owned(), value);
    if let Some(index) = payload.index {
        put("i", json!(index));
    }
    if let Some(arg_key) = &payload.arg_key {
        put("k", json!(arg_key));
    }
    if payload.is_array {
        put("a", json!(true));
    }
    match &payload.content {
        Content::Expr {
            kind,
            subclass,
            dtype,
            comments,
            meta,
        } => {
            put("c", json!(class_name(*kind, *subclass)));
            if !dtype.is_empty() {
                put("t", dtype.iter().map(payload_json).collect());
            }
            if !comments.is_empty() {
                put("o", json!(comments));
            }
            if let Some(meta) = meta {
                put("m", meta_json(meta));
            }
        }
        Content::Value(Value::DType(dtype)) => {
            put("c", json!(DATA_TYPE));
            put("v", json!(dtype.value()));
        }
        Content::Value(value) => {
            put("v", plain(value));
        }
    }
    out.into()
}

/// The syntax tree of every statement, as JSON; `null` for an empty one.
#[napi(catch_unwind)]
pub fn parse(sql: String, options: Option<DialectOptions>) -> Result<String> {
    let dialect = dialect(options.unwrap_or_default().dialect.as_deref())?;
    let (ast, statements) = dialect
        .parse(&sql, Default::default())
        .map_err(|error| thrown(&error))?;
    let trees: Vec<Json> = statements
        .into_iter()
        .map(|root| match root {
            Some(root) => dump(&ast, root).iter().map(payload_json).collect(),
            None => Json::Null,
        })
        .collect();
    Ok(Json::from(trees).to_string())
}

#[napi(object)]
pub struct Table {
    /// Possibly dotted, such as `main.sales.orders`.
    pub name: String,
    /// `null` if they are not known.
    pub columns: Option<Vec<String>>,
    /// The table may have more columns than these.
    pub incomplete: bool,
}

fn schema(tables: Vec<Table>) -> Vec<(String, TableSchema)> {
    tables
        .into_iter()
        .map(|table| {
            let schema = TableSchema {
                complete: table.columns.is_some() && !table.incomplete,
                columns: table
                    .columns
                    .unwrap_or_default()
                    .into_iter()
                    .map(|column| (column, None))
                    .collect(),
            };
            (table.name, schema)
        })
        .collect()
}

#[napi(object)]
pub struct Diagnostic {
    pub kind: String,
    /// UTF-16 offsets, `end` exclusive.
    pub start: u32,
    pub end: u32,
    pub message: String,
    pub suggestions: Vec<String>,
}

#[napi(catch_unwind)]
pub fn check(
    sql: String,
    tables: Vec<Table>,
    options: Option<DialectOptions>,
) -> Result<Vec<Diagnostic>> {
    let dialect = dialect(options.unwrap_or_default().dialect.as_deref())?;
    let found = check_tables(&sql, &dialect, &schema(tables));
    let at = Utf16(&sql);
    Ok(found
        .into_iter()
        .map(|d| Diagnostic {
            kind: d.kind.as_str().to_owned(),
            start: at.of_byte(d.span.start),
            end: at.of_byte(d.span.end),
            message: d.message,
            suggestions: d.suggestions,
        })
        .collect())
}

#[napi(object)]
pub struct OutputColumn {
    pub name: String,
    /// Certain sources, as `db.table.column`.
    pub sources: Vec<String>,
    /// Why `sources` may lack one; empty if it is all.
    pub unresolved: Vec<String>,
    pub complete: bool,
}

fn texts<T: ToString>(items: &[T]) -> Vec<String> {
    items.iter().map(ToString::to_string).collect()
}

#[napi(object)]
#[derive(Default)]
pub struct LineageOptions {
    /// Such as `"postgres"` or `"tsql"`; the base dialect if absent.
    pub dialect: Option<String>,
    /// On Spark/Databricks, treat open sibling relations as potential struct shadows.
    pub strict_shadowing: Option<bool>,
}

#[napi(catch_unwind, js_name = "partialLineage")]
pub fn lineage(
    sql: String,
    tables: Vec<Table>,
    options: Option<LineageOptions>,
) -> Result<Vec<OutputColumn>> {
    let options = options.unwrap_or_default();
    let dialect = dialect(options.dialect.as_deref())?;
    let tables = NamedTables::new(schema(tables), &dialect);
    let core_options = CoreLineageOptions {
        strict_shadowing: options.strict_shadowing.unwrap_or(false),
    };
    let found = partial_lineage_with(&sql, &dialect, |c, d, n| tables.get(c, d, n), core_options)
        .map_err(|error| thrown(&error))?;
    Ok(found
        .columns
        .into_iter()
        .map(|c| OutputColumn {
            complete: c.is_complete(),
            sources: texts(&c.sources),
            unresolved: texts(&c.unresolved),
            name: c.name,
        })
        .collect())
}

#[napi(object)]
pub struct TableName {
    pub catalog: Option<String>,
    pub db: Option<String>,
    pub name: String,
}

fn names(tables: &[TableRef]) -> Vec<TableName> {
    tables
        .iter()
        .map(|t| TableName {
            catalog: t.catalog.clone(),
            db: t.db.clone(),
            name: t.name.clone(),
        })
        .collect()
}

#[napi(object)]
pub struct ReadColumn {
    pub name: String,
    pub sources: Vec<String>,
    pub complete: bool,
}

fn read_column(column: &PredicateColumn) -> ReadColumn {
    ReadColumn {
        name: column.name.clone(),
        sources: texts(&column.sources),
        complete: column.unresolved.is_empty(),
    }
}

#[napi(object)]
pub struct ColumnFacts {
    pub name: String,
    pub reads: Vec<TableName>,
    pub complete: bool,
}

#[napi(object)]
pub struct Predicate {
    pub clause: String,
    pub sql: Option<String>,
    pub columns: Vec<ReadColumn>,
}

#[napi(object)]
pub struct StatementFacts {
    pub kind: String,
    pub reads: Vec<TableName>,
    pub writes: Vec<TableName>,
    pub columns: Vec<ColumnFacts>,
    pub predicates: Vec<Predicate>,
    /// `false`: a table may be missing, `incomplete` says why.
    pub complete: bool,
    pub incomplete: Vec<String>,
}

#[napi(object)]
#[derive(Default)]
pub struct FactsOptions {
    pub dialect: Option<String>,
    /// Literals are `?` in the SQL of predicates, and errors do not quote the SQL. Default `true`.
    pub redact: Option<bool>,
    /// Functions which read no tables; `udf_*` is a prefix.
    pub known_functions: Option<Vec<String>>,
}

/// With `redact`, the message of an error must not quote the SQL.
fn hidden(error: SqlglotError, redact: bool, what: &str) -> Error {
    match redact {
        true => thrown(&SqlglotError::Other(format!(
            "no {what}: the SQL does not parse or is too large"
        ))),
        false => thrown(&error),
    }
}

#[napi(catch_unwind)]
pub fn query_facts(sql: String, options: Option<FactsOptions>) -> Result<Vec<StatementFacts>> {
    let options = options.unwrap_or_default();
    let dialect = dialect(options.dialect.as_deref())?;
    let redact = options.redact.unwrap_or(true);
    let known = options.known_functions.unwrap_or_default();
    let found = query_facts_with(
        &sql,
        &dialect,
        |_, _, _| None,
        |name| function_matches(&known, name),
    )
    .map_err(|error| hidden(error, redact, "query facts"))?;
    let mut written = found.predicate_sql(&dialect, redact);
    let statements = found.statements.iter().map(|s| StatementFacts {
        kind: s.kind.as_str().to_owned(),
        reads: names(&s.reads),
        writes: names(&s.writes),
        columns: s
            .columns
            .iter()
            .map(|c| ColumnFacts {
                name: c.name.clone(),
                reads: names(&c.reads),
                complete: c.complete,
            })
            .collect(),
        predicates: s
            .predicates
            .iter()
            .map(|p| Predicate {
                clause: p.clause.as_str().to_owned(),
                sql: written.next().flatten(),
                columns: p.columns.iter().map(read_column).collect(),
            })
            .collect(),
        complete: s.is_complete(),
        incomplete: texts(&s.incomplete),
    });
    Ok(statements.collect())
}

#[napi(object)]
pub struct Relation {
    pub alias: String,
    /// `table`, `cte`, `derived` or `other`.
    pub kind: String,
    pub tables: Vec<TableName>,
    pub complete: bool,
}

#[napi(object)]
pub struct BlockColumn {
    pub name: String,
    pub sources: Vec<String>,
    pub complete: bool,
    /// A plain rename of exactly one physical column.
    pub direct: bool,
}

#[napi(object)]
pub struct Conjunct {
    pub sql: Option<String>,
    /// Indexes into the block's `relations`.
    pub relations: Vec<u32>,
    pub columns: Vec<BlockColumn>,
    pub complete: bool,
}

#[napi(object)]
pub struct Join {
    pub kind: String,
    pub relation: Option<u32>,
    pub on: Vec<Conjunct>,
    pub using: Vec<ReadColumn>,
}

#[napi(object)]
pub struct Projection {
    pub name: String,
    pub sql: Option<String>,
    pub aggregate: bool,
    pub subquery: bool,
}

#[napi(object)]
pub struct QueryBlock {
    pub name: Option<String>,
    pub is_root: bool,
    pub parent: Option<u32>,
    pub set_branch: Option<u32>,
    pub relations: Vec<Relation>,
    pub joins: Vec<Join>,
    pub r#where: Vec<Conjunct>,
    pub having: Vec<Conjunct>,
    pub qualify: Vec<Conjunct>,
    pub group_by: Vec<Option<String>>,
    pub grouping_sets: bool,
    pub projections: Vec<Projection>,
    pub distinct: bool,
    pub limit: Option<String>,
    pub has_windows: bool,
    pub lateral_views: bool,
    pub pivot: bool,
    pub unresolved: Vec<String>,
}

#[napi(object)]
pub struct QueryBlocks {
    /// In source order; outer blocks come before those inside them.
    pub blocks: Vec<QueryBlock>,
    /// Why the tables may not be all the statement names.
    pub incomplete: Vec<String>,
}

type Writer<'a> = dyn FnMut(ferrosql::ast::NodeId) -> Option<String> + 'a;

fn conditions(found: &[Condition], sql: &mut Writer<'_>) -> Vec<Conjunct> {
    found
        .iter()
        .map(|c| Conjunct {
            sql: sql(c.node),
            relations: c.relations.iter().map(|&r| count(r)).collect(),
            columns: c
                .columns
                .iter()
                .map(|c| {
                    let ReadColumn {
                        name,
                        sources,
                        complete,
                    } = read_column(&c.column);
                    BlockColumn {
                        name,
                        sources,
                        complete,
                        direct: c.direct,
                    }
                })
                .collect(),
            complete: c.complete,
        })
        .collect()
}

fn query_block(block: &Block, sql: &mut Writer<'_>) -> QueryBlock {
    QueryBlock {
        name: block.name.clone(),
        is_root: block.is_root,
        parent: block.parent.map(count),
        set_branch: block.set_branch.map(count),
        relations: block
            .relations
            .iter()
            .map(|r| Relation {
                alias: r.alias.clone(),
                kind: format!("{:?}", r.kind).to_lowercase(),
                tables: names(&r.tables),
                complete: r.complete,
            })
            .collect(),
        joins: block
            .joins
            .iter()
            .map(|j| Join {
                kind: format!("{:?}", j.kind).to_lowercase(),
                relation: j.relation.map(count),
                on: conditions(&j.on, sql),
                using: j.using.iter().map(read_column).collect(),
            })
            .collect(),
        r#where: conditions(&block.where_, sql),
        having: conditions(&block.having, sql),
        qualify: conditions(&block.qualify, sql),
        group_by: block.group_by.iter().map(|&n| sql(n)).collect(),
        grouping_sets: block.grouping_sets,
        projections: block
            .projections
            .iter()
            .map(|p| Projection {
                name: p.name.clone(),
                sql: sql(p.node),
                aggregate: p.aggregate,
                subquery: p.subquery,
            })
            .collect(),
        distinct: block.distinct,
        limit: block.limit.and_then(sql),
        has_windows: block.has_windows,
        lateral_views: block.lateral_views,
        pivot: block.pivot,
        unresolved: texts(&block.unresolved),
    }
}

#[napi(object)]
#[derive(Default)]
pub struct BlocksOptions {
    pub dialect: Option<String>,
    /// Literals are `?` in the SQL of predicates, and errors do not quote the SQL. Default `true`.
    pub redact: Option<bool>,
    /// On Spark/Databricks, treat open sibling relations as potential struct shadows.
    pub strict_shadowing: Option<bool>,
}

#[napi(catch_unwind, js_name = "queryBlocks")]
pub fn blocks(
    sql: String,
    tables: Vec<Table>,
    options: Option<BlocksOptions>,
) -> Result<QueryBlocks> {
    let options = options.unwrap_or_default();
    let dialect = dialect(options.dialect.as_deref())?;
    let redact = options.redact.unwrap_or(true);
    let tables = NamedTables::new(schema(tables), &dialect);
    let core_options = CoreLineageOptions {
        strict_shadowing: options.strict_shadowing.unwrap_or(false),
    };
    let found = query_blocks_with(&sql, &dialect, |c, d, n| tables.get(c, d, n), core_options)
        .map_err(|error| hidden(error, redact, "query blocks"))?;
    let mut writer = found.sql_writer(redact);
    Ok(QueryBlocks {
        blocks: found
            .blocks
            .iter()
            .map(|block| query_block(block, &mut writer))
            .collect(),
        incomplete: texts(&found.incomplete),
    })
}

fn template_err(error: TemplateError) -> Error {
    match error {
        TemplateError::Sql(sql) => thrown(&sql),
        TemplateError::Invalid(message) => {
            Error::from_reason(json!({"kind": "value", "message": message}).to_string())
        }
        other => {
            Error::from_reason(json!({"kind": "value", "message": other.to_string()}).to_string())
        }
    }
}

fn bad_arg(message: impl Into<String>) -> Error {
    Error::from_reason(json!({"kind": "value", "message": message.into()}).to_string())
}

enum OwnedTemplateArg {
    Plain(Arg<'static>),
    List(Vec<OwnedTemplateArg>),
    Fragment(Vec<String>, Vec<(String, String)>, Vec<OwnedTemplateArg>),
}

impl OwnedTemplateArg {
    fn as_arg(&self) -> Arg<'_> {
        match self {
            Self::Plain(arg) => arg.clone(),
            Self::List(items) => Arg::List(items.iter().map(Self::as_arg).collect()),
            Self::Fragment(texts, slots, args) => Arg::Fragment(Fragment {
                texts: texts.iter().map(|s| Cow::Borrowed(s.as_str())).collect(),
                slots: slots
                    .iter()
                    .map(|(n, s)| (Cow::Borrowed(n.as_str()), Cow::Borrowed(s.as_str())))
                    .collect(),
                args: args.iter().map(Self::as_arg).collect(),
            }),
        }
    }
}

type TextsAndSlots = (Vec<String>, Vec<(String, String)>);
type TemplateParts = (Vec<String>, Vec<(String, String)>, Vec<OwnedTemplateArg>);

fn parse_texts_and_slots(value: &Json) -> Result<TextsAndSlots> {
    let texts = value
        .get("texts")
        .and_then(Json::as_array)
        .ok_or_else(|| bad_arg("template texts must be an array"))?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| bad_arg("template text must be a string"))
        })
        .collect::<Result<Vec<_>>>()?;
    let slots = value
        .get("slots")
        .and_then(Json::as_array)
        .ok_or_else(|| bad_arg("template slots must be an array"))?
        .iter()
        .map(|pair| {
            let arr = pair
                .as_array()
                .filter(|a| a.len() == 2)
                .ok_or_else(|| bad_arg("template slot must be [name, spec]"))?;
            let name = arr[0]
                .as_str()
                .ok_or_else(|| bad_arg("slot name must be a string"))?;
            let spec = arr[1]
                .as_str()
                .ok_or_else(|| bad_arg("slot spec must be a string"))?;
            Ok((name.to_owned(), spec.to_owned()))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((texts, slots))
}

fn parse_template_parts(value: &Json) -> Result<TemplateParts> {
    let (texts, slots) = parse_texts_and_slots(value)?;
    let args = value
        .get("args")
        .and_then(Json::as_array)
        .ok_or_else(|| bad_arg("template args must be an array"))?
        .iter()
        .map(parse_template_arg)
        .collect::<Result<Vec<_>>>()?;
    Ok((texts, slots, args))
}

fn parse_template_arg(value: &Json) -> Result<OwnedTemplateArg> {
    let kind = value
        .get("kind")
        .and_then(Json::as_str)
        .ok_or_else(|| bad_arg("template arg missing kind"))?;
    let val = value.get("value");
    let plain = |arg| Ok(OwnedTemplateArg::Plain(arg));
    match kind {
        "null" => plain(Arg::Null),
        "bool" => plain(Arg::Bool(
            val.and_then(Json::as_bool)
                .ok_or_else(|| bad_arg("bool arg needs boolean value"))?,
        )),
        "number" => plain(Arg::Number(
            val.and_then(Json::as_str)
                .ok_or_else(|| bad_arg("number arg needs decimal string"))?
                .to_owned(),
        )),
        "str" => plain(Arg::Str(
            val.and_then(Json::as_str)
                .ok_or_else(|| bad_arg("str arg needs string value"))?
                .to_owned()
                .into(),
        )),
        "bytes" => {
            let bytes = val
                .and_then(Json::as_array)
                .ok_or_else(|| bad_arg("bytes arg needs byte array"))?
                .iter()
                .map(|b| {
                    b.as_u64()
                        .and_then(|n| u8::try_from(n).ok())
                        .ok_or_else(|| bad_arg("bytes element must be 0..=255"))
                })
                .collect::<Result<Vec<_>>>()?;
            plain(Arg::Bytes(bytes.into()))
        }
        "date" => plain(Arg::Date(
            val.and_then(Json::as_str)
                .ok_or_else(|| bad_arg("date arg needs ISO string"))?
                .to_owned()
                .into(),
        )),
        "datetime" => plain(Arg::DateTime(
            val.and_then(Json::as_str)
                .ok_or_else(|| bad_arg("datetime arg needs ISO string"))?
                .to_owned()
                .into(),
        )),
        "bind" => {
            let idx = val
                .and_then(Json::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| bad_arg("bind arg needs non-negative integer index"))?;
            plain(Arg::Bind(idx))
        }
        "list" => {
            let items = val
                .and_then(Json::as_array)
                .ok_or_else(|| bad_arg("list arg needs array value"))?
                .iter()
                .map(parse_template_arg)
                .collect::<Result<Vec<_>>>()?;
            Ok(OwnedTemplateArg::List(items))
        }
        "fragment" => {
            let inner = val.ok_or_else(|| bad_arg("fragment arg needs value"))?;
            let (t, s, a) = parse_template_parts(inner)?;
            Ok(OwnedTemplateArg::Fragment(t, s, a))
        }
        other => Err(bad_arg(format!("unknown template arg kind {other:?}"))),
    }
}

fn template_gen_options(req: &Json) -> GeneratorOptions {
    let mut options = GeneratorOptions::default();
    options.pretty = req.get("pretty").and_then(Json::as_bool).unwrap_or(false);
    if req.get("identify").and_then(Json::as_bool) == Some(true) {
        options.identify = Identify::Always;
    }
    options
}

#[napi(object)]
pub struct BoundTemplate {
    pub sql: String,
    pub param_order: Vec<u32>,
}

#[napi(object)]
pub struct JoinedTemplate {
    pub texts: Vec<String>,
    pub slots: Vec<Vec<String>>,
    pub arg_indices: Vec<u32>,
}

#[napi(catch_unwind, js_name = "templateJoin")]
pub fn template_join(request: String) -> Result<JoinedTemplate> {
    let req: Json =
        serde_json::from_str(&request).map_err(|e| bad_arg(format!("invalid request: {e}")))?;
    let sep = req
        .get("sep")
        .and_then(Json::as_str)
        .ok_or_else(|| bad_arg("sep must be a string"))?;
    let prefix = req
        .get("prefix")
        .and_then(Json::as_str)
        .ok_or_else(|| bad_arg("prefix must be a string"))?;
    let wrap = req
        .get("wrap")
        .and_then(Json::as_bool)
        .ok_or_else(|| bad_arg("wrap must be a boolean"))?;
    let raw_parts = req
        .get("parts")
        .and_then(Json::as_array)
        .ok_or_else(|| bad_arg("parts must be an array"))?;
    let owned_parts = raw_parts
        .iter()
        .map(|part| {
            let (texts, slots) = parse_texts_and_slots(part)?;
            let indices = part
                .get("argIndices")
                .and_then(Json::as_array)
                .ok_or_else(|| bad_arg("argIndices must be an array"))?
                .iter()
                .map(|v| {
                    v.as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or_else(|| bad_arg("argIndex must be a non-negative integer"))
                })
                .collect::<Result<Vec<_>>>()?;
            Ok((texts, slots, indices))
        })
        .collect::<Result<Vec<_>>>()?;
    let fragments: Vec<Fragment<'_>> = owned_parts
        .iter()
        .map(|(texts, slots, indices)| Fragment {
            texts: texts.iter().map(|s| Cow::Borrowed(s.as_str())).collect(),
            slots: slots
                .iter()
                .map(|(n, s)| (Cow::Borrowed(n.as_str()), Cow::Borrowed(s.as_str())))
                .collect(),
            args: indices.iter().map(|&idx| Arg::Bind(idx)).collect(),
        })
        .collect();
    let joined = join_fragments(fragments, sep, prefix, wrap).map_err(template_err)?;
    let arg_indices = joined
        .args
        .into_iter()
        .map(|arg| match arg {
            Arg::Bind(idx) => Ok(count(idx)),
            _ => Err(bad_arg("unexpected non-bind arg in joined fragment")),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(JoinedTemplate {
        texts: joined.texts.into_iter().map(Cow::into_owned).collect(),
        slots: joined
            .slots
            .into_iter()
            .map(|(n, s)| vec![n.into_owned(), s.into_owned()])
            .collect(),
        arg_indices,
    })
}

#[napi(catch_unwind, js_name = "templateRender")]
pub fn template_render(request: String) -> Result<String> {
    let req: Json =
        serde_json::from_str(&request).map_err(|e| bad_arg(format!("invalid request: {e}")))?;
    let d = dialect(req.get("dialect").and_then(Json::as_str))?;
    let (texts, slots, owned_args) = parse_template_parts(&req)?;
    let texts: Vec<_> = texts.iter().map(String::as_str).collect();
    let slots: Vec<_> = slots
        .iter()
        .map(|(n, s)| (n.as_str(), s.as_str()))
        .collect();
    let args: Vec<_> = owned_args.iter().map(OwnedTemplateArg::as_arg).collect();
    Template::prepare(&texts, &slots, &args, &d)
        .and_then(|(t, prepared_args)| t.render(&prepared_args, template_gen_options(&req)))
        .map_err(template_err)
}

#[napi(catch_unwind, js_name = "templateBind")]
pub fn template_bind(request: String) -> Result<BoundTemplate> {
    let req: Json =
        serde_json::from_str(&request).map_err(|e| bad_arg(format!("invalid request: {e}")))?;
    let d = dialect(req.get("dialect").and_then(Json::as_str))?;
    let style = match req.get("paramStyle").and_then(Json::as_str) {
        Some(name) => Some(ParamStyle::parse(name).map_err(template_err)?),
        None => None,
    };
    let (texts, slots, owned_args) = parse_template_parts(&req)?;
    let texts: Vec<_> = texts.iter().map(String::as_str).collect();
    let slots: Vec<_> = slots
        .iter()
        .map(|(n, s)| (n.as_str(), s.as_str()))
        .collect();
    let args: Vec<_> = owned_args.iter().map(OwnedTemplateArg::as_arg).collect();
    let bound = Template::prepare(&texts, &slots, &args, &d)
        .and_then(|(t, prepared_args)| t.bind(&prepared_args, style, template_gen_options(&req)))
        .map_err(template_err)?;
    let param_order = bound
        .params
        .into_iter()
        .map(|p| match p {
            Param::Bind(idx) => Ok(count(idx)),
            _ => Err(bad_arg("unexpected literal bound parameter")),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(BoundTemplate {
        sql: bound.sql,
        param_order,
    })
}
