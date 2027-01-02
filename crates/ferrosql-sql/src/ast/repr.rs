//! Debug-style rendering of expression trees.

use super::kinds::NON_PRINTABLE;
use super::{Ast, Kind, NodeId, Value};

impl Ast {
    // py: expressions/core.py::Expression.__repr__
    pub fn repr(&self, id: NodeId) -> String {
        self.to_s(&Value::Node(id), 0, false, false)
    }

    /// Like [`Ast::repr`], also showing missing args and node ids.
    ///
    /// ```
    /// # use ferrosql_core::ast::{Ast, Kind};
    /// let mut ast = Ast::default();
    /// let null = ast.create(Kind::Null, []);
    /// assert!(ast.repr_verbose(null).starts_with("Null(_type=None, _comments="));
    /// ```
    // py: expressions/core.py::Expression.to_s
    pub fn repr_verbose(&self, id: NodeId) -> String {
        self.to_s(&Value::Node(id), 0, false, true)
    }

    // py: expressions/core.py::_to_s
    fn to_s(&self, value: &Value, level: usize, repr_str: bool, verbose: bool) -> String {
        ferrosql_base::helper::maybe_grow(|| {
            let mut indent = format!("\n{}", "  ".repeat(level + 1));
            let text = match value {
                Value::Node(id) => return self.node_to_s(*id, level, indent, verbose),
                Value::List(values) => {
                    let items: Vec<_> = values
                        .iter()
                        .map(|value| self.to_s(value, level + 1, false, verbose))
                        .collect();
                    let items = items.join(&format!(",{indent}"));
                    if items.is_empty() {
                        indent.clear();
                    }
                    return format!("[{indent}{items}]");
                }
                // `str(tuple)`: its items by their `repr`
                Value::Tuple(values) => {
                    let item = |value| self.to_s(value, 0, true, verbose);
                    let items: Vec<_> = values.iter().map(item).collect();
                    let comma = if items.len() == 1 { "," } else { "" };
                    format!("({}{comma})", items.join(", "))
                }
                Value::Str(value) if repr_str => str_repr(value),
                Value::Str(value) => value.to_string(),
                Value::BigInt(value) => value.clone(),
                Value::None => "None".to_owned(),
                Value::Bool(true) => "True".to_owned(),
                Value::Bool(false) => "False".to_owned(),
                Value::Int(value) => value.to_string(),
                Value::DType(value) => format!("DType.{}", value.name()),
                Value::Host(host) => host.text.clone(),
            };
            splitlines(&dedent(text.trim_matches('\n'))).join(&indent)
        })
    }

    fn node_to_s(&self, id: NodeId, level: usize, mut indent: String, verbose: bool) -> String {
        let node = &self[id];
        let mut delim = format!(",{indent}");
        // Inline leaves for a more compact representation
        if self.is_leaf(id) {
            indent.clear();
            delim = ", ".to_owned();
        }

        let repr_str = self.is_string(id)
            || (self.is(id, Kind::Identifier) && node.args.get("quoted").truthy());
        let item = |key: &str, value: &Value| {
            let value = self.to_s(value, level + 1, repr_str, verbose);
            format!("{key}={value}")
        };
        let mut items: Vec<_> = node
            .args
            .iter()
            .filter(|(_, value)| verbose || !value.is_none() && **value != Value::List(Vec::new()))
            .map(|(key, value)| item(key, value))
            .collect();
        let info = node.kind.info();
        if !info.is_data_type {
            // A cast without a type shows its target.
            let to = || match info.is_cast {
                true => self.get(id, "to").clone(),
                false => Value::None,
            };
            let dtype = node.dtype.map_or_else(to, Value::Node);
            if verbose || dtype.truthy() {
                items.push(item("_type", &dtype));
            }
        }
        if verbose || !node.comments.is_empty() {
            let comments = match node.comments.is_empty() {
                true => Value::None,
                false => node.comments.clone().into(),
            };
            items.push(item("_comments", &comments));
        }
        if verbose {
            items.push(format!("_id={}", id.idx()));
        }
        let name = node
            .subclass
            .map_or(node.kind.info().name, |class| &class.name);
        format!("{name}({indent}{})", items.join(&delim))
    }
}

pub(crate) fn str_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\\' => out.push_str("\\\\"),
            c if c == quote => out.extend(['\\', c]),
            '\'' | '"' => out.push(c),
            c if is_printable(c) => out.push(c),
            c => out.push_str(&match c as u32 {
                code @ ..=0xff => format!("\\x{code:02x}"),
                code @ ..=0xffff => format!("\\u{code:04x}"),
                code => format!("\\U{code:08x}"),
            }),
        }
    }
    out.push(quote);
    out
}

fn is_printable(c: char) -> bool {
    let code = c as u32;
    let next = NON_PRINTABLE.partition_point(|(start, _)| *start <= code);
    next == 0 || NON_PRINTABLE[next - 1].1 < code
}

/// Removes the common leading indentation of the lines.
fn dedent(text: &str) -> String {
    // Blank lines count as blank only when they hold spaces and tabs
    let is_blank = |line: &&str| line.chars().all(|c| matches!(c, ' ' | '\t'));
    let lines = || text.split('\n');
    let first = lines().filter(|line| !is_blank(line)).min().unwrap_or("");
    let last = lines().filter(|line| !is_blank(line)).max().unwrap_or("");
    let margin = first
        .bytes()
        .zip(last.bytes())
        .take_while(|(a, b)| a == b && matches!(a, b' ' | b'\t'))
        .count();
    let dedented: Vec<_> = lines()
        .map(|line| if is_blank(&line) { "" } else { &line[margin..] })
        .collect();
    dedented.join("\n")
}

fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let is_break =
            |c| matches!(c, '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
        let (line, tail) = match rest.find(is_break) {
            Some(end) => rest.split_at(end),
            None => (rest, ""),
        };
        lines.push(line);
        let mut tail_chars = tail.chars();
        if tail_chars.next() == Some('\r') && tail_chars.as_str().starts_with('\n') {
            tail_chars.next();
        }
        rest = tail_chars.as_str();
    }
    lines
}
