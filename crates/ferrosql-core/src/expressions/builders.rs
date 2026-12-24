//! Port of `sqlglot/expressions/builders.py`, for arguments that need no parser.

use super::{Convert, ExprError, Name, invalid};
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::{Dialect, Entry, is_safe_identifier};
use crate::errors::SqlglotError;
use crate::optimizer::normalize_identifiers::normalize_identifiers;
use crate::optimizer::scope::traverse_scope;
use crate::parser::{Parser, ParserOptions};

/// A generator's `TYPE_MAPPING`, which decides whether [`Ast::cast`] would repeat a cast.
pub type TypeMapping<'a> = &'a [(DType, &'a str)];

impl Dialect {
    /// `func(name, *args, **kwargs)`: the function this dialect knows as `name`, else an
    /// [`Kind::Anonymous`] one. The arguments are nodes of `ast` and become children.
    ///
    /// ```
    /// use ferrosql_core::ast::{Ast, Kind};
    /// use ferrosql_core::dialects::Dialect;
    ///
    /// let mut ast = Ast::new();
    /// let x = ast.create(Kind::Var, [("this", "x".into())]);
    /// let abs = Dialect::get_or_raise("")?.func(&mut ast, "abs", &[x], &[])?;
    /// assert_eq!(ast.repr(abs), "Abs(\n  this=Var(this=x))");
    /// # Ok::<(), ferrosql_core::errors::SqlglotError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// For both kinds of arguments, a function that only parsing can build from keywords, or a
    /// missing required argument.
    // py: expressions/builders.py::func
    pub fn func(
        &self,
        ast: &mut Ast,
        name: &str,
        args: &[NodeId],
        kwargs: &[(&'static str, NodeId)],
    ) -> Result<NodeId, SqlglotError> {
        if !args.is_empty() && !kwargs.is_empty() {
            return Err(SqlglotError::Value(
                "Can't use both args and kwargs to instantiate a function.".to_owned(),
            ));
        }
        let upper = name.to_uppercase();
        let kwargs = kwargs.iter().map(|&(key, value)| (key, Value::Node(value)));
        let mut parser = Parser::new(self.clone(), ParserOptions::default())?;
        let entry = parser.class.entry(|flags| flags.functions, upper.as_str());
        let known = parser.has_function(&upper)?;
        let function = if !known {
            let this = ("this", Value::Str(name.to_owned()));
            let mut all: Vec<_> = kwargs.collect();
            if all.is_empty() {
                all.push(("expressions", args.to_vec().into()));
            }
            ast.create(Kind::Anonymous, [this].into_iter().chain(all))
        } else if !args.is_empty() {
            std::mem::swap(&mut parser.ast, ast);
            let built = parser.build_function(&upper, args.to_vec());
            std::mem::swap(&mut parser.ast, ast);
            built?.ok_or_else(|| unknown_function(name))?
        } else {
            let kind = match entry {
                Some(Entry::FromArgList(kind)) => Some(kind),
                _ => Kind::from_function_name(&upper),
            };
            ast.create(
                kind.ok_or_else(|| unknown_function(name))?,
                kwargs.collect::<Vec<_>>(),
            )
        };
        match ast.error_messages(function, Some(args.len())).first() {
            Some(message) => Err(SqlglotError::Value(message.clone())),
            None => Ok(function),
        }
    }
}

fn unknown_function(name: &str) -> SqlglotError {
    SqlglotError::Value(format!(
        "Unable to convert '{name}' into a Func. Either manually construct the Func \
         expression of interest or parse the function call."
    ))
}

impl Ast {
    // py: expressions/builders.py::select
    pub fn select(&mut self, expressions: &[NodeId], copy: bool) -> Result<NodeId, ExprError> {
        let select = self.create(Kind::Select, []);
        self.query_select(select, expressions, true, copy)
    }

    // py: expressions/builders.py::from_
    pub fn select_from(&mut self, expression: NodeId, copy: bool) -> NodeId {
        let select = self.create(Kind::Select, []);
        self.from_(select, expression, copy)
    }

    // py: expressions/builders.py::update
    pub fn update(
        &mut self,
        table: NodeId,
        properties: &[(NodeId, Convert)],
        where_: Option<NodeId>,
        from_: Option<NodeId>,
        with_: &[(Name, NodeId)],
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let table = self.maybe_copy(table, copy);
        let update = self.create(Kind::Update, [("this", table.into())]);
        if !properties.is_empty() {
            let expressions: Vec<_> = properties
                .iter()
                .map(|(key, value)| {
                    let this = self.maybe_copy(*key, copy);
                    let value = self.convert(value, false);
                    let args = [("this", this.into()), ("expression", value.into())];
                    self.create(Kind::EQ, args)
                })
                .collect();
            self.set(update, "expressions", Ast::list(&expressions));
        }
        if let Some(from) = from_ {
            let from = self.maybe_copy(from, copy);
            self.set(update, "from_", from);
        }
        if let Some(mut where_) = where_ {
            if self.is(where_, Kind::Condition) {
                where_ = self.create(Kind::Where, [("this", where_.into())]);
            }
            let where_ = self.maybe_copy(where_, copy);
            self.set(update, "where", where_);
        }
        if !with_.is_empty() {
            let mut ctes = Vec::new();
            for (alias, query) in with_ {
                let query = self.maybe_copy(*query, copy);
                let cte = self.create(Kind::CTE, [("this", query.into())]);
                ctes.push(self.alias_(cte, Some(*alias), Some(&[]), None, true)?);
            }
            let with = self.create(Kind::With, [("expressions", Ast::list(&ctes))]);
            self.set(update, "with_", with);
        }
        Ok(update)
    }

    // py: expressions/builders.py::delete
    // py: expressions/dml.py::Delete.delete
    pub fn delete(
        &mut self,
        table: NodeId,
        where_: Option<NodeId>,
        returning: Option<NodeId>,
    ) -> Result<NodeId, ExprError> {
        let delete = self.create(Kind::Delete, []);
        let into = Some((Kind::Table, "this"));
        let mut delete = self.apply_builder(table, delete, "this", false, into);
        if let Some(where_) = where_ {
            delete = self.where_(delete, &[where_], true, false)?;
        }
        if let Some(returning) = returning {
            delete = self.returning(delete, returning, false);
        }
        Ok(delete)
    }

    // py: expressions/builders.py::insert
    pub fn insert(
        &mut self,
        expression: NodeId,
        into: NodeId,
        columns: &[Name],
        overwrite: Option<bool>,
        returning: Option<NodeId>,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let expression = self.maybe_copy(expression, copy);
        let mut this = self.maybe_copy(into, copy);
        if !columns.is_empty() {
            let mut names = Vec::new();
            for column in columns {
                names.push(self.to_identifier(*column, None, copy)?);
            }
            let args = [("this", this.into()), ("expressions", Ast::list(&names))];
            this = self.create(Kind::Schema, args);
        }
        let args = [
            ("this", this.into()),
            ("expression", expression.into()),
            ("overwrite", overwrite.into()),
        ];
        let mut insert = self.create(Kind::Insert, args);
        if let Some(returning) = returning {
            insert = self.returning(insert, returning, false);
        }
        Ok(insert)
    }

    // py: expressions/builders.py::merge
    pub fn merge(
        &mut self,
        when_exprs: &[NodeId],
        into: NodeId,
        using: NodeId,
        on: NodeId,
        returning: Option<NodeId>,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let mut expressions = Vec::new();
        for when in when_exprs {
            let expression = self.maybe_copy(*when, copy);
            if self.is(expression, Kind::When) {
                expressions.push(expression);
            } else {
                expressions.extend(self.nodes(expression, "expressions"));
            }
        }
        let this = self.maybe_copy(into, copy);
        let using = self.maybe_copy(using, copy);
        let on = self.maybe_copy(on, copy);
        let whens = self.create(Kind::Whens, [("expressions", Ast::list(&expressions))]);
        let args = [
            ("this", this.into()),
            ("using", using.into()),
            ("on", on.into()),
            ("whens", whens.into()),
        ];
        let mut merge = self.create(Kind::Merge, args);
        if let Some(returning) = returning {
            merge = self.returning(merge, returning, false);
        }
        if let Some(clause) = self.child(merge, "using")
            && self.is(clause, Kind::Alias)
        {
            let this = self.require(clause, "this")?;
            if !self[clause].args.contains_key("alias") {
                return Err(invalid("'alias'"));
            }
            let alias = self.child(clause, "alias").map(Name::Node);
            let aliased = self.alias_(this, alias, Some(&[]), None, true)?;
            self.replace(clause, aliased);
        }
        Ok(merge)
    }

    /// Only the branch of `parse_identifier` that needs no parser.
    // py: expressions/builders.py::parse_identifier
    pub fn parse_identifier(&mut self, name: &str) -> Result<NodeId, ExprError> {
        if !is_safe_identifier(name) {
            return Err(ExprError::NeedsParser);
        }
        Ok(self.identifier(name, Some(false)))
    }

    // py: expressions/builders.py::to_table
    pub fn to_table(&mut self, table: NodeId, copy: bool) -> NodeId {
        let is_table = self.is(table, Kind::Table);
        self.maybe_copy(table, copy && is_table)
    }

    // py: expressions/builders.py::to_column
    pub fn to_column(&mut self, column: NodeId, copy: bool) -> NodeId {
        let is_column = self.is(column, Kind::Column);
        self.maybe_copy(column, copy && is_column)
    }

    // py: expressions/builders.py::subquery
    pub fn select_from_subquery(
        &mut self,
        expression: NodeId,
        alias: Option<Name>,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let query = self.assert_is(expression, Kind::Query)?;
        let subquery = self.subquery(query, alias, copy)?;
        Ok(self.select_from(subquery, true))
    }

    /// `to` is a `DataType` node or a `DType`.
    // py: expressions/builders.py::cast
    pub fn cast(
        &mut self,
        expression: NodeId,
        to: &Value,
        type_mapping: TypeMapping,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        let expr = self.maybe_copy(expression, copy);
        let data_type = self.build_data_type(to, false, copy)?;
        if self.is(expr, Kind::Cast) {
            let existing = self.require(expr, "to")?;
            let mapped = |dtype: DType| {
                let entry = type_mapping.iter().find(|(key, _)| *key == dtype);
                entry.map_or(dtype.value(), |(_, value)| value)
            };
            let types = (
                self.this(existing).as_dtype(),
                self.this(data_type).as_dtype(),
            );
            let equivalent = matches!(types, (Some(a), Some(b)) if mapped(a) == mapped(b));
            if self.data_type_is_type(existing, &[data_type.into()], false)? || equivalent {
                return Ok(expr);
            }
        }
        let args = [("this", expr.into()), ("to", data_type.into())];
        let cast = self.create(Kind::Cast, args);
        self[cast].dtype = Some(data_type);
        Ok(cast)
    }

    // py: expressions/builders.py::table_
    pub fn table_(
        &mut self,
        table: Option<Name>,
        db: Option<Name>,
        catalog: Option<Name>,
        quoted: Option<bool>,
        alias: Option<Name>,
    ) -> Result<NodeId, ExprError> {
        let [table, db, catalog, alias] =
            [table, db, catalog, alias].map(|name| name.filter(Name::truthy));
        let this = self.optional_identifier(table, quoted, true)?;
        let db = self.optional_identifier(db, quoted, true)?;
        let catalog = self.optional_identifier(catalog, quoted, true)?;
        let alias = self
            .optional_identifier(alias, None, true)?
            .map(|this| self.create(Kind::TableAlias, [("this", this.into())]));
        let args = [
            ("this", this.into()),
            ("db", db.into()),
            ("catalog", catalog.into()),
            ("alias", alias.into()),
        ];
        Ok(self.create(Kind::Table, args))
    }

    // py: expressions/builders.py::values
    pub fn values(
        &mut self,
        values: &[Convert],
        alias: Option<Name>,
        columns: &[Name],
    ) -> Result<NodeId, ExprError> {
        let alias = alias.filter(Name::truthy);
        if !columns.is_empty() && alias.is_none() {
            return Err(invalid("Alias is required when providing columns"));
        }
        let expressions: Vec<_> = values.iter().map(|v| self.convert(v, false)).collect();
        let table_alias = match self.optional_identifier(alias, None, true)? {
            Some(this) if !columns.is_empty() => {
                let mut names = Vec::new();
                for column in columns {
                    names.push(self.to_identifier(*column, None, true)?);
                }
                let args = [("this", this.into()), ("columns", Ast::list(&names))];
                Some(self.create(Kind::TableAlias, args))
            }
            this => this.map(|this| self.create(Kind::TableAlias, [("this", this.into())])),
        };
        let args = [
            ("expressions", Ast::list(&expressions)),
            ("alias", table_alias.into()),
        ];
        Ok(self.create(Kind::Values, args))
    }

    // py: expressions/builders.py::var
    pub fn var(&mut self, name: Name) -> Result<NodeId, ExprError> {
        if !name.truthy() {
            return Err(invalid("Cannot convert empty name into var."));
        }
        let name = match name {
            Name::Str(name) => name.to_owned(),
            Name::Node(id) => self.name(id).to_owned(),
        };
        Ok(self.create(Kind::Var, [("this", name.into())]))
    }

    // py: expressions/builders.py::rename_table
    pub fn rename_table(&mut self, old_name: NodeId, new_name: NodeId) -> NodeId {
        let old = self.to_table(old_name, true);
        let new = self.to_table(new_name, true);
        let rename = self.create(Kind::AlterRename, [("this", new.into())]);
        self.alter_table(old, rename)
    }

    // py: expressions/builders.py::rename_column
    pub fn rename_column(
        &mut self,
        table_name: NodeId,
        old_column_name: NodeId,
        new_column_name: NodeId,
        exists: Option<bool>,
    ) -> NodeId {
        let table = self.to_table(table_name, true);
        let old = self.to_column(old_column_name, true);
        let new = self.to_column(new_column_name, true);
        let args = [
            ("this", old.into()),
            ("to", new.into()),
            ("exists", exists.into()),
        ];
        let rename = self.create(Kind::RenameColumn, args);
        self.alter_table(table, rename)
    }

    fn alter_table(&mut self, table: NodeId, action: NodeId) -> NodeId {
        let args = [
            ("this", table.into()),
            ("kind", "TABLE".into()),
            ("actions", Ast::list(&[action])),
        ];
        self.create(Kind::Alter, args)
    }

    /// `fun` returns a node, a list, or [`Value::None`] to drop the child.
    // py: expressions/builders.py::replace_children
    pub fn replace_children(
        &mut self,
        expression: NodeId,
        mut fun: impl FnMut(&mut Ast, NodeId) -> Value,
    ) {
        let args: Vec<_> = self[expression].args.entries().to_vec();
        for (key, value) in args {
            let is_list = matches!(value, Value::List(_));
            let children = match value {
                Value::List(values) => values,
                value => vec![value],
            };
            let mut new_children = Vec::new();
            for child in children {
                match child {
                    Value::Node(child) => match fun(self, child) {
                        Value::None => {}
                        Value::List(values) => new_children.extend(values),
                        value => new_children.push(value),
                    },
                    value => new_children.push(value),
                }
            }
            if is_list {
                self.set(expression, key, Value::List(new_children));
            } else {
                let first = new_children.into_iter().next().unwrap_or_default();
                self.set(expression, key, first);
            }
        }
    }

    // py: expressions/builders.py::replace_tree
    pub fn replace_tree(
        &mut self,
        expression: NodeId,
        mut fun: impl FnMut(&mut Ast, NodeId) -> Value,
        prune: impl FnMut(NodeId) -> bool,
    ) -> Value {
        let mut stack: Vec<_> = self.walk_pruned(expression, false, prune).collect();
        let mut new_node = Value::None;
        while let Some(node) = stack.pop() {
            new_node = fun(self, node);
            if new_node != Value::Node(node) {
                self.replace(node, new_node.clone());
                stack.extend(new_node.as_node());
            }
        }
        new_node
    }

    /// In the order first seen; Python returns a set.
    // py: expressions/builders.py::column_table_names
    pub fn column_table_names(&self, expression: NodeId, exclude: &str) -> Vec<&str> {
        let mut names = Vec::new();
        for column in self.find_all(expression, &[Kind::Column], true) {
            let table = self.text(column, "table");
            if !table.is_empty() && table != exclude && !names.contains(&table) {
                names.push(table);
            }
        }
        names
    }

    /// `sql` renders one part as `part.sql(dialect, identify=True, comments=False)`.
    // py: expressions/builders.py::table_name
    pub fn table_name(
        &self,
        table: NodeId,
        identify: bool,
        mut sql: impl FnMut(&Ast, NodeId) -> String,
    ) -> Result<String, ExprError> {
        let parts = self.parts(table)?;
        let names: Vec<_> = parts
            .iter()
            .map(|&part| {
                let name = self.name(part);
                if identify || !is_safe_identifier(name) {
                    sql(self, part)
                } else {
                    name.to_owned()
                }
            })
            .collect();
        Ok(names.join("."))
    }

    // py: expressions/builders.py::_is_operand
    fn is_operand(&self, placeholder: NodeId) -> bool {
        let Some(parent) = self[placeholder].parent else {
            return false;
        };
        if self.is_any(parent, &[Kind::Bracket, Kind::In]) {
            return self[placeholder].arg_key == Some("this");
        }
        self.is_operator(parent)
    }

    /// `isinstance(node, OPERATORS)`.
    fn is_operator(&self, node: NodeId) -> bool {
        const OPERATORS: [Kind; 7] = [
            Kind::AtTimeZone,
            Kind::Between,
            Kind::Binary,
            Kind::BitwiseNot,
            Kind::In,
            Kind::Neg,
            Kind::Not,
        ];
        self.is_any(node, &OPERATORS)
    }

    // py: expressions/builders.py::_takes_query
    fn takes_query(&self, placeholder: NodeId) -> bool {
        let Some(parent) = self[placeholder].parent else {
            return true;
        };
        if self.is(parent, Kind::In) {
            return self[placeholder].arg_key == Some("expressions")
                && self.expressions(parent).len() == 1;
        }
        if self.is(parent, Kind::Func) {
            return self.iter_expressions(parent).count() == 1;
        }
        if self.is(parent, Kind::Table) {
            let above = self[parent].parent;
            return above.is_some_and(|p| self.is_any(p, &[Kind::Create, Kind::Subquery]));
        }
        self.is_any(parent, &[Kind::CTE, Kind::Paren, Kind::SetOperation])
    }

    // py: expressions/builders.py::_replace_placeholder
    fn replace_placeholder(&mut self, placeholder: NodeId, expression: NodeId) -> NodeId {
        if self.is(expression, Kind::Query)
            && !self.is(expression, Kind::Subquery)
            && !self.takes_query(placeholder)
        {
            // `subquery(copy=False)`
            return self.create(
                Kind::Subquery,
                [("this", expression.into()), ("alias", Value::None)],
            );
        }
        if self.is_operand(placeholder)
            && self.is_operator(expression)
            && !self.is(expression, Kind::Dot)
        {
            return self.create(Kind::Paren, [("this", expression.into())]);
        }
        expression
    }

    // py: expressions/builders.py::replace_placeholders
    pub fn replace_placeholders(
        &mut self,
        expression: NodeId,
        args: &[Convert],
        kwargs: &[(&str, Convert)],
    ) -> Value {
        let root = self.copy(expression);
        let mut args = args.iter();
        self.transform(root, |ast, node| {
            if !ast.is(node, Kind::Placeholder) {
                return node.into();
            }
            let value = if ast.this(node).truthy() {
                let name = ast.name(node);
                let value = kwargs.iter().find(|(key, _)| *key == name);
                value
                    .map(|(_, value)| value)
                    .filter(|value| !matches!(value, Convert::Null))
            } else {
                args.next()
            };
            match value {
                Some(value) => {
                    let value = ast.convert(value, false);
                    ast.replace_placeholder(node, value).into()
                }
                None => node.into(),
            }
        })
    }

    // py: expressions/builders.py::case
    pub fn case(&mut self, expression: Option<NodeId>, copy: bool) -> NodeId {
        let this = expression.map(|e| self.maybe_copy(e, copy));
        let args = [("this", this.into()), ("ifs", Value::List(Vec::new()))];
        self.create(Kind::Case, args)
    }

    // py: expressions/builders.py::array
    // py: expressions/builders.py::tuple_
    /// `kind` is `Array` or `Tuple`.
    pub fn array(&mut self, kind: Kind, expressions: &[NodeId], copy: bool) -> NodeId {
        let items: Vec<_> = expressions
            .iter()
            .map(|e| self.maybe_copy(*e, copy))
            .collect();
        self.create(kind, [("expressions", Ast::list(&items))])
    }

    // py: expressions/builders.py::unwrap_text_casts
    pub fn unwrap_text_casts(&self, expression: NodeId) -> NodeId {
        const TEXT_TYPES: [DType; 8] = [
            DType::CHAR,
            DType::NCHAR,
            DType::NVARCHAR,
            DType::TEXT,
            DType::TINYTEXT,
            DType::MEDIUMTEXT,
            DType::LONGTEXT,
            DType::VARCHAR,
        ];
        let mut expression = self.unnest(expression);
        while self.is(expression, Kind::Cast)
            && self.is_type(expression, &TEXT_TYPES)
            && let Some(this) = self.child(expression, "this")
        {
            expression = self.unnest(this);
        }
        expression
    }
}

impl Ast {
    /// The names of a table, case normalized and without quotes.
    ///
    /// ```
    /// use ferrosql_core::ast::Kind;
    /// use ferrosql_core::dialects::Dialect;
    /// use ferrosql_core::parser::ParserOptions;
    ///
    /// let dialect = Dialect::get_or_raise("bigquery").unwrap();
    /// let options = ParserOptions::default();
    /// let (mut ast, roots) = dialect.parse_into(Kind::Table, "`A-B`.c", options).unwrap();
    /// let table = roots[0].unwrap();
    /// assert_eq!(ast.normalize_table_name(table, &dialect, true).unwrap(), "A-B.c");
    /// ```
    ///
    /// # Errors
    /// A node without parts.
    // py: expressions/builders.py::normalize_table_name
    pub fn normalize_table_name(
        &mut self,
        table: NodeId,
        dialect: &Dialect,
        copy: bool,
    ) -> Result<String, ExprError> {
        let table = self.maybe_copy(table, copy);
        normalize_identifiers(self, table, dialect, false);
        let parts = self.parts(table)?;
        let names: Vec<_> = parts.iter().map(|&part| self.name(part)).collect();
        Ok(names.join("."))
    }

    /// Swaps the tables named in `mapping` (normalized names) for copies of the tables given.
    ///
    /// # Errors
    /// A table without parts.
    // py: expressions/builders.py::replace_tables
    pub fn replace_tables(
        &mut self,
        expression: NodeId,
        mapping: &[(String, NodeId)],
        dialect: &Dialect,
        copy: bool,
    ) -> Result<Value, ExprError> {
        let root = self.maybe_copy(expression, copy);
        let mut failed = None;
        let found = self.transform(root, |ast, node| {
            if !ast.is(node, Kind::Table) || ast[node].meta.get("replace") == &Value::Bool(false) {
                return node.into();
            }
            let call = ast.child(node, "this");
            if call.is_some_and(|c| ast.is(c, Kind::Func) && !ast.is(c, Kind::Anonymous)) {
                return node.into();
            }
            let original = match ast.normalize_table_name(node, dialect, true) {
                Ok(original) => original,
                Err(error) => {
                    failed = Some(error);
                    return node.into();
                }
            };
            let Some(&(_, new)) = mapping.iter().rev().find(|(name, _)| *name == original) else {
                return node.into();
            };
            let table = ast.copy(new);
            let rest: Vec<_> = ast[node]
                .args
                .entries()
                .iter()
                .filter(|(key, _)| !["this", "db", "catalog"].contains(key))
                .map(|(key, value)| (*key, value.clone()))
                .collect();
            for (key, value) in rest {
                ast.set(table, key, value);
            }
            if let Some(call) = call.filter(|&call| ast.is(call, Kind::Anonymous)) {
                let name = ast.get(table, "this").clone();
                ast.set(call, "this", name);
                ast.set(table, "this", call);
            }
            ast.add_comments(table, &[original], false);
            table.into()
        });
        match failed {
            Some(error) => Err(error),
            None => Ok(found),
        }
    }

    /// Puts each query of `sources` (by normalized name) in place of the tables that name it,
    /// and so on into the queries put there.
    ///
    /// # Errors
    /// A table without parts, or a source that is no query.
    // py: expressions/builders.py::expand
    #[recursive::recursive]
    pub fn expand(
        &mut self,
        expression: NodeId,
        sources: &[(String, NodeId)],
        dialect: &Dialect,
        copy: bool,
    ) -> Result<Value, ExprError> {
        let root = self.maybe_copy(expression, copy);
        let mut failed = None;
        let found = self.transform(root, |ast, node| {
            if !ast.is(node, Kind::Table) {
                return node.into();
            }
            match ast.expand_table(node, sources, dialect) {
                Ok(found) => found,
                Err(error) => {
                    failed = Some(error);
                    node.into()
                }
            }
        });
        match failed {
            Some(error) => Err(error),
            None => Ok(found),
        }
    }

    #[recursive::recursive]
    fn expand_table(
        &mut self,
        node: NodeId,
        sources: &[(String, NodeId)],
        dialect: &Dialect,
    ) -> Result<Value, ExprError> {
        let name = self.normalize_table_name(node, dialect, true)?;
        let Some(&(_, source)) = sources.iter().rev().find(|(key, _)| *key == name) else {
            return Ok(node.into());
        };
        let alias = match self.alias(node) {
            "" => name.clone(),
            alias => alias.to_owned(),
        };
        let subquery = self.subquery(source, Some(Name::Str(&alias)), true)?;
        self[subquery].comments = vec![format!("source: {name}")];
        self.expand(subquery, sources, dialect, false)
    }
}

/// The tables a query reads, without its CTEs; equal ones once, as in Python's set.
///
/// ```
/// use ferrosql_core::expressions::find_tables;
///
/// let dialect = ferrosql_core::dialects::Dialect::get_or_raise("")?;
/// let sql = "WITH c AS (SELECT a FROM t) SELECT a FROM c";
/// let (mut ast, root) = dialect.parse_one(sql, Default::default())?;
/// assert_eq!(find_tables(&mut ast, root)?.len(), 1);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: expressions/builders.py::find_tables
pub fn find_tables(ast: &mut Ast, expression: NodeId) -> Result<Vec<NodeId>, SqlglotError> {
    let (mut scopes, order) = traverse_scope(ast, expression)?;
    let mut found: Vec<NodeId> = Vec::new();
    for scope in order {
        for table in scopes.collected(ast, scope).tables.clone() {
            let name = ast.name(table);
            if ast.is(table, Kind::Table)
                && !name.is_empty()
                && !scopes[scope].cte_sources.contains(name)
                && !found.iter().any(|&other| ast.eq(other, table))
            {
                found.push(table);
            }
        }
    }
    Ok(found)
}
