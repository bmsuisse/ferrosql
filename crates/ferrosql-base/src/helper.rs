//! Port of `sqlglot/helper.py`: the helpers that do not touch expression nodes.
//!
//! Skipped on purpose: `AutoName`, `subclasses`, `ensure_list`, `ensure_collection`,
//! `is_type`, `is_iterable`, `flatten`, `dict_depth`, `first`, `object_to_dict`,
//! `SingleValuedMapping`, `while_changing`, `is_date_unit`, `DATE_UNITS`,
//! the mypyc shims and the logger and version constants.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::convert::Infallible;
use std::error::Error;
use std::fmt;

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum HelperError {
    /// Python `ValueError` raised by `suggest_closest_match_and_fail`. `suggestion` is empty when
    /// there is none.
    UnknownKind {
        kind: String,
        word: String,
        suggestion: String,
    },
    EmptySeparator,
    InvalidUnicodeEscape,
    CodePointOutOfRange(u32),
    InvalidUtf16,
    CycleError,
    IntegerTooLarge,
}

impl fmt::Display for HelperError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKind {
                kind,
                word,
                suggestion,
            } => {
                write!(f, "Unknown {kind} '{word}'.")?;
                if !suggestion.is_empty() {
                    write!(f, " Did you mean {suggestion}?")?;
                }
                Ok(())
            }
            Self::EmptySeparator => f.write_str("empty separator"),
            Self::InvalidUnicodeEscape => f.write_str("Invalid Unicode escape"),
            Self::CodePointOutOfRange(_) => f.write_str("chr() arg not in range(0x110000)"),
            Self::InvalidUtf16 => f.write_str("illegal UTF-16 surrogate"),
            Self::CycleError => f.write_str("Cycle error"),
            Self::IntegerTooLarge => f.write_str("integer does not fit in i128"),
        }
    }
}

impl Error for HelperError {}

// py: sqlglot/helper.py::suggest_closest_match_and_fail
pub fn suggest_closest_match_and_fail<S: AsRef<str>>(
    kind: &str,
    word: &str,
    possibilities: &[S],
) -> Result<Infallible, HelperError> {
    let suggestion = closest_match(word, possibilities)
        .unwrap_or_default()
        .to_string();
    Err(HelperError::UnknownKind {
        kind: kind.to_string(),
        word: word.to_string(),
        suggestion,
    })
}

// py: sqlglot/helper.py::seq_get
/// Negative indices count from the end, as in Python. Out of range gives `None`.
pub fn seq_get<T>(seq: &[T], index: isize) -> Option<&T> {
    let idx = if index < 0 {
        seq.len().checked_sub(index.unsigned_abs())?
    } else {
        index.unsigned_abs()
    };
    seq.get(idx)
}

// py: sqlglot/helper.py::csv
pub fn csv<S: AsRef<str>>(args: &[S], sep: &str) -> String {
    args.iter()
        .map(AsRef::as_ref)
        .filter(|arg| !arg.is_empty())
        .collect::<Vec<_>>()
        .join(sep)
}

// py: sqlglot/helper.py::camel_to_snake_case
pub fn camel_to_snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (i, c) in name.chars().enumerate() {
        if i > 0 && c.is_ascii_uppercase() {
            out.push('_');
        }
        out.push(c);
    }
    out.to_uppercase()
}

// py: sqlglot/helper.py::decode_unicode_escapes
/// Decodes `escape+XXXX`, `escape+XXXXXX` and doubled escapes. Lone surrogates are an error,
/// as with Python's UTF-16 round trip. With `strict`, a bare escape is an error.
pub fn decode_unicode_escapes(
    text: &str,
    escape: &str,
    strict: bool,
) -> Result<String, HelperError> {
    let chars: Vec<char> = text.chars().collect();
    let prefix: Vec<char> = escape.chars().collect();
    let mut units: Vec<u16> = Vec::with_capacity(text.len());
    let mut i = 0;
    // Mirrors re.sub: an empty match copies one character and moves on.
    while i <= chars.len() {
        if let Some((end, decoded)) = escape_at(&chars, i, &prefix, strict)? {
            match decoded {
                Decoded::Code(cp) => push_code(&mut units, cp)?,
                Decoded::Literal => units.extend(escape.encode_utf16()),
            }
            if end > i {
                i = end;
                continue;
            }
        }
        if i < chars.len() {
            push_char(&mut units, chars[i]);
        }
        i += 1;
    }
    String::from_utf16(&units).map_err(|_| HelperError::InvalidUtf16)
}

enum Decoded {
    Code(u32),
    Literal,
}

/// One match of `P(?:\+([0-9a-fA-F]{6})|([0-9a-fA-F]{4})|(P))` at `at`, where `P` is the
/// escape. In strict mode the trailing group is optional, so a bare `P` is an error.
fn escape_at(
    chars: &[char],
    at: usize,
    prefix: &[char],
    strict: bool,
) -> Result<Option<(usize, Decoded)>, HelperError> {
    if !matches_at(chars, at, prefix) {
        return Ok(None);
    }
    let j = at + prefix.len();
    if chars.get(j) == Some(&'+')
        && let Some(cp) = hex_value(chars, j + 1, 6)
    {
        return Ok(Some((j + 7, Decoded::Code(cp))));
    }
    if let Some(cp) = hex_value(chars, j, 4) {
        return Ok(Some((j + 4, Decoded::Code(cp))));
    }
    if matches_at(chars, j, prefix) {
        return Ok(Some((j + prefix.len(), Decoded::Literal)));
    }
    if strict {
        return Err(HelperError::InvalidUnicodeEscape);
    }
    Ok(None)
}

