use crate::errors::TokenError;
use crate::tokens::{Token, TokenType, TokenizerConfig};

/// py: sqlglot.tokenizer_core::TokenizerCore::tokenize
pub fn tokenize(sql: &str, config: &TokenizerConfig) -> Result<Vec<Token>, TokenError> {
    Scanner::new(sql, config).scan()
}

struct Scanner<'a> {
    sql: Vec<char>,
    config: &'a TokenizerConfig,
    pos: usize,
    line: usize,
    col: usize,
    comments: Vec<String>,
    tokens: Vec<Token>,
}

impl<'a> Scanner<'a> {
    fn new(sql: &'a str, config: &'a TokenizerConfig) -> Self {
        Self {
            sql: sql.chars().collect(),
            config,
            pos: 0,
            line: 1,
            col: 0,
            comments: Vec::new(),
            tokens: Vec::new(),
        }
    }

    /// py: sqlglot.tokenizer_core::TokenizerCore::tokenize
    fn scan(mut self) -> Result<Vec<Token>, TokenError> {
        while self.pos < self.sql.len() {
            let start = self.pos;
            let ch = self.sql[self.pos];
            if ch == '{'
                && self.sql.get(self.pos + 1) == Some(&'{')
                && self.sql.get(self.pos + 2) == Some(&'#')
            {
                return Err(TokenError::new(
                    "Error tokenizing",
                    Some(self.pos as i64),
                    Some(self.pos as i64 + 2),
                ));
            }
            if ch == ' ' || ch == '\t' {
                self.advance(1);
                continue;
            }
            if ch.is_whitespace() {
                self.advance(1);
                continue;
            }
            if self.scan_comment()? {
                continue;
            }
            if ch.is_ascii_digit() {
                self.scan_number();
                continue;
            }
            if matches!(ch, 'n' | 'N')
                && self
                    .sql
                    .get(self.pos + 1)
                    .is_some_and(|q| self.config.quotes.contains_key(q))
            {
                let start = self.pos;
                let line = self.line;
                let quote = self.sql[self.pos + 1];
                let end = self.config.quotes[&quote];
                self.advance(2);
                let mut text = String::new();
                while self.pos < self.sql.len() && self.sql[self.pos] != end {
                    text.push(self.sql[self.pos]);
                    self.advance_content(1);
                }
                if self.pos == self.sql.len() {
                    return Err(TokenError::new(
                        &format!("Missing {end} from {line}:{start}"),
                        Some(start as i64),
                        Some(self.pos as i64),
                    ));
                }
                self.advance_content(1);
                self.add(TokenType::NATIONAL_STRING, Some(text), start, line);
                continue;
            }
            if let Some(end) = self.config.identifiers.get(&ch).copied() {
                self.scan_identifier(end)?;
                continue;
            }
            if let Some(end) = self.config.quotes.get(&ch).copied() {
                self.scan_string(ch, end)?;
                continue;
            }
            if self.scan_keyword_or_symbol()? {
                continue;
            }
            self.scan_var()?;
            if self.pos == start {
                self.advance(1);
            }
        }
        if let Some(last) = self.tokens.last_mut() {
            last.comments.append(&mut self.comments);
        }
        Ok(self.tokens)
    }

    fn advance(&mut self, count: usize) {
        for _ in 0..count {
            if self.pos >= self.sql.len() {
                break;
            }
            let ch = self.sql[self.pos];
            self.pos += 1;
            if ch == '\n' || ch == '\r' {
                if ch != '\r' || self.sql.get(self.pos) != Some(&'\n') {
                    self.line += 1;
                    self.col = 0;
                }
            } else {
                self.col += 1;
            }
        }
    }

    fn advance_content(&mut self, count: usize) {
        for _ in 0..count {
            if self.pos >= self.sql.len() {
                break;
            }
            let c = self.sql[self.pos];
            self.pos += 1;
            if c == '\n' {
                self.line += 1;
                self.col = 0;
            } else {
                self.col += 1;
            }
        }
    }

    /// py: sqlglot.tokenizer_core::TokenizerCore::_add
    fn add(&mut self, ty: TokenType, text: Option<String>, start: usize, _line: usize) {
        let value = text.unwrap_or_else(|| self.sql[start..self.pos].iter().collect());
        self.tokens.push(Token {
            token_type: ty,
            text: value,
            line: self.line,
            col: self.col,
            start,
            end: self.pos.saturating_sub(1),
            comments: std::mem::take(&mut self.comments),
        });
    }

