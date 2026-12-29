//! Statements that fit no other topic.

use super::{Parser, Res};
use crate::ast::{Kind, Value};
use crate::tokens::TokenType;

impl Parser {
    // py: parser.py::Parser._parse_simplified_pivot
    pub fn parse_simplified_pivot(&mut self, is_unpivot: Option<bool>) -> Res {
        let this = self.parse_table(Default::default())?;
        // False without the keyword.
        let expressions: Value = match self.match_(TokenType::ON) {
            true => self.parse_csv(Self::parse_pivot_on)?.into(),
            false => false.into(),
        };
        let into = self.parse_unpivot_columns()?;
        let using: Value = match self.match_(TokenType::USING) {
            true => self
                .parse_csv(|parser| {
                    let aggregate = parser.parse_disjunction()?;
                    parser.parse_alias(aggregate, false)
                })?
                .into(),
            false => false.into(),
        };
        let group = self.parse_group()?;

        let pivot = node!(
            self,
            Kind::Pivot,
            this,
            expressions,
            using,
            group,
            unpivot = is_unpivot,
            into
        )?;
        if matches!(
            self.curr_type(),
            TokenType::ORDER_BY | TokenType::LIMIT | TokenType::OFFSET | TokenType::FETCH
        ) {
            let subquery = node!(self, Kind::Subquery, this = pivot)?;
            return self.parse_query_modifiers(Some(subquery));
        }
        Ok(Some(pivot))
    }

    fn parse_pivot_on(&mut self) -> Res {
        let this = self.parse_bitwise()?;
        if self.match_(TokenType::IN) {
            return self.nested(|p| p.parse_in(this, false));
        }
        if self.peek(TokenType::ALIAS) {
            return self.parse_alias(this, false);
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_unpivot_columns
    fn parse_unpivot_columns(&mut self) -> Res {
        if !self.match_(TokenType::INTO) {
            return Ok(None);
        }
        // py: a failed `_match_text_seq` leaves a non-None value, which is not a missing argument
        // A failed match is False, not a missing argument.
        let this: Value = match self.match_text_seq(&["NAME"]) {
            true => self.parse_column()?.into(),
            false => false.into(),
        };
        let expressions: Value = match self.match_text_seq(&["VALUE"]) {
            true => self.parse_csv(Self::parse_column)?.into(),
            false => false.into(),
        };
        node!(self, Kind::UnpivotColumns, this, expressions).map(Some)
    }
}
