//! Port of sqlglot's optimizer/qualify.py: the composition of the qualification passes.

use crate::dialects::DialectType;
use crate::expressions::Expression;
use crate::schema::Schema;

use super::qualify_columns::{
    qualify_columns, quote_identifiers, validate_qualify_columns, QualifyColumnsError,
    QualifyColumnsOptions,
};
use super::{isolate_table_selects, normalize_identifiers, qualify_tables, QualifyTablesOptions};

/// Keyword arguments of sqlglot's `qualify`; the defaults match the Python.
#[derive(Debug, Clone)]
pub struct QualifyOptions<'a> {
    pub dialect: Option<DialectType>,
    pub db: Option<&'a str>,
    pub catalog: Option<&'a str>,
    pub isolate_tables: bool,
    pub validate_qualify_columns: bool,
    pub quote_identifiers: bool,
    pub identify: bool,
    pub canonicalize_table_aliases: bool,
}

impl Default for QualifyOptions<'_> {
    fn default() -> Self {
        Self {
            dialect: None,
            db: None,
            catalog: None,
            isolate_tables: false,
            validate_qualify_columns: true,
            quote_identifiers: true,
            identify: true,
            canonicalize_table_aliases: false,
        }
    }
}

// py: optimizer/qualify.py::qualify
pub fn qualify(
    expression: Expression,
    schema: &dyn Schema,
    options: &QualifyOptions<'_>,
) -> Result<Expression, QualifyColumnsError> {
    let mut expression = normalize_identifiers(expression, options.dialect);

    let mut tables = QualifyTablesOptions::new()
        .with_canonicalize_table_aliases(options.canonicalize_table_aliases);
    tables.db = options.db.map(str::to_owned);
    tables.catalog = options.catalog.map(str::to_owned);
    tables.dialect = options.dialect;
    expression = qualify_tables(expression, &tables);

    if options.isolate_tables {
        expression = isolate_table_selects(expression, Some(schema), options.dialect);
    }

    let mut columns = QualifyColumnsOptions::new();
    columns.dialect = options.dialect;
    expression = qualify_columns(expression, schema, &columns)?;

    if options.quote_identifiers {
        expression = if options.identify {
            identify_all(expression)
        } else {
            quote_identifiers(expression, options.dialect)
        };
    }

    if options.validate_qualify_columns {
        validate_qualify_columns(&expression)?;
    }
    Ok(expression)
}

/// `quote_identifiers(identify=True)`: quote every identifier in the tree.
pub fn identify_all(expression: Expression) -> Expression {
    fn visit(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(fields) => {
                let quotable = matches!(
                    fields.get("name"),
                    Some(serde_json::Value::String(name)) if !name.is_empty() && name != "*"
                );
                if quotable {
                    if let Some(quoted) = fields.get_mut("quoted") {
                        *quoted = true.into();
                    }
                }
                fields.values_mut().for_each(visit);
            }
            serde_json::Value::Array(values) => values.iter_mut().for_each(visit),
            _ => {}
        }
    }
    let Ok(mut value) = serde_json::to_value(&expression) else {
        return expression;
    };
    visit(&mut value);
    serde_json::from_value(value).unwrap_or(expression)
}
