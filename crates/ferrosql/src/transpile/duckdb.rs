//! duckdb: parser choice and rewrites. See the module docs in `mod.rs`.

use sqlparser::ast::{
    ArrayElemTypeDef, CreateTable, DataType, ExactNumberInfo, Expr, Ident, ObjectName, Statement,
    StructBracketKind, TimezoneInfo, Value,
};
use sqlparser::dialect::{Dialect, DuckDbDialect};

pub(super) fn dialect() -> Box<dyn Dialect> {
    Box::new(DuckDbDialect {})
}

pub(super) fn read_statement(_statement: &mut Statement) {}

pub(super) fn read_expr(_expr: &mut Expr) {}

pub(super) fn write_statement(statement: &mut Statement) {
    if let Statement::CreateTable(CreateTable { columns, .. }) = statement {
        for column in columns {
            map_type(&mut column.data_type);
        }
    }
}

pub(super) fn write_expr(expr: &mut Expr) {
    match expr {
        Expr::Cast { data_type, .. } => map_type(data_type),
        Expr::Function(function) => {
            if let Some(name) = function_rename(&function.name.to_string()) {
                function.name = ObjectName::from(vec![Ident::new(name)]);
            }
        }
        Expr::Value(value) => {
            if let Value::Boolean(flag) = value.value {
                // sqlparser prints booleans in lower case; duckdb output uses TRUE and FALSE.
                *expr = Expr::Identifier(Ident::new(if flag { "TRUE" } else { "FALSE" }));
            }
        }
        _ => {}
    }
}

pub(super) fn finish(sql: String) -> String {
    sql
}

/// Function names duckdb prints under another name (sqlglot `DuckDBGenerator.TRANSFORMS`).
fn function_rename(name: &str) -> Option<&'static str> {
    match name.to_ascii_uppercase().as_str() {
        "MIN_BY" => Some("ARG_MIN"),
        "MAX_BY" => Some("ARG_MAX"),
        _ => None,
    }
}

/// Maps a type to its duckdb name, recursing into struct fields and array elements.
// py: sqlglot/generators/duckdb.py TYPE_MAPPING, TYPE_PARAM_SETTINGS
fn map_type(data_type: &mut DataType) {
    match data_type {
        DataType::Struct(fields, kind) => {
            for field in fields {
                map_type(&mut field.field_type);
            }
            *kind = StructBracketKind::Parentheses;
        }
        DataType::Array(
            ArrayElemTypeDef::AngleBracket(inner)
            | ArrayElemTypeDef::SquareBracket(inner, _)
            | ArrayElemTypeDef::Parenthesis(inner)
            | ArrayElemTypeDef::ParenthesisNotNull(inner)
            | ArrayElemTypeDef::Qualified(inner, _),
        ) => map_type(inner),
        _ => {
            if let Some(mapped) = scalar_type(data_type) {
                *data_type = mapped;
            }
        }
    }
}

fn scalar_type(data_type: &DataType) -> Option<DataType> {
    Some(match data_type {
        DataType::Int8(_) | DataType::Int64 => DataType::BigInt(None),
        DataType::Int2(_) | DataType::Int16 => DataType::SmallInt(None),
        DataType::Int4(_) | DataType::Int32 | DataType::Integer(_) | DataType::Signed => {
            DataType::Int(None)
        }
        DataType::HugeInt => custom("INT128"),
        DataType::UHugeInt => custom("UINT128"),
        DataType::Float4 | DataType::Float32 | DataType::Real => DataType::Real,
        DataType::Float(ExactNumberInfo::None) => DataType::Real,
        DataType::Float8 | DataType::Float64 | DataType::DoublePrecision => {
            DataType::Double(ExactNumberInfo::None)
        }
        DataType::Numeric(info) | DataType::Decimal(info) | DataType::Dec(info) => {
            DataType::Decimal(with_default(info, 18, 3))
        }
        DataType::BigNumeric(info) | DataType::BigDecimal(info) => {
            DataType::Decimal(with_default(info, 38, 5))
        }
        DataType::Char(_)
        | DataType::Character(_)
        | DataType::CharacterVarying(_)
        | DataType::CharVarying(_)
        | DataType::Varchar(_)
        | DataType::Nvarchar(_)
        | DataType::String(_) => DataType::Text,
        DataType::Binary(_)
        | DataType::Varbinary(_)
        | DataType::Blob(_)
        | DataType::Bytes(_)
        | DataType::Bytea => DataType::Blob(None),
        DataType::Datetime(_) | DataType::TimestampNtz(_) => {
            DataType::Timestamp(None, TimezoneInfo::None)
        }
        DataType::JSONB => DataType::JSON,
        _ => return None,
    })
}

