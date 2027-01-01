//! Parses JSON path strings into `JSONPath` trees.

use std::error::Error;
use std::fmt;

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialect_tokenizers::{
    json_path_single_dot_is_wildcard, jsonpath_tokenizer_config, jsonpath_var_tokens,
};
use crate::dialects::DIALECTS;
use crate::errors::{ParseError, TokenError};
use crate::tokenizer_core::cached;
use crate::tokens::{Token, TokenType};

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum JsonPathError {
    Parse(ParseError),
    Token(TokenError),
    UnknownDialect(String),
    /// Raised when the path ends in `?` or `(`.
    Index,
}

impl fmt::Display for JsonPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JsonPathError::Parse(error) => error.fmt(f),
            JsonPathError::Token(error) => error.fmt(f),
            JsonPathError::UnknownDialect(name) => write!(f, "Unknown dialect '{name}'."),
            JsonPathError::Index => f.write_str("list index out of range"),
        }
    }
}

impl Error for JsonPathError {}

struct Parser<'a> {
    ast: Ast,
    path: &'a str,
    tokens: Vec<Token>,
    var_tokens: &'static [TokenType],
    i: usize,
}

impl Parser<'_> {
    fn curr(&self) -> Option<TokenType> {
        self.tokens.get(self.i).map(|token| token.token_type)
    }

    fn prev(&self) -> &Token {
        &self.tokens[self.i - 1]
    }

    fn error(&self, message: &str) -> JsonPathError {
        let message = format!("{message} at index {}: {}", self.i, self.path);
        JsonPathError::Parse(ParseError::with_errors(&message, Vec::new()))
    }

    fn matches(&mut self, token_type: TokenType) -> bool {
        let found = self.curr() == Some(token_type);
        self.i += usize::from(found);
        found
    }

    fn match_var(&mut self) -> bool {
        let found = self.curr().is_some_and(|t| self.var_tokens.contains(&t));
        self.i += usize::from(found);
        found
    }

    fn node(&mut self, kind: Kind, args: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
        Value::Node(self.ast.create(kind, args))
    }

    // py: jsonpath.py::parse._parse_literal
    fn literal(&mut self) -> Result<Value, JsonPathError> {
        if self.matches(TokenType::STRING) || self.matches(TokenType::IDENTIFIER) {
            return Ok(self.prev().text.as_str().into());
        }
        if self.matches(TokenType::STAR) {
            return Ok(self.node(Kind::JSONPathWildcard, []));
        }
        if self.matches(TokenType::PLACEHOLDER) || self.matches(TokenType::L_PAREN) {
            let script = self.prev().text == "(";
            let start = self.i;
            loop {
                if self.matches(TokenType::L_BRACKET) {
                    self.bracket()?; // nested call which we can throw away
                }
                if matches!(self.curr(), Some(TokenType::R_BRACKET) | None) {
                    break;
                }
                self.i += 1;
            }
            let kind = if script {
                Kind::JSONPathScript
            } else {
                Kind::JSONPathFilter
            };
            let from = self.tokens.get(start).ok_or(JsonPathError::Index)?.start;
            let end = match self.tokens.get(self.i).or(self.tokens.last()) {
                Some(token) => token.end,
                None => return Err(JsonPathError::Index),
            };
            let this = slice(self.path, from, end);
            return Ok(self.node(kind, [("this", this.into())]));
        }

        let mut number = String::new();
        if self.matches(TokenType::DASH) {
            number.push('-');
        }
        if self.matches(TokenType::NUMBER) {
            number.push_str(&self.prev().text);
        }
        if number.is_empty() {
            return Ok(Value::Bool(false));
        }
        py_int(&number).ok_or_else(|| self.error(&format!("Invalid integer index: {number}")))
    }

    // py: jsonpath.py::parse._parse_slice
    fn slice_(&mut self) -> Result<Value, JsonPathError> {
        ferrosql_base::helper::maybe_grow(|| {
            let start = self.literal()?;
            let mut rest = [Value::None, Value::None];
            for part in &mut rest {
                if self.matches(TokenType::COLON) {
                    *part = self.literal()?;
                }
            }
            let [end, step] = rest;
            if end.is_none() && step.is_none() {
                return Ok(start);
            }
            let args = [("start", start), ("end", end), ("step", step)];
            Ok(self.node(Kind::JSONPathSlice, args))
        })
    }

    // py: jsonpath.py::parse._parse_bracket
    fn bracket(&mut self) -> Result<NodeId, JsonPathError> {
        ferrosql_base::helper::maybe_grow(|| {
            let literal = self.slice_()?;
            if literal == Value::Bool(false) {
                return Err(self.error("Cannot have empty segment"));
            }
            let mut indexes = vec![literal];
            while self.matches(TokenType::COMMA) {
                let literal = self.slice_()?;
                if literal != Value::Bool(false) {
                    indexes.push(literal);
                }
            }
            let node = if indexes.len() == 1 {
                let index = indexes.remove(0);
                let kind = match &index {
                    Value::Str(_) => Kind::JSONPathKey,
                    Value::Node(id)
                        if self
                            .ast
                            .is_any(*id, &[Kind::JSONPathScript, Kind::JSONPathFilter]) =>
                    {
                        Kind::JSONPathSelector
                    }
                    _ => Kind::JSONPathSubscript,
                };
                make!(self.ast, kind, this = index)
            } else {
                make!(
                    self.ast,
                    Kind::JSONPathUnion,
                    expressions = Value::List(indexes)
                )
            };
            if !self.matches(TokenType::R_BRACKET) {
                return Err(self.error("Expected TokenType.R_BRACKET"));
            }
            Ok(node)
        })
    }

    /// Consumes a run of var tokens and returns its source text, spaces included.
    // py: jsonpath.py::parse._parse_var_text
    fn var_text(&mut self) -> String {
        let prev_index = self.i.checked_sub(2);
        while self.match_var() {}
        let start = prev_index.map_or(0, |index| self.tokens[index].end + 1);
        let end = self
            .tokens
            .get(self.i)
            .map_or(usize::MAX, |token| token.start);
        slice(self.path, start, end)
    }
}

