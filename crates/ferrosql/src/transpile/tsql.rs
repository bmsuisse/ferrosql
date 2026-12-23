//! tsql: parser choice and rewrites. See the module docs in `mod.rs`.

use sqlparser::ast::{
    Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Ident, ObjectName, ObjectNamePart,
    Statement,
};
use sqlparser::dialect::{Dialect, MsSqlDialect};

pub(super) fn dialect() -> Box<dyn Dialect> {
    Box::new(MsSqlDialect {})
}

pub(super) fn read_statement(_statement: &mut Statement) {}

pub(super) fn read_expr(expr: &mut Expr) {
    rename_function(expr, "GETDATE", "CURRENT_TIMESTAMP");
    rename_function(expr, "SCHEMA_NAME", "CURRENT_SCHEMA");
}

pub(super) fn write_statement(_statement: &mut Statement) {}

pub(super) fn write_expr(expr: &mut Expr) {
    rename_function(expr, "CURRENT_TIMESTAMP", "GETDATE");
    rename_function(expr, "CURRENT_SCHEMA", "SCHEMA_NAME");
    uppercase_datepart(expr);
}

fn uppercase_datepart(expr: &mut Expr) {
    let Expr::Function(function) = expr else {
        return;
    };
    if !function
        .name
        .0
        .last()
        .and_then(ObjectNamePart::as_ident)
        .is_some_and(|name| {
            name.value.eq_ignore_ascii_case("DATEADD")
                || name.value.eq_ignore_ascii_case("DATEDIFF")
        })
    {
        return;
    }
    let FunctionArguments::List(arguments) = &mut function.args else {
        return;
    };
    let Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(first))) = arguments.args.first_mut()
    else {
        return;
    };
    if let Expr::Identifier(part) = first {
        part.value.make_ascii_uppercase();
    }
}

fn rename_function(expr: &mut Expr, from: &str, to: &str) {
    if let Expr::Function(function) = expr
        && function.name.0.len() == 1
        && function.name.0[0]
            .as_ident()
            .is_some_and(|name| name.value.eq_ignore_ascii_case(from))
    {
        function.name = ObjectName(vec![ObjectNamePart::Identifier(Ident::new(to))]);
    }
}

pub(super) fn finish(sql: String) -> String {
    sql.replace("CHARACTER VARYING", "VARCHAR")
        .replace(" AS TEXT)", " AS VARCHAR(MAX))")
        .replace(" AS STRING)", " AS VARCHAR(MAX))")
}

#[cfg(test)]
mod tests {
    use crate::transpile::with_sqlparser;

    #[test]
    fn converts_current_time_and_schema_functions() {
        assert_eq!(
            with_sqlparser("GETDATE()", "tsql", "").unwrap(),
            ["CURRENT_TIMESTAMP()"]
        );
        assert_eq!(
            with_sqlparser("CURRENT_SCHEMA()", "", "tsql").unwrap(),
            ["SCHEMA_NAME()"]
        );
    }

    #[test]
    fn converts_character_varying_type_name() {
        assert_eq!(
            with_sqlparser("CAST(a AS CHARACTER VARYING(3))", "", "tsql").unwrap(),
            ["CAST(a AS VARCHAR(3))"]
        );
    }

    #[test]
    fn maps_unbounded_string_types_to_varchar_max() {
        assert_eq!(
            with_sqlparser("CAST(a AS TEXT)", "", "tsql").unwrap(),
            ["CAST(a AS VARCHAR(MAX))"]
        );
        assert_eq!(
            with_sqlparser("CAST(a AS STRING)", "", "tsql").unwrap(),
            ["CAST(a AS VARCHAR(MAX))"]
        );
    }

    #[test]
    fn uppercases_tsql_dateparts() {
        assert_eq!(
            with_sqlparser(
                "SELECT DATEADD(year, 1, d), DATEDIFF(month, a, b)",
                "",
                "tsql"
            )
            .unwrap(),
            ["SELECT DATEADD(YEAR, 1, d), DATEDIFF(MONTH, a, b)"]
        );
    }
}
