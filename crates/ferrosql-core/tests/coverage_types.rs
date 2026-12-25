//! Public API of the trees that Python does not route through: accessors, errors and builders.

use std::error::Error as _;
use std::sync::Arc;

use ferrosql_core::ast::{Ast, DType, Host, Kind, NodeId, Subclass, Value};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::diff::{DiffError, DiffOptions, diff};
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::expressions::{ExprError, PyScalar};
use ferrosql_core::optimizer::annotate_types::TypeAnnotator;
use ferrosql_core::optimizer::canonicalize::canonicalize;
use ferrosql_core::optimizer::normalize::normalize;
use ferrosql_core::optimizer::schema::MappingSchema;
use ferrosql_core::{jsonpath, log, serde, trie};

fn parse(sql: &str) -> (Ast, NodeId) {
    let dialect = Dialect::get_or_raise("").expect("generic dialect");
    dialect.parse_one(sql, Default::default()).expect("parses")
}

fn node(ast: &mut Ast, kind: Kind, args: Vec<(&'static str, Value)>) -> NodeId {
    ast.create(kind, args)
}

fn list(ids: &[NodeId]) -> Value {
    Value::List(ids.iter().map(|&id| Value::Node(id)).collect())
}

#[test]
fn diff_errors() {
    let (mut ast, source) = parse("SELECT a");
    let target = ast.copy(source);
    let foreign = ast.parse_identifier("zz").expect("safe");
    let pair = [(source, foreign)];
    let found = diff(
        &mut ast,
        source,
        target,
        &pair,
        false,
        DiffOptions::default(),
    );
    let error = found.expect_err("the matched node is in no tree");
    assert!(matches!(error, DiffError::UnknownNode));
    assert!(error.source().is_none());
    assert!(!error.to_string().is_empty());

    let inner = SqlglotError::Value("boom".to_owned());
    let message = inner.to_string();
    let error = DiffError::from(inner);
    assert_eq!(error.to_string(), message);
    assert_eq!(error.source().map(ToString::to_string), Some(message));
}

#[test]
fn accessors_of_nodes_without_the_attribute() {
    let mut ast = Ast::new();
    let column = node(&mut ast, Kind::Column, vec![]);
    let null = node(&mut ast, Kind::Null, vec![]);
    assert_eq!(ast.parts(null), Err(ExprError::NoAttribute("parts")));
    assert_eq!(ast.selects(column), Err(ExprError::NoAttribute("selects")));
    let named = ast.named_selects(column);
    assert_eq!(named, Err(ExprError::NoAttribute("named_selects")));
    let selected = ast.query_select(column, &[null], true, false);
    assert_eq!(selected, Err(ExprError::NoAttribute("select")));
    let union = node(&mut ast, Kind::Union, vec![("this", column.into())]);
    assert_eq!(ast.selects(union), Ok(Vec::new()));
    let table = node(&mut ast, Kind::Table, vec![]);
    assert!(ast.table_to_column(table, true).is_err());

    let function = node(&mut ast, Kind::Anonymous, vec![("this", Value::from("f"))]);
    let db = ast.parse_identifier("d").expect("safe");
    let args = vec![("this", function.into()), ("db", db.into())];
    let table = node(&mut ast, Kind::Table, args);
    let found = ast.table_to_column(table, false).expect("a column");
    assert_eq!(found, function);

    let message = ExprError::NoAttribute("x").to_string();
    assert!(message.contains('x'));
    let converted = SqlglotError::from(ExprError::NeedsParser);
    assert!(matches!(converted, SqlglotError::Value(_)) || !converted.to_string().is_empty());
}

#[test]
fn python_values() {
    let mut ast = Ast::new();
    let empty = node(&mut ast, Kind::Boolean, vec![]);
    assert_eq!(ast.to_py(empty), Ok(PyScalar::None));
    let flags = [
        ("this", Value::Bool(true)),
        ("is_string", Value::Bool(false)),
    ];
    let number = node(&mut ast, Kind::Literal, flags.to_vec());
    assert_eq!(ast.to_py(number), Ok(PyScalar::Int("1".to_owned())));
    let flags = [
        ("this", Value::Bool(true)),
        ("is_string", Value::Bool(true)),
    ];
    let string = node(&mut ast, Kind::Literal, flags.to_vec());
    assert_eq!(ast.to_py(string), Ok(PyScalar::Bool(true)));

    let name = node(&mut ast, Kind::Column, vec![]);
    let same = ast.set_kwargs(name, &[("this", Value::from("a"))]);
    assert_eq!(ast.get(same, "this"), &Value::from("a"));
    let phrase = node(&mut ast, Kind::FormatPhrase, vec![]);
    assert_eq!(ast.name(phrase), "");
    let paren = node(&mut ast, Kind::Paren, vec![]);
    assert_eq!(ast.unnest(paren), paren);
}

#[test]
fn types() {
    let mut ast = Ast::new();
    let user = Value::DType(DType::USERDEFINED);
    let bare = [("this", user.clone()), ("nested", false.into())];
    let mut bare = bare.to_vec();
    bare.push(("expressions", Value::List(Vec::new())));
    let bare = node(&mut ast, Kind::DataType, bare);
    assert!(ast.is_type(bare, &[DType::USERDEFINED]));
    let named = [("this", user), ("kind", Value::from("x"))].to_vec();
    let named = node(&mut ast, Kind::DataType, named);
    assert!(!ast.is_type(named, &[DType::USERDEFINED]));

    let text = ast.build_data_type(&Value::from("int"), false, false);
    assert_eq!(text, Err(ExprError::NeedsParser));
    let column = node(&mut ast, Kind::Column, vec![]);
    let int = [Value::DType(DType::INT)];
    assert_eq!(ast.expr_is_type(column, &int, false), Ok(false));

    let interval = |ast: &mut Ast, unit: &str| {
        let unit = node(ast, Kind::Var, vec![("this", Value::from(unit))]);
        let this = node(ast, Kind::Interval, vec![("unit", unit.into())]);
        node(ast, Kind::DataType, vec![("this", this.into())])
    };
    let day = interval(&mut ast, "DAY");
    for (unit, same) in [("DAY", true), ("HOUR", false)] {
        let other = interval(&mut ast, unit);
        let found = ast.data_type_is_type(day, &[Value::Node(other)], false);
        assert_eq!(found, Ok(same), "{unit}");
    }
}

#[test]
fn pivot_and_vector_search_outputs() {
    let mut ast = Ast::new();
    let field = ast.parse_identifier("k").expect("safe");
    let args = [("unpivot", Value::Bool(true)), ("fields", list(&[field]))];
    let pivot = node(&mut ast, Kind::Pivot, args.to_vec());
    assert!(ast.output_columns(pivot, &["a"]).is_empty());

    let x = ast.parse_identifier("x").expect("safe");
    let alias = node(&mut ast, Kind::TableAlias, vec![("columns", list(&[x]))]);
    let search = node(&mut ast, Kind::VectorSearch, vec![("alias", alias.into())]);
    let selects = ast.selects(search).expect("the aliases");
    assert_eq!(selects.len(), 1);
}

#[test]
fn builders() {
    let dialect = Dialect::get_or_raise("").expect("generic dialect");
    let (mut ast, _) = parse("SELECT f(a) FROM t");
    let extra = ast.parse_identifier("y").expect("safe");
    let call = dialect
        .func(&mut ast, "foo", &[], &[("x", extra)])
        .expect("an anonymous function");
    assert_eq!(ast.get(call, "x"), &Value::Node(extra));

    let select = ast.select(&[extra], false).expect("a select");
    ast.replace_children(select, |_, child| {
        Value::List(vec![child.into(), child.into()])
    });
    assert_eq!(ast.get(select, "expressions").items().len(), 2);
}

#[test]
fn edits_of_lists() {
    let mut ast = Ast::new();
    let items = Value::List(vec![Value::None]);
    let select = node(&mut ast, Kind::Select, vec![("expressions", items.clone())]);
    let x = ast.parse_identifier("x").expect("safe");
    ast.set_at(select, "expressions", x, 0, true);
    assert_eq!(ast.get(select, "expressions"), &items);
}

#[test]
fn hosts_compare_by_identity() {
    let host = || {
        Value::Host(Arc::new(Host {
            object: Box::new(()),
            hash: 1,
            text: "h".to_owned(),
            truthy: true,
        }))
    };
    let first = host();
    assert_eq!(first, first.clone());
    assert_ne!(first, host());
    assert!(first.truthy());
}

#[test]
fn errors_name_a_derived_class() {
    let class = Subclass::new(Kind::Column, "tests.Derived").register();
    let mut ast = Ast::new();
    let id = node(&mut ast, Kind::Column, vec![("zzz", true.into())]);
    ast[id].subclass = Some(class);
    let error = ast.check_args(id).expect_err("an unknown arg");
    assert!(error.class.contains("tests.Derived"));
}

#[test]
fn annotating_a_scope_that_is_none_types_the_expression() {
    let dialect = Dialect::get_or_raise("").expect("generic dialect");
    let (mut ast, root) = parse("1 + 1.5");
    let copy = ast.copy(root);
    let mut schema = MappingSchema::empty(dialect).expect("an empty schema");
    TypeAnnotator::new(&mut ast, &mut schema, true)
        .annotate_scope_of(root)
        .expect("annotates");
    TypeAnnotator::new(&mut ast, &mut schema, true)
        .annotate(copy, false)
        .expect("annotates");
    assert!(ast.eq(root, copy));
    let kind = |id| ast.type_of(id).map(|t| ast.this(t).clone());
    assert!(kind(root).is_some());
    assert_eq!(kind(root), kind(copy));
}

fn find(ast: &Ast, root: NodeId, kind: Kind) -> NodeId {
    let found = ast.walk(root, true).find(|&node| ast[node].kind == kind);
    found.expect("a node of the kind")
}

#[test]
fn rust_only_entry_points() {
    // no statement between the separators
    let out = ferrosql_core::transpile(";", "", "", Default::default(), Default::default())
        .expect("transpiles");
    assert_eq!(out, [""]);
    let trie = trie::new_trie(["a"]);
    assert_eq!(trie::in_trie(&trie, "").0, trie::TrieResult::Failed);
    let unknown = jsonpath::parse("$", "nope").expect_err("no such dialect");
    assert!(unknown.to_string().contains("nope"));
    let dtype = serde::dtype_value("nope").expect_err("no such type");
    assert!(dtype.to_string().contains("nope"));
    assert!(!serde::class_name(Kind::Expression, None).contains(' '));
}

#[test]
fn records_that_are_never_taken_stop_growing() {
    log::take();
    let sql = "SELECT x FROM t WHERE y";
    let dialect = Dialect::get_or_raise("").expect("generic dialect");
    for _ in 0..1100 {
        // an unsupported command logs a warning
        dialect
            .parse("SHOW TABLES", Default::default())
            .expect("parses");
    }
    assert_eq!(log::take().len(), 1000, "{sql}");
}

#[test]
fn optimizer_errors_inside_a_tree_are_reported() {
    let dialect = Dialect::get_or_raise("").expect("generic dialect");

    // a Div without a divisor under a TIMESTAMP, which canonicalize annotates
    let (mut ast, root) = parse("SELECT TIMESTAMP(a / b)");
    let div = find(&ast, root, Kind::Div);
    ast.set(div, "expression", Value::None);
    assert!(canonicalize(&mut ast, root, &dialect).is_err());

    // an operand of a connector that is missing is nothing to distribute over
    let (mut ast, root) = parse("(a AND b) OR c");
    let and = find(&ast, root, Kind::And);
    ast.set(and, "expression", Value::None);
    assert!(normalize(&mut ast, root, false, 128).is_ok());
}

#[test]
fn a_jsonpath_part_sql_skips_what_is_not_a_part() {
    let (mut ast, column) = parse("x");
    let path = ast.push(Kind::JSONPath);
    ast.set(path, "expressions", Value::List(vec![column.into()]));
    let empty = ast.push(Kind::JSONPath);
    assert_eq!(ast.jsonpath_sql(path), ast.jsonpath_sql(empty));
}

#[test]
fn a_duckdb_bracket_without_an_index_is_an_error() {
    let dialect = Dialect::get_or_raise("duckdb").expect("known dialect");
    let (mut ast, root) = dialect
        .parse_one("x[1]", Default::default())
        .expect("parses");
    ast.set(root, "expressions", Value::List(Vec::new()));
    let mut schema = MappingSchema::empty(dialect).expect("an empty schema");
    let mut annotator = TypeAnnotator::new(&mut ast, &mut schema, true);
    assert!(annotator.annotate(root, true).is_err());
}
