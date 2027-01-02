use ferrosql::dialects::Dialect;
use ferrosql::format::{Options as FormatOptions, format_sql};
use ferrosql::lineage::{Options as LineageOptions, lineage};
use ferrosql::optimizer::schema::{Mapping, MappingSchema};
use ferrosql::optimizer::{Options as OptimizeOptions, optimize};
use ferrosql::template::Param;
use ferrosql::transpile;

#[test]
fn datafusion_public_rust_api() -> Result<(), Box<dyn std::error::Error>> {
    let df = Dialect::get_or_raise("datafusion")?;
    assert_eq!(df.data.name, "datafusion");
    assert_eq!(df.data.class_name, "DataFusion");

    let xpile =
        |sql, read, write| transpile(sql, read, write, Default::default(), Default::default());

    // Bitwise XOR uses `^` while exponentiation uses `POWER()`.
    assert_eq!(
        xpile("SELECT 5 # 3", "postgres", "datafusion")?,
        vec!["SELECT 5 ^ 3"]
    );
    assert_eq!(
        xpile("SELECT 5 ^ 3", "datafusion", "postgres")?,
        vec!["SELECT 5 # 3"]
    );
    assert_eq!(
        xpile("SELECT 2 ^ 3", "postgres", "datafusion")?,
        vec!["SELECT POWER(2, 3)"]
    );
    assert_eq!(
        xpile("SELECT COUNT_IF(x > 0) FROM t", "databricks", "datafusion")?,
        vec!["SELECT COUNT(*) FILTER(WHERE x > 0) FROM t"]
    );
    assert_eq!(
        xpile("SELECT STRUCT(1 AS a, 'x' AS b)", "bigquery", "datafusion")?,
        vec!["SELECT NAMED_STRUCT('a', 1, 'b', 'x')"]
    );
    assert_eq!(
        xpile("SELECT MAKE_ARRAY(1, 2, 3)", "datafusion", "duckdb")?,
        vec!["SELECT [1, 2, 3]"]
    );

    // Format round-trip
    let formatted = format_sql(
        "select id, count_if(amount > 0) from orders group by id",
        &df,
        &FormatOptions::default(),
    )?;
    assert!(formatted.sql.contains("orders"));

    // Parse -> optimize -> generate
    let tables = Mapping::from_iter([(
        "orders",
        Mapping::from_iter([("id", "INT".into()), ("amount", "DOUBLE".into())]),
    )]);
    let mut schema = MappingSchema::from_mapping(tables, df.clone(), true)?;
    let (mut ast, root) = df.parse_one(
        "SELECT id, amount FROM orders WHERE amount > 0",
        Default::default(),
    )?;
    let opt = optimize(&mut ast, root, &df, &mut schema, OptimizeOptions::default())?;
    let opt_sql = df.generate(&mut ast, opt, Default::default())?;
    assert!(opt_sql.contains("\"orders\".\"id\""));

    // Column lineage
    let mut empty_schema = MappingSchema::empty(df.clone())?;
    let graph = lineage(
        Some("total"),
        "SELECT SUM(amount) AS total FROM orders",
        &mut empty_schema,
        &df,
        LineageOptions::default(),
    )?;
    let (_, lin_root) = graph.roots[0];
    let names: Vec<_> = graph
        .walk(lin_root)
        .into_iter()
        .map(|node| graph.nodes[node].name.as_str())
        .collect();
    assert_eq!(names, ["total", "orders.amount"]);
    Ok(())
}

#[test]
#[cfg(feature = "macros")]
fn datafusion_template_bind() -> Result<(), Box<dyn std::error::Error>> {
    let bound = ferrosql::bind!(
        "datafusion",
        "SELECT * FROM orders WHERE status = {status} AND amount >= {min_amt}",
        status = "paid",
        min_amt = 10_i64,
    )?;
    assert_eq!(
        bound.sql,
        "SELECT * FROM orders WHERE status = $1 AND amount >= $2"
    );
    assert_eq!(
        bound.params,
        vec![
            Param::Str("paid".to_owned()),
            Param::Number("10".to_owned())
        ]
    );
    Ok(())
}
