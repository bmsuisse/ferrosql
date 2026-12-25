//! Port of sqlglot/errors.py.
//!
//! Offsets are character (code point) indexes, as in Python `str`.

use std::error::Error;
use std::fmt;

// py: sqlglot/errors.py::ANSI_UNDERLINE
pub const ANSI_UNDERLINE: &str = "\x1b[4m";
// py: sqlglot/errors.py::ANSI_RESET
pub const ANSI_RESET: &str = "\x1b[0m";
// py: sqlglot/errors.py::ERROR_MESSAGE_CONTEXT_DEFAULT
pub const ERROR_MESSAGE_CONTEXT_DEFAULT: i64 = 100;

// py: sqlglot/errors.py::ErrorLevel
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ErrorLevel {
    /// Ignore all errors.
    Ignore,
    /// Log all errors.
    Warn,
    /// Collect all errors and raise a single exception.
    Raise,
    /// Immediately raise an exception on the first error found.
    Immediate,
}

impl ErrorLevel {
    /// The value Python's `AutoName` gives the member, e.g. `ErrorLevel.IGNORE.value == "IGNORE"`.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorLevel::Ignore => "IGNORE",
            ErrorLevel::Warn => "WARN",
            ErrorLevel::Raise => "RAISE",
            ErrorLevel::Immediate => "IMMEDIATE",
        }
    }
}

/// One dict of `ParseError.errors`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ErrorDetail {
    pub description: Option<String>,
    pub line: Option<i64>,
    pub col: Option<i64>,
    pub start_context: Option<String>,
    pub highlight: Option<String>,
    pub end_context: Option<String>,
    pub into_expression: Option<String>,
}

// py: sqlglot/errors.py::ParseError
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParseError {
    pub message: String,
    pub errors: Vec<ErrorDetail>,
}

impl ParseError {
    /// Python `ParseError(message, errors)`; `None` becomes an empty list.
    // py: sqlglot/errors.py::ParseError.__init__
    pub fn with_errors(message: &str, errors: Vec<ErrorDetail>) -> Self {
        Self {
            message: message.to_string(),
            errors,
        }
    }

    /// Python `ParseError.new`: a error with a single detail dict.
    // py: sqlglot/errors.py::ParseError.new
    pub fn new(message: &str, detail: ErrorDetail) -> Self {
        Self::with_errors(message, vec![detail])
    }

    /// Whether Python's `__cause__` is a `RecursionError`.
    pub fn is_recursion(&self) -> bool {
        let first = self
            .errors
            .first()
            .and_then(|error| error.description.as_deref());
        first == Some(RECURSION)
    }
}

/// The description of the parser's recursion limit error.
pub const RECURSION: &str = "Maximum recursion depth exceeded while parsing";

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for ParseError {}

// py: sqlglot/errors.py::TokenError
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenError {
    pub message: String,
    /// Offset of the context snippet in the SQL; the snippet is `sql[start:end]`.
    pub start: Option<i64>,
    pub end: Option<i64>,
}

impl TokenError {
    // py: sqlglot/errors.py::TokenError.__init__
    pub fn new(message: &str, start: Option<i64>, end: Option<i64>) -> Self {
        Self {
            message: message.to_string(),
            start,
            end,
        }
    }
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for TokenError {}

/// The sqlglot exception classes. `Parse` and `Token` carry structured data;
/// the others carry only their message.
// py: sqlglot/errors.py::SqlglotError
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SqlglotError {
    /// The base class itself.
    // py: sqlglot/errors.py::SqlglotError
    Other(String),
    // py: sqlglot/errors.py::UnsupportedError
    Unsupported(String),
    // py: sqlglot/errors.py::ParseError
    Parse(ParseError),
    // py: sqlglot/errors.py::TokenError
    Token(TokenError),
    // py: sqlglot/errors.py::OptimizeError
    Optimize(String),
    // py: sqlglot/errors.py::SchemaError
    Schema(String),
    // py: sqlglot/errors.py::ExecuteError
    Execute(String),
    /// Python's `ValueError`, which the parser and generator raise.
    Value(String),
    /// Python's `AttributeError`.
    Attribute(String),
    /// The Python code at this place has no port yet.
    NotPorted(String),
}

impl fmt::Display for SqlglotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SqlglotError::Other(message)
            | SqlglotError::Unsupported(message)
            | SqlglotError::Optimize(message)
            | SqlglotError::Schema(message)
            | SqlglotError::Execute(message)
            | SqlglotError::Value(message)
            | SqlglotError::Attribute(message) => f.write_str(message),
            SqlglotError::NotPorted(place) => write!(f, "not ported: {place}"),
            SqlglotError::Parse(error) => fmt::Display::fmt(error, f),
            SqlglotError::Token(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl Error for SqlglotError {}

impl SqlglotError {
    /// `ParseError(message)`, without any detail.
    pub fn parse(message: String) -> Self {
        Self::Parse(ParseError::with_errors(&message, Vec::new()))
    }
}

impl From<ParseError> for SqlglotError {
    fn from(error: ParseError) -> Self {
        SqlglotError::Parse(error)
    }
}

impl From<TokenError> for SqlglotError {
    fn from(error: TokenError) -> Self {
        SqlglotError::Token(error)
    }
}

/// Python `ValueError` raised by `highlight_sql` for an empty `positions`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum HighlightError {
    EmptyPositions,
}

impl fmt::Display for HighlightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("positions must contain at least one (start, end) tuple")
    }
}

