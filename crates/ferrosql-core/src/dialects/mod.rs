//! Dialects: port of `sqlglot/dialects/dialect.py`. Every class attribute comes from the generated
//! [`data`] module; behaviour lives in the parser and generator class files.

#[rustfmt::skip]
mod data;
mod attributes;
pub mod helpers;

use crate::generator::{Generator, GeneratorOptions};
use crate::overrides::Overrides;
use std::borrow::Borrow;
use std::rc::Rc;
use std::sync::OnceLock;

pub use attributes::{Attribute, class_attribute};
pub use data::{DIALECTS, DialectFlags, GeneratorClass, GeneratorFlags, ParserClass, ParserFlags};

use crate::ast::{Ast, Kind, NodeId};
use crate::athena::athena_tokenize;
use crate::dialect_tokenizers::tokenizer_config;
use crate::errors::SqlglotError as Error;
use crate::parser::{Parser, ParserOptions};
use crate::tokenizer_core::cached;
use crate::tokens::{Token, TokenType, TokenizerConfig};

/// What a class's table holds for one key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Entry<C> {
    /// The key is present and its value is `None`.
    Null,
    /// `exp.X.from_arg_list`.
    FromArgList(Kind),
    /// `rename_func(name)`.
    Rename(&'static str),
    /// `binary_range_parser(exp.X, reverse_args)`.
    BinaryRange(Kind, bool),
    /// An expression class.
    Kind(Kind),
    /// Hand ported, in the Rust file of this class.
    Ported(C),
}

/// A class's own changes to a table, sorted by key; `None` removes the key.
pub type Diff<K, C> = &'static [(K, Option<Entry<C>>)];

/// The value of `key` in the table as the class sees it: the nearest class that changes it wins.
pub(crate) fn lookup<K, Q, C>(
    diffs: impl DoubleEndedIterator<Item = Diff<K, C>>,
    key: &Q,
) -> Option<Entry<C>>
where
    K: Borrow<Q> + 'static,
    Q: Ord + ?Sized,
    C: Copy + 'static,
{
    for diff in diffs.rev() {
        if let Ok(at) = diff.binary_search_by(|(k, _)| k.borrow().cmp(key)) {
            return diff[at].1;
        }
    }
    None
}

