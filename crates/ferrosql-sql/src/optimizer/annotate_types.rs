use crate::trie::{FastMap as HashMap, FastSet as HashSet};

use super::normalize_identifiers::normalize_identifier;
use super::schema::{MappingSchema, parse_data_type};
use super::scope::{Dict, NodeSet, ScopeId, ScopeType, Scopes, Source, expr_error, traverse_scope};
use super::typing::{COERCES_TO, Rule, Typing, typing};
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::helper::{is_iso_date, is_iso_datetime};

pub(crate) type Res<T> = Result<T, SqlglotError>;

/// The annotator function of a metadata entry.
pub type Annotate = fn(&mut TypeAnnotator<'_>, NodeId) -> Res<()>;

/// `exp.DataType | exp.DType`: a data type node of the tree, or a member.
#[derive(Debug, Clone, Copy)]
pub enum Ty {
    D(DType),
    N(NodeId),
}

impl From<DType> for Ty {
    fn from(dtype: DType) -> Self {
        Ty::D(dtype)
    }
}

impl From<Option<NodeId>> for Ty {
    fn from(node: Option<NodeId>) -> Self {
        node.map_or(Ty::D(DType::UNKNOWN), Ty::N)
    }
}

pub use crate::dialects::helpers::TEXT_TYPES;
pub const BINARY_TYPES: &[DType] = &[
    DType::BINARY,
    DType::VARBINARY,
    DType::TINYBLOB,
    DType::BLOB,
    DType::MEDIUMBLOB,
    DType::LONGBLOB,
];
pub const SIGNED_INTEGER_TYPES: &[DType] = &[
    DType::BIGINT,
    DType::BIGNUM,
    DType::INT,
    DType::INT128,
    DType::INT256,
    DType::MEDIUMINT,
    DType::SMALLINT,
    DType::TINYINT,
];
pub const UNSIGNED_INTEGER_TYPES: &[DType] = &[
    DType::UBIGINT,
    DType::UINT,
    DType::UINT128,
    DType::UINT256,
    DType::UMEDIUMINT,
    DType::USMALLINT,
    DType::UTINYINT,
];
pub const FLOAT_TYPES: &[DType] = &[DType::DOUBLE, DType::FLOAT];

pub fn is_integer_type(dtype: DType) -> bool {
    SIGNED_INTEGER_TYPES.contains(&dtype)
        || UNSIGNED_INTEGER_TYPES.contains(&dtype)
        || dtype == DType::BIT
}

pub fn integer_types() -> Vec<DType> {
    [SIGNED_INTEGER_TYPES, UNSIGNED_INTEGER_TYPES, &[DType::BIT]].concat()
}

pub fn is_real_type(dtype: DType) -> bool {
    FLOAT_TYPES.contains(&dtype)
        || matches!(
            dtype,
            DType::BIGDECIMAL
                | DType::DECFLOAT
                | DType::DECIMAL
                | DType::DECIMAL32
                | DType::DECIMAL64
                | DType::DECIMAL128
                | DType::DECIMAL256
                | DType::MONEY
                | DType::SMALLMONEY
                | DType::UDECIMAL
                | DType::UDOUBLE
        )
}

pub fn numeric_types() -> Vec<DType> {
    let mut types = integer_types();
    types.extend((0..).map_while(|i| REAL.get(i).copied()));
    types
}

const REAL: [DType; 13] = [
    DType::DOUBLE,
    DType::FLOAT,
    DType::BIGDECIMAL,
    DType::DECFLOAT,
    DType::DECIMAL,
    DType::DECIMAL32,
    DType::DECIMAL64,
    DType::DECIMAL128,
    DType::DECIMAL256,
    DType::MONEY,
    DType::SMALLMONEY,
    DType::UDECIMAL,
    DType::UDOUBLE,
];

pub const TEMPORAL_TYPES: &[DType] = &[
    DType::DATE,
    DType::DATE32,
    DType::DATETIME,
    DType::DATETIME2,
    DType::DATETIME64,
    DType::SMALLDATETIME,
    DType::TIME,
    DType::TIMESTAMP,
    DType::TIMESTAMPNTZ,
    DType::TIMESTAMPLTZ,
    DType::TIMESTAMPTZ,
    DType::TIMESTAMPMS,
    DType::TIMESTAMPNS,
    DType::TIMESTAMPS,
    DType::TIMETZ,
];

const BIGINT_EXTRACT_DATE_PARTS: [&str; 5] = [
    "EPOCH_SECOND",
    "EPOCH_MILLISECOND",
    "EPOCH_MICROSECOND",
    "EPOCH_NANOSECOND",
    "NANOSECOND",
];

const fn is_lambda_func(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::ArrayAll
            | Kind::ArrayAny
            | Kind::ArrayFilter
            | Kind::ArraySort
            | Kind::Exists
            | Kind::Reduce
            | Kind::Transform
            | Kind::ZipWith
    )
}

// py: helper.py::DATE_UNITS
fn is_date_unit(ast: &Ast, unit: Option<NodeId>) -> bool {
    unit.is_some_and(|unit| {
        let name = ast.name(unit).to_lowercase();
        ["day", "week", "month", "quarter", "year", "year_month"].contains(&name.as_str())
    })
}

// py: optimizer/annotate_types.py::_coerce_date_literal
fn coerce_date_literal(ast: &Ast, literal: NodeId, unit: Option<NodeId>) -> DType {
    let text = ast.name(literal);
    let is_date = is_iso_date(text);
    if is_date && is_date_unit(ast, unit) {
        DType::DATE
    } else if is_date || is_iso_datetime(text) {
        DType::DATETIME
    } else {
        DType::UNKNOWN
    }
}

fn missing(what: &str) -> SqlglotError {
    SqlglotError::Value(format!("annotate_types: node without {what}"))
}

// py: optimizer/annotate_types.py::TypeAnnotator
type TableColumnCache = HashMap<NodeId, HashMap<String, [Option<Option<NodeId>>; 3]>>;

fn quoted_slot(quoted: Option<bool>) -> usize {
    match quoted {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    }
}

pub struct TypeAnnotator<'a> {
    pub ast: &'a mut Ast,
    pub schema: &'a mut MappingSchema,
    pub dialect: Dialect,
    is_numeric_sum_dialect: bool,
    pub(crate) typing: Typing,
    scopes: Scopes,
    visited: NodeSet,
    null_expressions: Vec<NodeId>,
    setop_column_types: HashMap<NodeId, Vec<(String, Ty)>>,
    table_column_aliases: HashMap<NodeId, HashMap<String, String>>,
    table_column_cache: TableColumnCache,
    overwrite_types: bool,
    scope_source_selects: HashMap<ScopeId, HashMap<String, Dict<Ty>>>,
    pub binary_coercions: Option<Box<Coercion<'a>>>,
}

/// What an annotator remembers between calls, for a caller that owns the tree in between.
#[derive(Debug, Default)]
pub struct Memory {
    visited: NodeSet,
    null_expressions: Vec<NodeId>,
    setop_column_types: HashMap<NodeId, Vec<(String, Ty)>>,
    table_column_aliases: HashMap<NodeId, HashMap<String, String>>,
    scope_source_selects: HashMap<ScopeId, HashMap<String, Dict<Ty>>>,
}

impl Memory {
    /// The annotated nodes, `_visited`.
    pub fn visited(&self) -> impl Iterator<Item = NodeId> {
        self.visited.iter().copied()
    }

    pub fn nodes(&self) -> Vec<NodeId> {
        let mut nodes: Vec<NodeId> = self.visited().collect();
        let typed = |ty: &Ty| match ty {
            Ty::N(node) => Some(*node),
            Ty::D(_) => None,
        };
        let columns = self.setop_column_types.values().flatten();
        nodes.extend(columns.filter_map(|(_, ty)| typed(ty)));
        let selects = self
            .scope_source_selects
            .values()
            .flat_map(|m| m.values())
            .flat_map(|d| &d.0);
        nodes.extend(selects.filter_map(|(_, ty)| typed(ty)));
        nodes.extend(&self.null_expressions);
        nodes.extend(self.setop_column_types.keys());
        nodes.extend(self.table_column_aliases.keys());
        nodes
    }

    /// Follows nodes that moved, e.g. between arenas.
    pub fn remap(&mut self, moved: impl Fn(NodeId) -> NodeId) {
        let ty = |ty: &mut Ty| {
            if let Ty::N(node) = ty {
                *node = moved(*node);
            }
        };
        self.visited = self.visited.iter().map(|&n| moved(n)).collect();
        self.null_expressions
            .iter_mut()
            .for_each(|n| *n = moved(*n));
        self.setop_column_types = std::mem::take(&mut self.setop_column_types)
            .into_iter()
            .map(|(node, mut columns)| {
                columns.iter_mut().for_each(|(_, t)| ty(t));
                (moved(node), columns)
            })
            .collect();
        self.table_column_aliases = std::mem::take(&mut self.table_column_aliases)
            .into_iter()
            .map(|(node, aliases)| (moved(node), aliases))
            .collect();
        for by_source in self.scope_source_selects.values_mut() {
            for selects in by_source.values_mut() {
                selects.0.iter_mut().for_each(|(_, t)| ty(t));
            }
        }
    }
}

/// A replacement of `BINARY_COERCIONS`: the type of a binary node with these operands, or `None`
pub type Coercion<'a> = dyn FnMut(&mut Ast, NodeId, NodeId, (DType, DType)) -> Res<Option<Ty>> + 'a;

