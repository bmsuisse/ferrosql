//! The parts of `sqlglot/generator.py` ported so far: JSON paths in the default dialect.

use super::{Generator, Sql};
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::{Entry, GeneratorClass};

impl Ast {
    // py: generator.py::Generator.jsonpath_sql
    pub fn jsonpath_sql(&self, id: NodeId) -> String {
        let path: String = self
            .expressions(id)
            .iter()
            .map(|part| self.json_path_part(part))
            .collect();
        format!("'{}'", path.trim_start_matches('.').replace('\'', "''"))
    }

    /// `json_path_part`, with `jsonpath.py::JSON_PATH_PART_TRANSFORMS` for the node kinds.
    // py: generator.py::Generator.json_path_part
    #[recursive::recursive]
    pub(crate) fn json_path_part(&self, value: &Value) -> String {
        let id = match value {
            Value::Node(id) => *id,
            Value::Str(text) => return format!("\"{}\"", text.replace('"', "\\\"")),
            Value::Int(value) => return value.to_string(),
            Value::BigInt(digits) => return digits.clone(),
            _ => return String::new(),
        };
        let this = self.this(id);
        match self[id].kind {
            Kind::JSONPathFilter => format!("?{}", this.as_str().unwrap_or("")),
            Kind::JSONPathKey => self.jsonpathkey_sql(id),
            Kind::JSONPathRecursive => match this {
                Value::Node(_) => format!("..{}", self.json_path_part(this)),
                _ => format!("..{}", this.as_str().unwrap_or("")),
            },
            Kind::JSONPathRoot => "$".to_owned(),
            Kind::JSONPathScript => format!("({}", this.as_str().unwrap_or("")),
            Kind::JSONPathSelector => format!("[{}]", self.json_path_part(this)),
            Kind::JSONPathSlice => ["start", "end", "step"]
                .iter()
                .map(|key| self.get(id, key))
                .filter(|part| !part.is_none())
                .map(|part| self.json_path_part(part))
                .collect::<Vec<_>>()
                .join(":"),
            // py: generator.py::Generator._jsonpathsubscript_sql
            Kind::JSONPathSubscript => bracketed(&self.json_path_part(this)),
            Kind::JSONPathUnion => {
                let parts: Vec<_> = self
                    .expressions(id)
                    .iter()
                    .map(|part| self.json_path_part(part))
                    .collect();
                format!("[{}]", parts.join(","))
            }
            Kind::JSONPathWildcard => "*".to_owned(),
            _ => String::new(),
        }
    }

    // py: generator.py::Generator._jsonpathkey_sql
    #[recursive::recursive]
    fn jsonpathkey_sql(&self, id: NodeId) -> String {
        let this = self.this(id);
        let Value::Str(key) = this else {
            return format!(".{}", self.json_path_part(this));
        };
        if is_safe_identifier(key) {
            return format!(".{key}");
        }
        format!("[{}]", self.json_path_part(this))
    }
}

fn bracketed(this: &str) -> String {
    if this.is_empty() {
        String::new()
    } else {
        format!("[{this}]")
    }
}

/// `SAFE_IDENTIFIER_RE.match`: `^[_a-zA-Z][\w]*$`, where `$` also allows a final newline.
fn is_safe_identifier(text: &str) -> bool {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_alphanumeric())
}

/// The generator's JSON path methods, which follow the dialect's settings.
impl Generator {
    // py: generator.py::Generator.jsonpath_sql
    pub fn jsonpath_entry(&mut self, id: NodeId) -> Sql {
        self.reach("jsonpath_sql");
        let mut path = String::new();
        for part in self.ast.expressions(id).to_vec() {
            path.push_str(&match part {
                Value::Node(id) => self.sql(id)?,
                value => self.json_path_value(&value)?,
            });
        }
        let path = path.trim_start_matches('.');
        if !self.flags.quote_json_path {
            return Ok(path.to_owned());
        }
        let path = self.escape_str(path, true);
        Ok(format!(
            "{}{path}{}",
            self.dialect.quote_start, self.dialect.quote_end
        ))
    }

    /// `json_path_part(expression)` for any argument value.
    // py: generator.py::Generator.json_path_part
    #[recursive::recursive]
    pub(crate) fn json_path_value(&mut self, value: &Value) -> Sql {
        Ok(match value {
            Value::Node(id) => {
                let kind = self.ast[*id].kind;
                return match self.class.entry(|flags| flags.transforms, &kind) {
                    // A dialect's own `TRANSFORMS` entry for the part
                    Some(Entry::Ported(class)) if class != GeneratorClass::Root => {
                        self.dispatch(*id)
                    }
                    _ => self.json_path_part_sql(*id),
                };
            }
            Value::Int(value) => value.to_string(),
            Value::BigInt(digits) => digits.clone(),
            Value::Str(text)
                if self.quote_json_path_keys && self.flags.json_path_single_quote_escape =>
            {
                format!("'{}'", text.replace('\'', "\\'"))
            }
            Value::Str(text) => format!("\"{}\"", text.replace('"', "\\\"")),
            _ => String::new(),
        })
    }

