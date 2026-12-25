//! Deeply nested input must end in a result or an error, never in a native stack overflow.

use ferrosql_core::dialects::Dialect;
use ferrosql_core::generator::GeneratorOptions;
use ferrosql_core::parser::ParserOptions;

fn transpile(sql: &str) -> Result<String, String> {
    let dialect = Dialect::get_or_raise("").map_err(|error| error.to_string())?;
    let (mut ast, root) = dialect
        .parse_one(sql, ParserOptions::default())
        .map_err(|error| error.to_string())?;
    let copy = ast.copy(root);
    assert!(ast.eq(root, copy));
    ast.hash(copy);
    dialect
        .generate(&mut ast, root, GeneratorOptions::default())
        .map_err(|error| error.to_string())
}

fn nested(open: &str, inner: &str, close: &str, levels: usize) -> String {
    format!(
        "SELECT {}{inner}{}",
        open.repeat(levels),
        close.repeat(levels)
    )
}

#[test]
fn deep_nesting_on_a_small_stack() {
    let cases = [
        ("(", "1", ")"),
        ("CASE WHEN 1 THEN ", "1", " END"),
        ("NOT ", "x", ""),
        ("- ", "x", ""),
        ("f(", "1", ")"),
        ("[", "1", "]"),
        ("(SELECT ", "1", ")"),
    ];
    let run = move || {
        for (open, inner, close) in cases {
            // sqlglot's deepest is about 330 levels; every case here must still parse at 300.
            let result = transpile(&nested(open, inner, close, 300));
            assert!(result.is_ok(), "{open}: {result:?}");
            let error = transpile(&nested(open, inner, close, 5_000)).unwrap_err();
            assert!(
                error.to_lowercase().contains("recursion"),
                "{open}: {error}"
            );
        }
        let open = "ARRAY<".repeat(5_000);
        let close = ">".repeat(5_000);
        assert!(transpile(&format!("SELECT CAST(1 AS {open}INT{close})")).is_err());
        let chain = vec!["x"; 5_000].join(" AND ");
        assert!(transpile(&format!("SELECT {chain}")).is_ok());
    };
    let thread = std::thread::Builder::new().stack_size(256 * 1024);
    thread.spawn(run).expect("spawn").join().expect("no panic");
}

#[test]
fn huge_exponents_are_an_error() {
    let hive = Dialect::get_or_raise("hive").expect("hive");
    for literal in ["1e-9223372036854775808BD", "1.5e99999999999999999999BD"] {
        let parsed = hive.parse_one(&format!("SELECT {literal}"), ParserOptions::default());
        assert!(parsed.is_err(), "{literal}");
    }
}

/// No single frame may come near the stack's red zone, which growing cannot help with.
#[test]
fn a_first_parse_fits_a_tiny_stack() {
    let run = || {
        for dialect in ["", "bigquery", "snowflake", "hive"] {
            let dialect = Dialect::get_or_raise(dialect).expect("dialect");
            let parsed = dialect.parse_one("SELECT a FROM t", ParserOptions::default());
            assert!(parsed.is_ok(), "{:?}", parsed.err());
        }
    };
    let thread = std::thread::Builder::new().stack_size(128 * 1024);
    thread.spawn(run).expect("spawn").join().expect("no panic");
}
