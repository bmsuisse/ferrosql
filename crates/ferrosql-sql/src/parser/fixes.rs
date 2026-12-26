//! What the parser notes for the generator's fixes; see `docs/fixes.md`.

use crate::ast::{DType, FROM_DUCKDB, GROUP_SYNTAX, GROUPED, GroupSyntax, Kind, NodeId};
use crate::dialects::ParserClass;

use super::Parser;

impl Parser {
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

    /// Records in `meta`, which trees do not compare, what a function call says about its source.
    pub(super) fn note_call(&mut self, call: NodeId) {
        // A bitwise operation written as a function stays grouped, whatever infix precedence says.
        if self.ast[call].kind.is_bitwise_binary() {
            self.ast[call].meta.insert(GROUPED.into(), true);
        }
        if self.dialect.data.name == "duckdb"
            && self.ast.is_any(call, &[Kind::Log, Kind::Anonymous])
        {
            self.ast[call].meta.insert(FROM_DUCKDB.into(), true);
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
