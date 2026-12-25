//! What only a Rust caller of the executor and the planner reaches.

use ferrosql_core::ast::{Ast, DType, Kind, NodeId, Value as Arg};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::executor::{
    Data, ExecuteError, ExecuteOptions, PyErrorKind, PythonExecutor, Table, Tables, Value, execute,
};
use ferrosql_core::planner::Plan;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn parse(sql: &str) -> Result<(Ast, NodeId), Box<dyn std::error::Error>> {
    Ok(Dialect::get_or_raise("")?.parse_one(sql, Default::default())?)
}

fn table_of_one(column: &str) -> Result<Table, ferrosql_core::errors::SqlglotError> {
    Table::with_rows([column], [vec![Value::Int(1)]])
}

#[test]
fn table_is_a_list_of_rows() -> TestResult {
    let mut table = Table::with_rows(["a"], [vec![Value::Int(1)], vec![Value::Int(2)]])?;
    assert_eq!(
        (table.width(), table.len(), table.is_empty()),
        (1, 2, false)
    );
    assert!(table.append(Vec::new()).is_err());
    assert!(Table::with_rows(["a"], [Vec::new()]).is_err());
    table.pop();
    let row = vec![("a".to_owned(), Value::Int(1))];
    assert_eq!(table.to_pylist(), [row]);
    table.pop();
    assert!(table.is_empty());
    assert_eq!(table.to_string(), Table::new(["a"]).to_string());
    Ok(())
}

#[test]
fn values_convert_from_rust_types() {
    assert_eq!(Value::from(true), Value::Bool(true));
    assert_eq!(Value::from(1.5), Value::Float(1.5));
    assert_eq!(Value::from(Some(1_i64)), Value::Int(1));
    assert_eq!(Value::from(None::<i64>), Value::None);
    // a sort key prints as the value it inverts
    let reversed = Value::Reverse(std::rc::Rc::new(Value::Int(1)));
    assert_eq!(reversed.to_string(), Value::Int(1).to_string());
}

#[test]
fn execute_errors_carry_their_cause() -> TestResult {
    use std::error::Error;

    let Err(error) = execute("SELECT (", ExecuteOptions::default()) else {
        return Err("an unclosed parenthesis ran".into());
    };
    assert!(matches!(error, ExecuteError::Sqlglot(_)));
    assert_eq!(
        error.source().map(|s| s.to_string()),
        Some(error.to_string())
    );

    let tables = vec![("t".to_owned(), Data::Table(table_of_one("a")?))];
    let options = ExecuteOptions {
        tables,
        ..ExecuteOptions::default()
    };
    let Err(error) = execute("SELECT a / 0 AS x FROM t", options) else {
        return Err("a division by zero ran".into());
    };
    let ExecuteError::Step(step) = &error else {
        return Err(error.into());
    };
    assert_eq!(step.cause.kind, PyErrorKind::ZeroDivision);
    assert_eq!(error.to_string(), step.message);
    assert_eq!(
        error.source().map(|s| s.to_string()),
        Some(step.cause.to_string())
    );

    // a table with columns and no row has no types to infer
    let tables = vec![("t".to_owned(), Data::Table(Table::new(["a"])))];
    let options = ExecuteOptions {
        tables,
        ..ExecuteOptions::default()
    };
    assert!(execute("SELECT a FROM t", options).is_err());
    Ok(())
}

/// The kind of error `build`'s expression raises.
fn raised(build: impl FnOnce(&mut Ast) -> NodeId) -> Option<PyErrorKind> {
    let mut ast = Ast::new();
    let root = build(&mut ast);
    let mut executor = PythonExecutor::new(&mut ast, Tables::default());
    executor.evaluate(root).err().map(|error| error.kind)
}

fn node(ast: &mut Ast, kind: Kind, args: Vec<(&'static str, Arg)>) -> NodeId {
    let id = ast.push(kind);
    for (key, value) in args {
        ast.set(id, key, value);
    }
    id
}

fn one(ast: &mut Ast) -> Arg {
    let literal = node(ast, Kind::Literal, vec![("this", "1".into())]);
    ast.set(literal, "is_string", false);
    literal.into()
}

#[test]
fn trees_sqlglot_cannot_compile_are_errors() {
    use PyErrorKind::{Execute, Syntax};

    assert_eq!(raised(|ast| node(ast, Kind::Neg, vec![])), Some(Syntax));
    assert_eq!(
        raised(|ast| {
            let this = one(ast);
            node(ast, Kind::Cast, vec![("this", this)])
        }),
        Some(Syntax)
    );
    assert_eq!(raised(|ast| node(ast, Kind::Exists, vec![])), Some(Syntax));
    // neither a number nor a type is an argument of a function
    for start in [Arg::Int(1), Arg::DType(DType::INT)] {
        let found = raised(|ast| {
            let this = one(ast);
            node(ast, Kind::Substring, vec![("this", this), ("start", start)])
        });
        assert!(found.is_some() && found != Some(Execute));
    }
    // a set operation without sides has no column
    assert_eq!(
        raised(|ast| {
            let union = node(ast, Kind::Union, vec![]);
            node(ast, Kind::Subquery, vec![("this", union.into())])
        }),
        Some(Execute)
    );
}

#[test]
fn queries_sqlglot_crashes_on_are_errors() -> TestResult {
    for sql in [
        // no such function in `ENV`
        "1 || ANY (SELECT 1)",
        // `VALUES` is no table to scan
        "EXISTS (SELECT * FROM (VALUES (1)) AS t(a))",
    ] {
        let (mut ast, root) = parse(sql)?;
        let mut executor = PythonExecutor::new(&mut ast, Tables::default());
        assert!(executor.evaluate(root).is_err(), "{sql}");
    }

    // the views of a join without projections are not under the name of the subquery
    let (mut ast, root) = parse("SELECT a FROM (SELECT a FROM x AS x JOIN y AS y ON TRUE) AS q")?;
    let selects: Vec<NodeId> = ast
        .walk(root, true)
        .filter(|&n| ast.is(n, Kind::Select))
        .collect();
    for select in selects {
        ast.set(select, "expressions", Arg::None);
    }
    let plan = Plan::new(&mut ast, root)?;
    let data = ["x", "y"]
        .map(|name| Ok((name.to_owned(), Data::Table(table_of_one("a")?))))
        .into_iter()
        .collect::<Result<Vec<_>, ferrosql_core::errors::SqlglotError>>()?;
    let tables = Tables::new(data, &Dialect::get_or_raise("")?)?;
    assert!(
        PythonExecutor::new(&mut ast, tables)
            .execute(&plan)
            .is_err()
    );
    Ok(())
}

#[test]
fn planner_takes_trees_with_parts_missing() -> TestResult {
    let (mut ast, root) = parse("WITH c AS (SELECT 1) SELECT a FROM x AS x JOIN y AS y ON TRUE")?;
    let steps = Plan::new(&mut ast, root)?.steps.len();
    // a CTE and a join without a query or a table add no step
    let found: Vec<NodeId> = ast
        .walk(root, true)
        .filter(|&n| ast.is(n, Kind::CTE) || ast.is(n, Kind::Join))
        .collect();
    for id in found {
        ast.set(id, "this", Arg::None);
    }
    assert!(Plan::new(&mut ast, root)?.steps.len() < steps);

    let union = ast.push(Kind::Union);
    assert!(Plan::new(&mut ast, union).is_err());
    Ok(())
}
