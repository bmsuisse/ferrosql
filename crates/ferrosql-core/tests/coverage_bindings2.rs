//! Public API that no Python path reaches.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ferrosql_core::ast::{Ast, Kind, NodeId, Value};
use ferrosql_core::dialects::Identify;
use ferrosql_core::dialects::helpers::build_timestamp_from_parts;
use ferrosql_core::dialects::{
    Attribute, DIALECTS, Dialect, ParserClass, Setting, class_attribute,
};
use ferrosql_core::errors::{SqlglotError, TokenError};
use ferrosql_core::generator::{Generator, GeneratorOptions, Sql};
use ferrosql_core::helper::{HelperError, decode_unicode_escapes, suggest_closest_match_and_fail};
use ferrosql_core::overrides::Overrides;
use ferrosql_core::parser::{Parser, ParserOptions, Res};
use ferrosql_core::tokenizer_core::TokenizerCore;
use ferrosql_core::tokens::Token;
use ferrosql_core::transforms::{Transform, preprocess};

type Test = Result<(), SqlglotError>;

/// Implements only what the trait requires, so `tokenize` is the default.
#[derive(Debug)]
struct Nothing;

impl Overrides for Nothing {
    fn has_function(&self, _name: &str) -> bool {
        false
    }

    fn function(&self, parser: &mut Parser, _name: &str, _args: &[NodeId]) -> Res<NodeId> {
        Err(parser.recursion_error())
    }

    fn transform(&self, _generator: &mut Generator, _id: NodeId) -> Option<Sql> {
        None
    }

    fn method(&self, _generator: &mut Generator, _id: NodeId) -> Option<Sql> {
        None
    }
}

#[test]
fn overrides_without_a_tokenizer_leave_athena_alone() -> Test {
    let plain = Dialect::get_or_raise("athena")?;
    let mut hooked = plain.clone();
    hooked.user = Some(Arc::new(Nothing));
    for sql in ["SELECT 1", "SHOW TABLES", "SHOW"] {
        assert_eq!(hooked.tokenize(sql)?, plain.tokenize(sql)?);
    }
    Ok(())
}

fn failing(_: &mut Ast, _: NodeId) -> Result<NodeId, SqlglotError> {
    Err(SqlglotError::Value("boom".to_owned()))
}

#[test]
fn preprocess_reports_what_it_cannot_generate() -> Test {
    let mut ast = Ast::new();
    // a `TRANSFORMS` entry without a method, and a class with neither
    let constraint = ast.create(Kind::CaseSpecificColumnConstraint, []);
    let bare = ast.create(Kind::Expression, []);
    let dialect = Dialect::get_or_raise("")?;
    let mut generator = Generator::new(dialect, GeneratorOptions::default(), ast)?;
    let mut run = |id, transforms: &[_]| {
        let found = preprocess(&mut generator, id, transforms, None);
        found
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default()
    };
    assert_eq!(run(bare, &[failing as Transform]), "boom");
    let messages = [run(constraint, &[]), run(bare, &[])];
    for start in ["Unsupported expression type ", "Expr type "] {
        assert!(
            messages.iter().any(|message| message.starts_with(start)),
            "{start}"
        );
    }
    Ok(())
}

#[test]
fn errors_of_the_helpers_have_their_own_messages() {
    let decoded = |text, strict| decode_unicode_escapes(text, "\\", strict);
    assert_eq!(decoded("\\", true), Err(HelperError::InvalidUnicodeEscape));
    assert_eq!(decoded("\\d800", false), Err(HelperError::InvalidUtf16));
    let messages = [
        HelperError::InvalidUnicodeEscape,
        HelperError::CodePointOutOfRange(0x11_0000),
        HelperError::InvalidUtf16,
        HelperError::CycleError,
        HelperError::IntegerTooLarge,
    ]
    .map(|error| error.to_string());
    for (at, message) in messages.iter().enumerate() {
        assert!(!message.is_empty() && !messages[..at].contains(message));
    }
}

/// difflib drops characters that fill more than 1% of a long word from its index, and still
/// matches the identical word.
#[test]
fn the_closest_match_of_a_long_word_is_itself() {
    for word in ["a".repeat(250), "ab".repeat(120)] {
        let Err(error) = suggest_closest_match_and_fail("x", &word, &[word.as_str()]);
        assert!(
            error
                .to_string()
                .ends_with(&format!("Did you mean {word}?"))
        );
    }
    let Err(empty) = suggest_closest_match_and_fail("x", "", &[""]);
    assert!(!empty.to_string().contains("Did you mean"));
}

