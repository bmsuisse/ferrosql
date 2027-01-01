//! Fast raw-`PyDict` schema ingestion and cached `MappingSchema` type checks.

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

fn fold_key(name: &str, is_table: bool, dialect: &Dialect) -> String {
    match dialect.normalization_strategy {
        NormalizationStrategy::CaseSensitive => name.to_owned(),
        NormalizationStrategy::CaseInsensitiveExceptTables if is_table => name.to_owned(),
        NormalizationStrategy::Uppercase | NormalizationStrategy::CaseInsensitiveUppercase => {
            name.to_ascii_uppercase()
        }
        _ => name.to_ascii_lowercase(),
    }
}

/// Builds a `MappingSchema` directly from a flat `{table: {col: type}}` Python `dict` containing
/// only tables referenced by `(ast, root)` (and `extra_tables`), skipping Python wrapper creation
/// and full-schema parsing. Returns `Ok(None)` for any shape that should fall back to Python's
/// `MappingSchema` so all errors and edge cases keep exact sqlglot parity.
pub(crate) fn schema_from_pydict_for_ast(
    py: Python<'_>,
    obj: &Bound<'_, PyAny>,
    ast: &Ast,
    root: NodeId,
    extra_tables: &[&str],
    dialect: &Dialect,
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
    for id in ast.dfs(root) {
        if ast[id].kind != Kind::Table {
            continue;
        }
        if !ast.text(id, "db").is_empty() || !ast.text(id, "catalog").is_empty() {
            return Ok(None);
        }
        let name = ast.name(id);
        if name.is_empty() {
            continue;
        }
        if !is_plain_ascii_ident(name) {
            return Ok(None);
        }
        needed.insert(fold_key(name, true, dialect));
    }
    for &extra in extra_tables {
        if !is_plain_ascii_ident(extra) {
            return Ok(None);
        }
        needed.insert(fold_key(extra, true, dialect));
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
        let folded = fold_key(&tname, true, dialect);
        let is_needed = needed.contains(&folded);
        let mut cols = if is_needed {
            Vec::with_capacity(cols_dict.len())
        } else {
            Vec::new()
        };
        for (ck, cv) in cols_dict.iter() {
            let Ok(ckey) = ck.cast::<PyString>() else {
                return Ok(None);
            };
            let Ok(cval) = cv.cast::<PyString>() else {
                return Ok(None);
            };
            if is_needed {
                let cname = ckey.to_cow()?;
                let ctype = cval.to_cow()?;
                if !is_plain_ascii_ident(&cname) {
                    return Ok(None);
                }
                cols.push((
                    fold_key(&cname, false, dialect),
                    Mapping::Type(ctype.into_owned()),
                ));
            }
        }
        if is_needed {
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
    }
    if matched.is_empty() {
        return Ok(None);
    }
    // Names are already normalized plain ASCII identifiers.
    let _ = py;
    Ok(MappingSchema::from_mapping(Mapping::Dict(matched), dialect.clone(), false).ok())
}
