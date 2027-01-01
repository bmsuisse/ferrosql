//! The expression builders the parser and generator call.

use super::{Ast, DType, Kind, NodeId, Value};

impl Ast {
    fn leaf(&mut self, kind: Kind, this: impl Into<Value>) -> NodeId {
        self.create(kind, [("this", this.into())])
    }

    // py: expressions/core.py::Literal.string
    pub fn string(&mut self, text: &str) -> NodeId {
        make!(self, Kind::Literal, this = text, is_string = true)
    }

    // py: expressions/core.py::Literal.number
    /// Negative numbers become `Neg` over a positive literal.
    pub fn number(&mut self, text: &str) -> NodeId {
        let digits = text.strip_prefix('-');
        let is_negative = digits.is_some_and(|digits| {
            digits.parse::<f64>().is_ok() && digits.chars().any(|c| matches!(c, '1'..='9'))
        });
        let text = digits.filter(|_| is_negative).unwrap_or(text);
        let literal = make!(self, Kind::Literal, this = text, is_string = false);
        if is_negative {
            return self.leaf(Kind::Neg, literal);
        }
        literal
    }

    pub fn data_type(&mut self, dtype: DType) -> NodeId {
        self.leaf(Kind::DataType, dtype)
    }

    /// A deep copy of a node of another arena, comments, types and meta included.
    pub fn copy_from(&mut self, source: &Ast, id: NodeId) -> NodeId {
        ferrosql_base::helper::maybe_grow(|| {
            let node = &source[id];
            let copy = self.push(node.kind);
            self.node_mut(copy).subclass = node.subclass;
            self.node_mut(copy).comments = node.comments.clone();
            self.node_mut(copy).dtype = node.dtype.map(|dtype| self.copy_from(source, dtype));
            for (key, value) in node.meta.iter() {
                let value = self.value_from(source, value);
                self.node_mut(copy)
                    .meta
                    .insert(key.to_owned().into(), value);
            }
            for (key, value) in &node.args.0 {
                match value {
                    Value::Node(child) => {
                        let child = self.copy_from(source, *child);
                        self.set(copy, key.clone(), child);
                    }
                    Value::List(values) => {
                        self.node_mut(copy)
                            .args
                            .insert(key.clone(), Value::List(Vec::new()));
                        for value in values {
                            let value = self.value_from(source, value);
                            self.append(copy, key.clone(), value);
                        }
                    }
                    value => {
                        let value = self.value_from(source, value);
                        self.node_mut(copy).args.insert(key.clone(), value);
                    }
                }
            }
            copy
        })
    }

    fn value_from(&mut self, source: &Ast, value: &Value) -> Value {
        ferrosql_base::helper::maybe_grow(|| match value {
            Value::Node(id) => Value::Node(self.copy_from(source, *id)),
            Value::List(values) => Value::List(
                values
                    .iter()
                    .map(|value| self.value_from(source, value))
                    .collect(),
            ),
            Value::Tuple(values) => {
                let values = values.iter();
                let copies = values.map(|value| self.value_from(source, value));
                let copied = Value::Tuple(copies.collect());
                self.mark_tupled(&copied);
                copied
            }
            value => value.clone(),
        })
    }
}