fn matches_at(chars: &[char], at: usize, pat: &[char]) -> bool {
    chars.get(at..at + pat.len()) == Some(pat)
}

fn hex_value(chars: &[char], at: usize, len: usize) -> Option<u32> {
    let digits = chars.get(at..at + len)?;
    digits
        .iter()
        .try_fold(0u32, |acc, c| Some(acc * 16 + c.to_digit(16)?))
}

fn push_code(units: &mut Vec<u16>, cp: u32) -> Result<(), HelperError> {
    if cp > 0x10FFFF {
        return Err(HelperError::CodePointOutOfRange(cp));
    }
    match char::from_u32(cp) {
        Some(c) => push_char(units, c),
        // A surrogate code point: kept as a raw unit so that a pair can still form.
        None => units.push(cp as u16),
    }
    Ok(())
}

fn push_char(units: &mut Vec<u16>, c: char) {
    let mut buf = [0u16; 2];
    units.extend_from_slice(c.encode_utf16(&mut buf));
}

// py: sqlglot/helper.py::while_changing
// Skipped: Python compares `hash()` values of expression nodes, which has no Rust equivalent.

// py: sqlglot/helper.py::tsort
/// Topological sort. Like the Python, it mutates `dag`, adding missing dependencies as empty
/// nodes and emptying it on success. Each level is emitted in sorted order.
pub fn tsort<T: Ord + Clone>(dag: &mut BTreeMap<T, BTreeSet<T>>) -> Result<Vec<T>, HelperError> {
    let deps: Vec<T> = dag.values().flat_map(|d| d.iter().cloned()).collect();
    for dep in deps {
        dag.entry(dep).or_default();
    }

    let mut result = Vec::new();
    while !dag.is_empty() {
        let current: BTreeSet<T> = dag
            .iter()
            .filter(|(_, deps)| deps.is_empty())
            .map(|(node, _)| node.clone())
            .collect();
        if current.is_empty() {
            return Err(HelperError::CycleError);
        }
        for node in &current {
            dag.remove(node);
        }
        for deps in dag.values_mut() {
            deps.retain(|dep| !current.contains(dep));
        }
        result.extend(current);
    }
    Ok(result)
}

// py: sqlglot/helper.py::find_new_name
pub fn find_new_name<S: AsRef<str>>(taken: &[S], base: &str) -> String {
    let is_taken = |name: &str| taken.iter().any(|t| t.as_ref() == name);
    if !is_taken(base) {
        return base.to_string();
    }
    let mut i = 2;
    loop {
        let new = format!("{base}_{i}");
        if !is_taken(&new) {
            return new;
        }
        i += 1;
    }
}

/// The zero of every non-ASCII run of decimal digits (Unicode 15.1.0).
const DIGIT_ZEROS: &[char] = &[
    '\u{660}',
    '\u{6f0}',
    '\u{7c0}',
    '\u{966}',
    '\u{9e6}',
    '\u{a66}',
    '\u{ae6}',
    '\u{b66}',
    '\u{be6}',
    '\u{c66}',
    '\u{ce6}',
    '\u{d66}',
    '\u{de6}',
    '\u{e50}',
    '\u{ed0}',
    '\u{f20}',
    '\u{1040}',
    '\u{1090}',
    '\u{17e0}',
    '\u{1810}',
    '\u{1946}',
    '\u{19d0}',
    '\u{1a80}',
    '\u{1a90}',
    '\u{1b50}',
    '\u{1bb0}',
    '\u{1c40}',
    '\u{1c50}',
    '\u{a620}',
    '\u{a8d0}',
    '\u{a900}',
    '\u{a9d0}',
    '\u{a9f0}',
    '\u{aa50}',
    '\u{abf0}',
    '\u{ff10}',
    '\u{104a0}',
    '\u{10d30}',
    '\u{11066}',
    '\u{110f0}',
    '\u{11136}',
    '\u{111d0}',
    '\u{112f0}',
    '\u{11450}',
    '\u{114d0}',
    '\u{11650}',
    '\u{116c0}',
    '\u{11730}',
    '\u{118e0}',
    '\u{11950}',
    '\u{11c50}',
    '\u{11d50}',
    '\u{11da0}',
    '\u{11f50}',
    '\u{16a60}',
    '\u{16ac0}',
    '\u{16b50}',
    '\u{1d7ce}',
    '\u{1d7d8}',
    '\u{1d7e2}',
    '\u{1d7ec}',
    '\u{1d7f6}',
    '\u{1e140}',
    '\u{1e2f0}',
    '\u{1e4f0}',
    '\u{1e950}',
    '\u{1fbf0}',
];

/// Python's `int`, `float` and `Decimal` read every Unicode decimal digit.
fn ascii_digits(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return Cow::Borrowed(text);
    }
    let ascii = |c: char| {
        let at = DIGIT_ZEROS.partition_point(|&zero| zero <= c);
        let zero = DIGIT_ZEROS.get(at.wrapping_sub(1));
        zero.and_then(|&zero| char::from_digit(u32::from(c) - u32::from(zero), 10))
            .unwrap_or(c)
    };
    Cow::Owned(text.chars().map(ascii).collect())
}

