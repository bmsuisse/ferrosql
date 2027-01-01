//! The tokenizer core, which scans SQL into tokens. Positions are character indexes; `None` marks
//! the end of input.

use std::borrow::Borrow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::errors::TokenError;
use crate::helper::{decode_unicode_escapes, seq_get};
use crate::plain::Plain;
use crate::spans::SpanTokens;
use crate::tokens::{
    HeredocTagPattern, HexStringWhitespace, Text, Token, TokenType, TokenizerConfig,
};
use crate::trie::{FastMap, Trie, new_trie};

/// Token-stream summary flags recorded during tokenization so the parser can skip pre-scans.
pub const TOKEN_FLAG_HAS_COMMENTS: u8 = 1;
pub const TOKEN_FLAG_HAS_SEMI_OR_UESCAPE: u8 = 2;
pub const TOKEN_FLAG_HAS_PIPE: u8 = 4;
pub const TOKEN_FLAG_VALID: u8 = 0x80;

// py: sqlglot.tokenizer_core::tokenize (TokenizerCore built by tokens.py::Tokenizer._init_core)
pub fn tokenize(sql: &str, config: &TokenizerConfig) -> Result<Vec<Token>, TokenError> {
    TokenizerCore::_init_core(config).tokenize(sql)
}

/// Runs `fun` with this thread's tokenizer for `key`, built from `config` the first time.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::tokenizer_core::cached;
///
/// let dialect = Dialect::get_or_raise("").unwrap();
/// let config = dialect.tokenizer_config().unwrap();
/// let count = cached("", || config, |core| core.tokenize("SELECT 1").unwrap().len());
/// assert_eq!(count, 2);
/// ```
pub fn cached<C: Borrow<TokenizerConfig>, R>(
    key: &str,
    config: impl FnOnce() -> C,
    fun: impl FnOnce(&mut TokenizerCore) -> R,
) -> R {
    static SHARED: OnceLock<Mutex<FastMap<String, Arc<TokenizerTables>>>> = OnceLock::new();
    thread_local! {
        // Boxed: a core is large and moves out and back in on every call
        static CORES: RefCell<FastMap<String, Box<TokenizerCore>>> = RefCell::default();
    }
    // Taken out while it runs, so that `fun` may ask for another one
    let found = CORES.with_borrow_mut(|cores| cores.remove_entry(key));
    let (key, mut core) = match found {
        Some(pair) => pair,
        None => {
            let shared = SHARED.get_or_init(Mutex::default);
            let tables = {
                let guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                guard.get(key).cloned()
            };
            let tables = match tables {
                Some(tables) => tables,
                None => {
                    let built = Arc::new(TokenizerTables::new(config().borrow()));
                    let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    Arc::clone(guard.entry(key.to_owned()).or_insert_with(|| built))
                }
            };
            let core = Box::new(TokenizerCore::from_tables(tables));
            (key.to_owned(), core)
        }
    };
    let result = fun(&mut core);
    CORES.with_borrow_mut(|cores| cores.insert(key, core));
    result
}

/// `SINGLE_TOKENS`, indexed directly for ASCII: every character of the input is looked up.
#[derive(Clone)]
pub(crate) struct SingleTokens {
    ascii: [Option<TokenType>; 128],
    other: BTreeMap<char, TokenType>,
}

impl SingleTokens {
    fn new(tokens: &BTreeMap<char, TokenType>) -> Self {
        let mut ascii = [None; 128];
        for (&c, &token_type) in tokens {
            if let Some(slot) = ascii.get_mut(c as usize) {
                *slot = Some(token_type);
            }
        }
        let other = tokens.iter().filter(|(c, _)| !c.is_ascii());
        Self {
            ascii,
            other: other.map(|(&c, &t)| (c, t)).collect(),
        }
    }

    pub(crate) fn get(&self, c: char) -> Option<TokenType> {
        match self.ascii.get(c as usize) {
            Some(found) => *found,
            None => self.other.get(&c).copied(),
        }
    }

    pub(crate) fn contains(&self, c: char) -> bool {
        self.get(c).is_some()
    }
}

/// A set of escape strings, shared so that each literal can hold it while scanning.
type Escapes = Arc<BTreeSet<String>>;

/// Immutable dialect lookup tables shared across threads via `Arc`.
#[derive(Clone)]
pub struct TokenizerTables {
    pub(crate) plain: Plain,
    pub(crate) single_tokens: SingleTokens,
    pub(crate) keywords: FastMap<String, TokenType>,
    pub quotes: BTreeMap<String, String>,
    pub format_strings: BTreeMap<String, (String, TokenType)>,
    /// The closing delimiter of each identifier quote, and the escapes within it.
    pub identifiers: BTreeMap<String, (Arc<String>, Escapes)>,
    pub comments: BTreeMap<String, Option<String>>,
    string_escapes: Escapes,
    byte_string_escapes: Escapes,
    pub(crate) commands: Vec<TokenType>,
    command_prefix_tokens: Vec<TokenType>,
    pub(crate) nested_comments: bool,
    pub(crate) dash_comment_requires_boundary: bool,
    pub(crate) comments_terminate_at_newline_only: bool,
    pub(crate) hint_start: String,
    tokens_preceding_hint: Vec<TokenType>,
    has_bit_strings: bool,
    has_hex_strings: bool,
    hex_string_whitespace: Option<HexStringWhitespace>,
    pub(crate) numeric_literals: BTreeMap<String, String>,
    pub(crate) var_single_tokens: Vec<char>,
    string_escapes_allowed_in_raw_strings: bool,
    heredoc_tag_pattern: Option<HeredocTagPattern>,
    heredoc_string_alternative: TokenType,
    pub(crate) keyword_trie: Trie<char>,
    pub(crate) numbers_can_be_underscore_separated: bool,
    pub(crate) numbers_can_have_decimals: bool,
    identifiers_can_start_with_digit: bool,
    unescaped_sequences: BTreeMap<String, String>,
    numeric_escapes: BTreeMap<String, (i64, usize, usize, i64)>,
    drop_unknown_escapes: bool,
    numeric_escapes_are_bytes: bool,
    byte_strings_are_bytes: bool,
    lone_surrogate_replacement: String,
    unquoted_path_terminators: Vec<char>,
}

// py: sqlglot.tokenizer_core::TokenizerCore
#[derive(Clone)]
pub struct TokenizerCore {
    pub(crate) tables: Arc<TokenizerTables>,

    /// Scratch buffers, kept so that scanning a word allocates nothing.
    word: String,
    upper: String,

    sql: Vec<char>,
    /// The input again if it is ASCII, so that a slice of it is a copy of bytes.
    pub(crate) ascii: String,
    pub(crate) size: usize,
    pub(crate) tokens: Vec<Token>,
    _start: usize,
    pub(crate) _current: usize,
    pub(crate) _line: usize,
    pub(crate) _col: usize,
    pub(crate) _comments: Vec<String>,
    pub(crate) _char: Option<char>,
    pub(crate) _end: bool,
    pub(crate) _peek: Option<char>,
    pub(crate) _prev_token_line: Option<usize>,
    pub(crate) _has_unicode_identifiers: bool,
    pub(crate) token_flags: u8,
    /// Position where `_advance` would index past the input; reported as an error at the end.
    _index_error: Option<usize>,
}

impl Deref for TokenizerCore {
    type Target = TokenizerTables;
    fn deref(&self) -> &Self::Target {
        &self.tables
    }
}

