use crate::trie::{FastMap as HashMap, FastSet as HashSet};
use std::sync::Arc;

use super::schema::MappingSchema;
use super::scope::{Dict, ScopeId, Scopes, Source, expr_error};
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::expressions::Name;

type Res<T> = Result<T, SqlglotError>;

pub type SourceColumns = Dict<Vec<String>>;

/// What the resolvers of one tree share.
pub struct Context<'a> {
    pub ast: &'a mut Ast,
    pub schema: &'a mut MappingSchema,
    pub scopes: Scopes,
    pub dialect: Dialect,
}

impl Context<'_> {
    pub(crate) fn nodes(&self, id: NodeId, key: &str) -> Vec<NodeId> {
        let items = self.ast.get(id, key).items();
        items.iter().filter_map(Value::as_node).collect()
    }

    /// The expression of a source; a table has its `expression` arg, which is not set.
    pub(crate) fn source_expression(&self, source: Source) -> Option<NodeId> {
        match source {
            Source::Scope(scope) => Some(self.scopes[scope].expression),
            Source::Table(table) => self.ast.child(table, "expression"),
        }
    }

    pub(crate) fn selects(&mut self, query: NodeId) -> Res<Vec<NodeId>> {
        self.ast.selects(query).map_err(expr_error)
    }

    pub(crate) fn named_selects(&mut self, query: NodeId) -> Res<Vec<String>> {
        self.ast.named_selects(query).map_err(expr_error)
    }

    pub(crate) fn parts(&self, id: NodeId) -> Res<Vec<NodeId>> {
        self.ast.parts(id).map_err(expr_error)
    }

    pub(crate) fn column(&mut self, name: &str, table: Option<Name>) -> Res<NodeId> {
        let parts = [table, None, None];
        self.ast
            .column(Name::Str(name), parts, &[], None, true)
            .map_err(expr_error)
    }
}

/// Resolves the columns of one scope, loading what it needs once.
// py: optimizer/resolver.py::Resolver
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::resolver::{Context, Resolver};
/// use ferrosql_core::optimizer::schema::{Mapping, MappingSchema};
/// use ferrosql_core::optimizer::scope::build_scope;
///
/// let tables = Mapping::from_iter([("tbl", Mapping::from_iter([("col", "INT".into())]))]);
/// let dialect = Dialect::get_or_raise("")?;
/// let mut schema = MappingSchema::from_mapping(tables, dialect.clone(), true)?;
/// let (mut ast, root) = dialect.parse_one("SELECT col FROM tbl", Default::default())?;
/// let (scopes, scope) = build_scope(&mut ast, root)?.ok_or("no scope")?;
/// let mut context = Context { ast: &mut ast, schema: &mut schema, scopes, dialect };
/// let mut resolver = Resolver::new(scope);
/// assert_eq!(resolver.get_source_columns(&mut context, "tbl", false)?, ["col"]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct Resolver {
    pub scope: ScopeId,
    source_columns: Option<SourceColumns>,
    source_nodes: Option<HashMap<String, NodeId>>,
    unambiguous_columns: Option<HashMap<String, String>>,
    all_columns: Option<HashSet<String>>,
    columns_cache_all: HashMap<String, Arc<Vec<String>>>,
    columns_cache_visible: HashMap<String, Arc<Vec<String>>>,
    columns_sets: HashMap<String, Arc<HashSet<String>>>,
    column_type_cache: HashMap<(Source, String), Option<NodeId>>,
    outer_resolvers: Option<Vec<Resolver>>,
    select_aliases: Option<HashSet<String>>,
}

impl Resolver {
    // py: optimizer/resolver.py::Resolver.__init__
    pub fn new(scope: ScopeId) -> Self {
        Self {
            scope,
            source_columns: None,
            source_nodes: None,
            unambiguous_columns: None,
            all_columns: None,
            columns_cache_all: HashMap::default(),
            columns_cache_visible: HashMap::default(),
            columns_sets: HashMap::default(),
            column_type_cache: HashMap::default(),
            outer_resolvers: None,
            select_aliases: None,
        }
    }

