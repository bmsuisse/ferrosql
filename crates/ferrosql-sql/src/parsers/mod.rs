//! One module per dialect parser; each exports a [`ParserPort`].

use crate::ast::Value;
use crate::ast::{Kind, NodeId};
use crate::dialects::{Entry, ParserClass, helpers};
use crate::errors::SqlglotError;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::{Token, TokenType};

pub type ParseFn = fn(&mut Parser) -> Res;
pub type TokenFn = fn(&mut Parser, &Token) -> Res;
/// Builds a function node; the caller validates the result.
pub type FunctionFn = fn(&mut Parser, Vec<NodeId>) -> Res<NodeId>;
pub type RangeFn = fn(&mut Parser, Option<NodeId>) -> Res;
pub type ModifierFn = fn(&mut Parser) -> Res<(&'static str, crate::ast::Value)>;
pub type ColumnOperatorFn = fn(&mut Parser, Option<NodeId>, Option<NodeId>) -> Res;
pub type LambdaFn = fn(&mut Parser, Vec<NodeId>) -> Res;

#[derive(Clone, Copy, Debug)]
pub enum Table {
    Statement,
    Expression,
    Unary,
    Placeholder,
    NoParenFunction,
    FunctionParser,
    Primary,
    String,
    Numeric,
    Function,
    Range,
    QueryModifier,
    ColumnOperator,
    Lambda,
    Property,
    Constraint,
    Alter,
    AlterAlter,
}

#[derive(Clone, Copy, Debug)]
pub enum Key<'a> {
    Str(&'a str),
    Token(TokenType),
    Kind(Kind),
}

/// Hex digits to a decimal string of any size; `None` for invalid or empty input.
pub(crate) fn hex_to_decimal(digits: &str) -> Option<String> {
    let mut decimal = vec![0_u32];
    for c in digits.chars() {
        let mut carry = c.to_digit(16)?;
        for d in &mut decimal {
            let value = *d * 16 + carry;
            (*d, carry) = (value % 10, value / 10);
        }
        while carry > 0 {
            decimal.push(carry % 10);
            carry /= 10;
        }
    }
    let text = decimal
        .iter()
        .rev()
        .filter_map(|&d| char::from_digit(d, 10));
    (!digits.is_empty()).then(|| text.collect())
}

pub fn not_ported(table: Table, key: Key, entry: Option<Entry<ParserClass>>) -> SqlglotError {
    let key = match key {
        Key::Str(name) => name.to_owned(),
        Key::Token(token) => format!("{token:?}"),
        Key::Kind(kind) => kind.info().name.to_owned(),
    };
    let owner = match entry {
        Some(Entry::Ported(class)) => format!(" of {class:?}Parser"),
        _ => String::new(),
    };
    crate::not_ported(&format!("parser table {table:?}[{key}]{owner}"))
}

/// The callable behind `entry`, from the class which registered it.
pub fn ported<F>(
    entry: Option<Entry<ParserClass>>,
    table: Table,
    key: Key,
    find: impl FnOnce(&'static ParserPort) -> Option<F>,
) -> Result<F, SqlglotError> {
    let found = match entry {
        Some(Entry::Ported(class)) => find(port(class)),
        _ => None,
    };
    found.ok_or_else(|| not_ported(table, key, entry))
}

/// Errors unless `known`; the check runs where the entry is used.
pub fn listed(table: &str, name: &str, known: bool) -> Result<(), SqlglotError> {
    let missing = || crate::not_ported(&format!("parser.py::Parser.{table}[{name}]"));
    known.then_some(()).ok_or_else(missing)
}

/// What the Rust file of one parser class provides.
pub struct ParserPort {
    /// The overridden methods this class has, from `ParserClass::overrides`.
    pub ported: &'static [&'static str],
    /// Overrides, applied on top of the base classes'.
    pub hooks: fn(&mut ParserHooks),
    pub parser: fn(Table, Key) -> Option<ParseFn>,
    pub token: fn(Table, TokenType) -> Option<TokenFn>,
    pub function: fn(&str) -> Option<FunctionFn>,
    pub range: fn(TokenType) -> Option<RangeFn>,
    pub modifier: fn(TokenType) -> Option<ModifierFn>,
    pub column_operator: fn(TokenType) -> Option<ColumnOperatorFn>,
    pub lambda: fn(TokenType) -> Option<LambdaFn>,
}

impl ParserPort {
    pub const NONE: Self = Self {
        ported: &[],
        hooks: |_| {},
        parser: |_, _| None,
        token: |_, _| None,
        function: |_| None,
        range: |_| None,
        modifier: |_| None,
        column_operator: |_| None,
        lambda: |_| None,
    };
}

macro_rules! classes {
    ($($module:ident: $($class:ident => $port:ident),+;)*) => {

        /// The entries of a class; `Root` is the base parser.
        pub fn port(class: ParserClass) -> &'static ParserPort {
            match class {
                ParserClass::Root => &crate::parser::port::PORT,
                $($(ParserClass::$class => &$module::$port,)+)*
            }
        }
    };
}