// py: sqlglot/tokenizer_core.py::_CHAR_UPPER
fn char_upper(c: char) -> char {
    c.to_ascii_uppercase()
}

// py: str.isspace (Unicode White_Space plus the ASCII separators U+001C..U+001F)
pub fn py_isspace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

// py: str.isalnum (approximated with Rust's Unicode alphanumeric test)
fn py_isalnum(c: char) -> bool {
    c.is_alphanumeric()
}

// py: str.isidentifier for one character (approximated with Rust's alphabetic test)
fn py_isidentifier(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

// py: str.strip
fn py_strip(s: &str) -> String {
    s.trim_matches(py_isspace).to_owned()
}

// py: sql[start:end] with Python's clamping of out-of-range and negative indexes
fn py_slice(s: &[char], start: isize, end: isize) -> String {
    let n = s.len() as isize;
    let norm = |i: isize| if i < 0 { (n + i).max(0) } else { i.min(n) };
    let (a, b) = (norm(start), norm(end));
    if a >= b {
        String::new()
    } else {
        s[a as usize..b as usize].iter().collect()
    }
}

// py: str.encode("utf-8").decode("latin-1")
fn latin1_of_utf8(s: &str) -> String {
    s.bytes().map(char::from).collect()
}

// py: `c in set` for a set of one-character strings
fn has_char(set: &BTreeSet<String>, c: char) -> bool {
    let mut buf = [0u8; 4];
    set.contains(&*c.encode_utf8(&mut buf))
}

// py: `s == c` where `c` is a one-character string or None
fn opt_eq(c: Option<char>, s: &str) -> bool {
    let mut it = s.chars();
    match (c, it.next()) {
        (Some(a), Some(b)) => a == b && it.next().is_none(),
        _ => false,
    }
}

// py: TokenizerCore._add raising from a nested _scan, or any Python IndexError
fn index_error() -> TokenError {
    TokenError::new("list index out of range", None, None)
}

// py: sqlglot.tokens::_convert_quotes
fn pairs_to_map(pairs: &[(String, String)]) -> BTreeMap<String, String> {
    pairs.iter().cloned().collect()
}

// py: int(text, base) accepts only these spellings (a sign, a base prefix, single underscores
// Single underscores are allowed between digits; Unicode decimal digits are rejected.
pub fn py_int_valid(text: &str, base: u32) -> bool {
    let t = text.trim_matches(py_isspace);
    let t = t.strip_prefix(['+', '-']).unwrap_or(t);
    // every caller passes 2 or 16
    let prefix = if base == 2 { "0b" } else { "0x" };
    let mut rest = t;
    let had_prefix =
        rest.len() >= 2 && rest.is_char_boundary(2) && rest[..2].eq_ignore_ascii_case(prefix);
    if had_prefix {
        rest = &rest[2..];
        rest = rest.strip_prefix('_').unwrap_or(rest);
    }
    let mut prev_digit = false;
    if rest.is_empty() {
        return false;
    }
    for c in rest.chars() {
        if c == '_' {
            if !prev_digit {
                return false;
            }
            prev_digit = false;
        } else if c.is_digit(base) {
            prev_digit = true;
        } else {
            return false;
        }
    }
    prev_digit
}

impl TokenizerTables {
    fn new(config: &TokenizerConfig) -> Self {
        let quotes = pairs_to_map(&config.quotes);
        let identifiers = pairs_to_map(&config.identifiers);

        let mut format_strings: BTreeMap<String, (String, TokenType)> = BTreeMap::new();
        for (s, e) in &quotes {
            for p in ["n", "N"] {
                format_strings.insert(format!("{p}{s}"), (e.clone(), TokenType::NATIONAL_STRING));
            }
        }
        let format_lists: [(&Vec<(String, String)>, TokenType); 8] = [
            (&config.bit_strings, TokenType::BIT_STRING),
            (&config.byte_strings, TokenType::BYTE_STRING),
            (&config.hex_strings, TokenType::HEX_STRING),
            (&config.national_raw_strings, TokenType::NATIONAL_RAW_STRING),
            (&config.raw_strings, TokenType::RAW_STRING),
            (&config.heredoc_strings, TokenType::HEREDOC_STRING),
            (&config.unicode_strings, TokenType::UNICODE_STRING),
            (&config.unicode_identifiers, TokenType::UNICODE_IDENTIFIER),
        ];
        for (pairs, token_type) in format_lists {
            for (p, e) in pairs {
                format_strings.insert(p.clone(), (e.clone(), token_type));
            }
        }

        let mut comments: BTreeMap<String, Option<String>> = config
            .comments
            .iter()
            .map(|(c, end)| (c.clone(), end.clone()))
            .collect();
        comments.insert("{#".to_owned(), Some("#}".to_owned()));
        if config.keywords.contains_key(&config.hint_start) {
            comments.insert(config.hint_start.clone(), Some("*/".to_owned()));
        }

        let keyword_trie = new_trie(
            config
                .keywords
                .keys()
                .chain(comments.keys())
                .chain(quotes.keys())
                .chain(format_strings.keys())
                .filter(|key| {
                    key.contains(' ') || config.single_tokens.keys().any(|s| key.contains(*s))
                })
                .map(|key| key.to_uppercase()),
        );

        let mut tables = Self {
            plain: Plain::default(),
            single_tokens: SingleTokens::new(&config.single_tokens),
            keywords: config
                .keywords
                .iter()
                .map(|(keyword, &token_type)| (keyword.clone(), token_type))
                .collect(),
            quotes,
            format_strings,
            identifiers: identifiers
                .into_iter()
                .map(|(start, end)| {
                    let escapes = config.identifier_escapes.iter().chain([&end]);
                    let escapes = Arc::new(escapes.cloned().collect());
                    (start, (Arc::new(end), escapes))
                })
                .collect(),
            comments,
            string_escapes: Arc::new(config.string_escapes.iter().cloned().collect()),
            byte_string_escapes: Arc::new(config.byte_string_escapes.iter().cloned().collect()),
            commands: config.commands.clone(),
            command_prefix_tokens: config.command_prefix_tokens.clone(),
            nested_comments: config.nested_comments,
            dash_comment_requires_boundary: config.dash_comment_requires_boundary,
            comments_terminate_at_newline_only: config.comments_terminate_at_newline_only,
            hint_start: config.hint_start.clone(),
            tokens_preceding_hint: config.tokens_preceding_hint.clone(),
            has_bit_strings: !config.bit_strings.is_empty(),
            has_hex_strings: !config.hex_strings.is_empty(),
            hex_string_whitespace: config.hex_string_whitespace,
            numeric_literals: config.numeric_literals.clone(),
            var_single_tokens: config.var_single_tokens.clone(),
            string_escapes_allowed_in_raw_strings: config.string_escapes_allowed_in_raw_strings,
            heredoc_tag_pattern: config.heredoc_tag_pattern.or(config
                .heredoc_tag_is_identifier
                .then_some(HeredocTagPattern::Identifier)),
            heredoc_string_alternative: config.heredoc_string_alternative,
            keyword_trie,
            numbers_can_be_underscore_separated: config.numbers_can_be_underscore_separated,
            numbers_can_have_decimals: config.numbers_can_have_decimals,
            identifiers_can_start_with_digit: config.identifiers_can_start_with_digit,
            unescaped_sequences: config.unescaped_sequences.clone(),
            numeric_escapes: config.numeric_escapes.clone(),
            drop_unknown_escapes: config.drop_unknown_escapes,
            numeric_escapes_are_bytes: config.numeric_escapes_are_bytes,
            byte_strings_are_bytes: config.byte_strings_are_bytes,
            lone_surrogate_replacement: config.lone_surrogate_replacement.clone(),
            unquoted_path_terminators: config.unquoted_path_terminators.clone(),
        };
        tables.plain = Plain::new(&tables);
        tables
    }
}

impl TokenizerCore {
    fn from_tables(tables: Arc<TokenizerTables>) -> Self {
        Self {
            tables,
            word: String::new(),
            upper: String::new(),
            sql: Vec::new(),
            ascii: String::new(),
            size: 0,
            tokens: Vec::new(),
            _start: 0,
            _current: 0,
            _line: 1,
            _col: 0,
            _comments: Vec::new(),
            _char: None,
            _end: false,
            _peek: None,
            _prev_token_line: None,
            _has_unicode_identifiers: false,
            token_flags: 0,
            _index_error: None,
        }
    }

    // py: sqlglot/tokens.py::Tokenizer._init_core (with the __init_subclass__ derivations)
    pub fn _init_core(config: &TokenizerConfig) -> Self {
        Self::from_tables(Arc::new(TokenizerTables::new(config)))
    }

    fn reset(&mut self) {
        // Drop oversized scratch buffers so one huge script doesn't pin peak RAM in TLS.
        const MAX_RETAINED: usize = 64 * 1024;
        if self.sql.capacity() > MAX_RETAINED {
            self.sql = Vec::new();
        } else {
            self.sql.clear();
        }
        for buf in [&mut self.ascii, &mut self.word, &mut self.upper] {
            if buf.capacity() > MAX_RETAINED {
                *buf = String::new();
            } else {
                buf.clear();
            }
        }
        self.size = 0;
        self.tokens = Vec::new();
        self._start = 0;
        self._current = 0;
        self._line = 1;
        self._col = 0;
        self._comments = Vec::new();
        self._char = None;
        self._end = false;
        self._peek = None;
        self._prev_token_line = None;
        self._has_unicode_identifiers = false;
        self.token_flags = 0;
        self._index_error = None;
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore.tokenize
    pub fn tokenize(&mut self, sql: &str) -> Result<Vec<Token>, TokenError> {
        self._run(sql)?;
        Ok(self.tokens.clone())
    }

    /// [`Self::tokenize`] for a caller that does not read [`Self::tokens`] afterwards: the tokens
    /// are moved out instead of copied.
    pub fn tokenize_once(&mut self, sql: &str) -> Result<Vec<Token>, TokenError> {
        self._run(sql)?;
        Ok(std::mem::take(&mut self.tokens))
    }

    /// Summary flags (`TOKEN_FLAG_*`) recorded by the most recent tokenize call.
    #[inline]
    pub fn token_flags(&self) -> u8 {
        self.token_flags
    }

    /// Tokenizes `sql` into compact byte-span tokens, avoiding per-token string allocations on the
    /// plain ASCII fast path.
    pub fn tokenize_spans(&mut self, sql: &str) -> Result<SpanTokens, TokenError> {
        self.reset();
        self.size = sql.len();
        let mut out = SpanTokens::with_capacity(sql.len() / 3 + 4);
        self._scan_plain_spans(sql, &mut out);
        if self._current >= sql.len() && self._index_error.is_none() {
            if !self._comments.is_empty()
                && let Some(last) = out.tokens.last_mut()
            {
                let taken = std::mem::take(&mut self._comments);
                if last.has_comments() {
                    if let Some(existing) = out.comments.get_mut(last.comment_idx as usize) {
                        existing.extend(taken);
                    }
                } else {
                    let idx = out.comments.len() as u32;
                    out.comments.push(taken);
                    last.set_comment_idx(idx);
                }
            }
            return Ok(out);
        }
        // Fallback: replay from byte 0 into the full scanner so complex syntax/errors match `_run`.
        self._run(sql)?;
        Ok(SpanTokens::from_tokens(std::mem::take(&mut self.tokens)))
    }

    fn _run(&mut self, sql: &str) -> Result<(), TokenError> {
        self.reset();
        self.size = sql.len();
        // Dense SQL averages roughly one token per three characters.
        self.tokens.reserve(sql.len() / 3 + 4);
        self._scan_plain_str(sql);
        if self._current >= sql.len() && self._index_error.is_none() {
            if !self._comments.is_empty()
                && let Some(last) = self.tokens.last_mut()
            {
                last.comments.extend(std::mem::take(&mut self._comments));
            }
            return Ok(());
        }
        if sql.is_ascii() {
            self.ascii.push_str(sql);
            self.size = self.ascii.len();
        } else {
            self.sql.extend(sql.chars());
            self.size = self.sql.len();
        }

        let failed_at = match (self._scan(false), self._index_error) {
            (_, Some(position)) => Some(position),
            (Ok(()), None) => None,
            (Err(_), None) => Some(self._current),
        };
        let scanned = match failed_at {
            None => Ok(()),
            Some(current) => {
                if self.sql.is_empty() && !self.ascii.is_empty() {
                    self.sql.extend(self.ascii.bytes().map(char::from));
                }
                let start = current.saturating_sub(50);
                let end = (current + 50).min(self.size.saturating_sub(1));
                let context = py_slice(&self.sql, start as isize, end as isize);
                Err(TokenError::new(
                    &format!("Error tokenizing '{context}'"),
                    Some(start as i64),
                    Some(end as i64),
                ))
            }
        };
        // Runs even after a scan error, and its own error replaces the scan error.
        if self._has_unicode_identifiers {
            self._decode_unicode_identifiers()?;
        }
        scanned
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore.tokens (partial tokens survive an error)
    pub fn tokens(&self) -> &[Token] {
        &self.tokens
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._decode_unicode_identifiers
    fn _decode_unicode_identifiers(&mut self) -> Result<(), TokenError> {
        let mut tokens = std::mem::take(&mut self.tokens);
        let mut out: Vec<Token> = Vec::with_capacity(tokens.len());
        for i in 0..tokens.len() {
            if tokens[i].token_type != TokenType::UNICODE_IDENTIFIER {
                out.push(tokens[i].clone());
                continue;
            }

            let mut escape = "\\".to_owned();
            let keyword = seq_get(&tokens, (i + 1) as isize).cloned();
            if let Some(keyword) = keyword
                && keyword.token_type == TokenType::VAR
                && keyword.text.to_uppercase() == "UESCAPE"
            {
                let literal = seq_get(&tokens, (i + 2) as isize).cloned();
                let Some(literal) = literal.filter(|l| {
                    matches!(
                        l.token_type,
                        TokenType::STRING | TokenType::BYTE_STRING | TokenType::HEREDOC_STRING
                    )
                }) else {
                    return Err(TokenError::new(
                        "UESCAPE must be followed by a string literal",
                        Some(keyword.start as i64),
                        Some(keyword.end as i64 + 1),
                    ));
                };
                escape = literal.text.to_string();
                let mut last_end = literal.end;
                let mut j = i + 3;
                while j < tokens.len() && tokens[j].token_type == TokenType::UESCAPE {
                    last_end = tokens[j].end;
                    escape.push_str(&tokens[j].text);
                    j += 1;
                }
                let single = escape
                    .chars()
                    .next()
                    .filter(|_| escape.chars().count() == 1);
                let valid = single.is_some_and(|c| {
                    c.is_ascii() && !c.is_ascii_hexdigit() && !"+'\" \t\n\r\u{b}\u{c}\0".contains(c)
                });
                if !valid {
                    return Err(TokenError::new(
                        "Invalid Unicode escape character",
                        Some(literal.start as i64),
                        Some(last_end as i64 + 1),
                    ));
                }
                tokens[i + 1].token_type = TokenType::UESCAPE;
                tokens[i + 2].token_type = TokenType::UESCAPE;
            }

            let mut token = tokens[i].clone();
            let decoded = decode_unicode_escapes(&token.text, &escape, true);
            match decoded {
                Ok(text) if !text.is_empty() && !text.contains('\0') => token.text = text.into(),
                _ => {
                    return Err(TokenError::new(
                        "Invalid Unicode identifier",
                        Some(token.start as i64),
                        Some(token.end as i64 + 1),
                    ));
                }
            }
            token.token_type = TokenType::IDENTIFIER;
            out.push(token);
        }
        self.tokens = out;
        Ok(())
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._scan
    fn _scan(&mut self, check_semicolon: bool) -> Result<(), TokenError> {
        while self.size != 0 && !self._end {
            if !check_semicolon && !self.ascii.is_empty() {
                self._scan_plain();
                if self._end {
                    break;
                }
            }
            // Lazily widen ASCII input to `Vec<char>` only when the fallback scanner runs.
            if self.sql.is_empty() && !self.ascii.is_empty() {
                self.sql.extend(self.ascii.bytes().map(char::from));
            }
            let mut current = self._current;

            // Skip spaces here rather than iteratively calling advance() for performance reasons
            while current < self.size {
                let c = self.sql[current];
                if c == ' ' || c == '\t' {
                    current += 1;
                } else {
                    break;
                }
            }

            let offset = if current > self._current {
                (current - self._current) as isize
            } else {
                1
            };

            self._start = current;
            self._advance(offset, false);

            if !self._char.is_some_and(py_isspace) {
                match self._char {
                    Some(c) if c.is_ascii_digit() => self._scan_number()?,
                    Some(c) => match self.identifiers.get(&*c.encode_utf8(&mut [0; 4])) {
                        Some((end, escapes)) => {
                            let (end, escapes) = (end.clone(), escapes.clone());
                            self._scan_identifier(&end, &escapes)?;
                        }
                        None => self._scan_keywords()?,
                    },
                    None => self._scan_keywords()?,
                }
            }

            if check_semicolon && self._peek == Some(';') {
                break;
            }
        }

        if !self._comments.is_empty()
            && let Some(last) = self.tokens.last_mut()
        {
            last.comments.extend(self._comments.clone());
        }
        Ok(())
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._chars
    /// Whether the `size` characters starting at the current one spell `text`.
    fn _chars_are(&self, size: usize, text: &str) -> bool {
        if size == 1 {
            return opt_eq(self._char, text);
        }

        let start = self._current.saturating_sub(1);
        let end = start + size;

        if end <= self.size {
            self.sql[start..end].iter().copied().eq(text.chars())
        } else {
            text.is_empty()
        }
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._advance
    fn _advance(&mut self, i: isize, alnum: bool) {
        let char = self._char;

        if char == Some('\n') || char == Some('\r') {
            // Ensures we don't count an extra line if we get a \r\n line break sequence
            if !(char == Some('\r') && self._peek == Some('\n')) {
                self._col = i as usize;
                self._line += 1;
            }
        } else {
            self._col = self._col.wrapping_add_signed(i);
        }

        self._current = self._current.wrapping_add_signed(i);
        self._end = self._current >= self.size;
        if self._current > self.size {
            self._index_error.get_or_insert(self._current);
        }
        self._char = self.sql.get(self._current.wrapping_sub(1)).copied();
        self._peek = if self._end {
            None
        } else {
            self.sql.get(self._current).copied()
        };

        if alnum && self._char.is_some_and(py_isalnum) {
            // Cache to local variables instead of attributes for better performance
            let mut col = self._col;
            let mut current = self._current;
            let mut end = self._end;
            let mut peek = self._peek;

            while peek.is_some_and(py_isalnum) {
                col += 1;
                current += 1;
                end = current >= self.size;
                peek = if end {
                    None
                } else {
                    self.sql.get(current).copied()
                };
            }

            self._col = col;
            self._current = current;
            self._end = end;
            self._peek = peek;
            self._char = self.sql.get(current - 1).copied();
        }
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._text
    fn _text(&self) -> String {
        match self.ascii.get(self._text_range()) {
            Some(text) if !self.ascii.is_empty() => text.to_owned(),
            _ => self._text_chars().iter().collect(),
        }
    }

    /// The current text as a token holds it, without allocating when short.
    fn _token_text(&self) -> Text {
        match self.ascii.get(self._text_range()) {
            Some(text) if !self.ascii.is_empty() => text.into(),
            _ => Text::from_chars(self._text_chars()),
        }
    }

    fn _text_range(&self) -> std::ops::Range<usize> {
        let start = self._start.min(self.size);
        start..self._current.clamp(start, self.size)
    }

    /// The characters of `_text`, without making a string of them.
    fn _text_chars(&self) -> &[char] {
        &self.sql[self._text_range()]
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._add
    fn _add(&mut self, token_type: TokenType, text: Option<Text>) -> Result<(), TokenError> {
        self._prev_token_line = Some(self._line);

        if !self._comments.is_empty()
            && token_type == TokenType::SEMICOLON
            && let Some(last) = self.tokens.last_mut()
        {
            last.comments.extend(std::mem::take(&mut self._comments));
        }

        let mut token_type = token_type;
        let mut text = text;
        let merge = match self.tokens.last() {
            Some(prev)
                if (!self._comments.is_empty() || !prev.comments.is_empty())
                    && !self.commands.contains(&prev.token_type) =>
            {
                let keyword = format!(
                    "{} {}",
                    py_slice(&self.sql, prev.start as isize, prev.end as isize + 1),
                    self._text()
                )
                .to_uppercase();
                self.keywords
                    .get(&keyword)
                    .copied()
                    .map(|kt| (kt, keyword, prev.start))
            }
            _ => None,
        };
        if let Some((kt, keyword, prev_start)) = merge {
            let mut prev = self.tokens.pop().ok_or_else(index_error)?;
            prev.comments.extend(std::mem::take(&mut self._comments));
            self._comments = prev.comments;
            self._start = prev_start;
            token_type = kt;
            text = Some(keyword.into());
        }

        let text = text.unwrap_or_else(|| self._token_text());

        self.tokens.push(Token {
            token_type,
            text,
            line: self._line,
            col: self._col,
            start: self._start,
            end: self._current.wrapping_sub(1),
            comments: std::mem::take(&mut self._comments),
        });

        // If we have either a semicolon or a begin token before the command's token, we'll parse
        // whatever follows the command's token as a string
        // T-SQL, whose `END` is no command: `GO` ends a batch and `PRINT` takes an expression,
        // neither the rest as a string.
        if self.commands.contains(&token_type)
            && (self.commands.contains(&TokenType::END)
                || !self.tokens.last().is_some_and(|t| {
                    ["GO", "PRINT"]
                        .iter()
                        .any(|w| t.text.eq_ignore_ascii_case(w))
                }))
            && self._peek != Some(';')
            && (self.tokens.len() == 1
                || self
                    .command_prefix_tokens
                    .contains(&self.tokens[self.tokens.len() - 2].token_type))
        {
            self._add_command_string()?;
        }
        Ok(())
    }

    /// The end of `_add`: scans the rest of a command and keeps it as one string.
    // py: sqlglot/tokenizer_core.py::TokenizerCore._add
    fn _add_command_string(&mut self) -> Result<(), TokenError> {
        ferrosql_base::helper::maybe_grow(|| {
            let start = self._current;
            let count = self.tokens.len();
            self._scan(true)?;
            // An index error unwinds from the nested scan, leaving its tokens in place.
            if self._index_error.is_some() {
                return Ok(());
            }
            self.tokens.truncate(count);
            let text = py_strip(&py_slice(&self.sql, start as isize, self._current as isize));
            if !text.is_empty() {
                self._add(TokenType::STRING, Some(text.into()))?;
            }
            Ok(())
        })
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._scan_keywords
    fn _scan_keywords(&mut self) -> Result<(), TokenError> {
        let mut chars = std::mem::take(&mut self.word);
        chars.clear();
        let result = self._scan_keywords_in(&mut chars);
        self.word = chars;
        result
    }

    fn _scan_keywords_in(&mut self, chars: &mut String) -> Result<(), TokenError> {
        let sql_size = self.size;
        let mut size: usize = 0;
        // Length of the prefix of `chars` that is a whole keyword
        let mut word: Option<usize> = None;
        chars.extend(self._char);
        let mut char: Option<char> = self._char;
        let mut prev_space = false;
        let mut skip = false;
        let mut trie: &Trie<char> = &self.keyword_trie;
        let mut single_token = char.is_some_and(|c| self.single_tokens.contains(c));

        while !chars.is_empty() {
            if !skip {
                let Some(c) = char else { break };
                let Some(sub) = trie.children.get(&char_upper(c)) else {
                    break;
                };
                trie = sub;
                if trie.terminal {
                    word = Some(chars.len());
                }
            }

            let end = self._current + size;
            size += 1;

            if end < sql_size {
                let c = self.sql[end];
                char = Some(c);
                single_token = single_token || self.single_tokens.contains(c);
                let is_space = py_isspace(c);

                if !is_space || !prev_space {
                    if is_space {
                        char = Some(' ');
                    }
                    chars.push(char.unwrap_or(c));
                    prev_space = is_space;
                    skip = false;
                } else {
                    skip = true;
                }
            } else {
                char = None;
                break;
            }
        }

        if let Some(len) = word {
            let word = &chars[..len];
            if self._scan_string(word)? {
                return Ok(());
            }
            if self._scan_comment(word)? {
                return Ok(());
            }
            if prev_space || single_token || char.is_none() {
                let mut buf = [0u8; 64];
                let token_type = if word.is_ascii() && word.len() <= buf.len() {
                    for (dst, src) in buf[..word.len()].iter_mut().zip(word.bytes()) {
                        *dst = src.to_ascii_uppercase();
                    }
                    std::str::from_utf8(&buf[..word.len()])
                        .ok()
                        .and_then(|upper| self.keywords.get(upper).copied())
                } else {
                    self.keywords.get(&word.to_uppercase()).copied()
                };
                if let Some(token_type) = token_type {
                    let upper = word.to_uppercase();
                    self._advance(size as isize - 1, false);
                    if matches!(token_type, TokenType::STAGE_PATH | TokenType::URI_START) {
                        self._scan_unquoted_path(token_type)?;
                    } else {
                        self._add(token_type, Some(upper.into()))?;
                    }
                    return Ok(());
                }
            }
        }

        if let Some(c) = self._char
            && let Some(token_type) = self.single_tokens.get(c)
        {
            self._add(token_type, Some((&*c.encode_utf8(&mut [0; 4])).into()))?;
            return Ok(());
        }

        self._scan_var()
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._scan_comment
    fn _scan_comment(&mut self, comment_start: &str) -> Result<bool, TokenError> {
        let Some(comment_end) = self.comments.get(comment_start).cloned() else {
            return Ok(false);
        };

        if comment_start == "--" && self.dash_comment_requires_boundary {
            let boundary_index = self._current + 1;
            if boundary_index < self.size {
                let boundary_char = self.sql[boundary_index];
                if !(py_isspace(boundary_char)
                    || (boundary_char as u32) < 32
                    || boundary_char as u32 == 127)
                {
                    return Ok(false);
                }
            }
        }

        let comment_start_line = self._line;
        let comment_start_size = comment_start.chars().count();

        match comment_end.filter(|end| !end.is_empty()) {
            Some(comment_end) => {
                self._advance(comment_start_size as isize, false);

                let mut comment_count = 1;
                let comment_end_size = comment_end.chars().count();
                let nested_comments = self.nested_comments;

                while !self._end {
                    if self._chars_are(comment_end_size, &comment_end) {
                        comment_count -= 1;
                        if comment_count == 0 {
                            break;
                        }
                    }

                    self._advance(1, true);

                    // Nested comments are allowed by some dialects, e.g. databricks, duckdb, postgres
                    if nested_comments
                        && !self._end
                        && self._chars_are(comment_end_size, comment_start)
                    {
                        self._advance(comment_start_size as isize, false);
                        comment_count += 1;
                    }
                }

                let text = py_slice(
                    self._text_chars(),
                    comment_start_size as isize,
                    -(comment_end_size as isize) + 1,
                );
                self._comments.push(text);
                self._advance(comment_end_size as isize - 1, false);
                // An index error here is reported before the comment reaches a token.
                if self._index_error.is_some() {
                    return Err(index_error());
                }
            }
            None => {
                let mut _peek = self._peek;
                let terminates_at_carriage_return = !self.comments_terminate_at_newline_only;
                while !self._end
                    && _peek != Some('\n')
                    && (!terminates_at_carriage_return || _peek != Some('\r'))
                {
                    self._advance(1, true);
                    _peek = self._peek;
                }
                let text = self._text_chars();
                let text = text[comment_start_size.min(text.len())..].iter().collect();
                self._comments.push(text);
            }
        }

        if comment_start == self.hint_start
            && self
                .tokens
                .last()
                .is_some_and(|token| self.tokens_preceding_hint.contains(&token.token_type))
        {
            self._add(TokenType::HINT, None)?;
        }

        // Leading comment is attached to the succeeding token, whilst trailing comment to the preceding.
        // Multiple consecutive comments are preserved by appending them to the current comments list.
        if self._prev_token_line == Some(comment_start_line) {
            let comments = std::mem::take(&mut self._comments);
            self.tokens
                .last_mut()
                .ok_or_else(index_error)?
                .comments
                .extend(comments);
            self._prev_token_line = Some(self._line);
        }

        Ok(true)
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._scan_number
    fn _scan_number(&mut self) -> Result<(), TokenError> {
        if self._char == Some('0') {
            let peek = self._peek.map(char_upper);
            if peek == Some('B') && self.has_bit_strings {
                return self._scan_bits();
            } else if peek == Some('X') {
                return if self.has_hex_strings {
                    self._scan_hex()
                } else {
                    self._add(TokenType::NUMBER, None)
                };
            }
        }

        let mut decimal = false;
        let mut scientific = 0;
        let numbers_can_be_underscore_separated = self.numbers_can_be_underscore_separated;
        let identifiers_can_start_with_digit = self.identifiers_can_start_with_digit;

        let mut is_underscore_separated = false;
        let mut number_text = String::new();
        let mut numeric_literal = String::new();
        let mut numeric_type: Option<TokenType> = None;

        loop {
            if self._peek.is_some_and(|c| c.is_ascii_digit()) {
                // Batch consecutive digits: scan ahead to find how many
                let mut end = self._current + 1;
                while end < self.size && self.sql[end].is_ascii_digit() {
                    end += 1;
                }
                self._advance((end - self._current) as isize, false);
            } else if self._peek == Some('.') && !decimal {
                if self
                    .tokens
                    .last()
                    .is_some_and(|t| t.token_type == TokenType::PARAMETER)
                    || !self.numbers_can_have_decimals
                {
                    break;
                }
                decimal = true;
                self._advance(1, false);
            } else if matches!(self._peek, Some('-') | Some('+')) && scientific == 1 {
                // Only consume +/- if followed by a digit
                if self._current + 1 < self.size && self.sql[self._current + 1].is_ascii_digit() {
                    scientific += 1;
                    self._advance(1, false);
                } else {
                    break;
                }
            } else if self._peek.is_some_and(|c| char_upper(c) == 'E')
                && scientific == 0
                && !(numbers_can_be_underscore_separated
                    && self._current + 1 < self.size
                    && self.sql[self._current + 1] == '_')
            {
                scientific += 1;
                self._advance(1, false);
            } else if self._peek == Some('_')
                && numbers_can_be_underscore_separated
                && self._char.is_some_and(|c| c.is_ascii_digit())
                && self._current + 1 < self.size
                && self.sql[self._current + 1].is_ascii_digit()
            {
                is_underscore_separated = true;
                self._advance(1, false);
            } else if self._peek.is_some_and(py_isidentifier) {
                number_text = self._text();

                while let Some(c) = self
                    ._peek
                    .filter(|c| !py_isspace(*c) && !self.single_tokens.contains(*c))
                {
                    numeric_literal.push(c);
                    self._advance(1, false);
                }

                numeric_type = self
                    .numeric_literals
                    .get(&numeric_literal.to_uppercase())
                    .and_then(|name| self.keywords.get(name))
                    .copied();

                if numeric_type.is_some() {
                    break;
                } else if identifiers_can_start_with_digit {
                    return self._add(TokenType::VAR, None);
                }

                self._advance(-(numeric_literal.chars().count() as isize), false);
                break;
            } else {
                break;
            }
        }

        if number_text.is_empty() {
            number_text = py_slice(&self.sql, self._start as isize, self._current as isize);
        }

        if is_underscore_separated {
            number_text = number_text.replace('_', "");
        }

        self._add(TokenType::NUMBER, Some(number_text.into()))?;

        // Normalize inputs such as 123L to 123::BIGINT so that they're parsed as casts
        if let Some(numeric_type) = numeric_type {
            self._add(TokenType::DCOLON, Some("::".into()))?;
            self._add(numeric_type, Some(numeric_literal.into()))?;
        }
        Ok(())
    }

    fn _scan_radix(&mut self, base: u32, token_type: TokenType) -> Result<(), TokenError> {
        self._advance(1, false);
        let value = self._extract_value();
        // If `value` can't be parsed in `base`, fallback to tokenizing it as an identifier
        if py_int_valid(&value, base) {
            self._add(
                token_type,
                Some(value.chars().skip(2).collect::<String>().into()),
            )
        } else {
            self._add(TokenType::IDENTIFIER, None)
        }
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._scan_bits
    fn _scan_bits(&mut self) -> Result<(), TokenError> {
        self._scan_radix(2, TokenType::BIT_STRING)
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._scan_hex
    fn _scan_hex(&mut self) -> Result<(), TokenError> {
        self._scan_radix(16, TokenType::HEX_STRING)
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._extract_value
    fn _extract_value(&mut self) -> String {
        loop {
            let char = self._peek.filter(|c| !py_isspace(*c));
            match char {
                Some(c) if !self.single_tokens.contains(c) => self._advance(1, true),
                _ => break,
            }
        }

        self._text()
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._scan_string
    fn _scan_string(&mut self, start: &str) -> Result<bool, TokenError> {
        let mut base: Option<u32> = None;
        let mut token_type = TokenType::STRING;
        let mut escapes;
        let mut end: String;
        let mut heredoc_tag: Option<String> = None;

        if let Some(e) = self.quotes.get(start) {
            escapes = self.string_escapes.clone();
            end = e.clone();
        } else if let Some((e, ty)) = self.format_strings.get(start).cloned() {
            escapes = self.string_escapes.clone();
            end = e;
            token_type = ty;

            match ty {
                TokenType::UNICODE_IDENTIFIER => {
                    self._has_unicode_identifiers = true;
                    escapes = Arc::new(BTreeSet::from([end.clone()]));
                }
                TokenType::BYTE_STRING => escapes = self.byte_string_escapes.clone(),
                TokenType::HEX_STRING => base = Some(16),
                TokenType::BIT_STRING => base = Some(2),
                TokenType::HEREDOC_STRING => {
                    let tag = if let Some(pattern) = self.heredoc_tag_pattern {
                        let rest = self.sql.get(self._current..).unwrap_or_default();
                        let tag: String = rest[..pattern.match_len(rest)].iter().collect();
                        if !self._starts_with_at(&end, self._current + tag.chars().count()) {
                            let alternative = self.heredoc_string_alternative;
                            self._add(alternative, None)?;
                            return Ok(true);
                        }
                        for _ in tag.chars() {
                            self._advance(1, false);
                        }
                        self._advance(end.chars().count() as isize, false);
                        tag
                    } else {
                        self._advance(1, false);
                        if opt_eq(self._char, &end) {
                            String::new()
                        } else {
                            let string_escapes = self.string_escapes.clone();
                            self._extract_string(&end, &string_escapes, true, false)?
                        }
                    };
                    heredoc_tag = Some(tag);
                }
                _ => {}
            }
            if let Some(tag) = heredoc_tag {
                end = format!("{start}{tag}{end}");
            }
        } else {
            return Ok(false);
        }

        self._advance(start.chars().count() as isize, false);
        let raw_string = matches!(
            token_type,
            TokenType::RAW_STRING | TokenType::NATIONAL_RAW_STRING | TokenType::HEREDOC_STRING
        );
        let bytes_literal = token_type == TokenType::BYTE_STRING && self.byte_strings_are_bytes;
        let mut text = self._extract_string(&end, &escapes, raw_string, bytes_literal)?;

        if let Some(base) = base
            && !text.is_empty()
        {
            let valid = if let Some(whitespace) = self.hex_string_whitespace.filter(|_| base == 16)
            {
                text = text
                    .chars()
                    .filter(|c| !whitespace.is_removed(*c))
                    .collect();
                text.len() % 2 == 0 && text.chars().all(|c| c.is_ascii_hexdigit())
            } else {
                py_int_valid(&text, base)
            };
            if !valid {
                return Err(TokenError::new(
                    &format!(
                        "Numeric string contains invalid characters from {}:{}",
                        self._line, self._start
                    ),
                    None,
                    None,
                ));
            }
        }

        self._add(token_type, Some(text.as_str().into()))?;
        let n = self.tokens.len();
        if self._has_unicode_identifiers
            && matches!(token_type, TokenType::STRING | TokenType::BYTE_STRING)
            && n >= 3
            && self.tokens[n - 3].token_type == TokenType::UNICODE_IDENTIFIER
            && self.tokens[n - 2].token_type == TokenType::VAR
            && self.tokens[n - 2].text.to_uppercase() == "UESCAPE"
        {
            // Bare continuations inherit the first literal's rules, including E-string escapes.
            while let Some(match_end) = self._match_quote_continuation(self._current) {
                while self._current < match_end {
                    self._advance(1, false);
                    if self._char == Some('-') {
                        self._start = self._current - 1;
                        self._scan_comment("--")?;
                    }
                }

                self._start = self._current - 1;
                self._advance(1, false);
                let continuation = self._extract_string("'", &escapes, false, false)?;
                self._add(TokenType::UESCAPE, Some(continuation.into()))?;
            }
        }
        Ok(true)
    }

    // py: sql.startswith(s, pos)
    fn _starts_with_at(&self, s: &str, pos: usize) -> bool {
        let chars: Vec<char> = s.chars().collect();
        self.sql.get(pos..pos + chars.len()) == Some(chars.as_slice())
    }

    // py: sqlglot/tokenizer_core.py::_QUOTE_CONTINUATION
    /// Matches a bare quote continuation at `pos`; returns the end of the match.
    fn _match_quote_continuation(&self, pos: usize) -> Option<usize> {
        let at = |i: usize| self.sql.get(i).copied();
        let is_blank = |c: Option<char>| matches!(c, Some(' ' | '\t' | '\u{c}' | '\u{b}'));
        let is_line_char = |c: Option<char>| matches!(c, Some(c) if c != '\r' && c != '\n');
        let mut p = pos;
        while is_blank(at(p)) {
            p += 1;
        }
        if at(p) == Some('-') && at(p + 1) == Some('-') {
            p += 2;
            while is_line_char(at(p)) {
                p += 1;
            }
        }
        if !matches!(at(p), Some('\r' | '\n')) {
            return None;
        }
        p += 1;
        loop {
            match at(p) {
                Some(' ' | '\t' | '\u{c}' | '\u{b}' | '\r' | '\n') => p += 1,
                Some('-') if at(p + 1) == Some('-') => {
                    p += 2;
                    while is_line_char(at(p)) {
                        p += 1;
                    }
                    if !matches!(at(p), Some('\r' | '\n')) {
                        return None;
                    }
                    p += 1;
                }
                _ => break,
            }
        }
        (at(p) == Some('\'')).then_some(p + 1)
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._scan_identifier
    fn _scan_identifier(
        &mut self,
        identifier_end: &str,
        escapes: &BTreeSet<String>,
    ) -> Result<(), TokenError> {
        self._advance(1, false);
        let text = self._extract_string(identifier_end, escapes, false, false)?;
        self._add(TokenType::IDENTIFIER, Some(text.into()))
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._scan_unquoted_path
    fn _scan_unquoted_path(&mut self, token_type: TokenType) -> Result<(), TokenError> {
        while self
            ._peek
            .is_some_and(|c| !py_isspace(c) && !self.unquoted_path_terminators.contains(&c))
        {
            self._advance(1, true);
        }

        let text = self._text();
        let token_type = if text == "@" {
            TokenType::PARAMETER
        } else {
            token_type
        };
        self._add(token_type, Some(text.into()))
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._scan_var
    fn _scan_var(&mut self) -> Result<(), TokenError> {
        while let Some(peek) = self._peek {
            if py_isspace(peek) {
                break;
            }
            if !self.var_single_tokens.contains(&peek) && self.single_tokens.contains(peek) {
                break;
            }
            self._advance(1, true);
        }

        let token_type = if self
            .tokens
            .last()
            .is_some_and(|token| token.token_type == TokenType::PARAMETER)
        {
            TokenType::VAR
        } else {
            self._keyword_of_text().unwrap_or(TokenType::VAR)
        };
        self._add(token_type, None)
    }

    /// The keyword kind of the current text, if it is one (case-insensitive).
    fn _keyword_of_text(&mut self) -> Option<TokenType> {
        let mut upper = std::mem::take(&mut self.upper);
        upper.clear();
        upper.extend(self._text_chars());
        let found = if upper.is_ascii() {
            upper.make_ascii_uppercase();
            self.keywords.get(&upper)
        } else {
            self.keywords.get(&upper.to_uppercase())
        };
        let found = found.copied();
        self.upper = upper;
        found
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._read_numeric_escape
    fn _read_numeric_escape(
        &self,
        start: usize,
        base: i64,
        min_digits: usize,
        max_digits: usize,
        max_value: i64,
    ) -> (i64, usize) {
        let mut value: i64 = 0;
        let mut end = start;
        let limit = (start + max_digits).min(self.size);

        while end < limit {
            let digit = self.sql[end].to_digit(16).map_or(16, i64::from);
            if digit >= base || value * base + digit > max_value {
                break;
            }
            value = value * base + digit;
            end += 1;
        }

        if end - start >= min_digits {
            (value, end)
        } else {
            (-1, end)
        }
    }

    /// Looks up the numeric escape spec for `peek`; octal escapes (`\0`..`\7`) share key `"0"`.
    fn _numeric_escape_spec(&self, peek: Option<char>) -> Option<(bool, (i64, usize, usize, i64))> {
        let c = peek?;
        let is_octal = matches!(c, '0'..='7');
        let mut buf = [0u8; 4];
        let key = if is_octal {
            "0"
        } else {
            c.encode_utf8(&mut buf)
        };
        self.numeric_escapes
            .get(key)
            .copied()
            .map(|spec| (is_octal, spec))
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._read_byte_escape
    fn _read_byte_escape(&self, pos: usize) -> (i64, usize) {
        let peek = self.sql.get(pos + 1).copied();
        match self._numeric_escape_spec(peek) {
            Some((is_octal, (base, min_digits, max_digits, max_value)))
                if base == 8 || max_value <= 0xFF =>
            {
                let start = if is_octal { pos + 1 } else { pos + 2 };
                let (value, end) =
                    self._read_numeric_escape(start, base, min_digits, max_digits, max_value);
                (if value >= 0 { value & 0xFF } else { value }, end)
            }
            _ => (-1, pos),
        }
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._scan_numeric_escape
    fn _scan_numeric_escape(&mut self) -> String {
        let start = self._current;
        let peek = self._peek;

        // Octal escapes start with a digit (e.g. \101), the others with a letter (e.g. \x41)
        let Some((is_octal, (base, min_digits, max_digits, max_value))) =
            self._numeric_escape_spec(peek)
        else {
            return String::new();
        };

        let (mut value, mut end) = self._read_numeric_escape(
            if is_octal { start } else { start + 1 },
            base,
            min_digits,
            max_digits,
            max_value,
        );

        // With byte semantics, octal and hex escapes encode a byte, so octal values wrap around,
        // e.g. \541 is \x61
        let is_byte = self.numeric_escapes_are_bytes && (base == 8 || max_value <= 0xFF);
        if is_byte && value >= 0 {
            value &= 0xFF;
        }

        // A UTF-16 surrogate is only valid as a high half (D800-DBFF) followed by an escaped
        // low half (DC00-DFFF), e.g. \uD83D\uDE00 is U+1F600
        if (0xD800..=0xDFFF).contains(&value) {
            let mut low: i64 = -1;
            let mut low_end = end;
            let next: String = self.sql[end.min(self.size)..(end + 2).min(self.size)]
                .iter()
                .collect();
            if value <= 0xDBFF && next == format!("\\{}", peek.unwrap_or_default()) {
                (low, low_end) =
                    self._read_numeric_escape(end + 2, base, min_digits, max_digits, max_value);
            }

            if (0xDC00..=0xDFFF).contains(&low) {
                value = 0x10000 + ((value - 0xD800) << 10) + (low - 0xDC00);
                end = low_end;
            } else if !self.lone_surrogate_replacement.is_empty() && end < self.size {
                // A lone surrogate isn't a character, so some engines replace it (e.g. with ?)
                self._advance((end - start + 1) as isize, false);
                return self.lone_surrogate_replacement.clone();
            } else {
                // A lone surrogate isn't a character, so the escape isn't decoded
                value = -1;
            }
        }

        // Decodes a multi-byte UTF-8 run; invalid bytes fall back to one code point each.
        if is_byte && (0xC2..=0xF4).contains(&value) {
            let mut run: Vec<u8> = vec![value as u8];
            let mut run_end = end;
            let byte_count = if value < 0xE0 {
                2
            } else if value < 0xF0 {
                3
            } else {
                4
            };
            while run.len() < byte_count && self.sql.get(run_end).copied() == Some('\\') {
                let (byte, byte_end) = self._read_byte_escape(run_end);
                if !(0x80..=0xBF).contains(&byte) {
                    break;
                }
                run.push(byte as u8);
                run_end = byte_end;
            }

            let decoded = String::from_utf8(run).unwrap_or_default();
            if !decoded.is_empty() && run_end < self.size {
                self._advance((run_end - start + 1) as isize, false);
                return decoded;
            }
        }

        // -1 means the escape isn't decoded, e.g. because it has too few digits. An escape at the
        // end of the input is left to the caller, which reports the unterminated string
        if value >= 0 && end < self.size {
            self._advance((end - start + 1) as isize, false);
            return char::from_u32(value as u32)
                .map(String::from)
                .unwrap_or_default();
        }

        String::new()
    }

    // py: sqlglot/tokenizer_core.py::TokenizerCore._extract_string
    fn _extract_string(
        &mut self,
        delimiter: &str,
        escapes: &BTreeSet<String>,
        raw_string: bool,
        bytes_literal: bool,
    ) -> Result<String, TokenError> {
        let mut text = String::new();
        let delim_size = delimiter.chars().count();

        // Fast path: a string with no backslash or other escapes is found by a plain scan.
        if delim_size == 1 {
            let pos = self._current - 1;
            let delim_char = delimiter.chars().next().unwrap_or_default();
            let found = self.sql[pos.min(self.size)..]
                .iter()
                .position(|&c| c == delim_char)
                .map(|i| i + pos);

            if let Some(end) = found {
                // A doubled delimiter (e.g. the '' escape) continues the string, so take the slow path.
                let doubled_escape = end + 1 < self.size
                    && self.sql[end + 1] == delim_char
                    && escapes.contains(delimiter);
                // A backslash needs escape processing, so it takes the slow path too.
                let needs_backslash_check =
                    !self.unescaped_sequences.is_empty() || escapes.contains("\\");
                let has_backslash = self.sql[pos..end].contains(&'\\');
                if !doubled_escape && !(needs_backslash_check && has_backslash) {
                    let newlines = self.sql[pos..end].iter().filter(|&&c| c == '\n').count();
                    if newlines > 0 {
                        self._line += newlines;
                        let last_newline = self.sql[pos..end]
                            .iter()
                            .rposition(|&c| c == '\n')
                            .map_or(0, |i| i + pos);
                        self._col = end - last_newline;
                    } else {
                        self._col += end - pos;
                    }

                    self._current = end + 1;
                    self._end = self._current >= self.size;
                    self._char = self.sql.get(end).copied();
                    self._peek = if self._end {
                        None
                    } else {
                        self.sql.get(self._current).copied()
                    };
                    text = py_slice(&self.sql, pos as isize, end as isize);
                    if bytes_literal && !text.is_ascii() {
                        text = latin1_of_utf8(&text);
                    }
                    return Ok(text);
                }
            }
        }

        loop {
            let backslash_escape =
                !raw_string && self._char == Some('\\') && has_char(escapes, '\\');

            // Numeric escapes come first, since they may overlap fixed sequences (e.g. \000 vs \0)
            if backslash_escape && !self.numeric_escapes.is_empty() {
                let decoded = self._scan_numeric_escape();
                if !decoded.is_empty() {
                    text.push_str(&decoded);
                    continue;
                }
            }

            // An escape at the end of the input is left to the checks below, which report the
            // unterminated string
            if !raw_string
                && !self.unescaped_sequences.is_empty()
                && self._char.is_some_and(|c| has_char(escapes, c))
                && self._current + 1 < self.size
            {
                let key: String = [self._char, self._peek].iter().flatten().collect();
                if let Some(unescaped_sequence) = self.unescaped_sequences.get(&key).cloned() {
                    // Advance one char at a time so that line numbers are updated for a newline
                    if matches!(self._peek, Some('\n') | Some('\r')) {
                        self._advance(1, false);
                        self._advance(1, false);
                    } else {
                        self._advance(2, false);
                    }
                    text.push_str(&unescaped_sequence);
                    continue;
                }
            }

            // Not decoded: drop the backslash if configured, unless the string is unterminated
            if backslash_escape && self.drop_unknown_escapes && self._current + 1 < self.size {
                // Advance one char at a time so that line numbers are updated if `peek` is a newline
                let peek = self._peek.unwrap_or_default();
                self._advance(1, false);
                self._advance(1, false);
                if bytes_literal {
                    text.push_str(&latin1_of_utf8(peek.encode_utf8(&mut [0; 4])));
                } else {
                    text.push(peek);
                }
                continue;
            }

            // An escaped quote before a multi-char quote delimiter must be consumed here, or the delimiter check ends the string early.
            let peek_matches_delimiter = opt_eq(self._peek, delimiter);
            let escaped_delimiter = peek_matches_delimiter
                || (delim_size > 1
                    && self._peek == delimiter.chars().next()
                    && self
                        ._peek
                        .is_some_and(|c| self.quotes.contains_key(&*c.encode_utf8(&mut [0; 4]))));

            let char_escapes = self._char.is_some_and(|c| has_char(escapes, c));
            let peek_escapes = self._peek.is_some_and(|c| has_char(escapes, c));
            let char_is_quote = self
                ._char
                .is_some_and(|c| self.quotes.contains_key(&*c.encode_utf8(&mut [0; 4])));
            let pair = self._char.zip(self._peek).filter(|_| {
                (self.string_escapes_allowed_in_raw_strings || !raw_string)
                    && char_escapes
                    && (escaped_delimiter || peek_escapes)
                    && (!char_is_quote || self._char == self._peek)
            });
            if let Some((c, p)) = pair {
                if !escaped_delimiter || raw_string {
                    text.push(c);
                }
                text.push(p);

                if self._current + 1 < self.size {
                    self._advance(2, false);
                } else {
                    return Err(TokenError::new(
                        &format!("Missing {delimiter} from {}:{}", self._line, self._current),
                        None,
                        None,
                    ));
                }
            } else {
                if self._chars_are(delim_size, delimiter) {
                    if delim_size > 1 {
                        for _ in 0..delim_size - 1 {
                            self._advance(1, false);
                        }
                    }
                    break;
                }

                if self._end {
                    return Err(TokenError::new(
                        &format!("Missing {delimiter} from {}:{}", self._line, self._start),
                        None,
                        None,
                    ));
                }

                let current = self._current - 1;
                self._advance(1, true);
                let mut chunk = py_slice(&self.sql, current as isize, self._current as isize - 1);
                if bytes_literal && !chunk.is_ascii() {
                    chunk = latin1_of_utf8(&chunk);
                }
                text.push_str(&chunk);
            }
        }

        Ok(text)
    }
}
