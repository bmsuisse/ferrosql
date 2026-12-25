//! Literal redaction and query fingerprints. A ferrosql extra: sqlglot has neither.
//!
//! The rule is "refuse rather than leak": a statement that cannot be redacted in full is an error,
//! and no error message or log record holds any of the SQL.

use std::collections::HashSet;
use std::error::Error;
use std::fmt;

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::ErrorLevel;
use crate::generator::GeneratorOptions;
use crate::parser::ParserOptions;
use crate::tokens::{Token, TokenType};

/// Why nothing was written. Deliberately without the SQL or the parser's message, which quotes it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RedactError {
    /// The SQL does not tokenize or parse.
    Parse,
    /// The statement has a part the parser only keeps as raw text (`exp.Command`).
    Command,
    /// A value would have survived in the output, or the output could not be checked.
    Unredactable,
}

impl fmt::Display for RedactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Parse => "cannot redact: the SQL does not parse",
            Self::Command => "cannot redact: unsupported syntax kept as a raw Command",
            Self::Unredactable => "cannot redact: a value could remain in the output",
        })
    }
}

impl Error for RedactError {}

/// Redacted canonical SQL and its digest. Equal digests mean equal redacted SQL, not equivalent
/// queries, and different digests do not mean different results.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Fingerprint {
    pub sql: String,
    /// `v1:` and 32 hex digits. The prefix changes whenever the canonical form does.
    pub digest: String,
}

/// `sql` with every literal but `TRUE`, `FALSE` and `NULL` written as `?` and without comments.
/// Statements are joined with `; `.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::redact::redact;
///
/// let dialect = Dialect::get_or_raise("duckdb")?;
/// let sql = redact("SELECT a FROM t WHERE b IN (1, 2) AND c = 'x' -- y", &dialect)?;
/// assert_eq!(sql, "SELECT a FROM t WHERE b IN (?) AND c = ?");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn redact(sql: &str, dialect: &Dialect) -> Result<String, RedactError> {
    quietly(|| {
        let source = dialect.tokenize(sql).map_err(|_| RedactError::Parse)?;
        let (mut ast, statements) = dialect
            .parse(sql, ParserOptions::default())
            .map_err(|_| RedactError::Parse)?;
        let written: Vec<String> = statements
            .into_iter()
            .flatten()
            .map(|root| write(&mut ast, root, dialect))
            .collect::<Result<_, _>>()?;
        let written = written.join("; ");
        check_words(&source, &tokens(&written, dialect)?)?;
        Ok(written)
    })
}

/// [`redact`] of the tree at `node`, which stays as it is. A string the parser already turned into
/// a name (`AS 'x'`) is a name in the tree, so it stays: give [`redact`] the SQL where you have it.
pub fn redact_node(ast: &Ast, node: NodeId, dialect: &Dialect) -> Result<String, RedactError> {
    quietly(|| {
        let mut copy = Ast::new();
        let root = copy.copy_from(ast, node);
        write(&mut copy, root, dialect)
    })
}

/// The [`Fingerprint`] of `sql`.
pub fn fingerprint(sql: &str, dialect: &Dialect) -> Result<Fingerprint, RedactError> {
    redact(sql, dialect).map(|sql| digest(sql, dialect))
}

/// The [`Fingerprint`] of the tree at `node`, redacted as by [`redact_node`].
pub fn fingerprint_node(
    ast: &Ast,
    node: NodeId,
    dialect: &Dialect,
) -> Result<Fingerprint, RedactError> {
    redact_node(ast, node, dialect).map(|sql| digest(sql, dialect))
}

/// FNV-1a, 128 bits, of the dialect's name and the SQL.
// ponytail: not collision resistant against someone who crafts queries; SHA-256 (as `v2:`) if so.
fn digest(sql: String, dialect: &Dialect) -> Fingerprint {
    let bytes = dialect.data.name.bytes().chain([0]).chain(sql.bytes());
    let hash = bytes.fold(
        0x6c62_272e_07bb_0142_62b8_2175_6295_c58d_u128,
        |hash, byte| {
            (hash ^ u128::from(byte)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b)
        },
    );
    let digest = format!("v1:{hash:032x}");
    Fingerprint { sql, digest }
}