/// Parses an optional `-` and digits; `None` when they do not parse.
fn py_int(text: &str) -> Option<Value> {
    if let Ok(value) = text.parse() {
        return Some(Value::Int(value));
    }
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let sign = &text[..text.len() - digits.len()];
    let digits = digits.trim_start_matches('0');
    Some(Value::BigInt(format!("{sign}{digits}")))
}

fn slice(text: &str, start: usize, end: usize) -> String {
    text.chars().take(end).skip(start).collect()
}

// py: jsonpath.py::parse
/// Parses a JSON path string into a `JSONPath` tree.
pub fn parse(path: &str, dialect: &str) -> Result<(Ast, NodeId), JsonPathError> {
    // Building the settings costs far more than tokenizing a path, so only the cache does it
    if !DIALECTS.iter().any(|data| data.name == dialect) {
        return Err(JsonPathError::UnknownDialect(dialect.to_owned()));
    }
    let mut p = Parser {
        ast: Ast::new(),
        path,
        tokens: cached(
            &format!("jsonpath:{dialect}"),
            || jsonpath_tokenizer_config(dialect).unwrap_or_default(),
            |core| core.tokenize_once(path),
        )
        .map_err(JsonPathError::Token)?,
        var_tokens: jsonpath_var_tokens(dialect),
        i: 0,
    };

    // The AST always starts with a "root" element, so "field" is generated as "$.field".
    p.matches(TokenType::DOLLAR);
    let mut expressions = vec![p.node(Kind::JSONPathRoot, [])];

    while p.curr().is_some() {
        if p.matches(TokenType::DOT) || p.matches(TokenType::COLON) {
            let recursive = p.prev().text == "..";
            let value = if p.match_var() {
                p.var_text().into()
            } else if p.matches(TokenType::IDENTIFIER) {
                p.prev().text.as_str().into()
            } else if p.matches(TokenType::STAR) {
                p.node(Kind::JSONPathWildcard, [])
            } else {
                Value::None
            };
            if recursive {
                let node = p.node(Kind::JSONPathRecursive, [("this", value)]);
                expressions.push(node);
            } else if value.truthy() {
                let node = p.node(Kind::JSONPathKey, [("this", value)]);
                expressions.push(node);
            } else if !json_path_single_dot_is_wildcard(dialect) {
                return Err(p.error("Expected key name or * after DOT"));
            }
        } else if p.matches(TokenType::L_BRACKET) {
            let node = p.bracket()?;
            expressions.push(node.into());
        } else if p.match_var() {
            let text = p.var_text();
            let node = p.node(Kind::JSONPathKey, [("this", text.into())]);
            expressions.push(node);
        } else if p.matches(TokenType::IDENTIFIER) {
            let text = Value::from(p.prev().text.as_str());
            let node = p.node(Kind::JSONPathKey, [("this", text)]);
            expressions.push(node);
        } else if p.matches(TokenType::STAR) {
            let node = p.node(Kind::JSONPathWildcard, []);
            expressions.push(node);
        } else {
            let message = format!("Unexpected TokenType.{:?}", p.tokens[p.i].token_type);
            return Err(p.error(&message));
        }
    }

    let root = make!(
        p.ast,
        Kind::JSONPath,
        expressions = Value::List(expressions)
    );
    Ok((p.ast, root))
}

#[cfg(test)]
mod tests {
    use crate::dialect_tokenizers::jsonpath_tokenizer_config;
    use crate::dialects::DIALECTS;

    // `parse` rejects a dialect by name, so that it need not build its settings to find out
    #[test]
    fn every_dialect_has_jsonpath_settings() {
        for data in &DIALECTS {
            assert!(
                jsonpath_tokenizer_config(data.name).is_some(),
                "{}",
                data.name
            );
        }
        assert!(jsonpath_tokenizer_config("athena_trino").is_none());
    }
}
