//! Direct `&mut String` SQL emission for the hottest base generator methods.
//! Every fast path falls back to `self.sql(id)?` for pretty formatting, comments, overrides,
//! fixed kinds, or optional clauses.

use crate::ast::{DType, Kind, NodeId, Value};
use crate::errors::SqlglotError;

use super::fixes::FixDialect;
use super::{DispatchMethod, Generator, MAX_DEPTH, PushKind};

impl Generator {
    pub(crate) fn push_sql(&mut self, id: NodeId, out: &mut String) -> Result<(), SqlglotError> {
        if cfg!(debug_assertions) || self.depth & 15 == 0 {
            return ferrosql_base::helper::maybe_grow(|| self.push_sql_inner(id, out));
        }
        self.push_sql_inner(id, out)
    }

    pub(crate) fn push_key(
        &mut self,
        id: NodeId,
        key: &str,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        match self.ast.get(id, key) {
            Value::None => Ok(()),
            Value::Node(child) => self.push_sql(*child, out),
            Value::Str(text) => {
                out.push_str(text);
                Ok(())
            }
            other => {
                let value = other.clone();
                out.push_str(&self.sql_value(&value)?);
                Ok(())
            }
        }
    }

    fn push_sql_inner(&mut self, id: NodeId, out: &mut String) -> Result<(), SqlglotError> {
        if self.options.pretty
            || self.user.is_some()
            || self.depth >= MAX_DEPTH
            || self.ast.over_limit()
        {
            out.push_str(&self.sql(id)?);
            return Ok(());
        }
        if self.options.comments && !self.ast[id].comments.is_empty() {
            out.push_str(&self.sql(id)?);
            return Ok(());
        }
        let kind = self.ast[id].kind;
        if self.fixed_kinds[kind as usize] && !self.fixed_sql_noop(kind, id) {
            if kind == Kind::Avg && matches!(self.fix_dialect, FixDialect::Databricks) {
                self.depth += 1;
                let handled = self.try_push_databricks_avg(id, out);
                self.depth -= 1;
                if handled? {
                    return Ok(());
                }
            }
            out.push_str(&self.sql(id)?);
            return Ok(());
        }
        let push_kind = self.table.push_kinds[kind as usize];
        if !matches!(push_kind, PushKind::Fallback) {
            self.depth += 1;
            let handled = self.push_kind(push_kind, kind, id, out);
            self.depth -= 1;
            if handled? {
                return Ok(());
            }
        }
        out.push_str(&self.sql(id)?);
        Ok(())
    }

    fn fixed_sql_noop(&self, kind: Kind, id: NodeId) -> bool {
        match kind {
            Kind::Column | Kind::Like | Kind::ILike => self.ast[id].meta.is_empty(),
            Kind::Paren => {
                matches!(self.fix_dialect, FixDialect::Spark | FixDialect::Databricks)
                    && self.ast[id].meta.is_empty()
            }
            Kind::Table => match self.fix_dialect {
                FixDialect::Spark | FixDialect::Databricks => self.ast.child(id, "when").is_none(),
                FixDialect::DuckDb | FixDialect::Postgres => {
                    self.ast.child(id, "version").is_none()
                        && self
                            .ast
                            .child(id, "this")
                            .is_some_and(|t| self.ast.is(t, Kind::Identifier))
                }
                _ => false,
            },
            Kind::Select => {
                matches!(self.fix_dialect, FixDialect::DuckDb)
                    && (!self.ast.may_hold(Kind::Star)
                        || !self.ast.expressions(id).iter().any(|item| {
                            item.as_node().is_some_and(|p| {
                                self.ast.is(p, Kind::Column)
                                    && self
                                        .ast
                                        .child(p, "this")
                                        .is_some_and(|t| self.ast.is(t, Kind::Star))
                                    && self.ast.child(p, "db").is_some()
                            })
                        }))
            }
            Kind::Avg => {
                matches!(self.fix_dialect, FixDialect::Databricks) && self.ast[id].meta.is_empty()
            }
            Kind::Cast => match self.fix_dialect {
                FixDialect::DuckDb => {
                    self.ast[id].meta.is_empty()
                        && !self
                            .ast
                            .child(id, "this")
                            .is_some_and(|t| self.ast.is(t, Kind::JSONExtract))
                }
                FixDialect::Spark | FixDialect::Databricks => {
                    self.ast[id].meta.is_empty()
                        && !self
                            .ast
                            .child(id, "this")
                            .is_some_and(|t| self.ast.is(t, Kind::Div))
                }
                FixDialect::Postgres => self.ast[id].meta.is_empty(),
                _ => false,
            },
            _ => false,
        }
    }

