//! Replays results recorded from Python sqlglot by `tools/gen_expr_cases.py`.

mod expr_replay;

#[test]
fn expressions_match_recorded_python() {
    let custom = std::env::var("FERROSQL_EXPR_CASES").ok();
    let cases = match &custom {
        Some(path) => std::fs::read_to_string(path).expect("readable case file"),
        None => include_str!("data/expr_cases.tsv").to_owned(),
    };
    let mut count = 0;
    for line in cases.lines() {
        let (expected, case) = line.split_once('\t').expect("expected and case");
        assert_eq!(expr_replay::replay(case), expected, "case {case:?}");
        count += 1;
    }
    assert!(count > 0);
}
