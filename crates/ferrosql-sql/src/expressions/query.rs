//! Class members and builders of query expressions.

use super::{ExprError, Name, invalid};
use crate::ast::{Args, Ast, DType, Kind, NodeId, Value};

/// The keyword arguments of [`Ast::join`].
#[derive(Clone, Copy, Debug, Default)]
pub struct JoinOptions<'a> {
    pub on: &'a [NodeId],
    pub using: &'a [NodeId],
    pub join_type: Option<NodeId>,
    pub join_alias: Option<Name<'a>>,
}

impl Ast {
    // py: expressions/query.py::Selectable.selects
    // py: expressions/query.py::DerivedTable.selects
    // py: expressions/query.py::UDTF.selects
    // py: expressions/query.py::Lateral.selects
    // py: expressions/query.py::Table.selects
    // py: expressions/query.py::SetOperation.selects
    // py: expressions/query.py::Select.selects
    // py: expressions/ddl.py::DDL.selects
    // py: expressions/array.py::Unnest.selects
    // py: expressions/functions.py::VectorSearch.selects
    /// Takes `&mut self`: a few classes build identifiers for their columns.
    pub fn selects(&mut self, mut id: NodeId) -> Result<Vec<NodeId>, ExprError> {
        ferrosql_base::helper::maybe_grow(|| {
            if self.is(id, Kind::SetOperation) {
                while self.is(id, Kind::SetOperation) {
                    id = self.unnest(self.require(id, "this")?);
                }
                if !self.is(id, Kind::Selectable) {
                    return Ok(Vec::new());
                }
            }
            if self.is(id, Kind::Select) {
                return Ok(self.nodes(id, "expressions"));
            }
            if self.is(id, Kind::Table) {
                return Ok(Vec::new());
            }
            if self.is(id, Kind::Unnest) {
                return self.unnest_selects(id);
            }
            if self.is(id, Kind::VectorSearch) {
                return self.vector_search_selects(id);
            }
            if self.is(id, Kind::Lateral) {
                let mut columns = self.udtf_selects(id)?;
                let this = self.child(id, "this");
                let offset = this
                    .filter(|this| self.is(*this, Kind::Unnest))
                    .and_then(|this| self.child(this, "offset"));
                columns.extend(offset.filter(|offset| self.is(*offset, Kind::Identifier)));
                return Ok(columns);
            }
            if self.is(id, Kind::UDTF) {
                return self.udtf_selects(id);
            }
            // What is left: a query below this node, held in `this` or (DDL) in `expression`
            let key = match () {
                _ if self.is(id, Kind::DDL) => "expression",
                _ if self.is(id, Kind::DerivedTable) => "this",
                _ => return Err(ExprError::NoAttribute("selects")),
            };
            match self
                .child(id, key)
                .filter(|child| self.is(*child, Kind::Query))
            {
                Some(query) => self.selects(query),
                None => Ok(Vec::new()),
            }
        })
    }

    pub(super) fn udtf_selects(&mut self, id: NodeId) -> Result<Vec<NodeId>, ExprError> {
        if !self.get(id, "alias").truthy() {
            return Ok(Vec::new());
        }
        let alias = self
            .child(id, "alias")
            .filter(|alias| self.is(*alias, Kind::TableAlias));
        let alias = alias.ok_or(ExprError::NoAttribute("columns"))?;
        Ok(self.nodes(alias, "columns"))
    }

    // py: expressions/query.py::_named_selects
    fn output_names(&mut self, id: NodeId) -> Result<Vec<String>, ExprError> {
        let selects = self.selects(id)?;
        Ok(selects
            .iter()
            .map(|select| self.output_name(*select).to_owned())
            .collect())
    }