macro_rules! class_tables {
    ($class:ty) => {
        impl $class {
            /// `cls.TABLE.get(key)`.
            pub fn entry<K, Q>(
                self,
                table: impl Fn(&'static <Self as ClassFlags>::Flags) -> Diff<K, Self>,
                key: &Q,
            ) -> Option<Entry<Self>>
            where
                K: Borrow<Q> + 'static,
                Q: Ord + ?Sized,
            {
                lookup(self.lineage().iter().map(|class| table(class.flags())), key)
            }
        }
    };
}

pub trait ClassFlags {
    type Flags: 'static;
}

impl ClassFlags for ParserClass {
    type Flags = ParserFlags;
}

impl ClassFlags for GeneratorClass {
    type Flags = GeneratorFlags;
}

class_tables!(ParserClass);
class_tables!(GeneratorClass);

/// A set of token types, built at compile time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TokenSet([u64; 8]);

const _: () = assert!(TokenType::VARIANTS.len() <= 8 * 64);

impl TokenSet {
    pub const fn new(types: &[TokenType]) -> Self {
        let mut bits = [0; 8];
        let mut i = 0;
        while i < types.len() {
            let token = types[i] as usize;
            bits[token / 64] |= 1 << (token % 64);
            i += 1;
        }
        Self(bits)
    }

    /// `self - {token}`.
    pub fn without(mut self, token: TokenType) -> Self {
        self.0[token as usize / 64] &= !(1 << (token as usize % 64));
        self
    }

    pub fn contains(&self, token: TokenType) -> bool {
        self.0[token as usize / 64] & (1 << (token as usize % 64)) != 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NormalizationStrategy {
    Lowercase,
    Uppercase,
    CaseSensitive,
    CaseInsensitive,
    CaseInsensitiveExceptTables,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PropertiesLocation {
    PostCreate,
    PostName,
    PostSchema,
    PostWith,
    PostAlias,
    PostExpression,
    PostIndex,
    Unsupported,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IsPredicatePrecedence {
    High,
    Comparison,
    Equality,
    Low,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsingColumnOrder {
    UsingList,
    LeftTable,
    InPlace,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AliasPrecedence {
    Alias,
    Source,
    GroupedSource,
    MergedSource,
}

/// The fixed facts about one dialect class.
#[derive(Debug)]
pub struct DialectData {
    /// Its sqlglot name; `""` is the base dialect.
    pub name: &'static str,
    pub class_name: &'static str,
    pub parser: ParserClass,
    pub generator: GeneratorClass,
    pub flags: &'static DialectFlags,
}

/// A dialect instance.
// py: dialects/dialect.py::Dialect
#[derive(Clone, Debug)]
pub struct Dialect {
    pub data: &'static DialectData,
    /// What a Python subclass of the dialect, its parser or its generator overrides.
    pub user: Option<Rc<dyn Overrides>>,
    pub version: (i64, i64, i64),
    pub normalization_strategy: NormalizationStrategy,
}

impl std::ops::Deref for Dialect {
    type Target = DialectFlags;

    fn deref(&self) -> &DialectFlags {
        self.data.flags
    }
}

/// `int(text)` of one part of a version.
fn version_part(text: &str) -> Result<i64, Error> {
    text.trim()
        .parse()
        .map_err(|_| Error::Value(format!("invalid literal for int() with base 10: '{text}'")))
}

impl Dialect {
    // py: dialects/dialect.py::Dialect.to_json_path
    pub fn to_json_path(
        &self,
        ast: &mut Ast,
        path: Option<NodeId>,
    ) -> Result<Option<NodeId>, Error> {
        let Some(node) = path.filter(|&node| ast.is(node, Kind::Literal)) else {
            return Ok(path);
        };
        let name = self.data.name;
        if name == "duckdb"
            && let Some(path) = crate::parsers::duckdb::to_json_path(ast, self.version, node)?
        {
            return Ok(Some(path));
        }
        let mut text = ast.name(node).to_owned();
        if ast.is_number(node) {
            text = format!("[{text}]");
        }
        Ok(match crate::jsonpath::parse(&text, name) {
            Ok((parsed, root)) => Some(ast.copy_from(&parsed, root)),
            Err(error) => {
                let start = text.trim_start();
                if self.strict_json_path_syntax
                    && !start.starts_with("lax")
                    && !start.starts_with("strict")
                {
                    let message = format!("Invalid JSON path syntax. {error}");
                    crate::log::log(crate::log::Source::ParserWarning, message);
                }
                path
            }
        })
    }

    // py: dialects/dialect.py::Dialect.get_or_raise
    pub fn get_or_raise(dialect: &str) -> Result<Self, Error> {
        let mut parts = dialect.split(',');
        let name = parts.next().unwrap_or("").trim();
        let mut version = (i64::MAX, 0, 0);
        let mut strategy = None;
        for part in parts {
            let pair: Vec<_> = part.split('=').map(str::trim).collect();
            match pair[..] {
                ["version", value] => {
                    let mut numbers = value.split('.').chain(["0", "0"]);
                    let mut next = || version_part(numbers.next().unwrap_or("0"));
                    version = (next()?, next()?, next()?);
                }
                ["normalization_strategy", value] => strategy = Some(strategy_from(value)?),
                [_] | [_, _] => return Err(crate::not_ported("dialect settings")),
                _ => {
                    return Err(Error::Value(format!(
                        "Invalid dialect format: '{dialect}'. Please use the correct format: \
                         'dialect [, k1 = v2 [, ...]]'."
                    )));
                }
            }
        }
        let Some(data) = DIALECTS.iter().find(|data| data.name == name) else {
            let names: Vec<_> = DIALECTS.iter().map(|data| data.name).skip(1).collect();
            let Err(error) = crate::helper::suggest_closest_match_and_fail("dialect", name, &names);
            let message = error.to_string();
            return Err(Error::Value(message));
        };
        Ok(Self {
            data,
            user: None,
            version,
            normalization_strategy: strategy.unwrap_or(data.flags.normalization_strategy),
        })
    }

    pub fn tokenizer_config(&self) -> Result<&'static TokenizerConfig, Error> {
        static CONFIGS: [OnceLock<Option<TokenizerConfig>>; DIALECTS.len()] =
            [const { OnceLock::new() }; DIALECTS.len()];
        let at = DIALECTS
            .iter()
            .position(|data| data.name == self.data.name)
            .unwrap_or(0);
        CONFIGS[at]
            .get_or_init(|| tokenizer_config(self.data.name))
            .as_ref()
            .ok_or_else(|| crate::not_ported("tokenizer settings"))
    }

    // py: dialects/dialect.py::Dialect.tokenize
    pub fn tokenize(&self, sql: &str) -> Result<Vec<Token>, Error> {
        let config = self.tokenizer_config()?;
        let athena = self.data.name == "athena";
        let tokens = cached(
            self.data.name,
            || config,
            |core| match athena {
                true => athena_tokenize(core, sql),
                false => core.tokenize(sql),
            },
        );
        Ok(tokens?)
    }

    // py: dialects/dialect.py::Dialect.parse
    pub fn parse(
        &self,
        sql: &str,
        options: ParserOptions,
    ) -> Result<(Ast, Vec<Option<NodeId>>), Error> {
        if self.data.parser == ParserClass::Athena {
            return crate::parsers::athena::parse(None, self.tokenize(sql)?, sql, options);
        }
        Parser::new(self.clone(), options)?.parse(self.tokenize(sql)?, sql)
    }

    // py: dialects/dialect.py::Dialect.parse_into
    pub fn parse_into(
        &self,
        kind: Kind,
        sql: &str,
        options: ParserOptions,
    ) -> Result<(Ast, Vec<Option<NodeId>>), Error> {
        if self.data.parser == ParserClass::Athena {
            return crate::parsers::athena::parse(Some(kind), self.tokenize(sql)?, sql, options);
        }
        Parser::new(self.clone(), options)?.parse_into(kind, self.tokenize(sql)?, sql)
    }

    /// `sqlglot.parse_one`: several statements become a `Block`.
    // py: __init__.py::parse_one
    pub fn parse_one(&self, sql: &str, options: ParserOptions) -> Result<(Ast, NodeId), Error> {
        let (mut ast, statements) = self.parse(sql, options)?;
        let root = match statements[..] {
            [] | [None, ..] => {
                return Err(Error::parse(format!(
                    "No expression was parsed from '{sql}'"
                )));
            }
            [Some(only)] => only,
            _ => {
                let items = statements.into_iter().map(Into::into).collect::<Vec<_>>();
                ast.create(
                    Kind::Block,
                    [("expressions", crate::ast::Value::List(items))],
                )
            }
        };
        Ok((ast, root))
    }

    // py: dialects/dialect.py::Dialect.generate
    pub fn generate(
        &self,
        ast: &mut Ast,
        root: NodeId,
        options: GeneratorOptions,
    ) -> Result<String, Error> {
        let mut generator = Generator::new(self.clone(), options, std::mem::take(ast))?;
        let sql = generator.generate(root);
        *ast = generator.ast;
        sql
    }

    // py: dialects/dialect.py::Dialect.case_sensitive
    pub fn case_sensitive(&self, text: &str) -> bool {
        match self.normalization_strategy {
            NormalizationStrategy::CaseInsensitive
            | NormalizationStrategy::CaseInsensitiveExceptTables => false,
            NormalizationStrategy::Uppercase => text.chars().any(char::is_lowercase),
            _ => text.chars().any(char::is_uppercase),
        }
    }

    /// `can_quote` with `identify` as the generator holds it: `""` is `False`, `"true"` is `True`.
    // py: dialects/dialect.py::Dialect.can_quote
    pub fn can_quote(&self, ast: &Ast, identifier: NodeId, identify: Identify) -> bool {
        if ast.get(identifier, "quoted").truthy() {
            return true;
        }
        let parent = ast[identifier].parent;
        let parent_is = |kind| parent.is_some_and(|parent| ast.is(parent, kind));
        // py: dialects/oracle.py::Oracle.can_quote
        if self.data.name == "oracle" && parent_is(Kind::Pseudocolumn) {
            return false;
        }
        // py: dialects/snowflake.py::Snowflake.can_quote
        if self.data.name == "snowflake"
            && parent_is(Kind::Table)
            && ast.name(identifier).to_lowercase() == "dual"
        {
            return false;
        }
        if identify == Identify::Never {
            return false;
        }
        if ast[identifier]
            .parent
            .is_some_and(|parent| ast.is(parent, Kind::Func))
        {
            return false;
        }
        let text = ast.this(identifier).as_str().unwrap_or("");
        let is_safe = || !self.case_sensitive(text) && is_safe_identifier(text);
        match identify {
            Identify::Always => true,
            Identify::Safe => is_safe(),
            Identify::Unsafe => !is_safe(),
            Identify::Never => false,
        }
    }
}

/// The `identify` argument of the generator.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Identify {
    #[default]
    Never,
    Always,
    Safe,
    Unsafe,
}

fn strategy_from(value: &str) -> Result<NormalizationStrategy, Error> {
    use NormalizationStrategy::*;
    Ok(match value.to_uppercase().as_str() {
        "LOWERCASE" => Lowercase,
        "UPPERCASE" => Uppercase,
        "CASE_SENSITIVE" => CaseSensitive,
        "CASE_INSENSITIVE" => CaseInsensitive,
        "CASE_INSENSITIVE_EXCEPT_TABLES" => CaseInsensitiveExceptTables,
        _ => {
            return Err(Error::Value(format!(
                "'{}' is not a valid NormalizationStrategy",
                value.to_uppercase()
            )));
        }
    })
}

/// `SAFE_IDENTIFIER_RE.match`: `^[_a-zA-Z][\w]*$`, where `$` also allows a final newline.
pub(crate) fn is_safe_identifier(text: &str) -> bool {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_dialect_resolves() {
        for data in &DIALECTS {
            let dialect = Dialect::get_or_raise(data.name).unwrap();
            dialect.tokenizer_config().unwrap();
        }
        assert!(Dialect::get_or_raise("nope").is_err());
        let dialect = Dialect::get_or_raise("mysql, version=8.0").unwrap();
        assert_eq!(dialect.version, (8, 0, 0));
    }

    /// Lookups binary search, so the generator's order must be Rust's.
    #[test]
    fn tables_are_sorted() {
        fn sorted<K: Ord + Copy, C: Copy>(diff: Diff<K, C>) -> bool {
            diff.windows(2).all(|pair| pair[0].0 < pair[1].0)
        }
        for data in &DIALECTS {
            for class in data.parser.lineage() {
                let flags = class.flags();
                assert!(sorted(flags.functions) && sorted(flags.statement_parsers));
                assert!(sorted(flags.range_parsers) && sorted(flags.column_operators));
                assert!(sorted(flags.expression_parsers));
            }
            for class in data.generator.lineage() {
                assert!(sorted(class.flags().transforms));
                assert!(class.methods().windows(2).all(|pair| pair[0].0 < pair[1].0));
            }
        }
    }
}
