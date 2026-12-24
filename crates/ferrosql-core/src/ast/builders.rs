//! The expression builders the parser and generator call, from `sqlglot/expressions`.

use super::{Ast, DType, Kind, NodeId, Value};

impl Ast {
    fn leaf(&mut self, kind: Kind, this: impl Into<Value>) -> NodeId {
        self.create(kind, [("this", this.into())])
    }

    // py: expressions/core.py::var
    pub fn var(&mut self, name: &str) -> NodeId {
        self.leaf(Kind::Var, name)
    }

    /// `to_identifier(name, quoted)`; `None` quotes names that are not safe.
    // py: expressions/core.py::to_identifier
    pub fn to_identifier(&mut self, name: &str, quoted: Option<bool>) -> NodeId {
        let quoted = quoted.unwrap_or_else(|| !crate::dialects::is_safe_identifier(name));
        self.create(
            Kind::Identifier,
            [("this", name.into()), ("quoted", quoted.into())],
        )
    }

    /// `column(name)`, for a name alone.
    // py: expressions/core.py::column
    pub fn column(&mut self, name: &str) -> NodeId {
        let this = self.to_identifier(name, None);
        self.leaf(Kind::Column, this)
    }

    // py: expressions/core.py::Literal.string
    pub fn string(&mut self, text: &str) -> NodeId {
        self.create(
            Kind::Literal,
            [("this", text.into()), ("is_string", true.into())],
        )
    }

    /// `Literal.number(text)`: a negative number is the negation of a positive one.
    // py: expressions/core.py::Literal.number
    pub fn number(&mut self, text: &str) -> NodeId {
        let digits = text.strip_prefix('-');
        let is_negative = digits.is_some_and(|digits| {
            digits.parse::<f64>().is_ok() && digits.chars().any(|c| matches!(c, '1'..='9'))
        });
        let text = digits.filter(|_| is_negative).unwrap_or(text);
        let literal = self.create(
            Kind::Literal,
            [("this", text.into()), ("is_string", false.into())],
        );
        if is_negative {
            return self.leaf(Kind::Neg, literal);
        }
        literal
    }

    /// `dtype.into_expr()`.
    pub fn data_type(&mut self, dtype: DType) -> NodeId {
        self.leaf(Kind::DataType, dtype)
    }

    // py: expressions/query.py::Query.subquery
    pub fn subquery(&mut self, query: NodeId, alias: Option<NodeId>) -> NodeId {
        self.create(
            Kind::Subquery,
            [("this", query.into()), ("alias", alias.into())],
        )
    }

    /// `Column.parts` and `Table.parts`: the set parts, outermost first; a `Dot` chain in `this`
    /// is flattened for tables.
    // py: expressions/core.py::Column.parts
    // py: expressions/query.py::Table.parts
    pub fn parts(&self, id: NodeId) -> Vec<NodeId> {
        let keys: &[&str] = if self[id].kind == Kind::Table {
            &["catalog", "db", "this"]
        } else {
            &["catalog", "db", "table", "this"]
        };
        let mut parts = Vec::new();
        for part in keys.iter().filter_map(|key| self.child(id, key)) {
            if self[id].kind == Kind::Table && self.is(part, Kind::Dot) {
                parts.extend(self.flatten(part, true));
            } else {
                parts.push(part);
            }
        }
        parts
    }
}

impl Ast {
    // py: expressions/core.py::Column.to_dot
    pub fn to_dot(&mut self, column: NodeId, include_dots: bool) -> NodeId {
        let mut parts = self.parts(column);
        if include_dots {
            let mut parent = self[column].parent;
            while let Some(dot) = parent
                && self.is(dot, Kind::Dot)
            {
                parts.extend(self.child(dot, "expression"));
                parent = self[dot].parent;
            }
        }
        if parts.len() == 1 {
            return parts[0];
        }
        let parts: Vec<_> = parts.into_iter().map(|part| self.copy(part)).collect();
        let mut dot = parts[0];
        for &part in &parts[1..] {
            dot = self.create(
                Kind::Dot,
                [("this", dot.into()), ("expression", part.into())],
            );
        }
        dot
    }

    /// A deep copy of a node of another arena, comments, types and meta included.
    pub fn copy_from(&mut self, source: &Ast, id: NodeId) -> NodeId {
        let node = &source[id];
        let copy = self.push(node.kind);
        self[copy].comments = node.comments.clone();
        self[copy].dtype = node.dtype.map(|dtype| self.copy_from(source, dtype));
        for (key, value) in node.meta.iter() {
            let value = self.value_from(source, value);
            self[copy].meta.insert(key.to_owned().into(), value);
        }
        for &(key, ref value) in &node.args.0 {
            match value {
                Value::Node(child) => {
                    let child = self.copy_from(source, *child);
                    self.set(copy, key, child);
                }
                Value::List(values) => {
                    self[copy].args.insert(key, Value::List(Vec::new()));
                    for value in values {
                        let value = self.value_from(source, value);
                        self.append(copy, key, value);
                    }
                }
                value => self[copy].args.insert(key, value.clone()),
            }
        }
        copy
    }

    fn value_from(&mut self, source: &Ast, value: &Value) -> Value {
        match value {
            Value::Node(id) => Value::Node(self.copy_from(source, *id)),
            Value::List(values) => Value::List(
                values
                    .iter()
                    .map(|value| self.value_from(source, value))
                    .collect(),
            ),
            value => value.clone(),
        }
    }
}
