// ANCHOR: main
use std::error::Error;
use std::sync::Arc;

use ferrosql::ast::{Kind, NodeId};
use ferrosql::dialects::Dialect;
use ferrosql::errors::SqlglotError;
use ferrosql::generator::{Generator, Sql};
use ferrosql::overrides::Overrides;
use ferrosql::parser::Parser;

/// What a Python subclass would put in `Generator.TRANSFORMS`
#[derive(Debug)]
struct MyDistinct;

impl Overrides for MyDistinct {
    fn transform(&self, generator: &mut Generator, id: NodeId) -> Option<Sql> {
        (generator.ast[id].kind == Kind::ApproxDistinct).then(|| {
            let this = generator.ast.get(id, "this").clone();
            generator.func("MY_DISTINCT", &[this])
        })
    }

    // Nothing else is overridden
    fn method(&self, _: &mut Generator, _: NodeId) -> Option<Sql> {
        None
    }

    fn has_function(&self, _: &str) -> bool {
        false
    }

    // Only called for names that `has_function` claims
    fn function(&self, _: &mut Parser, name: &str, _: &[NodeId]) -> Result<NodeId, SqlglotError> {
        Err(SqlglotError::Value(format!("no function {name}")))
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let duckdb = Dialect::get_or_raise("duckdb")?;
    let mut custom = duckdb.clone();
    custom.user = Some(Arc::new(MyDistinct));

    // `transpile` takes names only, so parse and generate with the dialect itself
    let (mut ast, root) =
        duckdb.parse_one("SELECT APPROX_DISTINCT(b) FROM t", Default::default())?;
    let sql = custom.generate(&mut ast, root, Default::default())?;
    assert_eq!(sql, "SELECT MY_DISTINCT(b) FROM t");
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