    /// py: sqlglot.tokenizer_core::TokenizerCore::_scan_comment
    fn scan_comment(&mut self) -> Result<bool, TokenError> {
        let Some((prefix, end)) = self.config.comments.iter().find(|(p, _)| self.starts(p)) else {
            return Ok(false);
        };
        let prefix = prefix.clone();
        let end = end.clone();
        let start = self.pos;
        let line = self.line;
        self.advance(prefix.chars().count());
        if let Some(ending) = end {
            let mut depth = 1;
            let mut body_end = self.pos;
            while self.pos < self.sql.len() {
                if self.starts(&ending) {
                    depth -= 1;
                    body_end = self.pos;
                    self.advance(ending.chars().count());
                    if depth == 0 {
                        break;
                    }
                } else if self.config.nested_comments && self.starts(&prefix) {
                    depth += 1;
                    self.advance(prefix.chars().count());
                } else {
                    self.advance(1);
                }
            }
            if depth != 0 {
                return Err(TokenError::new(
                    "Missing */",
                    Some(start as i64),
                    Some(self.pos as i64),
                ));
            }
            self.comments.push(
                self.sql[start + prefix.chars().count()..body_end]
                    .iter()
                    .collect(),
            );
        } else {
            while self.pos < self.sql.len()
                && self.sql[self.pos] != '\n'
                && (!self.config.comments_terminate_at_newline_only && self.sql[self.pos] != '\r')
            {
                self.advance(1);
            }
            self.comments.push(
                self.sql[start + prefix.chars().count()..self.pos]
                    .iter()
                    .collect(),
            );
        }
        if prefix == self.config.hint_start && !self.tokens.is_empty() {
            self.add(TokenType::HINT, None, start, line);
        }
        if self.tokens.last().is_some_and(|token| token.line == line) {
            if let Some(token) = self.tokens.last_mut() {
                token.comments.append(&mut self.comments);
            }
        }
        Ok(true)
    }

    fn starts(&self, s: &str) -> bool {
        let chars: Vec<char> = s.chars().collect();
        self.sql[self.pos..].starts_with(&chars)
    }

    /// py: sqlglot.tokenizer_core::TokenizerCore::_scan_number
    fn scan_number(&mut self) {
        let start = self.pos;
        let line = self.line;
        let mut decimal = false;
        self.advance(1);
        while self.pos < self.sql.len() {
            let c = self.sql[self.pos];
            if c.is_ascii_digit() || (c == '_' && self.config.var_single_tokens.contains(&'_')) {
                self.advance(1);
            } else if c == '.'
                && !decimal
                && self
                    .tokens
                    .last()
                    .is_none_or(|t| t.token_type != TokenType::PARAMETER)
            {
                decimal = true;
                self.advance(1);
            } else if matches!(c, 'e' | 'E') {
                self.advance(1);
                if self.pos < self.sql.len() && matches!(self.sql[self.pos], '+' | '-') {
                    self.advance(1);
                }
            } else {
                break;
            }
        }
        self.add(TokenType::NUMBER, None, start, line);
    }

    /// py: sqlglot.tokenizer_core::TokenizerCore::_scan_identifier
    fn scan_identifier(&mut self, end: char) -> Result<(), TokenError> {
        let start = self.pos;
        let line = self.line;
        self.advance(1);
        let mut value = String::new();
        while self.pos < self.sql.len() && self.sql[self.pos] != end {
            if self.sql[self.pos] == '\\' && self.pos + 1 < self.sql.len() {
                self.advance(1);
            }
            value.push(self.sql[self.pos]);
            self.advance_content(1);
        }
        if self.pos == self.sql.len() {
            return Err(TokenError::new(
                &format!("Missing {end} from {line}:{start}"),
                Some(start as i64),
                Some(self.pos as i64),
            ));
        }
        self.advance_content(1);
        self.add(TokenType::IDENTIFIER, Some(value), start, line);
        Ok(())
    }

    /// py: sqlglot.tokenizer_core::TokenizerCore::_scan_string
    fn scan_string(&mut self, _start_char: char, end: char) -> Result<(), TokenError> {
        let start = self.pos;
        let line = self.line;
        self.advance_content(1);
        let mut value = String::new();
        while self.pos < self.sql.len() {
            let c = self.sql[self.pos];
            if c == end {
                if self.sql.get(self.pos + 1) == Some(&end) {
                    value.push(end);
                    self.advance(2);
                    continue;
                }
                self.advance_content(1);
                self.add(TokenType::STRING, Some(value), start, line);
                return Ok(());
            }
            if c == '\\'
                && self.pos + 1 < self.sql.len()
                && self.config.string_escapes.contains(&self.sql[self.pos + 1])
            {
                self.advance(1);
            }
            value.push(self.sql[self.pos]);
            self.advance_content(1);
        }
        Err(TokenError::new(
            &format!("Missing {end} from {line}:{start}"),
            Some(start as i64),
            Some(self.pos as i64),
        ))
    }

