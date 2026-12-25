//! Port of the builders and class members of `sqlglot/expressions/core.py`.
//!
//! The Python operators that only call `_binop` map onto [`Ast::binop`] with a [`Kind`]:
//! `like` Like, `ilike` ILike, `eq` EQ, `neq` NEQ, `rlike` RegexpLike, `__add__` Add, and so on.

use super::{ExprError, invalid};
use crate::ast::{Args, Ast, Kind, NodeId, Value};
use crate::dialects::is_safe_identifier;
use crate::helper::is_int;

/// A Python value handed to `convert`.
#[derive(Clone, Debug)]
pub enum Convert<'a> {
    /// An `Expr`.
    Node(NodeId),
    Str(&'a str),
    Bool(bool),
    /// `None` or a float NaN.
    Null,
    /// `str(number)` of any other number.
    Number(&'a str),
    Bytes(&'a [u8]),
    /// `isoformat(sep=" ")` of a datetime, and `str(tzinfo)`.
    DateTime {
        iso: &'a str,
        zone: Option<&'a str>,
    },
    Date(&'a str),
    Time(&'a str),
    Tuple(Vec<Convert<'a>>),
    List(Vec<Convert<'a>>),
    Dict(Vec<(Convert<'a>, Convert<'a>)>),
    /// A namedtuple, or an object with `__dict__`.
    Struct(Vec<(&'a str, Convert<'a>)>),
}

/// A `str | Identifier` argument.
#[derive(Clone, Copy, Debug)]
pub enum Name<'a> {
    Str(&'a str),
    Node(NodeId),
}

impl Name<'_> {
    /// Python truthiness.
    pub(super) fn truthy(&self) -> bool {
        !matches!(self, Name::Str(""))
    }
}

/// What `to_py` returns. Numbers are Python's `str()` of them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PyScalar {
    None,
    Bool(bool),
    Int(String),
    Decimal(String),
    Str(String),
}

impl Ast {
    // py: expressions/core.py::maybe_copy
    pub fn maybe_copy(&mut self, id: NodeId, copy: bool) -> NodeId {
        if copy { self.copy(id) } else { id }
    }

    /// A list of nodes as an arg value.
    pub(super) fn list(nodes: &[NodeId]) -> Value {
        Value::from(nodes.to_vec())
    }

    /// The nodes of a list arg.
    pub(super) fn nodes(&self, id: NodeId, key: &str) -> Vec<NodeId> {
        let items = self.get(id, key).items();
        items.iter().filter_map(Value::as_node).collect()
    }

    /// `self.args[key]` where Python needs an expression.
    pub(super) fn require(&self, id: NodeId, key: &'static str) -> Result<NodeId, ExprError> {
        self.child(id, key).ok_or(ExprError::NoAttribute(key))
    }

    // py: expressions/core.py::Expression.assert_is
    pub fn assert_is(&self, id: NodeId, kind: Kind) -> Result<NodeId, ExprError> {
        if self.is(id, kind) {
            return Ok(id);
        }
        Err(invalid(format!("node is not {}.", kind.info().name)))
    }

    // py: expressions/core.py::Expression.set_kwargs
    pub fn set_kwargs(&mut self, id: NodeId, kwargs: &[(&'static str, Value)]) -> NodeId {
        for (key, value) in kwargs {
            self.set(id, *key, value.clone());
        }
        id
    }

    // py: expressions/core.py::convert
    #[recursive::recursive]
    pub fn convert(&mut self, value: &Convert, copy: bool) -> NodeId {
        match value {
            Convert::Node(id) => self.maybe_copy(*id, copy),
            Convert::Str(text) => self.literal_string(text),
            Convert::Bool(value) => self.create(Kind::Boolean, [("this", (*value).into())]),
            Convert::Null => self.create(Kind::Null, []),
            Convert::Number(text) => self.literal_number(text),
            Convert::Bytes(bytes) => {
                let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
                self.create(Kind::HexString, [("this", hex.into())])
            }
            Convert::DateTime { iso, zone } => {
                let this = self.literal_string(iso);
                let zone = zone.map(|zone| self.literal_string(zone));
                let args = [("this", this.into()), ("zone", zone.into())];
                self.create(Kind::TimeStrToTime, args)
            }
            Convert::Date(text) => {
                let this = self.literal_string(text);
                self.create(Kind::DateStrToDate, [("this", this.into())])
            }
            Convert::Time(text) => {
                let this = self.literal_string(text);
                self.create(Kind::TsOrDsToTime, [("this", this.into())])
            }
            Convert::Tuple(values) => self.convert_all(Kind::Tuple, values, copy),
            Convert::List(values) => self.convert_all(Kind::Array, values, copy),
            Convert::Dict(entries) => {
                let keys: Vec<_> = entries.iter().map(|(key, _)| key.clone()).collect();
                let keys = self.convert_all(Kind::Array, &keys, copy);
                let values: Vec<_> = entries.iter().map(|(_, value)| value.clone()).collect();
                let values = self.convert_all(Kind::Array, &values, copy);
                self.create(
                    Kind::Map,
                    [("keys", keys.into()), ("values", values.into())],
                )
            }
            Convert::Struct(fields) => {
                let fields: Vec<_> = fields
                    .iter()
                    .map(|(key, value)| {
                        let key = self.identifier(key, None);
                        let value = self.convert(value, copy);
                        let args = [("this", key.into()), ("expression", value.into())];
                        self.create(Kind::PropertyEQ, args)
                    })
                    .collect();
                self.create(Kind::Struct, [("expressions", Ast::list(&fields))])
            }
        }
    }

    #[recursive::recursive]
    fn convert_all(&mut self, kind: Kind, values: &[Convert], copy: bool) -> NodeId {
        let values: Vec<_> = values.iter().map(|v| self.convert(v, copy)).collect();
        self.create(kind, [("expressions", Ast::list(&values))])
    }

    // py: expressions/core.py::Literal.string
    pub fn literal_string(&mut self, text: &str) -> NodeId {
        let args = [("this", text.into()), ("is_string", true.into())];
        self.create(Kind::Literal, args)
    }

    /// `number` is `str(number)`. A negative one becomes `Neg` of its absolute value.
    ///
    /// ```
    /// use ferrosql_core::ast::Ast;
    ///
    /// let mut ast = Ast::new();
    /// let minus_one = ast.literal_number("-1");
    /// assert!(ast.repr(minus_one).starts_with("Neg("));
    /// ```
    // py: expressions/core.py::Literal.number
    pub fn literal_number(&mut self, number: &str) -> NodeId {
        let args = [("this", number.into()), ("is_string", false.into())];
        let literal = self.create(Kind::Literal, args);
        let absolute = match self.literal_to_py(number) {
            Some(PyScalar::Int(value)) => value.strip_prefix('-').map(str::to_owned),
            Some(PyScalar::Decimal(value)) if is_below_zero(&value) => {
                value.strip_prefix('-').map(str::to_owned)
            }
            _ => None,
        };
        match absolute {
            Some(absolute) => {
                self.set(literal, "this", absolute);
                self.create(Kind::Neg, [("this", literal.into())])
            }
            None => literal,
        }
    }

    /// `int(text)`, else `Decimal(text)`; `None` when both raise.
    fn literal_to_py(&self, text: &str) -> Option<PyScalar> {
        if is_int(text) {
            let text = text.trim().replace('_', "");
            let digits = text.trim_start_matches(['+', '-']).trim_start_matches('0');
            let sign = if text.starts_with('-') && !digits.is_empty() {
                "-"
            } else {
                ""
            };
            let digits = if digits.is_empty() { "0" } else { digits };
            return Some(PyScalar::Int(format!("{sign}{digits}")));
        }
        Decimal::parse(text).map(|decimal| PyScalar::Decimal(decimal.to_string()))
    }

    /// The value of a literal, a negated number, a boolean or `NULL`.
    ///
    /// ```
    /// use ferrosql_core::ast::Ast;
    /// use ferrosql_core::expressions::PyScalar;
    ///
    /// let mut ast = Ast::new();
    /// let number = ast.literal_number("-07");
    /// assert_eq!(ast.to_py(number), Ok(PyScalar::Int("-7".to_owned())));
    /// ```
    ///
    /// # Errors
    ///
    /// For any other node, and for a number that neither `int` nor `Decimal` reads.
    // py: expressions/core.py::Literal.to_py
    // py: expressions/core.py::Neg.to_py
    // py: expressions/core.py::Null.to_py
    // py: expressions/core.py::Boolean.to_py
    // py: expressions/core.py::Expression.to_py
    #[recursive::recursive]
    pub fn to_py(&self, id: NodeId) -> Result<PyScalar, ExprError> {
        let cannot = || invalid("cannot be converted to a Python object.");
        match self[id].kind {
            Kind::Null => Ok(PyScalar::None),
            Kind::Boolean => Ok(match self.this(id) {
                Value::Bool(value) => PyScalar::Bool(*value),
                Value::Int(value) => PyScalar::Int(value.to_string()),
                Value::BigInt(value) => PyScalar::Int(value.clone()),
                Value::Str(value) => PyScalar::Str(value.clone()),
                _ => PyScalar::None,
            }),
            Kind::Literal => {
                let text = match self.this(id) {
                    Value::Str(text) => text.clone(),
                    Value::Int(value) => return Ok(PyScalar::Int(value.to_string())),
                    Value::BigInt(value) => return Ok(PyScalar::Int(value.clone())),
                    // `int(True)` is 1
                    &Value::Bool(value) => {
                        return Ok(match self.is_number(id) {
                            true => PyScalar::Int(u8::from(value).to_string()),
                            false => PyScalar::Bool(value),
                        });
                    }
                    _ => return Err(cannot()),
                };
                if !self.is_number(id) {
                    return Ok(PyScalar::Str(text));
                }
                let number = self.literal_to_py(&text);
                number.ok_or_else(|| invalid(format!("Invalid numeric literal: '{text}'")))
            }
            Kind::Neg if self.is_number(id) => match self.to_py(self.require(id, "this")?)? {
                PyScalar::Int(value) => Ok(PyScalar::Int(match value.strip_prefix('-') {
                    Some(positive) => positive.to_owned(),
                    None if value == "0" => value,
                    None => format!("-{value}"),
                })),
                PyScalar::Decimal(value) => {
                    let decimal = Decimal::parse(&value).and_then(Decimal::negated);
                    let decimal = decimal.ok_or_else(cannot)?;
                    Ok(PyScalar::Decimal(decimal.to_string()))
                }
                _ => Err(cannot()),
            },
            _ => Err(cannot()),
        }
    }

    /// `to_identifier(name)` for a `str`.
    pub(crate) fn identifier(&mut self, name: &str, quoted: Option<bool>) -> NodeId {
        let quoted = quoted.unwrap_or_else(|| !is_safe_identifier(name));
        let args = [("this", name.into()), ("quoted", quoted.into())];
        self.create(Kind::Identifier, args)
    }

    // py: expressions/core.py::to_identifier
    pub fn to_identifier(
        &mut self,
        name: Name,
        quoted: Option<bool>,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        match name {
            Name::Str(name) => Ok(self.identifier(name, quoted)),
            Name::Node(id) if self.is(id, Kind::Identifier) => Ok(self.maybe_copy(id, copy)),
            Name::Node(id) => Err(invalid(format!(
                "Name needs to be a string or an Identifier, got: <class \
                 'sqlglot.expressions.{}.{}'>",
                self[id].kind.info().module,
                self[id].kind.info().name
            ))),
        }
    }

    /// `to_identifier(name)` for an optional argument.
    pub(super) fn optional_identifier(
        &mut self,
        name: Option<Name>,
        quoted: Option<bool>,
        copy: bool,
    ) -> Result<Option<NodeId>, ExprError> {
        name.map(|name| self.to_identifier(name, quoted, copy))
            .transpose()
    }

    // py: expressions/core.py::_wrap
    pub(super) fn wrap(&mut self, id: NodeId, kind: Kind) -> NodeId {
        if self.is(id, kind) {
            self.create(Kind::Paren, [("this", id.into())])
        } else {
            id
        }
    }

    // py: expressions/core.py::_combine
    fn combine(
        &mut self,
        expressions: &[NodeId],
        operator: Kind,
        copy: bool,
        wrap: bool,
    ) -> Result<NodeId, ExprError> {
        let conditions: Vec<_> = expressions
            .iter()
            .map(|id| self.maybe_copy(*id, copy))
            .collect();
        let Some((&first, rest)) = conditions.split_first() else {
            return Err(invalid(
                "not enough values to unpack (expected at least 1, got 0)",
            ));
        };
        let mut this = first;
        if !rest.is_empty() && wrap {
            this = self.wrap(this, Kind::Connector);
        }
        for &expression in rest {
            let expression = match wrap {
                true => self.wrap(expression, Kind::Connector),
                false => expression,
            };
            let args = [("this", this.into()), ("expression", expression.into())];
            this = self.create(operator, args);
        }
        Ok(this)
    }

    // py: expressions/core.py::and_
    // py: expressions/core.py::Expression.and_
    pub fn and_(&mut self, exprs: &[NodeId], copy: bool, wrap: bool) -> Result<NodeId, ExprError> {
        self.combine(exprs, Kind::And, copy, wrap)
    }

    // py: expressions/core.py::or_
    // py: expressions/core.py::Expression.or_
    pub fn or_(&mut self, exprs: &[NodeId], copy: bool, wrap: bool) -> Result<NodeId, ExprError> {
        self.combine(exprs, Kind::Or, copy, wrap)
    }

    // py: expressions/core.py::xor
    pub fn xor(&mut self, exprs: &[NodeId], copy: bool, wrap: bool) -> Result<NodeId, ExprError> {
        self.combine(exprs, Kind::Xor, copy, wrap)
    }

    // py: expressions/core.py::not_
    // py: expressions/core.py::Expression.not_
    pub fn not_(&mut self, expression: NodeId, copy: bool) -> NodeId {
        let this = self.maybe_copy(expression, copy);
        let this = self.wrap(this, Kind::Connector);
        self.create(Kind::Not, [("this", this.into())])
    }

    // py: expressions/core.py::paren
    pub fn paren(&mut self, expression: NodeId, copy: bool) -> NodeId {
        let this = self.maybe_copy(expression, copy);
        self.create(Kind::Paren, [("this", this.into())])
    }

    /// `table` is `Some` for a truthy `table` argument: empty for `True`, else the column names.
    // py: expressions/core.py::alias_
    // py: expressions/core.py::Expression.as_
    pub fn alias_(
        &mut self,
        expression: NodeId,
        alias: Option<Name>,
        table: Option<&[Name]>,
        quoted: Option<bool>,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let exp = self.maybe_copy(expression, copy);
        let alias = self.optional_identifier(alias, quoted, true)?;
        if let Some(columns) = table {
            let table_alias = self.create(Kind::TableAlias, [("this", alias.into())]);
            self.set(exp, "alias", table_alias);
            for column in columns {
                let column = self.to_identifier(*column, quoted, true)?;
                self.append(table_alias, "columns", column);
            }
            return Ok(exp);
        }
        let kind = self[exp].kind;
        let takes_alias = kind.info().arg_types.iter().any(|(key, _)| *key == "alias");
        if takes_alias && kind != Kind::Window {
            self.set(exp, "alias", alias);
            return Ok(exp);
        }
        let args = [("this", exp.into()), ("alias", alias.into())];
        Ok(self.create(Kind::Alias, args))
    }

    /// `column(col, table, db, catalog, fields=fields, quoted=quoted, copy=copy)`.
    // py: expressions/core.py::column
    pub fn column(
        &mut self,
        col: Name,
        [table, db, catalog]: [Option<Name>; 3],
        fields: &[Name],
        quoted: Option<bool>,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let this = match col {
            Name::Node(id) => self.maybe_copy(id, copy),
            Name::Str(name) => self.identifier(name, quoted),
        };
        let args = [
            ("this", this.into()),
            (
                "table",
                self.optional_identifier(table, quoted, copy)?.into(),
            ),
            ("db", self.optional_identifier(db, quoted, copy)?.into()),
            (
                "catalog",
                self.optional_identifier(catalog, quoted, copy)?.into(),
            ),
        ];
        let column = self.create(Kind::Column, args);
        if fields.is_empty() {
            return Ok(column);
        }
        let mut parts = vec![column];
        for field in fields {
            parts.push(self.to_identifier(*field, quoted, copy)?);
        }
        self.dot_build(&parts)
    }

    // py: expressions/core.py::Dot.build
    pub fn dot_build(&mut self, expressions: &[NodeId]) -> Result<NodeId, ExprError> {
        let [first, rest @ ..] = expressions else {
            return Err(invalid("Dot requires >= 2 expressions."));
        };
        if rest.is_empty() {
            return Err(invalid("Dot requires >= 2 expressions."));
        }
        Ok(rest.iter().fold(*first, |this, &expression| {
            let args = [("this", this.into()), ("expression", expression.into())];
            self.create(Kind::Dot, args)
        }))
    }

    // py: expressions/query.py::Table.parts
    pub(super) fn table_parts(&self, id: NodeId) -> Vec<NodeId> {
        let mut parts = Vec::new();
        for key in ["catalog", "db", "this"] {
            match self.child(id, key) {
                Some(part) if self.is(part, Kind::Dot) => parts.extend(self.flatten(part, true)),
                part => parts.extend(part),
            }
        }
        parts
    }

    // py: expressions/core.py::Column.parts
    // py: expressions/core.py::Dot.parts
    pub fn parts(&self, id: NodeId) -> Result<Vec<NodeId>, ExprError> {
        if self.is(id, Kind::Column) {
            let keys = ["catalog", "db", "table", "this"];
            return Ok(keys.iter().filter_map(|key| self.child(id, key)).collect());
        }
        if self.is(id, Kind::Table) {
            return Ok(self.table_parts(id));
        }
        if self.is(id, Kind::Dot) {
            let mut flat = self.flatten(id, true);
            let this = flat.next().ok_or(ExprError::NoAttribute("args"))?;
            let mut parts: Vec<_> = flat.collect();
            parts.reverse();
            for key in ["this", "table", "db", "catalog"] {
                parts.extend(self.child(this, key));
            }
            parts.reverse();
            return Ok(parts);
        }
        Err(ExprError::NoAttribute("parts"))
    }

    // py: expressions/core.py::Column.to_dot
    pub fn to_dot(&mut self, id: NodeId, include_dots: bool) -> Result<NodeId, ExprError> {
        let mut parts = self.parts(id)?;
        let mut parent = self[id].parent;
        while let Some(dot) = parent.filter(|p| include_dots && self.is(*p, Kind::Dot)) {
            parts.push(self.require(dot, "expression")?);
            parent = self[dot].parent;
        }
        match parts[..] {
            [] => Err(invalid("list index out of range")),
            [part] => Ok(part),
            _ => {
                let copies: Vec<_> = parts.iter().map(|part| self.copy(*part)).collect();
                self.dot_build(&copies)
            }
        }
    }

    // py: expressions/core.py::Bracket.index_offset
    pub fn index_offset(&self, id: NodeId) -> Value {
        match self.get(id, "offset") {
            Value::None => match self.get(id, "source_offset") {
                value if value.truthy() => value.clone(),
                _ => Value::Int(0),
            },
            value => value.clone(),
        }
    }

    /// `_binop(kind, other, reverse)`: what the Python operators build.
    // py: expressions/core.py::Expression._binop
    pub fn binop(&mut self, id: NodeId, kind: Kind, other: &Convert, reverse: bool) -> NodeId {
        let mut left = self.copy(id);
        let mut right = self.convert(other, true);
        if reverse {
            (left, right) = (right, left);
        }
        if !kind.is_subclass(Kind::Connector) {
            left = self.wrap(left, Kind::Not);
            right = self.wrap(right, Kind::Not);
        }
        if !self.is(left, kind) || self.is(left, Kind::Predicate) {
            left = self.wrap(left, Kind::Binary);
        }
        let right = self.wrap(right, Kind::Binary);
        self.create(kind, [("this", left.into()), ("expression", right.into())])
    }

    // py: expressions/core.py::Expression.is_
    pub fn is_(&mut self, id: NodeId, other: &Convert) -> NodeId {
        if let Convert::Node(not) = *other
            && self.is(not, Kind::Not)
            && let Some(this) = self.child(not, "this")
            && self.is_any(this, &[Kind::Null, Kind::Boolean])
        {
            let predicate = self.binop(id, Kind::Is, &Convert::Node(this), false);
            self.set(predicate, "negate", true);
            return predicate;
        }
        self.binop(id, Kind::Is, other, false)
    }

    // py: expressions/core.py::Expression.div
    pub fn div(&mut self, id: NodeId, other: &Convert, typed: bool, safe: bool) -> NodeId {
        let div = self.binop(id, Kind::Div, other, false);
        self.set(div, "typed", typed);
        self.set(div, "safe", safe);
        div
    }

    // py: expressions/core.py::Expression.asc
    pub fn asc(&mut self, id: NodeId, nulls_first: bool) -> NodeId {
        let this = self.copy(id);
        let args = [("this", this.into()), ("nulls_first", nulls_first.into())];
        self.create(Kind::Ordered, args)
    }

    // py: expressions/core.py::Expression.desc
    pub fn desc(&mut self, id: NodeId, nulls_first: bool) -> NodeId {
        let this = self.copy(id);
        let args = [
            ("this", this.into()),
            ("desc", true.into()),
            ("nulls_first", nulls_first.into()),
        ];
        self.create(Kind::Ordered, args)
    }

    // py: expressions/core.py::Expression.__neg__
    pub fn neg(&mut self, id: NodeId) -> NodeId {
        let this = self.copy(id);
        let this = self.wrap(this, Kind::Binary);
        self.create(Kind::Neg, [("this", this.into())])
    }

    // py: expressions/core.py::Expression.__getitem__
    pub fn getitem(&mut self, id: NodeId, others: &[Convert]) -> NodeId {
        let this = self.copy(id);
        let others: Vec<_> = others.iter().map(|e| self.convert(e, true)).collect();
        let args = [("this", this.into()), ("expressions", Ast::list(&others))];
        self.create(Kind::Bracket, args)
    }

    // py: expressions/core.py::Expression.isin
    // py: expressions/query.py::Tuple.isin
    pub fn isin(
        &mut self,
        id: NodeId,
        expressions: &[Convert],
        query: Option<NodeId>,
        unnest: &[NodeId],
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let is_tuple = self.is(id, Kind::Tuple);
        // sqlglot bug: `Tuple.isin` imports `Unnest` for type checking only
        if is_tuple && !unnest.is_empty() {
            return Err(invalid("name 'Unnest' is not defined"));
        }
        let mut subquery = query.map(|query| self.maybe_copy(query, copy));
        if let Some(node) = subquery.filter(|node| !is_tuple && self.is(*node, Kind::Query)) {
            subquery = Some(self.subquery(node, None, false)?);
        }
        let this = self.maybe_copy(id, copy);
        let expressions: Vec<_> = expressions.iter().map(|e| self.convert(e, copy)).collect();
        let unnest = (!unnest.is_empty()).then(|| {
            let unnest: Vec<_> = unnest.iter().map(|e| self.maybe_copy(*e, copy)).collect();
            self.create(Kind::Unnest, [("expressions", Ast::list(&unnest))])
        });
        let args = [
            ("this", this.into()),
            ("expressions", Ast::list(&expressions)),
            ("query", subquery.into()),
            ("unnest", unnest.into()),
        ];
        Ok(self.create(Kind::In, args))
    }

    // py: expressions/core.py::Expression.between
    pub fn between(
        &mut self,
        id: NodeId,
        low: &Convert,
        high: &Convert,
        copy: bool,
        symmetric: Option<bool>,
    ) -> NodeId {
        let this = self.maybe_copy(id, copy);
        let low = self.convert(low, copy);
        let high = self.convert(high, copy);
        let args = [
            ("this", this.into()),
            ("low", low.into()),
            ("high", high.into()),
        ];
        let between = self.create(Kind::Between, args);
        if let Some(symmetric) = symmetric {
            self.set(between, "symmetric", symmetric);
        }
        between
    }

    // py: expressions/core.py::_apply_builder
    pub(super) fn apply_builder(
        &mut self,
        mut expression: NodeId,
        instance: NodeId,
        arg: &'static str,
        copy: bool,
        into: Option<(Kind, &'static str)>,
    ) -> NodeId {
        if let Some((into, into_arg)) = into
            && !self.is(expression, into)
        {
            expression = self.create(into, [(into_arg, expression.into())]);
        }
        let instance = self.maybe_copy(instance, copy);
        self.set(instance, arg, expression);
        instance
    }

    // py: expressions/core.py::_apply_child_list_builder
    pub(super) fn apply_child_list_builder(
        &mut self,
        expressions: &[NodeId],
        instance: NodeId,
        arg: &'static str,
        [append, copy]: [bool; 2],
        into: Kind,
        mut properties: Args,
    ) -> Result<NodeId, ExprError> {
        let instance = self.maybe_copy(instance, copy);
        let mut parsed = Vec::new();
        for &expression in expressions {
            let expression = if self.is(expression, into) {
                expression
            } else {
                self.create(into, [("expressions", Ast::list(&[expression]))])
            };
            for (key, value) in self[expression].args.entries() {
                if key == "expressions" {
                    parsed.extend_from_slice(value.items());
                } else {
                    properties.insert(key.clone(), value.clone());
                }
            }
        }
        if append && self.get(instance, arg).truthy() {
            let existing = self.require(instance, arg)?;
            parsed.splice(0..0, self.expressions(existing).to_vec());
        }
        let child = self.create(into, [("expressions", Value::List(parsed))]);
        for (key, value) in properties.entries() {
            self.set(child, key.clone(), value.clone());
        }
        self.set(instance, arg, child);
        Ok(instance)
    }

    // py: expressions/core.py::_apply_list_builder
    pub(super) fn apply_list_builder(
        &mut self,
        expressions: &[NodeId],
        instance: NodeId,
        arg: &'static str,
        append: bool,
        copy: bool,
    ) -> NodeId {
        let instance = self.maybe_copy(instance, copy);
        let mut parsed: Vec<_> = expressions.iter().map(|id| Value::Node(*id)).collect();
        if append {
            parsed.splice(0..0, self.get(instance, arg).items().to_vec());
        }
        self.set(instance, arg, Value::List(parsed));
        instance
    }

    // py: expressions/core.py::_apply_conjunction_builder
    pub(super) fn apply_conjunction_builder(
        &mut self,
        expressions: &[NodeId],
        instance: NodeId,
        arg: &'static str,
        into: Option<Kind>,
        append: bool,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        if expressions.is_empty() {
            return Ok(instance);
        }
        let instance = self.maybe_copy(instance, copy);
        let mut filtered = expressions.to_vec();
        if append && !self.get(instance, arg).is_none() {
            let existing = self.require(instance, arg)?;
            let existing = match into {
                Some(into) => self.inner_of(existing, into),
                None => Some(existing),
            };
            if let Some(existing) = existing {
                filtered.insert(0, existing);
            }
        }
        let mut node = self.and_(&filtered, copy, true)?;
        if let Some(into) = into {
            node = self.create(into, [("this", node.into())]);
        }
        self.set(instance, arg, node);
        Ok(instance)
    }

    /// `node.this if isinstance(node, wrapper) else node`; `None` for a wrapper without `this`.
    pub(super) fn inner_of(&self, node: NodeId, wrapper: Kind) -> Option<NodeId> {
        if self.is(node, wrapper) {
            self.get(node, "this").as_node()
        } else {
            Some(node)
        }
    }
}

/// Just enough of Python's `decimal.Decimal`: parsing, `str()` and `* -1`.
enum Decimal {
    Finite {
        negative: bool,
        /// The coefficient without leading zeros, at least one digit.
        digits: String,
        exponent: i64,
    },
    Infinity {
        negative: bool,
    },
    Nan {
        negative: bool,
        signaling: bool,
        payload: String,
    },
}

/// `Decimal(text) < 0` for a `str(Decimal)`; comparing a NaN raises.
fn is_below_zero(text: &str) -> bool {
    match Decimal::parse(text) {
        Some(Decimal::Finite {
            negative, digits, ..
        }) => negative && digits != "0",
        Some(Decimal::Infinity { negative }) => negative,
        _ => false,
    }
}

impl Decimal {
    fn parse(text: &str) -> Option<Decimal> {
        let text = text.trim().replace('_', "").to_ascii_lowercase();
        let negative = text.starts_with('-');
        let body = text.strip_prefix(['+', '-']).unwrap_or(&text);
        let is_digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());

        if body == "inf" || body == "infinity" {
            return Some(Decimal::Infinity { negative });
        }
        let signaling = body.starts_with('s');
        if let Some(payload) = body.strip_prefix('s').unwrap_or(body).strip_prefix("nan") {
            let payload = payload.trim_start_matches('0').to_owned();
            return is_digits(&payload).then_some(Decimal::Nan {
                negative,
                signaling,
                payload,
            });
        }
        let (mantissa, exponent) = match body.split_once('e') {
            Some((mantissa, exponent)) => (mantissa, exponent.parse::<i64>().ok()?),
            None => (body, 0),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        if whole.len() + fraction.len() == 0 || !is_digits(whole) || !is_digits(fraction) {
            return None;
        }
        let digits = format!("{whole}{fraction}");
        let digits = digits.trim_start_matches('0');
        Some(Decimal::Finite {
            negative,
            digits: if digits.is_empty() { "0" } else { digits }.to_owned(),
            exponent: exponent.checked_sub(i64::try_from(fraction.len()).ok()?)?,
        })
    }

    /// `self * -1` in the default context (28 digits, half even). `None` for a signaling NaN.
    fn negated(self) -> Option<Decimal> {
        const PRECISION: usize = 28;
        Some(match self {
            Decimal::Finite {
                negative,
                mut digits,
                mut exponent,
            } => {
                if digits.len() > PRECISION {
                    let rest = digits.split_off(PRECISION);
                    exponent += i64::try_from(rest.len()).ok()?;
                    let half = format!("5{}", "0".repeat(rest.len() - 1));
                    let is_odd = digits.bytes().last().is_some_and(|b| b % 2 == 1);
                    if rest > half || (rest == half && is_odd) {
                        let mut bytes = digits.into_bytes();
                        let nines = bytes.iter().rev().take_while(|b| **b == b'9').count();
                        let at = bytes.len() - nines;
                        bytes[at..].fill(b'0');
                        match at.checked_sub(1) {
                            Some(last) => bytes[last] += 1,
                            None => {
                                bytes[0] = b'1';
                                exponent += 1;
                            }
                        }
                        digits = String::from_utf8(bytes).ok()?;
                    }
                }
                Decimal::Finite {
                    negative: !negative,
                    digits,
                    exponent,
                }
            }
            Decimal::Infinity { negative } => Decimal::Infinity {
                negative: !negative,
            },
            Decimal::Nan {
                signaling: true, ..
            } => return None,
            nan => nan,
        })
    }
}

impl std::fmt::Display for Decimal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sign = |negative: &bool| if *negative { "-" } else { "" };
        match self {
            Decimal::Infinity { negative } => write!(f, "{}Infinity", sign(negative)),
            Decimal::Nan {
                negative,
                signaling,
                payload,
            } => {
                let signaling = if *signaling { "s" } else { "" };
                write!(f, "{}{signaling}NaN{payload}", sign(negative))
            }
            Decimal::Finite {
                negative,
                digits,
                exponent,
            } => {
                let length = digits.len() as i64;
                let left = exponent.saturating_add(length);
                let point = if *exponent <= 0 && left > -6 { left } else { 1 };
                f.write_str(sign(negative))?;
                if point <= 0 {
                    write!(f, "0.{}{digits}", "0".repeat(point.unsigned_abs() as usize))?;
                } else if point >= length {
                    write!(f, "{digits}{}", "0".repeat((point - length) as usize))?;
                } else {
                    let (whole, fraction) = digits.split_at(point as usize);
                    write!(f, "{whole}.{fraction}")?;
                }
                if left != point {
                    write!(f, "E{:+}", left - point)?;
                }
                Ok(())
            }
        }
    }
}