    /// The table of a column or struct root, as an identifier that is not yet in the tree.
    // py: optimizer/resolver.py::Resolver.get_table
    pub fn get_table(
        &mut self,
        c: &mut Context<'_>,
        column: NodeId,
        source_columns: Option<&SourceColumns>,
    ) -> Res<Option<NodeId>> {
        ferrosql_base::helper::maybe_grow(|| {
            let join_context = match source_columns {
                None => self.column_join_context(c, column),
                Some(_) => None,
            };
            let semi_or_anti = join_context.is_some_and(|join| c.ast.is_semi_or_anti_join(join));

            if !semi_or_anti
                && source_columns.is_none()
                && let Some(unambiguous) = self.unambiguous_columns.as_ref()
                && let Some(found) = unambiguous.get(c.ast.name(column))
            {
                if found.is_empty() {
                    return Ok(None);
                }
                let table_name = found.as_str();
                let selected = c.scopes.ensure_selected_sources(c.ast, self.scope)?;
                let (alias, fallback) = match selected.get(table_name) {
                    Some(&(mut node, _)) => {
                        if c.ast.is(node, Kind::Query) {
                            while c.ast.alias(node) != table_name
                                && let Some(parent) = c.ast[node].parent
                            {
                                node = parent;
                            }
                        }
                        (c.ast.child(node, "alias"), false)
                    }
                    None => (None, true),
                };
                if !fallback && let Some(alias) = alias {
                    return Ok(c.ast.child(alias, "this").map(|this| c.ast.copy(this)));
                }
                let owned = table_name.to_owned();
                return Ok(Some(c.ast.identifier(&owned, None)));
            }

            let column_name = c.ast.name(column).to_owned();
            let mut table_name = match semi_or_anti {
                true => None,
                false => self.table_name_from_sources(c, &column_name, source_columns)?,
            };

            if let (None, Some(join)) = (&table_name, join_context) {
                let found = self
                    .available_source_columns(c, join, false)
                    .and_then(|available| {
                        self.table_name_from_sources(c, &column_name, Some(&available))
                    });
                table_name = match found {
                    Err(SqlglotError::Optimize(_)) => None,
                    found => found?,
                };
            }

            let expression = c.scopes[self.scope].expression;
            if table_name.is_none()
                && source_columns.is_none()
                && !self.all_columns(c)?.contains(&column_name)
                && c.ast.find_ancestor(column, &[Kind::Select]) == Some(expression)
                && !(c.dialect.tables_referenceable_as_columns
                    && c.scopes
                        .ensure_selected_sources(c.ast, self.scope)?
                        .contains(&column_name))
            {
                // Alias references are expanded elsewhere
                let own_alias = c
                    .ast
                    .find_ancestor(column, &[Kind::Alias, Kind::Select])
                    .is_some_and(|ancestor| {
                        c.ast.is(ancestor, Kind::Alias) && c.ast.alias(ancestor) == column_name
                    });
                if !self.select_aliases(c)?.contains(&column_name) || own_alias {
                    let available = match join_context {
                        Some(join) => self.available_source_columns(c, join, false)?,
                        None => self.all_source_columns(c)?.clone(),
                    };
                    table_name = self.unknown_tvf_table(c, &available)?;
                }
            }

            let Some(table_name) = table_name.filter(|name| !name.is_empty()) else {
                return Ok(None);
            };
            let selected = c.scopes.ensure_selected_sources(c.ast, self.scope)?;
            let Some(&(mut node, _)) = selected.get(&table_name) else {
                return Ok(Some(c.ast.identifier(&table_name, None)));
            };
            if c.ast.is(node, Kind::Query) {
                while c.ast.alias(node) != table_name
                    && let Some(parent) = c.ast[node].parent
                {
                    node = parent;
                }
            }
            let alias = c.ast.child(node, "alias");
            Ok(match alias {
                Some(alias) => c.ast.child(alias, "this").map(|this| c.ast.copy(this)),
                None => Some(c.ast.identifier(&table_name, None)),
            })
        })
    }

    /// The resolvers of the outer scopes a correlated subquery can reference, innermost first.
    // py: optimizer/resolver.py::Resolver.outer_resolvers
    pub fn outer_resolvers(&mut self, c: &Context<'_>) -> &mut Vec<Resolver> {
        let start = self.scope;
        self.outer_resolvers.get_or_insert_with(|| {
            let mut found = Vec::new();
            let mut scope = &c.scopes[start];
            while scope.can_be_correlated
                && let Some(parent) = scope.parent
            {
                found.push(Resolver::new(parent));
                scope = &c.scopes[parent];
            }
            found
        })
    }

