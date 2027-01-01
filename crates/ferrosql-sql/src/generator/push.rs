//! Direct `&mut String` SQL emission for the hottest base generator methods.
//! Every fast path falls back to `self.sql(id)?` for pretty formatting, comments, overrides,
//! fixed kinds, or optional clauses.

use crate::ast::{Kind, NodeId, Value};
use crate::errors::SqlglotError;

use super::{DispatchMethod, DispatchTransform, Generator, MAX_DEPTH, SqlFn, expr};

impl Generator {
    pub(crate) fn push_sql(&mut self, id: NodeId, out: &mut String) -> Result<(), SqlglotError> {
        if cfg!(debug_assertions) || self.depth & 15 == 0 {
            return ferrosql_base::helper::maybe_grow(|| self.push_sql_inner(id, out));
        }
        self.push_sql_inner(id, out)
    }

    fn push_sql_inner(&mut self, id: NodeId, out: &mut String) -> Result<(), SqlglotError> {
        if self.user.is_some() || self.depth >= MAX_DEPTH || self.ast.over_limit() {
            out.push_str(&self.sql(id)?);
            return Ok(());
        }
        if self.options.comments && !self.ast[id].comments.is_empty() {
            out.push_str(&self.sql(id)?);
            return Ok(());
        }
        let kind = self.ast[id].kind;
        if self.fixed_kinds[kind as usize]
            && !(kind == Kind::Column && self.ast[id].meta.is_empty())
        {
            out.push_str(&self.sql(id)?);
            return Ok(());
        }
        let (transform, method) = self.table.kinds[kind as usize];
        if !matches!(transform, DispatchTransform::None) {
            out.push_str(&self.sql(id)?);
            return Ok(());
        }
        match method {
            DispatchMethod::Constant(text) => {
                out.push_str(text);
                return Ok(());
            }
            DispatchMethod::Prefixed(prefix) if !self.options.pretty => {
                if let Some(child) = self.ast.child(id, "this") {
                    self.depth += 1;
                    let res = self.push_prefixed_sql(child, prefix, out);
                    self.depth -= 1;
                    return res;
                }
            }
            DispatchMethod::Binary(op) if !self.options.pretty && !op.is_empty() => {
                if self.push_binary_fast(id, kind, op, out)? {
                    return Ok(());
                }
            }
            DispatchMethod::Fn(fun) => {
                if std::ptr::fn_addr_eq(fun, Generator::identifier_sql as SqlFn) {
                    self.depth += 1;
                    self.push_identifier_sql(id, out);
                    self.depth -= 1;
                    return Ok(());
                }
                if std::ptr::fn_addr_eq(fun, Generator::literal_sql as SqlFn) {
                    self.depth += 1;
                    self.push_literal_sql(id, out);
                    self.depth -= 1;
                    return Ok(());
                }
                if std::ptr::fn_addr_eq(fun, Generator::column_sql as SqlFn)
                    && std::ptr::fn_addr_eq(self.hooks.expr.column_parts, expr::HOOKS.column_parts)
                    && !self.flag(id, "join_mark")
                    && !(!self.ast[id].meta.is_empty()
                        && self.marked(id, crate::ast::UNREACHED_TABLE))
                {
                    self.depth += 1;
                    let res = self.push_column_sql(id, out);
                    self.depth -= 1;
                    return res;
                }
                if std::ptr::fn_addr_eq(fun, Generator::null_sql as SqlFn) {
                    out.push_str("NULL");
                    return Ok(());
                }
                if std::ptr::fn_addr_eq(fun, Generator::boolean_sql as SqlFn) {
                    self.reach("boolean_sql");
                    out.push_str(if self.flag(id, "this") {
                        "TRUE"
                    } else {
                        "FALSE"
                    });
                    return Ok(());
                }
                if !self.options.pretty && self.push_base_fn(fun, id, kind, out)? {
                    return Ok(());
                }
            }
            _ => {}
        }
        out.push_str(&self.sql(id)?);
        Ok(())
    }

