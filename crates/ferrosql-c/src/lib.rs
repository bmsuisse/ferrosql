//! C interface over the public `ferrosql` crate, described in `include/ferrosql.h`. Only types are
//! converted here. `unsafe` is what a C ABI needs: reading the request and taking back the response.

use std::any::Any;
use std::borrow::Cow;
use std::ffi::{CStr, CString, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};

use ferrosql::ast::{Meta, Value};
use ferrosql::check::check_tables;
use ferrosql::dialects::{Dialect, Identify};
use ferrosql::errors::{ErrorLevel, SqlglotError};
use ferrosql::facts::{PredicateColumn, TableRef, function_matches, query_facts_with};
use ferrosql::generator::GeneratorOptions;
use ferrosql::partial_lineage::{LineageOptions, NamedTables, TableSchema};
use ferrosql::serde::{Content, DATA_TYPE, Payload, class_name, dump};
use ferrosql::template::{
    Arg, Fragment, Param, ParamStyle, Template, TemplateError, join_fragments,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value as Json, json};

/// The `ok` of a response, or its `error`.
type Reply = Result<Json, Json>;

fn failure(kind: &str, message: impl Into<String>) -> Json {
    json!({"kind": kind, "message": message.into()})
}

fn thrown(error: &SqlglotError) -> Json {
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
            json!({
                "kind": "parse", "message": message, "errors": details,
                "line": first.and_then(|e| e.line), "col": first.and_then(|e| e.col),
            })
        }
        SqlglotError::Token(_) => failure("tokenize", message),
        SqlglotError::Unsupported(_) => failure("unsupported", message),
        SqlglotError::Value(_) => failure("value", message),
        _ => failure("other", message),
    }
}

/// No panic may cross into the caller.
fn guard(fun: impl FnOnce() -> Reply) -> Reply {
    catch_unwind(AssertUnwindSafe(fun)).unwrap_or_else(|panic: Box<dyn Any + Send>| {
        let message = panic
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        Err(failure("panic", message))
    })
}

/// # Safety
/// `request` is null or a NUL terminated string.
unsafe fn call<R: DeserializeOwned>(
    request: *const c_char,
    fun: impl FnOnce(R) -> Reply,
) -> *mut c_char {
    let text = (!request.is_null()).then(|| unsafe { CStr::from_ptr(request) });
    let reply = guard(|| {
        let text = text.ok_or_else(|| failure("request", "the request is null"))?;
        let request = serde_json::from_slice(text.to_bytes())
            .map_err(|error| failure("request", error.to_string()))?;
        fun(request)
    });
    let response = match reply {
        Ok(ok) => json!({"ok": ok}),
        Err(error) => json!({"error": error}),
    };
    // JSON escapes NUL, so there is none inside
    CString::new(response.to_string()).map_or(std::ptr::null_mut(), CString::into_raw)
}

macro_rules! export {
    ($($name:ident => $fun:ident),+) => {$(
        /// See `include/ferrosql.h`.
        ///
        /// # Safety
        /// `request` is null or a NUL terminated string.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(request: *const c_char) -> *mut c_char {
            unsafe { call(request, $fun) }
        }
    )+};
}

export!(
    ferrosql_transpile => transpile,
    ferrosql_format => format,
    ferrosql_parse => parse,
    ferrosql_check => check,
    ferrosql_partial_lineage => partial_lineage,
    ferrosql_query_facts => query_facts,
    ferrosql_template_render => template_render,
    ferrosql_template_bind => template_bind,
    ferrosql_template_join => template_join
);

/// Frees a response. Null is ignored.
///
/// # Safety
/// `response` is null or was returned by this library and not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ferrosql_free(response: *mut c_char) {
    if !response.is_null() {
        drop(unsafe { CString::from_raw(response) });
    }
}