    // py: optimizer/resolver.py::Resolver._get_unknown_tvf_table
    fn unknown_tvf_table(
        &mut self,
        c: &mut Context<'_>,
        source_columns: &SourceColumns,
    ) -> Res<Option<String>> {
        if !self.has_unknown_sources(c)? || c.scopes[self.scope].can_be_correlated {
            return Ok(None);
        }
        let mut names = Vec::new();
        for (name, columns) in &source_columns.0 {
            if !columns.is_empty() && !columns.iter().any(|column| column == "*") {
                continue;
            }
            match c.scopes[self.scope].sources.get(name) {
                Some(&Source::Table(table))
                    if c.ast
                        .child(table, "this")
                        .is_some_and(|this| c.ast.is(this, Kind::Func)) =>
                {
                    names.push(name);
                }
                _ => return Ok(None),
            }
        }
        Ok(match names[..] {
            [only] => Some(only.clone()),
            _ => None,
        })
    }

    /// Whether some source's columns cannot be determined.
    // py: optimizer/resolver.py::Resolver.has_unknown_sources
    pub fn has_unknown_sources(&mut self, c: &mut Context<'_>) -> Res<bool> {
        let sources = self.all_source_columns(c)?;
        Ok(sources
            .0
            .iter()
            .any(|(_, columns)| columns.is_empty() || columns.iter().any(|column| column == "*")))
    }

    // py: optimizer/resolver.py::Resolver.all_columns
    pub fn all_columns(&mut self, c: &mut Context<'_>) -> Res<&HashSet<String>> {
        let all = match self.all_columns.take() {
            Some(all) => all,
            None => {
                let sources = self.all_source_columns(c)?;
                let columns = sources.0.iter().flat_map(|(_, columns)| columns);
                columns.cloned().collect()
            }
        };
        Ok(self.all_columns.insert(all))
    }

    // py: optimizer/resolver.py::Resolver.select_aliases
    pub fn select_aliases(&mut self, c: &mut Context<'_>) -> Res<&HashSet<String>> {
        let aliases = match self.select_aliases.take() {
            Some(aliases) => aliases,
            None => {
                let expression = c.scopes[self.scope].expression;
                let mut aliases = HashSet::default();
                if c.ast.is(expression, Kind::Select) {
                    for select in c.selects(expression)? {
                        if c.ast.is(select, Kind::Alias) {
                            aliases.insert(c.ast.alias(select).to_owned());
                        }
                    }
                }
                aliases
            }
        };
        Ok(self.select_aliases.insert(aliases))
    }