/// A character too common to be indexed still extends the block found beside it.
#[test]
fn the_closest_match_extends_over_popular_characters() {
    let word = format!("{}qrs", "x".repeat(250));
    let Err(error) = suggest_closest_match_and_fail("x", "xqrs", &[word.as_str()]);
    assert!(error.to_string().starts_with("Unknown x 'xqrs'."));
}

/// An empty escape matches everywhere without advancing, as `re.sub` does.
#[test]
fn an_empty_escape_leaves_the_text_alone() -> Result<(), HelperError> {
    assert_eq!(decode_unicode_escapes("ab", "", false)?, "ab");
    Ok(())
}

#[test]
fn identify_never_quotes_nothing() -> Test {
    let dialect = Dialect::get_or_raise("")?;
    let (ast, root) = dialect.parse_one("a b", ParserOptions::default())?;
    let found = ast.find(root, &[Kind::Identifier], true);
    assert!(found.is_some_and(|id| !dialect.can_quote(&ast, id, Identify::Never)));
    Ok(())
}

/// Fails the runs of Athena's tokenizers as told, one outcome per run.
#[derive(Debug)]
struct Fails(AtomicUsize, [bool; 2]);

impl Overrides for Fails {
    fn has_function(&self, _name: &str) -> bool {
        false
    }

    fn function(&self, parser: &mut Parser, _name: &str, _args: &[NodeId]) -> Res<NodeId> {
        Err(parser.recursion_error())
    }

    fn transform(&self, _generator: &mut Generator, _id: NodeId) -> Option<Sql> {
        None
    }

    fn method(&self, _generator: &mut Generator, _id: NodeId) -> Option<Sql> {
        None
    }

    fn tokenize(
        &self,
        _core: &TokenizerCore,
        _sql: &str,
    ) -> Option<Result<Vec<Token>, SqlglotError>> {
        let run = self.0.fetch_add(1, Ordering::Relaxed).min(1);
        Some(Err(match self.1[run] {
            true => SqlglotError::Token(TokenError::new("token", None, None)),
            false => SqlglotError::Value("other".to_owned()),
        }))
    }
}

#[test]
fn athena_passes_on_what_is_no_token_error() -> Test {
    for outcomes in [[false, false], [true, false]] {
        let mut dialect = Dialect::get_or_raise("athena")?;
        dialect.user = Some(Arc::new(Fails(AtomicUsize::new(0), outcomes)));
        let found = dialect.tokenize("SELECT 1");
        assert!(found.is_err_and(|error| error.to_string() == "other"));
    }
    Ok(())
}

#[test]
fn settings_print_as_python_does() {
    let printed = [Setting::None, Setting::Bool(true), Setting::Bool(false)].map(|s| s.to_string());
    assert_eq!(printed, ["None", "True", "False"]);
}

#[test]
fn parse_one_wraps_what_parse_returns() -> Test {
    let dialect = Dialect::get_or_raise("")?;
    let options = ParserOptions::default;
    assert!(dialect.parse_one("", options()).is_err());
    let sql = "SELECT 1; SELECT 2";
    let (ast, root) = dialect.parse_one(sql, options())?;
    let (_, statements) = dialect.parse(sql, options())?;
    assert_eq!(ast[root].kind, Kind::Block);
    assert_eq!(ast.expressions(root).len(), statements.len());
    Ok(())
}

#[test]
fn every_dialect_has_tokenizer_settings_and_alias_flags() -> Test {
    for data in &DIALECTS {
        let dialect = Dialect::get_or_raise(data.name)?;
        assert!(ferrosql_core::dialect_tokenizers::tokenizer_config(data.name).is_some());
        dialect.tokenizer_config()?;
        for (name, flag) in [
            (
                "SUPPORTS_FORWARD_ALIAS_REFS",
                data.flags.supports_forward_alias_refs,
            ),
            (
                "PREFER_PROJECTION_ALIASES_IN_DOT_PATHS",
                data.flags.prefer_projection_aliases_in_dot_paths,
            ),
        ] {
            assert_eq!(class_attribute(data, name), Some(Attribute::Bool(flag)));
        }
    }
    assert_eq!(ParserClass::Root.lineage(), [ParserClass::Root]);
    Ok(())
}

#[test]
fn timestamp_from_parts_builds_the_class_for_more_than_two_arguments() {
    let mut ast = Ast::new();
    let args: Vec<_> = ["2024", "1", "2"].iter().map(|n| ast.number(n)).collect();
    let built = build_timestamp_from_parts(&mut ast, &args);
    let values = args.iter().map(|&arg| Value::from(arg)).collect();
    let direct = ast.from_arg_list(Kind::TimestampFromParts, values);
    assert_eq!(ast[built].kind, ast[direct].kind);
    let two = build_timestamp_from_parts(&mut ast, &args[..2]);
    assert_eq!(ast[two].kind, Kind::Anonymous);
}