    fn push_prefixed_sql(
        &mut self,
        child: NodeId,
        prefix: &str,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        out.push_str(prefix);
        if prefix == "~" {
            let start = out.len();
            self.push_sql(child, out)?;
            if out[start..].starts_with(['~', '-']) {
                out.insert(start, ' ');
            }
            return Ok(());
        }
        self.push_sql(child, out)
    }

    fn push_binary_fast(
        &mut self,
        id: NodeId,
        kind: Kind,
        op: &str,
        out: &mut String,
    ) -> Result<bool, SqlglotError> {
        if self.flag(id, "operator") {
            return Ok(false);
        }
        let (Some(left), Some(right)) =
            (self.ast.child(id, "this"), self.ast.child(id, "expression"))
        else {
            return Ok(false);
        };
        let left_chained = self.ast[left].kind == kind && !self.loses_grouping(left);
        let right_chained = self.ast[right].kind == kind && !self.loses_grouping(right);
        if left_chained || right_chained {
            return Ok(false);
        }
        let wrap = self.loses_grouping(id);
        self.depth += 1;
        let res = (|| -> Result<(), SqlglotError> {
            if wrap {
                out.push('(');
            }
            self.push_sql(left, out)?;
            out.push(' ');
            out.push_str(op);
            out.push(' ');
            self.push_sql(right, out)?;
            if wrap {
                out.push(')');
            }
            Ok(())
        })();
        self.depth -= 1;
        res?;
        Ok(true)
    }

