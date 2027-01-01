//! The plain part of SQL scanned over its bytes: words, numbers, quoted text without escapes and
//! one-character tokens. Whatever a dialect treats specially is left to `TokenizerCore::_scan`,
//! which stays the only description of it; the tables here are derived from the same settings.

use crate::tokenizer_core::{TokenizerCore, TokenizerTables};
use crate::tokens::{Token, TokenType};
use crate::trie::{FastMap, Trie};

#[derive(Clone, Copy, PartialEq)]
enum Class {
    /// Anything not understood here.
    Special,
    Space,
    Newline,
    Word,
    Digit,
    Single(TokenType),
    /// Text up to this character.
    Quoted(TokenType, u8),
}

/// What a word is, and the characters after it that make it part of something longer.
#[derive(Clone, Copy)]
struct Word {
    token_type: TokenType,
    special: bool,
    follow: u128,
}

/// A 2-byte ASCII operator/keyword and what characters after it make a longer trie entry.
#[derive(Clone, Copy)]
struct Pair {
    token_type: TokenType,
    follow: u128,
}

#[derive(Clone)]
pub(crate) struct Plain {
    class: [Class; 256],
    /// Fast lookup for identifier continuation bytes (`Class::Word | Class::Digit`).
    is_word_byte: [bool; 256],
    /// By [`pack`] (words up to 16 ASCII bytes).
    words: FastMap<u128, Word>,
    /// Uppercase keywords of length `17..=63`.
    long_words: FastMap<String, Word>,
    /// Bitmask of keyword lengths `17..=63` present in `long_words`.
    long_lengths: u64,
    /// 2-byte non-word ASCII keywords like `<=`, `>=`, `!=`, `<>`, `::`, `||`.
    pairs: FastMap<u16, Pair>,
    longest: usize,
    follow: [u128; 128],
    /// Characters that end a word or a number.
    ends: [bool; 256],
    /// Whether `--` starts a line comment with no longer trie entry.
    dash_comment: bool,
    dash_comment_requires_boundary: bool,
    comments_terminate_at_newline_only: bool,
    /// Follow-char bitmask after `/*` when `/* ... */` is a block comment (e.g. `+` for `/*+` hints).
    block_comment_follow: Option<u128>,
    nested_comments: bool,
}

/// A word of up to 16 letters, digits and underscores, whatever the case of its letters.
fn pack(word: &[u8]) -> u128 {
    let mut bytes = [0; 16];
    bytes[..word.len()].copy_from_slice(word);
    // Clears the case bit; digits and `_` stay distinct from letters and from each other
    u128::from_le_bytes(bytes) & u128::from_le_bytes([0xDF; 16])
}

/// The bit of the character at `at`. In a trie any white space is a space.
fn bit(bytes: &[u8], at: usize) -> u128 {
    match bytes.get(at) {
        Some(b'\t' | b'\n' | b'\r' | 0x0B | 0x0C | 0x1C..=0x1F) => 1 << b' ',
        Some(byte) if byte.is_ascii() => 1 << byte.to_ascii_uppercase(),
        _ => 0,
    }
}

fn next_bits(trie: &Trie<char>) -> u128 {
    let ascii = trie.children.keys().filter(|c| c.is_ascii());
    ascii.fold(0, |bits, c| bits | 1 << *c as u32)
}

impl Default for Plain {
    /// Leaves everything to `_scan`.
    fn default() -> Self {
        Self {
            class: [Class::Special; 256],
            is_word_byte: [false; 256],
            words: FastMap::default(),
            long_words: FastMap::default(),
            long_lengths: 0,
            pairs: FastMap::default(),
            longest: 0,
            follow: [0; 128],
            ends: [false; 256],
            dash_comment: false,
            dash_comment_requires_boundary: false,
            comments_terminate_at_newline_only: false,
            block_comment_follow: None,
            nested_comments: false,
        }
    }
}

