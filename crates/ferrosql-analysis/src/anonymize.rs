//! Anonymizes SQL by rewriting its token stream.
//!
//! The one thing it needs from the parser is the caller's `is_function`. All positions are in characters.

use std::collections::{BTreeMap, HashMap};

use crate::athena::athena_tokenize;
use crate::dialect_tokenizers::tokenizer_config;
use crate::dialects::Dialect;
use crate::tokenizer_core::{TokenizerCore, py_isspace};
use crate::tokens::{Token, TokenType, TokenizerConfig};

const ALPHABET: &[u8; 26] = b"abcdefghijklmnopqrstuvwxyz";

fn is_anonymized(token_type: TokenType) -> bool {
    is_quoted(token_type) || matches!(token_type, TokenType::NUMBER | TokenType::VAR)
}

fn is_quoted(token_type: TokenType) -> bool {
    matches!(
        token_type,
        TokenType::BIT_STRING
            | TokenType::BYTE_STRING
            | TokenType::HEX_STRING
            | TokenType::HEREDOC_STRING
            | TokenType::IDENTIFIER
            | TokenType::NATIONAL_RAW_STRING
            | TokenType::NATIONAL_STRING
            | TokenType::RAW_STRING
            | TokenType::STRING
            | TokenType::UNICODE_STRING
            | TokenType::UNICODE_IDENTIFIER
    )
}

// py: sqlglot/anonymize.py::anonymize (parser_class)
/// The `is_function` for a dialect: whether a name is a function of its parser.
/// `false` for an unknown dialect.
pub fn is_function(dialect: &str, name: &str) -> bool {
    Dialect::get_or_raise(dialect).is_ok_and(|dialect| {
        let parser = dialect.data.parser;
        parser.entry(|flags| flags.functions, name).is_some()
            || parser.entry(|flags| flags.function_parsers, name).is_some()
    })
}

fn dialect_tokenizer(dialect: &str) -> Option<(TokenizerConfig, TokenizerCore)> {
    let config = tokenizer_config(dialect)?;
    let core = TokenizerCore::_init_core(&config);
    Some((config, core))
}

/// `anonymize` of a SQL string; what the tokenizer could not read is appended as an UNKNOWN token.
/// `None` for an unknown dialect.
// py: sqlglot/anonymize.py::anonymize
pub fn anonymize(
    sql: &str,
    dialect: &str,
    is_function: impl Fn(&str) -> bool,
) -> Option<Vec<Token>> {
    let (config, mut tokenizer) = dialect_tokenizer(dialect)?;
    let result = match dialect {
        "athena" => athena_tokenize(&mut tokenizer, sql, None).ok(),
        _ => tokenizer.tokenize(sql).ok(),
    };
    let (mut tokens, errored) = match result {
        Some(tokens) => (tokens, false),
        None => (tokenizer.tokens().to_vec(), true),
    };
    alias_tokens(&mut tokens, &config, &tokenizer, is_function);

    if errored {
        let chars: Vec<char> = sql.chars().collect();
        let mut start = tokens.last().map_or(0, |token| token.end + 1);
        let length = chars.len();
        while start < length && py_isspace(chars[start]) {
            start += 1;
        }
        if start < length {
            // The first two characters are kept so that the delimiter the tokenizer choked
            // on is still visible, e.g. 'u, /*, $$, `u
            let mut text: String = chars[start..length.min(start + 2)].iter().collect();
            text.push_str(&".".repeat((length - start).saturating_sub(2)));
            let before = &chars[..start];
            let line_start = before.iter().rposition(|c| *c == '\n');
            tokens.push(Token {
                token_type: TokenType::UNKNOWN,
                text: text.into(),
                line: before.iter().filter(|c| **c == '\n').count() + 1,
                col: line_start.map_or(start + 1, |newline| start - newline),
                start,
                end: length - 1,
                comments: Vec::new(),
            });
        }
    }
    Some(tokens)
}

/// `anonymize` of a token list, in place. `None` for an unknown dialect.
// py: sqlglot/anonymize.py::anonymize
pub fn anonymize_tokens(
    tokens: &mut [Token],
    dialect: &str,
    is_function: impl Fn(&str) -> bool,
) -> Option<()> {
    let (config, tokenizer) = dialect_tokenizer(dialect)?;
    alias_tokens(tokens, &config, &tokenizer, is_function);
    Some(())
}

