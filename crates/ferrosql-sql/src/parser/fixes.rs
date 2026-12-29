//! What the parser notes for the generator's fixes; see `docs/fixes.md`.

use crate::ast::{
    DType, FROM_DUCKDB, FROM_SPARK, GROUP_SYNTAX, GROUPED, GroupSyntax, Kind, LIKE_ESCAPE, NodeId,
    VALUE_WORD, VALUE_WORDS,
};
use crate::dialects::ParserClass;

use super::Parser;

impl Parser {
    /// Marks what Spark or Databricks wrote, a call or a type.
    pub(super) fn note_spark(&mut self, node: NodeId) {
        if matches!(self.dialect.data.name, "spark" | "databricks") {
            self.ast[node].meta.insert(FROM_SPARK.into(), true);
        }
    }

    /// Marks tables and unqualified `user` columns whose name PostgreSQL reads as a value.
    pub(super) fn note_value_words(&mut self, statements: &[Option<NodeId>]) {
        let dialect = self.dialect.data.name;
        let marks: Vec<(NodeId, bool)> = statements
            .iter()
            .flatten()
            .flat_map(|&statement| self.ast.walk(statement, false))
            .filter_map(|node| {
                let column = match self.ast[node].kind {
                    Kind::Table => false,
                    Kind::Column if !self.ast.get(node, "table").truthy() => true,
                    _ => return None,
                };
                let name = self.ast.child(node, "this")?;
                if !self.ast.is(name, Kind::Identifier) || self.ast.get(name, "quoted").truthy() {
                    return None;
                }
                let word = self.ast.name(name).to_ascii_lowercase();
                if !column {
                    return VALUE_WORDS.contains(&word.as_str()).then_some((name, true));
                }
                // T-SQL's `USER` is the current user too
                if word != "user" || matches!(dialect, "tsql" | "fabric") {
                    return None;
                }
                let known = matches!(dialect, "spark" | "spark2" | "databricks" | "hive");
                Some((name, known))
            })
            .collect();
        for (name, known) in marks {
            self.ast[name].meta.insert(VALUE_WORD.into(), known);
        }
    }