/// Runs `work` without its log records: the parser's and generator's warnings quote the SQL.
pub(crate) fn quietly<T>(work: impl FnOnce() -> T) -> T {
    /// Drops what was logged since, also when `work` panics, and puts the earlier records back.
    struct Restore(Vec<(crate::log::Source, String)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::log::take();
            for (source, message) in self.0.drain(..) {
                crate::log::log(source, message);
            }
        }
    }
    let _restore = Restore(crate::log::take());
    work()
}

/// Redacts the tree at `root` in place, writes it and checks that no literal is left.
fn write(ast: &mut Ast, root: NodeId, dialect: &Dialect) -> Result<String, RedactError> {
    // Written on its own a hint is a comment, which no check below reads.
    if ast.is(root, Kind::Hint) {
        return Ok(String::new());
    }
    redact_tree(ast, root)?;
    let options = GeneratorOptions {
        comments: false,
        // A part the dialect cannot write would drop out of the fingerprint unnoticed.
        unsupported_level: ErrorLevel::Raise,
        ..GeneratorOptions::default()
    };
    let sql = dialect
        .generate_in_place(ast, root, options)
        .map_err(|_| RedactError::Unredactable)?;
    // Some dialects write a unit or a redacted one as a string: `TRUNC(d, '?')`.
    let literal = |token: &Token| {
        is_literal(token.token_type)
            && !(token.token_type == TokenType::STRING
                && (token.text == "?" || is_unit(&token.text)))
    };
    if tokens(&sql, dialect)?.iter().any(literal) {
        return Err(RedactError::Unredactable);
    }
    Ok(sql)
}

fn tokens(sql: &str, dialect: &Dialect) -> Result<Vec<Token>, RedactError> {
    dialect.tokenize(sql).map_err(|_| RedactError::Unredactable)
}

