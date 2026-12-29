#[rustfmt::skip]
mod data;
mod attributes;
mod class_flags;
pub mod helpers;

use crate::generator::{Generator, GeneratorOptions};
use crate::overrides::Overrides;
use crate::tokenizer_core::TokenizerCore;
use std::borrow::Borrow;
use std::sync::Arc;
use std::sync::OnceLock;

pub use attributes::{Attribute, class_attribute};
pub use data::{DIALECTS, DialectFlags, GeneratorClass, GeneratorFlags, ParserClass, ParserFlags};

use crate::ast::{Ast, Kind, NodeId};
use crate::athena::athena_tokenize;
use crate::dialect_tokenizers::tokenizer_config;
use crate::errors::{ParseError, SqlglotError as Error, merge_errors};
use crate::helper::{BoolOrStr, to_bool};
use crate::optimizer::schema::MappingSchema;
use crate::parser::{Parser, ParserOptions, class_repr};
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
        let Some(data) = DIALECTS.iter().find(|data| data.name == name) else {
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
            .position(|data| data.name == self.data.name)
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
        let athena = self.data.name == "athena";
        if let Some(config) = &self.custom_tokenizer {
            let mut core = TokenizerCore::_init_core(config);
            return match athena {
                true => athena_tokenize(&mut core, sql, self.user.as_deref()),
                false => core.tokenize_once(sql).map_err(Error::from),
            };
        }
        let config = self.class_tokenizer_config()?;
        cached(
            self.data.name,
            || config,
            |core| match athena {
                true => athena_tokenize(core, sql, self.user.as_deref()),
                false => core.tokenize_once(sql).map_err(Error::from),
            },
        )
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
        let run = |mut parser: Parser, tokens| {
            if self.data.parser == ParserClass::DAX {
                parser.schema = schema.cloned();
            }
            match kind {
                Some(kind) => parser.parse_into(kind, tokens, sql),
                None => parser.parse(tokens, sql),
            }
        };
        if self.is_tsql() && self.custom_tokenizer.is_none() {
            let old = || self.tokenize_before(sql);
            return self.read_tsql(sql, options, self.tokenize(sql)?, (0, 0), run, old);
        }
        run(Parser::new(self.clone(), options)?, self.tokenize(sql)?)
    }

    pub fn is_tsql(&self) -> bool {
        matches!(self.data.name, "tsql" | "fabric")
    }

    /// The tokens of T-SQL as they were before `BEGIN .. END` and statements without `;`, with
    /// `END` a command. `None` for another dialect, a tokenizer of the caller's own and a text
    /// which did not tokenize so.
    pub fn tokenize_before(&self, sql: &str) -> Option<Vec<Token>> {
        if !self.is_tsql() || self.custom_tokenizer.is_some() {
            return None;
        }
        let change = |config: &mut TokenizerConfig| {
            config.commands.extend([TokenType::END, TokenType::FETCH]);
        };
        self.tokenize_variant(["tsql before", "fabric before"], change, sql)
            .ok()
    }

    fn tokenize_variant(
        &self,
        keys: [&'static str; 2],
        change: impl FnOnce(&mut TokenizerConfig),
        sql: &str,
    ) -> Result<Vec<Token>, Error> {
        let key = keys[usize::from(self.data.name == "fabric")];
        let config = self.class_tokenizer_config()?;
        Ok(cached(
            key,
            || {
                let mut config = config.clone();
                change(&mut config);
                config
            },
            |core| core.tokenize_once(sql),
        )?)
    }

    /// T-SQL is read with its statements and blocks if that reading is sound, else as before
    /// (docs/fixes.md) if that one is. Where neither is, a script with a destructive statement
    /// is an error.
    ///
    /// `tokens` are those of `sql`, `old_tokens` gives those of [`Self::tokenize_before`] and
    /// `parse` reads either. `added` statements around those of `sql` are the caller's own.
    pub fn read_tsql(
        &self,
        sql: &str,
        options: ParserOptions,
        tokens: Vec<Token>,
        added: (usize, usize),
        parse: impl Fn(Parser, Vec<Token>) -> Result<(Ast, Vec<Option<NodeId>>), Error>,
        old_tokens: impl FnOnce() -> Option<Vec<Token>>,
    ) -> Result<(Ast, Vec<Option<NodeId>>), Error> {
        // A command's text is one string, so its words are read apart
        let commands = &self.class_tokenizer_config()?.commands;
        let kept = tokens.windows(2).any(|pair| {
            pair[1].token_type == TokenType::STRING && commands.contains(&pair[0].token_type)
        });
        let plain = kept.then(|| self.plain_tokens(sql)).transpose()?;
        let script = plain.as_deref().unwrap_or(&tokens);
        let plain_query = is_plain_query(script);
        let expected = match plain_query {
            true => Vec::new(),
            false => crate::parser::destructive_keywords(script),
        };
        let blocks = !plain_query
            && script.iter().enumerate().any(|(i, token)| {
                ["IF", "WHILE", "BEGIN"]
                    .iter()
                    .any(|word| token.text.eq_ignore_ascii_case(word))
                    && !is_exists_clause(script, i)
            });
        // A rewrite drops words too (`ALTER TABLE .. RENAME`), so only a block's are compared. A
        // piece of a split script may hold an `END` without its `BEGIN`.
        let written = blocks.then(|| (significant(script), self::blocks(script, 0)));
        let ast_branches = |ast: &Ast, statements: &[Option<NodeId>]| {
            let mut nodes = statements.iter().flatten().flat_map(|&root| ast.dfs(root));
            nodes.any(|id| matches!(ast[id].kind, Kind::IfBlock | Kind::WhileBlock))
        };
        let sound = |read: &mut Result<(Ast, Vec<Option<NodeId>>), Error>| match read {
            Ok((ast, statements)) => {
                let own = added.0..statements.len().saturating_sub(added.1);
                let own = statements.get(own).unwrap_or_default();
                crate::parser::unseen(ast, expected.clone(), own).is_none()
                    && self.is_sound(written.as_ref(), ast, own)
            }
            Err(_) => false,
        };
        let mut new = Parser::new(self.clone(), options).and_then(|p| parse(p, tokens));
        // `DROP COLUMN IF EXISTS b` is no condition
        let invented = || !blocks && new.as_ref().is_ok_and(|(a, s)| ast_branches(a, s));
        if plain_query && new.is_ok() || !invented() && sound(&mut new) {
            return new;
        }
        let mut old = old_tokens().map(|tokens| {
            let mut parser = Parser::new(self.clone(), options)?;
            parser.legacy = true;
            parse(parser, tokens)
        });
        // Its `IF` and `WHILE` take the statements which follow into their bodies
        let conditional = (written.iter().flat_map(|(words, _)| words))
            .any(|word| word == "IF" || word == "WHILE");
        let passes = old.as_mut().is_some_and(|read| {
            !(conditional && read.as_ref().is_ok_and(|(a, s)| ast_branches(a, s))) && sound(read)
        });
        match old {
            Some(old) if passes || expected.is_empty() => old.or(new),
            None if expected.is_empty() => new,
            _ => new.and_then(|_| {
                Err(Error::Parse(ParseError::with_errors(
                    "A destructive statement cannot be read safely; separate statements with ';'",
                    Vec::new(),
                )))
            }),
        }
    }

    /// Whether nothing shows that the statements were read wrongly: no statement's word is taken for
    /// a name, no statement is cut off from its own or takes the next one, and their SQL keeps the
    /// words and the balance of `BEGIN` and `END` which were `written`.
    fn is_sound(
        &self,
        written: Option<&(Vec<String>, (usize, bool))>,
        ast: &mut Ast,
        statements: &[Option<NodeId>],
    ) -> bool {
        let takes_more = |id: NodeId| {
            let this = ast.text(id, "this");
            // `ALTER DATABASE x SET .. WITH ROLLBACK IMMEDIATE` is one statement
            let mut set = this.eq_ignore_ascii_case("ALTER");
            // And so is `DECLARE c CURSOR FOR SELECT .. FOR UPDATE`
            let cursor = this.eq_ignore_ascii_case("DECLARE");
            ast[id].kind == Kind::Command
                && !["GRANT", "DENY", "REVOKE"].contains(&this)
                && self
                    .plain_tokens(ast.text(id, "expression"))
                    .is_ok_and(|tokens| {
                        tokens.iter().enumerate().any(|(i, token)| {
                            let after =
                                |word| i > 0 && tokens[i - 1].text.eq_ignore_ascii_case(word);
                            is_statement_word(token)
                                && !(after("WITH") || cursor && after("FOR"))
                                && !(token.text.eq_ignore_ascii_case("SET")
                                    && std::mem::take(&mut set))
                        })
                    })
        };
        let misread = statements
            .iter()
            .flatten()
            .flat_map(|&root| ast.dfs(root))
            .any(|id| match ast[id].kind {
                Kind::Identifier => {
                    // A bare `THROW` is read as a name, as it always was
                    let name = ast.name(id);
                    !ast.get(id, "quoted").truthy()
                        && !name.eq_ignore_ascii_case("THROW")
                        && starts_statement(name.as_bytes())
                }
                Kind::Insert => ["expression", "default", "source"]
                    .iter()
                    .all(|&part| !ast.get(id, part).truthy()),
                // Under an `IF` what the command took would be conditional
                Kind::IfBlock | Kind::WhileBlock => ast.dfs(id).any(takes_more),
                _ => false,
            });
        if misread || self.hides_condition(ast, statements) {
            return false;
        }
        written.is_none_or(|(words, balance)| {
            let mut output = Vec::new();
            for &id in statements.iter().flatten() {
                let Ok(sql) = self.generate(ast, id, Default::default()) else {
                    return false;
                };
                let Ok(tokens) = self.plain_tokens(&sql) else {
                    return false;
                };
                output.extend(tokens);
            }
            let mut found = significant(&output).into_iter();
            blocks(&output, 0) == *balance
                && words.iter().all(|word| found.any(|other| other == *word))
        })
    }

    /// Whether a condition kept as text in a `Command` at any depth, as a trigger's
    /// `IF @a BEGIN SELECT 1`, is followed by a destructive statement shown as unconditional.
    fn hides_condition(&self, ast: &Ast, statements: &[Option<NodeId>]) -> bool {
        let mut conditional = false;
        for id in statements.iter().flatten().flat_map(|&root| ast.dfs(root)) {
            match ast[id].kind {
                Kind::Delete | Kind::Drop | Kind::TruncateTable | Kind::Alter | Kind::Merge
                    if conditional =>
                {
                    return true;
                }
                Kind::Command => {
                    let text = format!("{} {}", ast.text(id, "this"), ast.text(id, "expression"));
                    let Ok(tokens) = self.plain_tokens(&text) else {
                        return true;
                    };
                    if conditional && !crate::parser::destructive_keywords(&tokens).is_empty() {
                        return true;
                    }
                    let condition = tokens.iter().position(|token| {
                        ["IF", "WHILE", "ELSE"]
                            .iter()
                            .any(|word| token.text.eq_ignore_ascii_case(word))
                    });
                    conditional |= condition.is_some_and(|at| blocks(&tokens[at..], 0).0 > 0);
                }
                _ => {}
            }
        }
        false
    }

    /// The tokens of `sql` with no command's text kept as one string.
    fn plain_tokens(&self, sql: &str) -> Result<Vec<Token>, Error> {
        let change = |config: &mut TokenizerConfig| config.commands.clear();
        self.tokenize_variant(["tsql plain", "fabric plain"], change, sql)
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
    pub(crate) fn is_stock(&self) -> bool {
        let flags = self.data.flags;
        self.user.is_none()
            && self.custom_tokenizer.is_none()
            && self.custom_flags.is_none()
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
            return Ok(vec![found]);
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
    Ok((ast, root))
}

/// Whether no word of `tokens` but a leading `INSERT` or `UPDATE` (and its `SET`), a `SELECT` or
/// what belongs to a `CASE` could start a statement or a block. Nothing that [`Dialect::read_tsql`]
/// checks can then be in the reading, which is left alone and costs one scan.
pub(crate) fn is_plain_query(tokens: &[Token]) -> bool {
    let update = tokens
        .first()
        .is_some_and(|first| first.token_type == TokenType::UPDATE);
    let (mut cases, mut set) = (0_usize, update);
    tokens
        .iter()
        .enumerate()
        .all(|(i, token)| match token.token_type {
            TokenType::SELECT => true,
            TokenType::INSERT | TokenType::UPDATE if i == 0 => true,
            TokenType::CASE => {
                cases += 1;
                true
            }
            TokenType::ELSE => cases > 0,
            TokenType::END => cases.checked_sub(1).map(|open| cases = open).is_some(),
            TokenType::SET => std::mem::take(&mut set),
            _ => !is_statement_word(token),
        })
}

/// T-SQL words which start a statement, and so name nothing.
fn starts_statement(word: &[u8]) -> bool {
    // It runs for each token of each query
    let mut upper = [0; 10];
    let Some(upper) = upper.get_mut(..word.len()) else {
        return false;
    };
    upper.copy_from_slice(word);
    upper.make_ascii_uppercase();
    matches!(
        &*upper,
        b"ALTER"
            | b"BEGIN"
            | b"BREAK"
            | b"CLOSE"
            | b"COMMIT"
            | b"CONTINUE"
            | b"CREATE"
            | b"DEALLOCATE"
            | b"DECLARE"
            | b"DELETE"
            | b"DENY"
            | b"DROP"
            | b"ELSE"
            | b"END"
            | b"EXEC"
            | b"EXECUTE"
            | b"FETCH"
            | b"GO"
            | b"GRANT"
            | b"IF"
            | b"INSERT"
            | b"MERGE"
            | b"OPEN"
            | b"PRINT"
            | b"RAISERROR"
            | b"RETURN"
            | b"REVOKE"
            | b"ROLLBACK"
            | b"SAVE"
            | b"SELECT"
            | b"SET"
            | b"THROW"
            | b"TRUNCATE"
            | b"UPDATE"
            | b"USE"
            | b"WAITFOR"
            | b"WHILE"
    )
}

fn is_statement_word(token: &Token) -> bool {
    token.token_type != TokenType::STRING && starts_statement(token.text.as_bytes())
}

/// Whether the token at `i` is the `IF` of `DROP TABLE IF EXISTS t`, which is no condition.
fn is_exists_clause(tokens: &[Token], i: usize) -> bool {
    let is = |at: usize, word: &str| {
        tokens
            .get(at)
            .is_some_and(|t| t.text.eq_ignore_ascii_case(word))
    };
    is(i, "IF") && is(i + 1, "EXISTS") && !is(i + 2, "(")
}

/// The words of T-SQL which its SQL written back must have, sorted: the words of statements,
/// `WHERE`, variables and the names of objects. The generator may add to them and move them
/// (`LIMIT`, a `WITH` before its `INSERT`), and rewrites the rest. `END` is counted apart, and
/// `CREATE TABLE .. AS` is written `SELECT INTO`.
fn significant(tokens: &[Token]) -> Vec<String> {
    let mut words = Vec::new();
    let mut before = String::new();
    for (i, token) in tokens.iter().enumerate() {
        let mut word = token.text.to_ascii_uppercase();
        if word == "EXEC" {
            word = "EXECUTE".to_owned();
        }
        let named = word.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '#')
            // Keywords, which a rewrite may move (`DELETE OUTPUT .. FROM t`)
            && !matches!(word.as_str(), "INTO" | "FROM")
            && [
                "@", ".", "FROM", "TABLE", "INTO", "UPDATE", "JOIN", "DELETE", "INSERT", "EXECUTE",
                "APPLY", "TRUNCATE",
            ]
            .contains(&before.as_str());
        let shapes = !is_exists_clause(tokens, i)
            && !matches!(word.as_str(), "END" | "CREATE")
            && (word == "WHERE" || starts_statement(word.as_bytes()));
        if token.token_type != TokenType::STRING && (named || shapes) {
            words.push(word.clone());
        }
        // What follows the string `'UPDATE'` is no name
        before = match token.token_type {
            TokenType::STRING => String::new(),
            _ => word,
        };
    }
    words.sort();
    words
}

/// How many `BEGIN`s and `CASE`s are left open after `tokens`, and whether each `END` had one.
pub fn blocks(tokens: &[Token], mut open: usize) -> (usize, bool) {
    let is = |at: usize, words: &[&str]| {
        tokens
            .get(at)
            .is_some_and(|t| words.iter().any(|w| t.text.eq_ignore_ascii_case(w)))
    };
    let mut matched = true;
    for (i, token) in tokens.iter().enumerate() {
        match token.token_type {
            TokenType::CASE => open += 1,
            TokenType::BEGIN
                if !is(
                    i + 1,
                    &[
                        "TRAN",
                        "TRANSACTION",
                        "DISTRIBUTED",
                        "DIALOG",
                        "CONVERSATION",
                    ],
                ) =>
            {
                open += 1;
            }
            // `GENERATED ALWAYS AS ROW END`
            TokenType::END if !is(i + 1, &["CONVERSATION"]) && !(i > 0 && is(i - 1, &["ROW"])) => {
                matched &= open > 0;
                open = open.saturating_sub(1);
            }
            _ => {}
        }
    }
    (open, matched)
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
