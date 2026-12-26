//! The plain part of SQL scanned over its bytes: words, numbers, quoted text without escapes and
//! one-character tokens. Whatever a dialect treats specially is left to `TokenizerCore::_scan`,
//! which stays the only description of it; the tables here are derived from the same settings.

use crate::tokenizer_core::TokenizerCore;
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

#[derive(Clone)]
pub(crate) struct Plain {
    class: [Class; 256],
    /// By [`pack`].
    words: FastMap<u128, Word>,
    longest: usize,
    follow: [u128; 128],
    /// Characters that end a word or a number.
    ends: [bool; 256],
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
            words: FastMap::default(),
            longest: 0,
            follow: [0; 128],
            ends: [false; 256],
        }
    }
}

impl Plain {
    pub(crate) fn new(core: &TokenizerCore) -> Self {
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
        let mut found = Self {
            class,
            words: FastMap::default(),
            longest: 0,
            follow,
            ends,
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

    /// The entry of `text`; one too long to pack is reached by its length alone.
    fn word(&mut self, text: &str) -> &mut Word {
        self.longest = self.longest.max(text.len());
        let key = &text.as_bytes()[..text.len().min(16)];
        self.words.entry(pack(key)).or_insert(Word {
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
        let last = self.tokens.last();
        let commented = last.is_some_and(|token| !token.comments.is_empty());
        if commented || !self._comments.is_empty() || self._has_unicode_identifiers {
            return;
        }
        let sql = std::mem::take(&mut self.ascii);
        let bytes = sql.as_bytes();
        let plain = &self.plain;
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
        let mut parameter = last.is_some_and(|token| token.token_type == TokenType::PARAMETER);
        if after_newline(at) {
            (line, line_start) = (line + 1, at);
        }
        while let Some(found) = class(at) {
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
                    while matches!(class(at), Some(Class::Word | Class::Digit)) {
                        at += 1;
                    }
                    if !ends(at) || parameter {
                        break;
                    }
                    let text = &sql[start..at];
                    let word = match text.len() {
                        len if len > plain.longest => None,
                        len if len > 16 => break,
                        _ => plain.words.get(&pack(text.as_bytes())),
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
                    at += 1;
                    if plain.follow[usize::from(bytes[start])] & bit(bytes, at) != 0 {
                        break;
                    }
                    (token_type, &sql[start..at])
                }
                Class::Quoted(token_type, end) => {
                    let rest = &bytes[start + 1..];
                    let stop = |&byte: &u8| byte == end || byte == b'\\' || byte == b'\n';
                    let Some(len) = rest.iter().position(stop) else {
                        break;
                    };
                    at = start + len + 2;
                    let longer = token_type == TokenType::STRING
                        && plain.follow[usize::from(bytes[start])] & bit(bytes, start + 1) != 0;
                    if len == 0 || rest[len] != end || bytes.get(at) == Some(&end) || longer {
                        break;
                    }
                    (token_type, &sql[start + 1..at - 1])
                }
                Class::Special => break,
            };
            parameter = token_type == TokenType::PARAMETER;
            let col = at.wrapping_sub(line_start);
            self.tokens.push(Token {
                token_type,
                text: text.into(),
                line,
                col,
                start,
                end: at - 1,
                comments: Vec::new(),
            });
            done = Some((at, line, col));
        }
        if let Some((at, line, col)) = done {
            self._current = at;
            self._end = at >= self.size;
            self._char = Some(char::from(bytes[at - 1]));
            self._peek = bytes.get(at).copied().map(char::from);
            self._line = line;
            self._col = col;
            self._prev_token_line = Some(line);
        }
        self.ascii = sql;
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
            slow.plain = Arc::new(Plain::default());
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
        let sqls: Vec<String> = (0..4000)
            .map(|_| {
                let glue = if pick(2) == 0 { " " } else { "" };
                let pieces: Vec<&str> = (0..pick(14)).map(|_| PIECES[pick(PIECES.len())]).collect();
                pieces.join(glue)
            })
            .collect();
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
