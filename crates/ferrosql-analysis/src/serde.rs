//! `dump` and `load`: an expression as a flat list of payloads, from `sqlglot/serde.py`.
//!
//! A [`Payload`] is one of Python's dicts. Its JSON keys are `i`, `k`, `a`, `c`, `t`, `o`, `m`, `v`;
//! turning it into JSON or Python objects is left to the caller.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use crate::ast::{Ast, DType, KIND_INFO, Kind, Meta, NodeId, Subclass, Value};

/// `klass` of a `DType` value, which `dump` writes under `c` with the member's value under `v`.
pub const DATA_TYPE: &str = "DataType.Type";

const MODULE: &str = "sqlglot.expressions";

#[derive(Debug)]
pub struct Payload {
    /// `i`: position of the parent's payload.
    pub index: Option<i64>,
    /// `k`
    pub arg_key: Option<String>,
    /// `a`
    pub is_array: bool,
    pub content: Content,
}

#[derive(Debug)]
pub enum Content {
    Expr {
        kind: Kind,
        /// The user class, when the node has one; `kind` is then its base.
        subclass: Option<&'static Subclass>,
        /// `t`; empty when absent.
        dtype: Vec<Payload>,
        /// `o`; empty when absent.
        comments: Vec<String>,
        /// `m`; `Some` but empty for `{}`. Node ids belong to the arena of the dumped tree.
        meta: Option<Meta>,
    },
    /// `v`, and for [`Value::DType`] also `c`.
    Value(Value),
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SerdeError {
    UnknownClass(String),
    UnknownDType(String),
    Missing(&'static str),
    /// `i` does not name an earlier expression.
    BadParent(i64),
    /// The root, or a `t`, is a plain value.
    NotAnExpression,
}

impl fmt::Display for SerdeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SerdeError::UnknownClass(name) => write!(f, "unknown expression class {name}"),
            SerdeError::UnknownDType(value) => write!(f, "'{value}' is not a valid DType"),
            SerdeError::Missing(key) => write!(f, "payload has no '{key}'"),
            SerdeError::BadParent(index) => write!(f, "payload {index} is not an expression"),
            SerdeError::NotAnExpression => f.write_str("payload is not an expression"),
        }
    }
}

impl std::error::Error for SerdeError {}

/// The `c` of an expression class: its qualified name, with the module that defines it.
pub fn class_name(kind: Kind, subclass: Option<&Subclass>) -> String {
    if let Some(class) = subclass {
        return class.path.clone();
    }
    let info = kind.info();
    if info.module.is_empty() {
        info.name.to_owned()
    } else {
        format!("{MODULE}.{}.{}", info.module, info.name)
    }
}

/// The class a `c` names: one of sqlglot's, or one declared with [`Subclass::register`].
///
/// ```
/// use ferrosql_core::ast::{Kind, Subclass};
/// use ferrosql_core::serde::{class_kind, class_name};
///
/// let class = Subclass::new(Kind::Expression, "tests.Custom").register();
/// assert_eq!(class_kind("tests.Custom"), Ok((Kind::Expression, Some(class))));
/// assert_eq!(class_name(Kind::Expression, Some(class)), "tests.Custom");
/// ```
///
/// # Errors
/// [`SerdeError::UnknownClass`] for any other name.
pub fn class_kind(name: &str) -> Result<(Kind, Option<&'static Subclass>), SerdeError> {
    if let Some(class) = Subclass::find(name) {
        return Ok((class.base, Some(class)));
    }
    let (module, class) = name.rsplit_once('.').unwrap_or((MODULE, name));
    let ours = module
        .strip_prefix(MODULE)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'));
    Kind::from_name(class)
        .filter(|_| ours)
        .map(|kind| (kind, None))
        .ok_or_else(|| SerdeError::UnknownClass(name.to_owned()))
}