fn alias_tokens(
    tokens: &mut [Token],
    config: &TokenizerConfig,
    tokenizer: &TokenizerCore,
    is_function: impl Fn(&str) -> bool,
) {
    let hint_start = config.hint_start.as_str();
    let hint_end = tokenizer
        .comments
        .get(hint_start)
        .and_then(Option::as_deref);
    let nested = config.nested_comments;

    let mut seen: HashMap<(bool, String), String> = HashMap::new();
    let mut counter = 0;

    for i in 0..tokens.len() {
        let called = tokens
            .get(i + 1)
            .is_some_and(|next| next.token_type == TokenType::L_PAREN);
        let token = &mut tokens[i];
        for comment in &mut token.comments {
            *comment = _blank(comment.chars());
        }

        if token.token_type == TokenType::HINT {
            // A hint's text is the whole /*+ ... */ comment, so its body is blanked as well
            let chars: Vec<char> = token.text.chars().collect();
            let (mut text, stop) = _blank_comment(&chars, 0, hint_start, hint_end, nested);
            text.push_str(&_blank(chars.iter().skip(stop).copied()));
            token.text = text.into();
            continue;
        }

        // A function name can live in either registry, e.g. JSON_OBJECT is only in
        // FUNCTION_PARSERS
        if token.token_type == TokenType::VAR && called && is_function(&token.text.to_uppercase()) {
            continue;
        }
        if !is_anonymized(token.token_type) || token.text.is_empty() {
            continue;
        }

        let is_number = token.token_type == TokenType::NUMBER;
        let alias = seen
            .entry((is_number, token.text.to_string()))
            .or_insert_with(|| {
                let alias = if is_number {
                    _number_alias(counter, &token.text)
                } else {
                    _alias(counter, &token.text)
                };
                counter += 1;
                alias
            });
        token.text = alias.as_str().into();
    }
}

/// Recreates the (anonymized) SQL string from the original `sql` and token positions.
// py: sqlglot/anonymize.py::render
pub fn render(sql: &str, tokens: &[Token], dialect: &str) -> Option<String> {
    let (config, tokenizer) = dialect_tokenizer(dialect)?;
    let nested = config.nested_comments;

    let mut comments: Vec<(&str, Option<&str>)> = tokenizer
        .comments
        .iter()
        .map(|(start, end)| (start.as_str(), end.as_deref()))
        .collect();
    ferrosql_sql::helper::insertion_sort_by(&mut comments, |a, b| {
        b.0.chars().count().cmp(&a.0.chars().count())
    });

    // Quotes, format strings and identifiers share one map: a later entry replaces an earlier one.
    let formats = tokenizer.format_strings.iter();
    let quotes: BTreeMap<&String, &String> = (tokenizer.quotes.iter())
        .chain(formats.map(|(start, (end, _))| (start, end)))
        .chain(
            tokenizer
                .identifiers
                .iter()
                .map(|(start, (end, _))| (start, &**end)),
        )
        .collect();
    let mut quotes: Vec<(&str, &str)> = quotes
        .into_iter()
        .map(|(open, close)| (open.as_str(), close.as_str()))
        .collect();
    // Opens of one length are distinct, so their order among themselves cannot matter.
    ferrosql_sql::helper::insertion_sort_by(&mut quotes, |a, b| {
        (b.0.chars().count(), b.1.chars().count()).cmp(&(a.0.chars().count(), a.1.chars().count()))
    });

    let chars: Vec<char> = sql.chars().collect();
    let slice = |start: usize, end: usize| {
        let end = end.min(chars.len());
        &chars[start.min(end)..end]
    };

    let mut result = String::new();
    let mut prev = 0;
    let mut uescape_alias = "";

    for (i, token) in tokens.iter().enumerate() {
        result.push_str(&_redact(slice(prev, token.start), &comments, nested));
        prev = token.end + 1;
        let span = slice(token.start, prev);
        let verbatim = || span.iter().collect::<String>();
        let text = match token.token_type {
            // Blanked in place by `anonymize`, or synthesized by it, so already span-shaped
            TokenType::HINT | TokenType::UNKNOWN => token.text.to_string(),
            kind if is_anonymized(kind) => _fit(span, &token.text, &quotes, kind),
            TokenType::UESCAPE if token.text.to_uppercase() == "UESCAPE" => {
                // `tokens[i - 1]`, which is the last token when `i` is 0
                let previous = i.checked_sub(1).unwrap_or(tokens.len() - 1);
                uescape_alias = &tokens[previous].text;
                verbatim()
            }
            // Keep the alias literal when it contains the clause's escape character.
            TokenType::UESCAPE
                if !token.text.is_empty() && uescape_alias.contains(token.text.as_str()) =>
            {
                format!("{:<width$}", "'!'", width = span.len())
            }
            _ => verbatim(),
        };
        result.push_str(&text);
    }

    result.push_str(&_redact(slice(prev, chars.len()), &comments, nested));
    Some(result)
}