impl Plain {
    pub(crate) fn new(core: &TokenizerTables) -> Self {
        let mut class = [Class::Special; 256];
        let mut follow = [0; 128];
        let mut ends = [false; 256];
        for byte in 0..128_u8 {
            let c = char::from(byte);
            let single = core.single_tokens.get(c);
            let trie = core.keyword_trie.children.get(&c.to_ascii_uppercase());
            let at = usize::from(byte);
            follow[at] = trie.map_or(0, next_bits);
            let whole = trie.is_some_and(|trie| trie.terminal);
            let mut text = [0; 4];
            let text = &*c.encode_utf8(&mut text);
            let one = |end: &str| {
                <[u8; 1]>::try_from(end.as_bytes())
                    .ok()
                    .filter(|end| end.is_ascii())
            };
            class[at] = match c {
                ' ' | '\t' => Class::Space,
                '\n' | '\r' => Class::Newline,
                '0'..='9' => Class::Digit,
                'a'..='z' | 'A'..='Z' | '_' if single.is_none() && !whole => Class::Word,
                _ => match (core.identifiers.get(text), core.quotes.get(text), single) {
                    (Some((end, _)), ..) => match one(end) {
                        Some([end]) => Class::Quoted(TokenType::IDENTIFIER, end),
                        None => Class::Special,
                    },
                    (None, Some(end), _) if !core.comments.contains_key(text) => match one(end) {
                        Some([end]) => Class::Quoted(TokenType::STRING, end),
                        None => Class::Special,
                    },
                    (None, None, Some(token_type))
                        if !whole && !core.commands.contains(&token_type) =>
                    {
                        Class::Single(token_type)
                    }
                    _ => Class::Special,
                },
            };
            ends[at] = matches!(class[at], Class::Space | Class::Newline)
                || (single.is_some() && !core.var_single_tokens.contains(&c));
        }
        let mut pairs = FastMap::default();
        for (keyword, &token_type) in &core.keywords {
            let [b0, b1] = keyword.as_bytes() else {
                continue;
            };
            let is_sym = |b: u8| b < 128 && !b.is_ascii_alphanumeric() && b != b'_' && b != b' ';
            if !is_sym(*b0)
                || !is_sym(*b1)
                || core.commands.contains(&token_type)
                || matches!(token_type, TokenType::STAGE_PATH | TokenType::URI_START)
                || core.comments.contains_key(keyword)
                || core.quotes.contains_key(keyword)
                || core.format_strings.contains_key(keyword)
                || core.identifiers.contains_key(keyword)
            {
                continue;
            }
            let (c0, c1) = (char::from(*b0), char::from(*b1));
            if !core.single_tokens.contains(c0) && !core.single_tokens.contains(c1) {
                continue;
            }
            let mut buf0 = [0u8; 4];
            let s0 = &*c0.encode_utf8(&mut buf0);
            if core.quotes.contains_key(s0)
                || core.identifiers.contains_key(s0)
                || core.comments.contains_key(s0)
                || core.format_strings.contains_key(s0)
            {
                continue;
            }
            let Some(t1) = core.keyword_trie.children.get(&c0) else {
                continue;
            };
            let Some(t2) = t1.children.get(&c1) else {
                continue;
            };
            if !t2.terminal || t2.children.keys().any(|c| !c.is_ascii()) {
                continue;
            }
            pairs.insert(
                u16::from_le_bytes([*b0, *b1]),
                Pair {
                    token_type,
                    follow: next_bits(t2),
                },
            );
        }

        let dash_comment = core.comments.get("--") == Some(&None)
            && core.hint_start != "--"
            && !core.quotes.contains_key("-")
            && !core.identifiers.contains_key("-")
            && !core.comments.contains_key("-")
            && !core.format_strings.contains_key("-")
            && core
                .keyword_trie
                .children
                .get(&'-')
                .and_then(|t| t.children.get(&'-'))
                .is_some_and(|t| t.terminal && t.children.is_empty());

        let block_comment_follow = (core.comments.get("/*").and_then(Option::as_deref)
            == Some("*/")
            && core.hint_start != "/*"
            && !core.quotes.contains_key("/")
            && !core.identifiers.contains_key("/")
            && !core.comments.contains_key("/")
            && !core.format_strings.contains_key("/"))
        .then(|| {
            core.keyword_trie
                .children
                .get(&'/')
                .and_then(|t| t.children.get(&'*'))
                .filter(|t| t.terminal && t.children.keys().all(char::is_ascii))
                .map(next_bits)
        })
        .flatten();

        let mut is_word_byte = [false; 256];
        for (slot, &c) in is_word_byte.iter_mut().zip(&class) {
            *slot = matches!(c, Class::Word | Class::Digit);
        }

        let mut found = Self {
            class,
            is_word_byte,
            words: FastMap::default(),
            long_words: FastMap::default(),
            long_lengths: 0,
            pairs,
            longest: 0,
            follow,
            ends,
            dash_comment,
            dash_comment_requires_boundary: core.dash_comment_requires_boundary,
            comments_terminate_at_newline_only: core.comments_terminate_at_newline_only,
            block_comment_follow,
            nested_comments: core.nested_comments,
        };
        for (keyword, &token_type) in &core.keywords {
            if found.is_word(keyword) && *keyword == keyword.to_uppercase() {
                let word = found.word(keyword);
                word.token_type = token_type;
                word.special |= core.commands.contains(&token_type);
            }
        }
        found.follow_words(&core.keyword_trie, &mut String::new());
        found
    }