// py: optimizer/annotate_types.py::TypeAnnotator.BINARY_COERCIONS
pub fn binary_coercion_pairs() -> Vec<(DType, DType)> {
    let numeric = numeric_types();
    let mut pairs = Vec::new();
    for &text in TEXT_TYPES {
        pairs.extend([(text, DType::INTERVAL), (DType::INTERVAL, text)]);
        for &number in &numeric {
            pairs.extend([(text, number), (number, text)]);
        }
    }
    pairs
}

pub fn binary_coercion(
    ast: &Ast,
    left: NodeId,
    right: NodeId,
    types: (DType, DType),
) -> Option<Ty> {
    let is_numeric = |t| is_integer_type(t) || is_real_type(t);
    let text = |t| TEXT_TYPES.contains(&t);
    let literal =
        |literal, other| Ty::D(coerce_date_literal(ast, literal, ast.child(other, "unit")));
    Some(match types {
        (l, DType::INTERVAL) if text(l) => literal(left, right),
        (DType::INTERVAL, r) if text(r) => literal(right, left),
        (l, r) if text(l) && is_numeric(r) => Ty::from(ast.type_of(right)),
        (l, r) if is_numeric(l) && text(r) => Ty::from(ast.type_of(left)),
        _ => return None,
    })
}

/// Annotates `expression` and everything below it with types.
///
/// ```
/// use ferrosql_core::ast::DType;
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::annotate_types::annotate_types;
/// use ferrosql_core::optimizer::schema::MappingSchema;
///
/// let dialect = Dialect::get_or_raise("")?;
/// let mut schema = MappingSchema::empty(dialect.clone())?;
/// let (mut ast, root) = dialect.parse_one("1 + 2.5", Default::default())?;
/// annotate_types(&mut ast, root, &mut schema, true)?;
/// assert!(ast.is_type(root, &[DType::DOUBLE]));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/annotate_types.py::annotate_types
pub fn annotate_types(
    ast: &mut Ast,
    expression: NodeId,
    schema: &mut MappingSchema,
    overwrite_types: bool,
) -> Res<NodeId> {
    TypeAnnotator::new(ast, schema, overwrite_types).annotate(expression, true)?;
    Ok(expression)
}

// py: generator.py::Generator._with_inferred_type
/// Annotates a node without a type and returns its `type.this`, or UNKNOWN.
pub(crate) fn inferred_type(ast: &mut Ast, expression: NodeId, dialect: &Dialect) -> Res<DType> {
    if ast.type_of(expression).is_none() || ast.is_type(expression, &[DType::UNKNOWN]) {
        let mut schema = MappingSchema::empty(dialect.clone())?;
        annotate_types(ast, expression, &mut schema, false)?;
    }
    let data_type = ast.type_of(expression);
    let member = data_type.and_then(|t| ast.this(t).as_dtype());
    Ok(member.unwrap_or(DType::UNKNOWN))
}

impl<'a> TypeAnnotator<'a> {
    /// Exchanges what the annotator remembers with `memory`, to carry it between annotators.
    pub fn swap(&mut self, memory: &mut Memory) {
        let mut scopes = std::mem::take(&mut self.scopes);
        self.swap_memory(memory, &mut scopes);
        self.scopes = scopes;
    }

    // ponytail: traverses the whole tree for every call; keep the scopes if callers loop over many
    pub fn annotate_scope_of(&mut self, expression: NodeId) -> Res<()> {
        let mut root = expression;
        while let Some(parent) = self.ast[root].parent {
            root = parent;
        }
        for root in [root, expression] {
            let (scopes, order) = traverse_scope(self.ast, root)?;
            if let Some(&scope) = order.iter().find(|&&s| scopes[s].expression == expression) {
                self.scopes = scopes;
                return self.annotate_scope(scope);
            }
        }
        // A hand-built `Scope` gets nothing from `traverse_scope`, so annotate the expression directly
        self.annotate_expression(expression, None)
    }

    /// Exchanges the annotator's memory and `scopes`, whose ids the memory and the calls name.
    pub(crate) fn swap_memory(&mut self, memory: &mut Memory, scopes: &mut Scopes) {
        std::mem::swap(&mut self.scopes, scopes);
        std::mem::swap(&mut self.visited, &mut memory.visited);
        std::mem::swap(&mut self.null_expressions, &mut memory.null_expressions);
        std::mem::swap(&mut self.setop_column_types, &mut memory.setop_column_types);
        std::mem::swap(
            &mut self.table_column_aliases,
            &mut memory.table_column_aliases,
        );
        std::mem::swap(
            &mut self.scope_source_selects,
            &mut memory.scope_source_selects,
        );
    }

    // py: optimizer/annotate_types.py::TypeAnnotator.__init__
    pub fn new(ast: &'a mut Ast, schema: &'a mut MappingSchema, overwrite_types: bool) -> Self {
        let dialect = schema.dialect.clone();
        let is_numeric_sum_dialect =
            matches!(dialect.data.name, "postgres" | "materialize" | "risingwave");
        let typing = typing(dialect.data.class_name);
        Self {
            ast,
            schema,
            dialect,
            is_numeric_sum_dialect,
            typing,
            scopes: Scopes::default(),
            visited: NodeSet::default(),
            null_expressions: Vec::new(),
            setop_column_types: HashMap::default(),
            table_column_aliases: HashMap::default(),
            table_column_cache: HashMap::default(),
            overwrite_types,
            scope_source_selects: HashMap::default(),
            binary_coercions: None,
        }
    }

    pub fn ty(&self, id: NodeId) -> Option<NodeId> {
        self.ast.type_of(id)
    }

    pub fn dtype(&self, id: NodeId) -> Option<DType> {
        self.ty(id).and_then(|t| self.ast.this(t).as_dtype())
    }

    pub fn is_type(&self, id: NodeId, dtypes: &[DType]) -> bool {
        self.ast.is_type(id, dtypes)
    }

    pub fn this(&self, id: NodeId) -> Res<NodeId> {
        self.ast.child(id, "this").ok_or_else(|| missing("this"))
    }

    pub fn arg(&self, id: NodeId, key: &str) -> Res<NodeId> {
        self.ast.child(id, key).ok_or_else(|| missing(key))
    }

    pub fn nodes(&self, id: NodeId, key: &str) -> Vec<NodeId> {
        let items = self.ast.get(id, key).items().iter();
        items.filter_map(Value::as_node).collect()
    }

    pub fn expressions(&self, id: NodeId) -> Vec<NodeId> {
        self.nodes(id, "expressions")
    }

    pub fn type_arg(&self, data_type: NodeId, index: usize) -> Option<NodeId> {
        self.ast.expressions(data_type).get(index)?.as_node()
    }

    pub fn data_type(&mut self, ty: Ty) -> NodeId {
        match ty {
            Ty::D(dtype) => self.ast.data_type(dtype),
            Ty::N(node) => node,
        }
    }

    pub fn build(&mut self, ty: Ty) -> NodeId {
        match ty {
            Ty::D(dtype) => self.ast.data_type(dtype),
            Ty::N(node) => self.ast.copy(node),
        }
    }

    pub fn nested(&mut self, dtype: DType, expressions: Vec<NodeId>) -> NodeId {
        let items = Value::from(expressions);
        make!(
            self.ast,
            Kind::DataType,
            this = dtype,
            expressions = items,
            nested = true
        )
    }

    pub fn from_str(&mut self, sql: &str, dialect: &Dialect) -> Res<NodeId> {
        let (ast, root) = parse_data_type(dialect, sql, false)?;
        Ok(self.ast.copy_from(&ast, root))
    }

    pub fn set_meta(&mut self, id: NodeId, key: &'static str, value: impl Into<Value>) {
        self.ast[id].meta.insert(key.into(), value);
    }

    pub fn nonnull(&self, id: NodeId) -> bool {
        *self.ast[id].meta.get("nonnull") == Value::Bool(true)
    }