// py: sqlglot/anonymize.py::_alias
fn _alias(mut counter: usize, text: &str) -> String {
    let mut digits = Vec::new();
    while counter > 0 {
        digits.push(char::from(ALPHABET[counter % ALPHABET.len()]));
        counter /= ALPHABET.len();
    }

    let width = text.chars().filter(|c| !py_isspace(*c)).count();
    let pad = width.saturating_sub(digits.len());
    let mut letters = std::iter::repeat_n('a', pad).chain(digits.into_iter().rev());

    text.chars()
        .filter_map(|c| {
            if py_isspace(c) {
                Some(c)
            } else {
                letters.next()
            }
        })
        .collect()
}

// py: sqlglot/anonymize.py::_number_alias
fn _number_alias(counter: usize, text: &str) -> String {
    if text.chars().count() > 4000 {
        let mut digits_seen = false;
        return text
            .chars()
            .map(|c| {
                if !c.is_ascii_digit() {
                    return c;
                }
                let digit = if digits_seen { '0' } else { '1' };
                digits_seen = true;
                digit
            })
            .collect();
    }

    let sep = ['e', 'E'].into_iter().find(|sep| text.contains(*sep));
    let (mantissa, exponent) = sep
        .and_then(|sep| text.split_once(sep))
        .unwrap_or((text, ""));
    let (sign, exponent) = match exponent.strip_prefix(['-', '+']) {
        Some(rest) => exponent.split_at(exponent.len() - rest.len()),
        None => ("", exponent),
    };
    let exponent_length = exponent.chars().count();

    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let integer_length = integer.chars().count();
    let digits = integer_length + fraction.chars().count();
    let (mut result, carry) = numeral(digits, counter);
    if mantissa.contains('.') {
        // The result is ASCII, so byte and character positions agree.
        result.insert(integer_length.min(result.len()), '.');
    }
    if let Some(sep) = sep {
        // The exponent marker is kept even when there are no digits after it, e.g. 1e
        result.push(sep);
        result.push_str(sign);
        if exponent_length > 0 {
            result.push_str(&numeral(exponent_length, carry).0);
        }
    }

    result
}

/// `10 ** (width - 1) + counter % (9 * 10 ** (width - 1))` in decimal, and the quotient.
fn numeral(width: usize, counter: usize) -> (String, usize) {
    let zeros = width.saturating_sub(1);
    let power = u32::try_from(zeros)
        .ok()
        .and_then(|z| 10_usize.checked_pow(z));
    match power.and_then(|power| Some((power, power.checked_mul(9)?))) {
        Some((power, span)) => ((power + counter % span).to_string(), counter / span),
        // The span exceeds any counter, so the sum is a 1, zeros and the counter.
        None => {
            let tail = counter.to_string();
            let fill = "0".repeat(zeros.saturating_sub(tail.len()));
            (format!("1{fill}{tail}"), 0)
        }
    }
}