fn dialect(name: Option<&str>) -> Result<Dialect, Json> {
    Dialect::get_or_raise(name.unwrap_or_default()).map_err(|error| thrown(&error))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transpile {
    sql: String,
    read: Option<String>,
    write: Option<String>,
    pretty: Option<bool>,
    identify: Option<bool>,
    strict: Option<bool>,
}

fn transpile(request: Transpile) -> Reply {
    let mut generator = GeneratorOptions::default();
    generator.pretty = request.pretty.unwrap_or(false);
    if request.identify == Some(true) {
        generator.identify = Identify::Always;
    }
    if request.strict == Some(true) {
        generator.unsupported_level = ErrorLevel::Raise;
    }
    let read = dialect(request.read.as_deref())?;
    let write = dialect(request.write.as_deref())?;
    let sql = read
        .transpile(&request.sql, &write, Default::default(), &generator)
        .map_err(|error| thrown(&error))?;
    Ok(json!(sql))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Format {
    sql: String,
    dialect: Option<String>,
    pretty: Option<bool>,
    identify: Option<bool>,
    strict: Option<bool>,
}

/// `transpile` within one dialect, pretty by default.
fn format(request: Format) -> Reply {
    transpile(Transpile {
        sql: request.sql,
        read: request.dialect.clone(),
        write: request.dialect,
        pretty: request.pretty.or(Some(true)),
        identify: request.identify,
        strict: request.strict,
    })
}

fn plain(value: &Value) -> Json {
    match value {
        Value::None | Value::Node(_) => Json::Null,
        Value::Bool(b) => json!(b),
        Value::Int(n) => json!(n),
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Parse {
    sql: String,
    dialect: Option<String>,
}

fn parse(request: Parse) -> Reply {
    let dialect = dialect(request.dialect.as_deref())?;
    let (ast, statements) = dialect
        .parse(&request.sql, Default::default())
        .map_err(|error| thrown(&error))?;
    Ok(statements
        .into_iter()
        .map(|root| match root {
            Some(root) => dump(&ast, root).iter().map(payload_json).collect(),
            None => Json::Null,
        })
        .collect())
}

/// A list, not an object: the order of the columns is the order of `*`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    name: String,
    columns: Option<Vec<String>>,
    #[serde(default)]
    incomplete: bool,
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

/// The request of `check` and `partial_lineage`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WithSchema {
    sql: String,
    dialect: Option<String>,
    #[serde(default)]
    schema: Vec<Table>,
}

/// The offset in UTF-16 code units, as .NET, Java and JavaScript count.
fn utf16(sql: &str, byte: usize) -> usize {
    sql.char_indices()
        .take_while(|&(at, _)| at < byte)
        .map(|(_, c)| c.len_utf16())
        .sum()
}

fn check(request: WithSchema) -> Reply {
    let dialect = dialect(request.dialect.as_deref())?;
    let found = check_tables(&request.sql, &dialect, &schema(request.schema));
    Ok(found
        .into_iter()
        .map(|d| {
            json!({
                "kind": d.kind.as_str(),
                "start": d.span.start,
                "end": d.span.end,
                "utf16Start": utf16(&request.sql, d.span.start),
                "utf16End": utf16(&request.sql, d.span.end),
                "message": d.message,
                "suggestions": d.suggestions,
            })
        })
        .collect())
}

fn texts<T: ToString>(items: &[T]) -> Vec<String> {
    items.iter().map(ToString::to_string).collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PartialLineageRequest {
    sql: String,
    dialect: Option<String>,
    #[serde(default)]
    schema: Vec<Table>,
    #[serde(default)]
    strict_shadowing: bool,
}

fn partial_lineage(request: PartialLineageRequest) -> Reply {
    let dialect = dialect(request.dialect.as_deref())?;
    let tables = NamedTables::new(schema(request.schema), &dialect);
    let lookup = |c: Option<&str>, d: Option<&str>, n: &str| tables.get(c, d, n);
    let options = LineageOptions {
        strict_shadowing: request.strict_shadowing,
    };
    let found =
        ferrosql::partial_lineage::partial_lineage_with(&request.sql, &dialect, lookup, options)
            .map_err(|error| thrown(&error))?;
    Ok(found
        .columns
        .into_iter()
        .map(|c| {
            json!({
                "complete": c.is_complete(),
                "sources": texts(&c.sources),
                "unresolved": texts(&c.unresolved),
                "name": c.name,
            })
        })
        .collect())
}

fn names(tables: &[TableRef]) -> Json {
    tables
        .iter()
        .map(|t| json!({"catalog": t.catalog, "db": t.db, "name": t.name}))
        .collect()
}

fn read_column(column: &PredicateColumn) -> Json {
    json!({
        "name": column.name,
        "sources": texts(&column.sources),
        "complete": column.unresolved.is_empty(),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Facts {
    sql: String,
    dialect: Option<String>,
    redact: Option<bool>,
    #[serde(default)]
    known_functions: Vec<String>,
}

fn query_facts(request: Facts) -> Reply {
    let dialect = dialect(request.dialect.as_deref())?;
    let redact = request.redact.unwrap_or(true);
    let known = request.known_functions;
    let found = query_facts_with(
        &request.sql,
        &dialect,
        |_, _, _| None,
        |name| function_matches(&known, name),
    )
    // With `redact`, the message of an error must not quote the SQL
    .map_err(|error| match redact {
        true => failure(
            "other",
            "no query facts: the SQL does not parse or is too large",
        ),
        false => thrown(&error),
    })?;
    let mut written = found.predicate_sql(&dialect, redact);
    Ok(found
        .statements
        .iter()
        .map(|s| {
            let columns: Vec<Json> = s
                .columns
                .iter()
                .map(|c| json!({"name": c.name, "reads": names(&c.reads), "complete": c.complete}))
                .collect();
            let predicates: Vec<Json> = s
                .predicates
                .iter()
                .map(|p| {
                    json!({
                        "clause": p.clause.as_str(),
                        "sql": written.next().flatten(),
                        "columns": p.columns.iter().map(read_column).collect::<Vec<_>>(),
                    })
                })
                .collect();
            json!({
                "kind": s.kind.as_str(),
                "reads": names(&s.reads),
                "writes": names(&s.writes),
                "columns": columns,
                "predicates": predicates,
                "complete": s.is_complete(),
                "incomplete": texts(&s.incomplete),
            })
        })
        .collect())
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum JsonArg {
    Null,
    Bool { value: bool },
    Number { value: String },
    Str { value: String },
    Bytes { value: Vec<u8> },
    Date { value: String },
    DateTime { value: String },
    Bind { value: usize },
    List { value: Vec<JsonArg> },
    Fragment { value: TemplateParts },
}

impl JsonArg {
    fn as_arg(&self) -> Arg<'_> {
        match self {
            Self::Null => Arg::Null,
            Self::Bool { value } => Arg::Bool(*value),
            Self::Number { value } => Arg::Number(value.clone()),
            Self::Str { value } => Arg::Str(Cow::Borrowed(value.as_str())),
            Self::Bytes { value } => Arg::Bytes(Cow::Borrowed(value.as_slice())),
            Self::Date { value } => Arg::Date(Cow::Borrowed(value.as_str())),
            Self::DateTime { value } => Arg::DateTime(Cow::Borrowed(value.as_str())),
            Self::Bind { value } => Arg::Bind(*value),
            Self::List { value } => Arg::List(value.iter().map(Self::as_arg).collect()),
            Self::Fragment { value } => Arg::Fragment(Fragment {
                texts: value
                    .texts
                    .iter()
                    .map(|s| Cow::Borrowed(s.as_str()))
                    .collect(),
                slots: value
                    .slots
                    .iter()
                    .map(|(n, s)| (Cow::Borrowed(n.as_str()), Cow::Borrowed(s.as_str())))
                    .collect(),
                args: value.args.iter().map(Self::as_arg).collect(),
            }),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TemplateParts {
    texts: Vec<String>,
    slots: Vec<(String, String)>,
    args: Vec<JsonArg>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TemplateRequest {
    texts: Vec<String>,
    slots: Vec<(String, String)>,
    args: Vec<JsonArg>,
    dialect: Option<String>,
    pretty: Option<bool>,
    identify: Option<bool>,
    param_style: Option<String>,
}

fn template_err(error: TemplateError) -> Json {
    match error {
        TemplateError::Sql(sql) => thrown(&sql),
        TemplateError::Invalid(message) => failure("value", message),
        other => failure("value", other.to_string()),
    }
}

fn template_gen_options(pretty: Option<bool>, identify: Option<bool>) -> GeneratorOptions {
    let mut options = GeneratorOptions::default();
    options.pretty = pretty.unwrap_or(false);
    if identify == Some(true) {
        options.identify = Identify::Always;
    }
    options
}

fn template_render(request: TemplateRequest) -> Reply {
    let dialect = dialect(request.dialect.as_deref())?;
    let texts: Vec<_> = request.texts.iter().map(String::as_str).collect();
    let slots: Vec<_> = request
        .slots
        .iter()
        .map(|(n, s)| (n.as_str(), s.as_str()))
        .collect();
    let args: Vec<_> = request.args.iter().map(JsonArg::as_arg).collect();
    let (template, prepared_args) =
        Template::prepare(&texts, &slots, &args, &dialect).map_err(template_err)?;
    let sql = template
        .render(
            &prepared_args,
            template_gen_options(request.pretty, request.identify),
        )
        .map_err(template_err)?;
    Ok(json!(sql))
}

fn template_bind(request: TemplateRequest) -> Reply {
    let dialect = dialect(request.dialect.as_deref())?;
    let style = match request.param_style.as_deref() {
        Some(name) => Some(ParamStyle::parse(name).map_err(template_err)?),
        None => None,
    };
    let texts: Vec<_> = request.texts.iter().map(String::as_str).collect();
    let slots: Vec<_> = request
        .slots
        .iter()
        .map(|(n, s)| (n.as_str(), s.as_str()))
        .collect();
    let args: Vec<_> = request.args.iter().map(JsonArg::as_arg).collect();
    let (template, prepared_args) =
        Template::prepare(&texts, &slots, &args, &dialect).map_err(template_err)?;
    let bound = template
        .bind(
            &prepared_args,
            style,
            template_gen_options(request.pretty, request.identify),
        )
        .map_err(template_err)?;
    let param_order = bound
        .params
        .into_iter()
        .map(|p| match p {
            Param::Bind(idx) => Ok(idx),
            _ => Err(failure("value", "unexpected literal bound parameter")),
        })
        .collect::<Result<Vec<_>, Json>>()?;
    Ok(json!({ "sql": bound.sql, "paramOrder": param_order }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct JoinPart {
    texts: Vec<String>,
    slots: Vec<(String, String)>,
    arg_indices: Vec<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TemplateJoinRequest {
    parts: Vec<JoinPart>,
    sep: String,
    prefix: String,
    wrap: bool,
}

fn template_join(request: TemplateJoinRequest) -> Reply {
    let parts = request
        .parts
        .iter()
        .map(|part| {
            let texts = part
                .texts
                .iter()
                .map(|s| Cow::Borrowed(s.as_str()))
                .collect();
            let slots = part
                .slots
                .iter()
                .map(|(n, s)| (Cow::Borrowed(n.as_str()), Cow::Borrowed(s.as_str())))
                .collect();
            let args = part.arg_indices.iter().map(|&idx| Arg::Bind(idx)).collect();
            Fragment::new(texts, slots, args)
        })
        .collect::<Result<Vec<_>, TemplateError>>()
        .map_err(template_err)?;
    let joined =
        join_fragments(parts, &request.sep, &request.prefix, request.wrap).map_err(template_err)?;
    let arg_indices = joined
        .args
        .into_iter()
        .map(|arg| match arg {
            Arg::Bind(idx) => Ok(idx),
            _ => Err(failure("value", "unexpected argument in joined fragment")),
        })
        .collect::<Result<Vec<_>, Json>>()?;
    Ok(json!({
        "texts": joined.texts,
        "slots": joined.slots,
        "argIndices": arg_indices,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    type Export = unsafe extern "C" fn(*const c_char) -> *mut c_char;

    fn send(export: Export, request: &str) -> Json {
        let request = CString::new(request).unwrap();
        unsafe {
            let response = export(request.as_ptr());
            let json = serde_json::from_slice(CStr::from_ptr(response).to_bytes()).unwrap();
            ferrosql_free(response);
            json
        }
    }

    #[test]
    fn every_function_answers() {
        let sql = send(
            ferrosql_transpile,
            r#"{"sql":"SELECT TOP 1 a FROM t","read":"tsql","write":"postgres"}"#,
        );
        assert_eq!(sql, json!({"ok": ["SELECT a FROM t LIMIT 1"]}));
        let sql = send(ferrosql_format, r#"{"sql":"select a from t"}"#);
        assert_eq!(sql, json!({"ok": ["SELECT\n  a\nFROM t"]}));
        let trees = send(ferrosql_parse, r#"{"sql":"SELECT 1;"}"#);
        assert_eq!(trees["ok"][0][0]["c"], "sqlglot.expressions.query.Select");
        let found = send(
            ferrosql_check,
            r#"{"sql":"SELECT 'é', nmae FROM u","schema":[{"name":"u","columns":["name"]}]}"#,
        );
        assert_eq!(found["ok"][0]["start"], 13);
        assert_eq!(found["ok"][0]["utf16Start"], 12);
        let columns = send(
            ferrosql_partial_lineage,
            r#"{"sql":"SELECT * FROM o","schema":[{"name":"o","columns":["z","a"]}]}"#,
        );
        assert_eq!(columns["ok"][0]["name"], "z");
        assert_eq!(columns["ok"][1]["sources"], json!(["o.a"]));
        let facts = send(
            ferrosql_query_facts,
            r#"{"sql":"DELETE FROM t WHERE k = 'secret'"}"#,
        );
        assert_eq!(facts["ok"][0]["writes"][0]["name"], "t");
        assert_eq!(facts["ok"][0]["predicates"][0]["sql"], "k = ?");
    }

    #[test]
    fn failures_are_answers() {
        let kind = |export, request| send(export, request)["error"]["kind"].clone();
        assert_eq!(kind(ferrosql_transpile, r#"{"sql":"SELECT ("}"#), "parse");
        assert_eq!(kind(ferrosql_transpile, r#"{"sql":"'"}"#), "tokenize");
        assert_eq!(kind(ferrosql_parse, "not json"), "request");
        assert_eq!(kind(ferrosql_parse, r#"{"sql":"","x":1}"#), "request");
        let hidden = send(ferrosql_query_facts, r#"{"sql":"SELECT ('secret'"}"#);
        assert!(!hidden.to_string().contains("secret"));
        unsafe {
            let response = ferrosql_parse(std::ptr::null());
            assert!(!response.is_null());
            ferrosql_free(response);
            ferrosql_free(std::ptr::null_mut());
        }
    }

    #[test]
    fn a_panic_is_an_answer() {
        let reply = guard(|| panic!("boom"));
        assert_eq!(reply, Err(failure("panic", "boom")));
    }

    #[test]
    fn template_join_and_prepare() {
        let joined = send(
            ferrosql_template_join,
            r#"{"parts":[{"texts":["a = "," -- end"],"slots":[["x",""]],"argIndices":[0]},{"texts":["   "],"slots":[],"argIndices":[]},{"texts":["b = ",""],"slots":[["y",""]],"argIndices":[1]}],"sep":" AND ","prefix":"WHERE ","wrap":true}"#,
        );
        assert_eq!(
            joined["ok"],
            json!({
                "texts": ["WHERE (a = ", " -- end\n) AND (b = ", ")"],
                "slots": [["x", ""], ["y", ""]],
                "argIndices": [0, 1],
            })
        );
        let invalid = send(
            ferrosql_template_join,
            r#"{"parts":[{"texts":["a"],"slots":[["x",""]],"argIndices":[0]}],"sep":" AND ","prefix":"","wrap":false}"#,
        );
        assert_eq!(invalid["error"]["kind"], "value");
        let rendered = send(
            ferrosql_template_render,
            r#"{"texts":["SELECT * FROM t ",""],"slots":[["w",""]],"args":[{"kind":"fragment","value":{"texts":["WHERE a = "," -- end\n"],"slots":[["a",""]],"args":[{"kind":"number","value":"1"}]}}],"dialect":"postgres"}"#,
        );
        assert_eq!(
            rendered["ok"],
            json!("SELECT * FROM t WHERE a = 1 /* end */")
        );
        let bound = send(
            ferrosql_template_bind,
            r#"{"texts":["SELECT * FROM t "," LIMIT ",""],"slots":[["w",""],["l",""]],"args":[{"kind":"fragment","value":{"texts":["WHERE a = ",""],"slots":[["a",""]],"args":[{"kind":"bind","value":0}]}},{"kind":"bind","value":1}],"dialect":"postgres"}"#,
        );
        assert_eq!(
            bound["ok"],
            json!({"sql": "SELECT * FROM t WHERE a = $1 LIMIT $2", "paramOrder": [0, 1]})
        );
    }

    #[test]
    fn partial_lineage_strict_shadowing() {
        let default = send(
            ferrosql_partial_lineage,
            r#"{"sql":"SELECT t.k AS o FROM pub.t, hr.sal","dialect":"databricks"}"#,
        );
        assert_eq!(default["ok"][0]["complete"], true);
        assert_eq!(default["ok"][0]["sources"], json!(["pub.t.k"]));

        let strict = send(
            ferrosql_partial_lineage,
            r#"{"sql":"SELECT t.k AS o FROM pub.t, hr.sal","dialect":"databricks","strictShadowing":true}"#,
        );
        assert_eq!(strict["ok"][0]["complete"], false);
        assert_eq!(strict["ok"][0]["sources"], json!([]));
    }
}
