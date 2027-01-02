//! Fast raw-`PyDict` schema ingestion and cached `MappingSchema` type checks.

use std::borrow::Cow;

use ferrosql_core::ast::{Ast, Kind, NodeId};
use ferrosql_core::dialects::{Dialect, NormalizationStrategy};
use ferrosql_core::optimizer::schema::{Mapping, MappingSchema};
use ferrosql_core::trie::FastSet;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyString, PyType};

/// Cached `ferrosql.schema.MappingSchema` class object.
pub(crate) fn mapping_schema_cls(py: Python<'_>) -> PyResult<&Bound<'_, PyType>> {
    static CLS: PyOnceLock<Py<PyType>> = PyOnceLock::new();
    let cls = CLS.get_or_try_init(py, || {
        Ok::<_, PyErr>(
            py.import("ferrosql.schema")?
                .getattr("MappingSchema")?
                .cast_into::<PyType>()?
                .unbind(),
        )
    })?;
    Ok(cls.bind(py))
}

/// Returns `true` when `schema` is an exact `MappingSchema` instance with no instance-level
/// overrides of `get_column_type` or `column_names`.
pub(crate) fn is_plain_mapping_schema(schema: &Bound<'_, PyAny>) -> PyResult<bool> {
    let py = schema.py();
    if !schema.get_type().is(mapping_schema_cls(py)?) {
        return Ok(false);
    }
    let dict = schema.getattr(intern!(py, "__dict__"))?;
    let dict = dict.cast::<PyDict>()?;
    Ok(!dict.contains(intern!(py, "get_column_type"))?
        && !dict.contains(intern!(py, "column_names"))?)
}

fn is_plain_ascii_ident(name: &str) -> bool {
    let bytes = name.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && rest.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_')
}

fn fold_key_in_place(mut name: String, is_table: bool, dialect: &Dialect) -> String {
    match dialect.normalization_strategy {
        NormalizationStrategy::CaseSensitive => name,
        NormalizationStrategy::CaseInsensitiveExceptTables if is_table => name,
        NormalizationStrategy::Uppercase | NormalizationStrategy::CaseInsensitiveUppercase => {
            name.make_ascii_uppercase();
            name
        }
        _ => {
            name.make_ascii_lowercase();
            name
        }
    }
}

fn fold_key_buf<'a>(
    name: &'a str,
    is_table: bool,
    dialect: &Dialect,
    buf: &'a mut [u8; 64],
) -> Cow<'a, str> {
    let upper = match dialect.normalization_strategy {
        NormalizationStrategy::CaseSensitive => return Cow::Borrowed(name),
        NormalizationStrategy::CaseInsensitiveExceptTables if is_table => {
            return Cow::Borrowed(name);
        }
        NormalizationStrategy::Uppercase | NormalizationStrategy::CaseInsensitiveUppercase => true,
        _ => false,
    };
    let bytes = name.as_bytes();
    let already_folded = if upper {
        bytes.iter().all(|b| !b.is_ascii_lowercase())
    } else {
        bytes.iter().all(|b| !b.is_ascii_uppercase())
    };
    if already_folded {
        return Cow::Borrowed(name);
    }
    if bytes.len() <= buf.len() {
        for (dst, &src) in buf[..bytes.len()].iter_mut().zip(bytes) {
            *dst = if upper {
                src.to_ascii_uppercase()
            } else {
                src.to_ascii_lowercase()
            };
        }
        if let Ok(s) = std::str::from_utf8(&buf[..bytes.len()]) {
            return Cow::Borrowed(s);
        }
    }
    Cow::Owned(if upper {
        name.to_ascii_uppercase()
    } else {
        name.to_ascii_lowercase()
    })
}

