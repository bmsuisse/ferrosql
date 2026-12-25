//! Port of `sqlglot/generators/python.py`: expressions as the Python code sqlglot would compile.

use std::sync::Arc;

use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::dialects::helpers::inline_array_sql;
use crate::errors::SqlglotError;
use crate::generator::{Expressions, Generator, Sql};
use crate::optimizer::annotate_types::is_real_type;
use crate::overrides::Overrides;
use crate::parser::Parser;

/// `Python().generate(expression)`.
///
/// ```
/// use ferrosql_core::executor::python_code;
///
/// let dialect = ferrosql_core::dialects::Dialect::get_or_raise("")?;
/// let (mut ast, root) = dialect.parse_one("x is null", Default::default())?;
/// assert_eq!(python_code(&mut ast, root)?, "scope[None][x] is None");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: executor/python.py::Python
pub fn python_code(ast: &mut Ast, expression: NodeId) -> Sql {
    let mut dialect = Dialect::get_or_raise("")?;
    dialect.user = Some(Arc::new(PythonGenerator));
    dialect.generate(ast, expression, Default::default())
}

#[derive(Debug)]
struct PythonGenerator;

impl Overrides for PythonGenerator {
    fn has_function(&self, _name: &str) -> bool {
        false
    }

    fn function(&self, _: &mut Parser, name: &str, _: &[NodeId]) -> Result<NodeId, SqlglotError> {
        Err(SqlglotError::Value(format!("no function {name}")))
    }

    fn transform(&self, g: &mut Generator, id: NodeId) -> Option<Sql> {
        transform(g, id).transpose()
    }

    fn method(&self, g: &mut Generator, id: NodeId) -> Option<Sql> {
        (g.ast[id].kind == Kind::Slice).then(|| slice_sql(g, id))
    }
}

fn child_sql(g: &mut Generator, id: NodeId, key: &str) -> Sql {
    match g.ast.child(id, key) {
        Some(child) => g.sql(child),
        None => Ok(g.ast.text(id, key).to_owned()),
    }
}

fn args(g: &Generator, id: NodeId, keys: &[&str]) -> Vec<Value> {
    let mut out = Vec::new();
    for key in keys {
        match g.ast.get(id, key) {
            Value::List(items) => out.extend(items.iter().cloned()),
            value => out.push(value.clone()),
        }
    }
    out
}

fn any_type(ast: &Ast, id: NodeId, dtypes: &[DType]) -> bool {
    ["this", "expression"]
        .iter()
        .any(|key| ast.child(id, key).is_some_and(|c| ast.is_type(c, dtypes)))
}

// py: generators/python.py::_rename
fn rename(g: &mut Generator, id: NodeId) -> Sql {
    let kind = g.ast[id].kind;
    let keys: Vec<&str> = g.ast[id].args.iter().map(|(key, _)| key).collect();
    let values = args(g, id, &keys);
    g.func(kind.info().key, &values)
}

fn call(g: &mut Generator, name: &str, id: NodeId, keys: &[&str]) -> Sql {
    let values = args(g, id, keys);
    g.func(name, &values)
}

// py: generators/python.py::PythonGenerator.slice_sql
fn slice_sql(g: &mut Generator, id: NodeId) -> Sql {
    let step = child_sql(g, id, "step")?;
    let sql = format!(
        "{}:{}",
        child_sql(g, id, "this")?,
        child_sql(g, id, "expression")?
    );
    Ok(match step.is_empty() {
        true => sql,
        false => format!("{sql}:{step}"),
    })
}