/// A [`FunctionFn`] that places its arguments by position and sets the flags to true.
macro_rules! positional {
    ($kind:ident, [$($key:literal: $at:literal),*], [$($flag:literal),*]) => {
        |p, args| {
            Ok(p.ast.create(
                $crate::ast::Kind::$kind,
                [
                    $(($key, $crate::parsers::arg(&args, $at)),)*
                    $(($flag, $crate::ast::Value::Bool(true)),)*
                ],
            ))
        }
    };
}

pub mod athena;
pub mod base;
pub mod bigquery;
pub mod clickhouse;
pub mod databricks;
pub mod datafusion;
pub mod dax;
pub mod doris;
pub mod dremio;
pub mod drill;
pub mod druid;
pub mod duckdb;
pub mod dune;
pub mod exasol;
pub mod fabric;
pub mod hive;
pub mod materialize;
pub mod mysql;
pub mod oracle;
pub mod postgres;
pub mod presto;
pub mod prql;
pub mod redshift;
pub mod risingwave;
pub mod singlestore;
pub mod snowflake;
pub mod solr;
pub mod spark;
pub mod spark2;
pub mod sqlite;
pub mod starrocks;
pub mod tableau;
pub mod teradata;
pub mod trino;
pub mod tsql;

classes! {
    athena: AthenaTrino => ATHENA_TRINO, Athena => ATHENA;
    base: Base => PORT;
    bigquery: BigQuery => PORT;
    clickhouse: ClickHouse => PORT;
    databricks: Databricks => PORT;
    datafusion: DataFusion => PORT;
    dax: DAX => PORT;
    doris: Doris => PORT;
    dremio: Dremio => PORT;
    drill: Drill => PORT;
    druid: Druid => PORT;
    duckdb: DuckDB => PORT;
    dune: Dune => PORT;
    exasol: Exasol => PORT;
    fabric: Fabric => PORT;
    hive: Hive => PORT;
    materialize: Materialize => PORT;
    mysql: MySQL => PORT;
    oracle: Oracle => PORT;
    postgres: Postgres => PORT;
    presto: Presto => PORT;
    prql: PRQL => PORT;
    redshift: Redshift => PORT;
    risingwave: RisingWave => PORT;
    singlestore: SingleStore => PORT;
    snowflake: Snowflake => PORT;
    solr: Solr => PORT;
    spark: Spark => PORT;
    spark2: Spark2 => PORT;
    sqlite: SQLite => PORT;
    starrocks: StarRocks => PORT;
    tableau: Tableau => PORT;
    teradata: Teradata => PORT;
    trino: Trino => PORT;
    tsql: TSQL => PORT;
}

/// The argument at `index`; absent when out of range.
pub(super) fn arg(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

pub(super) fn from_args(p: &mut Parser, kind: Kind, args: Vec<NodeId>) -> NodeId {
    let args = args.into_iter().map(Value::Node).collect();
    p.ast.from_arg_list(kind, args)
}

/// A bare `month` stays the unit, as in sqlglot; any other column is read at run time.
pub(super) fn is_bare_unit(p: &Parser, unit: NodeId) -> bool {
    let name = p.ast.name(unit).to_uppercase();
    p.ast.child(unit, "table").is_none() && p.dialect.valid_interval_units.contains(&name.as_str())
}

/// `date_trunc(unit, t)` with a column as `unit` reads the column; a trunc node makes it a unit name.
pub(super) fn column_unit_trunc(p: &mut Parser, args: &[NodeId]) -> Option<NodeId> {
    let &[unit, _] = args else { return None };
    if !p.ast.is(unit, Kind::Column) {
        return None;
    }
    // a plural is a column: `date_trunc(days, t)`
    if is_bare_unit(p, unit) && !p.ast.name(unit).to_ascii_uppercase().ends_with('S') {
        return None;
    }
    Some(helpers::anonymous(
        &mut p.ast,
        "DATE_TRUNC",
        args.to_vec().into(),
    ))
}

pub(super) fn formatted_time(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    helpers::build_formatted_time(&mut p.ast, args, kind, &p.dialect, None)
}

pub(super) fn regexp_extract(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    helpers::build_regexp_extract(&mut p.ast, args, kind, &p.dialect)
}

pub(super) fn date_add(p: &mut Parser, args: &[NodeId], kind: Kind) -> Res<NodeId> {
    helpers::build_date_delta_with_interval(&mut p.ast, args, kind, Some("DAY"))
}

// py: parsers/spark.py::SparkParser._parse_substring
pub(super) fn parse_substring(p: &mut Parser) -> Res {
    let result = p.parse_substring_base()?;
    if let Some(node) = result {
        p.ast.set(node, "zero_start", true);
    }
    Ok(result)
}