    // py: expressions/query.py::Selectable.named_selects
    // py: expressions/query.py::Table.named_selects
    // py: expressions/query.py::SetOperation.named_selects
    // py: expressions/query.py::Select.named_selects
    // py: expressions/ddl.py::DDL.named_selects
    pub fn named_selects(&mut self, id: NodeId) -> Result<Vec<String>, ExprError> {
        ferrosql_base::helper::maybe_grow(|| {
            if self.is(id, Kind::Select) {
                let mut selects = Vec::new();
                for expression in self.nodes(id, "expressions") {
                    if !self.alias_or_name(expression).is_empty() {
                        selects.push(self.output_name(expression).to_owned());
                    } else if self.is(expression, Kind::Aliases) {
                        let aliases = self.nodes(expression, "expressions");
                        selects.extend(aliases.iter().map(|a| self.name(*a).to_owned()));
                    }
                }
                return Ok(selects);
            }
            if self.is(id, Kind::SetOperation) {
                return self.set_operation_named_selects(id);
            }
            if self.is(id, Kind::Table) {
                return Ok(Vec::new());
            }
            if self.is(id, Kind::DDL) {
                let query = self.child(id, "expression");
                return match query.filter(|query| self.is(*query, Kind::Query)) {
                    Some(query) => self.named_selects(query),
                    None => Ok(Vec::new()),
                };
            }
            if self.is(id, Kind::Selectable) {
                return self.output_names(id);
            }
            Err(ExprError::NoAttribute("named_selects"))
        })
    }

    fn set_operation_named_selects(&mut self, id: NodeId) -> Result<Vec<String>, ExprError> {
        let mut names = Vec::new();
        let mut stack = vec![id];
        let mut by_name = false;
        while let Some(mut expr) = stack.pop() {
            if !self.is(expr, Kind::SetOperation) {
                names.extend(self.named_selects(expr)?);
                continue;
            }
            loop {
                if !self.is(expr, Kind::SetOperation) {
                    names.extend(self.output_names(expr)?);
                    break;
                }
                if self.get(expr, "by_name").truthy() {
                    by_name = true;
                    stack.push(self.unnest(self.require(expr, "expression")?));
                    stack.push(self.unnest(self.require(expr, "this")?));
                    break;
                }
                expr = self.unnest(self.require(expr, "this")?);
            }
        }
        if by_name {
            let mut seen = std::collections::HashSet::new();
            names.retain(|name| seen.insert(name.clone()));
        }
        Ok(names)
    }

    // py: expressions/query.py::Query.ctes
    // py: expressions/ddl.py::DDL.ctes
    pub fn ctes(&self, id: NodeId) -> &[Value] {
        let with = self.child(id, "with_");
        with.map_or(&[], |with| self.expressions(with))
    }

    // py: expressions/query.py::Join.kind
    // py: expressions/query.py::SetOperation.kind
    // py: expressions/ddl.py::Create.kind
    // py: expressions/ddl.py::Drop.kind
    // py: expressions/ddl.py::Undrop.kind
    // py: expressions/ddl.py::Alter.kind
    /// The `kind` of the classes that upper-case it; `None` when there is none.
    pub fn kind_name(&self, id: NodeId) -> Option<String> {
        if self.is_any(id, &[Kind::Join, Kind::SetOperation]) {
            return Some(self.text(id, "kind").to_uppercase());
        }
        self.get(id, "kind").as_str().map(str::to_uppercase)
    }

    // py: expressions/query.py::Join.method
    pub fn join_method(&self, id: NodeId) -> String {
        self.text(id, "method").to_uppercase()
    }

    // py: expressions/query.py::Join.side
    // py: expressions/query.py::SetOperation.side
    pub fn side(&self, id: NodeId) -> String {
        self.text(id, "side").to_uppercase()
    }

    // py: expressions/query.py::Join.hint
    pub fn join_hint(&self, id: NodeId) -> String {
        self.text(id, "hint").to_uppercase()
    }

    // py: expressions/query.py::Join.is_semi_or_anti_join
    pub fn is_semi_or_anti_join(&self, id: NodeId) -> bool {
        matches!(
            self.text(id, "kind").to_uppercase().as_str(),
            "SEMI" | "ANTI"
        )
    }

    // py: expressions/query.py::With.recursive
    pub fn recursive(&self, id: NodeId) -> bool {
        self.get(id, "recursive").truthy()
    }

    // py: expressions/query.py::HexString.literal_type
    pub fn literal_type(&self, id: NodeId) -> DType {
        let flags = [
            ("is_character", DType::VARCHAR),
            ("is_integer", DType::BIGINT),
            ("is_bit", DType::BIT),
        ];
        let flag = flags.iter().find(|(key, _)| self.get(id, key).truthy());
        flag.map_or(DType::BINARY, |(_, dtype)| *dtype)
    }

