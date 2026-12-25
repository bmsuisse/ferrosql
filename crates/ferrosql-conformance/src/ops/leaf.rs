//! Ops: generate, parse, validate, validate_transpile, assert_duckdb_sql, anonymize and
//! anonymize_render. Each mirrors the method of the same name in `tools/oracle/replay.py`.

use ferrosql_core::anonymize;
use ferrosql_core::ast::{Ast, NodeId, Value as Arg};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::tokens::{Token, TokenType};
use ferrosql_core::transforms;
use serde_json::{Map, Value, json};

use super::core::{Options, error_dict, infer, parse_into, with_logs};
use super::custom::{self, supports};
use super::diff::{follow, load};
use crate::{Case, Outcome};

/// Why a case produced no result to compare.
enum Stop {
    /// The runner does not know how to set the case up.
    Unknown,
    Sql(SqlglotError),
}

impl From<SqlglotError> for Stop {
    fn from(error: SqlglotError) -> Self {
        Stop::Sql(error)
    }
}

type Produced = Result<Value, Stop>;

pub fn run(case: &Case) -> Outcome {
    let deep = case.expect["tree"]
        .as_str()
        .is_some_and(|tree| tree.starts_with("sha256:"));
    if deep || !supports(case.env.as_deref()) {
        return Outcome::NotImplemented;
    }
    let got = std::panic::catch_unwind(|| {
        ferrosql_core::log::take();
        let got = match produce(case) {
            Err(Stop::Sql(error)) => error_dict(&error).ok_or(Stop::Sql(error)),
            got => got,
        };
        got.map(|got| with_logs(got, case))
    });
    match got {
        Ok(Ok(got)) => super::compare(&got, &case.expect),
        Ok(Err(Stop::Unknown)) => Outcome::NotImplemented,
        Ok(Err(Stop::Sql(SqlglotError::NotPorted(place)))) => Outcome::NotPorted(place),
        Ok(Err(Stop::Sql(error))) => Outcome::Fail(format!("error: {error}")),
        Err(_) => Outcome::Fail("panic".to_owned()),
    }
}

fn produce(case: &Case) -> Produced {
    match case.op.as_str() {
        "generate" => generate(case),
        "assert_duckdb_sql" => assert_duckdb_sql(case),
        "parse" => parse(case),
        "validate" => validate(case),
        "validate_transpile" => validate_transpile(case),
        "anonymize" => anonymized(case),
        "anonymize_render" => anonymize_render(case),
        _ => Err(Stop::Unknown),
    }
}

fn read(case: &Case) -> &str {
    case.read.as_deref().unwrap_or("")
}

fn input(case: &Case) -> Result<&str, Stop> {
    case.input.as_str().ok_or(Stop::Unknown)
}

fn options(opts: &Value) -> Result<Options, Stop> {
    Options::of(opts).ok_or(Stop::Unknown)
}

/// The tree a `generate` or `assert_duckdb_sql` case starts from.
fn source(case: &Case) -> Result<(Ast, NodeId), Stop> {
    let (mut ast, mut node);
    if case.opts["from_tree"] == true {
        ast = Ast::new();
        node = load(&mut ast, &case.input).map_err(|_| Stop::Unknown)?;
    } else {
        let mut opts = case.opts.as_object().cloned().unwrap_or_default();
        let index = opts.get("index").and_then(Value::as_u64);
        opts.retain(|key, _| !["gen", "path", "index", "from_tree"].contains(&key.as_str()));
        let options = options(&Value::Object(opts))?;
        let dialect = custom::dialect(read(case), case.env.as_deref())?;
        (ast, node) = match (index, &options.into[..]) {
            (Some(index), []) => {
                let (ast, statements) = dialect.parse(input(case)?, options.parser)?;
                let index = usize::try_from(index).map_err(|_| Stop::Unknown)?;
                let node = statements.get(index).copied().flatten();
                (ast, node.ok_or(Stop::Unknown)?)
            }
            (None, []) => dialect.parse_one(input(case)?, options.parser)?,
            (None, kinds) => parse_into(
                &dialect,
                kinds,
                options.into_list,
                input(case)?,
                options.parser,
            )?,
            (Some(_), _) => return Err(Stop::Unknown),
        };
    }
    if let Some(recorded) = case.opts.get("schema") {
        let dialect = custom::dialect(read(case), case.env.as_deref())?;
        let parser = Default::default();
        infer(
            &mut ast,
            &[Some(node)],
            &dialect,
            recorded,
            input(case)?,
            parser,
        )?;
    }
    if let Some(path) = case.opts.get("path") {
        node = follow(&ast, node, path).ok_or(Stop::Unknown)?;
    }
    Ok((ast, node))
}

fn generated(case: &Case, gen_opts: &Value) -> Result<String, Stop> {
    let (mut ast, node) = source(case)?;
    let write = custom::dialect(case.write.as_deref().unwrap_or(""), case.env.as_deref())?;
    // only the generation is recorded: the source's own logs belong to its case
    ferrosql_core::log::take();
    Ok(write.generate(&mut ast, node, options(gen_opts)?.generator)?)
}

fn generate(case: &Case) -> Produced {
    Ok(json!({"sql": generated(case, &case.opts["gen"])?}))
}

/// The recorded `includes`, `excludes` and `chr_chars` are checks of the SQL, which is compared
/// whole.
fn assert_duckdb_sql(case: &Case) -> Produced {
    let mut got = case.expect.as_object().cloned().ok_or(Stop::Unknown)?;
    got.insert(
        "sql".to_owned(),
        generated(case, &Value::Object(Map::new()))?.into(),
    );
    Ok(Value::Object(got))
}