/// Builds a `MappingSchema` directly from a flat `{table: {col: type}}` Python `dict` containing
/// only tables referenced by `(ast, root)` (and `extra_tables`), skipping Python wrapper creation
/// and full-schema parsing. Returns `Ok(None)` for any shape that should fall back to Python's
/// `MappingSchema` so all errors and edge cases keep exact sqlglot parity.
pub(crate) fn schema_from_pydict_for_ast(
    obj: &Bound<'_, PyAny>,
    ast: &Ast,
    root: NodeId,
    extra_asts: &[(Ast, NodeId)],
    extra_tables: &[&str],
    dialect: &Dialect,
    need_types: bool,
) -> PyResult<Option<MappingSchema>> {
    if !dialect.is_stock() {
        return Ok(None);
    }
    if obj.is_none() {
        return Ok(MappingSchema::empty(dialect.clone()).ok());
    }
    if !obj.is_exact_instance_of::<PyDict>() {
        return Ok(None);
    }
    let dict = obj.cast::<PyDict>()?;
    if dict.is_empty() {
        return Ok(MappingSchema::empty(dialect.clone()).ok());
    }

    let mut needed: FastSet<String> = FastSet::default();
    let mut fold_buf = [0u8; 64];
    for (tree, tree_root) in
        std::iter::once((ast, root)).chain(extra_asts.iter().map(|(a, r)| (a, *r)))
    {
        for id in tree.dfs(tree_root) {
            if tree[id].kind != Kind::Table {
                continue;
            }
            if !tree.text(id, "db").is_empty() || !tree.text(id, "catalog").is_empty() {
                return Ok(None);
            }
            let name = tree.name(id);
            if name.is_empty() {
                continue;
            }
            if !is_plain_ascii_ident(name) {
                return Ok(None);
            }
            let folded = fold_key_buf(name, true, dialect, &mut fold_buf);
            if !needed.contains(folded.as_ref()) {
                needed.insert(folded.into_owned());
            }
        }
    }
    for &extra in extra_tables {
        if !is_plain_ascii_ident(extra) {
            return Ok(None);
        }
        let folded = fold_key_buf(extra, true, dialect, &mut fold_buf);
        if !needed.contains(folded.as_ref()) {
            needed.insert(folded.into_owned());
        }
    }
    if needed.is_empty() {
        return Ok(None);
    }

    let mut matched: Vec<(String, Mapping)> = Vec::new();
    for (k, v) in dict.iter() {
        let Ok(tkey) = k.cast::<PyString>() else {
            return Ok(None);
        };
        let tname = tkey.to_cow()?;
        if !is_plain_ascii_ident(&tname) {
            return Ok(None);
        }
        if !v.is_exact_instance_of::<PyDict>() {
            return Ok(None);
        }
        let cols_dict = v.cast::<PyDict>()?;
        if cols_dict.is_empty() {
            return Ok(None);
        }
        let folded_ref = fold_key_buf(&tname, true, dialect, &mut fold_buf);
        if !needed.contains(folded_ref.as_ref()) {
            continue;
        }
        let folded = folded_ref.into_owned();
        let mut cols = Vec::with_capacity(cols_dict.len());
        for (ck, cv) in cols_dict.iter() {
            let Ok(ckey) = ck.cast::<PyString>() else {
                return Ok(None);
            };
            let cname = ckey.to_cow()?;
            if !is_plain_ascii_ident(&cname) {
                return Ok(None);
            }
            let cval_mapping = if need_types {
                let Ok(cval) = cv.cast::<PyString>() else {
                    return Ok(None);
                };
                Mapping::Type(cval.to_cow()?.into_owned())
            } else {
                if !cv.is_exact_instance_of::<PyString>() {
                    return Ok(None);
                }
                Mapping::Other
            };
            cols.push((
                fold_key_in_place(cname.into_owned(), false, dialect),
                cval_mapping,
            ));
        }
        if let Some((_, existing)) = matched.iter_mut().find(|(name, _)| *name == folded) {
            if let Mapping::Dict(entries) = existing {
                for (cn, ct) in cols {
                    if let Some((_, slot)) = entries.iter_mut().find(|(n, _)| *n == cn) {
                        *slot = ct;
                    } else {
                        entries.push((cn, ct));
                    }
                }
            }
        } else {
            matched.push((folded, Mapping::Dict(cols)));
        }
    }
    if matched.is_empty() {
        return Ok(None);
    }
    // Names are already normalized plain ASCII identifiers.
    Ok(Some(MappingSchema::from_ephemeral_mapping(
        Mapping::Dict(matched),
        dialect.clone(),
    )))
}