// py: generators/python.py::PythonGenerator.TRANSFORMS
fn transform(g: &mut Generator, id: NodeId) -> Result<Option<String>, SqlglotError> {
    let kind = g.ast[id].kind;
    let flag = |g: &Generator, key| g.ast.get(id, key).truthy();
    let sql = match kind {
        Kind::Case => {
            let this = child_sql(g, id, "this")?;
            let mut chain = child_sql(g, id, "default")?;
            if chain.is_empty() {
                chain = "None".to_owned();
            }
            let ifs: Vec<NodeId> = g
                .ast
                .get(id, "ifs")
                .items()
                .iter()
                .filter_map(Value::as_node)
                .collect();
            for branch in ifs.into_iter().rev() {
                let then = child_sql(g, branch, "true")?;
                let mut condition = child_sql(g, branch, "this")?;
                if !this.is_empty() {
                    condition = format!("{this} = ({condition})");
                }
                chain = format!("{then} if {condition} else ({chain})");
            }
            format!("({chain})")
        }
        Kind::Alias => child_sql(g, id, "this")?,
        Kind::Array => inline_array_sql(g, id)?,
        Kind::And | Kind::Or => {
            let left = child_sql(g, id, "this")?;
            let right = child_sql(g, id, "expression")?;
            let name = kind.info().key.to_uppercase();
            format!("{name}(lambda: {left}, lambda: {right})")
        }
        Kind::Boolean => match flag(g, "this") {
            true => "True".to_owned(),
            false => "False".to_owned(),
        },
        Kind::Cast => {
            let this = child_sql(g, id, "this")?;
            // `str(to)`, which writes the type in the base dialect
            let base = Dialect::get_or_raise("")?;
            let to = match g.ast.child(id, "to") {
                Some(to) => base.generate(&mut g.ast, to, Default::default())?,
                None => String::new(),
            };
            format!("CAST({this}, exp.DType.{to})")
        }
        Kind::Column => {
            let mut table = child_sql(g, id, "table")?;
            if table.is_empty() {
                table = "None".to_owned();
            }
            format!("scope[{table}][{}]", child_sql(g, id, "this")?)
        }
        Kind::Concat => {
            let name = if flag(g, "safe") {
                "SAFECONCAT"
            } else {
                "CONCAT"
            };
            call(g, name, id, &["expressions"])?
        }
        Kind::Distinct => {
            let this = g.expressions(id, Expressions::flat("expressions"))?;
            match g.ast.get(id, "expressions").items().len() {
                1 => format!("set({this})"),
                _ => format!("set(ZIPNOTNULL({this}))"),
            }
        }
        Kind::Div => {
            let mut denominator = child_sql(g, id, "expression")?;
            if flag(g, "safe") {
                denominator.push_str(" or None");
            }
            let sql = format!("DIV({}, {denominator})", child_sql(g, id, "this")?);
            match flag(g, "typed")
                && !["this", "expression"].iter().any(|key| {
                    g.ast.child(id, key).is_some_and(|c| {
                        g.ast
                            .type_of(c)
                            .is_some_and(|t| g.ast.this(t).as_dtype().is_some_and(is_real_type))
                    })
                }) {
                true => format!("INT({sql})"),
                false => sql,
            }
        }
        Kind::DPipe => {
            let name = if any_type(&g.ast, id, &[DType::ARRAY]) {
                "ARRAYCONCAT"
            } else if flag(g, "safe") {
                "SAFECONCAT"
            } else {
                "CONCAT"
            };
            call(g, name, id, &["this", "expression"])?
        }
        Kind::Extract => {
            let part = g.ast.name(id).to_lowercase();
            format!("EXTRACT('{part}', {})", child_sql(g, id, "expression")?)
        }
        Kind::Like | Kind::ILike => {
            let sql = call(g, kind.info().key, id, &["this", "expression"])?;
            match flag(g, "negate") {
                true => format!("NOT({sql})"),
                false => sql,
            }
        }
        Kind::In => call(g, "IN", id, &["this", "expressions"])?,
        Kind::Interval => {
            let this = child_sql(g, id, "this")?;
            format!("INTERVAL({this}, '{}')", child_sql(g, id, "unit")?)
        }
        Kind::Is => {
            let literal = g
                .ast
                .child(id, "this")
                .is_some_and(|c| g.ast.is(c, Kind::Literal));
            let op = match (literal, flag(g, "negate")) {
                (true, false) => "==",
                (true, true) => "!=",
                (false, false) => "is",
                (false, true) => "is not",
            };
            g.binary(id, op)?
        }
        Kind::JSONExtract => call(g, "JSONExtract", id, &["this", "expression", "expressions"])?,
        Kind::JSONPath => {
            let parts = g.ast.get(id, "expressions").items().to_vec();
            let parts = parts.iter().skip(1).map(|part| g.sql_value(part));
            format!("[{}]", parts.collect::<Result<Vec<_>, _>>()?.join(","))
        }
        Kind::JSONPathKey => format!("'{}'", child_sql(g, id, "this")?),
        Kind::JSONPathSubscript => match g.ast.get(id, "this").clone() {
            Value::Int(index) => format!("'{index}'"),
            this => format!("'{}'", g.sql_value(&this)?),
        },
        // parts the Python generator has no transform for
        Kind::JSONPathFilter
        | Kind::JSONPathRecursive
        | Kind::JSONPathScript
        | Kind::JSONPathSelector
        | Kind::JSONPathUnion => {
            let message = format!("Unsupported expression type {}", kind.info().name);
            return Err(SqlglotError::Value(message));
        }
        Kind::Lambda => {
            let copy = g.ast.copy(id);
            let params = g.ast.get(copy, "expressions").items().to_vec();
            let params: Vec<String> = params
                .iter()
                .filter_map(Value::as_node)
                .map(|p| g.ast.name(p).to_lowercase())
                .collect();
            let identifiers: Vec<NodeId> = g
                .ast
                .find_all(copy, &[Kind::Identifier], true)
                .filter(|&n| params.contains(&g.ast.name(n).to_lowercase()))
                .collect();
            for identifier in identifiers {
                let name = g.ast.name(identifier).to_owned();
                let var = g.ast.create(Kind::Var, [("this", name.into())]);
                g.ast.replace(identifier, var);
            }
            let params = g.expressions(copy, Expressions::flat("expressions"))?;
            format!("lambda {params}: {}", child_sql(g, copy, "this")?)
        }
        Kind::Not => call(g, "NOT", id, &["this"])?,
        Kind::Null => "None".to_owned(),
        Kind::Ordered => {
            let python = |b| if b { "True" } else { "False" };
            let (desc, nulls) = (python(flag(g, "desc")), python(flag(g, "nulls_first")));
            format!("ORDERED({}, {desc}, {nulls})", child_sql(g, id, "this")?)
        }
        Kind::Star => "1".to_owned(),
        // `STRING_ESCAPES = ["\\"]`, which writes strings as Hive does
        Kind::Literal if g.ast.is_string(id) => {
            let hive = Dialect::get_or_raise("hive")?;
            hive.generate(&mut g.ast, id, Default::default())?
        }
        Kind::Between => rename(g, id)?,
        // Not one of `ALL_FUNCTIONS`: written under its own name
        Kind::Anonymous => return Ok(None),
        _ if g.ast.is(id, Kind::Binary) || g.ast.is(id, Kind::Func) => rename(g, id)?,
        _ => return Ok(None),
    };
    Ok(Some(sql))
}
