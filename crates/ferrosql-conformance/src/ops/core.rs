//! `parse_one`, `validate_identity`, `validate_all` and `transpile` through the line by line
//! port in ferrosql-core. A case passes only when the recorded tree, SQL or error is
//! reproduced exactly.

use ferrosql_core::ast::{Ast, Kind, NodeId};
use ferrosql_core::dialects::{Dialect, Identify};
use ferrosql_core::errors::{ErrorDetail, ErrorLevel, ParseError, SqlglotError};
use ferrosql_core::generator::GeneratorOptions;
use ferrosql_core::log::Source;
use ferrosql_core::parser::schema::infer_types;
use ferrosql_core::parser::{ParserOptions, into_error};
use serde_json::{Value, json};

use super::annotate::schema;
use super::compare;
use super::serde::tree;
use crate::{Case, Outcome};

pub fn run(case: &Case) -> Outcome {
    // Patched process state is not set up
    if case.env.is_some() || case.input_tree.is_some() {
        return Outcome::NotImplemented;
    }
    let Some(input) = case.input.as_str() else {
        return Outcome::NotImplemented;
    };
    let options = match Options::of(&case.opts) {
        Some(options) => options,
        None => return Outcome::NotImplemented,
    };
    let got = std::panic::catch_unwind(move || {
        ferrosql_core::log::take();
        let got = match produce(case, input, options) {
            Ok(got) => Ok(got),
            Err(error) => error_dict(&error).ok_or(error),
        };
        got.map(|got| with_logs(got, case))
    });
    match got {
        Ok(Ok(got)) => compare(&got, &case.expect),
        Ok(Err(SqlglotError::NotPorted(place))) => Outcome::NotPorted(place),
        Ok(Err(error)) => Outcome::Fail(format!("error: {error}")),
        Err(_) => Outcome::Fail("panic".to_owned()),
    }
}

/// Adds the `logs` and `warning` of the recording; a recording without them is not held to it.
pub(super) fn with_logs(mut got: Value, case: &Case) -> Value {
    let logs = ferrosql_core::log::take();
    if let Some(got) = got.as_object_mut() {
        if case.expect.get("logs").is_some() {
            let records: Vec<Value> = logs
                .iter()
                .map(|(source, message)| {
                    let level = match source {
                        Source::ParserError => "error",
                        Source::BuilderInfo => "info",
                        Source::ParserWarning
                        | Source::GeneratorWarning
                        | Source::ScopeWarning(_) => "warning",
                    };
                    json!([level, message])
                })
                .collect();
            got.insert("logs".to_owned(), records.into());
        }
        // `check_command_warning` records the text its `assertLogs` looked for
        if let Some(warning) = case.expect.get("warning").and_then(Value::as_str)
            && logs.iter().any(|(_, message)| message.contains(warning))
        {
            got.insert("warning".to_owned(), warning.into());
        }
    }
    got
}

pub(super) struct Options {
    pub(super) parser: ParserOptions,
    pub(super) generator: GeneratorOptions,
    pub(super) into: Vec<Kind>,
    /// `into` was a collection, which the error message shows.
    pub(super) into_list: bool,
    /// The `schema` the parser types the tree from, as recorded.
    pub(super) schema: Option<Value>,
}

impl Options {
    /// `None` for an option this runner does not know.
    pub(super) fn of(opts: &Value) -> Option<Self> {
        let mut parser = ParserOptions::default();
        let mut generator = GeneratorOptions::default();
        let mut into = Vec::new();
        let mut into_list = false;
        let mut schema = None;
        for (key, value) in opts.as_object()? {
            match key.as_str() {
                "pretty" => generator.pretty = value.as_bool()?,
                "identify" => {
                    generator.identify = match value {
                        Value::Bool(true) => Identify::Always,
                        Value::String(text) if text == "true" => Identify::Always,
                        Value::String(text) if text == "safe" => Identify::Safe,
                        Value::Bool(false) => Identify::Never,
                        _ => return None,
                    }
                }
                "normalize_functions" => {
                    generator.normalize_functions = Some(match value {
                        Value::Bool(false) => String::new(),
                        Value::Bool(true) => "upper".to_owned(),
                        value => value.as_str()?.to_owned(),
                    })
                }
                "unsupported_level" => generator.unsupported_level = level(value)?,
                "error_level" => parser.error_level = level(value)?,
                "comments" => generator.comments = value.as_bool()?,
                "normalize" => generator.normalize = value.as_bool()?,
                "leading_comma" => generator.leading_comma = value.as_bool()?,
                "max_text_width" => generator.max_text_width = value.as_u64()?.try_into().ok()?,
                "pad" => generator.pad = value.as_u64()?.try_into().ok()?,
                "indent" => generator.indent = value.as_u64()?.try_into().ok()?,
                "max_nodes" => parser.max_nodes = value.as_i64()?,
                "into" => {
                    let names = match value {
                        Value::Array(names) => {
                            into_list = true;
                            names.iter().collect()
                        }
                        name => vec![name],
                    };
                    into = names
                        .into_iter()
                        .map(|name| Kind::from_name(name.as_str()?))
                        .collect::<Option<_>>()?;
                }
                "schema" if value.is_null() => {}
                "schema" => schema = Some(value.clone()),
                // the recorded `read` and `write` say the rest
                "direction" | "parse_only" | "check_command_warning" => {}
                // `transpile(identity=False)` leaves a missing `write` as the base dialect
                "identity" if value == &Value::Bool(false) => {}
                _ => return None,
            }
        }
        Some(Self {
            parser,
            generator,
            into,
            into_list,
            schema,
        })
    }
}