    // py: expressions/query.py::Limit.is_limit_all
    pub fn is_limit_all(&self, id: NodeId) -> bool {
        self.child(id, "expression").is_some_and(|limit| {
            self.is(limit, Kind::Var) && self.name(limit).to_uppercase() == "ALL"
        })
    }

    // py: expressions/query.py::Pivot.unpivot
    pub fn unpivot(&self, id: NodeId) -> bool {
        self.get(id, "unpivot").truthy()
    }

    /// The columns which a `PIVOT` or `UNPIVOT` uses up, and those it adds.
    pub fn pivot_columns(&self, id: NodeId) -> (Vec<&str>, Vec<&str>) {
        let columns_below = |node| {
            self.find_all(node, &[Kind::Column], true)
                .map(|column| self.output_name(column))
        };
        let mut excluded = Vec::new();
        let outputs: Vec<&str> = if self.unpivot(id) {
            let mut name_columns = Vec::new();
            for field in self.nodes(id, "fields") {
                if !self.is(field, Kind::In) {
                    continue;
                }
                let this = self.child(field, "this");
                name_columns.extend(this.filter(|this| self.is(*this, Kind::Identifier)));
                for e in self.nodes(field, "expressions") {
                    excluded.extend(columns_below(e));
                }
            }
            let mut value_columns: Vec<_> = self
                .nodes(id, "expressions")
                .into_iter()
                .flat_map(|e| match self.is(e, Kind::Tuple) {
                    true => self.nodes(e, "expressions"),
                    false => vec![e],
                })
                .filter(|ident| self.is(*ident, Kind::Identifier))
                .collect();
            let ordered = if self.get(id, "value_columns_first").truthy() {
                value_columns.extend(name_columns);
                value_columns
            } else {
                name_columns.extend(value_columns);
                name_columns
            };
            ordered.iter().map(|i| self.name(*i)).collect()
        } else {
            excluded.extend(columns_below(id));
            let mut outputs: Vec<_> = self
                .nodes(id, "columns")
                .iter()
                .map(|c| self.output_name(*c))
                .collect();
            if outputs.is_empty() {
                let expressions = self.nodes(id, "expressions");
                outputs = expressions.iter().map(|c| self.alias_or_name(*c)).collect();
            }
            outputs
        };
        (excluded, outputs)
    }

    /// `output name -> pre-rename name`, in order.
    // py: expressions/query.py::Pivot.output_columns
    pub fn output_columns(&self, id: NodeId, pre_pivot_columns: &[&str]) -> Vec<(String, String)> {
        let (excluded, outputs) = self.pivot_columns(id);
        if excluded.is_empty() || outputs.is_empty() {
            return Vec::new();
        }
        let pre_rename: Vec<_> = pre_pivot_columns
            .iter()
            .filter(|c| !excluded.contains(c))
            .chain(&outputs)
            .copied()
            .collect();
        let renames = self.child(id, "alias").map(|a| self.nodes(a, "columns"));
        let mut post_rename = pre_rename.clone();
        if let Some(renames) = renames.filter(|r| !r.is_empty()) {
            let mut names: Vec<_> = renames.iter().map(|r| self.name(*r)).collect();
            names.extend(pre_rename.iter().skip(names.len()));
            post_rename = names;
        }
        let mut mapping: Vec<(String, String)> = Vec::new();
        for (post, pre) in post_rename.into_iter().zip(pre_rename) {
            match mapping.iter_mut().find(|(key, _)| key == post) {
                Some((_, value)) => *value = pre.to_owned(),
                None => mapping.push((post.to_owned(), pre.to_owned())),
            }
        }
        mapping
    }

    // py: expressions/query.py::Subquery.unwrap
    pub fn unwrap_subquery(&self, mut id: NodeId) -> NodeId {
        while let Some(parent) = self[id].parent
            && self.same_parent(id)
            && self.is_wrapper(id)
        {
            id = parent;
        }
        id
    }

    // py: expressions/query.py::Subquery.is_wrapper
    pub fn is_wrapper(&self, id: NodeId) -> bool {
        let mut args = self[id].args.iter();
        args.all(|(key, value)| key == "this" || value.is_none())
    }

