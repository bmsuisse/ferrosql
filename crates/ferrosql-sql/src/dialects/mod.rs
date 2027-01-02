#[rustfmt::skip]
mod data;
mod attributes;
mod class_flags;
mod datafusion;
mod generator_flags;
pub mod helpers;

use crate::generator::{Generator, GeneratorOptions};
use crate::overrides::Overrides;
use crate::tokenizer_core::TokenizerCore;
use std::borrow::Borrow;
use std::sync::Arc;
use std::sync::OnceLock;

pub use attributes::{Attribute, class_attribute};
pub use data::{DIALECTS, DialectFlags, GeneratorClass, GeneratorFlags, ParserClass, ParserFlags};
use generator_flags::{ClassFlag, CustomGenerator};
pub use generator_flags::{FlagValue, Flags};

use crate::ast::{Ast, Kind, NodeId};
use crate::athena::athena_tokenize;
use crate::dialect_tokenizers::tokenizer_config;
use crate::errors::{ErrorLevel, ParseError, SqlglotError as Error, merge_errors};
use crate::helper::{BoolOrStr, to_bool};
use crate::optimizer::schema::MappingSchema;
use crate::parser::{Parser, ParserOptions, class_repr};
use crate::parsers::tsql::keyword;
use crate::tokenizer_core::cached;
use crate::tokens::{Token, TokenType, TokenizerConfig};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Entry<C> {
    Null,
    FromArgList(Kind),
    Rename(&'static str),
    BinaryRange(Kind, bool),
    Kind(Kind),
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

    pub fn insert(&mut self, token: TokenType) {
        self.0[token as usize / 64] |= 1 << (token as usize % 64);
    }

    pub fn without(mut self, token: TokenType) -> Self {
        self.0[token as usize / 64] &= !(1 << (token as usize % 64));
        self
    }

    pub fn contains(&self, token: TokenType) -> bool {
        self.0[token as usize / 64] & (1 << (token as usize % 64)) != 0
    }

    pub fn union_with(&mut self, other: &Self) {
        for (dst, &src) in self.0.iter_mut().zip(&other.0) {
            *dst |= src;
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NormalizationStrategy {
    Lowercase,
    Uppercase,
    CaseSensitive,
    CaseInsensitive,
    CaseInsensitiveUppercase,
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

#[derive(Debug)]
pub struct DialectData {
    pub name: &'static str,
    pub class_name: &'static str,
    pub parser: ParserClass,
    pub generator: GeneratorClass,
    pub flags: &'static DialectFlags,
}

// py: dialects/dialect.py::Dialect
#[derive(Clone, Debug)]
pub struct Dialect {
    pub data: &'static DialectData,
    pub user: Option<Arc<dyn Overrides>>,
    custom_tokenizer: Option<Arc<TokenizerConfig>>,
    /// The class's flags, once [`Dialect::set_class_flag`] has changed one.
    custom_flags: Option<Arc<DialectFlags>>,
    /// The generator class's flags, once [`Dialect::set_generator_flags`] has changed one.
    custom_generator: Option<Arc<CustomGenerator>>,
    pub version: (i64, i64, i64),
    pub normalization_strategy: NormalizationStrategy,
    /// Settings other than the two above, in the order given.
    pub settings: Vec<(String, Setting)>,
    pub date_parts: Option<Arc<[(String, String)]>>,
    /// The class's flags of these names, which a caller may override per instance.
    pub supports_forward_alias_refs: bool,
    pub prefer_projection_aliases_in_dot_paths: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Setting {
    None,
    Bool(bool),
    Str(String),
}

impl std::fmt::Display for Setting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Setting::None => "None",
            Setting::Bool(true) => "True",
            Setting::Bool(false) => "False",
            Setting::Str(value) => value,
        })
    }
}

/// The name and the settings of `"name, key = value, flag"`.
// py: dialects/dialect.py::Dialect.get_or_raise
pub fn split_spec(spec: &str) -> (&str, Vec<(String, Setting)>) {
    let mut parts = spec.split(',');
    let name = parts.next().unwrap_or("").trim();
    let settings = parts
        .map(|part| {
            let pair: Vec<_> = part.split('=').collect();
            let value = match pair[..] {
                [_] => Setting::Bool(true),
                [_, value] => match to_bool(value.trim()) {
                    BoolOrStr::Bool(value) => Setting::Bool(value),
                    BoolOrStr::Str(value) => Setting::Str(value.to_owned()),
                },
                _ => Setting::None,
            };
            (pair.first().map_or("", |key| key.trim()).to_owned(), value)
        })
        .collect();
    (name, settings)
}

impl std::ops::Deref for Dialect {
    type Target = DialectFlags;

    fn deref(&self) -> &DialectFlags {
        self.custom_flags.as_deref().unwrap_or(self.data.flags)
    }
}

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
        let (name, settings) = if dialect.contains(',') {
            split_spec(dialect)
        } else {
            (dialect.trim(), Vec::new())
        };
        static BY_NAME: OnceLock<Box<[(&'static str, &'static DialectData)]>> = OnceLock::new();
        let by_name = BY_NAME.get_or_init(|| {
            let mut entries: Vec<(&'static str, &'static DialectData)> =
                Vec::with_capacity(DIALECTS.len());
            for data in DIALECTS.iter() {
                let idx = entries
                    .binary_search_by_key(&data.name, |&(k, _)| k)
                    .unwrap_or_else(|i| i);
                entries.insert(idx, (data.name, data));
            }
            entries.into_boxed_slice()
        });
        let Some(data) = by_name
            .binary_search_by_key(&name, |&(k, _)| k)
            .ok()
            .map(|i| by_name[i].1)
        else {
            let names: Vec<_> = DIALECTS.iter().map(|data| data.name).skip(1).collect();
            let Err(error) = crate::helper::suggest_closest_match_and_fail("dialect", name, &names);
            let message = error.to_string();
            return Err(Error::Value(message));
        };
        let found = Self {
            data,
            user: None,
            custom_tokenizer: None,
            custom_flags: None,
            custom_generator: None,
            version: (i64::MAX, 0, 0),
            normalization_strategy: data.flags.normalization_strategy,
            settings: Vec::new(),
            date_parts: None,
            supports_forward_alias_refs: data.flags.supports_forward_alias_refs,
            prefer_projection_aliases_in_dot_paths: data
                .flags
                .prefer_projection_aliases_in_dot_paths,
        };
        if settings.is_empty() {
            return Ok(found);
        }
        found.with_settings(settings, data.flags.supported_settings)
    }

    // py: dialects/dialect.py::Dialect.__init__
    /// The dialect with these settings; a later entry of a name wins.
    pub fn with_settings<S: AsRef<str>>(
        mut self,
        settings: Vec<(String, Setting)>,
        supported: &[S],
    ) -> Result<Self, Error> {
        if settings.is_empty() {
            return Ok(self);
        }
        let mut kept: Vec<(String, Setting)> = Vec::new();
        for (key, value) in settings {
            match kept.iter_mut().find(|(name, _)| *name == key) {
                Some(found) => found.1 = value,
                None => kept.push((key, value)),
            }
        }
        let mut take = |name: &str| {
            let at = kept.iter().position(|(key, _)| key == name)?;
            Some(kept.remove(at).1)
        };
        if let Some(version) = take("version") {
            let text = version.to_string();
            let mut numbers = text.split('.').chain(["0", "0"]);
            let mut next = || version_part(numbers.next().unwrap_or("0"));
            self.version = (next()?, next()?, next()?);
        }
        match take("normalization_strategy") {
            None | Some(Setting::None) => {}
            Some(Setting::Str(value)) => self.normalization_strategy = strategy_from(&value)?,
            Some(Setting::Bool(_)) => {
                return Err(Error::Attribute(
                    "'bool' object has no attribute 'upper'".to_owned(),
                ));
            }
        }
        let names: Vec<&str> = supported.iter().map(AsRef::as_ref).collect();
        if let Some((key, _)) = kept.iter().find(|(key, _)| !names.contains(&key.as_str())) {
            let Err(error) = crate::helper::suggest_closest_match_and_fail("setting", key, &names);
            return Err(Error::Value(error.to_string()));
        }
        self.settings = kept;
        Ok(self)
    }

    pub fn date_part(&self, name: &str) -> Option<&str> {
        match &self.date_parts {
            Some(mapping) => mapping
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, part)| part.as_str()),
            None => self
                .date_part_mapping
                .iter()
                .find(|(key, _)| *key == name)
                .map(|&(_, part)| part),
        }
    }

    pub fn setting_is_true(&self, name: &str, default: bool) -> bool {
        match self.settings.iter().find(|(key, _)| key == name) {
            None => default,
            Some((_, Setting::None)) => false,
            Some((_, Setting::Bool(value))) => *value,
            Some((_, Setting::Str(value))) => !value.is_empty(),
        }
    }

    // py: dialects/dialect.py::_Dialect.__new__
    pub fn with_tokenizer(mut self, config: TokenizerConfig) -> Result<Self, Error> {
        let base = self.tokenizer_config()?;
        let backslash = |escapes: &[String]| escapes.iter().any(|e| e == "\\");
        let joins = |config: &TokenizerConfig| config.keywords.contains_key("(+)");
        let derived = [
            ("QUOTES", base.quotes.first() == config.quotes.first()),
            (
                "IDENTIFIERS",
                base.identifiers.first() == config.identifiers.first(),
            ),
            (
                "BIT_STRINGS",
                base.bit_strings.first() == config.bit_strings.first(),
            ),
            (
                "BYTE_STRINGS",
                base.byte_strings.first() == config.byte_strings.first(),
            ),
            (
                "HEX_STRINGS",
                base.hex_strings.first() == config.hex_strings.first(),
            ),
            (
                "UNICODE_STRINGS",
                base.unicode_strings.first() == config.unicode_strings.first(),
            ),
            (
                "STRING_ESCAPES",
                backslash(&base.string_escapes) == backslash(&config.string_escapes),
            ),
            (
                "BYTE_STRING_ESCAPES",
                backslash(&base.byte_string_escapes) == backslash(&config.byte_string_escapes),
            ),
            (
                "IDENTIFIER_ESCAPES",
                base.identifier_escapes == config.identifier_escapes,
            ),
            ("KEYWORDS['(+)']", joins(base) == joins(&config)),
        ];
        if let Some((name, _)) = derived.iter().find(|(_, same)| !same) {
            return Err(crate::not_ported(&format!(
                "a Tokenizer.{name} override that changes what the generator writes"
            )));
        }
        self.custom_tokenizer = Some(Arc::new(config));
        Ok(self)
    }

    pub fn tokenizer_config(&self) -> Result<&TokenizerConfig, Error> {
        if let Some(config) = &self.custom_tokenizer {
            return Ok(config);
        }
        self.class_tokenizer_config()
    }

    fn class_tokenizer_config(&self) -> Result<&'static TokenizerConfig, Error> {
        static CONFIGS: [OnceLock<Option<TokenizerConfig>>; DIALECTS.len()] =
            [const { OnceLock::new() }; DIALECTS.len()];
        let at = DIALECTS
            .iter()
            .position(|data| std::ptr::eq(data, self.data))
            .unwrap_or(0);
        CONFIGS[at]
            .get_or_init(|| tokenizer_config(self.data.name))
            .as_ref()
            .ok_or_else(|| crate::not_ported("tokenizer settings"))
    }

    // py: tokens.py::Tokenizer._init_core
    pub fn tokenizer_of(&self, dialect: &Dialect) -> Result<TokenizerCore, Error> {
        let flags = dialect.tokenizer_config()?;
        let mut config = self.tokenizer_config()?.clone();
        config.numbers_can_be_underscore_separated = flags.numbers_can_be_underscore_separated;
        config.identifiers_can_start_with_digit = flags.identifiers_can_start_with_digit;
        config.unescaped_sequences = flags.unescaped_sequences.clone();
        config.byte_strings_are_bytes = flags.byte_strings_are_bytes;
        Ok(TokenizerCore::_init_core(&config))
    }

    // py: dialects/dialect.py::Dialect.tokenize
    pub fn tokenize(&self, sql: &str) -> Result<Vec<Token>, Error> {
        Ok(self.tokenize_with_flags(sql)?.0)
    }

    pub(crate) fn tokenize_with_flags(&self, sql: &str) -> Result<(Vec<Token>, u8), Error> {
        let athena = self.data.name == "athena";
        if let Some(config) = &self.custom_tokenizer {
            let mut core = TokenizerCore::_init_core(config);
            let res = match athena {
                true => athena_tokenize(&mut core, sql, self.user.as_deref()),
                false => core.tokenize_once(sql).map_err(Error::from),
            };
            return Ok((res?, core.token_flags()));
        }
        let config = self.class_tokenizer_config()?;
        let (res, flags) = cached(
            self.data.name,
            || config,
            |core| {
                let res = match athena {
                    true => athena_tokenize(core, sql, self.user.as_deref()),
                    false => core.tokenize_once(sql).map_err(Error::from),
                };
                (res, core.token_flags())
            },
        );
        Ok((res?, flags))
    }

    // py: dialects/dialect.py::Dialect.parse
    pub fn parse(
        &self,
        sql: &str,
        options: ParserOptions,
    ) -> Result<(Ast, Vec<Option<NodeId>>), Error> {
        self.parse_with(None, sql, options, None)
    }

    // py: dialects/dialect.py::Dialect.parse_into
    pub fn parse_into(
        &self,
        kind: Kind,
        sql: &str,
        options: ParserOptions,
    ) -> Result<(Ast, Vec<Option<NodeId>>), Error> {
        self.parse_with(Some(kind), sql, options, None)
    }

    /// `parse`, or `parse_into` a `kind`, with the `schema` that the DAX parser reads.
    pub(crate) fn parse_with(
        &self,
        kind: Option<Kind>,
        sql: &str,
        options: ParserOptions,
        schema: Option<&MappingSchema>,
    ) -> Result<(Ast, Vec<Option<NodeId>>), Error> {
        if self.data.parser == ParserClass::Athena {
            return crate::parsers::athena::parse(kind, self.tokenize(sql)?, sql, options);
        }
        let (tokens, token_flags) = self.script_tokens_with_flags(sql)?;
        let run = |mut parser: Parser, tokens| {
            if self.data.parser == ParserClass::DAX {
                parser.schema = schema.cloned();
            }
            match kind {
                Some(kind) => parser.parse_into_with_flags(kind, tokens, sql, token_flags),
                None => parser.parse_with_flags(tokens, sql, token_flags),
            }
        };
        self.read_script(sql, options, tokens, run)
    }

    /// [`Self::parse`] of `tokens`, which [`Self::script_tokens`] gave for `sql`.
    pub fn parse_tokens(
        &self,
        sql: &str,
        options: ParserOptions,
        tokens: Vec<Token>,
    ) -> Result<(Ast, Vec<Option<NodeId>>), Error> {
        self.read_script(sql, options, tokens, |parser, tokens| {
            parser.parse(tokens, sql)
        })
    }

    /// `IGNORE` and `WARN` never raise for T-SQL: a script which cannot be read and may change
    /// data or holds a condition is kept as written, as reading it leniently drops parts of it.
    fn read_script(
        &self,
        sql: &str,
        options: ParserOptions,
        tokens: Vec<Token>,
        run: impl Fn(Parser, Vec<Token>) -> Result<(Ast, Vec<Option<NodeId>>), Error>,
    ) -> Result<(Ast, Vec<Option<NodeId>>), Error> {
        if !self.is_tsql() || !matches!(options.error_level, ErrorLevel::Ignore | ErrorLevel::Warn)
        {
            return run(Parser::new(self.clone(), options)?, tokens);
        }
        let strict = ParserOptions {
            error_level: ErrorLevel::Raise,
            ..options
        };
        // What a failed attempt logs is dropped
        let mut logs = Vec::new();
        let read = crate::log::quietly(|| {
            let read = run(Parser::new(self.clone(), strict)?, tokens.clone());
            logs = crate::log::take();
            read
        });
        let error = match read {
            Ok(read) => {
                for (source, message) in logs {
                    crate::log::log(source, message);
                }
                return Ok(read);
            }
            Err(error) => error,
        };
        let parser = Parser::new(self.clone(), options)?;
        let guarded = |token| {
            matches!(
                statement_word(keyword(token)),
                Some(
                    "ALTER" | "DELETE" | "DROP" | "IF" | "MERGE" | "TRUNCATE" | "UPDATE" | "WHILE"
                )
            )
        };
        if is_plain_query(&tokens) || !tokens.iter().any(guarded) {
            return run(parser, tokens);
        }
        if options.error_level == ErrorLevel::Warn {
            crate::log::log(crate::log::Source::ParserError, error.to_string());
        }
        parser.parse_as_written(&tokens, sql).ok_or(error)
    }

    pub fn is_tsql(&self) -> bool {
        matches!(self.data.name, "tsql" | "fabric")
    }

    /// The tokens which the parser reads: T-SQL's without a command's text kept as one string,
    /// as its statements end where their grammar ends.
    pub fn script_tokens(&self, sql: &str) -> Result<Vec<Token>, Error> {
        Ok(self.script_tokens_with_flags(sql)?.0)
    }

    pub(crate) fn script_tokens_with_flags(&self, sql: &str) -> Result<(Vec<Token>, u8), Error> {
        if !self.is_tsql() || self.custom_tokenizer.is_some() {
            return self.tokenize_with_flags(sql);
        }
        let key = ["tsql script", "fabric script"][usize::from(self.data.name == "fabric")];
        let config = self.class_tokenizer_config()?;
        let (tokens, flags) = cached(
            key,
            || {
                let mut config = config.clone();
                config.commands.clear();
                config
            },
            |core| (core.tokenize_once(sql), core.token_flags()),
        );
        Ok((tokens?, flags))
    }

    /// The tokenizer of [`Self::script_tokens`].
    pub fn script_config(&self) -> Result<TokenizerConfig, Error> {
        let mut config = self.tokenizer_config()?.clone();
        if self.is_tsql() && self.custom_tokenizer.is_none() {
            config.commands.clear();
        }
        Ok(config)
    }

    // py: parser.py::Parser.parse_into
    pub fn parse_into_any(
        &self,
        kinds: &[Kind],
        tuple: bool,
        sql: &str,
        options: ParserOptions,
    ) -> Result<(Ast, Vec<Option<NodeId>>), Error> {
        first_parsed(kinds, tuple, sql, |kind| {
            self.parse_into(kind, sql, options)
        })
    }

    // py: __init__.py::parse_one
    pub fn parse_one(&self, sql: &str, options: ParserOptions) -> Result<(Ast, NodeId), Error> {
        single_statement(sql, self.parse(sql, options)?)
    }

    /// Whether it is as [`Dialect::get_or_raise`] makes it from its name alone.
    pub fn is_stock(&self) -> bool {
        let flags = self.data.flags;
        self.user.is_none()
            && self.custom_tokenizer.is_none()
            && self.custom_flags.is_none()
            && self.custom_generator.is_none()
            && self.version == (i64::MAX, 0, 0)
            && self.normalization_strategy == flags.normalization_strategy
            && self.settings.is_empty()
            && self.date_parts.is_none()
            && self.supports_forward_alias_refs == flags.supports_forward_alias_refs
            && self.prefer_projection_aliases_in_dot_paths
                == flags.prefer_projection_aliases_in_dot_paths
    }

    /// One SQL string per statement of `sql`, written as `write`.
    // py: __init__.py::transpile
    pub fn transpile(
        &self,
        sql: &str,
        write: &Dialect,
        parser: ParserOptions,
        generator: &GeneratorOptions,
    ) -> Result<Vec<String>, Error> {
        if let Some(found) = crate::compact::transpile(sql, self, write, &parser, generator) {
            return Ok(found);
        }
        let (mut ast, statements) = self.parse(sql, parser)?;
        write.generate_all(&mut ast, &statements, generator)
    }

    /// One SQL string per statement, rewriting the trees in place.
    // py: __init__.py::transpile
    pub fn generate_all(
        &self,
        ast: &mut Ast,
        statements: &[Option<NodeId>],
        options: &GeneratorOptions,
    ) -> Result<Vec<String>, Error> {
        let written = statements.iter().map(|&statement| match statement {
            Some(root) => self.generate_in_place(ast, root, options.clone()),
            None => Ok(String::new()),
        });
        written.collect()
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

    /// [`Self::generate`] with `copy=False`: cheaper, and the tree at `root` is left rewritten.
    pub fn generate_in_place(
        &self,
        ast: &mut Ast,
        root: NodeId,
        options: GeneratorOptions,
    ) -> Result<String, Error> {
        let mut generator = Generator::new(self.clone(), options, std::mem::take(ast))?;
        let sql = generator.generate_in_place(root);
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

/// What `parse_one` makes of the parsed statements: several become a `Block`, none is an error.
// py: __init__.py::parse_one
pub fn single_statement(
    sql: &str,
    (mut ast, statements): (Ast, Vec<Option<NodeId>>),
) -> Result<(Ast, NodeId), Error> {
    let root = match statements[..] {
        [] | [None, ..] => {
            return Err(Error::parse(format!(
                "No expression was parsed from '{sql}'"
            )));
        }
        [Some(only)] => only,
        _ => {
            let items = statements.into_iter().map(Into::into).collect::<Vec<_>>();
            make!(
                ast,
                Kind::Block,
                expressions = crate::ast::Value::List(items)
            )
        }
    };
    ast.set_single_root();
    Ok((ast, root))
}

/// Whether no word of `tokens` but a leading `INSERT` or `UPDATE` (and its `SET`), the `SELECT` of
/// its one query or what belongs to a `CASE` could start a statement or a block. Such T-SQL holds
/// one statement for each `;`, and the parser reads it as any other dialect's.
pub(crate) fn is_plain_query(tokens: &[Token]) -> bool {
    let update = tokens
        .first()
        .is_some_and(|first| first.token_type == TokenType::UPDATE);
    let (mut cases, mut set) = (0_usize, update);
    // Outside parentheses, `UPDATE` has no query and any other statement one
    let (mut depth, mut queries) = (0_usize, usize::from(update));
    tokens
        .iter()
        .enumerate()
        .all(|(i, token)| match token.token_type {
            TokenType::L_PAREN => {
                depth += 1;
                true
            }
            TokenType::R_PAREN => {
                depth = depth.saturating_sub(1);
                true
            }
            TokenType::SELECT | TokenType::VALUES => {
                let joined = i > 0
                    && matches!(
                        tokens[i - 1].token_type,
                        TokenType::SELECT
                            | TokenType::UNION
                            | TokenType::ALL
                            | TokenType::EXCEPT
                            | TokenType::INTERSECT
                    );
                queries += usize::from(depth == 0 && !joined);
                queries <= 1
            }
            TokenType::INSERT | TokenType::UPDATE if i == 0 => true,
            TokenType::CASE => {
                cases += 1;
                true
            }
            TokenType::ELSE => cases > 0,
            TokenType::END => cases.checked_sub(1).map(|open| cases = open).is_some(),
            TokenType::SET => std::mem::take(&mut set),
            // `INSERT INTO t DEFAULT VALUES` may be followed by a query
            TokenType::DEFAULT => false,
            TokenType::COLON | TokenType::COMMAND | TokenType::RENAME | TokenType::SHOW => false,
            // `WITH` is a clause of most queries
            _ => matches!(statement_word(keyword(token)), None | Some("WITH")),
        })
}

/// The word of T-SQL which starts a statement: every one of Microsoft's reference. Those which are
/// not reserved start one only where `parsers::tsql::starter` says so.
// https://learn.microsoft.com/en-us/sql/t-sql/statements/statements and its language elements
pub(crate) fn statement_word(word: &[u8]) -> Option<&'static str> {
    // It runs for each token of each query
    let mut upper = [0; 11];
    let upper = upper.get_mut(..word.len())?;
    upper.copy_from_slice(word);
    upper.make_ascii_uppercase();
    Some(match &*upper {
        b"ADD" => "ADD",
        b"ALTER" => "ALTER",
        b"BACKUP" => "BACKUP",
        b"BEGIN" => "BEGIN",
        b"BREAK" => "BREAK",
        b"BULK" => "BULK",
        b"CHECKPOINT" => "CHECKPOINT",
        b"CLOSE" => "CLOSE",
        b"COMMIT" => "COMMIT",
        b"CONTINUE" => "CONTINUE",
        b"COPY" => "COPY",
        b"CREATE" => "CREATE",
        b"DBCC" => "DBCC",
        b"DEALLOCATE" => "DEALLOCATE",
        b"DECLARE" => "DECLARE",
        b"DELETE" => "DELETE",
        b"DENY" => "DENY",
        b"DISABLE" => "DISABLE",
        b"DROP" => "DROP",
        b"ELSE" => "ELSE",
        b"ENABLE" => "ENABLE",
        b"END" => "END",
        b"EXEC" | b"EXECUTE" => "EXECUTE",
        b"EXPLAIN" => "EXPLAIN",
        b"FETCH" => "FETCH",
        b"GET" => "GET",
        b"GO" => "GO",
        b"GOTO" => "GOTO",
        b"GRANT" => "GRANT",
        b"IF" => "IF",
        b"INSERT" => "INSERT",
        b"KILL" => "KILL",
        b"MERGE" => "MERGE",
        b"MOVE" => "MOVE",
        b"OPEN" => "OPEN",
        b"PRINT" => "PRINT",
        b"RAISERROR" => "RAISERROR",
        b"READTEXT" => "READTEXT",
        b"RECEIVE" => "RECEIVE",
        b"RECONFIGURE" => "RECONFIGURE",
        b"RENAME" => "RENAME",
        b"RESTORE" => "RESTORE",
        b"RETURN" => "RETURN",
        b"REVERT" => "REVERT",
        b"REVOKE" => "REVOKE",
        b"ROLLBACK" => "ROLLBACK",
        b"SAVE" => "SAVE",
        b"SELECT" => "SELECT",
        b"SEND" => "SEND",
        b"SET" => "SET",
        b"SETUSER" => "SETUSER",
        b"SHUTDOWN" => "SHUTDOWN",
        b"THROW" => "THROW",
        b"TRUNCATE" => "TRUNCATE",
        b"UPDATE" => "UPDATE",
        b"UPDATETEXT" => "UPDATETEXT",
        b"USE" => "USE",
        b"WAITFOR" => "WAITFOR",
        b"WHILE" => "WHILE",
        b"WITH" => "WITH",
        b"WRITETEXT" => "WRITETEXT",
        _ => return None,
    })
}

/// The first of `kinds` which parses, else one error for all of them.
// py: parser.py::Parser.parse_into
pub(crate) fn first_parsed(
    kinds: &[Kind],
    tuple: bool,
    sql: &str,
    mut parse: impl FnMut(Kind) -> Result<(Ast, Vec<Option<NodeId>>), Error>,
) -> Result<(Ast, Vec<Option<NodeId>>), Error> {
    let mut errors = Vec::new();
    for &kind in kinds {
        match parse(kind) {
            Err(Error::Parse(error)) if !error.is_recursion() => errors.push(error),
            result => return result,
        }
    }
    let classes: Vec<String> = kinds.iter().copied().map(class_repr).collect();
    let classes = classes.join(", ");
    let classes = match tuple {
        true => format!("({classes})"),
        false => format!("[{classes}]"),
    };
    let message = format!("Failed to parse '{sql}' into {classes}");
    let details = merge_errors(&errors).into_iter().cloned().collect();
    Err(Error::Parse(ParseError::with_errors(&message, details)))
}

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
        "CASE_INSENSITIVE_UPPERCASE" => CaseInsensitiveUppercase,
        "CASE_INSENSITIVE_EXCEPT_TABLES" => CaseInsensitiveExceptTables,
        _ => {
            return Err(Error::Value(format!(
                "'{}' is not a valid NormalizationStrategy",
                value.to_uppercase()
            )));
        }
    })
}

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
