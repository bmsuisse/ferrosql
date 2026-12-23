//! Ops: check_file, annotate_types.
//!
//! `check_file` runs ferrosql-engine's optimizer passes and compares the printed SQL exactly.
//! `annotate_types` is not wired: its cases are sqlglot AST dumps and `repr` trees, and the
//! engine has its own AST.

use ferrosql_engine::expressions::{DataType, Expression};
use ferrosql_engine::optimizer as opt;
use ferrosql_engine::schema::{MappingSchema, Schema};
use ferrosql_engine::{Dialect, DialectType};
use serde_json::{Map, Value};

use crate::{Case, Outcome};

pub fn run(case: &Case) -> Outcome {
    if case.op != "check_file" {
        return Outcome::NotImplemented;
    }
    let (Some(input), Some(want)) = (case.input.as_str(), case.expect["sql"].as_str()) else {
        return Outcome::NotImplemented;
    };
    match std::panic::catch_unwind(|| check_file(case, input)) {
        Ok(Ok(Some(got))) if got == want => Outcome::Pass,
        Ok(Ok(Some(got))) => Outcome::Fail(got),
        Ok(Ok(None)) => Outcome::NotImplemented,
        Ok(Err(error)) => Outcome::Fail(format!("error: {error}")),
        Err(_) => Outcome::Fail("panic".to_owned()),
    }
}

/// The keyword arguments the test passed to the optimizer function.
struct Args<'a> {
    dialect: Option<DialectType>,
    schema: MappingSchema,
    opts: &'a Value,
}

impl Args<'_> {
    fn qualify(&self, expression: Expression, identify: bool) -> Result<Expression, String> {
        let options = opt::QualifyOptions {
            dialect: self.dialect,
            db: self.opts["db"].as_str(),
            catalog: self.opts["catalog"].as_str(),
            validate_qualify_columns: self.opts["validate_qualify_columns"]
                .as_bool()
                .unwrap_or(true),
            identify,
            canonicalize_table_aliases: self.opts["canonicalize_table_aliases"]
                .as_bool()
                .unwrap_or(false),
            ..Default::default()
        };
        opt::qualify(expression, &self.schema, &options).map_err(|error| error.to_string())
    }

    fn qualify_tables(&self, expression: Expression) -> Expression {
        let mut options = opt::QualifyTablesOptions::new();
        options.dialect = self.dialect;
        options.db = self.opts["db"].as_str().map(str::to_owned);
        options.catalog = self.opts["catalog"].as_str().map(str::to_owned);
        options.canonicalize_table_aliases = self.opts["canonicalize_table_aliases"]
            .as_bool()
            .unwrap_or(false);
        opt::qualify_tables(expression, &options)
    }

    fn qualify_columns(&self, expression: Expression) -> Result<Expression, String> {
        let mut options = opt::QualifyColumnsOptions::new();
        options.dialect = self.dialect;
        opt::qualify_columns(expression, &self.schema, &options).map_err(|error| error.to_string())
    }

    fn annotate(&self, mut expression: Expression) -> Expression {
        opt::annotate_types(&mut expression, Some(&self.schema), self.dialect);
        expression
    }

    /// One optimizer rule, by the name of the sqlglot function.
    fn rule(&self, name: &str, expression: Expression) -> Result<Option<Expression>, String> {
        let dialect = self.dialect;
        Ok(Some(match name {
            "qualify" => self.qualify(expression, true)?,
            "qualify_tables" => self.qualify_tables(expression),
            "qualify_columns" => self.qualify_columns(expression)?,
            "quote_identifiers" => opt::identify_all(expression),
            "annotate_types" => self.annotate(expression),
            "canonicalize" => opt::canonicalize(expression, dialect),
            "merge_subqueries" => opt::merge_subqueries(
                expression,
                self.opts["leave_tables_isolated"]
                    .as_bool()
                    .unwrap_or(false),
            ),
            "eliminate_ctes" => opt::eliminate_ctes(expression),
            "eliminate_joins" => opt::eliminate_joins(expression),
            "eliminate_subqueries" => opt::subquery::eliminate_subqueries(expression),
            "unnest_subqueries" => opt::unnest_subqueries(expression),
            "isolate_table_selects" => {
                opt::isolate_table_selects(expression, Some(&self.schema), dialect)
            }
            "normalize_identifiers" => opt::normalize_identifiers(expression, dialect),
            "optimize_joins" => opt::optimize_joins(expression),
            "pushdown_predicates" => opt::pushdown_predicates(expression, dialect),
            _ => return Ok(None),
        }))
    }
}