    fn try_push_databricks_avg(
        &mut self,
        id: NodeId,
        out: &mut String,
    ) -> Result<bool, SqlglotError> {
        if self.ast.may_hold(Kind::IntDiv)
            || !self.marked(id, crate::ast::FROM_DUCKDB)
            || !self.table.base_function_name
            || self.ast[id].subclass.is_some()
            || self.dialect.original_name_meta_key.is_some_and(|k| {
                self.ast[id]
                    .meta
                    .get(k)
                    .as_str()
                    .is_some_and(|s| !s.is_empty())
            })
            || self.ast[id].args.entries().len() != 1
        {
            return Ok(false);
        }
        let Some(this) = self.ast.child(id, "this") else {
            return Ok(false);
        };
        if self.ast.is(this, Kind::Distinct)
            || (self.options.comments && !self.ast[this].comments.is_empty())
        {
            return Ok(false);
        }
        let loose = !self.ast.is(this, Kind::Paren)
            && self.ast.is_any(
                this,
                &[Kind::Binary, Kind::Connector, Kind::Unary, Kind::Predicate],
            );
        let name = self.normalize_func_cow("AVG");
        out.push_str(&name);
        drop(name);
        out.push('(');
        if loose {
            out.push('(');
        }
        self.push_sql(this, out)?;
        if loose {
            out.push(')');
        }
        out.push_str(" * 1.0D)");
        Ok(true)
    }