    // py: expressions/query.py::Table.to_column
    pub fn table_to_column(&mut self, id: NodeId, copy: bool) -> Result<NodeId, ExprError> {
        let parts = self.parts(id)?;
        let Some(&last) = parts.last() else {
            return Err(invalid("list index out of range"));
        };
        let mut col = last;
        if self.is(last, Kind::Identifier) {
            let head = parts.len().min(4);
            let mut reversed = parts[..head].iter().rev().map(|part| Name::Node(*part));
            let first = reversed.next().ok_or(ExprError::NoAttribute("this"))?;
            let qualifiers = [reversed.next(), reversed.next(), reversed.next()];
            let fields: Vec<_> = parts[head..].iter().map(|part| Name::Node(*part)).collect();
            col = self.column(first, qualifiers, &fields, None, copy)?;
        }
        if self.get(id, "alias").truthy() {
            let alias = self.require(id, "alias")?;
            let name = self.child(alias, "this").map(Name::Node);
            col = self.alias_(col, name, None, None, copy)?;
        }
        Ok(col)
    }

    // py: expressions/query.py::Query.subquery
    pub fn subquery(
        &mut self,
        id: NodeId,
        alias: Option<Name>,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let instance = self.maybe_copy(id, copy);
        let alias = match alias {
            Some(Name::Node(alias)) => Some(alias),
            Some(name) if name.truthy() => {
                let this = self.to_identifier(name, None, true)?;
                Some(self.table_alias(this))
            }
            _ => None,
        };
        Ok(self.aliased_subquery(instance, alias))
    }

    fn table_alias(&mut self, this: NodeId) -> NodeId {
        make!(self, Kind::TableAlias, this)
    }

    fn aliased_subquery(&mut self, instance: NodeId, alias: Option<NodeId>) -> NodeId {
        make!(self, Kind::Subquery, this = instance, alias)
    }

    /// `query.subquery(name)` for a `str`, which cannot fail.
    pub(super) fn named_subquery(&mut self, query: NodeId, name: &str) -> NodeId {
        let query = self.copy(query);
        let alias = (!name.is_empty()).then(|| {
            let this = self.identifier(name, None);
            self.table_alias(this)
        });
        self.aliased_subquery(query, alias)
    }

    // py: expressions/query.py::Query.select
    // py: expressions/query.py::SetOperation.select
    // py: expressions/query.py::Subquery.select
    // py: expressions/query.py::Select.select
    pub fn query_select(
        &mut self,
        id: NodeId,
        expressions: &[NodeId],
        append: bool,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        ferrosql_base::helper::maybe_grow(|| {
            if self.is(id, Kind::Select) {
                return Ok(self.apply_list_builder(expressions, id, "expressions", append, copy));
            }
            if self.is(id, Kind::SetOperation) {
                let this = self.maybe_copy(id, copy);
                for key in ["this", "expression"] {
                    let side = self.unnest(self.require(this, key)?);
                    self.query_select(side, expressions, append, false)?;
                }
                return Ok(this);
            }
            if self.is(id, Kind::Subquery) {
                let this = self.maybe_copy(id, copy);
                let inner = self.unnest(this);
                if self.is(inner, Kind::Query) {
                    self.query_select(inner, expressions, append, false)?;
                }
                return Ok(this);
            }
            Err(ExprError::NoAttribute("select"))
        })
    }

    // py: expressions/query.py::Query.limit
    pub fn limit(&mut self, id: NodeId, expression: NodeId, copy: bool) -> NodeId {
        let into = Some((Kind::Limit, "expression"));
        self.apply_builder(expression, id, "limit", copy, into)
    }

    // py: expressions/query.py::Query.offset
    pub fn offset(&mut self, id: NodeId, expression: NodeId, copy: bool) -> NodeId {
        let into = Some((Kind::Offset, "expression"));
        self.apply_builder(expression, id, "offset", copy, into)
    }

    // py: expressions/query.py::Query.order_by
    pub fn order_by(
        &mut self,
        id: NodeId,
        expressions: &[NodeId],
        append: bool,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let flags = [append, copy];
        let properties = Args::default();
        self.apply_child_list_builder(expressions, id, "order", flags, Kind::Order, properties)
    }

