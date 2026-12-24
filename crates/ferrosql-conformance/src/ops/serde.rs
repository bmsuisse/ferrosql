//! Op: serde. Loads the recorded payloads into a tree, then compares its `repr` and its `dump`.
//!
//! `{"$tree": payloads}` is the recorder's spelling of an expression held in `meta`.

use std::borrow::Cow;
use std::sync::Once;

use ferrosql_core::ast::{Ast, Kind, Meta, NodeId, Subclass, Value as Arg};
use ferrosql_core::serde::{self, Content, DATA_TYPE, Payload, SerdeError};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{Case, Outcome};

/// Deeper trees are recorded as a hash of their dump (`tools/common.py::MAX_REPR_DEPTH`).
const MAX_REPR_DEPTH: usize = 150;

pub fn run(case: &Case) -> Outcome {
    if case.env.is_some() {
        return Outcome::NotImplemented;
    }
    declare_test_classes();
    match replay(&case.input) {
        // Compared as text, so that key order counts too.
        Ok((tree, dumped)) => {
            let (dumped, input) = (dumped.to_string(), case.input.to_string());
            let got = json!({"tree": tree, "roundtrip": dumped == input});
            super::compare(&got, &case.expect)
        }
        Err(error) => Outcome::Fail(format!("error: {error}")),
    }
}

/// `class CustomExpression(exp.Expression)`, which `tests/test_serde.py` declares.
fn declare_test_classes() {
    static DECLARED: Once = Once::new();
    DECLARED.call_once(|| {
        Subclass::new(Kind::Expression, "tests.test_serde.CustomExpression").register();
    });
}

/// The expected `tree` of the loaded payloads, and their dump.
fn replay(input: &Value) -> Result<(Option<String>, Value), SerdeError> {
    let mut ast = Ast::new();
    let payloads = payloads(&mut ast, input)?;
    let Some(root) = serde::load(&mut ast, payloads)?.as_node() else {
        return Ok((None, Value::Null));
    };
    let dumped = dump(&ast, serde::dump(&ast, root));
    Ok((Some(tree(&ast, root)), dumped))
}

/// The `repr` of a tree, or a hash of its dump if it is very deep.
pub(crate) fn tree(ast: &Ast, root: NodeId) -> String {
    let is_deep = ast
        .walk(root, true)
        .any(|id| ast.ancestors(id).nth(MAX_REPR_DEPTH).is_some());
    if !is_deep {
        return ast.repr(root);
    }
    let mut canonical = dump(ast, serde::dump(ast, root));
    canonical.sort_all_objects();
    let digest = Sha256::digest(canonical.to_string().as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256:{hex}")
}

/// Reads payloads; `null` and `[]` are none.
pub(super) fn payloads(ast: &mut Ast, input: &Value) -> Result<Vec<Payload>, SerdeError> {
    let items = input.as_array().map_or(&[][..], Vec::as_slice);
    items.iter().map(|item| payload(ast, item)).collect()
}

fn payload(ast: &mut Ast, item: &Value) -> Result<Payload, SerdeError> {
    let content = match item.get("c").and_then(Value::as_str) {
        None => Content::Value(value(ast, item.get("v").ok_or(SerdeError::Missing("v"))?)?),
        Some(DATA_TYPE) => {
            let name = item.get("v").and_then(Value::as_str);
            Content::Value(serde::dtype_value(name.ok_or(SerdeError::Missing("v"))?)?)
        }
        Some(class) => {
            let comments = item.get("o").and_then(Value::as_array);
            let comments = comments.into_iter().flatten();
            let meta = match item.get("m").and_then(Value::as_object) {
                Some(meta) => Some(read_meta(ast, meta)?),
                None => None,
            };
            let (kind, subclass) = serde::class_kind(class)?;
            Content::Expr {
                kind,
                subclass,
                dtype: payloads(ast, item.get("t").unwrap_or(&Value::Null))?,
                comments: comments
                    .filter_map(|comment| comment.as_str().map(str::to_owned))
                    .collect(),
                meta,
            }
        }
    };
    Ok(Payload {
        index: item.get("i").and_then(Value::as_i64),
        arg_key: item.get("k").and_then(Value::as_str).map(str::to_owned),
        is_array: item.get("a").and_then(Value::as_bool).unwrap_or(false),
        content,
    })
}

fn read_meta(ast: &mut Ast, entries: &Map<String, Value>) -> Result<Meta, SerdeError> {
    let mut meta = Meta::default();
    for (key, entry) in entries {
        let entry = value(ast, entry)?;
        meta.insert(Cow::Owned(key.clone()), entry);
    }
    Ok(meta)
}

fn value(ast: &mut Ast, json: &Value) -> Result<Arg, SerdeError> {
    Ok(match json {
        Value::Null => Arg::None,
        Value::Bool(found) => Arg::Bool(*found),
        // A float has no `ast::Value`.
        Value::Number(number) => Arg::Int(number.as_i64().ok_or(SerdeError::Missing("int"))?),
        Value::String(found) => found.as_str().into(),
        Value::Array(items) => Arg::List(
            items
                .iter()
                .map(|item| value(ast, item))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(object) => {
            let tree = object.get("$tree").ok_or(SerdeError::NotAnExpression)?;
            let payloads = payloads(ast, tree)?;
            serde::load(ast, payloads)?
        }
    })
}

fn dump(ast: &Ast, payloads: Vec<Payload>) -> Value {
    let dumped = payloads.into_iter().map(|payload| {
        let mut item = Map::new();
        if let Some(index) = payload.index {
            item.insert("i".into(), index.into());
        }
        if let Some(arg_key) = payload.arg_key {
            item.insert("k".into(), arg_key.into());
        }
        if payload.is_array {
            item.insert("a".into(), true.into());
        }
        match payload.content {
            Content::Value(Arg::DType(dtype)) => {
                item.insert("c".into(), DATA_TYPE.into());
                item.insert("v".into(), dtype.value().into());
            }
            Content::Value(found) => {
                item.insert("v".into(), plain(ast, &found));
            }
            Content::Expr {
                kind,
                subclass,
                dtype,
                comments,
                meta,
            } => {
                item.insert("c".into(), serde::class_name(kind, subclass).into());
                if !dtype.is_empty() {
                    item.insert("t".into(), dump(ast, dtype));
                }
                if !comments.is_empty() {
                    item.insert("o".into(), comments.into());
                }
                if let Some(meta) = meta {
                    let meta = meta.iter();
                    let meta = meta.map(|(key, value)| (key.to_owned(), plain(ast, value)));
                    item.insert("m".into(), Value::Object(meta.collect()));
                }
            }
        }
        Value::Object(item)
    });
    Value::Array(dumped.collect())
}

/// `tools/common.py::plain`; a `DType` is a `str` there.
fn plain(ast: &Ast, value: &Arg) -> Value {
    match value {
        Arg::None => Value::Null,
        Arg::Bool(found) => (*found).into(),
        Arg::Int(found) => (*found).into(),
        Arg::BigInt(digits) => digits.as_str().into(),
        Arg::Str(found) => found.as_str().into(),
        Arg::DType(dtype) => dtype.value().into(),
        Arg::Node(id) => json!({"$tree": dump(ast, serde::dump(ast, *id))}),
        Arg::List(items) => items.iter().map(|item| plain(ast, item)).collect(),
        // Only the Python bindings make these
        Arg::Host(host) => host.text.as_str().into(),
    }
}
