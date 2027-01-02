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

    #[inline(never)]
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
            PushKind::DataType
            | PushKind::DuckDbDataType
            | PushKind::HiveDataType
            | PushKind::DatabricksDataType => {
                return self.push_datatype_fast(push_kind, id, out);
            }
            PushKind::With | PushKind::NoRecursiveWith => {
                return self.push_with_fast(push_kind, id, out);
            }
            PushKind::Cte => return self.push_cte_fast(id, out),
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
        if self.ast[id]
            .parent
            .is_some_and(|parent| self.ast.is(parent, Kind::Properties))
        {
            return Ok(false);
        }
        let mut all = None;
        let mut nodes = [id; 16];
        let mut count = 0usize;
        for (key, value) in self.ast[id].args.entries() {
            match key.as_ref() {
                "expressions" => match value {
                    Value::None => {}
                    Value::List(items) if items.len() <= nodes.len() => {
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
                    }
                    _ => return Ok(false),
                },
                "all" => match value {
                    Value::Bool(b) => all = Some(*b),
                    Value::None => {}
                    _ => return Ok(false),
                },
                "totals" => {
                    if value.truthy() {
                        return Ok(false);
                    }
                }
                "grouping_sets" | "cube" | "rollup" => {
                    if !value.items().is_empty() {
                        return Ok(false);
                    }
                }
                _ if !value.is_none() => return Ok(false),
                _ => {}
            }
        }
        self.reach("group_sql");
        let op = match all {
            Some(true) => " GROUP BY ALL",
            Some(false) => " GROUP BY DISTINCT",
            None => " GROUP BY",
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

    fn push_datatype_fast(
        &mut self,
        push_kind: PushKind,
        id: NodeId,
        out: &mut String,
    ) -> Result<bool, SqlglotError> {
        let mut dtype: Option<DType> = None;
        let mut params_buf = [id; 4];
        let mut params_len = 0usize;
        for (key, value) in self.ast[id].args.entries() {
            match key.as_ref() {
                "this" => match value {
                    Value::DType(d) => dtype = Some(*d),
                    _ => return Ok(false),
                },
                "expressions" => match value {
                    Value::None => {}
                    Value::List(items) if items.len() <= params_buf.len() => {
                        for item in items {
                            let Some(node) = item.as_node() else {
                                return Ok(false);
                            };
                            if self.options.comments && !self.ast[node].comments.is_empty() {
                                return Ok(false);
                            }
                            params_buf[params_len] = node;
                            params_len += 1;
                        }
                    }
                    _ => return Ok(false),
                },
                "nested" => {
                    if value.truthy() {
                        return Ok(false);
                    }
                }
                _ if !value.is_none() => return Ok(false),
                _ => {}
            }
        }
        let Some(dtype) = dtype else {
            return Ok(false);
        };
        if matches!(
            dtype,
            DType::USERDEFINED | DType::CHARACTERSET | DType::TIME | DType::INTERVAL
        ) || self.flags.unsupported_types.contains(&dtype)
            || self
                .flags
                .type_param_settings
                .iter()
                .any(|(d, _)| *d == dtype)
            || (self.flags.tz_to_with_time_zone
                && matches!(dtype, DType::TIMETZ | DType::TIMESTAMPTZ))
        {
            return Ok(false);
        }
        match push_kind {
            PushKind::DuckDbDataType
                if matches!(
                    dtype,
                    DType::ARRAY
                        | DType::TIME
                        | DType::TIMETZ
                        | DType::TIMESTAMPTZ
                        | DType::TIMESTAMPLTZ
                ) || (params_len > 0
                    && matches!(dtype, DType::VARCHAR | DType::NVARCHAR | DType::VARBINARY)) =>
            {
                return Ok(false);
            }
            PushKind::HiveDataType | PushKind::DatabricksDataType
                if matches!(
                    dtype,
                    DType::NVARCHAR
                        | DType::VARCHAR
                        | DType::CHAR
                        | DType::NCHAR
                        | DType::TEXT
                        | DType::FLOAT
                ) || (params_len > 0
                    && crate::dialects::helpers::TEMPORAL_TYPES.contains(&dtype))
                    || (matches!(push_kind, PushKind::DatabricksDataType)
                        && params_len > 0
                        && matches!(
                            dtype,
                            DType::TIMESTAMP | DType::TIMESTAMPTZ | DType::TIMESTAMPLTZ
                        )) =>
            {
                return Ok(false);
            }
            _ => {}
        }
        self.reach("datatype_sql");
        let name = self
            .flags
            .type_mapping
            .iter()
            .find(|(from, _)| *from == dtype)
            .map_or(dtype.value(), |(_, to)| to);
        out.push_str(name);
        if params_len > 0 {
            let open_pos = out.len();
            out.push('(');
            let mut wrote_any = false;
            for &param in &params_buf[..params_len] {
                let sep_pos = out.len();
                if wrote_any {
                    out.push_str(", ");
                }
                let val_pos = out.len();
                self.push_sql(param, out)?;
                if out.len() > val_pos {
                    wrote_any = true;
                } else {
                    out.truncate(sep_pos);
                }
            }
            if wrote_any {
                out.push(')');
            } else {
                out.truncate(open_pos);
            }
        }
        Ok(true)
    }

    fn push_with_fast(
        &mut self,
        push_kind: PushKind,
        id: NodeId,
        out: &mut String,
    ) -> Result<bool, SqlglotError> {
        let mut recursive = false;
        let mut ctes = [id; 16];
        let mut ctes_len = 0usize;
        for (key, value) in self.ast[id].args.entries() {
            match key.as_ref() {
                "expressions" => match value {
                    Value::None => {}
                    Value::List(items) if items.len() <= ctes.len() => {
                        for item in items {
                            let Some(node) = item.as_node() else {
                                return Ok(false);
                            };
                            if self.options.comments && !self.ast[node].comments.is_empty() {
                                return Ok(false);
                            }
                            ctes[ctes_len] = node;
                            ctes_len += 1;
                        }
                    }
                    _ => return Ok(false),
                },
                "recursive" => recursive = value.truthy(),
                "udfs" => {
                    if !value.items().is_empty() {
                        return Ok(false);
                    }
                }
                _ if !value.is_none() => return Ok(false),
                _ => {}
            }
        }
        if matches!(push_kind, PushKind::NoRecursiveWith) && recursive {
            return Ok(false);
        }
        if ctes_len == 0 {
            return Ok(true);
        }
        out.push_str("WITH ");
        if self.flags.cte_recursive_keyword_required && recursive {
            out.push_str("RECURSIVE ");
        }
        for (i, &cte) in ctes[..ctes_len].iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            self.push_sql(cte, out)?;
        }
        Ok(true)
    }

    fn push_cte_fast(&mut self, id: NodeId, out: &mut String) -> Result<bool, SqlglotError> {
        let (mut alias, mut this) = (None, None);
        for (key, value) in self.ast[id].args.entries() {
            match key.as_ref() {
                "alias" => match value {
                    Value::Node(n) => alias = Some(*n),
                    Value::None => {}
                    _ => return Ok(false),
                },
                "this" => match value {
                    Value::Node(n) => this = Some(*n),
                    Value::None => {}
                    _ => return Ok(false),
                },
                "key_expressions" => {
                    if !value.items().is_empty() {
                        return Ok(false);
                    }
                }
                _ if !value.is_none() => return Ok(false),
                _ => {}
            }
        }
        let (Some(alias_id), Some(this_id)) = (alias, this) else {
            return Ok(false);
        };
        if self.options.comments
            && (!self.ast[alias_id].comments.is_empty() || !self.ast[this_id].comments.is_empty())
        {
            return Ok(false);
        }
        self.reach("cte_sql");
        self.push_sql(alias_id, out)?;
        out.push_str(" AS (");
        self.push_sql(this_id, out)?;
        out.push(')');
        Ok(true)
    }
}