impl Error for HighlightError {}

/// The four-tuple returned by `highlight_sql`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Highlight {
    pub formatted_sql: String,
    pub start_context: String,
    pub highlight: String,
    pub end_context: String,
}

/// Python slice bound normalisation for `seq[i:]` / `seq[:i]` with step 1.
fn bound(index: i64, len: i64) -> i64 {
    if index < 0 {
        index.saturating_add(len).max(0)
    } else {
        index.min(len)
    }
}

/// Python `chars[start:stop]` as a string.
fn slice(chars: &[char], start: i64, stop: i64) -> String {
    let len = chars.len() as i64;
    let (start, stop) = (bound(start, len), bound(stop, len));
    if start >= stop {
        String::new()
    } else {
        chars[start as usize..stop as usize].iter().collect()
    }
}

// py: sqlglot/errors.py::highlight_sql
pub fn highlight_sql(
    sql: &str,
    positions: &[(i64, i64)],
    context_length: i64,
) -> Result<Highlight, HighlightError> {
    if positions.is_empty() {
        return Err(HighlightError::EmptyPositions);
    }
    let chars: Vec<char> = sql.chars().collect();
    let mut start_context = String::new();
    let mut end_context = String::new();
    let mut first_highlight_start = 0;
    let mut formatted_sql = String::new();
    let mut previous_part_end = 0;
    let mut sorted_positions = positions.to_vec();
    sorted_positions.sort_by_key(|pos| pos.0);

    if sorted_positions[0].0 > 0 {
        first_highlight_start = sorted_positions[0].0;
        start_context = slice(
            &chars,
            first_highlight_start.saturating_sub(context_length).max(0),
            first_highlight_start,
        );
        formatted_sql.push_str(&start_context);
        previous_part_end = first_highlight_start;
    }

    for &(start, end) in &sorted_positions {
        let highlight_start = start.max(previous_part_end);
        let highlight_end = end.saturating_add(1);
        if highlight_start >= highlight_end {
            continue; // Skip invalid or overlapping highlights
        }
        if highlight_start > previous_part_end {
            formatted_sql.push_str(&slice(&chars, previous_part_end, highlight_start));
        }
        formatted_sql.push_str(ANSI_UNDERLINE);
        formatted_sql.push_str(&slice(&chars, highlight_start, highlight_end));
        formatted_sql.push_str(ANSI_RESET);
        previous_part_end = highlight_end;
    }

    if previous_part_end < chars.len() as i64 {
        end_context = slice(
            &chars,
            previous_part_end,
            previous_part_end.saturating_add(context_length),
        );
        formatted_sql.push_str(&end_context);
    }

    let highlight = slice(&chars, first_highlight_start, previous_part_end);
    Ok(Highlight {
        formatted_sql,
        start_context,
        highlight,
        end_context,
    })
}

// py: sqlglot/errors.py::concat_messages
pub fn concat_messages<E: fmt::Display>(errors: &[E], maximum: i64) -> String {
    let len = errors.len() as i64;
    let mut msg: Vec<String> = errors[..bound(maximum, len) as usize]
        .iter()
        .map(|error| error.to_string())
        .collect();
    let remaining = len.saturating_sub(maximum);
    if remaining > 0 {
        msg.push(format!("... and {remaining} more"));
    }
    msg.join("\n\n")
}