    fn push_kind(
        &mut self,
        push_kind: PushKind,
        kind: Kind,
        id: NodeId,
        out: &mut String,
    ) -> Result<bool, SqlglotError> {
        match push_kind {
            PushKind::Constant => {
                if let DispatchMethod::Constant(text) = self.table.kinds[kind as usize].1 {
                    out.push_str(text);
                    return Ok(true);
                }
            }
            PushKind::Prefixed => {
                if let DispatchMethod::Prefixed(prefix) = self.table.kinds[kind as usize].1
                    && let Some(child) = self.ast.child(id, "this")
                {
                    self.push_prefixed_sql(child, prefix, out)?;
                    return Ok(true);
                }
            }
            PushKind::Binary => {
                if let DispatchMethod::Binary(op) = self.table.kinds[kind as usize].1
                    && !op.is_empty()
                {
                    self.push_binary_sql(id, op, out)?;
                    return Ok(true);
                }
            }
            PushKind::Identifier => {
                self.push_identifier_sql(id, out);
                return Ok(true);
            }
            PushKind::Literal => {
                self.push_literal_sql(id, out);
                return Ok(true);
            }
            PushKind::Column => {
                if !self.flag(id, "join_mark")
                    && !(!self.ast[id].meta.is_empty()
                        && self.marked(id, crate::ast::UNREACHED_TABLE))
                {
                    self.push_column_sql(id, out)?;
                    return Ok(true);
                }
            }
            PushKind::Null => {
                out.push_str("NULL");
                return Ok(true);
            }
            PushKind::Boolean => {
                self.reach("boolean_sql");
                out.push_str(if self.flag(id, "this") {
                    "TRUE"
                } else {
                    "FALSE"
                });
                return Ok(true);
            }
            PushKind::Connector => {
                self.push_connector_sql(id, out)?;
                return Ok(true);
            }
            PushKind::Paren => {
                if let Some(this) = self.ast.child(id, "this") {
                    out.push('(');
                    self.push_sql(this, out)?;
                    out.push(')');
                    return Ok(true);
                }
            }
            PushKind::Neg => {
                if let Some(this) = self.ast.child(id, "this") {
                    out.push('-');
                    let start = out.len();
                    self.push_sql(this, out)?;
                    if out[start..].starts_with(['-', '~']) {
                        out.insert(start, ' ');
                    }
                    return Ok(true);
                }
            }
            PushKind::Dot => {
                if let (Some(this), Some(expr)) =
                    (self.ast.child(id, "this"), self.ast.child(id, "expression"))
                {
                    self.reach("dot_sql");
                    self.push_sql(this, out)?;
                    out.push('.');
                    self.push_sql(expr, out)?;
                    return Ok(true);
                }
            }
            PushKind::Star => {
                if self.ast.get(id, "ilike").is_none()
                    && self.ast.get(id, "except_").items().is_empty()
                    && self.ast.get(id, "replace").items().is_empty()
                    && self.ast.get(id, "rename").items().is_empty()
                {
                    self.reach("star_sql");
                    out.push('*');
                    return Ok(true);
                }
            }
            PushKind::Alias => return self.push_alias_fast(id, out),
            PushKind::From => {
                if let Some(this) = self.ast.child(id, "this") {
                    out.push_str(" FROM ");
                    self.push_sql(this, out)?;
                    return Ok(true);
                }
            }
            PushKind::SparkFrom => {
                if !self.ast.may_hold(Kind::Pivot)
                    && let Some(this) = self.ast.child(id, "this")
                {
                    out.push_str(" FROM ");
                    self.push_sql(this, out)?;
                    return Ok(true);
                }
            }
            PushKind::Where => {
                if let Some(this) = self.ast.child(id, "this") {
                    return self.push_clause_fast("WHERE", this, out);
                }
            }
            PushKind::Having => {
                if let Some(this) = self.ast.child(id, "this") {
                    return self.push_clause_fast("HAVING", this, out);
                }
            }
            PushKind::Qualify => {
                if let Some(this) = self.ast.child(id, "this") {
                    return self.push_clause_fast("QUALIFY", this, out);
                }
            }
            PushKind::Group => return self.push_group_fast(id, out),
            PushKind::Ordered => return self.push_ordered_fast(id, out),
            PushKind::Like => {
                if self.flags.supports_like_quantifiers
                    || !self
                        .ast
                        .child(id, "expression")
                        .is_some_and(|rhs| self.ast.is_any(rhs, &[Kind::All, Kind::Any]))
                {
                    let op = match (self.ast.is(id, Kind::Like), self.flag(id, "negate")) {
                        (true, false) => "LIKE",
                        (true, true) => "NOT LIKE",
                        (false, false) => "ILIKE",
                        (false, true) => "NOT ILIKE",
                    };
                    self.push_binary_sql(id, op, out)?;
                    return Ok(true);
                }
            }
            PushKind::Is => {
                if self.flags.is_bool_allowed
                    || !self
                        .ast
                        .child(id, "expression")
                        .is_some_and(|rhs| self.ast.is(rhs, Kind::Boolean))
                {
                    self.reach("is_sql");
                    let op = if self.flag(id, "negate") {
                        "IS NOT"
                    } else {
                        "IS"
                    };
                    self.push_binary_sql(id, op, out)?;
                    return Ok(true);
                }
            }
            PushKind::Select => return self.push_select_sql(id, out),
            PushKind::DuckDbSelect => {
                if self.ast.child(id, "connect").is_none()
                    && !self
                        .ast
                        .child(id, "from_")
                        .and_then(|f| self.ast.child(f, "this"))
                        .is_some_and(|t| self.ast.is(t, Kind::TableFromRows))
                {
                    return self.push_select_sql(id, out);
                }
            }
            PushKind::Table => return self.push_table_sql(id, out),
            PushKind::HiveTable => {
                if !self
                    .ast
                    .child(id, "this")
                    .is_some_and(|this| self.ast.is(this, Kind::GenerateSeries))
                {
                    return self.push_table_sql(id, out);
                }
            }
            PushKind::TableAlias => return self.push_tablealias_sql(id, out),
            PushKind::Subquery => return self.push_subquery_sql(id, out),
            PushKind::Join => return self.push_join_sql(id, out),
            PushKind::DuckDbJoin => {
                let kind_text = self.ast.text(id, "kind");
                let side_text = self.ast.text(id, "side");
                let semi_or_anti = kind_text.eq_ignore_ascii_case("SEMI")
                    || kind_text.eq_ignore_ascii_case("ANTI");
                let special = kind_text.eq_ignore_ascii_case("MARK")
                    || kind_text.eq_ignore_ascii_case("SINGLE")
                    || (side_text.eq_ignore_ascii_case("RIGHT") && semi_or_anti);
                if !special {
                    let bare = ["using", "on", "nearest", "method"]
                        .into_iter()
                        .all(|key| !self.flag(id, key));
                    let strip = bare
                        && (kind_text.is_empty()
                            || kind_text.eq_ignore_ascii_case("INNER")
                            || kind_text.eq_ignore_ascii_case("OUTER"));
                    let is_unnest = strip
                        && self
                            .ast
                            .child(id, "this")
                            .is_some_and(|this| self.ast.is(this, Kind::Unnest));
                    if !is_unnest {
                        if strip {
                            self.ast.set(id, "side", Value::None);
                            self.ast.set(id, "kind", Value::None);
                        }
                        return self.push_join_sql(id, out);
                    }
                }
            }
            PushKind::Order => return self.push_order_sql(id, out),
            PushKind::Limit => {
                self.push_limit_sql(id, false, out)?;
                return Ok(true);
            }
            PushKind::Between => {
                self.push_between_sql(id, out)?;
                return Ok(true);
            }
            PushKind::In => return self.push_in_sql(id, out),
            PushKind::DuckDbIn => {
                if self.ast.child(id, "unnest").is_none() {
                    return self.push_in_sql(id, out);
                }
            }
            PushKind::Case => {
                self.push_case_sql(id, out)?;
                return Ok(true);
            }
            PushKind::If => {
                self.push_if_sql(id, out)?;
                return Ok(true);
            }
            PushKind::Not => {
                self.reach("not_sql");
                out.push_str("NOT ");
                self.push_key(id, "this", out)?;
                return Ok(true);
            }
            PushKind::Tuple => {
                let items = self.ast.get(id, "expressions").items();
                if items.len() <= 16 {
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
                    out.push('(');
                    for (i, &node) in nodes[..count].iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        self.push_sql(node, out)?;
                    }
                    out.push(')');
                    return Ok(true);
                }
            }
            PushKind::Cast | PushKind::SparkCast => {
                if let [(k1, v1), (k2, v2)] = self.ast[id].args.entries() {
                    let pair = match (k1.as_ref(), v1, k2.as_ref(), v2) {
                        ("this", Value::Node(this), "to", Value::Node(to))
                        | ("to", Value::Node(to), "this", Value::Node(this)) => Some((*this, *to)),
                        _ => None,
                    };
                    if let Some((this, to)) = pair
                        && (matches!(push_kind, PushKind::Cast)
                            || (!self.flag(to, "nested")
                                && !self.ast.is_type(
                                    to,
                                    &[DType::DECIMAL, DType::JSON, DType::JSONB, DType::VARIANT],
                                )))
                    {
                        self.reach("cast_sql");
                        out.push_str("CAST(");
                        self.push_sql(this, out)?;
                        out.push_str(" AS");
                        let before = out.len();
                        out.push(' ');
                        self.push_sql(to, out)?;
                        if out.len() == before + 1 {
                            out.truncate(before);
                        }
                        out.push(')');
                        return Ok(true);
                    }
                }
            }
            PushKind::DataTypeParam => {
                let (mut this, mut expr) = (None, None);
                for (k, v) in self.ast[id].args.entries() {
                    match k.as_ref() {
                        "this" => this = Some(v),
                        "expression" => expr = Some(v),
                        _ => {}
                    }
                }
                if let Some(Value::Node(this_id)) = this
                    && (!self.flags.data_type_specifiers_allowed || expr.is_none_or(Value::is_none))
                {
                    self.push_sql(*this_id, out)?;
                    return Ok(true);
                }
            }
            PushKind::Func => {
                self.push_function_fallback_sql(id, out)?;
                return Ok(true);
            }
            PushKind::Fallback => {}
        }
        Ok(false)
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

    fn push_alias_fast(&mut self, id: NodeId, out: &mut String) -> Result<bool, SqlglotError> {
        let (Some(this), Some(alias_node)) =
            (self.ast.child(id, "this"), self.ast.child(id, "alias"))
        else {
            return Ok(false);
        };
        if !self.ast.is(alias_node, Kind::Identifier)
            || (self.options.comments && !self.ast[alias_node].comments.is_empty())
            || !matches!(
                self.table.push_kinds[Kind::Identifier as usize],
                PushKind::Identifier
            )
        {
            return Ok(false);
        }
        self.push_sql(this, out)?;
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
        self.push_sql(this, out)?;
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
            for (i, &node) in nodes[..count].iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                self.push_sql(node, out)?;
            }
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
        self.push_sql(this, out)?;
        out.push_str(sort_order);
        out.push_str(change);
        Ok(true)
    }
}