    fn push_base_fn(
        &mut self,
        fun: SqlFn,
        id: NodeId,
        kind: Kind,
        out: &mut String,
    ) -> Result<bool, SqlglotError> {
        if std::ptr::fn_addr_eq(fun, Generator::connector_sql as SqlFn) {
            return self.push_connector_fast(id, kind, out);
        }
        if std::ptr::fn_addr_eq(fun, Generator::paren_sql as SqlFn)
            && let Some(this) = self.ast.child(id, "this")
        {
            out.push('(');
            self.depth += 1;
            let res = self.push_sql(this, out);
            self.depth -= 1;
            res?;
            out.push(')');
            return Ok(true);
        }
        if std::ptr::fn_addr_eq(fun, Generator::neg_sql as SqlFn)
            && let Some(this) = self.ast.child(id, "this")
        {
            out.push('-');
            let start = out.len();
            self.depth += 1;
            let res = self.push_sql(this, out);
            self.depth -= 1;
            res?;
            if out[start..].starts_with(['-', '~']) {
                out.insert(start, ' ');
            }
            return Ok(true);
        }
        if std::ptr::fn_addr_eq(fun, Generator::dot_sql as SqlFn)
            && let (Some(this), Some(expr)) =
                (self.ast.child(id, "this"), self.ast.child(id, "expression"))
        {
            self.reach("dot_sql");
            self.depth += 1;
            let res = self.push_sql(this, out).and_then(|()| {
                out.push('.');
                self.push_sql(expr, out)
            });
            self.depth -= 1;
            res?;
            return Ok(true);
        }
        if std::ptr::fn_addr_eq(fun, Generator::star_sql as SqlFn)
            && self.ast.get(id, "ilike").is_none()
            && self.ast.get(id, "except_").items().is_empty()
            && self.ast.get(id, "replace").items().is_empty()
            && self.ast.get(id, "rename").items().is_empty()
        {
            self.reach("star_sql");
            out.push('*');
            return Ok(true);
        }
        if std::ptr::fn_addr_eq(fun, Generator::alias_sql as SqlFn) {
            return self.push_alias_fast(id, out);
        }
        if std::ptr::fn_addr_eq(fun, Generator::from_sql as SqlFn)
            && let Some(this) = self.ast.child(id, "this")
        {
            out.push_str(" FROM ");
            self.depth += 1;
            let res = self.push_sql(this, out);
            self.depth -= 1;
            res?;
            return Ok(true);
        }
        if std::ptr::fn_addr_eq(fun, Generator::where_sql as SqlFn)
            && let Some(this) = self.ast.child(id, "this")
        {
            return self.push_clause_fast("WHERE", this, out);
        }
        if std::ptr::fn_addr_eq(fun, Generator::having_sql as SqlFn)
            && let Some(this) = self.ast.child(id, "this")
        {
            return self.push_clause_fast("HAVING", this, out);
        }
        if std::ptr::fn_addr_eq(fun, Generator::qualify_sql as SqlFn)
            && let Some(this) = self.ast.child(id, "this")
        {
            return self.push_clause_fast("QUALIFY", this, out);
        }
        if std::ptr::fn_addr_eq(fun, Generator::group_sql as SqlFn) {
            return self.push_group_fast(id, out);
        }
        if std::ptr::fn_addr_eq(fun, Generator::ordered_sql as SqlFn) {
            return self.push_ordered_fast(id, out);
        }
        if std::ptr::fn_addr_eq(fun, Generator::like_sql as SqlFn) {
            if !self.flags.supports_like_quantifiers
                && self
                    .ast
                    .child(id, "expression")
                    .is_some_and(|rhs| self.ast.is_any(rhs, &[Kind::All, Kind::Any]))
            {
                return Ok(false);
            }
            let op = match (self.ast.is(id, Kind::Like), self.flag(id, "negate")) {
                (true, false) => "LIKE",
                (true, true) => "NOT LIKE",
                (false, false) => "ILIKE",
                (false, true) => "NOT ILIKE",
            };
            return self.push_binary_fast(id, kind, op, out);
        }
        if std::ptr::fn_addr_eq(fun, Generator::is_sql as SqlFn) {
            if !self.flags.is_bool_allowed
                && self
                    .ast
                    .child(id, "expression")
                    .is_some_and(|rhs| self.ast.is(rhs, Kind::Boolean))
            {
                return Ok(false);
            }
            self.reach("is_sql");
            let op = if self.flag(id, "negate") {
                "IS NOT"
            } else {
                "IS"
            };
            return self.push_binary_fast(id, kind, op, out);
        }
        Ok(false)
    }

    fn push_connector_fast(
        &mut self,
        id: NodeId,
        kind: Kind,
        out: &mut String,
    ) -> Result<bool, SqlglotError> {
        let op = match kind {
            Kind::And => "AND",
            Kind::Or => "OR",
            Kind::Xor => "XOR",
            _ => return Ok(false),
        };
        let (Some(left), Some(right)) =
            (self.ast.child(id, "this"), self.ast.child(id, "expression"))
        else {
            return Ok(false);
        };
        if self.ast.is(left, Kind::Connector) || self.ast.is(right, Kind::Connector) {
            return Ok(false);
        }
        self.depth += 1;
        let res = (|| -> Result<(), SqlglotError> {
            self.push_sql(left, out)?;
            out.push(' ');
            out.push_str(op);
            out.push(' ');
            self.push_sql(right, out)
        })();
        self.depth -= 1;
        res?;
        Ok(true)
    }

    fn push_alias_fast(&mut self, id: NodeId, out: &mut String) -> Result<bool, SqlglotError> {
        let (Some(this), Some(alias_node)) =
            (self.ast.child(id, "this"), self.ast.child(id, "alias"))
        else {
            return Ok(false);
        };
        if !self.ast.is(alias_node, Kind::Identifier)
            || (self.options.comments && !self.ast[alias_node].comments.is_empty())
            || !matches!(
                self.table.kinds[Kind::Identifier as usize].0,
                DispatchTransform::None
            )
        {
            return Ok(false);
        }
        let DispatchMethod::Fn(ident_fn) = self.table.kinds[Kind::Identifier as usize].1 else {
            return Ok(false);
        };
        if !std::ptr::fn_addr_eq(ident_fn, Generator::identifier_sql as SqlFn) {
            return Ok(false);
        }
        self.depth += 1;
        let res = self.push_sql(this, out);
        self.depth -= 1;
        res?;
        let start_len = out.len();
        out.reserve(4 + self.ast.name(alias_node).len());
        out.push_str(" AS ");
        self.push_identifier_sql(alias_node, out);
        if out.len() == start_len + 4 {
            out.truncate(start_len);
        }
        Ok(true)
    }