// py: sqlglot/helper.py::is_int
/// Python `int(text)` succeeds: optional sign, digits with single underscores between them,
/// at most 4300 digits.
pub fn is_int(text: &str) -> bool {
    let text = ascii_digits(text);
    let s = text.trim_matches(is_int_space);
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    is_digit_group(body) && body.chars().filter(char::is_ascii_digit).count() <= 4300
}

// py: sqlglot/helper.py::is_float
/// Python `float(text)` succeeds: the same underscore and whitespace rules as `int`, then a
/// decimal or `inf`/`nan` literal.
pub fn is_float(text: &str) -> bool {
    let text = ascii_digits(text);
    let s = text.trim_matches(is_int_space);
    let chars: Vec<char> = s.chars().collect();
    let underscores_ok = chars.iter().enumerate().all(|(i, &c)| {
        c != '_'
            || (i > 0
                && chars[i - 1].is_ascii_digit()
                && chars.get(i + 1).is_some_and(char::is_ascii_digit))
    });
    underscores_ok && s.replace('_', "").parse::<f64>().is_ok()
}

fn is_digit_group(body: &str) -> bool {
    let chars: Vec<char> = body.chars().collect();
    let (Some(first), Some(last)) = (chars.first(), chars.last()) else {
        return false;
    };
    first.is_ascii_digit()
        && last.is_ascii_digit()
        && chars.iter().enumerate().all(|(i, c)| {
            c.is_ascii_digit()
                || (*c == '_' && chars[i - 1].is_ascii_digit() && chars[i + 1].is_ascii_digit())
        })
}

/// Whitespace that Python's `int()` and `float()` strip: ASCII whitespace except the file
/// separators (`\x1c`-`\x1f`), plus the non-ASCII spaces.
fn is_int_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ' ')
        || matches!(
            c,
            '\u{85}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
        )
        || matches!(
            c,
            '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
        )
}

/// Python's full `str.isspace` set, as used by `Decimal`.
fn is_decimal_space(c: char) -> bool {
    is_int_space(c) || matches!(c, '\x1c'..='\x1f')
}

// py: sqlglot/helper.py::to_int
/// Returns the integer value of `value` if it is a finite integral decimal number with fewer
/// than `max_digits` digits before the point. Otherwise `None`. Parsing follows
/// `Decimal(str)`, so `"1e10"` is accepted and `"1e1000000000"` is rejected without building
/// the number. `Err` only when the value is a valid integer but exceeds `i128`.
pub fn to_int(value: &str, max_digits: usize) -> Result<Option<i128>, HelperError> {
    to_int_digits(value, max_digits)
        .map(|digits| digits.parse().map_err(|_| HelperError::IntegerTooLarge))
        .transpose()
}

/// [`to_int`] of any size: the sign and the digits of the integer.
pub fn to_int_digits(value: &str, max_digits: usize) -> Option<String> {
    let max_digits = i64::try_from(max_digits).unwrap_or(i64::MAX);
    decimal_digits(&ascii_digits(value), max_digits)
}

/// Exponent range of the combined literal (after the fraction digits are folded in) that
/// libmpdec accepts, measured against CPython 3.15. Only zero can reach a result here.
const DECIMAL_EXP_MIN: i128 = -1_999_999_999_999_999_997;
const DECIMAL_EXP_MAX: i128 = 999_999_999_999_999_999;