    fn is_word(&self, text: &str) -> bool {
        let word = |byte| matches!(self.class[usize::from(byte)], Class::Word | Class::Digit);
        text.bytes().all(word)
    }

    /// The entry of `text`; lengths `17..=63` live in `long_words`, longer words fall back.
    fn word(&mut self, text: &str) -> &mut Word {
        self.longest = self.longest.max(text.len());
        if text.len() <= 16 {
            return self.words.entry(pack(text.as_bytes())).or_insert(Word {
                token_type: TokenType::VAR,
                special: false,
                follow: 0,
            });
        }
        if text.len() < 64 {
            self.long_lengths |= 1u64 << text.len();
        }
        self.long_words
            .entry(text.to_ascii_uppercase())
            .or_insert(Word {
                token_type: TokenType::VAR,
                special: false,
                follow: 0,
            })
    }

    /// Notes what may follow each word that starts a longer entry of the trie.
    fn follow_words(&mut self, trie: &Trie<char>, word: &mut String) {
        for (&c, next) in &trie.children {
            if self.is_word(c.encode_utf8(&mut [0; 4])) {
                word.push(c);
                self.follow_words(next, word);
                word.pop();
            } else if !word.is_empty() {
                let bit = if c.is_ascii() { 1 << c as u32 } else { 0 };
                self.word(word).follow |= bit;
            }
        }
    }
}

impl TokenizerCore {
    /// Adds the tokens up to the first one that is special, and stops at the end of a token.
    pub(crate) fn _scan_plain(&mut self) {
        let sql = std::mem::take(&mut self.ascii);
        self._scan_plain_str(&sql);
        self.ascii = sql;
    }