fn parse(case: &Case) -> Produced {
    let options = options(&case.opts)?;
    let dialect = Dialect::get_or_raise(read(case))?;
    let (mut ast, statements) = dialect.parse(input(case)?, options.parser)?;
    if let Some(recorded) = &options.schema {
        infer(
            &mut ast,
            &statements,
            &dialect,
            recorded,
            input(case)?,
            options.parser,
        )?;
    }
    let trees: Vec<Option<String>> = statements
        .iter()
        .map(|statement| statement.map(|root| ast.repr(root)))
        .collect();
    let sql = statements
        .iter()
        .map(|statement| {
            statement
                .map(|root| dialect.generate(&mut ast, root, Default::default()))
                .transpose()
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"trees": trees, "sql": sql}))
}

fn validate(case: &Case) -> Produced {
    let Some(transform) = case.opts.get("transform") else {
        let options = options(&case.opts)?;
        let write = case.write.as_deref().unwrap_or("");
        let sql = ferrosql_core::transpile(
            input(case)?,
            read(case),
            write,
            options.parser,
            options.generator,
        )?;
        return Ok(json!({"sql": sql.first().ok_or(Stop::Unknown)?}));
    };
    let fun = match transform.as_str().ok_or(Stop::Unknown)? {
        "sqlglot.transforms.eliminate_distinct_on" => transforms::eliminate_distinct_on,
        "sqlglot.transforms.eliminate_join_marks" => transforms::eliminate_join_marks,
        "sqlglot.transforms.eliminate_qualify" => transforms::eliminate_qualify,
        "sqlglot.transforms.eliminate_semi_and_anti_joins" => {
            transforms::eliminate_semi_and_anti_joins
        }
        "sqlglot.transforms.eliminate_window_clause" => {
            |ast: &mut Ast, id| transforms::eliminate_window_clause(ast, id, None)
        }
        "sqlglot.transforms.inherit_struct_field_names" => transforms::inherit_struct_field_names,
        "sqlglot.transforms.remove_precision_parameterized_types" => {
            transforms::remove_precision_parameterized_types
        }
        _ => return Err(Stop::Unknown),
    };
    let dialect = Dialect::get_or_raise(read(case))?;
    let (mut ast, root) = match &case.input_tree {
        Some(dump) => {
            let mut ast = Ast::new();
            let root = load(&mut ast, dump).map_err(|_| Stop::Unknown)?;
            (ast, root)
        }
        None => dialect.parse_one(input(case)?, Default::default())?,
    };
    let copy = ast.copy(root);
    let mut failed = None;
    let result = ast.transform(copy, |ast, id| match fun(ast, id) {
        Ok(node) => Arg::Node(node),
        Err(error) => {
            failed.get_or_insert(error);
            Arg::Node(id)
        }
    });
    if let Some(error) = failed {
        return Err(error.into());
    }
    let root = result.as_node().ok_or(Stop::Unknown)?;
    Ok(json!({"sql": dialect.generate(&mut ast, root, Default::default())?}))
}

fn validate_transpile(case: &Case) -> Produced {
    let dialect = Dialect::get_or_raise(read(case))?;
    let (mut ast, root) = dialect.parse_one(input(case)?, Default::default())?;
    let tree = ast.repr(root);
    let write = Dialect::get_or_raise(case.write.as_deref().unwrap_or(""))?;
    let sql = write.generate(&mut ast, root, Default::default())?;
    Ok(json!({"sql": sql, "tree": tree}))
}

/// `common.token_dict` backwards.
fn token(data: &Value) -> Result<Token, Stop> {
    let name = data["token_type"].as_str().ok_or(Stop::Unknown)?;
    let mut kinds = TokenType::VARIANTS.iter();
    let kind = kinds.find(|kind| format!("{kind:?}") == name);
    let number = |key: &str| {
        let number = data[key].as_u64().and_then(|n| usize::try_from(n).ok());
        number.ok_or(Stop::Unknown)
    };
    let comments = data["comments"].as_array().into_iter().flatten();
    Ok(Token {
        token_type: *kind.ok_or(Stop::Unknown)?,
        text: data["text"].as_str().ok_or(Stop::Unknown)?.into(),
        line: number("line")?,
        col: number("col")?,
        start: number("start")?,
        end: number("end")?,
        comments: comments
            .filter_map(|comment| comment.as_str().map(str::to_owned))
            .collect(),
    })
}

fn tokens(data: &Value) -> Result<Vec<Token>, Stop> {
    let items = data.as_array().ok_or(Stop::Unknown)?;
    items.iter().map(token).collect()
}

fn anonymized(case: &Case) -> Produced {
    let dialect = read(case);
    let is_function = |name: &str| anonymize::is_function(dialect, name);
    let found = match case.input.as_str() {
        Some(sql) => anonymize::anonymize(sql, dialect, is_function).ok_or(Stop::Unknown)?,
        None => {
            let mut found = tokens(&case.input)?;
            anonymize::anonymize_tokens(&mut found, dialect, is_function).ok_or(Stop::Unknown)?;
            found
        }
    };
    let found: Vec<Value> = found
        .into_iter()
        .map(|token| {
            json!({
                "token_type": format!("{:?}", token.token_type),
                "text": token.text.as_str(),
                "line": token.line,
                "col": token.col,
                "start": token.start,
                "end": token.end,
                "comments": token.comments,
            })
        })
        .collect();
    Ok(json!({ "tokens": found }))
}

fn anonymize_render(case: &Case) -> Produced {
    let tokens = tokens(&case.opts["tokens"])?;
    let sql = anonymize::render(input(case)?, &tokens, read(case)).ok_or(Stop::Unknown)?;
    Ok(json!({ "sql": sql }))
}