fn decimal_digits(text: &str, max_digits: i64) -> Option<String> {
    // Surrounding whitespace goes first, then libmpdec ignores underscores anywhere in the
    // number (unlike int() and float()). Whitespace left in the middle is then an error.
    let s = text.trim_matches(is_decimal_space);
    let unescaped: String = s.chars().filter(|&c| c != '_').collect();
    let s = unescaped.as_str();
    let (negative, body) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let (int_part, rest) = split_leading_digits(body);
    let (frac, rest) = match rest.strip_prefix('.') {
        Some(after) => split_leading_digits(after),
        None => ("", rest),
    };
    if int_part.is_empty() && frac.is_empty() {
        return None; // includes inf, nan and signalling NaN
    }
    let exp_lit = if rest.is_empty() {
        0
    } else {
        let exp_text = rest.strip_prefix(['e', 'E'])?;
        let (exp_neg, digits) = match exp_text.strip_prefix('-') {
            Some(d) => (true, d),
            None => (false, exp_text.strip_prefix('+').unwrap_or(exp_text)),
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        // Saturates: anything this large is out of range below anyway.
        let magnitude = digits.bytes().fold(0i128, |acc, b| {
            (acc * 10 + i128::from(b - b'0')).min(1_000_000_000_000_000_000_000_000_000)
        });
        if exp_neg { -magnitude } else { magnitude }
    };
    let exp = exp_lit - frac.len() as i128;
    if !(DECIMAL_EXP_MIN..=DECIMAL_EXP_MAX).contains(&exp) {
        return None;
    }

    let coefficient = format!("{int_part}{frac}");
    let coefficient = coefficient.trim_start_matches('0');
    // Python's Decimal.adjusted(): for zero it is the exponent alone.
    let adjusted = if coefficient.is_empty() {
        exp
    } else {
        exp + coefficient.len() as i128 - 1
    };
    if adjusted >= i128::from(max_digits) {
        return None;
    }
    if coefficient.is_empty() {
        return Some("0".to_owned());
    }
    let digits = if exp >= 0 {
        format!("{coefficient}{}", "0".repeat(exp as usize))
    } else {
        let k = exp.unsigned_abs() as usize;
        let trailing = coefficient.len() - coefficient.trim_end_matches('0').len();
        if trailing < k {
            return None; // not integral
        }
        coefficient[..coefficient.len() - k].to_string()
    };
    let sign = if negative { "-" } else { "" };
    Some(format!("{sign}{digits}"))
}

fn split_leading_digits(s: &str) -> (&str, &str) {
    let end = s.bytes().take_while(u8::is_ascii_digit).count();
    s.split_at(end)
}

// py: sqlglot/helper.py::name_sequence
/// Returns a closure yielding `prefix0`, `prefix1`, and so on.
pub fn name_sequence(prefix: &str) -> impl FnMut() -> String + Send + Sync + use<> {
    let prefix = prefix.to_owned();
    let mut next = 0usize;
    move || {
        let name = format!("{prefix}{next}");
        next += 1;
        name
    }
}

// py: sqlglot/helper.py::split_num_words
/// Splits `value` on `sep` and pads with `None` to at least `min_num_words` items. Padding
/// goes at the start when `fill_from_start` is set, otherwise at the end. An empty `sep` is
/// an error, as in Python.
///
/// ```
/// use ferrosql_core::helper::split_num_words;
///
/// assert_eq!(
///     split_num_words("db.table", ".", 3, true).unwrap(),
///     vec![None, Some("db"), Some("table")]
/// );
/// assert_eq!(
///     split_num_words("db.table", ".", 3, false).unwrap(),
///     vec![Some("db"), Some("table"), None]
/// );
/// assert_eq!(
///     split_num_words("db.table", ".", 1, true).unwrap(),
///     vec![Some("db"), Some("table")]
/// );
/// ```
pub fn split_num_words<'a>(
    value: &'a str,
    sep: &str,
    min_num_words: isize,
    fill_from_start: bool,
) -> Result<Vec<Option<&'a str>>, HelperError> {
    if sep.is_empty() {
        return Err(HelperError::EmptySeparator);
    }
    let words: Vec<Option<&str>> = value.split(sep).map(Some).collect();
    let pad = usize::try_from(min_num_words)
        .unwrap_or(0)
        .saturating_sub(words.len());
    let padding = std::iter::repeat_n(None, pad);
    Ok(if fill_from_start {
        padding.chain(words).collect()
    } else {
        words.into_iter().chain(padding).collect()
    })
}

/// Result of `to_bool`: a boolean when the text is a truthy or falsy word, else the text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoolOrStr<'a> {
    Bool(bool),
    Str(&'a str),
}

// py: sqlglot/helper.py::to_bool
pub fn to_bool(value: &str) -> BoolOrStr<'_> {
    match value.to_lowercase().as_str() {
        "true" | "1" => BoolOrStr::Bool(true),
        "false" | "0" => BoolOrStr::Bool(false),
        _ => BoolOrStr::Str(value),
    }
}

// py: sqlglot/helper.py::merge_ranges
/// Merges overlapping or touching `(low, high)` ranges, sorted by low end.
///
/// ```
/// use ferrosql_core::helper::merge_ranges;
///
/// assert_eq!(merge_ranges(&[(1, 3), (2, 6)]), vec![(1, 6)]);
/// ```
pub fn merge_ranges<T: PartialOrd + Clone>(ranges: &[(T, T)]) -> Vec<(T, T)> {
    let mut sorted = ranges.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    let at_most = |a: &T, b: &T| Ok::<_, Infallible>(a <= b);
    let more = |a: &T, b: &T| Ok(a > b);
    match merge_sorted_ranges(sorted, at_most, more) {
        Ok(merged) => merged,
        Err(never) => match never {},
    }
}

/// The merging step of [`merge_ranges`], for values whose comparisons can fail.
pub fn merge_sorted_ranges<T, E>(
    sorted: Vec<(T, T)>,
    mut at_most: impl FnMut(&T, &T) -> Result<bool, E>,
    mut more: impl FnMut(&T, &T) -> Result<bool, E>,
) -> Result<Vec<(T, T)>, E> {
    let mut merged: Vec<(T, T)> = Vec::with_capacity(sorted.len());
    for (start, end) in sorted {
        if let Some(last) = merged.last_mut()
            && at_most(&start, &last.1)?
        {
            // Python's max() keeps the first argument on ties, so only a strictly larger end
            // replaces the current one.
            if more(&end, &last.1)? {
                last.1 = end;
            }
            continue;
        }
        merged.push((start, end));
    }
    Ok(merged)
}

// ---------------------------------------------------------------------------------------------
// difflib.get_close_matches(word, possibilities, n=1, cutoff=0.6), specialised to n=1.
// Only the parts that affect the ratio are kept: find_longest_match with autojunk, the
// matching-block queue, quick_ratio and real_quick_ratio. No isjunk is ever given here, so
// the junk extension loops of difflib cannot run.

const CUTOFF: f64 = 0.6;