    // py: expressions/query.py::Query.where
    // py: expressions/dml.py::Delete.where
    // py: expressions/dml.py::Update.where
    pub fn where_(
        &mut self,
        id: NodeId,
        expressions: &[NodeId],
        append: bool,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let mut expressions = expressions.to_vec();
        if self.is(id, Kind::Query) {
            expressions = expressions
                .into_iter()
                .filter_map(|expression| self.inner_of(expression, Kind::Where))
                .collect();
        }
        let into = Some(Kind::Where);
        self.apply_conjunction_builder(&expressions, id, "where", into, append, copy)
    }

    // py: expressions/query.py::_apply_cte_builder
    // py: expressions/query.py::Query.with_
    // py: expressions/dml.py::Insert.with_
    // py: expressions/dml.py::Update.with_
    pub fn with_(
        &mut self,
        id: NodeId,
        alias: NodeId,
        as_: NodeId,
        [recursive, materialized, scalar]: [Option<bool>; 3],
        append: bool,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let mut as_expression = self.maybe_copy(as_, copy);
        if scalar == Some(true) && !self.is(as_expression, Kind::Subquery) {
            as_expression = make!(self, Kind::Subquery, this = as_expression);
        }
        let cte = make!(
            self,
            Kind::CTE,
            this = as_expression,
            alias,
            materialized,
            scalar
        );
        let mut properties = Args::default();
        if recursive == Some(true) {
            properties.insert("recursive".into(), true);
        }
        self.apply_child_list_builder(&[cte], id, "with_", [append, copy], Kind::With, properties)
    }

    // py: expressions/query.py::Query.union
    // py: expressions/query.py::Query.intersect
    // py: expressions/query.py::Query.except_
    // py: expressions/query.py::union
    // py: expressions/query.py::intersect
    // py: expressions/query.py::except_
    // py: expressions/core.py::_apply_set_operation
    /// `kind` is `Union`, `Intersect` or `Except`. A method passes `self` as the first operand.
    pub fn set_operation(
        &mut self,
        kind: Kind,
        expressions: &[NodeId],
        distinct: bool,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        if expressions.len() < 2 {
            let name = match kind {
                Kind::Union => "union",
                Kind::Intersect => "intersect",
                _ => "except_",
            };
            return Err(invalid(format!(
                "At least two expressions are required by `{name}`."
            )));
        }
        let mut result = self.maybe_copy(expressions[0], copy);
        for &expression in &expressions[1..] {
            let expression = self.maybe_copy(expression, copy);
            result = make!(self, kind, this = result, expression, distinct);
        }
        Ok(result)
    }

    // py: expressions/query.py::Select.from_
    // py: expressions/dml.py::Update.from_
    pub fn from_(&mut self, id: NodeId, expression: NodeId, copy: bool) -> NodeId {
        let into = Some((Kind::From, "this"));
        self.apply_builder(expression, id, "from_", copy, into)
    }

    // py: expressions/query.py::Select.group_by
    // py: expressions/query.py::Select.sort_by
    // py: expressions/query.py::Select.cluster_by
    /// `kind` is `Group`, `Sort` or `Cluster`.
    pub fn group_by(
        &mut self,
        id: NodeId,
        kind: Kind,
        expressions: &[NodeId],
        append: bool,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let arg = match kind {
            Kind::Group if expressions.is_empty() => return Ok(self.maybe_copy(id, copy)),
            Kind::Group => "group",
            Kind::Sort => "sort",
            _ => "cluster",
        };
        let properties = Args::default();
        self.apply_child_list_builder(expressions, id, arg, [append, copy], kind, properties)
    }

    // py: expressions/query.py::Select.lateral
    pub fn lateral(&mut self, id: NodeId, exprs: &[NodeId], append: bool, copy: bool) -> NodeId {
        self.apply_list_builder(exprs, id, "laterals", append, copy)
    }

    // py: expressions/query.py::Select.window
    pub fn window(&mut self, id: NodeId, exprs: &[NodeId], append: bool, copy: bool) -> NodeId {
        self.apply_list_builder(exprs, id, "windows", append, copy)
    }

    // py: expressions/query.py::Select.having
    pub fn having(
        &mut self,
        id: NodeId,
        expressions: &[NodeId],
        append: bool,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let into = Some(Kind::Having);
        self.apply_conjunction_builder(expressions, id, "having", into, append, copy)
    }

    // py: expressions/query.py::Select.qualify
    pub fn qualify(
        &mut self,
        id: NodeId,
        expressions: &[NodeId],
        append: bool,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let into = Some(Kind::Qualify);
        self.apply_conjunction_builder(expressions, id, "qualify", into, append, copy)
    }

