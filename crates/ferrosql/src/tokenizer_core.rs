use crate::tokens::{Token, TokenType, TokenizerConfig};

/// py: sqlglot.tokenizer_core::TokenizerCore::tokenize
pub fn tokenize(sql: &str, config: &TokenizerConfig) -> Vec<Token> {
    let mut result = Vec::new();
    let mut chars = sql.char_indices().peekable();
    let (mut line, mut col) = (1, 0);
    while let Some((start, ch)) = chars.next() {
        if ch.is_whitespace() {
            if ch == '\n' {
                line += 1;
                col = 0;
            } else {
                col += 1;
            }
            continue;
        }
        let token_line = line;
        let token_col = col + 1;
        let mut end = start + ch.len_utf8();
        let typ = if ch.is_ascii_digit() {
            while let Some((idx, next)) = chars.peek().copied() {
                if !next.is_ascii_digit() && next != '.' {
                    break;
                }
                chars.next();
                end = idx + next.len_utf8();
            }
            TokenType::NUMBER
        } else if ch.is_alphabetic() || ch == '_' {
            let mut word = ch.to_string();
            while let Some((idx, next)) = chars.peek().copied() {
                if !next.is_alphanumeric() && next != '_' {
                    break;
                }
                chars.next();
                word.push(next);
                end = idx + next.len_utf8();
            }
            config
                .keywords
                .get(&word.to_uppercase())
                .copied()
                .unwrap_or(TokenType::VAR)
        } else if let Some(typ) = config.single_tokens.get(&ch) {
            *typ
        } else {
            TokenType::UNKNOWN
        };
        col += sql[start..end].chars().count();
        result.push(Token {
            token_type: typ,
            text: sql[start..end].to_string(),
            line: token_line,
            col: token_col,
            start,
            end: end - 1,
            comments: Vec::new(),
        });
    }
    result
}
