//! Compact zero-copy span tokens for callers (such as Python's lazy `TokenList`) that defer
//! materializing `Token` strings until an element is inspected.

use crate::tokens::{Text, Token, TokenType};

const FLAG_QUOTED: u16 = 1;
const FLAG_OVERRIDE: u16 = 2;
const FLAG_COMMENTS: u16 = 4;

/// A token stored as byte spans into the original SQL string plus optional side-table indices.
#[derive(Clone, Copy, Debug)]
pub struct SpanToken {
    pub token_type: TokenType,
    flags: u16,
    pub start: u32,
    pub end: u32,
    pub line: u32,
    pub col: u32,
    pub text_idx: u32,
    pub comment_idx: u32,
}

impl SpanToken {
    #[inline]
    pub fn plain(
        token_type: TokenType,
        start: usize,
        end: usize,
        line: usize,
        col: usize,
        quoted: bool,
    ) -> Self {
        Self {
            token_type,
            flags: if quoted { FLAG_QUOTED } else { 0 },
            start: start as u32,
            end: end as u32,
            line: line as u32,
            col: col as u32,
            text_idx: u32::MAX,
            comment_idx: u32::MAX,
        }
    }

    #[inline]
    pub fn with_override(
        token_type: TokenType,
        start: usize,
        end: usize,
        line: usize,
        col: usize,
        text_idx: u32,
    ) -> Self {
        Self {
            token_type,
            flags: FLAG_OVERRIDE,
            start: start as u32,
            end: end as u32,
            line: line as u32,
            col: col as u32,
            text_idx,
            comment_idx: u32::MAX,
        }
    }

    #[inline]
    pub fn set_comment_idx(&mut self, idx: u32) {
        self.flags |= FLAG_COMMENTS;
        self.comment_idx = idx;
    }

    #[inline]
    pub fn is_quoted(self) -> bool {
        self.flags & FLAG_QUOTED != 0
    }

    #[inline]
    pub fn has_override(self) -> bool {
        self.flags & FLAG_OVERRIDE != 0
    }

    #[inline]
    pub fn has_comments(self) -> bool {
        self.flags & FLAG_COMMENTS != 0
    }
}

/// Compact token stream backed by byte offsets into the caller's SQL string.
#[derive(Clone, Debug, Default)]
pub struct SpanTokens {
    pub tokens: Vec<SpanToken>,
    pub overrides: Vec<Text>,
    pub comments: Vec<Vec<String>>,
}

impl SpanTokens {
    #[inline]
    pub fn with_capacity(tokens: usize) -> Self {
        Self {
            tokens: Vec::with_capacity(tokens),
            overrides: Vec::new(),
            comments: Vec::new(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    pub fn push_token(&mut self, token: Token) {
        let text_idx = self.overrides.len() as u32;
        self.overrides.push(token.text);
        let mut span = SpanToken::with_override(
            token.token_type,
            token.start,
            token.end,
            token.line,
            token.col,
            text_idx,
        );
        if !token.comments.is_empty() {
            let idx = self.comments.len() as u32;
            self.comments.push(token.comments);
            span.set_comment_idx(idx);
        }
        self.tokens.push(span);
    }

    pub fn from_tokens(tokens: Vec<Token>) -> Self {
        let mut out = Self::with_capacity(tokens.len());
        for token in tokens {
            out.push_token(token);
        }
        out
    }

    pub fn to_token(&self, sql: &str, idx: usize) -> Option<Token> {
        let span = *self.tokens.get(idx)?;
        let text = if span.has_override() {
            self.overrides.get(span.text_idx as usize)?.clone()
        } else {
            let start = span.start as usize;
            let end = span.end as usize;
            let slice = if span.is_quoted() {
                sql.get(start + 1..end).unwrap_or("")
            } else {
                sql.get(start..=end).unwrap_or("")
            };
            Text::from(slice)
        };
        let comments = if span.has_comments() {
            self.comments
                .get(span.comment_idx as usize)
                .cloned()
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Some(Token {
            token_type: span.token_type,
            text,
            line: span.line as usize,
            col: span.col as usize,
            start: span.start as usize,
            end: span.end as usize,
            comments,
        })
    }

    pub fn into_tokens(self, sql: &str) -> Vec<Token> {
        (0..self.tokens.len())
            .filter_map(|i| self.to_token(sql, i))
            .collect()
    }
}