// py: sqlglot/serde.py::dump
#[recursive::recursive]
pub fn dump(ast: &Ast, expression: NodeId) -> Vec<Payload> {
    let root = Value::Node(expression);
    let mut payloads = Vec::new();
    let mut stack = vec![(&root, None, None, false)];

    while let Some((value, index, arg_key, is_array)) = stack.pop() {
        let i = i64::try_from(payloads.len()).ok();
        let content = match value {
            Value::Node(id) => {
                let node = &ast[*id];
                for (key, vs) in node.args.iter().rev() {
                    match vs {
                        Value::List(vs) => {
                            stack.extend(vs.iter().rev().map(|v| (v, i, Some(key), true)));
                        }
                        Value::None => {}
                        vs => stack.push((vs, i, Some(key), false)),
                    }
                }
                Content::Expr {
                    kind: node.kind,
                    subclass: node.subclass,
                    dtype: ast
                        .type_of(*id)
                        .filter(|dtype| dtype != id)
                        .map_or_else(Vec::new, |dtype| dump(ast, dtype)),
                    comments: node.comments.clone(),
                    meta: (node.empty_meta || node.meta.iter().len() > 0)
                        .then(|| node.meta.clone()),
                }
            }
            value => Content::Value(value.clone()),
        };
        payloads.push(Payload {
            index,
            arg_key: arg_key.map(str::to_owned),
            is_array,
            content,
        });
    }
    payloads
}

/// Loads into `ast`. Returns the root, a node or a `DType`; [`Value::None`] for no payloads.
///
/// # Errors
/// For payloads that `dump` cannot have written: what Python raises on, or has no `Value` here.
// py: sqlglot/serde.py::load
#[recursive::recursive]
pub fn load(ast: &mut Ast, payloads: Vec<Payload>) -> Result<Value, SerdeError> {
    let mut payloads = payloads.into_iter();
    let Some(payload) = payloads.next() else {
        return Ok(Value::None);
    };
    let root = _load(ast, payload.content)?;
    let mut nodes = vec![root.clone()];
    for payload in payloads {
        let node = _load(ast, payload.content)?;
        nodes.push(node.clone());

        let index = payload.index.ok_or(SerdeError::Missing("i"))?;
        // A negative index counts from the end, as `nodes[i]` does in Python.
        let back = usize::try_from(index.unsigned_abs()).ok();
        let at = back.and_then(|back| match index < 0 {
            true => nodes.len().checked_sub(back),
            false => Some(back),
        });
        let parent = at
            .and_then(|at| nodes.get(at))
            .and_then(Value::as_node)
            .ok_or(SerdeError::BadParent(index))?;
        let arg_key = payload.arg_key.ok_or(SerdeError::Missing("k"))?;
        let arg_key = static_key(ast.signature(parent).arg_types, &arg_key);

        if payload.is_array {
            ast.append(parent, arg_key, node);
        } else {
            ast.set(parent, arg_key, node);
        }
    }
    Ok(root)
}

// py: sqlglot/serde.py::_load
fn _load(ast: &mut Ast, content: Content) -> Result<Value, SerdeError> {
    let (kind, subclass, dtype, comments, meta) = match content {
        Content::Value(value) => return Ok(value),
        Content::Expr {
            kind,
            subclass,
            dtype,
            comments,
            meta,
        } => (kind, subclass, dtype, comments, meta),
    };
    let dtype = match load(ast, dtype)? {
        Value::None => None,
        value => Some(value.as_node().ok_or(SerdeError::NotAnExpression)?),
    };
    let id = ast.create(kind, []);
    let node = &mut ast[id];
    node.subclass = subclass;
    node.dtype = dtype;
    node.comments = comments;
    node.empty_meta = meta.as_ref().is_some_and(|meta| meta.iter().len() == 0);
    node.meta = meta.unwrap_or_default();
    Ok(Value::Node(id))
}

/// Args are keyed by `&'static str`: a key no class declares is leaked, once per distinct name.
fn static_key(own: &[(&'static str, bool)], key: &str) -> &'static str {
    static OTHERS: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let declared = own
        .iter()
        .chain(KIND_INFO.iter().flat_map(|info| info.arg_types))
        .find(|(name, _)| *name == key);
    if let Some((name, _)) = declared {
        return name;
    }
    // A poisoned set is still a valid set
    let mut others = OTHERS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(name) = others.get(key) {
        return name;
    }
    let name: &'static str = String::leak(key.to_owned());
    others.insert(name);
    name
}

/// The `DType(value)` of a `DataType.Type` payload.
///
/// # Errors
/// [`SerdeError::UnknownDType`] when no member has the value.
pub fn dtype_value(value: &str) -> Result<Value, SerdeError> {
    DType::from_value(value)
        .map(Value::DType)
        .ok_or_else(|| SerdeError::UnknownDType(value.to_owned()))
}