fn redact_tree(ast: &mut Ast, root: NodeId) -> Result<(), RedactError> {
    // Children before their parents, so that `-1` and `IN (1, 2)` see their operands redacted.
    let nodes: Vec<NodeId> = ast.dfs(root).collect();
    for &id in nodes.iter().rev() {
        ast[id].comments.clear();
        if let Some(unit) = ast.child(id, "unit")
            && ast.is(unit, Kind::Var)
            && !is_redacted(ast, unit)
            && !is_unit(ast.name(unit))
        {
            return Err(RedactError::Unredactable);
        }
        match ast[id].kind {
            Kind::Command => return Err(RedactError::Command),
            Kind::Literal
            | Kind::HexString
            | Kind::BitString
            | Kind::ByteString
            | Kind::RawString
            | Kind::National
            | Kind::UnicodeString
            | Kind::Heredoc
            | Kind::JSONPath => placeholder(ast, id),
            // `?` and `$1`; named ones keep their name.
            Kind::Placeholder if ast.text(id, "this").bytes().all(|b| b.is_ascii_digit()) => {
                placeholder(ast, id);
            }
            Kind::Parameter
                if ast
                    .child(id, "this")
                    .is_some_and(|this| is_redacted(ast, this)) =>
            {
                placeholder(ast, id);
            }
            Kind::Neg
                if ast
                    .child(id, "this")
                    .is_some_and(|this| is_redacted(ast, this)) =>
            {
                placeholder(ast, id);
            }
            // `0x1F` reads as `0 AS x1F` where the dialect has no hex numbers.
            Kind::Alias if glued(ast, id) => return Err(RedactError::Unredactable),
            // Optimizer hints are comments to the engine, and may hold anything.
            Kind::Hint => ast.pop(id),
            Kind::In => collapse(ast, id),
            // `SET x = hunter2`: what is assigned is a value, though it reads as a column.
            Kind::SetItem => {
                if let Some(value) = ast
                    .child(id, "this")
                    .and_then(|this| ast.child(this, "expression"))
                    && !ast.is_any(value, &[Kind::Boolean, Kind::Null])
                {
                    placeholder(ast, value);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn placeholder(ast: &mut Ast, id: NodeId) {
    let node = &mut ast[id];
    node.kind = Kind::Var;
    node.args = Default::default();
    node.dtype = None;
    node.subclass = None;
    ast.set(id, "this", "?");
}

/// Whether the alias of a redacted value starts right after it: the two were one literal.
fn glued(ast: &Ast, alias: NodeId) -> bool {
    let at = |key: &str, position: &str| {
        let child = ast.child(alias, key)?;
        ast[child].meta.get(position).as_int()
    };
    ast.child(alias, "this")
        .is_some_and(|this| is_redacted(ast, this))
        && at("this", "end").is_some_and(|end| at("alias", "start") == Some(end + 1))
}

fn is_redacted(ast: &Ast, id: NodeId) -> bool {
    ast.is(id, Kind::Var) && ast.name(id) == "?"
}

/// `IN (?, ?, ?)` to `IN (?)`. A typed literal (`DATE '..'` is a cast) counts as one.
fn collapse(ast: &mut Ast, id: NodeId) {
    let literal = |value: &Value| {
        let Some(mut node) = value.as_node() else {
            return false;
        };
        while ast.is_any(node, &[Kind::Cast, Kind::TryCast, Kind::Paren]) {
            let Some(this) = ast.child(node, "this") else {
                return false;
            };
            node = this;
        }
        is_redacted(ast, node)
    };
    let items = ast.get(id, "expressions").items();
    if items.len() > 1 && items.iter().all(literal) {
        let one = ast.create(Kind::Var, [("this", "?".into())]);
        ast.set(id, "expressions", vec![Value::from(one)]);
    }
}

fn is_literal(token_type: TokenType) -> bool {
    matches!(
        token_type,
        TokenType::NUMBER
            | TokenType::STRING
            | TokenType::BIT_STRING
            | TokenType::BYTE_STRING
            | TokenType::HEX_STRING
            | TokenType::HEREDOC_STRING
            | TokenType::NATIONAL_STRING
            | TokenType::NATIONAL_RAW_STRING
            | TokenType::RAW_STRING
            | TokenType::UNICODE_STRING
    )
}

/// A time unit or weekday, as the parser may turn `'day'` into the keyword `DAY`.
fn is_unit(word: &str) -> bool {
    const UNITS: &str = " YEAR ISOYEAR QUARTER MONTH WEEK ISOWEEK DAY DAYOFWEEK DAYOFWEEKISO \
        DAYOFMONTH DAYOFYEAR WEEKDAY DOW ISODOW DOY HOUR MINUTE SECOND MILLISECOND MICROSECOND \
        NANOSECOND DECADE CENTURY MILLENNIUM EPOCH DATE TIME MONDAY TUESDAY WEDNESDAY THURSDAY \
        FRIDAY SATURDAY SUNDAY ";
    let known = |part: &str| {
        let part = part.strip_suffix('S').unwrap_or(part);
        !part.is_empty() && UNITS.contains(&format!(" {part} "))
    };
    // `WEEK(MONDAY)` and `YEAR_MONTH`
    word.to_ascii_uppercase()
        .split(['_', '(', ')'])
        .filter(|part| !part.is_empty())
        .all(known)
        && word.chars().any(char::is_alphabetic)
}

/// Refuses output with a word that the source only had inside a literal: the parser turns some
/// strings into names and keywords (`AS 'x'`, `FROM 'file.csv'`).
fn check_words(source: &[Token], written: &[Token]) -> Result<(), RedactError> {
    let words = |tokens: &[Token], literal: bool| -> HashSet<String> {
        tokens
            .iter()
            .filter(|token| is_literal(token.token_type) == literal)
            .flat_map(|token| token.text.split(|c: char| !c.is_alphanumeric() && c != '_'))
            .filter(|word| !word.is_empty())
            .map(str::to_uppercase)
            .collect()
    };
    let (values, names) = (words(source, true), words(source, false));
    let leaked = words(written, false)
        .iter()
        .any(|word| values.contains(word) && !names.contains(word) && !is_unit(word));
    if leaked {
        return Err(RedactError::Unredactable);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::log::{Source, log, take};

    #[test]
    fn a_panic_leaves_no_quoted_sql_in_the_log() {
        take();
        log(Source::ParserError, "earlier");
        let caught = std::panic::catch_unwind(|| {
            super::quietly(|| {
                log(Source::ParserWarning, "SELECT 'secret'");
                panic!("partway");
            })
        });
        assert!(caught.is_err());
        assert_eq!(take(), [(Source::ParserError, "earlier".to_owned())]);
    }
}
