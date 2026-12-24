//! `parser.py` statements which fit no other topic.

use super::{Parser, Res};
use crate::ast::{Kind, NodeId, Value};
use crate::tokens::{Token, TokenType};

impl Parser {
    // py: parser.py::Parser._parse_simplified_pivot
    pub fn parse_simplified_pivot(&mut self, is_unpivot: Option<bool>) -> Res {
        let this = self.parse_table(Default::default())?;
        // `_match(...) and ...`: the arg is `False` without the keyword
        let expressions: Value = match self.match_(TokenType::ON) {
            true => self.parse_csv(Self::parse_pivot_on)?.into(),
            false => false.into(),
        };
        let into = self.parse_unpivot_columns()?;
        let using: Value = match self.match_(TokenType::USING) {
            true => self
                .parse_csv(|parser| {
                    let column = parser.parse_column()?;
                    parser.parse_alias(column, false)
                })?
                .into(),
            false => false.into(),
        };
        let group = self.parse_group()?;

        let args = [
            ("this", this.into()),
            ("expressions", expressions),
            ("using", using),
            ("group", group.into()),
            ("unpivot", is_unpivot.into()),
            ("into", into.into()),
        ];
        self.expression(Kind::Pivot, args).map(Some)
    }

    /// `_parse_on` inside `_parse_simplified_pivot`.
    fn parse_pivot_on(&mut self) -> Res {
        let this = self.parse_bitwise()?;
        // PIVOT ... ON col IN (row_val1, row_val2)
        if self.match_(TokenType::IN) {
            return self.parse_in(this, false);
        }
        // UNPIVOT ... ON (col1, col2, col3) AS row_val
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
        let this = match self.match_text_seq(&["NAME"]) {
            true => self.parse_column()?,
            false => None,
        };
        let expressions = match self.match_text_seq(&["VALUE"]) {
            true => Some(self.parse_csv(Self::parse_column)?),
            false => None,
        };
        let args = [("this", this.into()), ("expressions", expressions.into())];
        self.expression(Kind::UnpivotColumns, args).map(Some)
    }

    // py: parser.py::Parser._parse_session_parameter
    pub fn parse_session_parameter(&mut self) -> Res<NodeId> {
        let mut kind = None;
        let mut this = match self.parse_id_var(true, None)? {
            Some(id) => Some(id),
            None => self.parse_primary()?,
        };
        if let Some(scope) = this
            && self.match_(TokenType::DOT)
        {
            kind = Some(self.ast.name(scope).to_owned());
            this = match self.parse_var(false, None, false)? {
                Some(var) => Some(var),
                None => self.parse_primary()?,
            };
        }
        let args = [("this", this.into()), ("kind", kind.into())];
        self.expression(Kind::SessionParameter, args)
    }

    // py: parser.py::Parser._parse_introducer
    pub fn parse_introducer(&mut self, token: &Token) -> Res<NodeId> {
        match self.parse_primary()? {
            Some(literal) => {
                let args = [
                    ("this", token.text.as_str().into()),
                    ("expression", literal.into()),
                ];
                let node = self.ast.create(Kind::Introducer, args);
                self.finish_at(node, token, Vec::new())
            }
            None => self.identifier_expression(None),
        }
    }
}
