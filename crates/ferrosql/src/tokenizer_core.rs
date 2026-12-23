use std::fmt;

use crate::tokens::{Token, TokenType, TokenizerConfig};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenError {
    pub message: String,
    pub start: usize,
    pub end: usize,
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TokenError {}

/// py: sqlglot.tokenizer_core::TokenizerCore::tokenize
pub fn tokenize(sql: &str, config: &TokenizerConfig) -> Result<Vec<Token>, TokenError> {
    let chars: Vec<char> = sql.chars().collect();
    let mut tokens = Vec::new();
    let (mut pos, mut line, mut col) = (0, 1, 0);
    let mut comments = Vec::new();
    while pos < chars.len() {
        let start = pos;
        let ch = chars[pos];
        if ch.is_whitespace() {
            pos += 1;
            if ch == '\n' || ch == '\r' {
                if ch != '\r' || chars.get(pos) != Some(&'\n') {
                    line += 1;
                    col = 0;
                }
            } else {
                col += 1;
            }
            continue;
        }
        let token_line = line;
        let token_col = col + 1;
        let mut text = String::new();
        let token_type;
        if ch.is_ascii_digit() {
            pos += 1;
            while pos < chars.len() && (chars[pos].is_ascii_digit() || chars[pos] == '.') {
                pos += 1;
            }
            token_type = TokenType::NUMBER;
        } else if let Some(end) = config.identifiers.get(&ch) {
            pos += 1;
            let mut value = String::new();
            while pos < chars.len() && chars[pos] != *end {
                if chars[pos] == '\\' && pos + 1 < chars.len() {
                    pos += 1;
                }
                value.push(chars[pos]);
                pos += 1;
            }
            if pos == chars.len() {
                return Err(TokenError {
                    message: format!("Missing {end} from {line}:{start}"),
                    start,
                    end: pos,
                });
            }
            pos += 1;
            text = value;
            token_type = TokenType::IDENTIFIER;
        } else if let Some(end) = config.quotes.get(&ch) {
            pos += 1;
            let mut value = String::new();
            while pos < chars.len() {
                if chars[pos] == *end {
                    if chars.get(pos + 1) == Some(end) {
                        value.push(*end);
                        pos += 2;
                        continue;
                    }
                    pos += 1;
                    break;
                }
                value.push(chars[pos]);
                pos += 1;
            }
            if pos == chars.len() && chars.last() != Some(end) {
                return Err(TokenError {
                    message: format!("Missing {end} from {line}:{start}"),
                    start,
                    end: pos,
                });
            }
            text = value;
            token_type = TokenType::STRING;
        } else {
            let mut matched = None;
            for (operator, typ) in &config.keywords {
                let op: Vec<char> = operator.chars().collect();
                if op.len() > 1
                    && chars[start..].starts_with(&op)
                    && matched.is_none_or(|(n, _)| op.len() > n)
                {
                    matched = Some((op.len(), *typ));
                }
            }
            if let Some((len, typ)) = matched {
                pos += len;
                token_type = typ;
            } else if let Some(typ) = config.single_tokens.get(&ch) {
                pos += 1;
                token_type = *typ;
            } else if ch.is_alphabetic() || ch == '_' || ch == '$' {
                pos += 1;
                while pos < chars.len()
                    && (chars[pos].is_alphanumeric() || chars[pos] == '_' || chars[pos] == '$')
                {
                    pos += 1;
                }
                let word: String = chars[start..pos].iter().collect();
                token_type = config
                    .keywords
                    .get(&word.to_uppercase())
                    .copied()
                    .unwrap_or(TokenType::VAR);
            } else {
                return Err(TokenError {
                    message: format!("Unexpected character {ch:?} at {line}:{token_col}"),
                    start,
                    end: start,
                });
            }
        }
        if text.is_empty() {
            text = chars[start..pos].iter().collect();
        }
        for c in &chars[start..pos] {
            if *c == '\n' || *c == '\r' {
                line += 1;
                col = 0;
            } else {
                col += 1;
            }
        }
        tokens.push(Token {
            token_type,
            text,
            line: token_line,
            col: token_col,
            start,
            end: pos - 1,
            comments: std::mem::take(&mut comments),
        });
    }
    if let Some(last) = tokens.last_mut() {
        last.comments.extend(comments);
    }
    Ok(tokens)
}