/// Fits `alias` into the quoted region of `span`, so the two are always the same length.
// py: sqlglot/anonymize.py::_fit
fn _fit(span: &[char], alias: &str, quotes: &[(&str, &str)], token_type: TokenType) -> String {
    let (mut start, mut end) = (0, 0);

    if is_quoted(token_type) {
        for (open, close) in quotes {
            let open: Vec<char> = open.chars().collect();
            let close: Vec<char> = close.chars().collect();
            if span.len() >= open.len() + close.len()
                && span.starts_with(&open)
                && span.ends_with(&close)
            {
                (start, end) = (open.len(), close.len());

                if token_type == TokenType::HEREDOC_STRING {
                    // A heredoc's tag is part of its delimiter, e.g. $tag$body$tag$
                    let body = &span[..span.len() - end];
                    let open_end = (start..=span.len()).find(|at| span[*at..].starts_with(&close));
                    let close_start = (0..=body.len())
                        .rev()
                        .find(|at| body[*at..].starts_with(&open));
                    if let (Some(open_end), Some(close_start)) = (open_end, close_start)
                        && start <= open_end
                        && open_end < close_start
                    {
                        (start, end) = (open_end + close.len(), span.len() - close_start);
                    }
                }

                break;
            }
        }
    }

    let width = span.len().saturating_sub(start + end);
    let length = alias.chars().count();
    let text = |part: &[char]| part.iter().collect::<String>();
    let head = text(&span[..start.min(span.len())]);
    let tail = text(&span[span.len().saturating_sub(end)..]);
    if token_type == TokenType::IDENTIFIER && end > 0 && length < width {
        let fitted = format!("{head}{alias}{tail}");
        return format!("{fitted:<total$}", total = span.len());
    }
    let pad = if token_type == TokenType::NUMBER {
        "0"
    } else {
        "a"
    };
    let padding = pad.repeat(width.saturating_sub(length));
    let alias: String = alias.chars().take(width).collect();

    format!("{head}{padding}{alias}{tail}")
}

// py: sqlglot/anonymize.py::_blank
fn _blank(sql: impl IntoIterator<Item = char>) -> String {
    sql.into_iter()
        .map(|c| if py_isspace(c) { c } else { '.' })
        .collect()
}

/// Blanks the body of the comment at `i`, returning its text and the index past it.
// py: sqlglot/anonymize.py::_blank_comment
fn _blank_comment(
    sql: &[char],
    i: usize,
    start: &str,
    end: Option<&str>,
    nested: bool,
) -> (String, usize) {
    let start_chars: Vec<char> = start.chars().collect();
    let body = i + start_chars.len();
    let from_body = sql.get(body..).unwrap_or_default();
    let blank = |stop: usize| _blank(sql.get(body..stop).unwrap_or_default().iter().copied());

    let Some(end) = end.filter(|end| !end.is_empty()) else {
        let newline = from_body.iter().position(|c| *c == '\n');
        let stop = newline.map_or(sql.len(), |at| body + at);
        return (format!("{start}{}", blank(stop)), stop);
    };
    let end_chars: Vec<char> = end.chars().collect();

    let mut depth = 1;
    let mut j = body;
    while j < sql.len() {
        if nested && sql[j..].starts_with(&start_chars) {
            depth += 1;
            j += start_chars.len();
        } else if sql[j..].starts_with(&end_chars) {
            j += end_chars.len();
            depth -= 1;
            if depth == 0 {
                return (format!("{start}{}{end}", blank(j - end_chars.len())), j);
            }
        } else {
            j += 1;
        }
    }

    (format!("{start}{}", blank(sql.len())), sql.len())
}

// py: sqlglot/anonymize.py::_redact
fn _redact(sql: &[char], comments: &[(&str, Option<&str>)], nested: bool) -> String {
    if sql.iter().all(|c| py_isspace(*c)) {
        return sql.iter().collect();
    }

    let mut result = String::new();
    let mut i = 0;

    while i < sql.len() {
        let comment = comments.iter().find(|(start, _)| {
            let mut rest = sql[i..].iter();
            start.chars().all(|c| rest.next() == Some(&c))
        });
        match comment {
            Some((start, end)) => {
                let (text, next) = _blank_comment(sql, i, start, *end, nested);
                i = next;
                result.push_str(&text);
            }
            None => {
                result.push(if py_isspace(sql[i]) { sql[i] } else { '.' });
                i += 1;
            }
        }
    }

    result
}
