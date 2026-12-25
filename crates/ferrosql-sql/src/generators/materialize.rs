//! Port of `sqlglot/generators/materialize.py`.

use super::GeneratorPort;
use super::postgres;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::generator::{Expressions, Generator, Sql, SqlFn};
use crate::transforms::{self, preprocess};

pub const PORT: GeneratorPort = GeneratorPort {
    method,
    transform,
    ..GeneratorPort::NONE
};

fn method(kind: Kind) -> Option<SqlFn> {
    let method: SqlFn = match kind {
        Kind::ArraySize => arraysize,
        Kind::PropertyEQ => |g, id| g.binary(id, "=>"),
        Kind::DataType => datatype,
        Kind::List => list,
        Kind::ToMap => tomap,
        _ => return None,
    };
    Some(method)
}

// py: generators/materialize.py::MaterializeGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::AutoIncrementColumnConstraint
        | Kind::GeneratedAsIdentityColumnConstraint
        | Kind::OnConflict
        | Kind::PrimaryKeyColumnConstraint => |_, _| Ok(String::new()),
        Kind::Create => |g, id| {
            let chain = [transforms::remove_unique_constraints, tmp_view];
            preprocess(g, id, &chain, None)
        },
        _ => return None,
    };
    Some(entry)
}

fn tmp_view(
    ast: &mut crate::ast::Ast,
    expression: NodeId,
) -> Result<NodeId, crate::errors::SqlglotError> {
    transforms::ctas_with_tmp_tables_to_create_tmp_view(ast, expression, |_, id| Ok(id))
}

// py: generators/materialize.py::MaterializeGenerator.arraysize_sql
fn arraysize(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "expression") {
        return g.arraysize_sql(id);
    }
    let array = g.sql_key(id, "this")?;
    let length = g.func("ARRAY_LENGTH", &[array.clone().into(), "1".into()])?;
    let length = g.func("COALESCE", &[length.into(), "0".into()])?;
    Ok(format!(
        "CASE WHEN {array} IS NULL THEN NULL ELSE {length} END"
    ))
}

// py: generators/materialize.py::MaterializeGenerator.datatype_sql
fn datatype(g: &mut Generator, id: NodeId) -> Sql {
    let dtype = g.ast.this(id).as_dtype();
    if dtype == Some(DType::LIST) {
        if g.flag(id, "expressions") {
            let exprs = g.expressions(id, Expressions::flat("expressions"))?;
            return Ok(format!("{exprs} LIST"));
        }
        return Ok("LIST".to_owned());
    }
    if dtype == Some(DType::MAP)
        && let [Value::Node(key), Value::Node(value)] = *g.ast.expressions(id)
    {
        let key = g.sql(key)?;
        return Ok(format!("MAP[{key} => {}]", g.sql(value)?));
    }
    postgres::datatype(g, id)
}

// py: generators/materialize.py::MaterializeGenerator.list_sql
fn list(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(&Value::Node(first)) = g.ast.expressions(id).first()
        && g.ast.is(first, Kind::Select)
    {
        return g.func("LIST", &[first.into()]);
    }
    let name = g.normalize_func("LIST");
    let items = g.expressions(id, Expressions::flat("expressions"))?;
    Ok(format!("{name}[{items}]"))
}

// py: generators/materialize.py::MaterializeGenerator.tomap_sql
fn tomap(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.ast.child(id, "this");
    if let Some(select) = this.filter(|&this| g.ast.is(this, Kind::Select)) {
        return g.func("MAP", &[select.into()]);
    }
    let name = g.normalize_func("MAP");
    let items = match this {
        Some(this) => g.expressions(this, Expressions::default())?,
        None => String::new(),
    };
    Ok(format!("{name}[{items}]"))
}