    /// The columns of a set operation or of an operand of one.
    // py: optimizer/resolver.py::Resolver.get_source_columns_from_set_op
    pub fn get_source_columns_from_set_op(
        c: &mut Context<'_>,
        expression: NodeId,
    ) -> Res<Vec<String>> {
        ferrosql_base::helper::maybe_grow(|| {
            if c.ast.is(expression, Kind::Select) {
                return c.named_selects(expression);
            }
            if c.ast.is(expression, Kind::Subquery) {
                let inner = c.ast.unnest(expression);
                return Self::get_source_columns_from_set_op(c, inner);
            }
            if !c.ast.is(expression, Kind::SetOperation) {
                let sql = node_sql(c, expression)?;
                return Err(SqlglotError::Optimize(format!(
                    "Unknown set operation: {sql}"
                )));
            }
            let on = c.nodes(expression, "on");
            if !on.is_empty() {
                return Ok(on.iter().map(|&col| c.ast.name(col).to_owned()).collect());
            }
            let side = c.ast.side(expression);
            let kind = c.ast.text(expression, "kind").to_uppercase();
            if side.is_empty() && kind.is_empty() {
                return c.named_selects(expression);
            }
            let operand = |c: &Context<'_>, key: &str| {
                c.ast
                    .child(expression, key)
                    .ok_or_else(|| SqlglotError::Value("set operation without operand".to_owned()))
            };
            let this = operand(c, "this")?;
            let left = Self::get_source_columns_from_set_op(c, this)?;
            let other = operand(c, "expression")?;
            let right = Self::get_source_columns_from_set_op(c, other)?;
            let unique = |names: &mut Vec<String>| {
                let mut seen = HashSet::default();
                names.retain(|name| seen.insert(name.clone()));
            };
            let mut columns = left;
            if side == "FULL" {
                columns.extend(right);
                unique(&mut columns);
            } else if side != "LEFT" {
                if kind != "INNER" {
                    return Err(SqlglotError::Value(format!(
                        "cannot access local variable 'columns' where it is not associated with a \
                     value: {side} {kind}"
                    )));
                }
                unique(&mut columns);
                columns.retain(|name| right.contains(name));
            }
            Ok(columns)
        })
    }

    // py: optimizer/resolver.py::Resolver.get_source_columns
    pub fn get_source_columns(
        &mut self,
        c: &mut Context<'_>,
        name: &str,
        only_visible: bool,
    ) -> Res<Vec<String>> {
        Ok(Vec::clone(&*self.shared_source_columns(
            c,
            name,
            only_visible,
        )?))
    }

    /// [`Self::get_source_columns`] without copying a cached list.
    pub(crate) fn shared_source_columns(
        &mut self,
        c: &mut Context<'_>,
        name: &str,
        only_visible: bool,
    ) -> Res<Arc<Vec<String>>> {
        let cache = if only_visible {
            &self.columns_cache_visible
        } else {
            &self.columns_cache_all
        };
        if let Some(found) = cache.get(name) {
            return Ok(found.clone());
        }
        let scope = &c.scopes[self.scope];
        let Some(&(mut source)) = scope.sources.get(name) else {
            return Err(SqlglotError::Optimize(format!("Unknown table: {name}")));
        };
        // A pivoted CTE reference is a table here, but the CTE's scope knows the columns
        if let Source::Table(table) = source
            && c.ast.text(table, "db").is_empty()
            && c.ast.get(table, "pivots").truthy()
            && let Some(&cte) = scope.cte_sources.get(c.ast.name(table))
        {
            source = cte;
        }

        let mut columns = match source {
            Source::Table(table) => c.schema.column_names(c.ast, table, only_visible)?,
            Source::Scope(child) => self.scope_columns(c, child)?,
        };

        let selected = c.scopes.ensure_selected_sources(c.ast, self.scope)?;
        let mut node = selected.get(name).map(|&(node, _)| node);
        if node.is_none()
            && c.scopes
                .collected(c.ast, self.scope)
                .semi_anti_join_tables
                .contains(name)
        {
            // SEMI/ANTI sources are not selected, but their column alias lists still apply
            if self.source_nodes.is_none() {
                let references = c.scopes.references(c.ast, self.scope);
                self.source_nodes = Some(references.into_iter().collect());
            }
            node = self
                .source_nodes
                .as_ref()
                .and_then(|nodes| nodes.get(name).copied());
        }

        if let Some(node) = node {
            let aliases = c.ast.alias_column_names(node);
            if !aliases.is_empty() {
                // The aliases shadow the column names
                let length = columns.len().max(aliases.len());
                columns = (0..length)
                    .map(|i| match aliases.get(i).filter(|alias| !alias.is_empty()) {
                        Some(&alias) => alias.to_owned(),
                        None => columns.get(i).cloned().unwrap_or_default(),
                    })
                    .collect();
            }
        }

        let columns = Arc::new(columns);
        let cache = if only_visible {
            &mut self.columns_cache_visible
        } else {
            self.columns_sets.remove(name);
            &mut self.columns_cache_all
        };
        cache.insert(name.to_owned(), columns.clone());
        Ok(columns)
    }

    /// Checks membership in a cached `FastSet` for `table` (call when `cols.len() > 8`).
    pub(crate) fn source_contains_in_set(
        &mut self,
        table: &str,
        cols: &[String],
        name: &str,
    ) -> bool {
        if let Some(set) = self.columns_sets.get(table) {
            return set.contains(name) || set.contains("*");
        }
        let set: Arc<HashSet<String>> = Arc::new(cols.iter().cloned().collect());
        let found = set.contains(name) || set.contains("*");
        self.columns_sets.insert(table.to_owned(), set);
        found
    }

    fn scope_columns(&mut self, c: &mut Context<'_>, source: ScopeId) -> Res<Vec<String>> {
        let expression = c.scopes[source].expression;
        if c.ast
            .is_any(expression, &[Kind::Values, Kind::Unnest, Kind::Lateral])
        {
            let mut columns = c.named_selects(expression)?;
            let this = c.ast.child(expression, "this");
            if c.dialect.unnest_column_only && c.ast.is(expression, Kind::Unnest) {
                let typed = c.ast.type_of(expression);
                if typed.is_none_or(|data_type| c.ast.is_type(data_type, &[DType::UNKNOWN])) {
                    let first = c.nodes(expression, "expressions").first().copied();
                    let parent = c.scopes[self.scope].parent;
                    if let (Some(first), Some(parent)) = (first, parent)
                        && c.ast.is(first, Kind::Column)
                    {
                        if let Some(found) = self.unnest_column_type(c, first, parent)? {
                            let element = match c.ast.is_type(found, &[DType::ARRAY]) {
                                true => c.nodes(found, "expressions").first().copied(),
                                false => Some(found),
                            };
                            if let Some(element) = element {
                                let copy = c.ast.copy(element);
                                c.ast[expression].dtype = Some(copy);
                            }
                        }
                    } else if let Some(first) = first
                        && c.ast.is(first, Kind::Array)
                        && let Some(&element) = c.nodes(first, "expressions").first()
                        && c.ast.is(element, Kind::Struct)
                    {
                        let fields = c.nodes(element, "expressions");
                        if fields.iter().all(|&f| c.ast.is(f, Kind::PropertyEQ)) {
                            columns.extend(fields.iter().map(|&f| c.ast.name(f).to_owned()));
                        }
                    }
                }
                let typed = c.ast.type_of(expression);
                columns.extend(struct_field_names(c, typed));
            } else if c.ast.is(expression, Kind::Lateral)
                && let Some(this) = this
                && c.ast.is(this, Kind::Explode)
            {
                // An unqualified column could only be resolved by enumerating this very source
                if let Some(explode) = c.ast.child(this, "this")
                    && c.ast.is(explode, Kind::Column)
                    && !c.ast.text(explode, "table").is_empty()
                    && let Some(parent) = c.scopes[source].parent
                {
                    let found = self.unnest_column_type(c, explode, parent)?;
                    columns.extend(struct_field_names(c, found));
                }
            } else if c.ast.is(expression, Kind::Lateral)
                && let Some(this) = this
                && c.ast.is(this, Kind::Query)
            {
                columns = c.named_selects(this)?;
            }
            return Ok(columns);
        }
        if c.ast.is(expression, Kind::SetOperation) {
            return Self::get_source_columns_from_set_op(c, expression);
        }
        let selectable = c
            .ast
            .assert_is(expression, Kind::Selectable)
            .map_err(expr_error)?;
        let first = c.selects(selectable)?.first().copied();
        match first.filter(|select| c.ast.is(*select, Kind::QueryTransform)) {
            // https://spark.apache.org/docs/3.5.1/sql-ref-syntax-qry-select-transform.html
            Some(transform) => Ok(match c.ast.child(transform, "schema") {
                Some(schema) => {
                    let columns = c.nodes(schema, "expressions");
                    columns
                        .iter()
                        .map(|&col| c.ast.name(col).to_owned())
                        .collect()
                }
                None => vec!["key".to_owned(), "value".to_owned()],
            }),
            None => c.named_selects(selectable),
        }
    }

    // py: optimizer/resolver.py::Resolver._get_all_source_columns
    pub fn all_source_columns(&mut self, c: &mut Context<'_>) -> Res<&SourceColumns> {
        let all = match self.source_columns.take() {
            Some(all) => all,
            None => {
                let selected = c.scopes.ensure_selected_sources(c.ast, self.scope)?;
                let mut names: Vec<String> =
                    selected.0.iter().map(|(name, _)| name.clone()).collect();
                let laterals = &c.scopes[self.scope].lateral_sources.0;
                names.extend(laterals.iter().map(|(name, _)| name.clone()));
                let mut all = SourceColumns::default();
                for name in names {
                    let columns = self.get_source_columns(c, &name, false)?;
                    all.set(&name, columns);
                }
                all
            }
        };
        Ok(self.source_columns.insert(all))
    }

    // py: optimizer/resolver.py::Resolver._get_table_name_from_sources
    fn table_name_from_sources(
        &mut self,
        c: &mut Context<'_>,
        column_name: &str,
        source_columns: Option<&SourceColumns>,
    ) -> Res<Option<String>> {
        let Some(source_columns) = source_columns else {
            let unambiguous = match self.unambiguous_columns.take() {
                Some(unambiguous) => unambiguous,
                None => {
                    if self.source_columns.is_none() {
                        self.all_source_columns(c)?;
                    }
                    let all = self.source_columns.take().unwrap_or_default();
                    let built = self.unambiguous(c, &all);
                    self.source_columns = Some(all);
                    built
                }
            };
            let unambiguous = self.unambiguous_columns.insert(unambiguous);
            return Ok(unambiguous.get(column_name).cloned());
        };
        Ok(self.unambiguous(c, source_columns).remove(column_name))
    }

    // py: optimizer/resolver.py::Resolver._get_column_join_context
    fn column_join_context(&mut self, c: &mut Context<'_>, column: NodeId) -> Option<NodeId> {
        let expression = c.scopes[self.scope].expression;
        let truthy = |key| c.ast.get(expression, key).truthy();
        // Other sources beside joins are not disambiguated
        if !truthy("joins") || truthy("laterals") || truthy("pivots") {
            return None;
        }
        let join = c.ast.find_ancestor(column, &[Kind::Join, Kind::Select])?;
        if !c.ast.is(join, Kind::Join) {
            return None;
        }
        let name = c.ast.alias_or_name(join).to_owned();
        let selected = c
            .scopes
            .ensure_selected_sources(c.ast, self.scope)
            .is_ok_and(|selected| selected.contains(&name));
        let semi = &c.scopes.collected(c.ast, self.scope).semi_anti_join_tables;
        // e.g. in ClickHouse `b` is an array expression in `a ARRAY JOIN b`
        (selected || semi.contains(&name)).then_some(join)
    }

    // py: optimizer/resolver.py::Resolver._get_available_source_columns
    /// The columns of the sources visible where `join` is.
    pub fn available_source_columns(
        &mut self,
        c: &mut Context<'_>,
        join_ancestor: NodeId,
        join_group: bool,
    ) -> Res<SourceColumns> {
        let expression = match join_group {
            true => c.ast[join_ancestor]
                .parent
                .ok_or_else(|| SqlglotError::Value("join without a parent".to_owned()))?,
            false => c.scopes[self.scope].expression,
        };
        let from = c.ast.child(expression, "from_");
        let first = from.and_then(|from| c.ast.child(from, "this"));
        let mut sources = vec![first.unwrap_or(expression)];
        let end = c.ast[join_ancestor].index.map_or(0, |index| index + 1);
        for join in c.nodes(expression, "joins").into_iter().take(end) {
            let plain = !["on", "using", "method", "side", "kind"]
                .iter()
                .any(|key| c.ast.get(join, key).truthy());
            if join_group && plain {
                sources.clear();
            }
            // An earlier SEMI/ANTI join's table is only visible in its own ON clause
            if join == join_ancestor || !c.ast.is_semi_or_anti_join(join) {
                sources.extend(c.ast.child(join, "this"));
            }
        }
        let mut available = SourceColumns::default();
        while let Some(source) = sources.pop() {
            let name = c.ast.alias_or_name(source).to_owned();
            if !name.is_empty() {
                let columns = self.get_source_columns(c, &name, false)?;
                available.set(&name, columns);
            } else if c.ast.is(source, Kind::Subquery)
                && let Some(this) = c.ast.child(source, "this")
            {
                sources.push(this);
                let joins = c.nodes(this, "joins").into_iter();
                let joined = joins.filter(|&join| !c.ast.is_semi_or_anti_join(join));
                sources.extend(joined.filter_map(|join| c.ast.child(join, "this")));
            }
        }
        Ok(available)
    }

    /// Column name to source name, for the columns only one source has.
    // py: optimizer/resolver.py::Resolver._get_unambiguous_columns
    fn unambiguous(
        &mut self,
        c: &mut Context<'_>,
        source_columns: &SourceColumns,
    ) -> HashMap<String, String> {
        let Some(((first_table, first_columns), rest)) = source_columns.0.split_first() else {
            return HashMap::default();
        };
        let mut unambiguous: HashMap<String, String> = first_columns
            .iter()
            .map(|column| (column.clone(), first_table.clone()))
            .collect();
        if rest.is_empty() {
            return unambiguous;
        }
        // A BigQuery UNNEST alias shadows a column of the same name
        let mut unnest_aliases: HashMap<String, String> = HashMap::default();
        if c.dialect.unnest_column_only {
            for (name, source) in &c.scopes[self.scope].sources.0 {
                if let Some(expression) = c.source_expression(*source)
                    && c.ast.is(expression, Kind::Unnest)
                    && let Some(alias) = c.ast.child(expression, "alias")
                    && let Some(&column) = c.nodes(alias, "columns").first()
                {
                    unnest_aliases.insert(c.ast.name(column).to_owned(), name.clone());
                }
            }
        }
        let mut all: HashSet<&String> = first_columns.iter().collect();
        for (table, columns) in rest {
            let unique: HashSet<&String> = columns.iter().collect();
            for column in unique {
                if !all.contains(column) {
                    unambiguous.insert(column.clone(), table.clone());
                } else if let Some(source) = unnest_aliases.get(column) {
                    unambiguous.insert(column.clone(), source.clone());
                } else {
                    unambiguous.remove(column);
                }
            }
            all.extend(columns);
        }
        unambiguous
    }

    /// The type of the column being unnested, from its source scope or table.
    // py: optimizer/resolver.py::Resolver._get_unnest_column_type
    fn unnest_column_type(
        &mut self,
        c: &mut Context<'_>,
        column: NodeId,
        scope: ScopeId,
    ) -> Res<Option<NodeId>> {
        let mut table_name = c.ast.text(column, "table").to_owned();
        if table_name.is_empty() {
            let Some(table) = Resolver::new(scope).get_table(c, column, None)? else {
                return Ok(None);
            };
            table_name = c.ast.name(table).to_owned();
        }
        match c.scopes[scope].sources.get(&table_name).copied() {
            Some(source) => self.column_type_from_scope(c, source, column),
            None => Ok(None),
        }
    }

    // py: optimizer/resolver.py::Resolver._get_column_type_from_scope
    fn column_type_from_scope(
        &mut self,
        c: &mut Context<'_>,
        source: Source,
        column: NodeId,
    ) -> Res<Option<NodeId>> {
        ferrosql_base::helper::maybe_grow(|| {
            let key = (source, c.ast.name(column).to_owned());
            if let Some(&found) = self.column_type_cache.get(&key) {
                return Ok(found);
            }
            let known = |ast: &Ast, data_type: NodeId| !ast.is_type(data_type, &[DType::UNKNOWN]);
            let mut result = None;
            match source {
                Source::Table(table) => {
                    if let Some(found) = c.schema.get_column_type(c.ast, table, column)?
                        && known(&c.schema.types, found)
                    {
                        result = Some(c.ast.copy_from(&c.schema.types, found));
                    }
                }
                Source::Scope(scope) => {
                    let expression = c.scopes[scope].expression;
                    if c.ast.is(expression, Kind::Select) {
                        for projection in c.selects(expression)? {
                            if c.ast.alias_or_name(projection) == key.1 {
                                result = c.ast.type_of(projection).filter(|t| known(c.ast, *t));
                                break;
                            }
                        }
                    }
                    if result.is_none() {
                        let nested = c.scopes[scope].sources.0.clone();
                        for (_, nested_source) in nested {
                            let found = self.column_type_from_scope(c, nested_source, column)?;
                            if let Some(found) = found.filter(|t| known(c.ast, *t)) {
                                result = Some(found);
                                break;
                            }
                        }
                    }
                }
            }
            self.column_type_cache.insert(key, result);
            Ok(result)
        })
    }
}

// py: optimizer/resolver.py::Resolver._struct_field_names
fn struct_field_names(c: &Context<'_>, column_type: Option<NodeId>) -> Vec<String> {
    let mut column_type = column_type;
    if let Some(array) = column_type.filter(|t| c.ast.is_type(*t, &[DType::ARRAY])) {
        column_type = c.nodes(array, "expressions").first().copied();
    }
    match column_type.filter(|t| c.ast.is_type(*t, &[DType::STRUCT])) {
        Some(data_type) => {
            let fields = c.nodes(data_type, "expressions");
            fields.iter().map(|&k| c.ast.name(k).to_owned()).collect()
        }
        None => Vec::new(),
    }
}

/// SQL text of a node, in the base dialect.
pub(crate) fn node_sql(c: &mut Context<'_>, node: NodeId) -> Res<String> {
    let dialect = Dialect::get_or_raise("")?;
    dialect.generate(c.ast, node, Default::default())
}