/// The last component of a dotted Python name.
fn short(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// `Ok(None)` when the engine has no counterpart for the function under test.
fn check_file(case: &Case, input: &str) -> Result<Option<String>, String> {
    let opts = &case.opts;
    let dialect = match case.read.as_deref() {
        None => None,
        Some(name) => Some(
            name.parse::<DialectType>()
                .map_err(|_| format!("unknown dialect {name}"))?,
        ),
    };
    let args = Args {
        dialect,
        schema: schema(&opts["schema"], dialect)?,
        opts,
    };
    let printer = Dialect::get(dialect.unwrap_or(DialectType::Generic));
    let mut expression = ferrosql_engine::parse_one(input, dialect.unwrap_or(DialectType::Generic))
        .map_err(|error| error.to_string())?;

    let func = opts["func"].as_str().unwrap_or_default();
    expression = match func {
        "tests.test_optimizer.simplify" => opt::simplify(args.annotate(expression), args.dialect),
        "tests.test_optimizer.normalize" => {
            let normal = opt::normalize(expression, false, opt::DEFAULT_MAX_DISTANCE)
                .map_err(|error| error.to_string())?;
            opt::simplify(args.annotate(normal), None)
        }
        "tests.test_optimizer.qualify_columns" => args.qualify(expression, false)?,
        "tests.test_optimizer.pushdown_projections" => {
            let tables = args.qualify_tables(expression);
            let named = opt::normalize_identifiers(tables, args.dialect);
            opt::pushdown_projections(args.qualify_columns(named)?, args.dialect, true)
        }
        "sqlglot.optimizer.optimizer.optimize" => match opts["rules"].as_array() {
            Some(rules) => {
                for rule in rules {
                    let name = short(rule.as_str().unwrap_or_default());
                    let Some(next) = args.rule(name, expression)? else {
                        return Ok(None);
                    };
                    expression = next;
                }
                expression
            }
            None => {
                let config = opt::OptimizerConfig {
                    schema: Some(&args.schema),
                    dialect: args.dialect,
                    db: opts["db"].as_str().map(str::to_owned),
                    catalog: opts["catalog"].as_str().map(str::to_owned),
                    isolate_tables: true,
                    quote_identifiers: true,
                };
                opt::optimize(expression, &config)
            }
        },
        name => {
            let Some(next) = args.rule(short(name), expression)? else {
                return Ok(None);
            };
            next
        }
    };

    let pretty = opts["pretty"].as_bool().unwrap_or(false);
    let sql = if pretty {
        printer.generate_pretty(&expression)
    } else {
        printer.generate(&expression)
    };
    sql.map(Some).map_err(|error| error.to_string())
}

/// Builds the schema from `{table: {column: type}}`, nested under db and catalog, or from a
/// recorded `MappingSchema`.
fn schema(value: &Value, dialect: Option<DialectType>) -> Result<MappingSchema, String> {
    let (mapping, visible) = match value.get("$schema") {
        Some(body) => (&body["mapping"], body.get("visible")),
        None => (value, None),
    };
    let mut schema = match dialect {
        Some(dialect) => MappingSchema::with_dialect(dialect),
        None => MappingSchema::new(),
    };
    if let Some(tables) = mapping.as_object() {
        add_tables(&mut schema, "", tables, dialect)?;
    }
    for (table, columns) in visible.and_then(Value::as_object).into_iter().flatten() {
        let columns: Vec<&str> = columns
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        schema.set_visible_columns(table, &columns);
    }
    Ok(schema)
}

fn add_tables(
    schema: &mut MappingSchema,
    path: &str,
    tables: &Map<String, Value>,
    dialect: Option<DialectType>,
) -> Result<(), String> {
    for (name, value) in tables {
        let Some(fields) = value.as_object() else {
            continue;
        };
        let path = if path.is_empty() {
            name.clone()
        } else {
            format!("{path}.{name}")
        };
        let is_type = |v: &Value| v.is_string() || v.get("$datatype").is_some();
        if !fields.values().all(is_type) {
            add_tables(schema, &path, fields, dialect)?;
            continue;
        }
        let mut columns = Vec::with_capacity(fields.len());
        for (column, kind) in fields {
            let sql = kind
                .as_str()
                .or_else(|| kind["$datatype"]["sql"].as_str())
                .unwrap_or_default();
            // sqlglot converts a type only when a column is looked up, so one that this
            // dialect cannot parse must not fail the whole schema.
            let kind =
                ferrosql_engine::parse_data_type(sql, dialect.unwrap_or(DialectType::Generic))
                    .unwrap_or(DataType::Unknown);
            columns.push((column.clone(), kind));
        }
        schema
            .add_table(&path, &columns, dialect)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}