    fn push_clause_fast(
        &mut self,
        keyword: &str,
        this: NodeId,
        out: &mut String,
    ) -> Result<bool, SqlglotError> {
        out.push(' ');
        out.push_str(keyword);
        out.push(' ');
        self.depth += 1;
        let res = self.push_sql(this, out);
        self.depth -= 1;
        res?;
        Ok(true)
    }

    fn push_group_fast(&mut self, id: NodeId, out: &mut String) -> Result<bool, SqlglotError> {
        if self.flag(id, "totals")
            || !self.ast.get(id, "grouping_sets").items().is_empty()
            || !self.ast.get(id, "cube").items().is_empty()
            || !self.ast.get(id, "rollup").items().is_empty()
            || self.ast[id]
                .parent
                .is_some_and(|parent| self.ast.is(parent, Kind::Properties))
        {
            return Ok(false);
        }
        let items = self.ast.get(id, "expressions").items();
        if items.len() > 16 {
            return Ok(false);
        }
        let mut nodes = [id; 16];
        let mut count = 0;
        for item in items {
            let Some(node) = item.as_node() else {
                return Ok(false);
            };
            if self.options.comments && !self.ast[node].comments.is_empty() {
                return Ok(false);
            }
            nodes[count] = node;
            count += 1;
        }
        self.reach("group_sql");
        let op = match self.ast.get(id, "all") {
            Value::Bool(true) => " GROUP BY ALL",
            Value::Bool(false) => " GROUP BY DISTINCT",
            _ => " GROUP BY",
        };
        out.push_str(op);
        if count > 0 {
            out.push(' ');
            self.depth += 1;
            let res = (|| -> Result<(), SqlglotError> {
                for (i, &node) in nodes[..count].iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    self.push_sql(node, out)?;
                }
                Ok(())
            })();
            self.depth -= 1;
            res?;
        }
        Ok(true)
    }

    fn push_ordered_fast(&mut self, id: NodeId, out: &mut String) -> Result<bool, SqlglotError> {
        if !self.ast.get(id, "with_fill").is_none() {
            return Ok(false);
        }
        let Some(this) = self.ast.child(id, "this") else {
            return Ok(false);
        };
        let desc_value = self.ast.get(id, "desc");
        let desc = desc_value.truthy();
        let asc = !desc;
        let nulls_first = self.flag(id, "nulls_first");
        let nulls_last = !nulls_first;
        let large = self.dialect.null_ordering == "nulls_are_large";
        let small = self.dialect.null_ordering == "nulls_are_small";
        let last = self.dialect.null_ordering == "nulls_are_last";
        let sort_order = match desc_value {
            _ if desc => " DESC",
            Value::Bool(false) => " ASC",
            _ => "",
        };
        let change = if nulls_first && ((asc && large) || (desc && small) || last) {
            " NULLS FIRST"
        } else if nulls_last && ((asc && small) || (desc && large)) && !last {
            " NULLS LAST"
        } else {
            ""
        };
        if !change.is_empty() && self.flags.null_ordering_supported != Some(true) {
            return Ok(false);
        }
        self.reach("ordered_sql");
        self.depth += 1;
        let res = self.push_sql(this, out);
        self.depth -= 1;
        res?;
        out.push_str(sort_order);
        out.push_str(change);
        Ok(true)
    }
}