/// A type name sqlparser has no variant for, printed as written.
fn custom(name: &str) -> DataType {
    DataType::Custom(ObjectName::from(vec![Ident::new(name)]), Vec::new())
}

/// DECIMAL precision and scale, filling in sqlglot's defaults when the type has none.
fn with_default(info: &ExactNumberInfo, precision: u64, scale: i64) -> ExactNumberInfo {
    match info {
        ExactNumberInfo::None => ExactNumberInfo::PrecisionAndScale(precision, scale),
        ExactNumberInfo::Precision(p) => ExactNumberInfo::Precision((*p).min(precision)),
        ExactNumberInfo::PrecisionAndScale(p, s) => {
            ExactNumberInfo::PrecisionAndScale((*p).min(precision), *s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::with_sqlparser;
    use crate::transpile::TranspileError;

    fn duck(sql: &str) -> Result<String, TranspileError> {
        with_sqlparser(sql, "duckdb", "duckdb").map(|mut out| out.remove(0))
    }

    #[test]
    fn maps_integer_and_text_types() -> Result<(), TranspileError> {
        assert_eq!(duck("SELECT CAST(x AS INT64)")?, "SELECT CAST(x AS BIGINT)");
        assert_eq!(
            duck("SELECT CAST(x AS INT16)")?,
            "SELECT CAST(x AS SMALLINT)"
        );
        assert_eq!(duck("SELECT CAST(x AS INTEGER)")?, "SELECT CAST(x AS INT)");
        assert_eq!(
            duck("SELECT CAST(x AS HUGEINT)")?,
            "SELECT CAST(x AS INT128)"
        );
        assert_eq!(
            duck("SELECT CAST(x AS VARCHAR(5))")?,
            "SELECT CAST(x AS TEXT)"
        );
        assert_eq!(duck("SELECT CAST(x AS BYTEA)")?, "SELECT CAST(x AS BLOB)");
        Ok(())
    }

    #[test]
    fn maps_decimal_defaults_and_clamps_bignumeric() -> Result<(), TranspileError> {
        assert_eq!(
            duck("SELECT CAST(x AS NUMERIC)")?,
            "SELECT CAST(x AS DECIMAL(18,3))"
        );
        assert_eq!(
            duck("SELECT CAST(x AS BIGDECIMAL)")?,
            "SELECT CAST(x AS DECIMAL(38,5))"
        );
        assert_eq!(
            duck("SELECT CAST(x AS BIGNUMERIC(76, 38))")?,
            "SELECT CAST(x AS DECIMAL(38,38))"
        );
        Ok(())
    }

    #[test]
    fn maps_struct_and_create_table_types() -> Result<(), TranspileError> {
        assert_eq!(
            duck("CREATE TABLE t (a STRUCT(x INT64, y STRING))")?,
            "CREATE TABLE t (a STRUCT(x BIGINT, y TEXT))"
        );
        Ok(())
    }

    #[test]
    fn prints_booleans_and_renames_functions() -> Result<(), TranspileError> {
        assert_eq!(duck("SELECT TRUE, FALSE")?, "SELECT TRUE, FALSE");
        assert_eq!(duck("SELECT MIN_BY(v, ts)")?, "SELECT ARG_MIN(v, ts)");
        assert_eq!(duck("SELECT MAX_BY(v, ts)")?, "SELECT ARG_MAX(v, ts)");
        Ok(())
    }
}
