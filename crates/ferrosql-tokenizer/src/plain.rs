//! The plain part of SQL scanned over its bytes: words, 2-word keywords, numbers, quoted text
//! without escapes, comments, and 1–3 byte symbols. Whatever a dialect treats specially is left
//! to `TokenizerCore::_scan`, which stays the only description of it; tables derive from it.

use crate::plain_swar::{
    Word, Words, find_block_comment_stop_swar, find_comment_stop_swar, find_non_space_swar,
    find_quote_stop_swar, find_word_end_swar, pack,
};
use crate::spans::{SpanToken, SpanTokens};
use crate::tokenizer_core::{
    TOKEN_FLAG_HAS_COMMENTS, TOKEN_FLAG_HAS_PIPE, TOKEN_FLAG_HAS_SEMI_OR_UESCAPE, TOKEN_FLAG_VALID,
    TokenizerCore, TokenizerTables,
};
use crate::tokens::{Text, Token, TokenType};
use crate::trie::Trie;

#[derive(Clone, Copy, PartialEq)]
enum Class {
    Special,
    Space,
    Newline,
    Word,
    Digit,
    Single(TokenType),
    Quoted(TokenType, u8),
}

#[derive(Clone, Copy)]
struct Pair {
    token_type: TokenType,
    follow: u128,
}

#[derive(Clone)]
struct WordPair {
    token_type: TokenType,
    follow: u128,
    upper: Text,
}

#[derive(Clone)]
pub(crate) struct Plain {
    class: [Class; 256],
    is_word_byte: [bool; 256],
    standard_word_bytes: bool,
    words: Words,
    first_len_mask: [u32; 32],
    long_words: Vec<(String, Word)>,
    long_lengths: u64,
    word_pairs: Vec<((u128, u128), WordPair)>,
    word_pair_prefixes: Vec<(u128, u128)>,
    pairs: Vec<(u16, Pair)>,
    triples: Vec<(u32, Pair)>,
    numeric_suffixes: Vec<(u16, TokenType)>,
    longest: usize,
    follow: [u128; 128],
    ends: [bool; 256],
    dash_comment: bool,
    dash_comment_requires_boundary: bool,
    comments_terminate_at_newline_only: bool,
    block_comment_follow: Option<u128>,
    nested_comments: bool,
}

#[inline]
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

#[inline]
fn pack_suffix(bytes: &[u8]) -> Option<u16> {
    match *bytes {
        [a] if a.is_ascii() => Some(u16::from(a.to_ascii_uppercase())),
        [a, b] if a.is_ascii() && b.is_ascii() => Some(u16::from_le_bytes([
            a.to_ascii_uppercase(),
            b.to_ascii_uppercase(),
        ])),
        _ => None,
    }
}

fn upsert_sorted<K: Ord, V>(vec: &mut Vec<(K, V)>, key: K, val: V) {
    match vec.binary_search_by(|(k, _)| k.cmp(&key)) {
        Ok(idx) => vec[idx].1 = val,
        Err(idx) => vec.insert(idx, (key, val)),
    }
}

fn insert_sorted<K: Ord>(vec: &mut Vec<K>, key: K) {
    if let Err(idx) = vec.binary_search(&key) {
        vec.insert(idx, key);
    }
}