// py: sqlglot/errors.py::merge_errors
pub fn merge_errors(errors: &[ParseError]) -> Vec<&ErrorDetail> {
    errors
        .iter()
        .flat_map(|error| error.errors.iter())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hl(sql: &str, positions: &[(i64, i64)], context_length: i64) -> Highlight {
        highlight_sql(sql, positions, context_length).unwrap()
    }

    // py: tests/test_errors.py::TestErrors::test_highlight_sql_single_character
    #[test]
    fn test_highlight_sql_single_character() {
        let sql = "SELECT a FROM t";
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl(sql, &[(7, 7)], ERROR_MESSAGE_CONTEXT_DEFAULT);

        assert_eq!(start_context, "SELECT ");
        assert_eq!(highlight, "a");
        assert_eq!(end_context, " FROM t");
        assert_eq!(
            formatted_sql,
            format!("SELECT {ANSI_UNDERLINE}a{ANSI_RESET} FROM t")
        );
    }

    // py: tests/test_errors.py::TestErrors::test_highlight_sql_multi_character
    #[test]
    fn test_highlight_sql_multi_character() {
        let sql = "SELECT foo FROM table";
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl(sql, &[(7, 9)], ERROR_MESSAGE_CONTEXT_DEFAULT);

        assert_eq!(start_context, "SELECT ");
        assert_eq!(highlight, "foo");
        assert_eq!(end_context, " FROM table");
        assert_eq!(
            formatted_sql,
            format!("SELECT {ANSI_UNDERLINE}foo{ANSI_RESET} FROM table")
        );
    }

    // py: tests/test_errors.py::TestErrors::test_highlight_sql_multiple_highlights
    #[test]
    fn test_highlight_sql_multiple_highlights() {
        let sql = "SELECT a, b, c FROM table";
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl(sql, &[(7, 7), (10, 10)], ERROR_MESSAGE_CONTEXT_DEFAULT);

        assert_eq!(start_context, "SELECT ");
        assert_eq!(highlight, "a, b");
        assert_eq!(end_context, ", c FROM table");
        assert_eq!(
            formatted_sql,
            format!(
                "SELECT {ANSI_UNDERLINE}a{ANSI_RESET}, {ANSI_UNDERLINE}b{ANSI_RESET}, c FROM table"
            )
        );
    }

    // py: tests/test_errors.py::TestErrors::test_highlight_sql_at_end
    #[test]
    fn test_highlight_sql_at_end() {
        let sql = "SELECT a FROM t";
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl(sql, &[(14, 14)], ERROR_MESSAGE_CONTEXT_DEFAULT);

        assert_eq!(start_context, "SELECT a FROM ");
        assert_eq!(highlight, "t");
        assert_eq!(end_context, "");
        assert_eq!(
            formatted_sql,
            format!("SELECT a FROM {ANSI_UNDERLINE}t{ANSI_RESET}")
        );
    }

    // py: tests/test_errors.py::TestErrors::test_highlight_sql_entire_string
    #[test]
    fn test_highlight_sql_entire_string() {
        let sql = "SELECT a";
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl(sql, &[(0, 7)], ERROR_MESSAGE_CONTEXT_DEFAULT);

        assert_eq!(start_context, "");
        assert_eq!(highlight, "SELECT a");
        assert_eq!(end_context, "");
        assert_eq!(
            formatted_sql,
            format!("{ANSI_UNDERLINE}SELECT a{ANSI_RESET}")
        );
    }

    // py: tests/test_errors.py::TestErrors::test_highlight_sql_adjacent_highlights
    #[test]
    fn test_highlight_sql_adjacent_highlights() {
        let sql = "SELECT ab FROM t";
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl(sql, &[(7, 7), (8, 8)], ERROR_MESSAGE_CONTEXT_DEFAULT);

        assert_eq!(start_context, "SELECT ");
        assert_eq!(highlight, "ab");
        assert_eq!(end_context, " FROM t");
        assert_eq!(
            formatted_sql,
            format!("SELECT {ANSI_UNDERLINE}a{ANSI_RESET}{ANSI_UNDERLINE}b{ANSI_RESET} FROM t")
        );
    }

    // py: tests/test_errors.py::TestErrors::test_highlight_sql_small_context_length
    #[test]
    fn test_highlight_sql_small_context_length() {
        let sql = "SELECT a, b, c FROM table WHERE x = 1";
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl(sql, &[(7, 7), (10, 10)], 5);

        assert_eq!(start_context, "LECT ");
        assert_eq!(highlight, "a, b");
        assert_eq!(end_context, ", c F");
        assert_eq!(
            formatted_sql,
            format!("LECT {ANSI_UNDERLINE}a{ANSI_RESET}, {ANSI_UNDERLINE}b{ANSI_RESET}, c F")
        );
    }

    // py: tests/test_errors.py::TestErrors::test_highlight_sql_empty_positions
    #[test]
    fn test_highlight_sql_empty_positions() {
        let sql = "SELECT a FROM t";
        assert_eq!(
            highlight_sql(sql, &[], ERROR_MESSAGE_CONTEXT_DEFAULT),
            Err(HighlightError::EmptyPositions)
        );
    }

    // py: tests/test_errors.py::TestErrors::test_highlight_sql_partial_overlap
    #[test]
    fn test_highlight_sql_partial_overlap() {
        let sql = "SELECT foo FROM table";
        // "foo" and "oo "
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl(sql, &[(7, 9), (8, 10)], ERROR_MESSAGE_CONTEXT_DEFAULT);

        assert_eq!(start_context, "SELECT ");
        assert_eq!(highlight, "foo ");
        assert_eq!(end_context, "FROM table");
        assert_eq!(
            formatted_sql,
            format!(
                "SELECT {ANSI_UNDERLINE}foo{ANSI_RESET}{ANSI_UNDERLINE} {ANSI_RESET}FROM table"
            )
        );
    }

    // py: tests/test_errors.py::TestErrors::test_highlight_sql_full_overlap
    #[test]
    fn test_highlight_sql_full_overlap() {
        let sql = "SELECT foobar FROM table";
        // "foobar" and "oba"
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl(sql, &[(7, 12), (9, 11)], ERROR_MESSAGE_CONTEXT_DEFAULT);

        assert_eq!(start_context, "SELECT ");
        assert_eq!(highlight, "foobar");
        assert_eq!(end_context, " FROM table");
        assert_eq!(
            formatted_sql,
            format!("SELECT {ANSI_UNDERLINE}foobar{ANSI_RESET} FROM table")
        );
    }

    // py: tests/test_errors.py::TestErrors::test_highlight_sql_identical_positions
    #[test]
    fn test_highlight_sql_identical_positions() {
        let sql = "SELECT a FROM t";
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl(sql, &[(7, 7), (7, 7)], ERROR_MESSAGE_CONTEXT_DEFAULT);

        assert_eq!(start_context, "SELECT ");
        assert_eq!(highlight, "a");
        assert_eq!(end_context, " FROM t");
        assert_eq!(
            formatted_sql,
            format!("SELECT {ANSI_UNDERLINE}a{ANSI_RESET} FROM t")
        );
    }

    // py: tests/test_errors.py::TestErrors::test_highlight_sql_reversed_positions
    #[test]
    fn test_highlight_sql_reversed_positions() {
        let sql = "SELECT a, b FROM table";
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl(sql, &[(10, 10), (7, 7)], ERROR_MESSAGE_CONTEXT_DEFAULT);

        assert_eq!(start_context, "SELECT ");
        assert_eq!(highlight, "a, b");
        assert_eq!(end_context, " FROM table");
        assert_eq!(
            formatted_sql,
            format!(
                "SELECT {ANSI_UNDERLINE}a{ANSI_RESET}, {ANSI_UNDERLINE}b{ANSI_RESET} FROM table"
            )
        );
    }

    // py: tests/test_errors.py::TestErrors::test_highlight_sql_zero_context_length
    #[test]
    fn test_highlight_sql_zero_context_length() {
        let sql = "SELECT a, b FROM table";
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl(sql, &[(7, 7)], 0);

        assert_eq!(start_context, "");
        assert_eq!(end_context, "");
        assert_eq!(highlight, "a");
        assert_eq!(formatted_sql, format!("{ANSI_UNDERLINE}a{ANSI_RESET}"));
    }

    #[test]
    fn test_highlight_sql_offsets_are_characters() {
        // "é" and "日本" are one character each in Python, so offsets count them once.
        let sql = "SELECT 'é日本' FROM t";
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl(sql, &[(8, 9)], ERROR_MESSAGE_CONTEXT_DEFAULT);
        assert_eq!(start_context, "SELECT '");
        assert_eq!(highlight, "é日");
        assert_eq!(end_context, "本' FROM t");
        assert_eq!(
            formatted_sql,
            format!("SELECT '{ANSI_UNDERLINE}é日{ANSI_RESET}本' FROM t")
        );
    }

    #[test]
    fn test_highlight_sql_out_of_range_and_negative_positions() {
        // Start below 0 is clamped to the previous part end; end before start is skipped.
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl("SELECT a", &[(-3, 1)], ERROR_MESSAGE_CONTEXT_DEFAULT);
        assert_eq!(start_context, "");
        assert_eq!(highlight, "SE");
        assert_eq!(end_context, "LECT a");
        assert_eq!(
            formatted_sql,
            format!("{ANSI_UNDERLINE}SE{ANSI_RESET}LECT a")
        );

        // A highlight past the end still emits its (empty) underline codes.
        let Highlight {
            formatted_sql,
            highlight,
            ..
        } = hl("ab", &[(5, 6)], ERROR_MESSAGE_CONTEXT_DEFAULT);
        assert_eq!(highlight, "");
        assert_eq!(formatted_sql, format!("ab{ANSI_UNDERLINE}{ANSI_RESET}"));
    }

    #[test]
    fn test_highlight_sql_negative_context_length() {
        // Python slices with a negative stop count from the end of the string.
        let Highlight {
            formatted_sql,
            start_context,
            highlight,
            end_context,
        } = hl("SELECT a FROM t", &[(7, 7)], -3);
        assert_eq!(start_context, "");
        assert_eq!(highlight, "a");
        assert_eq!(end_context, "");
        assert_eq!(formatted_sql, format!("{ANSI_UNDERLINE}a{ANSI_RESET}"));
    }

    #[test]
    fn test_concat_messages() {
        let errors = ["a", "b", "c"];
        assert_eq!(concat_messages(&errors, 5), "a\n\nb\n\nc");
        assert_eq!(concat_messages(&errors, 2), "a\n\nb\n\n... and 1 more");
        assert_eq!(concat_messages(&errors, 0), "... and 3 more");
        assert_eq!(concat_messages(&errors, -1), "a\n\nb\n\n... and 4 more");
        assert_eq!(concat_messages::<&str>(&[], 0), "");
        assert_eq!(concat_messages::<&str>(&[], -2), "... and 2 more");
    }

    #[test]
    fn test_error_levels() {
        assert_eq!(ErrorLevel::Ignore.as_str(), "IGNORE");
        assert_eq!(ErrorLevel::Warn.as_str(), "WARN");
        assert_eq!(ErrorLevel::Raise.as_str(), "RAISE");
        assert_eq!(ErrorLevel::Immediate.as_str(), "IMMEDIATE");
    }

    #[test]
    fn test_error_display_and_classes() {
        let parse = ParseError::new(
            "Invalid expression",
            ErrorDetail {
                description: Some("Expecting )".to_string()),
                line: Some(1),
                col: Some(9),
                start_context: Some("SELECT (".to_string()),
                highlight: Some("a".to_string()),
                end_context: Some(" FROM t".to_string()),
                into_expression: None,
            },
        );
        assert_eq!(parse.to_string(), "Invalid expression");
        assert_eq!(parse.errors.len(), 1);
        assert_eq!(parse.errors[0].line, Some(1));

        let token = TokenError::new("Missing quote", Some(7), None);
        assert_eq!(token.to_string(), "Missing quote");
        assert_eq!((token.start, token.end), (Some(7), None));

        let wrapped: Vec<SqlglotError> = vec![
            parse.clone().into(),
            token.into(),
            SqlglotError::Unsupported("nope".to_string()),
            SqlglotError::Optimize("opt".to_string()),
            SqlglotError::Schema("schema".to_string()),
            SqlglotError::Execute("exec".to_string()),
        ];
        let messages: Vec<String> = wrapped.iter().map(|e| e.to_string()).collect();
        assert_eq!(
            messages,
            [
                "Invalid expression",
                "Missing quote",
                "nope",
                "opt",
                "schema",
                "exec"
            ]
        );
        let _: &dyn Error = &wrapped[0];
    }

    #[test]
    fn test_parse_error_empty_and_with_errors() {
        let bare = ParseError::with_errors("msg", Vec::new());
        assert!(bare.errors.is_empty());
        assert_eq!(merge_errors(&[bare]).len(), 0);
    }

    #[test]
    fn test_merge_errors() {
        let first = ParseError::new(
            "one",
            ErrorDetail {
                line: Some(1),
                ..ErrorDetail::default()
            },
        );
        let second = ParseError::with_errors(
            "two",
            vec![
                ErrorDetail {
                    line: Some(2),
                    ..ErrorDetail::default()
                },
                ErrorDetail {
                    line: Some(3),
                    ..ErrorDetail::default()
                },
            ],
        );
        let lines: Vec<Option<i64>> = merge_errors(&[first, second])
            .iter()
            .map(|detail| detail.line)
            .collect();
        assert_eq!(lines, [Some(1), Some(2), Some(3)]);
    }
}
