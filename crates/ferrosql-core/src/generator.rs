//! The parts of `sqlglot/generator.py` ported so far: JSON paths in the default dialect.

use crate::ast::{Ast, Kind, NodeId, Value};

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
    fn json_path_part(&self, value: &Value) -> String {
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
