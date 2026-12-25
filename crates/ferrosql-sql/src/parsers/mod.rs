//! Dialect parsers, one file per file of `sqlglot/parsers`. A class file exports a
//! [`ParserPort`]: the functions behind the `Entry::Ported(class)` entries of the generated
//! tables, and the methods the class overrides.

use crate::ast::Value;
use crate::ast::{Kind, NodeId};
use crate::dialects::{Entry, ParserClass};
use crate::errors::SqlglotError;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::{Token, TokenType};

/// `lambda self: ...`.
pub type ParseFn = fn(&mut Parser) -> Res;
/// `lambda self, token: ...`.
pub type TokenFn = fn(&mut Parser, &Token) -> Res;
/// A `FUNCTIONS` builder. The caller validates what it returns.
pub type FunctionFn = fn(&mut Parser, Vec<NodeId>) -> Res<NodeId>;
/// `lambda self, this: ...` of `RANGE_PARSERS`.
pub type RangeFn = fn(&mut Parser, Option<NodeId>) -> Res;
/// `QUERY_MODIFIER_PARSERS`: the argument name and its value.
pub type ModifierFn = fn(&mut Parser) -> Res<(&'static str, crate::ast::Value)>;
/// `lambda self, this, field: ...` of `COLUMN_OPERATORS`.
pub type ColumnOperatorFn = fn(&mut Parser, Option<NodeId>, Option<NodeId>) -> Res;
/// `lambda self, expressions: ...` of `LAMBDAS`.
pub type LambdaFn = fn(&mut Parser, Vec<NodeId>) -> Res;

/// The tables, to say which entry is missing.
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

/// `str(int(digits, 16))`, for any size; `None` where `int` raises.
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

/// `entry` of `table` under `key` has no port.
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

/// The callable behind `entry`, from the port of the class which wrote it.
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

/// An entry matched by name where it is run: an error unless `known` to the code about to run it.
pub fn listed(table: &str, name: &str, known: bool) -> Result<(), SqlglotError> {
    let missing = || crate::not_ported(&format!("parser.py::Parser.{table}[{name}]"));
    known.then_some(()).ok_or_else(missing)
}

/// What the Rust file of one parser class provides.
pub struct ParserPort {
    /// The overridden methods, of those `ParserClass::overrides` lists, that the class has.
    pub ported: &'static [&'static str],
    /// The methods the class overrides, set on top of its bases'.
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
        $(pub mod $module;)*

        /// The port of a class; `Root` is `parser.py` itself.
        pub fn port(class: ParserClass) -> &'static ParserPort {
            match class {
                ParserClass::Root => &crate::parser::port::PORT,
                $($(ParserClass::$class => &$module::$port,)+)*
            }
        }
    };
}

classes! {
    athena: AthenaTrino => ATHENA_TRINO, Athena => ATHENA;
    base: Base => PORT;
    bigquery: BigQuery => PORT;
    clickhouse: ClickHouse => PORT;
    databricks: Databricks => PORT;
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

/// `seq_get(args, index)`.
pub(super) fn arg(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

// py: parsers/spark.py::SparkParser._parse_substring
pub(super) fn parse_substring(p: &mut Parser) -> Res {
    let result = p.parse_substring_base()?;
    if let Some(node) = result {
        p.ast.set(node, "zero_start", true);
    }
    Ok(result)
}
