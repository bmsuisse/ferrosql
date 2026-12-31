//! Node-API bindings over the public `ferrosql` crate. Only types are converted here; `index.js`
//! turns the thrown JSON into `FerrosqlError`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

mod template;
pub use template::{BoundTemplate, JoinedTemplate, template_bind, template_join, template_render};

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

pub(crate) fn error_reason(kind: &str, message: impl Into<String>) -> Error {
    Error::from_reason(json!({"kind": kind, "message": message.into()}).to_string())
}

/// The reason of the thrown error is JSON, which `index.js` reads back.
fn thrown(error: &SqlglotError) -> Error {
    let message = error.to_string();
    match error {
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
            Error::from_reason(
                json!({
                    "kind": "parse", "message": message, "errors": details,
                    "line": first.and_then(|e| e.line), "col": first.and_then(|e| e.col),
                })
                .to_string(),
            )
        }
        SqlglotError::Token(_) => error_reason("tokenize", message),
        SqlglotError::Unsupported(_) => error_reason("unsupported", message),
        SqlglotError::Value(_) => error_reason("value", message),
        _ => error_reason("other", message),
    }
}

fn dialect(name: Option<&str>) -> Result<Dialect> {
    Dialect::get_or_raise(name.unwrap_or_default()).map_err(|error| thrown(&error))
}

fn with_dialect<T>(name: Option<&str>, fun: impl FnOnce(Dialect) -> Result<T>) -> Result<T> {
    ferrosql::log::quietly(|| fun(dialect(name)?))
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

pub(crate) fn gen_options(
    pretty: Option<bool>,
    identify: Option<bool>,
    strict: Option<bool>,
) -> GeneratorOptions {
    let mut generator = GeneratorOptions::default();
    generator.pretty = pretty.unwrap_or(false);
    if identify == Some(true) {
        generator.identify = Identify::Always;
    }
    if strict == Some(true) {
        generator.unsupported_level = ErrorLevel::Raise;
    }
    generator
}

/// Read, write and how to write.
fn settings(options: TranspileOptions) -> Result<(Dialect, Dialect, GeneratorOptions)> {
    let generator = gen_options(options.pretty, options.identify, options.strict);
    let read = dialect(options.read.as_deref())?;
    Ok((read, dialect(options.write.as_deref())?, generator))
}

#[napi(catch_unwind)]
pub fn transpile(sql: String, options: Option<TranspileOptions>) -> Result<Vec<String>> {
    ferrosql::log::quietly(|| {
        let (read, write, generator) = settings(options.unwrap_or_default())?;
        read.transpile(&sql, &write, Default::default(), &generator)
            .map_err(|error| thrown(&error))
    })
}

type Transpiled = std::result::Result<Vec<String>, SqlglotError>;

pub struct Batch {
    sqls: Arc<[String]>,
    transpiler: Arc<Transpiler>,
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
        let transpiler = Arc::clone(&self.transpiler);
        let sqls = Arc::clone(&self.sqls);
        let threads = self.threads;
        catch_unwind(AssertUnwindSafe(move || {
            let found = ferrosql::batch::parallel_arc(sqls, threads, move |sql| {
                transpiler.transpile_uncached(sql)
            });
            Ok(found.iter().map(|o| o.result().clone()).collect())
        }))
        .unwrap_or_else(|panic| {
            let message = panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            Err(error_reason("panic", message))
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
    let transpiler = Arc::new(
        Transpiler::new(read, write, Default::default(), generator, 0)
            .map_err(|error| thrown(&error))?,
    );
    // More than this is only more stacks
    let threads = threads.map_or(0, |n| n.min(64) as usize);
    Ok(AsyncTask::new(Batch {
        sqls: sqls.into(),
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
    with_dialect(options.unwrap_or_default().dialect.as_deref(), |dialect| {
        let tokens = dialect.tokenize(&sql).map_err(|error| thrown(&error))?;
        let offsets = Utf16(&sql).of_chars();
        let at = |char: usize| offsets[char.min(offsets.len() - 1)];
        Ok(tokens
            .into_iter()
            .map(|t| Token {
                r#type: format!("{:?}", t.token_type),
                text: t.text.as_str().to_owned(),
                start: at(t.start),
                end: at(t.end.saturating_add(1)),
                line: count(t.line),
                col: count(t.col),
                comments: t.comments,
            })
            .collect())
    })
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
        Value::List(values) | Value::Tuple(values) => values.iter().map(plain).collect(),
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
    with_dialect(options.unwrap_or_default().dialect.as_deref(), |dialect| {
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
    })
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
    with_dialect(options.unwrap_or_default().dialect.as_deref(), |dialect| {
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
    })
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
    with_dialect(options.dialect.as_deref(), |dialect| {
        let tables = NamedTables::new(schema(tables), &dialect);
        let core_options = CoreLineageOptions {
            strict_shadowing: options.strict_shadowing.unwrap_or(false),
        };
        let found =
            partial_lineage_with(&sql, &dialect, |c, d, n| tables.get(c, d, n), core_options)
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
    })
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
    with_dialect(options.dialect.as_deref(), |dialect| {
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
    })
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
    with_dialect(options.dialect.as_deref(), |dialect| {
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
    })
}