    fn pop_meta(&mut self, id: NodeId, key: &str) {
        self.ast[id].empty_meta = true;
        self.ast[id].meta.remove(key);
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._set_type
    pub fn set_type(&mut self, expression: NodeId, target_type: impl Into<Ty>) -> Res<()> {
        let prev_type = self.ty(expression);
        let dtype = self.data_type(target_type.into());
        self.ast[expression].dtype = Some(dtype);
        self.visited.insert(expression);
        let null = Value::DType(DType::NULL);
        let is_null = |ast: &Ast, node| *ast.this(node) == null;
        let now = self.ty(expression).unwrap_or(dtype);
        if !self.dialect.supports_null_type && is_null(self.ast, now) {
            if !self.null_expressions.contains(&expression) {
                self.null_expressions.push(expression);
            }
        } else if prev_type.is_some_and(|prev| is_null(self.ast, prev)) {
            self.null_expressions.retain(|&node| node != expression);
        }
        Ok(())
    }

    // py: optimizer/annotate_types.py::TypeAnnotator.annotate
    pub fn annotate(&mut self, expression: NodeId, annotate_scope: bool) -> Res<()> {
        if annotate_scope {
            let (scopes, order) = traverse_scope(self.ast, expression)?;
            self.scopes = scopes;
            self.scope_source_selects.clear();
            for scope in order {
                self.annotate_scope(scope)?;
            }
        }
        self.annotate_expression(expression, None)?;
        for node in std::mem::take(&mut self.null_expressions) {
            let default = self.dialect.default_null_type;
            self.set_type(node, default)?;
        }
        Ok(())
    }

    fn ensure_scope_source_selects(&mut self, scope: ScopeId, source_name: &str) -> Res<()> {
        if self
            .scope_source_selects
            .get(&scope)
            .is_some_and(|m| m.contains_key(source_name))
        {
            return Ok(());
        }
        ferrosql_base::helper::maybe_grow(|| {
            let mut selects = Dict::default();
            let source = self.scopes[scope].sources.get(source_name).copied();
            let mut pivots = Vec::new();
            for &pivot in self.scopes.ensure_pivots(self.ast, scope) {
                let Some(parent) = self.ast[pivot].parent else {
                    continue;
                };
                let all = crate::ast::nodes(self.ast, parent, "pivots");
                if all.last() == Some(&pivot) && self.ast.alias_or_name(pivot) == source_name {
                    pivots = all;
                    break;
                }
            }
            if let Some(parent) = pivots.last().and_then(|&pivot| self.ast[pivot].parent) {
                let name = self.ast.alias_or_name(parent);
                let mut parent_source = self.scopes[scope].sources.get(name).copied();
                let is_table = self.ast.is(parent, Kind::Table);
                if !matches!(parent_source, Some(Source::Scope(_)))
                    && is_table
                    && self.ast.text(parent, "db").is_empty()
                {
                    let name = self.ast.name(parent);
                    parent_source = self.scopes[scope].cte_sources.get(name).copied();
                }
                let mut types = match parent_source {
                    Some(Source::Scope(source)) => self.get_source_scope_selects(source)?,
                    _ if is_table => self.table_types(parent)?,
                    _ => Dict::default(),
                };
                for pivot in pivots {
                    types = match self.ast.unpivot(pivot) {
                        true => self.get_unpivot_column_types(pivot, &types),
                        false => self.get_pivot_column_types(pivot, &types)?,
                    };
                }
                selects = types;
            } else if let Some(Source::Scope(source)) = source {
                selects = self.get_source_scope_selects(source)?;
            }
            self.scope_source_selects
                .entry(scope)
                .or_default()
                .insert(source_name.to_owned(), selects);
            Ok(())
        })
    }

    fn get_scope_source_select(
        &mut self,
        scope: ScopeId,
        source_name: &str,
        column: &str,
    ) -> Res<Option<Ty>> {
        self.ensure_scope_source_selects(scope, source_name)?;
        Ok(self
            .scope_source_selects
            .get(&scope)
            .and_then(|m| m.get(source_name))
            .and_then(|selects| selects.get(column).copied()))
    }

    fn table_types(&mut self, table: NodeId) -> Res<Dict<Ty>> {
        let columns = self.schema.find(self.ast, table, false)?;
        let mut types = Dict::default();
        for (name, kind) in columns.unwrap_or_default() {
            let kind = kind.map(|node| self.ast.copy_from(&self.schema.types, node));
            types.set(&name, Ty::from(kind));
        }
        Ok(types)
    }

    fn scope_is_cte(&self, scope: ScopeId) -> bool {
        self.scopes[scope].scope_type == ScopeType::Cte
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._get_source_scope_selects
    fn get_source_scope_selects(&mut self, source: ScopeId) -> Res<Dict<Ty>> {
        let mut expression = self.scopes[source].expression;
        if self.scope_is_cte(source) {
            while self.ast.is(expression, Kind::SetOperation)
                && !self.setop_column_types.contains_key(&expression)
            {
                expression = self.ast.unnest(self.this(expression)?);
            }
        }
        if self.ast.is(expression, Kind::UDTF) {
            return self.udtf_selects(expression);
        }
        let mut selects = Dict::default();
        if self.ast.is(expression, Kind::SetOperation) {
            for (name, ty) in self.get_setop_column_types(expression) {
                selects.set(&name, ty);
            }
        } else if self.ast.is(expression, Kind::Selectable) {
            for select in self.ast.selects(expression).map_err(expr_error)? {
                if let Some(dtype) = self.ty(select) {
                    let ty = self.projected_type(Ty::N(dtype), Some(select));
                    let name = self.ast.alias_or_name(select).to_owned();
                    selects.set(&name, ty);
                }
            }
        }
        Ok(selects)
    }

    fn udtf_selects(&mut self, expression: NodeId) -> Res<Dict<Ty>> {
        let mut result = Dict::default();
        let mut values = Vec::new();
        if self.ast.is(expression, Kind::Lateral) {
            let this = self.this(expression)?;
            if self.ast.is(this, Kind::Explode) {
                values.push(this);
            }
        } else if self.ast.is(expression, Kind::Unnest) {
            values.push(expression);
        } else if self.ast.is(expression, Kind::VectorSearch) {
            result.set("distance", Ty::D(DType::DOUBLE));
            return Ok(result);
        } else if !self.ast.is(expression, Kind::TableFromRows) {
            let first = self.expressions(expression).first().copied();
            values = self.expressions(first.ok_or_else(|| missing("values"))?);
        }
        if values.is_empty() {
            return Ok(result);
        }
        let columns: Vec<String> = self
            .ast
            .alias_column_names(expression)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let exploded = self.ast.is_any(expression, &[Kind::Lateral, Kind::Unnest]);
        let element_type = exploded.then(|| self.ty(values[0])).flatten();
        if let Some(element) = element_type.filter(|&e| self.is_type(e, &[DType::STRUCT])) {
            for column in self.expressions(element) {
                if self.ast.is(column, Kind::ColumnDef)
                    && let Some(kind) = self.ast.child(column, "kind")
                {
                    result.set(self.ast.name(column), Ty::N(kind));
                }
            }
            if self.ast.is(expression, Kind::Lateral) {
                for name in &columns {
                    result.set(name, Ty::N(element));
                }
            }
        } else if self.ast.is(expression, Kind::Values) {
            let mut types = vec![Ty::D(DType::NULL); values.len()];
            for row in self.expressions(expression) {
                let items = self.expressions(row);
                for (value, ty) in items.into_iter().zip(&mut types) {
                    let value = Ty::from(self.ty(value));
                    *ty = self.maybe_coerce(value, *ty);
                }
            }
            for (name, ty) in columns.iter().zip(types) {
                result.set(name, ty);
            }
        } else {
            for (name, &value) in columns.iter().zip(&values) {
                if let Some(ty) = self.ty(value) {
                    result.set(name, Ty::N(ty));
                }
            }
        }
        if self.ast.is(expression, Kind::Unnest)
            && let Some(offset) = self.ast.child(expression, "offset")
            && self.ast.is(offset, Kind::Identifier)
        {
            result.set(self.ast.name(offset), Ty::D(DType::BIGINT));
        }
        Ok(result)
    }

    // py: optimizer/annotate_types.py::_projected_type
    fn projected_type(&mut self, dtype: Ty, projection: Option<NodeId>) -> Ty {
        let Ty::N(node) = dtype else { return dtype };
        if *self.ast.get(node, "nullable") != Value::Bool(false) {
            return dtype;
        }
        if let Some(projection) = projection {
            let value = self.ast.unalias(projection);
            if self.ast.is(value, Kind::Literal)
                || (self.ast.is(value, Kind::Column)
                    && self.ast[value].meta.get("nonnull").truthy())
            {
                return dtype;
            }
        }
        let copy = self.ast.copy(node);
        self.ast.set(copy, "nullable", Value::None);
        Ty::N(copy)
    }

    /// The `(name, type)` of each output column of a query, for `query_type`.
    fn output_types(&mut self, query: NodeId) -> Res<Vec<(String, Option<Ty>)>> {
        if self.ast.is(query, Kind::SetOperation) {
            let types = self.get_setop_column_types(query).into_iter();
            return Ok(types.map(|(name, ty)| (name, Some(ty))).collect());
        }
        let mut types = Vec::new();
        for select in self.ast.selects(query).map_err(expr_error)? {
            let ty = self
                .ty(select)
                .map(|t| self.projected_type(Ty::N(t), Some(select)));
            types.push((self.ast.output_name(select).to_owned(), ty));
        }
        Ok(types)
    }

    // py: optimizer/annotate_types.py::TypeAnnotator.annotate_scope
    pub(crate) fn annotate_scope(&mut self, scope: ScopeId) -> Res<()> {
        let expression = self.scopes[scope].expression;
        self.annotate_expression(expression, Some(scope))?;
        self.fixup_order_by_aliases(scope)?;
        if self.dialect.query_results_are_structs && self.ast.is(expression, Kind::Query) {
            self.pop_meta(expression, "query_type");
            let mut columns = Vec::new();
            let mut known = true;
            for (name, kind) in self.output_types(expression)? {
                let identifier = self.ast.identifier(&name, None);
                let kind = kind.map(|kind| self.build(kind));
                known &= kind.is_some_and(|kind| !self.is_type(kind, &[DType::UNKNOWN]));
                let mut args = vec![("this", Value::Node(identifier))];
                args.extend(kind.map(|kind| ("kind", Value::Node(kind))));
                columns.push(self.ast.create(Kind::ColumnDef, args));
            }
            if !columns.is_empty() && known {
                let struct_type = self.nested(DType::STRUCT, columns);
                self.set_meta(expression, "query_type", struct_type);
            }
        }
        Ok(())
    }

    // py: optimizer/annotate_types.py::TypeAnnotator.annotate_expression
    pub fn annotate_expression(&mut self, expression: NodeId, scope: Option<ScopeId>) -> Res<()> {
        let mut stack = Vec::with_capacity(32);
        stack.push((expression, false));
        while let Some((expr, children_annotated)) = stack.pop() {
            if self.visited.contains(&expr)
                || (!self.overwrite_types
                    && self.ty(expr).is_some()
                    && !self.is_type(expr, &[DType::UNKNOWN]))
            {
                continue;
            }
            let has_children = !self.ast[expr].kind.info().is_primitive
                || self.ast[expr]
                    .args
                    .entries()
                    .iter()
                    .any(|(_, v)| matches!(v, Value::Node(_) | Value::List(_)));
            if !children_annotated && has_children {
                stack.push((expr, true));
                let expr_kind = self.ast[expr].kind;
                let is_lambda = is_lambda_func(expr_kind);
                if expr_kind == Kind::Lambda && !is_lambda {
                    self.bind_lambda_parameters(expr)?;
                }
                let start = stack.len();
                stack.extend(self.ast.iter_expressions(expr).map(|child| (child, false)));
                if is_lambda {
                    crate::helper::stable_partition(&mut stack[start..], |&(child, _)| {
                        self.ast.is(child, Kind::Lambda)
                    });
                }
                continue;
            }
            if let Some(scope) = scope {
                if !self.ast[expr].meta.is_empty() && self.ast[expr].meta.get("nonnull").truthy() {
                    self.pop_meta(expr, "nonnull");
                }
                if self.ast.is(expr, Kind::TableColumn) {
                    self.annotate_table_column(expr, scope)?;
                    continue;
                }
                if self.ast.is(expr, Kind::Column)
                    && !self.ast.text(expr, "table").is_empty()
                    && !self.ast.is_star(expr)
                {
                    self.annotate_column(expr, scope)?;
                    continue;
                }
            }
            if self.ast.is(expr, Kind::SetOperation) {
                self.annotate_set_operation(expr)?;
            }
            self.apply(expr)?;
            self.restore_dot_parts(expr);
        }
        Ok(())
    }

    /// The `annotator` of the dialect's `EXPRESSION_METADATA` for this one node.
    pub fn apply(&mut self, expr: NodeId) -> Res<()> {
        // PostgreSQL sums BIGINT as NUMERIC, so dividing the sum keeps the fraction.
        if self.is_numeric_sum_dialect
            && self.ast.is(expr, Kind::Sum)
            && let Some(this) = self.ast.child(expr, "this")
            && self.is_type(this, &[DType::BIGINT])
        {
            return self.set_type(expr, DType::DECIMAL);
        }
        match (self.typing.metadata)(self.ast[expr].kind) {
            Some(Rule::Keep) => Ok(()),
            Some(Rule::Returns(dtype)) => self.set_type(expr, dtype),
            Some(Rule::ByArgs(args, promote, array)) => {
                self.annotate_by_args(expr, args, promote, array)
            }
            Some(Rule::BaseType(sql)) => {
                let dialect = Dialect::get_or_raise("")?;
                let dtype = self.from_str(sql, &dialect)?;
                self.set_type(expr, Ty::N(dtype))
            }
            Some(Rule::Type(sql)) => {
                let dialect = self.dialect.clone();
                let dtype = self.from_str(sql, &dialect)?;
                self.set_type(expr, Ty::N(dtype))
            }
            Some(Rule::Flag(key, yes, no)) => {
                let dtype = match self.ast.get(expr, key).truthy() {
                    true => yes,
                    false => no,
                };
                self.set_type(expr, dtype)
            }
            Some(Rule::Call(annotator)) => annotator(self, expr),
            None => self.set_type(expr, DType::UNKNOWN),
        }
    }

    fn annotate_column(&mut self, expr: NodeId, scope: ScopeId) -> Res<()> {
        let (source, source_scope) = {
            let table = self.ast.text(expr, "table");
            let mut source = None;
            let mut source_scope = Some(scope);
            while let (Some(at), None) = (source_scope, source) {
                source = self.scopes[at].sources.get(table).copied();
                if source.is_none() {
                    source_scope = self.scopes[at].parent;
                }
            }
            (source, source_scope)
        };
        let name = self.ast.name(expr).to_owned();
        match (source, source_scope) {
            (Some(Source::Table(source)), _) => {
                let column_type =
                    self.table_column_type(source, expr, &name, source_scope.unwrap_or(scope))?;
                self.set_type(expr, column_type)?;
            }
            (Some(Source::Scope(source)), Some(at)) => {
                let table = self.ast.text(expr, "table").to_owned();
                let ty = self.get_scope_source_select(at, &table, &name)?;
                let expression = self.scopes[source].expression;
                if let Some(ty) = ty {
                    self.set_type(expr, ty)?;
                } else if self.ast.is(expression, Kind::Unnest) {
                    let ty = Ty::from(self.ty(expression));
                    self.set_type(expr, ty)?;
                } else {
                    self.set_type(expr, DType::UNKNOWN)?;
                }
            }
            _ => {
                let mut ty = None;
                if self.ast.may_hold(Kind::Pivot)
                    && !self.scopes.ensure_pivots(self.ast, scope).is_empty()
                {
                    let table = self.ast.text(expr, "table").to_owned();
                    ty = self.get_scope_source_select(scope, &table, &name)?;
                }
                self.set_type(expr, ty.unwrap_or(Ty::D(DType::UNKNOWN)))?;
            }
        }
        self.restore_dot_parts(expr);
        if let Some(dtype) = self.ty(expr)
            && *self.ast.get(dtype, "nullable") == Value::Bool(false)
        {
            let table = self.ast.text(expr, "table");
            if self.scopes.is_null_extended(self.ast, scope, table) {
                let copy = self.ast.copy(dtype);
                self.ast.set(copy, "nullable", Value::None);
                self.ast[expr].dtype = Some(copy);
            } else {
                self.set_meta(expr, "nonnull", true);
            }
        }
        Ok(())
    }

    /// The type of a column whose source is a table of the schema.
    fn table_column_type(
        &mut self,
        source: NodeId,
        expr: NodeId,
        name: &str,
        scope: ScopeId,
    ) -> Res<Ty> {
        let physical = match self.table_column_aliases.get(&source) {
            Some(aliases) => aliases.get(name).cloned(),
            None => {
                let mut aliases = HashMap::default();
                let has_alias_cols = self
                    .ast
                    .child(source, "alias")
                    .is_some_and(|a| !self.ast.get(a, "columns").items().is_empty());
                if has_alias_cols {
                    let alias_columns: Vec<String> = self
                        .ast
                        .alias_column_names(source)
                        .into_iter()
                        .map(str::to_owned)
                        .collect();
                    let columns = self.schema.column_names(self.ast, source, false)?;
                    for (alias, column) in alias_columns.into_iter().zip(columns) {
                        aliases.entry(alias).or_insert(column);
                    }
                }
                let found = aliases.get(name).cloned();
                self.table_column_aliases.insert(source, aliases);
                found
            }
        };
        let column = match physical {
            Some(physical) => {
                let identifier = self.ast.identifier(&physical, Some(true));
                make!(self.ast, Kind::Column, this = identifier)
            }
            None => expr,
        };
        let found = if self.schema.host.is_none() {
            let ident = match self.ast.is(column, Kind::Column) {
                true => self.ast.child(column, "this"),
                false => Some(column),
            };
            let lookup = ident.map(|id| {
                let quoted = self
                    .ast
                    .is(id, Kind::Identifier)
                    .then(|| self.ast.get(id, "quoted").truthy());
                (self.ast.name(id), quoted_slot(quoted))
            });
            if let Some((col_name, slot)) = lookup
                && let Some(cached) = self
                    .table_column_cache
                    .get(&source)
                    .and_then(|m| m.get(col_name))
                    .and_then(|slots| slots[slot])
            {
                cached
            } else {
                let owned = lookup.map(|(col_name, slot)| (col_name.to_owned(), slot));
                let looked = self.schema.get_column_type(self.ast, source, column)?;
                if let Some((col_name, slot)) = owned {
                    self.table_column_cache
                        .entry(source)
                        .or_default()
                        .entry(col_name)
                        .or_default()[slot] = Some(looked);
                }
                looked
            }
        } else {
            self.schema.get_column_type(self.ast, source, column)?
        };
        let found = found.map(|node| {
            let src = &self.schema.types[node];
            if src.kind == Kind::DataType
                && src.comments.is_empty()
                && src.meta.is_empty()
                && src.dtype.is_none()
                && src.subclass.is_none()
            {
                match src.args.entries() {
                    [(k, Value::DType(dt))] if k.as_ref() == "this" => {
                        return self.ast.data_type(*dt);
                    }
                    [(k0, Value::DType(dt)), (k1, Value::Bool(false))]
                        if k0.as_ref() == "this" && k1.as_ref() == "nested" =>
                    {
                        return make!(self.ast, Kind::DataType, this = *dt, nested = false);
                    }
                    _ => {}
                }
            }
            self.ast.copy_from(&self.schema.types, node)
        });
        let unknown = found.is_none_or(|node| self.is_type(node, &[DType::UNKNOWN]));
        if unknown && self.ast.get(source, "pivots").truthy() {
            let table = self.ast.text(expr, "table").to_owned();
            return Ok(self
                .get_scope_source_select(scope, &table, name)?
                .unwrap_or(Ty::D(DType::UNKNOWN)));
        }
        Ok(Ty::from(found))
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._bind_lambda_parameters
    fn bind_lambda_parameters(&mut self, expression: NodeId) -> Res<()> {
        let Some(func) = self.ast[expression].parent else {
            return Ok(());
        };
        if !self.ast.is_any(
            func,
            &[
                Kind::ArrayAll,
                Kind::ArrayAny,
                Kind::ArrayFilter,
                Kind::ArraySort,
                Kind::Exists,
                Kind::Reduce,
                Kind::Transform,
                Kind::ZipWith,
            ],
        ) {
            return Ok(());
        }
        let element = |this: &mut Self, key: &str| {
            let node = this.arg(func, key)?;
            Ok::<_, SqlglotError>(this.element_type(node, DType::ARRAY, 0))
        };
        let param_types: Vec<Option<Ty>> = if self.ast.is(func, Kind::Reduce) {
            let initial = self.arg(func, "initial")?;
            vec![self.ty(initial).map(Ty::N), Some(element(self, "this")?)]
        } else if self.ast.is(func, Kind::ZipWith) {
            vec![
                Some(element(self, "this")?),
                Some(element(self, "expression")?),
            ]
        } else if self.ast.is(func, Kind::ArraySort) {
            vec![Some(element(self, "this")?); 2]
        } else {
            let index = self.dialect.lambda_index_type.map(Ty::D);
            vec![Some(element(self, "this")?), index]
        };
        for (param, mut dtype) in self.expressions(expression).into_iter().zip(param_types) {
            if !self.ast.is(param, Kind::Identifier) {
                continue;
            }
            if !self.overwrite_types
                && let Some(own) = self.ty(param)
                && !self.is_type(param, &[DType::UNKNOWN])
            {
                dtype = Some(Ty::N(own));
            }
            let Some(dtype) = dtype else { continue };
            self.set_type(param, dtype)?;
            let name = self.ast.name(param).to_owned();
            for reference in self.parameter_uses(expression, &name)? {
                if self.overwrite_types
                    || self.ty(reference).is_none()
                    || self.is_type(reference, &[DType::UNKNOWN])
                {
                    self.set_type(reference, dtype)?;
                }
            }
        }
        Ok(())
    }

    // py: optimizer/annotate_types.py::_parameter_uses
    fn parameter_uses(&self, lambda: NodeId, name: &str) -> Res<Vec<NodeId>> {
        let body = self.this(lambda)?;
        let ast = &*self.ast;
        let shadows = |ast: &Ast, node: NodeId| {
            ast.is_any(node, &[Kind::Column, Kind::Query, Kind::DataType])
                || (ast.is(node, Kind::Lambda)
                    && ast
                        .expressions(node)
                        .iter()
                        .filter_map(Value::as_node)
                        .any(|p| ast.name(p) == name))
        };
        Ok(ast
            .walk_pruned(body, true, |node| shadows(ast, node))
            .filter(|&node| ast.is(node, Kind::Identifier) && ast.name(node) == name)
            .collect())
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_table_column
    fn annotate_table_column(&mut self, expression: NodeId, scope: ScopeId) -> Res<()> {
        let name = self.ast.name(expression).to_owned();
        let source = self.scopes[scope].sources.get(&name).copied();
        let pivots = self.scopes.pivots(self.ast, scope);
        let mut column_types = Dict::default();
        if pivots.iter().any(|&pivot| self.ast.alias(pivot) == name) {
            self.ensure_scope_source_selects(scope, &name)?;
            column_types = self
                .scope_source_selects
                .get(&scope)
                .and_then(|m| m.get(&name))
                .cloned()
                .unwrap_or_default();
        } else {
            match source {
                Some(Source::Scope(source)) => {
                    let query = self.scopes[source].expression;
                    if let Some(query_type) = self.ast[query].meta.get("query_type").as_node()
                        && self.is_type(query_type, &[DType::STRUCT])
                    {
                        return self.set_type(expression, Ty::N(query_type));
                    }
                }
                Some(Source::Table(source)) => column_types = self.table_types(source)?,
                None => {}
            }
        }
        let mut columns = Vec::new();
        for (name, kind) in column_types.0 {
            let kind = self.build(kind);
            if self.is_type(kind, &[DType::UNKNOWN]) {
                return self.set_type(expression, DType::UNKNOWN);
            }
            let identifier = self.ast.identifier(&name, None);
            columns.push(make!(self.ast, Kind::ColumnDef, this = identifier, kind));
        }
        if columns.is_empty() {
            return self.set_type(expression, DType::UNKNOWN);
        }
        let struct_type = self.nested(DType::STRUCT, columns);
        self.set_type(expression, Ty::N(struct_type))
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._restore_dot_parts
    fn restore_dot_parts(&mut self, expr: NodeId) {
        if self.ast[expr].meta.is_empty() {
            return;
        }
        let dot_parts: Vec<String> = self.ast[expr]
            .meta
            .get("dot_parts")
            .items()
            .iter()
            .filter_map(|part| part.as_str().map(str::to_owned))
            .collect();
        if dot_parts.is_empty() {
            return;
        }
        let mut parent = self.ast[expr].parent;
        if !self.is_type(expr, &[DType::JSON, DType::MAP, DType::VARIANT]) {
            if self.is_type(expr, &[DType::STRUCT])
                && let Some(parent) = parent.filter(|&p| self.ast.is(p, Kind::Dot))
            {
                let rest = dot_parts[1..].iter().map(|part| Value::from(part.clone()));
                let rest = Value::List(rest.collect());
                self.set_meta(parent, "dot_parts", rest);
            }
            if self.ty(expr).is_some() && !self.is_type(expr, &[DType::UNKNOWN]) {
                self.pop_meta(expr, "dot_parts");
            }
            return;
        }
        for part in dot_parts {
            let Some(dot) = parent.filter(|&p| self.ast.is(p, Kind::Dot)) else {
                break;
            };
            match self.ast.child(dot, "expression") {
                Some(identifier) if self.ast.is(identifier, Kind::Identifier) => {
                    self.ast.set(identifier, "this", Value::from(part));
                    self.ast.set(identifier, "quoted", true);
                }
                Some(other) => {
                    let identifier = self.ast.identifier(&part, Some(true));
                    self.ast.replace(other, identifier);
                }
                None => {}
            }
            parent = self.ast[dot].parent;
        }
        self.pop_meta(expr, "dot_parts");
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._fixup_order_by_aliases
    fn fixup_order_by_aliases(&mut self, scope: ScopeId) -> Res<()> {
        let query = self.scopes[scope].expression;
        if !self.ast.is(query, Kind::Query) {
            return Ok(());
        }
        let Some(order) = self.ast.child(query, "order") else {
            return Ok(());
        };
        let mut alias_types = Dict::default();
        for select in self.ast.selects(query).map_err(expr_error)? {
            if self.ast.is(select, Kind::Alias)
                && let Some(this) = self.ast.child(select, "this")
                && let Some(ty) = self.ty(this)
                && !self.is_type(this, &[DType::UNKNOWN])
            {
                alias_types.set(self.ast.alias(select), Ty::N(ty));
            }
        }
        if alias_types.0.is_empty() {
            return Ok(());
        }
        for ordered in self.expressions(order) {
            let columns: Vec<(NodeId, Ty)> = self
                .ast
                .find_all(ordered, &[Kind::Column], true)
                .filter(|&c| self.ast.text(c, "table").is_empty())
                .filter_map(|c| alias_types.get(self.ast.name(c)).map(|&ty| (c, ty)))
                .collect();
            for &(column, ty) in &columns {
                self.set_type(column, ty)?;
            }
            if !columns.is_empty() {
                let nodes: Vec<NodeId> = self
                    .ast
                    .walk_pruned(ordered, true, |n| self.ast.is(n, Kind::Subquery))
                    .filter(|&n| !self.ast.is_any(n, &[Kind::Column, Kind::Literal]))
                    .collect();
                for node in nodes {
                    self.visited.remove(&node);
                }
                self.annotate_expression(ordered, Some(scope))?;
            }
        }
        Ok(())
    }

    pub fn coerces_into(&self, from: DType, to: DType) -> bool {
        let table = match self.dialect.coerces_to.is_empty() {
            true => COERCES_TO,
            false => self.dialect.coerces_to,
        };
        table
            .iter()
            .any(|(k, targets)| *k == from && targets.contains(&to))
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._maybe_coerce
    pub fn maybe_coerce(&mut self, type1: Ty, type2: Ty) -> Ty {
        let value = |ast: &Ast, ty: Ty| match ty {
            Ty::D(dtype) => Some(dtype),
            Ty::N(node) if ast.expressions(node).is_empty() => ast.this(node).as_dtype(),
            Ty::N(_) => None,
        };
        let Some(first) = value(self.ast, type1) else {
            return type1;
        };
        let Some(second) = value(self.ast, type2) else {
            return type2;
        };
        if first == DType::UNKNOWN || second == DType::UNKNOWN {
            Ty::D(DType::UNKNOWN)
        } else if first == DType::NULL {
            Ty::D(second)
        } else if second == DType::NULL || !self.coerces_into(first, second) {
            Ty::D(first)
        } else {
            Ty::D(second)
        }
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._get_setop_column_types
    pub fn get_setop_column_types(&self, expression: NodeId) -> Vec<(String, Ty)> {
        let types = self.setop_column_types.get(&expression);
        types.cloned().unwrap_or_default()
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_set_operation
    fn annotate_set_operation(&mut self, expression: NodeId) -> Res<()> {
        let mut operands = Vec::new();
        for key in ["this", "expression"] {
            let operand = self.ast.unnest(self.arg(expression, key)?);
            operands.push(if self.ast.is(operand, Kind::SetOperation) {
                self.setop_column_types.remove(&operand).unwrap_or_default()
            } else {
                let mut columns = Vec::new();
                for select in self.ast.selects(operand).map_err(expr_error)? {
                    let name = self.ast.alias_or_name(select).to_owned();
                    columns.push((name, Ty::from(self.ty(select))));
                }
                columns
            });
        }
        let right = operands.pop().unwrap_or_default();
        let left = operands.pop().unwrap_or_default();
        let mut columns = Vec::new();
        if !left.is_empty() && !right.is_empty() {
            if self.ast.get(expression, "by_name").truthy() {
                let dict = |items: Vec<(String, Ty)>| {
                    let mut dict = Dict::default();
                    for (name, ty) in items {
                        dict.set(&name, ty);
                    }
                    dict
                };
                let (left, right) = (dict(left), dict(right));
                let on = self.nodes(expression, "on");
                let keys = |d: &Dict<Ty>| d.0.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
                let names = if !on.is_empty() {
                    on.iter().map(|&c| self.ast.name(c).to_owned()).collect()
                } else if self.ast.text(expression, "kind").to_uppercase() == "INNER" {
                    let mut names = keys(&left);
                    names.retain(|name| right.contains(name));
                    names
                } else if self.ast.side(expression) == "LEFT" {
                    keys(&left)
                } else {
                    let mut names = keys(&left);
                    names.extend(keys(&right).into_iter().filter(|n| !left.contains(n)));
                    names
                };
                for name in names {
                    let null = Ty::D(DType::NULL);
                    let first = left.get(&name).copied().unwrap_or(null);
                    let second = right.get(&name).copied().unwrap_or(null);
                    columns.push((name, self.maybe_coerce(first, second)));
                }
            } else if left.len() == right.len() {
                for ((name, first), (_, second)) in left.into_iter().zip(right) {
                    columns.push((name, self.maybe_coerce(first, second)));
                }
            }
        }
        let columns = columns
            .into_iter()
            .map(|(name, ty)| (name, self.projected_type(ty, None)))
            .collect();
        self.setop_column_types.insert(expression, columns);
        Ok(())
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._get_unpivot_column_types
    fn get_unpivot_column_types(&mut self, pivot: NodeId, src_types: &Dict<Ty>) -> Dict<Ty> {
        let mut new_types = Dict::default();
        for field in self.nodes(pivot, "fields") {
            let Some(field_col) = self.ast.child(field, "this") else {
                continue;
            };
            let first = self.expressions(field).first().copied();
            let alias = first.filter(|&f| self.ast.is(f, Kind::PivotAlias));
            let alias = alias.and_then(|f| Some((f, self.ast.child(f, "alias")?)));
            let in_src = match alias {
                Some((first, alias)) => {
                    let ty = Ty::from(self.ty(alias));
                    new_types.set(self.ast.name(field_col), ty);
                    self.ast.child(first, "this")
                }
                None => {
                    let ty = self.ast.data_type(DType::VARCHAR);
                    new_types.set(self.ast.name(field_col), Ty::N(ty));
                    first
                }
            };
            let Some(in_src) = in_src else { continue };
            let in_cols = match self.ast.is(in_src, Kind::Tuple) {
                true => self.expressions(in_src),
                false => vec![in_src],
            };
            let pivot_values = self.expressions(pivot);
            let val_cols = match pivot_values.first() {
                Some(&value) if self.ast.is(value, Kind::Tuple) => self.expressions(value),
                Some(&value) => vec![value],
                None => Vec::new(),
            };
            for (val_col, in_col) in val_cols.into_iter().zip(in_cols) {
                let mut in_type = self.ty(in_col).map(Ty::N);
                if in_type.is_none() || self.is_type(in_col, &[DType::UNKNOWN]) {
                    let found = src_types.get(self.ast.output_name(in_col));
                    in_type = found.copied().or(in_type);
                }
                if let Some(in_type) = in_type {
                    new_types.set(self.ast.output_name(val_col), in_type);
                }
            }
        }
        let names: Vec<&str> = src_types.0.iter().map(|(k, _)| k.as_str()).collect();
        let mut result = Dict::default();
        for (name, _) in self.ast.output_columns(pivot, &names) {
            if let Some(&ty) = new_types.get(&name).or_else(|| src_types.get(&name)) {
                result.set(&name, ty);
            }
        }
        result
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._get_pivot_column_types
    fn get_pivot_column_types(&mut self, pivot: NodeId, src_types: &Dict<Ty>) -> Res<Dict<Ty>> {
        let first_field = self.nodes(pivot, "fields").first().copied();
        let Some(first_field) = first_field.filter(|&f| self.ast.is(f, Kind::In)) else {
            return Err(SqlglotError::Optimize(
                "Expected In expression for pivot field".to_owned(),
            ));
        };
        let names: Vec<&str> = src_types.0.iter().map(|(k, _)| k.as_str()).collect();
        let mut new_types = Dict::default();
        if matches!(self.ast.get(pivot, "columns"), Value::List(items) if items.is_empty()) {
            let excluded: HashSet<&str> = self
                .ast
                .find_all(pivot, &[Kind::Column], true)
                .map(|column| self.ast.name(column))
                .collect();
            let aliases = self.ast.alias_column_names(pivot);
            let passthrough = src_types.0.iter();
            let passthrough = passthrough.filter(|(name, _)| !excluded.contains(name.as_str()));
            for (i, (name, ty)) in passthrough.enumerate() {
                let alias = aliases.get(i).filter(|alias| !alias.is_empty());
                new_types.set(alias.copied().unwrap_or(name), *ty);
            }
            return Ok(new_types);
        }
        let constants = self.expressions(first_field).len();
        let output_to_src = self.ast.output_columns(pivot, &names);
        let mut agg_types = Vec::new();
        for mut agg in self.expressions(pivot) {
            if self.ty(agg).is_none() || self.is_type(agg, &[DType::UNKNOWN]) {
                agg = self.ast.copy(agg);
                let columns: Vec<NodeId> = self.ast.find_all(agg, &[Kind::Column], true).collect();
                for column in columns {
                    let ty = src_types.get(self.ast.name(column)).copied();
                    self.set_type(column, ty.unwrap_or(Ty::D(DType::UNKNOWN)))?;
                }
                self.annotate_expression(agg, None)?;
            }
            let typed = match self.ast.is(agg, Kind::Alias) {
                true => self.this(agg)?,
                false => agg,
            };
            agg_types.push(self.ty(typed));
        }
        let aggregated_count = constants * agg_types.len();
        let Some(offset) = output_to_src.len().checked_sub(aggregated_count) else {
            let short = aggregated_count - output_to_src.len();
            return Err(SqlglotError::Optimize(format!(
                "Negative pivot column offset: -{short}"
            )));
        };
        for (name, source) in &output_to_src[..offset] {
            if let Some(&ty) = src_types.get(source) {
                new_types.set(name, ty);
            }
        }
        let aggregated = (0..constants).flat_map(|_| agg_types.iter().copied());
        for ((name, _), ty) in output_to_src[offset..].iter().zip(aggregated) {
            if let Some(ty) = ty {
                new_types.set(name, Ty::N(ty));
            }
        }
        Ok(new_types)
    }

    // py: typing/__init__.py::element_type
    pub fn element_type(&mut self, expression: NodeId, dtype: DType, index: usize) -> Ty {
        let element = self
            .ty(expression)
            .filter(|_| self.is_type(expression, &[dtype]))
            .and_then(|data_type| self.type_arg(data_type, index));
        Ty::from(element)
    }

    // py: optimizer/annotate_types.py::_date_interval_type
    fn date_interval_type(&self, interval: NodeId) -> DType {
        let configured = self.dialect.date_interval_type;
        let units = self.dialect.date_interval_date_units;
        if units.is_empty() || configured == DType::DATE {
            return configured;
        }
        let mut unit = self.ast.child(self.ast.unnest(interval), "unit");
        if let Some(span) = unit.filter(|&u| self.ast.is(u, Kind::IntervalSpan)) {
            unit = self.ast.child(span, "expression");
        }
        let Some(unit) = unit else {
            return DType::UNKNOWN;
        };
        let name = self.ast.name(unit).to_lowercase();
        match units.contains(&name.strip_suffix('s').unwrap_or(&name)) {
            true => DType::DATE,
            false => configured,
        }
    }

    // py: optimizer/annotate_types.py::_is_div_literal_operand
    fn is_div_literal_operand(&self, expression: NodeId) -> bool {
        let unnested = self.ast.unnest(expression);
        let operand = match self.ast.is(unnested, Kind::Neg) {
            true => self.ast.child(unnested, "this"),
            false => Some(unnested),
        };
        operand.is_some_and(|operand| self.ast.is(operand, Kind::Literal))
    }

    pub fn operands(&self, expression: NodeId) -> (Option<NodeId>, Option<NodeId>) {
        (
            self.ast.child(expression, "this"),
            self.ast.child(expression, "expression"),
        )
    }

    fn coercion(
        &mut self,
        left: NodeId,
        right: NodeId,
        types: Option<(DType, DType)>,
    ) -> Res<Option<Ty>> {
        let Some(types) = types else { return Ok(None) };
        match &mut self.binary_coercions {
            Some(custom) => custom(self.ast, left, right, types),
            None => Ok(binary_coercion(self.ast, left, right, types)),
        }
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_binary
    pub fn annotate_binary(&mut self, expression: NodeId) -> Res<()> {
        let (Some(left), Some(right)) = self.operands(expression) else {
            return self.set_type(expression, DType::UNKNOWN);
        };
        let kind = |this: &Self, node| match this.ty(node) {
            Some(t) => this.ast.this(t).as_dtype(),
            None => Some(DType::UNKNOWN),
        };
        let (left_type, right_type) = (kind(self, left), kind(self, right));
        let types = left_type.zip(right_type);
        if self
            .ast
            .is_any(expression, &[Kind::Connector, Kind::Predicate])
        {
            self.set_type(expression, DType::BOOLEAN)?;
        } else if let Some(ty) = self.coercion(left, right, types)? {
            self.set_type(expression, ty)?;
        } else if matches!(
            types,
            Some((DType::DATE, DType::INTERVAL) | (DType::INTERVAL, DType::DATE))
        ) {
            let interval = match right_type == Some(DType::INTERVAL) {
                true => right,
                false => left,
            };
            let dtype = self.date_interval_type(interval);
            self.set_type(expression, dtype)?;
        } else {
            self.annotate_by_nodes(expression, &[left, right], false, false)?;
        }
        if self.ast.is(expression, Kind::Is) || (self.nonnull(left) && self.nonnull(right)) {
            self.set_meta(expression, "nonnull", true);
        }
        Ok(())
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_unary
    pub fn annotate_unary(&mut self, expression: NodeId) -> Res<()> {
        let this = self.this(expression)?;
        if self.ast.is(expression, Kind::Not) {
            self.set_type(expression, DType::BOOLEAN)?;
        } else {
            let ty = Ty::from(self.ty(this));
            self.set_type(expression, ty)?;
        }
        if self.nonnull(this) {
            self.set_meta(expression, "nonnull", true);
        }
        Ok(())
    }

    // py: dialects/dialect.py::Dialect.integer_type_for_value
    pub fn integer_type_for_value(&self, value: i128) -> DType {
        let bounds = self.typing.int_literal_types.iter();
        bounds
            .filter(|(bound, _)| bound.is_none_or(|bound| value <= bound))
            .map(|&(_, dtype)| dtype)
            .next()
            .unwrap_or(DType::INT)
    }

    /// Integer value of signed digits, saturating beyond `i128`.
    pub fn int_of(text: &str, negated: bool) -> i128 {
        let (minus, digits) = match text.strip_prefix('-') {
            Some(digits) => (true, digits),
            None => (false, text.strip_prefix('+').unwrap_or(text)),
        };
        let negative = minus != negated;
        let text = match negative {
            true => format!("-{digits}"),
            false => digits.to_owned(),
        };
        // The type bounds reach just past `i128`, so its ends stand for the numbers beyond:
        // `MIN` below -2^127, `MIN + 1` for -2^127, `MAX - 2` for 2^127, `MAX - 1` up to
        // 2^128 - 1 and `MAX` above. `tools/gen_typing.py` maps the bounds the same way.
        match text.parse::<i128>() {
            Ok(i128::MIN) => i128::MIN + 1,
            Ok(value) => value.clamp(i128::MIN + 2, i128::MAX - 3),
            Err(_) if negative => i128::MIN,
            Err(_) => match text.parse::<u128>() {
                Ok(value) if value == 1 << 127 => i128::MAX - 2,
                Ok(_) => i128::MAX - 1,
                Err(_) => i128::MAX,
            },
        }
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_literal
    pub fn annotate_literal(&mut self, expression: NodeId) -> Res<()> {
        let dtype = if self.ast.is_string(expression) {
            DType::VARCHAR
        } else if self.ast.is_int(expression) {
            let text = self.ast.name(expression);
            let mut value = Self::int_of(text, false);
            // py: dialects/trino.py::Trino.int_literal_type
            let negated = self.ast[expression]
                .parent
                .is_some_and(|p| self.ast.is(p, Kind::Neg));
            if self.dialect.data.class_name == "Trino" && negated {
                value = value.saturating_sub(1);
            }
            self.integer_type_for_value(value)
        } else {
            DType::DOUBLE
        };
        self.set_type(expression, dtype)?;
        self.set_meta(expression, "nonnull", true);
        Ok(())
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_by_args
    pub fn annotate_by_args(
        &mut self,
        expression: NodeId,
        args: &[&str],
        promote: bool,
        array: bool,
    ) -> Res<()> {
        let mut nodes = Vec::new();
        for key in args {
            match self.ast.get(expression, key) {
                Value::Node(node) => nodes.push(*node),
                Value::List(items) => nodes.extend(items.iter().filter_map(Value::as_node)),
                _ => {}
            }
        }
        self.annotate_by_nodes(expression, &nodes, promote, array)
    }

    pub fn annotate_by_nodes(
        &mut self,
        expression: NodeId,
        nodes: &[NodeId],
        promote: bool,
        array: bool,
    ) -> Res<()> {
        let mut literal_type = None;
        let mut non_literal_type = None;
        let mut nested_type: Option<NodeId> = None;
        for &expr in nodes {
            let Some(expr_type) = self
                .ty(expr)
                .filter(|&t| !self.is_type(t, &[DType::UNKNOWN]))
            else {
                return self.set_type(expression, DType::UNKNOWN);
            };
            if let Some(nested) = nested_type {
                if self.is_type(nested, &[DType::ARRAY])
                    && self
                        .type_arg(nested, 0)
                        .is_some_and(|e| self.is_type(e, &[DType::NULL]))
                    && self.is_type(expr_type, &[DType::ARRAY])
                    && self.type_arg(expr_type, 0).is_some()
                {
                    nested_type = Some(expr_type);
                }
                continue;
            }
            if self.ast.get(expr_type, "nested").truthy() {
                nested_type = Some(expr_type);
            } else {
                let is_literal = self.ast.is(expr, Kind::Literal);
                let slot = match is_literal {
                    true => literal_type,
                    false => non_literal_type,
                };
                let ty = Ty::N(expr_type);
                let ty = self.maybe_coerce(slot.unwrap_or(ty), ty);
                match is_literal {
                    true => literal_type = Some(ty),
                    false => non_literal_type = Some(ty),
                }
            }
        }
        let this_of = |ast: &Ast, ty: Ty| match ty {
            Ty::D(dtype) => Some(dtype),
            Ty::N(node) => ast.this(node).as_dtype(),
        };
        let result = if let Some(nested) = nested_type {
            Ty::N(nested)
        } else if let (Some(literal), Some(other)) = (literal_type, non_literal_type) {
            let pair = this_of(self.ast, literal).zip(this_of(self.ast, other));
            let same_family = pair.is_some_and(|(l, o)| {
                (is_integer_type(l) && is_integer_type(o)) || (is_real_type(l) && is_real_type(o))
            });
            match self.dialect.prioritize_non_literal_types && same_family {
                true => other,
                false => self.maybe_coerce(other, literal),
            }
        } else {
            let fallback = if array { DType::NULL } else { DType::UNKNOWN };
            literal_type.or(non_literal_type).unwrap_or(Ty::D(fallback))
        };
        self.set_type(expression, result)?;
        if promote {
            match this_of(self.ast, result) {
                Some(t) if is_integer_type(t) && t != DType::BIGNUM => {
                    self.set_type(expression, DType::BIGINT)?;
                }
                Some(t) if FLOAT_TYPES.contains(&t) => {
                    self.set_type(expression, DType::DOUBLE)?;
                }
                _ => {}
            }
        }
        if array
            && !self.is_type(expression, &[DType::UNKNOWN])
            && let Some(element) = self.ty(expression)
        {
            let array_type = self.nested(DType::ARRAY, vec![element]);
            self.set_type(expression, Ty::N(array_type))?;
        }
        Ok(())
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_timeunit
    pub fn annotate_timeunit(&mut self, expression: NodeId) -> Res<()> {
        let this = self.this(expression)?;
        let unit = self.ast.unit(expression);
        let ty = match self.dtype(this) {
            Some(t) if TEXT_TYPES.contains(&t) => Ty::D(coerce_date_literal(self.ast, this, unit)),
            Some(t) if TEMPORAL_TYPES.contains(&t) => {
                // py: optimizer/annotate_types.py::_coerce_date
                match t == DType::DATE && !is_date_unit(self.ast, unit) {
                    true => Ty::D(DType::DATETIME),
                    false => Ty::from(self.ty(this)),
                }
            }
            _ => Ty::D(DType::UNKNOWN),
        };
        self.set_type(expression, ty)
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_bracket
    pub fn annotate_bracket(&mut self, expression: NodeId) -> Res<()> {
        let first = self.expressions(expression).first().copied();
        let bracket_arg = self
            .ast
            .unnest(first.ok_or_else(|| missing("expressions"))?);
        let this = self.this(expression)?;
        let this_type = self.ty(this);
        if self.ast.is(bracket_arg, Kind::Slice) {
            return self.set_type(expression, Ty::from(this_type));
        }
        if let Some(t) = this_type.filter(|_| self.is_type(this, &[DType::ARRAY])) {
            let element = self.type_arg(t, 0);
            return self.set_type(expression, Ty::from(element));
        }
        if self.ast.is_any(this, &[Kind::Map, Kind::VarMap]) {
            let keys = self.ast.map_items(this, "keys").map_err(expr_error)?;
            let index = keys
                .iter()
                .position(|k| k.as_node().is_some_and(|k| self.ast.eq(k, bracket_arg)));
            if let Some(index) = index {
                let values = self.ast.map_items(this, "values").map_err(expr_error)?;
                let value = values.get(index).and_then(Value::as_node);
                let ty = value.and_then(|value| self.ty(value));
                return self.set_type(expression, Ty::from(ty));
            }
        }
        if self.is_type(this, &[DType::MAP]) {
            let value = this_type.and_then(|t| self.type_arg(t, 1));
            return self.set_type(expression, Ty::from(value));
        }
        let Some(this_type) = this_type.filter(|_| self.is_type(this, &[DType::STRUCT])) else {
            return self.set_type(expression, DType::UNKNOWN);
        };
        let key = self.ast.unwrap_text_casts(bracket_arg);
        if self.ast.is_string(key) {
            let name = self.field_name(self.ast.name(key).to_owned());
            let mut kind = None;
            for field in self.expressions(this_type) {
                if self.ast.is(field, Kind::ColumnDef)
                    && self.field_name(self.ast.name(field).to_owned()) == name
                {
                    kind = self.ast.child(field, "kind");
                    break;
                }
            }
            return self.set_type(expression, Ty::from(kind));
        }
        if self.ast.is_int(bracket_arg) {
            let mut at = bracket_arg;
            let mut negated = false;
            while self.ast.is(at, Kind::Neg) {
                negated = !negated;
                at = self.this(at)?;
            }
            let offset = match self.ast.index_offset(expression) {
                Value::Int(offset) => i128::from(offset),
                // `True` is 1
                Value::Bool(offset) => i128::from(offset),
                _ => 0,
            };
            let index = Self::int_of(self.ast.name(at), negated).saturating_sub(offset);
            let fields = self.expressions(this_type);
            let field = usize::try_from(index)
                .ok()
                .and_then(|index| fields.get(index).copied());
            let ty = field.and_then(|field| match self.ast.is(field, Kind::ColumnDef) {
                true => self.ast.child(field, "kind"),
                false => Some(field),
            });
            return self.set_type(expression, Ty::from(ty));
        }
        self.set_type(expression, DType::UNKNOWN)
    }

    fn field_name(&mut self, name: String) -> String {
        let identifier = self.ast.identifier(&name, Some(true));
        normalize_identifier(self.ast, identifier, &self.dialect);
        self.ast.name(identifier).to_owned()
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_div
    pub fn annotate_div(&mut self, expression: NodeId, coerce_integer_operands: bool) -> Res<()> {
        let (Some(left), Some(right)) = self.operands(expression) else {
            return Err(missing("operands"));
        };
        let kind = |this: &Self, node| match this.ty(node) {
            Some(t) => this.dtype(t),
            None => Some(DType::UNKNOWN),
        };
        let (left_type, right_type) = (kind(self, left), kind(self, right));
        let both = |f: fn(DType) -> bool| left_type.is_some_and(f) && right_type.is_some_and(f);
        let ty = |this: &Self, node| Ty::from(this.ty(node));
        let (l, r) = (
            left_type.map_or_else(|| ty(self, left), Ty::D),
            right_type.map_or_else(|| ty(self, right), Ty::D),
        );
        if self.ast.get(expression, "typed").truthy() && both(is_integer_type) {
            let dtype = match coerce_integer_operands {
                true => self.maybe_coerce(l, r),
                false => Ty::D(DType::BIGINT),
            };
            return self.set_type(expression, dtype);
        }
        if self.dialect.prioritize_non_literal_types
            && both(is_real_type)
            && self.is_div_literal_operand(left) != self.is_div_literal_operand(right)
        {
            let dtype = if self.is_div_literal_operand(left) {
                r
            } else {
                l
            };
            return self.set_type(expression, dtype);
        }
        let dtype = self.maybe_coerce(l, r);
        self.set_type(expression, dtype)?;
        if let Some(t) = self.ty(expression)
            && !self.ast.this(t).as_dtype().is_some_and(is_real_type)
        {
            let dtype = self.maybe_coerce(Ty::N(t), Ty::D(DType::DOUBLE));
            self.set_type(expression, dtype)?;
        }
        Ok(())
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_dot
    pub fn annotate_dot(&mut self, expression: NodeId) -> Res<()> {
        self.set_type(expression, DType::UNKNOWN)?;
        let member = self.arg(expression, "expression")?;
        if self.ast.is(member, Kind::Anonymous) {
            let ty = Ty::from(self.ty(member));
            return self.set_type(expression, ty);
        }
        let this = self.this(expression)?;
        if let Some(this_type) = self.ty(this)
            && self.is_type(this_type, &[DType::STRUCT])
        {
            let name = self.ast.name(member).to_owned();
            for field in self.expressions(this_type) {
                if self.ast.name(field) == name {
                    let kind = self.ast.child(field, "kind");
                    return self.set_type(expression, Ty::from(kind));
                }
            }
        }
        Ok(())
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_explode
    pub fn annotate_explode(&mut self, expression: NodeId) -> Res<()> {
        let this = self.this(expression)?;
        let element = self.element_type_or_none(this);
        self.set_type(expression, Ty::from(element))
    }

    fn element_type_or_none(&self, expression: NodeId) -> Option<NodeId> {
        let data_type = self.ty(expression)?;
        self.is_type(data_type, &[DType::ARRAY])
            .then(|| self.type_arg(data_type, 0))
            .flatten()
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_unnest
    pub fn annotate_unnest(&mut self, expression: NodeId) -> Res<()> {
        let child = self.expressions(expression).first().copied();
        let element = child.and_then(|child| self.element_type_or_none(child));
        self.set_type(expression, Ty::from(element))
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_subquery
    pub fn annotate_subquery(&mut self, expression: NodeId) -> Res<()> {
        let query = self.ast.unnest(expression);
        if self.ast.is(query, Kind::Query) {
            if self.ast.text(query, "kind") == "STRUCT" {
                let query_type = self.ast[query].meta.get("query_type").as_node();
                return self.set_type(expression, Ty::from(query_type));
            }
            let selects = self.ast.selects(query).map_err(expr_error)?;
            if let [only] = selects[..] {
                let ty = Ty::from(self.ty(only));
                return self.set_type(expression, ty);
            }
        }
        self.set_type(expression, DType::UNKNOWN)
    }

    /// The type of one field of a struct; `None` when it cannot be known.
    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_struct_value
    fn annotate_struct_value(&mut self, expression: NodeId) -> Option<NodeId> {
        let mut this = None;
        let mut kind = self.ty(expression);
        let value = self.ast.child(expression, "expression");
        if let Some(alias) = self.ast.child(expression, "alias") {
            this = Some(self.ast.copy(alias));
        } else if self.ast.is(expression, Kind::Dot) {
            if let Some(value) = value.filter(|&v| self.ast.is(v, Kind::Identifier)) {
                this = Some(self.ast.copy(value));
            }
        } else if let Some(value) = value {
            this = self.ast.child(expression, "this").map(|t| self.ast.copy(t));
            kind = self.ty(value);
        } else if self.ast.is(expression, Kind::Column) {
            this = self.ast.child(expression, "this").map(|t| self.ast.copy(t));
        }
        if kind.is_some_and(|kind| self.is_type(kind, &[DType::UNKNOWN])) {
            return None;
        }
        match this {
            Some(this) => {
                let mut args = vec![("this", Value::Node(this))];
                args.extend(kind.map(|kind| ("kind", Value::Node(kind))));
                Some(self.ast.create(Kind::ColumnDef, args))
            }
            None => kind,
        }
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_struct
    pub fn annotate_struct(&mut self, expression: NodeId) -> Res<()> {
        let mut fields = Vec::new();
        for expr in self.expressions(expression) {
            let Some(field) = self.annotate_struct_value(expr) else {
                return self.set_type(expression, DType::UNKNOWN);
            };
            fields.push(field);
        }
        let struct_type = self.nested(DType::STRUCT, fields);
        self.set_type(expression, Ty::N(struct_type))
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_map
    pub fn annotate_map(&mut self, expression: NodeId) -> Res<()> {
        let keys = self.ast.child(expression, "keys");
        let values = self.ast.child(expression, "values");
        let map_type = self.ast.data_type(DType::MAP);
        if let (Some(keys), Some(values)) = (keys, values)
            && self.ast.is(keys, Kind::Array)
            && self.ast.is(values, Kind::Array)
        {
            let element = |this: &Self, array| {
                let element = this.ty(array).and_then(|t| this.type_arg(t, 0));
                element.filter(|&e| !this.is_type(e, &[DType::UNKNOWN]))
            };
            let (Some(key), Some(value)) = (element(self, keys), element(self, values)) else {
                return self.set_type(expression, DType::UNKNOWN);
            };
            self.ast
                .set(map_type, "expressions", Value::from(vec![key, value]));
            self.ast.set(map_type, "nested", true);
        }
        self.set_type(expression, Ty::N(map_type))
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_to_map
    pub fn annotate_to_map(&mut self, expression: NodeId) -> Res<()> {
        let map_type = self.ast.data_type(DType::MAP);
        let arg = self.this(expression)?;
        if let Some(t) = self.ty(arg).filter(|_| self.is_type(arg, &[DType::STRUCT])) {
            // The first field counts whether typed or not
            if let Some(column) = self.expressions(t).first().copied() {
                let key = self.ast.data_type(DType::VARCHAR);
                let kind = self.ast.child(column, "kind");
                let types = vec![key.into(), kind.map_or(Value::None, Value::Node)];
                self.ast.set(map_type, "expressions", Value::List(types));
                self.ast.set(map_type, "nested", true);
            }
        }
        self.set_type(expression, Ty::N(map_type))
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_extract
    pub fn annotate_extract(&mut self, expression: NodeId) -> Res<()> {
        let dtype = match self.ast.name(expression) {
            "TIME" => DType::TIME,
            "DATE" => DType::DATE,
            "DATETIME" => DType::DATETIME,
            part if BIGINT_EXTRACT_DATE_PARTS.contains(&part) => DType::BIGINT,
            _ => DType::INT,
        };
        self.set_type(expression, dtype)
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_within_group
    pub fn annotate_within_group(&mut self, expression: NodeId) -> Res<()> {
        let this = self.this(expression)?;
        if self.ast.is(this, Kind::PercentileDisc) {
            let order = self.ast.child(expression, "expression");
            let first = order.and_then(|order| self.expressions(order).first().copied());
            let ty = match first {
                Some(first) => Ty::from(self.ty(self.this(first)?)),
                None => Ty::D(DType::UNKNOWN),
            };
            return self.set_type(expression, ty);
        }
        self.annotate_by_args(expression, &["this"], false, false)
    }

    // py: optimizer/annotate_types.py::TypeAnnotator._annotate_by_array_element
    pub fn annotate_by_array_element(&mut self, expression: NodeId) -> Res<()> {
        let array = self.this(expression)?;
        let element = self.element_type(array, DType::ARRAY, 0);
        self.set_type(expression, element)
    }
}