    /// Scans the plain ASCII prefix of `sql` directly without copying it into `self.ascii`.
    /// Every byte before the committed `self._current` is guaranteed ASCII (`< 128`).
    pub(crate) fn _scan_plain_str(&mut self, sql: &str) {
        if self._has_unicode_identifiers {
            return;
        }
        let bytes = sql.as_bytes();
        let plain = &self.tables.plain;
        let after_newline = |at: usize| match bytes.get(at.wrapping_sub(1)) {
            Some(b'\n') => true,
            Some(b'\r') => bytes.get(at) != Some(&b'\n'),
            _ => false,
        };
        let ends = |at: usize| {
            bytes
                .get(at)
                .is_none_or(|&byte| plain.ends[usize::from(byte)])
        };
        let class = |at: usize| bytes.get(at).map(|&byte| plain.class[usize::from(byte)]);
        // `_col` counts the characters since the last line break
        let mut line = self._line;
        let mut line_start = self._current.wrapping_sub(self._col);
        let mut at = self._current;
        let mut done = None;
        let mut prev_token_line = self._prev_token_line;
        let mut has_comment = !self._comments.is_empty();
        let mut prev_has_comment = self.tokens.last().is_some_and(|t| !t.comments.is_empty());
        let mut parameter = self
            .tokens
            .last()
            .is_some_and(|token| token.token_type == TokenType::PARAMETER);
        if after_newline(at) {
            (line, line_start) = (line + 1, at);
        }
        'scan: loop {
            let Some(found) = class(at) else {
                // Trailing spaces/newlines at EOF finish cleanly without widening to `Vec<char>`.
                if at > self._current {
                    done = Some((at, line, at.wrapping_sub(line_start)));
                }
                break;
            };
            let start = at;
            let (token_type, text) = match found {
                Class::Space => {
                    at += 1;
                    continue;
                }
                Class::Newline => {
                    at += 1;
                    if after_newline(at) {
                        (line, line_start) = (line + 1, at);
                    }
                    continue;
                }
                Class::Word => {
                    while at < bytes.len() && plain.is_word_byte[usize::from(bytes[at])] {
                        at += 1;
                    }
                    if !ends(at) || parameter {
                        break;
                    }
                    let text = &sql[start..at];
                    let word = match text.len() {
                        len if len > plain.longest => None,
                        len if len <= 16 => plain.words.get(&pack(text.as_bytes())),
                        len if len < 64 && (plain.long_lengths & (1u64 << len)) == 0 => None,
                        len if len < 64 => {
                            let mut buf = [0u8; 64];
                            for (dst, &src) in buf[..len].iter_mut().zip(text.as_bytes()) {
                                *dst = src.to_ascii_uppercase();
                            }
                            std::str::from_utf8(&buf[..len])
                                .ok()
                                .and_then(|s| plain.long_words.get(s))
                        }
                        _ => break,
                    };
                    match word {
                        Some(word) if word.special || word.follow & bit(bytes, at) != 0 => break,
                        Some(word) => (word.token_type, text),
                        None => (TokenType::VAR, text),
                    }
                }
                Class::Digit => {
                    let digits = |mut at: usize| {
                        while class(at) == Some(Class::Digit) {
                            at += 1;
                        }
                        at
                    };
                    at = digits(at);
                    if bytes.get(at) == Some(&b'.') {
                        let end = digits(at + 1);
                        if parameter || !self.numbers_can_have_decimals || end == at + 1 {
                            break;
                        }
                        at = end;
                    }
                    if !ends(at) {
                        break;
                    }
                    (TokenType::NUMBER, &sql[start..at])
                }
                Class::Single(token_type) => {
                    let b0 = bytes[start];
                    at += 1;
                    if plain.follow[usize::from(b0)] & bit(bytes, at) != 0 {
                        if b0 == b'-' && bytes.get(at) == Some(&b'-') && plain.dash_comment {
                            if plain.dash_comment_requires_boundary
                                && let Some(&b2) = bytes.get(start + 2)
                                && !(matches!(
                                    b2,
                                    b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C | 0x1C..=0x1F
                                ) || b2 < 32
                                    || b2 == 127)
                            {
                                break;
                            }
                            let mut end = start + 2;
                            let nl_only = plain.comments_terminate_at_newline_only;
                            while let Some(&b) = bytes.get(end) {
                                if b == b'\n' || (!nl_only && b == b'\r') {
                                    break;
                                }
                                if b >= 128 {
                                    break 'scan;
                                }
                                end += 1;
                            }
                            let comment = sql[start + 2..end].to_owned();
                            if prev_token_line == Some(line) {
                                if let Some(last) = self.tokens.last_mut() {
                                    last.comments.push(comment);
                                    prev_has_comment = true;
                                }
                            } else {
                                self._comments.push(comment);
                                has_comment = true;
                            }
                            at = end;
                            done = Some((at, line, at.wrapping_sub(line_start)));
                            continue;
                        }
                        if b0 == b'/'
                            && bytes.get(at) == Some(&b'*')
                            && let Some(bc_follow) = plain.block_comment_follow
                            && bc_follow & bit(bytes, start + 2) == 0
                        {
                            let mut end = start + 2;
                            let found_close = loop {
                                let Some(&b) = bytes.get(end) else {
                                    break 'scan;
                                };
                                if b >= 128 || b == b'\n' || b == b'\r' {
                                    break 'scan;
                                }
                                if b == b'*' && bytes.get(end + 1) == Some(&b'/') {
                                    break end;
                                }
                                if plain.nested_comments
                                    && b == b'/'
                                    && bytes.get(end + 1) == Some(&b'*')
                                {
                                    break 'scan;
                                }
                                end += 1;
                            };
                            let comment = sql[start + 2..found_close].to_owned();
                            if prev_token_line == Some(line) {
                                if let Some(last) = self.tokens.last_mut() {
                                    last.comments.push(comment);
                                    prev_has_comment = true;
                                }
                            } else {
                                self._comments.push(comment);
                                has_comment = true;
                            }
                            at = found_close + 2;
                            done = Some((at, line, at.wrapping_sub(line_start)));
                            continue;
                        }
                        if let Some(&b1) = bytes.get(at)
                            && let Some(pair) = plain.pairs.get(&u16::from_le_bytes([b0, b1]))
                            && pair.follow & bit(bytes, start + 2) == 0
                        {
                            at = start + 2;
                            (pair.token_type, &sql[start..at])
                        } else {
                            break;
                        }
                    } else {
                        (token_type, &sql[start..at])
                    }
                }
                Class::Quoted(token_type, end) => {
                    let rest = &bytes[start + 1..];
                    let stop =
                        |&byte: &u8| byte == end || byte == b'\\' || byte == b'\n' || byte >= 128;
                    let Some(len) = rest.iter().position(stop) else {
                        break;
                    };
                    at = start + len + 2;
                    let longer = token_type == TokenType::STRING
                        && plain.follow[usize::from(bytes[start])] & bit(bytes, start + 1) != 0;
                    if rest[len] != end || bytes.get(at) == Some(&end) || longer {
                        break;
                    }
                    (token_type, &sql[start + 1..at - 1])
                }
                Class::Special => {
                    let b0 = bytes[start];
                    if let Some(&b1) = bytes.get(start + 1)
                        && let Some(pair) = plain.pairs.get(&u16::from_le_bytes([b0, b1]))
                        && pair.follow & bit(bytes, start + 2) == 0
                    {
                        at = start + 2;
                        (pair.token_type, &sql[start..at])
                    } else {
                        break;
                    }
                }
            };
            let mut token_type = token_type;
            let mut token_text: crate::tokens::Text = text.into();
            let mut token_start = start;
            let comments = if has_comment || prev_has_comment {
                if has_comment
                    && token_type == TokenType::SEMICOLON
                    && let Some(last) = self.tokens.last_mut()
                {
                    last.comments.extend(std::mem::take(&mut self._comments));
                    has_comment = false;
                }
                if let Some(prev) = self.tokens.last()
                    && !self.tables.commands.contains(&prev.token_type)
                    && let Some(prev_text) = sql.get(prev.start..=prev.end)
                {
                    let raw_curr = &sql[start..at];
                    let mut merged = String::with_capacity(prev_text.len() + 1 + raw_curr.len());
                    merged.push_str(prev_text);
                    merged.push(' ');
                    merged.push_str(raw_curr);
                    merged.make_ascii_uppercase();
                    if let Some(&kt) = self.tables.keywords.get(&merged)
                        && let Some(mut prev) = self.tokens.pop()
                    {
                        prev.comments.extend(std::mem::take(&mut self._comments));
                        self._comments = prev.comments;
                        has_comment = !self._comments.is_empty();
                        token_start = prev.start;
                        token_type = kt;
                        token_text = merged.into();
                    }
                }
                if has_comment {
                    has_comment = false;
                    std::mem::take(&mut self._comments)
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            prev_has_comment = !comments.is_empty();
            parameter = token_type == TokenType::PARAMETER;
            let col = at.wrapping_sub(line_start);
            self.tokens.push(Token {
                token_type,
                text: token_text,
                line,
                col,
                start: token_start,
                end: at - 1,
                comments,
            });
            prev_token_line = Some(line);
            done = Some((at, line, col));
        }
        if let Some((at, line, col)) = done {
            self._current = at;
            self._end = at >= self.size;
            self._char = Some(char::from(bytes[at - 1]));
            self._peek = bytes.get(at).copied().map(char::from);
            self._line = line;
            self._col = col;
            self._prev_token_line = prev_token_line;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::Plain;
    use crate::dialect_tokenizers::tokenizer_config;
    use crate::tokenizer_core::TokenizerCore;

    const DIALECTS: &[&str] = &[
        "",
        "athena",
        "bigquery",
        "clickhouse",
        "databricks",
        "doris",
        "dremio",
        "drill",
        "druid",
        "duckdb",
        "dune",
        "exasol",
        "fabric",
        "hive",
        "materialize",
        "mysql",
        "oracle",
        "postgres",
        "presto",
        "prql",
        "redshift",
        "risingwave",
        "singlestore",
        "snowflake",
        "solr",
        "spark",
        "spark2",
        "sqlite",
        "starrocks",
        "tableau",
        "teradata",
        "trino",
        "tsql",
    ];
    /// Glued together at random, with and without spaces.
    const PIECES: &[&str] = &[
        "a",
        "_b1",
        "x",
        "N",
        "e",
        "r",
        "select",
        "Group",
        "by",
        "order",
        "not",
        "null",
        "for",
        "command",
        "SHOW",
        "1",
        "0",
        "0x1F",
        "12.5",
        "7.",
        ".5",
        "1e5",
        "1_000",
        "10L",
        "2Y",
        "'s'",
        "'it''s'",
        "''",
        "'''q'''",
        "'b\\'c'",
        "'a\nb'",
        "\"id\"",
        "\"i\"\"d\"",
        "`t`",
        "[1]",
        "$1",
        "$$x$$",
        "@v",
        ":p",
        "?",
        "#c",
        "#c\n",
        "-- d\n",
        "-",
        "/* e */",
        "/",
        "*",
        "/*+ h */",
        "+",
        "(+)",
        "(",
        ")",
        ",",
        ".",
        ";",
        "=",
        "<",
        ">",
        "!",
        "|",
        "&",
        "::",
        "->",
        "->>",
        "{{",
        "}}",
        "{% z %}",
        "\n",
        "\r\n",
        "\r",
        "\t",
        "\u{b}",
        " ",
        "  ",
        "é",
        "ß",
        "\\",
        "^",
        "~",
        "%",
        "a_rather_long_identifier_name",
        "CHARACTER VARYING",
        "is  not",
        "begin",
        "end",
        "u&'x'",
    ];

    fn check(sqls: &[String]) {
        for dialect in DIALECTS {
            let Some(config) = tokenizer_config(dialect) else {
                continue;
            };
            let mut core = TokenizerCore::_init_core(&config);
            let mut slow = core.clone();
            Arc::make_mut(&mut slow.tables).plain = Plain::default();
            for sql in sqls {
                assert_eq!(core.tokenize(sql), slow.tokenize(sql), "{dialect}: {sql:?}");
                assert_eq!(core.tokens(), slow.tokens(), "{dialect}: {sql:?}");
            }
        }
    }

    #[test]
    fn equals_the_full_scan() {
        let mut seed = 42_u64;
        let mut pick = |count: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as usize % count
        };
        let mut sqls: Vec<String> = (0..4000)
            .map(|_| {
                let glue = if pick(2) == 0 { " " } else { "" };
                let pieces: Vec<&str> = (0..pick(14)).map(|_| PIECES[pick(PIECES.len())]).collect();
                pieces.join(glue)
            })
            .collect();
        sqls.extend([
            "END WHILE; -- t;\n/* only */; -- t\n;\n".to_owned(),
            "SELECT a FROM t GROUP -- c\n BY a ORDER -- d\n BY a".to_owned(),
            "/* c */ SELECT 1".to_owned(),
            "SELECT 1 /* c */".to_owned(),
            "SELECT 1 /* a */ /* b */".to_owned(),
            "/* only */".to_owned(),
            "/**/ SELECT 1".to_owned(),
            "/*/".to_owned(),
            "/* unterminated".to_owned(),
            "/* a /* b */ c */ SELECT 1".to_owned(),
            "/*/**/ SELECT 1".to_owned(),
            "SELECT /*+ hint */ 1".to_owned(),
            "SELECT /* line1\nline2 */ 1".to_owned(),
            "SELECT /* café */ 1".to_owned(),
            "SELECT (/* c */ SELECT (/* c */ 1))".to_owned(),
            "SELECT a /* c */ FROM t GROUP /* d */ BY a".to_owned(),
        ]);
        check(&sqls);
    }

    /// `$FERROSQL_CORPUS`: a directory of files of statements ended by NUL.
    #[test]
    #[ignore = "needs a corpus"]
    fn equals_the_full_scan_on_a_corpus() {
        for file in std::fs::read_dir(std::env::var("FERROSQL_CORPUS").unwrap()).unwrap() {
            let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
            check(
                &text
                    .split_terminator('\0')
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
            );
        }
    }
}