// py: sqlglot/helper.py::is_iso_date
/// Whether Python's `datetime.date.fromisoformat` accepts `text`.
pub fn is_iso_date(text: &str) -> bool {
    // CPython checks the length in UTF-8 bytes and ignores bytes past the date it reads.
    let bytes = text.as_bytes();
    matches!(bytes.len(), 7 | 8 | 10) && parse_date(bytes).is_some()
}

// py: sqlglot/helper.py::is_iso_datetime
/// Whether Python's `datetime.datetime.fromisoformat` accepts `text`.
pub fn is_iso_datetime(text: &str) -> bool {
    iso_datetime_microsecond(text).is_some()
}

/// The microsecond field of `datetime.datetime.fromisoformat(text)`, or `None` when Python
/// rejects `text`. This is the crate's only ISO datetime parser: `is_iso_datetime` and
/// `time::subsecond_precision` both use it. It follows CPython 3.13 `Modules/_datetimemodule.c`.
pub(crate) fn iso_datetime_microsecond(text: &str) -> Option<u32> {
    iso_datetime(text).map(|(_, time)| time.map_or(0, |time| time.micro))
}

/// The time of day of an ISO datetime, with its UTC offset in microseconds.
#[derive(Clone, Copy)]
pub struct IsoTime {
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub micro: u32,
    pub offset: Option<i64>,
}

/// `datetime.datetime.fromisoformat(text)` as days since 1970-01-01 and the time, if any.
pub fn iso_datetime(text: &str) -> Option<(i64, Option<IsoTime>)> {
    let mut chars: Vec<char> = text.chars().collect();
    if chars.len() < 7 {
        return None;
    }
    // CPython replaces a non-ASCII separator at position 7, 8 or 10 with `T`. The rest is read
    // as UTF-8 bytes.
    if let Some(&pos) = [7, 8, 10]
        .iter()
        .find(|&&pos| chars.get(pos).is_some_and(|c| !c.is_ascii()))
    {
        chars[pos] = 'T';
    }
    let text: String = chars.into_iter().collect();
    let bytes = text.as_bytes();
    let sep = datetime_separator(bytes)?;
    if sep >= bytes.len() {
        return Some((parse_date(bytes)?, None));
    }
    let days = parse_date(&bytes[..sep])?;
    Some((days, Some(parse_time(&bytes[sep + 1..])?)))
}

/// Index of the character that separates date from time. Any character qualifies, so the
/// answer depends only on the shape of the date. At or past the end means a date alone.
fn datetime_separator(d: &[u8]) -> Option<usize> {
    let n = d.len();
    if n < 7 {
        return None;
    }
    Some(if n == 7 {
        7
    } else if d[4] == b'-' {
        if d[5] != b'W' {
            10
        } else if n == 8 {
            8
        } else if d[8] == b'-' {
            if n == 9 {
                return None;
            }
            if n > 10 && d[10].is_ascii_digit() {
                8
            } else {
                10
            }
        } else {
            8
        }
    } else if d[4] == b'W' {
        // The digits after `W` are the week and possibly the day. Where they stop decides the
        // separator: at 7 or 8 when they run on, by parity.
        let end = (7..n).find(|&i| !d[i].is_ascii_digit()).unwrap_or(n);
        if end < 9 {
            end
        } else if end % 2 == 0 {
            7
        } else {
            8
        }
    } else {
        8
    })
}

/// Date forms CPython accepts: `YYYY-MM-DD`, `YYYYMMDD`, `YYYY-Www-D`, `YYYYWwwD`, `YYYY-Www`
/// and `YYYYWww`. Like CPython's `parse_isoformat_date`, this reads the components it needs and
/// ignores anything after them, so `2023W01113` is the date `2023W011`.
fn parse_date(d: &[u8]) -> Option<i64> {
    if !matches!(d.len(), 7 | 8 | 10) {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<u32> {
        let part = d.get(range)?;
        part.iter().try_fold(0u32, |acc, c| {
            Some(acc * 10 + c.is_ascii_digit().then(|| u32::from(c - b'0'))?)
        })
    };
    let uses_sep = d[4] == b'-';
    let mut p = if uses_sep { 5 } else { 4 };
    let year = num(0..4)?;
    if d[p] == b'W' {
        let week = num(p + 1..p + 3)?;
        p += 3;
        let day = if p < d.len() {
            if uses_sep {
                if d.get(p) != Some(&b'-') {
                    return None;
                }
                p += 1;
            }
            num(p..p + 1)?
        } else {
            1
        };
        iso_week_date(year, week, day)
    } else {
        let month = num(p..p + 2)?;
        p += 2;
        if uses_sep {
            if d.get(p) != Some(&b'-') {
                return None;
            }
            p += 1;
        }
        ymd(year, month, num(p..p + 2)?)
    }
}

fn ymd(year: u32, month: u32, day: u32) -> Option<i64> {
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + u32::from(is_leap(year)),
        _ => return None,
    };
    ((1..=9999).contains(&year) && (1..=days).contains(&day))
        .then(|| days_from_civil(year.into(), month.into(), day.into()))
}