    /// The `TRANSFORMS` entry of a path part.
    // py: jsonpath.py::JSON_PATH_PART_TRANSFORMS
    // py: generator.py::Generator._jsonpathsubscript_sql
    pub(crate) fn jsonpathsubscript_sql_base(&mut self, this: Value) -> Sql {
        self.reach("_jsonpathsubscript_sql");
        Ok(bracketed(&self.json_path_value(&this)?))
    }

    /// `sql(part)`: a part the generator has no transform for is an error here, while
    /// `json_path_part` only reports it.
    pub(crate) fn json_path_dispatch(&mut self, id: NodeId) -> Sql {
        let kind = self.ast[id].kind;
        if !self.flags.supported_json_path_parts.contains(&kind) {
            let message = format!("Unsupported expression type {}", kind.info().name);
            return Err(crate::errors::SqlglotError::Value(message));
        }
        self.json_path_part_sql(id)
    }

    pub fn json_path_part_sql(&mut self, id: NodeId) -> Sql {
        let kind = self.ast[id].kind;
        if !self.flags.supported_json_path_parts.contains(&kind) {
            let message = format!("Unsupported JSONPathPart type {}", kind.info().name);
            self.unsupported(&message)?;
            return Ok(String::new());
        }
        let this = self.ast.this(id).clone();
        let text = this.as_str().unwrap_or("").to_owned();
        Ok(match kind {
            Kind::JSONPathFilter => format!("?{text}"),
            Kind::JSONPathKey => return self.jsonpath_key_sql(id),
            Kind::JSONPathRecursive => match this {
                Value::Node(_) => format!("..{}", self.json_path_value(&this)?),
                _ => format!("..{text}"),
            },
            Kind::JSONPathRoot => "$".to_owned(),
            Kind::JSONPathScript => format!("({text}"),
            Kind::JSONPathSelector => format!("[{}]", self.json_path_value(&this)?),
            Kind::JSONPathSlice => {
                let mut parts = Vec::new();
                for key in ["start", "end", "step"] {
                    let part = self.ast.get(id, key).clone();
                    if !part.is_none() {
                        parts.push(self.json_path_value(&part)?);
                    }
                }
                parts.join(":")
            }
            // py: generator.py::Generator._jsonpathsubscript_sql
            Kind::JSONPathSubscript => self.jsonpathsubscript_sql(this)?,
            Kind::JSONPathUnion => {
                let mut parts = Vec::new();
                for part in self.ast.expressions(id).to_vec() {
                    parts.push(self.json_path_value(&part)?);
                }
                format!("[{}]", parts.join(","))
            }
            Kind::JSONPathWildcard => "*".to_owned(),
            _ => String::new(),
        })
    }

    // py: generator.py::Generator._jsonpathkey_sql
    fn jsonpath_key_sql(&mut self, id: NodeId) -> Sql {
        let this = self.ast.this(id).clone();
        // py: generators/hive.py::HiveGenerator._jsonpathkey_sql
        if this
            .as_node()
            .is_some_and(|part| self.ast.is(part, Kind::JSONPathWildcard))
            && self.class.lineage().contains(&GeneratorClass::Hive)
        {
            self.unsupported("Unsupported wildcard in JSONPathKey expression")?;
            return Ok(String::new());
        }
        let Value::Str(key) = &this else {
            let part = self.json_path_value(&this)?;
            return Ok(match part.is_empty() {
                true => part,
                false => format!(".{part}"),
            });
        };
        let forced = self.flag(id, "quoted") && self.flags.json_path_key_quoted_forces_brackets;
        if !forced && self.is_safe_json_path_key(key) {
            return Ok(format!(".{key}"));
        }
        let part = self.json_path_value(&this)?;
        Ok(
            match self.quote_json_path_keys && self.flags.json_path_bracketed_key_supported {
                true => format!("[{part}]"),
                false => format!(".{part}"),
            },
        )
    }

    /// `SAFE_JSON_PATH_KEY_RE.match`, which BigQuery and Hive widen with `-`.
    fn is_safe_json_path_key(&self, key: &str) -> bool {
        let lineage = self.class.lineage();
        let word = |c: char| c == '_' || c.is_alphanumeric();
        let dashed = |c: char| c == '-' || word(c);
        let key_without_newline = key.strip_suffix('\n').unwrap_or(key);
        if lineage.contains(&GeneratorClass::BigQuery) {
            return key_without_newline.chars().all(dashed);
        }
        if lineage.contains(&GeneratorClass::Hive) && !lineage.contains(&GeneratorClass::Databricks)
        {
            let mut chars = key_without_newline.chars();
            return chars
                .next()
                .is_some_and(|c| c == '_' || c == '-' || c.is_ascii_alphabetic())
                && chars.all(dashed);
        }
        is_safe_identifier(key)
    }
}
