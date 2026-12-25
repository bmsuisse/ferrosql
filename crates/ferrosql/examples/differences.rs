// ANCHOR: main
use std::error::Error;

use ferrosql::dialects::Dialect;

fn main() -> Result<(), Box<dyn Error>> {
    // A tokenizer change that would alter how the generator quotes or escapes is not ported
    let duckdb = Dialect::get_or_raise("duckdb")?;
    let mut tables = duckdb.tokenizer_config()?.clone();
    tables.quotes = vec![("|".into(), "|".into())];
    let error = duckdb.with_tokenizer(tables).err().ok_or("no error")?;
    assert!(error.to_string().contains("Tokenizer.QUOTES"));

    // A custom dialect has no name to look it up by
    let error = Dialect::get_or_raise("mytokenizer")
        .err()
        .ok_or("no error")?;
    assert!(error.to_string().contains("Unknown dialect"));
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