/// ISO week date, checked the way CPython does: week 53 only in years that start on a Thursday,
/// or on a Wednesday in a leap year. The result must fall within years 1 to 9999.
fn iso_week_date(year: u32, week: u32, day: u32) -> Option<i64> {
    if !(1..=9999).contains(&year) {
        return None;
    }
    let year = i64::from(year);
    let jan1_weekday = weekday(days_from_civil(year, 1, 1));
    let leap = is_leap(year as u32);
    let weeks = if jan1_weekday == 3 || (leap && jan1_weekday == 2) {
        53
    } else {
        52
    };
    if !(1..=weeks).contains(&week) || !(1..=7).contains(&day) {
        return None;
    }
    let jan4 = days_from_civil(year, 1, 4);
    let monday_week1 = jan4 - weekday(jan4);
    let days = monday_week1 + i64::from(week - 1) * 7 + i64::from(day - 1);
    (days >= days_from_civil(1, 1, 1) && days <= days_from_civil(9999, 12, 31)).then_some(days)
}

pub fn is_leap(year: u32) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

/// Days since 1970-01-01 in the proleptic Gregorian calendar.
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Monday is 0 and Sunday is 6. 1970-01-01 was a Thursday.
pub fn weekday(days: i64) -> i64 {
    (days + 3).rem_euclid(7)
}

/// The time after the separator, as CPython's `parse_isoformat_time` reads it. Returns the
/// microsecond field. A `Z` followed by nothing or a NUL is the zone and comes before any sign.
fn parse_time(t: &[u8]) -> Option<IsoTime> {
    let utc = t
        .iter()
        .enumerate()
        .position(|(z, &b)| b == b'Z' && t.get(z + 1).is_none_or(|&n| n == 0));
    let (body_end, zone) = match (utc, t.iter().position(|&b| b == b'+' || b == b'-')) {
        (Some(z), _) => (z, Some(Zone::Utc)),
        (None, Some(i)) => (i, Some(Zone::Offset(t[i] == b'-', &t[i + 1..]))),
        (None, None) => (t.len(), None),
    };
    if t[..body_end]
        .iter()
        .any(|&b| matches!(b, b'Z' | b'+' | b'-'))
    {
        return None;
    }
    let mut vals = [0u32; 3];
    let mut frac = None;
    let mut sep = None;
    let mut p = 0;
    for (i, val) in vals.iter_mut().enumerate() {
        *val = two_digits(t, p)?;
        p += 2;
        let c = t.get(p).copied();
        p += 1;
        // 3.11 to 3.13 take a fraction after the hour or the minute as well.
        if matches!(c, Some(b'.' | b',')) {
            frac = Some(p);
            break;
        }
        if p >= body_end {
            // CPython takes one more character as the separator, even at the zone's start.
            if zone.is_none() && c.is_some_and(|c| c != 0) {
                return None;
            }
            break;
        }
        match c {
            Some(b':') if i == 0 => sep = Some(true),
            Some(b':') if i == 1 && sep == Some(true) => {}
            Some(b':') if i == 2 && sep == Some(true) => {
                frac = Some(p);
                break;
            }
            Some(d) if d.is_ascii_digit() && i < 2 && sep != Some(true) => {
                sep = Some(false);
                p -= 1;
            }
            // Basic seconds followed by a digit: the digit starts the fraction.
            Some(d) if d.is_ascii_digit() && sep == Some(false) => {
                frac = Some(p - 1);
                break;
            }
            _ => return None,
        }
    }
    let micro = frac.map_or(Some(0), |start| {
        fraction(&t[start..body_end], zone.is_some())
    })?;
    let [hour, minute, second] = vals;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let offset = match zone {
        Some(Zone::Offset(negative, tz)) => {
            let total = parse_offset(tz)?;
            let total = if negative { -total } else { total };
            if total.abs() >= 86_400_000_000 {
                return None;
            }
            Some(total)
        }
        Some(Zone::Utc) => Some(0),
        None => None,
    };
    Some(IsoTime {
        hour,
        minute,
        second,
        micro,
        offset,
    })
}

enum Zone<'a> {
    Utc,
    /// Sign (true when negative) and the bytes after the sign.
    Offset(bool, &'a [u8]),
}

/// Offset magnitude in microseconds: `HH[:MM[:SS[.f]]]`, or the basic form without colons.
/// Components are not range-checked, so `+05:99` is 6h39m, as in CPython.
fn parse_offset(tz: &[u8]) -> Option<i64> {
    let mut vals = [0u32; 3];
    let mut frac = None;
    let mut sep = None;
    let mut p = 0;
    for (i, val) in vals.iter_mut().enumerate() {
        *val = two_digits(tz, p)?;
        p += 2;
        if p == tz.len() {
            break;
        }
        let c = tz[p];
        p += 1;
        match c {
            0 if p == tz.len() => break,
            b':' if i == 0 => sep = Some(true),
            b':' if i == 1 && sep == Some(true) => {}
            b':' if i == 2 && sep == Some(true) => {
                frac = Some(p);
                break;
            }
            b'.' | b',' => {
                frac = Some(p);
                break;
            }
            d if d.is_ascii_digit() && i < 2 && sep != Some(true) => {
                sep = Some(false);
                p -= 1;
            }
            // Basic seconds followed by more digits: they start the fraction. A lone trailing
            // digit is an error, because nothing consumes it here.
            d if d.is_ascii_digit() && sep == Some(false) && p < tz.len() => {
                frac = Some(p - 1);
                break;
            }
            _ => return None,
        }
    }
    let micro = frac.map_or(Some(0), |start| fraction(&tz[start..], false))?;
    let [hours, minutes, seconds] = vals.map(i64::from);
    Some(((hours * 3600 + minutes * 60 + seconds) * 1_000_000) + i64::from(micro))
}

