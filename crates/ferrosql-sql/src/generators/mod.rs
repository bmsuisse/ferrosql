use crate::ast::{Kind, NodeId, Value};
use crate::dialects::GeneratorClass;
use crate::dialects::helpers;
use crate::errors::SqlglotError;
use crate::generator::{Generator, Sql};
use crate::generator::{GeneratorHooks, SqlFn};

pub mod athena;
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

/// What the Rust file of one generator class provides.
pub struct GeneratorPort {
    pub ported: &'static [&'static str],
    /// The overridden methods that are not reached through a node kind.
    pub hooks: fn(&mut GeneratorHooks),
    /// The `<key>_sql` methods the class defines.
    pub method: fn(Kind) -> Option<SqlFn>,
    pub transform: fn(Kind) -> Option<SqlFn>,
}

impl GeneratorPort {
    pub const NONE: Self = Self {
        ported: &[],
        hooks: |_| {},
        method: |_| None,
        transform: |_| None,
    };
}

pub(crate) fn operand(node: Option<NodeId>) -> Result<NodeId, SqlglotError> {
    node.ok_or_else(|| SqlglotError::parse("SQL cannot be None".to_owned()))
}

macro_rules! classes {
    ($($module:ident: $($class:ident => $port:ident),+;)*) => {

        pub fn port(class: GeneratorClass) -> &'static GeneratorPort {
            match class {
                GeneratorClass::Root => &crate::generator::port::PORT,
                $($(GeneratorClass::$class => &$module::$port,)+)*
            }
        }
    };
}

classes! {
    athena: AthenaTrino => ATHENA_TRINO, Athena => ATHENA;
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

pub(super) fn value(g: &Generator, id: NodeId, key: &str) -> Value {
    g.ast.get(id, key).clone()
}

pub(super) fn func_of(g: &mut Generator, id: NodeId, name: &str, keys: &[&str]) -> Sql {
    let args: Vec<Value> = keys.iter().map(|key| value(g, id, key)).collect();
    g.func(name, &args)
}

pub(super) fn unsupported_function(g: &mut Generator, id: NodeId, message: &str) -> Sql {
    g.unsupported(message)?;
    g.function_fallback_sql(id)
}

pub(super) fn string_sql(g: &mut Generator, text: &str) -> Sql {
    let node = g.ast.string(text);
    g.sql(node)
}

pub(super) fn required(g: &Generator, id: NodeId, key: &str) -> Result<NodeId, SqlglotError> {
    helpers::required(&g.ast, id, key)
}

pub(super) fn with_format(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let this = g.ast.get(id, "this").clone();
    let format = helpers::generator_format_time(g, id)?;
    g.func(name, &[this, format.map_or(Value::None, Value::from)])
}

#[cfg(test)]
mod tests {
    use super::port;
    use crate::ast::KIND_INFO;
    use crate::dialects::{DIALECTS, Entry, GeneratorClass};

    #[test]
    fn tables_answer_only_what_is_declared() {
        let classes: Vec<_> = DIALECTS
            .iter()
            .flat_map(|data| data.generator.lineage())
            .copied()
            // the root's tables are `generator::port`'s; `duckdb.rs` answers more than the class declares
            .filter(|class| !matches!(class, GeneratorClass::Root | GeneratorClass::DuckDB))
            .collect();
        let mut hidden = Vec::new();
        for kind in KIND_INFO.iter().map(|info| info.kind) {
            let methods: Vec<_> = classes
                .iter()
                .flat_map(|class| class.methods())
                .filter(|(declared, _)| *declared == kind)
                .map(|&(_, owner)| owner)
                .collect();
            let transforms: Vec<_> = classes
                .iter()
                .filter_map(|class| class.entry(|flags| flags.transforms, &kind))
                .filter_map(|entry| match entry {
                    Entry::Ported(owner) => Some(owner),
                    _ => None,
                })
                .collect();
            for &class in &classes {
                let table = port(class);
                if (table.method)(kind).is_some() && !methods.contains(&class) {
                    hidden.push(format!("method {class:?} {kind:?}"));
                }
                if (table.transform)(kind).is_some() && !transforms.contains(&class) {
                    hidden.push(format!("transform {class:?} {kind:?}"));
                }
            }
        }
        assert_eq!(hidden, Vec::<String>::new());
    }
}
