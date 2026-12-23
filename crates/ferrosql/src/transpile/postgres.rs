//! postgres: parser choice and rewrites. See the module docs in `mod.rs`.

use sqlparser::ast::{
    Array, BinaryOperator, CastKind, DataType, DateTimeField, Expr, ExtractSyntax, Function,
    FunctionArg, FunctionArgExpr, FunctionArgumentList, FunctionArguments, Ident, ObjectName,
    OrderByExpr, OrderByOptions, Statement, UnaryOperator,
};
use sqlparser::dialect::{Dialect, PostgreSqlDialect};

pub(super) fn dialect() -> Box<dyn Dialect> {
    Box::new(PostgreSqlDialect {})
}

pub(super) fn read_statement(_statement: &mut Statement) {}

pub(super) fn read_expr(_expr: &mut Expr) {}

pub(super) fn write_statement(_statement: &mut Statement) {}

pub(super) fn write_expr(expr: &mut Expr) {
    if let Some(new) = rewrite(expr) {
        *expr = new;
    }
}

pub(super) fn finish(sql: String) -> String {
    sql
}

/// The replacement for `expr`, if a Postgres rule applies to it.
fn rewrite(expr: &Expr) -> Option<Expr> {
    Some(match expr {
        // Array literals print as `ARRAY[..]`.
        Expr::Array(array) if !array.named => Expr::Array(Array {
            elem: array.elem.clone(),
            named: true,
        }),
        // `x::T` becomes `CAST(x AS T)`.
        Expr::Cast {
            kind: CastKind::DoubleColon,
            expr,
            data_type,
            format,
        } => cast(CastKind::Cast, expr, data_type, format.clone()),
        // `DATE '2020-01-01'` becomes `CAST('2020-01-01' AS DATE)`.
        Expr::TypedString(typed) if !matches!(typed.data_type, DataType::Interval { .. }) => {
            Expr::Cast {
                kind: CastKind::Cast,
                expr: Box::new(Expr::Value(typed.value.clone())),
                data_type: typed.data_type.clone(),
                format: None,
            }
        }
        // `NOT x !~ y` style operators print as `NOT x ~ y`.
        Expr::BinaryOp {
            left,
            op: BinaryOperator::PGRegexNotMatch,
            right,
        } => negate(regex(BinaryOperator::PGRegexMatch, left, right)),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::PGRegexNotIMatch,
            right,
        } => negate(regex(BinaryOperator::PGRegexIMatch, left, right)),
        Expr::SimilarTo {
            negated: true,
            expr,
            pattern,
            escape_char,
        } => negate(Expr::Nested(Box::new(Expr::SimilarTo {
            negated: false,
            expr: expr.clone(),
            pattern: pattern.clone(),
            escape_char: escape_char.clone(),
        }))),
        Expr::Function(function) => return rewrite_function(function),
        _ => return None,
    })
}

fn rewrite_function(function: &Function) -> Option<Expr> {
    let name = function.name.to_string().to_uppercase();
    let args = positional_args(function)?;
    Some(match (name.as_str(), args.as_slice()) {
        ("JSON_EXTRACT", [json, path]) => {
            call("JSON_EXTRACT_PATH", vec![json.clone(), path.clone()])
        }
        ("JSON_EXTRACT_STRING", [json, path]) => {
            call("JSON_EXTRACT_PATH_TEXT", vec![json.clone(), path.clone()])
        }
        ("LIST_CONCAT", [left, right]) => call("ARRAY_CAT", vec![left.clone(), right.clone()]),
        ("LIST_HAS_ANY", [left, right]) => Expr::BinaryOp {
            left: Box::new(left.clone()),
            op: BinaryOperator::PGOverlap,
            right: Box::new(right.clone()),
        },
        ("XOR", [left, right]) => Expr::BinaryOp {
            left: Box::new(left.clone()),
            op: BinaryOperator::PGBitwiseXor,
            right: Box::new(right.clone()),
        },
        ("DAYOFWEEK", [date]) => Expr::Extract {
            field: DateTimeField::Dow,
            syntax: ExtractSyntax::From,
            expr: Box::new(date.clone()),
        },
        ("REGEXP_MATCHES", [text, pattern]) => regex(BinaryOperator::PGRegexMatch, text, pattern),
        ("REGEXP_MATCHES", [text, pattern, flags]) => {
            let Expr::Value(value) = flags else {
                return None;
            };
            let flags = value.value.clone().into_string()?;
            let op = if flags.contains('i') && !flags.contains('c') {
                BinaryOperator::PGRegexIMatch
            } else {
                BinaryOperator::PGRegexMatch
            };
            regex(op, text, pattern)
        }
        ("QUANTILE_CONT", [value, fraction]) => percentile("PERCENTILE_CONT", value, fraction),
        ("QUANTILE_DISC", [value, fraction]) => percentile("PERCENTILE_DISC", value, fraction),
        _ => return None,
    })
}

