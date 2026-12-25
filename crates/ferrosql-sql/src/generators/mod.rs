//! Dialect generators, one file per file of `sqlglot/generators`. A class file exports a
//! [`GeneratorPort`]: its `<key>_sql` methods, its `TRANSFORMS` functions and the slots it
//! overrides.

use crate::ast::{Kind, NodeId};
use crate::dialects::GeneratorClass;
use crate::errors::SqlglotError;
use crate::generator::{GeneratorHooks, SqlFn};

/// What the Rust file of one generator class provides.
pub struct GeneratorPort {
    /// The overridden methods, of those `GeneratorClass::overrides` lists, that the class has
    /// besides the `<key>_sql` ones `method` answers for.
    pub ported: &'static [&'static str],
    /// The overridden methods that are not reached through a node kind.
    pub hooks: fn(&mut GeneratorHooks),
    /// The `<key>_sql` methods the class defines.
    pub method: fn(Kind) -> Option<SqlFn>,
    /// The `TRANSFORMS` entries behind `Entry::Ported(class)`.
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

/// The operand of an `exp.cast` in a generator: `maybe_parse(None)` is a `ParseError`.
pub(crate) fn operand(node: Option<NodeId>) -> Result<NodeId, SqlglotError> {
    node.ok_or_else(|| SqlglotError::parse("SQL cannot be None".to_owned()))
}

macro_rules! classes {
    ($($module:ident: $($class:ident => $port:ident),+;)*) => {
        $(pub mod $module;)*

        /// The port of a class; `Root` is `generator.py` itself.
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

#[cfg(test)]
mod tests {
    use super::port;
    use crate::ast::KIND_INFO;
    use crate::dialects::{DIALECTS, Entry, GeneratorClass};

    /// A dialect's tables answer only for what the class data declares: no arm is unreachable.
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