/// The first six digits are the value, padded to microseconds. Past those, a zone lets anything
/// through, as CPython does. Without a zone the rest must be digits, up to a NUL.
fn fraction(digits: &[u8], zone_follows: bool) -> Option<u32> {
    let head = digits.len().min(6);
    if head == 0 || !digits[..head].iter().all(u8::is_ascii_digit) {
        return None;
    }
    if !zone_follows {
        let rest = digits[head..].split(|&c| c == 0).next().unwrap_or_default();
        if !rest.iter().all(u8::is_ascii_digit) {
            return None;
        }
    }
    Some((0..6).fold(0, |acc, k| {
        acc * 10 + digits.get(k).map_or(0, |d| u32::from(d - b'0'))
    }))
}

fn two_digits(t: &[u8], p: usize) -> Option<u32> {
    match t.get(p..p + 2)? {
        [a @ b'0'..=b'9', b @ b'0'..=b'9'] => Some(u32::from(a - b'0') * 10 + u32::from(b - b'0')),
        _ => None,
    }
}

/// The possibility closest to `word`, if one is close.
pub fn closest_match<'a, S: AsRef<str>>(word: &str, possibilities: &'a [S]) -> Option<&'a str> {
    let b: Vec<char> = word.chars().collect();
    let b2j = chain_b(&b);
    let mut best: Option<(f64, &str)> = None;
    for x in possibilities {
        let x = x.as_ref();
        let a: Vec<char> = x.chars().collect();
        let total = a.len() + b.len();
        if ratio_of(a.len().min(b.len()), total) < CUTOFF {
            continue;
        }
        if ratio_of(quick_matches(&a, &b), total) < CUTOFF {
            continue;
        }
        let score = ratio_of(matching_chars(&a, &b, &b2j), total);
        if score < CUTOFF {
            continue;
        }
        let better = match best {
            None => true,
            Some((best_score, best_x)) => score > best_score || (score == best_score && x > best_x),
        };
        if better {
            best = Some((score, x));
        }
    }
    best.map(|(_, x)| x)
}

fn ratio_of(matches: usize, length: usize) -> f64 {
    if length == 0 {
        1.0
    } else {
        2.0 * matches as f64 / length as f64
    }
}

/// `SequenceMatcher.__chain_b` with autojunk: characters occurring more than 1% of the time in
/// sequences of 200 or more are dropped from the index.
fn chain_b(b: &[char]) -> HashMap<char, Vec<usize>> {
    let mut b2j: HashMap<char, Vec<usize>> = HashMap::new();
    for (i, &c) in b.iter().enumerate() {
        b2j.entry(c).or_default().push(i);
    }
    if b.len() >= 200 {
        let ntest = b.len() / 100 + 1;
        b2j.retain(|_, idxs| idxs.len() <= ntest);
    }
    b2j
}

/// `SequenceMatcher.quick_ratio` match count: the multiset intersection size of `a` and `b`.
fn quick_matches(a: &[char], b: &[char]) -> usize {
    let mut fullbcount: HashMap<char, isize> = HashMap::new();
    for &c in b {
        *fullbcount.entry(c).or_insert(0) += 1;
    }
    let mut avail: HashMap<char, isize> = HashMap::new();
    let mut matches = 0;
    for c in a {
        let numb = match avail.get(c) {
            Some(&n) => n,
            None => fullbcount.get(c).copied().unwrap_or(0),
        };
        avail.insert(*c, numb - 1);
        if numb > 0 {
            matches += 1;
        }
    }
    matches
}

/// Sum of the sizes of `SequenceMatcher.get_matching_blocks()`. Order of the blocks does not
/// change the sum, so the final sort and merge are not needed.
fn matching_chars(a: &[char], b: &[char], b2j: &HashMap<char, Vec<usize>>) -> usize {
    let mut total = 0;
    let mut queue = vec![(0, a.len(), 0, b.len())];
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (i, j, k) = find_longest_match(a, b, b2j, (alo, ahi, blo, bhi));
        if k > 0 {
            total += k;
            if alo < i && blo < j {
                queue.push((alo, i, blo, j));
            }
            if i + k < ahi && j + k < bhi {
                queue.push((i + k, ahi, j + k, bhi));
            }
        }
    }
    total
}