    /// Presto and Trino type `DECIMAL '1.23'` by its digits, while a cast to `DECIMAL` has scale 0.
    pub(super) fn size_decimal_literal(&mut self, literal: NodeId, data_type: NodeId) {
        if !self.class.lineage().contains(&ParserClass::Presto)
            || !self.ast.is_type(data_type, &[DType::DECIMAL])
            || !self.ast.expressions(data_type).is_empty()
            || !self.ast.is_string(literal)
        {
            return;
        }
        // Trino allows `_` between digits, but not in a cast from a string.
        let text = self.ast.name(literal).replace('_', "");
        let digits = text.strip_prefix(['+', '-']).unwrap_or(&text);
        let (integer, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        let precision = integer.len() + fraction.len();
        let numeric = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
        if !(1..=38).contains(&precision) || !numeric(integer) || !numeric(fraction) {
            return;
        }
        let params = [precision, fraction.len()].map(|size| {
            let this = self.ast.number(&size.to_string());
            make!(self.ast, Kind::DataTypeParam, this)
        });
        self.ast.set(data_type, "expressions", params.to_vec());
        self.ast.set(literal, "this", text);
    }

    /// Marks the clauses of a DuckDB statement which its generator drops for other sources.
    pub(super) fn note_properties(&mut self, properties: &[NodeId], kinds: &[Kind]) {
        if self.dialect.data.name != "duckdb" {
            return;
        }
        for &property in properties {
            if self.ast.is_any(property, kinds) {
                self.ast[property].meta.insert(FROM_DUCKDB.into(), true);
            }
        }
    }

    /// Notes whether the backslash of a `LIKE` pattern escapes, as it does not in DuckDB.
    pub(super) fn note_like(&mut self, like: NodeId) {
        if !self.ast.is_any(like, &[Kind::Like, Kind::ILike]) {
            return;
        }
        let escapes = match self.dialect.data.name {
            "spark" | "spark2" | "databricks" | "hive" | "postgres" => true,
            "duckdb" => false,
            _ => return,
        };
        let pattern = self.ast.child(like, "expression");
        let backslash = pattern.is_some_and(|pattern| {
            self.ast
                .walk(pattern, false)
                .any(|node| self.ast.is_string(node) && self.ast.name(node).contains('\\'))
        });
        if backslash {
            self.ast[like].meta.insert(LIKE_ESCAPE.into(), escapes);
        }
    }

    /// Records in `meta`, which trees do not compare, what a function call says about its source.
    pub(super) fn note_call(&mut self, mut call: NodeId) {
        // `f(x) OVER (...)` and `f(x) FILTER (...)` arrive as the outer node.
        let outer = [
            Kind::Window,
            Kind::Filter,
            Kind::IgnoreNulls,
            Kind::RespectNulls,
        ];
        while let Some(inner) = self
            .ast
            .child(call, "this")
            .filter(|_| self.ast.is_any(call, &outer))
        {
            call = inner;
        }
        self.note_like(call);
        // A bitwise operation written as a function stays grouped, whatever infix precedence says.
        if self.ast[call].kind.is_bitwise_binary() {
            self.ast[call].meta.insert(GROUPED.into(), true);
        }
        let meaning = [
            Kind::Log,
            Kind::Anonymous,
            Kind::ArgMax,
            Kind::ArgMin,
            Kind::Dayname,
            Kind::Monthname,
            Kind::ArrayAgg,
            Kind::Avg,
            Kind::Quantile,
            Kind::Corr,
            Kind::RegrSlope,
            Kind::ArrayConcat,
            Kind::ArrayDistinct,
            Kind::ArrayPosition,
            Kind::GenerateSeries,
            Kind::IsNan,
            Kind::JSONKeys,
            Kind::TimeToUnix,
            Kind::UnixToTime,
            Kind::ToBinary,
            Kind::Hash,
            Kind::Extract,
            Kind::ArrayFilter,
            Kind::Transform,
            Kind::Left,
            Kind::Right,
            Kind::Substring,
            Kind::TimeToStr,
        ];
        if self.dialect.data.name == "duckdb" && self.ast.is_any(call, &meaning) {
            self.ast[call].meta.insert(FROM_DUCKDB.into(), true);
        }
        if self.ast.is_any(
            call,
            &[
                Kind::StrPosition,
                Kind::Quantile,
                Kind::Reduce,
                Kind::TimestampTrunc,
                Kind::ArrayFilter,
                Kind::Transform,
            ],
        ) {
            self.note_spark(call);
        }
        // the fields of a date are named and counted differently
        if self.ast.is(call, Kind::Extract)
            || self.ast.is(call, Kind::Anonymous)
                && self.ast.name(call).eq_ignore_ascii_case("DATE_PART")
        {
            self.note_spark(call);
        }
        // parsed from elsewhere is `false`, as a tree built by hand keeps sqlglot's text
        if self.ast.is(call, Kind::DateTrunc) {
            let spark = matches!(
                self.dialect.data.name,
                "spark" | "spark2" | "databricks" | "hive"
            );
            self.ast[call].meta.insert(FROM_SPARK.into(), spark);
        }
        if !self.ast.is(call, Kind::RegexpReplace) {
            return;
        }
        let refers = self
            .ast
            .child(call, "replacement")
            .filter(|&node| self.ast.is(node, Kind::Literal))
            .is_some_and(|node| self.ast.name(node).contains(['$', '\\']));
        if let Some(syntax) = GroupSyntax::of(self.dialect.data.name).filter(|_| refers) {
            self.ast[call]
                .meta
                .insert(GROUP_SYNTAX.into(), syntax.mark());
        }
    }
}
