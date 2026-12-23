//! databricks: parser choice and rewrites. See the module docs in `mod.rs`.

use sqlparser::ast::{
    Expr, FunctionArg, FunctionArgExpr, FunctionArguments, ObjectNamePart, Statement,
};
use sqlparser::dialect::{DatabricksDialect, Dialect};

pub(super) fn dialect() -> Box<dyn Dialect> {
    Box::new(DatabricksDialect {})
}

pub(super) fn read_statement(_statement: &mut Statement) {}

pub(super) fn read_expr(expr: &mut Expr) {
    rename_function(expr, &["TRY_ADD", "SAFE_ADD"]);
    rename_function(expr, &["TRY_SUBTRACT", "SAFE_SUBTRACT"]);
    rename_function(expr, &["TRY_MULTIPLY", "SAFE_MULTIPLY"]);
    rename_function(expr, &["CONTAINS", "CONTAINS_SUBSTR"]);
    rename_function(expr, &["SUBSTRINGINDEX", "SUBSTRING_INDEX"]);
}

pub(super) fn write_statement(_statement: &mut Statement) {}

pub(super) fn write_expr(expr: &mut Expr) {
    rename_function(expr, &["DATEADD", "DATE_ADD"]);
    rename_function(expr, &["SAFE_ADD", "TRY_ADD"]);
    rename_function(expr, &["SAFE_SUBTRACT", "TRY_SUBTRACT"]);
    rename_function(expr, &["SAFE_MULTIPLY", "TRY_MULTIPLY"]);
    rename_function(expr, &["SAFE_DIVIDE", "TRY_DIVIDE"]);
    rename_function(expr, &["CONTAINS_SUBSTR", "CONTAINS"]);
    rename_function(expr, &["SUBSTRINGINDEX", "SUBSTRING_INDEX"]);
}

fn rename_function(expr: &mut Expr, names: &[&str; 2]) {
    let Expr::Function(function) = expr else {
        return;
    };
    let Some(ObjectNamePart::Identifier(identifier)) = function.name.0.last_mut() else {
        return;
    };
    if !identifier.value.eq_ignore_ascii_case(names[0]) {
        return;
    }
    identifier.value = names[1].to_owned();
    // sqlglot upper-cases the unit of `DATEADD(unit, n, value)`.
    if names[0] == "DATEADD"
        && let FunctionArguments::List(list) = &mut function.args
        && list.args.len() == 3
        && let Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Identifier(unit)))) =
            list.args.first_mut()
    {
        unit.value.make_ascii_uppercase();
    }
}

pub(super) fn finish(sql: String) -> String {
    sql
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlparser::dialect::GenericDialect;
    use sqlparser::parser::Parser;

    #[test]
    fn safe_arithmetic_names_convert_for_databricks() -> Result<(), sqlparser::parser::ParserError>
    {
        let dialect = GenericDialect {};
        let mut parser = Parser::new(&dialect).try_with_sql("SAFE_ADD(a, b)")?;
        let mut expression = parser.parse_expr()?;
        write_expr(&mut expression);
        assert_eq!(expression.to_string(), "TRY_ADD(a, b)");
        Ok(())
    }

    #[test]
    fn databricks_contains_name_converts_to_bigquery() -> Result<(), sqlparser::parser::ParserError>
    {
        let dialect = GenericDialect {};
        let mut parser = Parser::new(&dialect).try_with_sql("CONTAINS(a, b)")?;
        let mut expression = parser.parse_expr()?;
        read_expr(&mut expression);
        assert_eq!(expression.to_string(), "CONTAINS_SUBSTR(a, b)");
        Ok(())
    }

    #[test]
    fn clickhouse_substring_index_name_is_normalized() -> Result<(), sqlparser::parser::ParserError>
    {
        let dialect = GenericDialect {};
        let mut parser = Parser::new(&dialect).try_with_sql("substringIndex(a, '.', 2)")?;
        let mut expression = parser.parse_expr()?;
        read_expr(&mut expression);
        assert_eq!(expression.to_string(), "SUBSTRING_INDEX(a, '.', 2)");
        Ok(())
    }

    #[test]
    fn dateadd_is_normalized_for_databricks() -> Result<(), sqlparser::parser::ParserError> {
        let dialect = GenericDialect {};
        let mut parser = Parser::new(&dialect).try_with_sql("DATEADD(year, 1, d)")?;
        let mut expression = parser.parse_expr()?;
        write_expr(&mut expression);
        assert_eq!(expression.to_string(), "DATE_ADD(YEAR, 1, d)");
        Ok(())
    }
}
