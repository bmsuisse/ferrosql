// ANCHOR: main
use std::error::Error;

use ferrosql::dialects::Dialect;
use ferrosql::format::{Comma, KeywordCase, Options, Reason, format_sql};

fn main() -> Result<(), Box<dyn Error>> {
    let dialect = Dialect::get_or_raise("databricks")?;
    let sql = "select c.name, -- as billed
  nvl(sum(o.amount),0) total from customers c left join orders o on o.customer_id=c.id group by all";

    let found = format_sql(sql, &dialect, &Options::default())?;
    assert_eq!(
        found.sql,
        "select
  c.name, -- as billed
  nvl(sum(o.amount), 0) total
from customers c
left join orders o on o.customer_id = c.id
group by all"
    );
    assert!(found.unchanged.is_empty());

    let options = Options {
        keyword_case: KeywordCase::Upper,
        comma: Comma::Leading,
        ..Options::default()
    };
    let found = format_sql("select a, -- x\nb from t", &dialect, &options)?;
    assert_eq!(found.sql, "SELECT\n  a -- x\n  , b\nFROM t");

    // shandy-sqlfmt compatible preset (indent=4, width=88, keyword_case=Lower)
    let found = format_sql(
        "SELECT COUNT(*) FROM t  -- total",
        &dialect,
        &Options::sqlfmt(),
    )?;
    assert_eq!(found.sql, "select count(*) from t  -- total");

    // What cannot be formatted safely stays as it is
    let found = format_sql("select  1; select  (;", &dialect, &Options::default())?;
    assert_eq!(found.sql, "select 1;\nselect  (;");
    assert_eq!(found.unchanged[0].reason, Reason::Parse);
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