    /// py: sqlglot.tokenizer_core::TokenizerCore::_scan_keywords
    fn scan_keyword_or_symbol(&mut self) -> Result<bool, TokenError> {
        let start = self.pos;
        let line = self.line;
        // Longest punctuation/space keyword that matches at this position.
        let mut best: Option<(usize, TokenType, String)> = None;
        for (word, ty) in &self.config.keywords {
            let chars: Vec<char> = word.chars().collect();
            let mut input = start;
            let mut matched = true;
            for expected in &chars {
                if *expected == ' ' {
                    if input >= self.sql.len() || !self.sql[input].is_whitespace() {
                        matched = false;
                        break;
                    }
                    while input < self.sql.len() && self.sql[input].is_whitespace() {
                        input += 1;
                    }
                } else if self.sql.get(input) == Some(expected)
                    || self
                        .sql
                        .get(input)
                        .is_some_and(|c| c.eq_ignore_ascii_case(expected))
                {
                    input += 1;
                } else {
                    matched = false;
                    break;
                }
            }
            if matched && best.as_ref().is_none_or(|b| input - start > b.0) {
                best = Some((input - start, *ty, word.clone()));
            }
        }
        if let Some((n, ty, word)) = best.filter(|(_, _, w)| {
            w.chars()
                .any(|c| !c.is_alphanumeric() && c != '_' && c != ' ')
        }) {
            self.advance(n);
            self.add(ty, Some(word), start, line);
            self.command_tail(ty)?;
            return Ok(true);
        }
        if let Some(ty) = self.config.single_tokens.get(&self.sql[start]).copied() {
            self.advance(1);
            self.add(ty, None, start, line);
            return Ok(true);
        }
        Ok(false)
    }

    /// py: sqlglot.tokenizer_core::TokenizerCore::_scan_var
    fn scan_var(&mut self) -> Result<(), TokenError> {
        let start = self.pos;
        let line = self.line;
        while self.pos < self.sql.len() {
            let c = self.sql[self.pos];
            if c.is_whitespace()
                || (self.config.single_tokens.contains_key(&c)
                    && !self.config.var_single_tokens.contains(&c))
            {
                break;
            }
            self.advance(1);
        }
        let text: String = self.sql[start..self.pos].iter().collect();
        let follows_parameter = self
            .tokens
            .last()
            .is_some_and(|token| token.token_type == TokenType::PARAMETER);
        let ty = if follows_parameter {
            TokenType::VAR
        } else {
            self.config
                .keywords
                .get(&text.to_uppercase())
                .copied()
                .unwrap_or(TokenType::VAR)
        };
        self.add(ty, None, start, line);
        self.command_tail(ty)?;
        Ok(())
    }

    fn command_tail(&mut self, ty: TokenType) -> Result<(), TokenError> {
        if !matches!(
            ty,
            TokenType::COMMAND
                | TokenType::EXECUTE
                | TokenType::FETCH
                | TokenType::SHOW
                | TokenType::RENAME
        ) || self.sql.get(self.pos) == Some(&';')
            || (self.tokens.len() > 1
                && !matches!(
                    self.tokens[self.tokens.len() - 2].token_type,
                    TokenType::SEMICOLON | TokenType::BEGIN
                ))
        {
            return Ok(());
        }
        let start = self.pos;
        let line = self.line;
        while self.pos < self.sql.len() && self.sql[self.pos] != ';' {
            self.advance(1);
        }
        let text: String = self.sql[start..self.pos].iter().collect();
        for quote in self
            .config
            .quotes
            .keys()
            .chain(self.config.identifiers.keys())
        {
            let count = text.chars().filter(|c| c == quote).count();
            if count % 2 != 0 {
                return Err(TokenError::new(
                    "Unterminated command string",
                    Some(start as i64),
                    Some(self.pos as i64),
                ));
            }
        }
        if text.matches("/*").count() > text.matches("*/").count() {
            return Err(TokenError::new(
                "Unterminated command comment",
                Some(start as i64),
                Some(self.pos as i64),
            ));
        }
        let text = text.trim();
        if !text.is_empty() {
            self.add(
                TokenType::STRING,
                Some(text.to_owned()),
                self.pos.saturating_sub(1),
                line,
            );
        }
        Ok(())
    }
}