/// Positional argument expressions, or `None` when a call has named, wildcard or clause arguments.
fn positional_args(function: &Function) -> Option<Vec<Expr>> {
    let FunctionArguments::List(list) = &function.args else {
        return None;
    };
    if !list.clauses.is_empty() {
        return None;
    }
    list.args
        .iter()
        .map(|arg| match arg {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => Some(expr.clone()),
            _ => None,
        })
        .collect()
}

fn call(name: &str, args: Vec<Expr>) -> Expr {
    Expr::Function(Function {
        name: ObjectName::from(vec![Ident::new(name)]),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args: args
                .into_iter()
                .map(|arg| FunctionArg::Unnamed(FunctionArgExpr::Expr(arg)))
                .collect(),
            clauses: vec![],
        }),
        within_group: vec![],
        filter: None,
        null_treatment: None,
        over: None,
    })
}

fn percentile(name: &str, value: &Expr, fraction: &Expr) -> Expr {
    let Expr::Function(mut function) = call(name, vec![fraction.clone()]) else {
        unreachable!("call always builds a function")
    };
    function.within_group = vec![OrderByExpr {
        expr: value.clone(),
        options: OrderByOptions::default(),
        with_fill: None,
    }];
    Expr::Function(function)
}

fn regex(op: BinaryOperator, left: &Expr, right: &Expr) -> Expr {
    Expr::BinaryOp {
        left: Box::new(left.clone()),
        op,
        right: Box::new(right.clone()),
    }
}

fn negate(expr: Expr) -> Expr {
    Expr::UnaryOp {
        op: UnaryOperator::Not,
        expr: Box::new(expr),
    }
}

fn cast(
    kind: CastKind,
    expr: &Expr,
    data_type: &DataType,
    format: Option<sqlparser::ast::CastFormat>,
) -> Expr {
    Expr::Cast {
        kind,
        expr: Box::new(expr.clone()),
        data_type: data_type.clone(),
        format,
    }
}

#[cfg(test)]
mod tests {
    use crate::transpile::with_sqlparser;

    fn pg(sql: &str) -> String {
        with_sqlparser(sql, "", "postgres")
            .expect("parses")
            .remove(0)
    }

    #[test]
    fn array_literal_is_named() {
        assert_eq!(pg("SELECT [1, 2]"), "SELECT ARRAY[1, 2]");
    }

    #[test]
    fn double_colon_cast_becomes_cast() {
        assert_eq!(pg("SELECT x::BIGINT"), "SELECT CAST(x AS BIGINT)");
    }

    #[test]
    fn typed_string_becomes_cast() {
        assert_eq!(
            pg("SELECT DATE '2017-01-01'"),
            "SELECT CAST('2017-01-01' AS DATE)"
        );
    }

    #[test]
    fn json_extract_functions_are_renamed() {
        assert_eq!(
            pg("SELECT JSON_EXTRACT_STRING(j, 'a.b')"),
            "SELECT JSON_EXTRACT_PATH_TEXT(j, 'a.b')"
        );
        assert_eq!(
            pg("SELECT JSON_EXTRACT(j, '[0]')"),
            "SELECT JSON_EXTRACT_PATH(j, '[0]')"
        );
    }

    #[test]
    fn list_functions_map_to_array_operators() {
        assert_eq!(
            pg("SELECT LIST_CONCAT([1, 2], [3, 4])"),
            "SELECT ARRAY_CAT(ARRAY[1, 2], ARRAY[3, 4])"
        );
        assert_eq!(
            pg("SELECT LIST_HAS_ANY([1, 2, 3], [1, 2])"),
            "SELECT ARRAY[1, 2, 3] && ARRAY[1, 2]"
        );
    }

    #[test]
    fn regexp_matches_picks_case_operator() {
        assert_eq!(
            pg("SELECT REGEXP_MATCHES('ThOmAs', 'thomas', 'i')"),
            "SELECT 'ThOmAs' ~* 'thomas'"
        );
        assert_eq!(pg("SELECT REGEXP_MATCHES(x, 'a', 'ic')"), "SELECT x ~ 'a'");
        assert_eq!(pg("SELECT REGEXP_MATCHES(x, 'a', '')"), "SELECT x ~ 'a'");
    }

    #[test]
    fn negated_regex_and_similar_to_wrap_in_not() {
        assert_eq!(pg("SELECT x !~ y"), "SELECT NOT x ~ y");
        assert_eq!(
            pg("SELECT 'xabc' NOT SIMILAR TO 'abc'"),
            "SELECT NOT ('xabc' SIMILAR TO 'abc')"
        );
    }

    #[test]
    fn xor_and_dayofweek_and_quantile() {
        assert_eq!(pg("SELECT XOR(a, b)"), "SELECT a # b");
        assert_eq!(
            pg("SELECT DAYOFWEEK(d) * 2"),
            "SELECT EXTRACT(DOW FROM d) * 2"
        );
        assert_eq!(
            pg("SELECT QUANTILE_CONT(x, q) FROM t"),
            "SELECT PERCENTILE_CONT(q) WITHIN GROUP (ORDER BY x) FROM t"
        );
    }
}