impl Default for Plain {
    fn default() -> Self {
        Self {
            class: [Class::Special; 256],
            is_word_byte: [false; 256],
            standard_word_bytes: false,
            words: Words::default(),
            first_len_mask: [0; 32],
            long_words: Vec::new(),
            long_lengths: 0,
            word_pairs: Vec::new(),
            word_pair_prefixes: Vec::new(),
            pairs: Vec::new(),
            triples: Vec::new(),
            numeric_suffixes: Vec::new(),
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

        let is_sym = |b: u8| b < 128 && !b.is_ascii_alphanumeric() && b != b'_' && b != b' ';
        let is_special_kw = |kw: &str, tt: TokenType| {
            core.commands.contains(&tt)
                || matches!(tt, TokenType::STAGE_PATH | TokenType::URI_START)
                || core.comments.contains_key(kw)
                || core.quotes.contains_key(kw)
                || core.format_strings.contains_key(kw)
                || core.identifiers.contains_key(kw)
        };
        let first_char_clean = |b0: u8| {
            let c0 = char::from(b0);
            let mut buf0 = [0u8; 4];
            let s0 = &*c0.encode_utf8(&mut buf0);
            !core.quotes.contains_key(s0)
                && !core.identifiers.contains_key(s0)
                && !core.comments.contains_key(s0)
                && !core.format_strings.contains_key(s0)
        };

        let mut pairs = Vec::new();
        let mut triples = Vec::new();
        for (keyword, &token_type) in &core.keywords {
            if is_special_kw(keyword, token_type) {
                continue;
            }
            match *keyword.as_bytes() {
                [b0, b1]
                    if is_sym(b0)
                        && is_sym(b1)
                        && first_char_clean(b0)
                        && (core.single_tokens.contains(char::from(b0))
                            || core.single_tokens.contains(char::from(b1))) =>
                {
                    let Some(t2) = core
                        .keyword_trie
                        .children
                        .get(&char::from(b0))
                        .and_then(|t| t.children.get(&char::from(b1)))
                        .filter(|t| t.terminal && t.children.keys().all(char::is_ascii))
                    else {
                        continue;
                    };
                    upsert_sorted(
                        &mut pairs,
                        u16::from_le_bytes([b0, b1]),
                        Pair {
                            token_type,
                            follow: next_bits(t2),
                        },
                    );
                }
                [b0, b1, b2]
                    if is_sym(b0)
                        && is_sym(b1)
                        && is_sym(b2)
                        && first_char_clean(b0)
                        && (core.single_tokens.contains(char::from(b0))
                            || core.single_tokens.contains(char::from(b1))
                            || core.single_tokens.contains(char::from(b2))) =>
                {
                    let Some(t3) = core
                        .keyword_trie
                        .children
                        .get(&char::from(b0))
                        .and_then(|t| t.children.get(&char::from(b1)))
                        .and_then(|t| t.children.get(&char::from(b2)))
                        .filter(|t| t.terminal && t.children.keys().all(char::is_ascii))
                    else {
                        continue;
                    };
                    upsert_sorted(
                        &mut triples,
                        u32::from_le_bytes([b0, b1, b2, 0]),
                        Pair {
                            token_type,
                            follow: next_bits(t3),
                        },
                    );
                }
                _ => {}
            }
        }

        let dash_comment = core.comments.get("--") == Some(&None)
            && core.hint_start != "--"
            && first_char_clean(b'-')
            && core
                .keyword_trie
                .children
                .get(&'-')
                .and_then(|t| t.children.get(&'-'))
                .is_some_and(|t| t.terminal && t.children.is_empty());

        let block_comment_follow = (core.comments.get("/*").and_then(Option::as_deref)
            == Some("*/")
            && core.hint_start != "/*"
            && first_char_clean(b'/'))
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
        let mut standard_word_bytes = true;
        for (b, (slot, &c)) in is_word_byte.iter_mut().zip(&class).enumerate() {
            let ok = matches!(c, Class::Word | Class::Digit);
            *slot = ok;
            if ok != ((b as u8).is_ascii_alphanumeric() || b as u8 == b'_') {
                standard_word_bytes = false;
            }
        }

        let mut numeric_suffixes = Vec::new();
        for (suf, name) in &core.numeric_literals {
            if let (Some(key), Some(&tt)) = (pack_suffix(suf.as_bytes()), core.keywords.get(name)) {
                upsert_sorted(&mut numeric_suffixes, key, tt);
            }
        }

        let mut words_map = Vec::new();
        let mut found = Self {
            class,
            is_word_byte,
            standard_word_bytes,
            words: Words::default(),
            first_len_mask: [0; 32],
            long_words: Vec::new(),
            long_lengths: 0,
            word_pairs: Vec::new(),
            word_pair_prefixes: Vec::new(),
            pairs,
            triples,
            numeric_suffixes,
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
                let word = found.word_mut(&mut words_map, keyword);
                word.token_type = token_type;
                word.special |= core.commands.contains(&token_type);
            } else if let Some((w1, w2)) = keyword.split_once(' ')
                && !w1.is_empty()
                && !w2.is_empty()
                && found.is_word(w1)
            {
                if w1.len() <= 16
                    && w2.len() <= 16
                    && !w2.contains(' ')
                    && found.is_word(w2)
                    && *keyword == keyword.to_uppercase()
                    && !is_special_kw(keyword, token_type)
                {
                    let mut node = &core.keyword_trie;
                    let mut ok = true;
                    for ch in keyword.chars() {
                        match node.children.get(&ch) {
                            Some(next) => node = next,
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok && node.terminal && node.children.keys().all(char::is_ascii) {
                        let pair_key = (pack(w1.as_bytes()), pack(w2.as_bytes()));
                        if !node.children.is_empty() {
                            insert_sorted(&mut found.word_pair_prefixes, pair_key);
                        }
                        upsert_sorted(
                            &mut found.word_pairs,
                            pair_key,
                            WordPair {
                                token_type,
                                follow: next_bits(node),
                                upper: Text::from(keyword.as_str()),
                            },
                        );
                    } else {
                        insert_sorted(
                            &mut found.word_pair_prefixes,
                            (pack(w1.as_bytes()), pack(w2.as_bytes())),
                        );
                    }
                } else if !w2.contains(' ') {
                    if w1.len() <= 16 && w2.len() <= 16 && found.is_word(w2) {
                        insert_sorted(
                            &mut found.word_pair_prefixes,
                            (pack(w1.as_bytes()), pack(w2.as_bytes())),
                        );
                    } else {
                        found.word_mut(&mut words_map, w1).special = true;
                    }
                }
            }
        }
        // Record any 2-word prefix of a 3+-word keyword even if the 2-word phrase isn't terminal.
        for keyword in core.keywords.keys() {
            let mut parts = keyword.split(' ');
            if let (Some(w1), Some(w2), Some(_)) = (parts.next(), parts.next(), parts.next())
                && w1.len() <= 16
                && w2.len() <= 16
                && found.is_word(w1)
                && found.is_word(w2)
            {
                insert_sorted(
                    &mut found.word_pair_prefixes,
                    (pack(w1.as_bytes()), pack(w2.as_bytes())),
                );
            }
        }
        found.follow_words(&mut words_map, &core.keyword_trie, &mut String::new());
        let mut first_len_mask = [0u32; 32];
        for &(key, _) in &words_map {
            let key_bytes = key.to_le_bytes();
            let len = key_bytes.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
            if (1..=16).contains(&len) {
                first_len_mask[usize::from(key_bytes[0] & 0x1F)] |= 1u32 << len;
            }
        }
        found.first_len_mask = first_len_mask;
        found.words = Words::from_entries(words_map);
        found
    }

    fn is_word(&self, text: &str) -> bool {
        text.bytes()
            .all(|byte| matches!(self.class[usize::from(byte)], Class::Word | Class::Digit))
    }

    fn word_mut<'a>(&'a mut self, map: &'a mut Vec<(u128, Word)>, text: &str) -> &'a mut Word {
        self.longest = self.longest.max(text.len());
        if text.len() <= 16 {
            let key = pack(text.as_bytes());
            if let Some(idx) = map.iter().position(|(k, _)| *k == key) {
                return &mut map[idx].1;
            }
            map.push((
                key,
                Word {
                    token_type: TokenType::VAR,
                    special: false,
                    follow: 0,
                },
            ));
            let last = map.len() - 1;
            return &mut map[last].1;
        }
        if text.len() < 64 {
            self.long_lengths |= 1u64 << text.len();
        }
        let upper = text.to_ascii_uppercase();
        match self
            .long_words
            .binary_search_by(|(k, _)| k.as_str().cmp(upper.as_str()))
        {
            Ok(idx) => &mut self.long_words[idx].1,
            Err(idx) => {
                self.long_words.insert(
                    idx,
                    (
                        upper,
                        Word {
                            token_type: TokenType::VAR,
                            special: false,
                            follow: 0,
                        },
                    ),
                );
                &mut self.long_words[idx].1
            }
        }
    }

    fn follow_words(&mut self, map: &mut Vec<(u128, Word)>, trie: &Trie<char>, word: &mut String) {
        for (&c, next) in &trie.children {
            if self.is_word(c.encode_utf8(&mut [0; 4])) {
                word.push(c);
                self.follow_words(map, next, word);
                word.pop();
            } else if !word.is_empty() {
                let bit = if c.is_ascii() { 1 << c as u32 } else { 0 };
                self.word_mut(map, word).follow |= bit;
            }
        }
    }

    #[inline]
    fn is_end(&self, bytes: &[u8], at: usize) -> bool {
        bytes
            .get(at)
            .is_none_or(|&byte| self.ends[usize::from(byte)])
    }

    fn scan_word_pair(
        &self,
        bytes: &[u8],
        at: usize,
        p1: u128,
        word: &Word,
    ) -> Option<(usize, TokenType, Option<Text>)> {
        let mut ws = at;
        while let Some(&b) = bytes.get(ws) {
            match b {
                b' ' | b'\t' | b'\n' | b'\r' => ws += 1,
                _ => break,
            }
        }
        let w2_start = ws;
        let w2_end = self.word_end(bytes, w2_start);
        let w2_len = w2_end - w2_start;
        if w2_len == 0 || w2_len > 16 || !self.is_end(bytes, w2_end) {
            return None;
        }
        let pair_key = (p1, pack(&bytes[w2_start..w2_end]));
        let has_prefix = self.word_pair_prefixes.binary_search(&pair_key).is_ok();
        if let Some(wp) = self
            .word_pairs
            .binary_search_by_key(&pair_key, |(k, _)| *k)
            .ok()
            .map(|i| &self.word_pairs[i].1)
        {
            if wp.follow & bit(bytes, w2_end) != 0 || has_prefix {
                return None;
            }
            Some((w2_end, wp.token_type, Some(wp.upper.clone())))
        } else if !has_prefix && (word.follow & !(1 << b' ')) == 0 {
            Some((at, word.token_type, None))
        } else {
            None
        }
    }

    fn scan_dash_comment(&self, bytes: &[u8], start: usize) -> Option<usize> {
        if self.dash_comment_requires_boundary
            && let Some(&b2) = bytes.get(start + 2)
            && !(matches!(b2, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C | 0x1C..=0x1F)
                || b2 < 32
                || b2 == 127)
        {
            return None;
        }
        match find_comment_stop_swar(&bytes[start + 2..], self.comments_terminate_at_newline_only) {
            Some(off) if bytes[start + 2 + off] >= 128 => None,
            Some(off) => Some(start + 2 + off),
            None => Some(bytes.len()),
        }
    }

    fn scan_block_comment(&self, bytes: &[u8], start: usize) -> Option<usize> {
        let mut end = start + 2;
        loop {
            let off = find_block_comment_stop_swar(&bytes[end..])?;
            end += off;
            let b = bytes[end];
            if b >= 128 || b == b'\n' || b == b'\r' {
                return None;
            }
            if b == b'*' && bytes.get(end + 1) == Some(&b'/') {
                return Some(end);
            }
            if self.nested_comments && b == b'/' && bytes.get(end + 1) == Some(&b'*') {
                return None;
            }
            end += 1;
        }
    }

    fn scan_multi_sym(&self, bytes: &[u8], start: usize) -> Option<(usize, TokenType)> {
        let b0 = bytes[start];
        if let (Some(&b1), Some(&b2)) = (bytes.get(start + 1), bytes.get(start + 2))
            && let Some(triple) = self
                .triples
                .binary_search_by_key(&u32::from_le_bytes([b0, b1, b2, 0]), |(k, _)| *k)
                .ok()
                .map(|i| &self.triples[i].1)
            && triple.follow & bit(bytes, start + 3) == 0
        {
            return Some((start + 3, triple.token_type));
        }
        if let Some(&b1) = bytes.get(start + 1)
            && let Some(pair) = self
                .pairs
                .binary_search_by_key(&u16::from_le_bytes([b0, b1]), |(k, _)| *k)
                .ok()
                .map(|i| &self.pairs[i].1)
            && pair.follow & bit(bytes, start + 2) == 0
        {
            return Some((start + 2, pair.token_type));
        }
        None
    }

    #[inline]
    fn word_end(&self, bytes: &[u8], start: usize) -> usize {
        if self.standard_word_bytes {
            start + find_word_end_swar(&bytes[start..])
        } else {
            let mut at = start;
            while at < bytes.len() && self.is_word_byte[usize::from(bytes[at])] {
                at += 1;
            }
            at
        }
    }
}

struct Emit {
    token_type: TokenType,
    start: usize,
    end_excl: usize,
    line: usize,
    col: usize,
    override_text: Option<Text>,
    quoted: bool,
    comments: Vec<String>,
}

trait PlainSink {
    fn last_is_param(&self) -> bool;
    fn last_has_comment(&self) -> bool;
    fn last_token_info(&self, sql: &str) -> Option<(TokenType, usize, usize, bool)>;
    fn push_comment_to_last(&mut self, comment: String);
    fn extend_last_comments(&mut self, comments: Vec<String>);
    fn pop_last_comments(&mut self) -> Option<(usize, Vec<String>)>;
    fn push(&mut self, sql: &str, emit: Emit);
    fn push_plain(
        &mut self,
        sql: &str,
        token_type: TokenType,
        start: usize,
        end_excl: usize,
        pos: (usize, usize),
        quoted: bool,
    );
}

impl PlainSink for Vec<Token> {
    #[inline]
    fn last_is_param(&self) -> bool {
        self.last()
            .is_some_and(|t| t.token_type == TokenType::PARAMETER)
    }

    #[inline]
    fn last_has_comment(&self) -> bool {
        self.last().is_some_and(|t| !t.comments.is_empty())
    }

    #[inline]
    fn last_token_info(&self, _sql: &str) -> Option<(TokenType, usize, usize, bool)> {
        let t = self.last()?;
        Some((t.token_type, t.start, t.end, !t.comments.is_empty()))
    }

    #[inline]
    fn push_comment_to_last(&mut self, comment: String) {
        if let Some(last) = self.last_mut() {
            last.comments.push(comment);
        }
    }

    #[inline]
    fn extend_last_comments(&mut self, comments: Vec<String>) {
        if let Some(last) = self.last_mut() {
            last.comments.extend(comments);
        }
    }

    #[inline]
    fn pop_last_comments(&mut self) -> Option<(usize, Vec<String>)> {
        let prev = self.pop()?;
        Some((prev.start, prev.comments))
    }

    #[inline]
    fn push(&mut self, sql: &str, emit: Emit) {
        let text = match emit.override_text {
            Some(text) => text,
            None if emit.quoted => Text::from(&sql[emit.start + 1..emit.end_excl - 1]),
            None => Text::from(&sql[emit.start..emit.end_excl]),
        };
        self.push(Token {
            token_type: emit.token_type,
            text,
            line: emit.line,
            col: emit.col,
            start: emit.start,
            end: emit.end_excl - 1,
            comments: emit.comments,
        });
    }

    #[inline]
    fn push_plain(
        &mut self,
        sql: &str,
        token_type: TokenType,
        start: usize,
        end_excl: usize,
        (line, col): (usize, usize),
        quoted: bool,
    ) {
        let text = if quoted {
            Text::from(&sql[start + 1..end_excl - 1])
        } else {
            Text::from(&sql[start..end_excl])
        };
        self.push(Token {
            token_type,
            text,
            line,
            col,
            start,
            end: end_excl - 1,
            comments: Vec::new(),
        });
    }
}

impl PlainSink for SpanTokens {
    #[inline]
    fn last_is_param(&self) -> bool {
        self.tokens
            .last()
            .is_some_and(|t| t.token_type == TokenType::PARAMETER)
    }

    #[inline]
    fn last_has_comment(&self) -> bool {
        self.tokens.last().is_some_and(|t| t.has_comments())
    }

    #[inline]
    fn last_token_info(&self, _sql: &str) -> Option<(TokenType, usize, usize, bool)> {
        let t = self.tokens.last()?;
        Some((
            t.token_type,
            t.start as usize,
            t.end as usize,
            t.has_comments(),
        ))
    }

    #[inline]
    fn push_comment_to_last(&mut self, comment: String) {
        self.append_comments_to_last(vec![comment]);
    }

    #[inline]
    fn extend_last_comments(&mut self, comments: Vec<String>) {
        self.append_comments_to_last(comments);
    }

    #[inline]
    fn pop_last_comments(&mut self) -> Option<(usize, Vec<String>)> {
        SpanTokens::pop_last_comments(self)
    }

    #[inline]
    fn push(&mut self, _sql: &str, emit: Emit) {
        let span = match emit.override_text {
            Some(text) => {
                let idx = self.overrides.len() as u32;
                self.overrides.push(text);
                SpanToken::with_override(
                    emit.token_type,
                    emit.start,
                    emit.end_excl - 1,
                    emit.line,
                    emit.col,
                    idx,
                )
            }
            None => SpanToken::plain(
                emit.token_type,
                emit.start,
                emit.end_excl - 1,
                emit.line,
                emit.col,
                emit.quoted,
            ),
        };
        let pos = self.tokens.len();
        self.tokens.push(span);
        if !emit.comments.is_empty() {
            self.attach_comments(pos, emit.comments);
        }
    }

    #[inline]
    fn push_plain(
        &mut self,
        _sql: &str,
        token_type: TokenType,
        start: usize,
        end_excl: usize,
        (line, col): (usize, usize),
        quoted: bool,
    ) {
        self.tokens.push(SpanToken::plain(
            token_type,
            start,
            end_excl - 1,
            line,
            col,
            quoted,
        ));
    }
}

struct ScannedDigit {
    end_at: usize,
    override_text: Option<Text>,
    extra: Option<(TokenType, usize, usize)>,
}

impl TokenizerCore {
    /// Adds the tokens up to the first one that is special, and stops at the end of a token.
    pub(crate) fn _scan_plain(&mut self) {
        let sql = std::mem::take(&mut self.ascii);
        self._scan_plain_str(&sql);
        self.ascii = sql;
    }

    pub(crate) fn _scan_plain_str(&mut self, sql: &str) {
        let mut tokens = std::mem::take(&mut self.tokens);
        self.scan_plain_into(sql, &mut tokens);
        self.tokens = tokens;
    }

    pub(crate) fn _scan_plain_spans(&mut self, sql: &str, out: &mut SpanTokens) {
        self.scan_plain_into(sql, out);
    }

    #[inline(never)]
    fn scan_plain_digit(
        &self,
        sql: &str,
        bytes: &[u8],
        start: usize,
        parameter: bool,
    ) -> Option<ScannedDigit> {
        let plain = &self.tables.plain;
        let mut at = start;
        let mut has_underscore = false;
        let mut had_decimal = false;
        let mut extra_tokens = None;
        let underscore_ok = self.tables.numbers_can_be_underscore_separated;
        loop {
            while at < bytes.len() && bytes[at].is_ascii_digit() {
                at += 1;
            }
            if underscore_ok
                && bytes.get(at) == Some(&b'_')
                && bytes.get(at + 1).is_some_and(u8::is_ascii_digit)
            {
                has_underscore = true;
                at += 1;
                continue;
            }
            break;
        }
        if bytes.get(at) == Some(&b'.') {
            let dot = at;
            at += 1;
            if parameter || !self.tables.numbers_can_have_decimals {
                return None;
            }
            had_decimal = true;
            loop {
                while at < bytes.len() && bytes[at].is_ascii_digit() {
                    at += 1;
                }
                if underscore_ok
                    && at > dot + 1
                    && bytes.get(at) == Some(&b'_')
                    && bytes.get(at + 1).is_some_and(u8::is_ascii_digit)
                {
                    has_underscore = true;
                    at += 1;
                    continue;
                }
                break;
            }
            if at == dot + 1
                && (bytes.get(at) == Some(&b'.')
                    || (!plain.is_end(bytes, at) && !matches!(bytes.get(at), Some(b'e' | b'E'))))
            {
                return None;
            }
        }
        if matches!(bytes.get(at), Some(b'e' | b'E'))
            && !parameter
            && !(underscore_ok && bytes.get(at + 1) == Some(&b'_'))
        {
            let mut exp = at + 1;
            if matches!(bytes.get(exp), Some(b'+' | b'-'))
                && bytes.get(exp + 1).is_some_and(u8::is_ascii_digit)
            {
                exp += 1;
            }
            let digits_start = exp;
            while exp < bytes.len() && bytes[exp].is_ascii_digit() {
                exp += 1;
            }
            if exp == digits_start
                || (underscore_ok && bytes.get(exp) == Some(&b'_'))
                || (!had_decimal && bytes.get(exp) == Some(&b'.'))
            {
                return None;
            }
            at = exp;
        }
        let num_end = at;
        if !plain.numeric_suffixes.is_empty()
            && let Some(&b) = bytes.get(at)
            && b.is_ascii_alphabetic()
        {
            let mut suf_end = at + 1;
            while suf_end < bytes.len() && bytes[suf_end].is_ascii_alphanumeric() {
                suf_end += 1;
            }
            if plain.is_end(bytes, suf_end)
                && let Some(key) = pack_suffix(&bytes[at..suf_end])
                && let Some(suffix_tt) = plain
                    .numeric_suffixes
                    .binary_search_by_key(&key, |(k, _)| *k)
                    .ok()
                    .map(|i| plain.numeric_suffixes[i].1)
            {
                extra_tokens = Some((suffix_tt, at, suf_end));
            } else {
                return None;
            }
        } else if !plain.is_end(bytes, at) {
            return None;
        }
        let override_text = if has_underscore {
            let mut stripped = String::with_capacity(num_end - start);
            for &b in &bytes[start..num_end] {
                if b != b'_' {
                    stripped.push(char::from(b));
                }
            }
            Some(Text::from(stripped))
        } else if extra_tokens.is_some() {
            Some(Text::from(&sql[start..num_end]))
        } else {
            None
        };
        let end_at = extra_tokens.map_or(num_end, |(_, _, suf_end)| suf_end);
        Some(ScannedDigit {
            end_at,
            override_text,
            extra: extra_tokens,
        })
    }

    #[inline(never)]
    fn merge_commented_keyword(
        &self,
        sql: &str,
        prev_tt: TokenType,
        prev_start: usize,
        prev_end: usize,
        start: usize,
        at: usize,
    ) -> Option<(TokenType, Text)> {
        if self.tables.commands.contains(&prev_tt) {
            return None;
        }
        let prev_text = sql.get(prev_start..=prev_end)?;
        let raw_curr = &sql[start..at];
        let mut merged = String::with_capacity(prev_text.len() + 1 + raw_curr.len());
        merged.push_str(prev_text);
        merged.push(' ');
        merged.push_str(raw_curr);
        merged.make_ascii_uppercase();
        let &kt = self.tables.keywords.get(&merged)?;
        Some((kt, merged.into()))
    }

    fn scan_plain_into<S: PlainSink>(&mut self, sql: &str, sink: &mut S) {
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
        let mut line = self._line;
        let mut line_start = self._current.wrapping_sub(self._col);
        let mut at = self._current;
        let mut done = None;
        let mut prev_token_line = self._prev_token_line;
        let mut has_comment = !self._comments.is_empty();
        let mut prev_has_comment = sink.last_has_comment();
        let mut parameter = sink.last_is_param();
        let mut flags = 0u8;
        if has_comment || prev_has_comment {
            flags |= TOKEN_FLAG_HAS_COMMENTS;
        }
        if after_newline(at) {
            (line, line_start) = (line + 1, at);
        }
        'scan: loop {
            let Some(found) = class(at) else {
                if at > self._current {
                    done = Some((at, line, at.wrapping_sub(line_start)));
                }
                flags |= TOKEN_FLAG_VALID;
                break;
            };
            let start = at;
            let mut quoted = false;
            let mut extra_tokens: Option<(TokenType, usize, usize)> = None;
            let (token_type, override_text) = match found {
                Class::Space => {
                    if bytes[at] == b' ' {
                        at += 1;
                        if bytes.get(at) == Some(&b' ') {
                            at += find_non_space_swar(&bytes[at..]);
                        }
                    } else {
                        at += 1;
                    }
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
                    at = plain.word_end(bytes, at);
                    if !ends(at) || parameter {
                        break;
                    }
                    let word_bytes = &bytes[start..at];
                    let len = word_bytes.len();
                    let mut p1 = 0u128;
                    let word = match len {
                        len if len > plain.longest => None,
                        len if len <= 16 => {
                            if (plain.first_len_mask[usize::from(word_bytes[0] & 0x1F)]
                                & (1u32 << len))
                                == 0
                            {
                                None
                            } else {
                                p1 = pack(word_bytes);
                                plain.words.get(p1)
                            }
                        }
                        len if len < 64 && (plain.long_lengths & (1u64 << len)) == 0 => None,
                        len if len < 64 => {
                            let mut buf = [0u8; 64];
                            for (dst, &src) in buf[..len].iter_mut().zip(word_bytes) {
                                *dst = src.to_ascii_uppercase();
                            }
                            std::str::from_utf8(&buf[..len]).ok().and_then(|s| {
                                plain
                                    .long_words
                                    .binary_search_by(|(k, _)| k.as_str().cmp(s))
                                    .ok()
                                    .map(|i| &plain.long_words[i].1)
                            })
                        }
                        _ => break,
                    };
                    if let Some(word) = word {
                        let next_bit = bit(bytes, at);
                        if word.special || word.follow & next_bit != 0 {
                            if !word.special
                                && next_bit == (1 << b' ')
                                && len <= 16
                                && !has_comment
                                && !prev_has_comment
                                && let Some((new_at, tt, text)) =
                                    plain.scan_word_pair(bytes, at, p1, word)
                            {
                                at = new_at;
                                (tt, text)
                            } else {
                                break;
                            }
                        } else {
                            (word.token_type, None)
                        }
                    } else {
                        (TokenType::VAR, None)
                    }
                }
                Class::Digit => {
                    let Some(ScannedDigit {
                        end_at,
                        override_text,
                        extra,
                    }) = self.scan_plain_digit(sql, bytes, start, parameter)
                    else {
                        break;
                    };
                    at = end_at;
                    extra_tokens = extra;
                    (TokenType::NUMBER, override_text)
                }
                Class::Single(token_type) => {
                    let b0 = bytes[start];
                    if b0 == b'|' {
                        flags |= TOKEN_FLAG_HAS_PIPE;
                    }
                    at += 1;
                    if plain.follow[usize::from(b0)] & bit(bytes, at) != 0 {
                        if b0 == b'-' && bytes.get(at) == Some(&b'-') && plain.dash_comment {
                            let Some(end) = plain.scan_dash_comment(bytes, start) else {
                                break 'scan;
                            };
                            let comment = sql[start + 2..end].to_owned();
                            flags |= TOKEN_FLAG_HAS_COMMENTS;
                            if prev_token_line == Some(line) {
                                sink.push_comment_to_last(comment);
                                prev_has_comment = true;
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
                            let Some(found_close) = plain.scan_block_comment(bytes, start) else {
                                break 'scan;
                            };
                            let comment = sql[start + 2..found_close].to_owned();
                            flags |= TOKEN_FLAG_HAS_COMMENTS;
                            if prev_token_line == Some(line) {
                                sink.push_comment_to_last(comment);
                                prev_has_comment = true;
                            } else {
                                self._comments.push(comment);
                                has_comment = true;
                            }
                            at = found_close + 2;
                            done = Some((at, line, at.wrapping_sub(line_start)));
                            continue;
                        }
                        let Some((new_at, tt)) = plain.scan_multi_sym(bytes, start) else {
                            break;
                        };
                        at = new_at;
                        (tt, None)
                    } else {
                        (token_type, None)
                    }
                }
                Class::Quoted(token_type, end) => {
                    let rest = &bytes[start + 1..];
                    let Some(len) = find_quote_stop_swar(rest, end) else {
                        break;
                    };
                    at = start + len + 2;
                    let longer = token_type == TokenType::STRING
                        && plain.follow[usize::from(bytes[start])] & bit(bytes, start + 1) != 0;
                    if rest[len] != end || bytes.get(at) == Some(&end) || longer {
                        break;
                    }
                    quoted = true;
                    (token_type, None)
                }
                Class::Special => {
                    if bytes[start] == b'|' {
                        flags |= TOKEN_FLAG_HAS_PIPE;
                    }
                    let Some((new_at, tt)) = plain.scan_multi_sym(bytes, start) else {
                        break;
                    };
                    at = new_at;
                    (tt, None)
                }
            };
            let mut token_type = token_type;
            let mut token_override = override_text;
            let mut token_start = start;
            let mut token_quoted = quoted;
            let comments = if has_comment || prev_has_comment {
                if has_comment
                    && token_type == TokenType::SEMICOLON
                    && !self._comments.is_empty()
                    && sink.last_token_info(sql).is_some()
                {
                    sink.extend_last_comments(std::mem::take(&mut self._comments));
                    has_comment = false;
                }
                if let Some((prev_tt, prev_start, prev_end, _)) = sink.last_token_info(sql)
                    && let Some((kt, merged)) =
                        self.merge_commented_keyword(sql, prev_tt, prev_start, prev_end, start, at)
                    && let Some((pop_start, mut prev_comments)) = sink.pop_last_comments()
                {
                    prev_comments.extend(std::mem::take(&mut self._comments));
                    self._comments = prev_comments;
                    has_comment = !self._comments.is_empty();
                    token_start = pop_start;
                    token_type = kt;
                    token_override = Some(merged);
                    token_quoted = false;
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
            if matches!(token_type, TokenType::SEMICOLON | TokenType::UESCAPE) {
                flags |= TOKEN_FLAG_HAS_SEMI_OR_UESCAPE;
            }
            if matches!(token_type, TokenType::PIPE | TokenType::PIPE_GT) {
                flags |= TOKEN_FLAG_HAS_PIPE;
            }
            prev_has_comment = !comments.is_empty();
            parameter = token_type == TokenType::PARAMETER && extra_tokens.is_none();
            let col = at.wrapping_sub(line_start);
            if token_override.is_none() && comments.is_empty() {
                sink.push_plain(sql, token_type, token_start, at, (line, col), token_quoted);
            } else {
                sink.push(
                    sql,
                    Emit {
                        token_type,
                        start: token_start,
                        end_excl: at,
                        line,
                        col,
                        override_text: token_override,
                        quoted: token_quoted,
                        comments,
                    },
                );
            }
            if let Some((suffix_tt, suf_start, suf_end)) = extra_tokens {
                sink.push(
                    sql,
                    Emit {
                        token_type: TokenType::DCOLON,
                        start: token_start,
                        end_excl: suf_end,
                        line,
                        col: suf_end.wrapping_sub(line_start),
                        override_text: Some(Text::from("::")),
                        quoted: false,
                        comments: Vec::new(),
                    },
                );
                sink.push(
                    sql,
                    Emit {
                        token_type: suffix_tt,
                        start: token_start,
                        end_excl: suf_end,
                        line,
                        col: suf_end.wrapping_sub(line_start),
                        override_text: Some(Text::from(&sql[suf_start..suf_end])),
                        quoted: false,
                        comments: Vec::new(),
                    },
                );
                at = suf_end;
                parameter = false;
            }
            prev_token_line = Some(line);
            done = Some((at, line, at.wrapping_sub(line_start)));
        }
        self.token_flags |= flags;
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
#[path = "plain_tests.rs"]
mod tests;