fn level(value: &Value) -> Option<ErrorLevel> {
    match value.as_str()? {
        "IGNORE" => Some(ErrorLevel::Ignore),
        "WARN" => Some(ErrorLevel::Warn),
        "RAISE" => Some(ErrorLevel::Raise),
        "IMMEDIATE" => Some(ErrorLevel::Immediate),
        _ => None,
    }
}

/// What the recording of `case` would hold if sqlglot behaved as the port does.
fn produce(case: &Case, input: &str, mut options: Options) -> Result<Value, SqlglotError> {
    let read = case.read.as_deref().unwrap_or("");
    if case.op == "transpile" {
        let write = case.write.as_deref().unwrap_or("");
        let sql = match &options.schema {
            None => {
                ferrosql_core::transpile(input, read, write, options.parser, options.generator)?
            }
            Some(recorded) => transpile_typed(input, read, write, recorded, &options)?,
        };
        return Ok(match &sql[..] {
            [only] => json!({"sql": only}),
            _ => json!({"sql": sql}),
        });
    }

    let dialect = Dialect::get_or_raise(read)?;
    let (mut ast, root) = match &options.into[..] {
        [] => dialect.parse_one(input, options.parser)?,
        kinds => parse_into(&dialect, kinds, options.into_list, input, options.parser)?,
    };
    if let Some(recorded) = &options.schema {
        let inferred = infer(
            &mut ast,
            &[Some(root)],
            &dialect,
            recorded,
            input,
            options.parser,
        );
        inferred.map_err(|error| match options.into[..] {
            [kind] if !options.into_list => into_error(kind, input, error),
            _ => error,
        })?;
    }
    let tree = tree(&ast, root);
    let mut got = serde_json::Map::new();
    if case.expect.get("parses").is_some() {
        got.insert("parses".to_owned(), true.into());
    } else {
        let write = match case.op.as_str() {
            "parse_one" => {
                options.generator.unsupported_level = ErrorLevel::Ignore;
                dialect
            }
            _ => Dialect::get_or_raise(case.write.as_deref().unwrap_or(""))?,
        };
        let sql = write.generate(&mut ast, root, options.generator)?;
        got.insert("sql".to_owned(), sql.into());
    }
    got.insert("tree".to_owned(), tree.into());
    Ok(Value::Object(got))
}

/// `Parser(schema=...)`, with `ensure_schema(recorded, dialect=dialect)`.
pub(super) fn infer(
    ast: &mut Ast,
    statements: &[Option<NodeId>],
    dialect: &Dialect,
    recorded: &Value,
    sql: &str,
    options: ParserOptions,
) -> Result<(), SqlglotError> {
    if recorded.is_null() {
        return Ok(());
    }
    let mut schema = schema(&json!({"schema": recorded, "dialect": dialect.data.name}))?;
    infer_types(
        ast,
        statements,
        dialect,
        &mut schema,
        sql,
        options.max_nodes,
    )
}

fn transpile_typed(
    input: &str,
    read: &str,
    write: &str,
    recorded: &Value,
    options: &Options,
) -> Result<Vec<String>, SqlglotError> {
    let write = Dialect::get_or_raise(write)?;
    let dialect = Dialect::get_or_raise(read)?;
    let (mut ast, statements) = dialect.parse(input, options.parser)?;
    infer(
        &mut ast,
        &statements,
        &dialect,
        recorded,
        input,
        options.parser,
    )?;
    statements
        .into_iter()
        .map(|statement| match statement {
            Some(root) => write.generate(&mut ast, root, options.generator.clone()),
            None => Ok(String::new()),
        })
        .collect()
}

pub(super) fn parse_into(
    dialect: &Dialect,
    kinds: &[Kind],
    list: bool,
    sql: &str,
    options: ParserOptions,
) -> Result<(Ast, NodeId), SqlglotError> {
    let (ast, statements) = match kinds {
        &[kind] if !list => dialect.parse_into(kind, sql, options)?,
        kinds => dialect.parse_into_any(kinds, false, sql, options)?,
    };
    match statements.first() {
        Some(&Some(first)) => Ok((ast, first)),
        _ => {
            let message = format!("No expression was parsed from '{sql}'");
            Err(ParseError::with_errors(&message, Vec::new()).into())
        }
    }
}

/// `common.py::error_dict`. `None` for an error sqlglot would not raise.
pub(super) fn error_dict(error: &SqlglotError) -> Option<Value> {
    let message = error.to_string();
    Some(match error {
        SqlglotError::Parse(parse) => json!({
            "error": "ParseError",
            "message": message,
            "errors": parse.errors.iter().map(detail).collect::<Vec<_>>(),
        }),
        SqlglotError::Token(token) => json!({
            "error": "TokenError",
            "message": message,
            "start": token.start,
            "end": token.end,
        }),
        SqlglotError::Unsupported(_) => json!({"error": "UnsupportedError", "message": message}),
        SqlglotError::Value(_) => json!({"error": "ValueError", "message": message}),
        _ => return None,
    })
}

fn detail(error: &ErrorDetail) -> Value {
    json!({
        "description": error.description,
        "line": error.line,
        "col": error.col,
        "start_context": error.start_context,
        "highlight": error.highlight,
        "end_context": error.end_context,
        "into_expression": error.into_expression,
    })
}