    // py: expressions/query.py::Select.join
    pub fn join(
        &mut self,
        id: NodeId,
        expression: NodeId,
        options: JoinOptions,
        append: bool,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let JoinOptions {
            on,
            using,
            join_type,
            join_alias,
        } = options;
        let mut join = if self.is(expression, Kind::Join) {
            expression
        } else {
            make!(self, Kind::Join, this = expression, kind = "CROSS")
        };
        let has_condition = !on.is_empty() || !using.is_empty() || join_type.is_some();
        if self.text(join, "kind").to_uppercase() == "CROSS" && has_condition {
            self.set(join, "kind", Value::None);
        }
        if let Some(this) = self.child(join, "this")
            && self.is(this, Kind::Select)
        {
            let subquery = self.subquery(this, None, true)?;
            self.replace(this, subquery);
        }
        if let Some(parsed) = join_type {
            for key in ["method", "side", "kind"] {
                let value = self.text(parsed, key).to_uppercase();
                if !value.is_empty() {
                    self.set(join, key, value);
                }
            }
        }
        if !on.is_empty() {
            let on = self.and_(on, copy, true)?;
            self.set(join, "on", on);
        }
        if !using.is_empty() {
            join = self.apply_list_builder(using, join, "using", append, copy);
        }
        if join_alias.is_some_and(|alias| alias.truthy()) {
            let this = self.require(join, "this")?;
            let this = self.alias_(this, join_alias, Some(&[]), None, true)?;
            self.set(join, "this", this);
        }
        Ok(self.apply_list_builder(&[join], id, "joins", append, copy))
    }

    // py: expressions/query.py::Join.on
    pub fn on(
        &mut self,
        id: NodeId,
        expressions: &[NodeId],
        append: bool,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let join = self.apply_conjunction_builder(expressions, id, "on", None, append, copy)?;
        self.uncross(join);
        Ok(join)
    }

    // py: expressions/query.py::Join.using
    pub fn using(&mut self, id: NodeId, exprs: &[NodeId], append: bool, copy: bool) -> NodeId {
        let join = self.apply_list_builder(exprs, id, "using", append, copy);
        self.uncross(join);
        join
    }

    fn uncross(&mut self, join: NodeId) {
        if self.text(join, "kind").to_uppercase() == "CROSS" {
            self.set(join, "kind", Value::None);
        }
    }

    // py: expressions/query.py::Select.distinct
    pub fn distinct(&mut self, id: NodeId, ons: &[NodeId], distinct: bool, copy: bool) -> NodeId {
        let instance = self.maybe_copy(id, copy);
        let on = (!ons.is_empty()).then(|| {
            let ons: Vec<_> = ons.iter().map(|on| self.maybe_copy(*on, copy)).collect();
            make!(self, Kind::Tuple, expressions = Ast::list(&ons))
        });
        let node = distinct.then(|| make!(self, Kind::Distinct, on));
        self.set(instance, "distinct", node);
        instance
    }

    // py: expressions/query.py::Select.ctas
    pub fn ctas(
        &mut self,
        id: NodeId,
        table: NodeId,
        properties: Option<NodeId>,
        copy: bool,
    ) -> NodeId {
        let instance = self.maybe_copy(id, copy);
        make!(
            self,
            Kind::Create,
            this = table,
            kind = "TABLE",
            expression = instance,
            properties
        )
    }

    // py: expressions/query.py::Select.lock
    pub fn lock(&mut self, id: NodeId, update: bool, copy: bool) -> NodeId {
        let instance = self.maybe_copy(id, copy);
        let lock = make!(self, Kind::Lock, update);
        self.set(instance, "locks", Ast::list(&[lock]));
        instance
    }

    // py: expressions/query.py::Select.hint
    pub fn hint(&mut self, id: NodeId, hints: &[NodeId], copy: bool) -> NodeId {
        let instance = self.maybe_copy(id, copy);
        let hints: Vec<_> = hints.iter().map(|h| self.maybe_copy(*h, copy)).collect();
        let hint = make!(self, Kind::Hint, expressions = Ast::list(&hints));
        self.set(instance, "hint", hint);
        instance
    }
}
