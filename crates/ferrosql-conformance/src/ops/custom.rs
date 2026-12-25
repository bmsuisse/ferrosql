//! The dialects which sqlglot's tests declare or patch, rebuilt with the public API for custom
//! dialects. A patch of `sqlglot.pretty` has no counterpart: the port has no such global.

use std::sync::Arc;

use ferrosql_core::ast::{Ast, Kind, NodeId, Subclass, Value as Arg};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::generator::{Generator, Sql};
use ferrosql_core::overrides::Overrides;
use ferrosql_core::parser::Parser;

/// One entry of `Parser.FUNCTIONS`.
#[derive(Debug)]
struct Function {
    name: &'static str,
    build: Build,
}

#[derive(Debug)]
enum Build {
    DoubleIt,
    Length,
    /// A test's own function class.
    Class(&'static Subclass),
    /// `Mock(side_effect=RecursionError)`.
    Recursion,
}

impl Overrides for Function {
    fn has_function(&self, name: &str) -> bool {
        name == self.name
    }

    fn function(
        &self,
        parser: &mut Parser,
        _name: &str,
        args: &[NodeId],
    ) -> Result<NodeId, SqlglotError> {
        let values = args.iter().map(|&id| Arg::Node(id)).collect();
        Ok(match self.build {
            Build::DoubleIt => {
                let two = number(&mut parser.ast, "2");
                let other = match args.first() {
                    Some(&first) => first,
                    None => parser.ast.create(Kind::Null, []),
                };
                let args = [("this", two.into()), ("expression", other.into())];
                parser.ast.create(Kind::Mul, args)
            }
            Build::Length => parser.ast.from_arg_list(Kind::Length, values),
            Build::Class(class) => instance(&mut parser.ast, class, values),
            Build::Recursion => return Err(parser.recursion_error()),
        })
    }

    fn transform(&self, _generator: &mut Generator, _id: NodeId) -> Option<Sql> {
        None
    }

    fn method(&self, _generator: &mut Generator, _id: NodeId) -> Option<Sql> {
        None
    }
}

fn number(ast: &mut Ast, digits: &str) -> NodeId {
    let args = [("this", digits.into()), ("is_string", false.into())];
    ast.create(Kind::Literal, args)
}

/// `cls.from_arg_list(args)` of a user's function class.
fn instance(ast: &mut Ast, class: &'static Subclass, mut values: Vec<Arg>) -> NodeId {
    let var_len = class.var_len_arg_key;
    let named = class.arg_types.iter().map(|&(key, _)| key);
    let named: Vec<_> = named.filter(|&key| Some(key) != var_len).collect();
    let rest = values.split_off(named.len().min(values.len()));
    let mut args: Vec<_> = named.into_iter().zip(values).collect();
    args.extend(var_len.map(|key| (key, Arg::List(rest))));
    let node = ast.create(class.base, []);
    ast[node].subclass = Some(class);
    for (key, value) in args {
        ast.set(node, key, value);
    }
    node
}

/// `class SpecialUdf(Expression, Func)` of `tests/test_generator.py`.
fn special_udf(var_len: bool) -> &'static Subclass {
    let path = "tests.test_generator.SpecialUdf";
    let mut class = Subclass::new(Kind::Func, path);
    let (second, key) = match var_len {
        true => ("expressions", Some("expressions")),
        false => ("b", None),
    };
    class.arg_types = vec![("a", true), (second, false)];
    class.var_len_arg_key = key;
    class.sql_name = Some("SPECIAL_UDF".to_owned());
    class.register()
}

fn with_function(
    name: &str,
    function: &'static str,
    build: Build,
) -> Result<Dialect, SqlglotError> {
    let mut dialect = Dialect::get_or_raise(name)?;
    dialect.user = Some(Arc::new(Function {
        name: function,
        build,
    }));
    Ok(dialect)
}

/// `ISO_WK` added to the class's `DATE_PART_MAPPING`.
fn with_date_part(name: &str, part: &str) -> Result<Dialect, SqlglotError> {
    let mut dialect = Dialect::get_or_raise(name)?;
    let mapping = dialect.date_part_mapping.iter();
    let mut mapping: Vec<(String, String)> = mapping
        .map(|&(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    mapping.push(("ISO_WK".to_owned(), part.to_owned()));
    dialect.date_parts = Some(mapping.into());
    Ok(dialect)
}

/// Whether the process state a case was recorded under can be set up.
pub(super) fn supports(env: Option<&str>) -> bool {
    matches!(
        env,
        None | Some(
            "abs_recursion" | "snowflake_my_custom_func" | "special_udf" | "special_udf_varargs"
        )
    )
}

/// The dialect `name` of a case recorded under `env`.
pub(super) fn dialect(name: &str, env: Option<&str>) -> Result<Dialect, SqlglotError> {
    match (name, env) {
        ("mydialect", _) => with_function("", "DOUBLE_IT", Build::DoubleIt),
        ("customduckdb", _) => with_date_part("duckdb", "WEEK"),
        ("customsnowflake", _) => with_date_part("snowflake", "WEEKISO"),
        ("", Some("abs_recursion")) => with_function("", "ABS", Build::Recursion),
        ("snowflake", Some("snowflake_my_custom_func")) => {
            with_function(name, "MY_CUSTOM_FUNC", Build::Length)
        }
        ("snowflake", Some("special_udf" | "special_udf_varargs")) => {
            let var_len = env == Some("special_udf_varargs");
            with_function(name, "SPECIAL_UDF", Build::Class(special_udf(var_len)))
        }
        (name, _) => Dialect::get_or_raise(name),
    }
}