/// `SequenceMatcher.find_longest_match` with no junk. Ties keep the earliest match in `a`,
/// then the earliest in `b`.
fn find_longest_match(
    a: &[char],
    b: &[char],
    b2j: &HashMap<char, Vec<usize>>,
    (alo, ahi, blo, bhi): (usize, usize, usize, usize),
) -> (usize, usize, usize) {
    let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0);
    let mut j2len: HashMap<usize, usize> = HashMap::new();
    for (i, c) in a.iter().enumerate().take(ahi).skip(alo) {
        let mut newj2len: HashMap<usize, usize> = HashMap::new();
        for &j in b2j.get(c).map(Vec::as_slice).unwrap_or(&[]) {
            if j < blo {
                continue;
            }
            if j >= bhi {
                break;
            }
            let prev = if j > 0 {
                j2len.get(&(j - 1)).copied().unwrap_or(0)
            } else {
                0
            };
            let k = prev + 1;
            newj2len.insert(j, k);
            if k > bestsize {
                besti = i + 1 - k;
                bestj = j + 1 - k;
                bestsize = k;
            }
        }
        j2len = newj2len;
    }
    while besti > alo && bestj > blo && a[besti - 1] == b[bestj - 1] {
        besti -= 1;
        bestj -= 1;
        bestsize += 1;
    }
    while besti + bestsize < ahi
        && bestj + bestsize < bhi
        && a[besti + bestsize] == b[bestj + bestsize]
    {
        bestsize += 1;
    }
    (besti, bestj, bestsize)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dag<'a>(entries: &[(&'a str, &[&'a str])]) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
        entries
            .iter()
            .map(|(node, deps)| (*node, deps.iter().copied().collect()))
            .collect()
    }

    // py: tests/test_helper.py::TestHelper::test_tsort
    #[test]
    fn test_tsort() {
        assert_eq!(tsort(&mut dag(&[("a", &[])])).unwrap(), vec!["a"]);
        assert_eq!(tsort(&mut dag(&[("a", &["b"])])).unwrap(), vec!["b", "a"]);
        assert_eq!(
            tsort(&mut dag(&[("a", &["c"]), ("b", &[]), ("c", &[])])).unwrap(),
            vec!["b", "c", "a"]
        );
        assert_eq!(
            tsort(&mut dag(&[
                ("a", &["b", "c"]),
                ("b", &["c"]),
                ("c", &[]),
                ("d", &["a"]),
            ]))
            .unwrap(),
            vec!["c", "b", "a", "d"]
        );
        assert_eq!(
            tsort(&mut dag(&[("a", &["b", "c"]), ("b", &["a"]), ("c", &[])])),
            Err(HelperError::CycleError)
        );
    }

    // py: tests/test_helper.py::TestHelper::test_name_sequence
    #[test]
    fn test_name_sequence() {
        let mut s1 = name_sequence("a");
        let mut s2 = name_sequence("b");

        assert_eq!(s1(), "a0");
        assert_eq!(s1(), "a1");
        assert_eq!(s2(), "b0");
        assert_eq!(s1(), "a2");
        assert_eq!(s2(), "b1");
        assert_eq!(s2(), "b2");
    }

    // py: tests/test_helper.py::TestHelper::test_to_int
    // The Decimal and int inputs of the Python test are passed as their str() form.
    #[test]
    fn test_to_int() {
        for (value, expected) in [
            ("38", Some(38)),
            ("-1e3", Some(-1000)),
            ("2.0", Some(2)),
            ("5", Some(5)),
            ("2.5", None),
            ("p", None),
            ("NaN", None),
            ("Infinity", None),
            ("1e1000000000", None),
            ("1e-1000000000", None),
        ] {
            assert_eq!(to_int(value, 4300).unwrap(), expected, "{value}");
        }

        assert_eq!(to_int("999", 3).unwrap(), Some(999));
        assert_eq!(to_int("1000", 3).unwrap(), None);
    }

    // py: tests/test_helper.py::TestHelper::test_merge_ranges
    #[test]
    fn test_is_iso_date() {
        for text in [
            "2023-01-01",
            "20230101",
            "2023-W01-1",
            "2023W011",
            "2023-W01",
            "2023W01",
            "2020-W53-7",
            "2023W01113",
        ] {
            assert!(is_iso_date(text), "{text}");
        }
        for text in [
            "2023-001",
            "2023-01",
            "2023",
            "2021-W53",
            "2023-02-29",
            "2023-W01-8",
            "2023-01-01T00:00",
            "",
            "39000330\u{a0}1",
        ] {
            assert!(!is_iso_date(text), "{text}");
        }
    }

    #[test]
    fn test_is_iso_datetime() {
        for text in [
            "2023-01-01",
            "2023-01-01 12:13:14.123Z",
            "20230101 12:13:14.123",
            "2023-01-01T12:13:14+05:30:15.5",
            "2023-01-01T12:13:14:5",
            "2023-W01-1x12",
            "2023-01-01\u{1f600}12:13",
            "2023-01-01T12:13:14.1234567890",
        ] {
            assert!(is_iso_datetime(text), "{text}");
        }
        for text in [
            "2023-01-01T",
            "2023-01-01 12:13:14 ",
            "2023-01-01T12:13:14Z+05:30",
            "2023-01-01T24:00",
            "2023-01-01T12:13:14.+05",
            "121314",
            "2023-01-01T12:13:14+24",
        ] {
            assert!(!is_iso_datetime(text), "{text}");
        }
    }

    #[test]
    fn test_merge_ranges() {
        assert_eq!(merge_ranges::<i32>(&[]), vec![]);
        assert_eq!(merge_ranges(&[(0, 1)]), vec![(0, 1)]);
        assert_eq!(merge_ranges(&[(0, 1), (2, 3)]), vec![(0, 1), (2, 3)]);
        assert_eq!(merge_ranges(&[(0, 1), (1, 3)]), vec![(0, 3)]);
        assert_eq!(
            merge_ranges(&[(2, 3), (0, 1), (3, 4)]),
            vec![(0, 1), (2, 4)]
        );
    }
}
