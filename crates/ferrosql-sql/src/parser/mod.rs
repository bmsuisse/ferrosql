//! Token navigation, errors and the statement loop; the grammar is split by topic into submodules.
//! Dialect differences live in [`crate::parsers`].

/// Declares a topic's overridable methods, each dispatched through a slot that a dialect may override.
macro_rules! hooks {
    ($field:ident; $($name:ident => $base:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
        #[derive(Clone, Copy)]
        pub struct Hooks {
            $(pub $name: fn(&mut Parser $(, $ty)*) -> $ret,)*
        }

        pub const HOOKS: Hooks = Hooks {
            $($name: Parser::$base,)*
        };

        impl Parser {
            $(pub fn $name(&mut self $(, $arg: $ty)*) -> $ret {
                (self.hooks.$field.$name)(self $(, $arg)*)
            })*
        }
    };
}

pub mod commands;
pub mod ddl;
pub mod dml;
pub mod expr;
mod fixes;
pub mod functions;
mod misc;
pub(crate) use functions::TEMPORAL_TYPES;
pub mod port;
pub mod primary;
pub mod query;
pub mod schema;
pub mod statement;
pub mod types;

use std::cell::OnceCell;
use std::sync::{Arc, OnceLock};

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::{Dialect, Entry, ParserClass, ParserFlags, TokenSet};
use crate::errors::{
    ErrorDetail, ErrorLevel, Highlight, HighlightError, ParseError, SqlglotError, concat_messages,
    highlight_sql, merge_errors,
};
use crate::optimizer::schema::MappingSchema;
use crate::overrides::Overrides;
use crate::parsers::{Key, ParseFn, Table, TokenFn, ported};
use crate::tokens::{Token, TokenType};
use crate::trie::FastMap;
use crate::unported::Unported;

/// A parsing step; `None` means nothing was parsed.
pub type Res<T = Option<NodeId>> = Result<T, SqlglotError>;

/// Recursion limit. The stack grows on demand, so this bounds memory rather than stack space.
const MAX_DEPTH: usize = 1000;

/// Work limit of a parse, in cursor moves: this much, and as much again per token. It ends
/// backtracking that grows exponentially, in time and memory.
const BASE_BUDGET: usize = 500_000;
const BUDGET_PER_TOKEN: usize = 100;
/// Some functions copy their arguments, as `DIV0` does, so nodes have a limit of their own:
/// this many per token, which stays low so that padding cannot raise it past memory.
const NODES_PER_TOKEN: usize = 10;
const COPIED_NODES: usize = 2_000_000;

/// The `repr` of a node class.
pub fn class_repr(kind: Kind) -> String {
    let info = kind.info();
    format!(
        "<class 'sqlglot.expressions.{}.{}'>",
        info.module, info.name
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct ParserOptions {
    pub error_level: ErrorLevel,
    pub error_message_context: i64,
    pub max_errors: i64,
    pub max_nodes: i64,
}

impl Default for ParserOptions {
    fn default() -> Self {
        Self {
            error_level: ErrorLevel::Immediate,
            error_message_context: 100,
            max_errors: 3,
            max_nodes: -1,
        }
    }
}

/// The overridable methods, one group per topic.
#[derive(Clone, Copy)]
pub struct ParserHooks {
    pub statement: statement::Hooks,
    pub ddl: ddl::Hooks,
    pub dml: dml::Hooks,
    pub query: query::Hooks,
    pub expr: expr::Hooks,
    pub primary: primary::Hooks,
    pub functions: functions::Hooks,
    pub types: types::Hooks,
}

impl ParserHooks {
    pub const BASE: Self = Self {
        statement: statement::HOOKS,
        ddl: ddl::HOOKS,
        dml: dml::HOOKS,
        query: query::HOOKS,
        expr: expr::HOOKS,
        primary: primary::HOOKS,
        functions: functions::HOOKS,
        types: types::HOOKS,
    };
}

// py: parser.py::Parser.parse_into
/// Error for `parse_into`, including schema type inference.
pub fn into_error(kind: Kind, sql: &str, error: SqlglotError) -> SqlglotError {
    let SqlglotError::Parse(mut error) = error else {
        return error;
    };
    if let Some(first) = error.errors.first_mut() {
        first.into_expression = Some(kind.info().name.to_owned());
    }
    if error.is_recursion() {
        return SqlglotError::Parse(error);
    }
    let errors = merge_errors(std::slice::from_ref(&error));
    // py: `sql or raw_tokens`, and no SQL means no tokens
    // An empty SQL string is shown as `[]`.
    let sql = if sql.is_empty() { "[]" } else { sql };
    SqlglotError::Parse(ParseError::with_errors(
        &format!("Failed to parse '{sql}' into {}", class_repr(kind)),
        errors.into_iter().cloned().collect(),
    ))
}

const STRIDE: usize = 64;

/// Whether a dialect uses the base or Spark2 expression precedence chain without overrides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExprChain {
    Base,
    Spark,
    Custom,
}

/// O(1) lookup table for a `TokenType`-keyed parser table, pre-merged per `ParserClass`.
pub(crate) struct TokenTable<V> {
    pub(crate) set: TokenSet,
    entries: Box<[Option<V>]>,
}

impl<V: Copy> TokenTable<V> {
    fn from_entries(iter: impl ExactSizeIterator<Item = (TokenType, V)>) -> Self {
        let mut set = TokenSet::new(&[]);
        let mut entries = vec![None; TokenType::VARIANTS.len()].into_boxed_slice();
        for (key, val) in iter {
            set.insert(key);
            if let Some(slot) = entries.get_mut(key as usize) {
                *slot = Some(val);
            }
        }
        Self { set, entries }
    }

    fn from_diff(
        class: ParserClass,
        table: impl Fn(&'static ParserFlags) -> &'static [(TokenType, Option<Entry<ParserClass>>)],
        map: impl Fn(TokenType, Entry<ParserClass>) -> V,
    ) -> Self {
        let mut raw = FastMap::default();
        for &c in class.lineage() {
            for &(key, val) in table(c.flags()) {
                match val {
                    Some(entry) => {
                        raw.insert(key, entry);
                    }
                    None => {
                        raw.remove(&key);
                    }
                }
            }
        }
        Self::from_entries(raw.into_iter().map(|(key, entry)| (key, map(key, entry))))
    }

    fn from_pairs(pairs: &[(TokenType, V)]) -> Self {
        Self::from_entries(pairs.iter().copied())
    }

    #[inline]
    pub(crate) fn contains(&self, token: TokenType) -> bool {
        self.set.contains(token)
    }

    #[inline]
    pub(crate) fn get(&self, token: TokenType) -> Option<V> {
        if !self.set.contains(token) {
            return None;
        }
        self.entries.get(token as usize).copied().flatten()
    }
}

/// O(1) case-insensitive lookup for string-keyed parser tables, pre-merged per `ParserClass`.
pub(crate) struct StrTable {
    entries: FastMap<&'static str, Entry<ParserClass>>,
    max_len: usize,
    first_byte: u128,
}

impl StrTable {
    fn from_diff(
        class: ParserClass,
        table: impl Fn(&'static ParserFlags) -> &'static [(&'static str, Option<Entry<ParserClass>>)],
    ) -> Self {
        let mut entries = FastMap::default();
        for &c in class.lineage() {
            for &(key, val) in table(c.flags()) {
                match val {
                    Some(entry) => {
                        entries.insert(key, entry);
                    }
                    None => {
                        entries.remove(key);
                    }
                }
            }
        }
        let mut max_len = 0;
        let mut first_byte = 0u128;
        for &key in entries.keys() {
            max_len = max_len.max(key.len());
            if let Some(&b) = key.as_bytes().first() {
                if b < 128 {
                    first_byte |= 1u128 << b.to_ascii_uppercase();
                } else {
                    first_byte = u128::MAX;
                }
            }
        }
        Self {
            entries,
            max_len,
            first_byte,
        }
    }

    #[inline]
    pub(crate) fn get_upper(&self, upper: &str) -> Option<Entry<ParserClass>> {
        if upper.len() > self.max_len {
            return None;
        }
        self.entries.get(upper).copied()
    }

    /// Case-insensitive lookup without allocating a `String` for ASCII inputs up to 64 bytes.
    #[inline]
    pub(crate) fn get_ci(&self, text: &str) -> Option<Entry<ParserClass>> {
        let len = text.len();
        if len == 0 {
            return None;
        }
        if text.is_ascii() {
            if len > self.max_len {
                return None;
            }
            let b0 = text.as_bytes()[0].to_ascii_uppercase();
            if self.first_byte & (1u128 << b0) == 0 {
                return None;
            }
            let mut buf = [0u8; 64];
            if let Some(upper) = upper_buf(text, &mut buf) {
                return self.entries.get(upper).copied();
            }
        }
        self.entries.get(text.to_uppercase().as_str()).copied()
    }
}

/// Pre-merged parser dispatch tables built once per [`ParserClass`].
pub(crate) struct ParserTables {
    pub(crate) primary_parsers: TokenTable<(Entry<ParserClass>, Option<TokenFn>)>,
    pub(crate) string_parsers: TokenTable<(Entry<ParserClass>, Option<TokenFn>)>,
    pub(crate) numeric_parsers: TokenTable<(Entry<ParserClass>, Option<TokenFn>)>,
    pub(crate) statement_parsers: TokenTable<(Entry<ParserClass>, Option<ParseFn>)>,
    pub(crate) unary_parsers: TokenTable<(Entry<ParserClass>, Option<ParseFn>)>,
    pub(crate) placeholder_parsers: TokenTable<(Entry<ParserClass>, Option<ParseFn>)>,
    pub(crate) query_modifier_parsers: TokenTable<Entry<ParserClass>>,
    pub(crate) column_operators: TokenTable<Entry<ParserClass>>,
    pub(crate) range_parsers: TokenTable<Entry<ParserClass>>,
    pub(crate) bitwise: TokenTable<Entry<ParserClass>>,
    pub(crate) json_operators: TokenTable<Entry<ParserClass>>,
    pub(crate) lambdas: TokenTable<Entry<ParserClass>>,
    pub(crate) no_paren_function_parsers: StrTable,
    pub(crate) function_parsers: StrTable,
    pub(crate) functions: StrTable,
    pub(crate) equality: TokenTable<Kind>,
    pub(crate) comparison: TokenTable<Kind>,
    pub(crate) term: TokenTable<Kind>,
    pub(crate) factor: TokenTable<Kind>,
    pub(crate) no_paren_functions: TokenTable<Kind>,
    pub(crate) expr_chain: ExprChain,
    pub(crate) expr_infix_tokens: TokenSet,
    pub(crate) alias_start_tokens: TokenSet,
    pub(crate) default_id_var: bool,
    pub(crate) base_number_primary: bool,
    pub(crate) base_string_primary: bool,
    pub(crate) default_batch_statements: bool,
}

fn parser_tables(class: ParserClass) -> &'static ParserTables {
    // Boxed here and below: tables held in the array would add 200 KB to the library file
    const _: () = assert!((ParserClass::Teradata as usize) < 64);
    static CACHE: [OnceLock<Box<ParserTables>>; 64] = [const { OnceLock::new() }; 64];
    CACHE[class as usize].get_or_init(|| {
        let flags = class.flags();
        let hooks = parser_hooks(class);
        let unported_empty = unported(class).missing.is_empty();
        let resolve_token = |table: Table| {
            move |tok: TokenType, entry: Entry<ParserClass>| {
                let fun = match entry {
                    Entry::Ported(c) => (crate::parsers::port(c).token)(table, tok),
                    _ => None,
                };
                (entry, fun)
            }
        };
        let resolve_parse = |table: Table| {
            move |tok: TokenType, entry: Entry<ParserClass>| {
                let fun = match entry {
                    Entry::Ported(c) => (crate::parsers::port(c).parser)(table, Key::Token(tok)),
                    _ => None,
                };
                (entry, fun)
            }
        };
        let primary_parsers =
            TokenTable::from_diff(class, |f| f.primary_parsers, resolve_token(Table::Primary));
        let string_parsers =
            TokenTable::from_diff(class, |f| f.string_parsers, resolve_token(Table::String));
        let placeholder_parsers = TokenTable::from_diff(
            class,
            |f| f.placeholder_parsers,
            resolve_parse(Table::Placeholder),
        );
        let range_parsers = TokenTable::from_diff(class, |f| f.range_parsers, |_, e| e);
        let bitwise = TokenTable::from_diff(class, |f| f.bitwise, |_, e| e);
        let json_operators = TokenTable::from_diff(class, |f| f.json_operators, |_, e| e);
        let equality = TokenTable::from_pairs(flags.equality);
        let comparison = TokenTable::from_pairs(flags.comparison);
        let term = TokenTable::from_pairs(flags.term);
        let factor = TokenTable::from_pairs(flags.factor);

        let base_expr = ParserHooks::BASE.expr;
        let same_expr = unported_empty
            && std::ptr::fn_addr_eq(hooks.expr.parse_assignment, base_expr.parse_assignment)
            && std::ptr::fn_addr_eq(hooks.expr.parse_disjunction, base_expr.parse_disjunction)
            && std::ptr::fn_addr_eq(hooks.expr.parse_conjunction, base_expr.parse_conjunction)
            && std::ptr::fn_addr_eq(hooks.expr.parse_comparison, base_expr.parse_comparison)
            && std::ptr::fn_addr_eq(hooks.expr.parse_range, base_expr.parse_range)
            && std::ptr::fn_addr_eq(hooks.expr.parse_bitwise, base_expr.parse_bitwise)
            && std::ptr::fn_addr_eq(hooks.expr.parse_term, base_expr.parse_term)
            && std::ptr::fn_addr_eq(hooks.expr.parse_factor, base_expr.parse_factor)
            && std::ptr::fn_addr_eq(
                hooks.expr.parse_factor_operand,
                base_expr.parse_factor_operand,
            )
            && std::ptr::fn_addr_eq(hooks.expr.parse_exponent, base_expr.parse_exponent)
            && std::ptr::fn_addr_eq(hooks.expr.parse_unary, base_expr.parse_unary)
            && std::ptr::fn_addr_eq(hooks.expr.parse_type, base_expr.parse_type);
        let expr_chain = if same_expr
            && std::ptr::fn_addr_eq(hooks.expr.parse_equality, base_expr.parse_equality)
        {
            ExprChain::Base
        } else if same_expr
            && std::ptr::fn_addr_eq(
                hooks.expr.parse_equality,
                crate::parsers::spark2::parse_equality as fn(&mut Parser, bool) -> Res,
            )
        {
            ExprChain::Spark
        } else {
            ExprChain::Custom
        };

        let mut expr_infix_tokens = TokenSet::new(&[
            TokenType::NOT,
            TokenType::ISNULL,
            TokenType::NOTNULL,
            TokenType::DPIPE,
            TokenType::DQMARK,
            TokenType::LT,
            TokenType::GT,
        ]);
        for &(tok, _) in flags
            .assignment
            .iter()
            .chain(flags.disjunction)
            .chain(flags.conjunction)
            .chain(flags.equality)
            .chain(flags.comparison)
            .chain(flags.comparison_operators.unwrap_or_default())
            .chain(flags.term)
            .chain(flags.factor)
            .chain(flags.exponent)
        {
            expr_infix_tokens.insert(tok);
        }
        expr_infix_tokens.union_with(&flags.is_predicate_tokens);
        expr_infix_tokens.union_with(&range_parsers.set);
        expr_infix_tokens.union_with(&bitwise.set);
        expr_infix_tokens.union_with(&json_operators.set);

        let mut alias_start_tokens =
            TokenSet::new(&[TokenType::ALIAS, TokenType::L_PAREN, TokenType::IDENTIFIER]);
        alias_start_tokens.union_with(&flags.alias_tokens);
        alias_start_tokens.union_with(&placeholder_parsers.set);
        if flags.string_aliases {
            alias_start_tokens.union_with(&string_parsers.set);
        }
        let default_id_var = std::ptr::fn_addr_eq(
            hooks.primary.parse_id_var,
            ParserHooks::BASE.primary.parse_id_var,
        );
        let base_number_primary = matches!(
            primary_parsers.get(TokenType::NUMBER),
            Some((Entry::Ported(ParserClass::Root | ParserClass::Base), _))
        );
        let base_string_primary = matches!(
            primary_parsers.get(TokenType::STRING),
            Some((Entry::Ported(ParserClass::Root | ParserClass::Base), _))
        );
        let default_batch_statements = std::ptr::fn_addr_eq(
            hooks.statement.parse_batch_statements,
            ParserHooks::BASE.statement.parse_batch_statements,
        );

        Box::new(ParserTables {
            primary_parsers,
            string_parsers,
            numeric_parsers: TokenTable::from_diff(
                class,
                |f| f.numeric_parsers,
                resolve_token(Table::Numeric),
            ),
            statement_parsers: TokenTable::from_diff(
                class,
                |f| f.statement_parsers,
                resolve_parse(Table::Statement),
            ),
            unary_parsers: TokenTable::from_diff(
                class,
                |f| f.unary_parsers,
                resolve_parse(Table::Unary),
            ),
            placeholder_parsers,
            query_modifier_parsers: TokenTable::from_diff(
                class,
                |f| f.query_modifier_parsers,
                |_, e| e,
            ),
            column_operators: TokenTable::from_diff(class, |f| f.column_operators, |_, e| e),
            range_parsers,
            bitwise,
            json_operators,
            lambdas: TokenTable::from_diff(class, |f| f.lambdas, |_, e| e),
            no_paren_function_parsers: StrTable::from_diff(class, |f| f.no_paren_function_parsers),
            function_parsers: StrTable::from_diff(class, |f| f.function_parsers),
            functions: StrTable::from_diff(class, |f| f.functions),
            equality,
            comparison,
            term,
            factor,
            no_paren_functions: TokenTable::from_pairs(flags.no_paren_functions),
            expr_chain,
            expr_infix_tokens,
            alias_start_tokens,
            default_id_var,
            base_number_primary,
            base_string_primary,
            default_batch_statements,
        })
    })
}

/// Iterator over only the non-`None` entries of a slice, with an exact `size_hint`.
struct CompactArgs<'a> {
    args: &'a mut [(&'static str, Value)],
    index: usize,
    remaining: usize,
}

impl Iterator for CompactArgs<'_> {
    type Item = (&'static str, Value);

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(slot) = self.args.get_mut(self.index) {
            self.index += 1;
            if !slot.1.is_none() {
                self.remaining -= 1;
                return Some((slot.0, std::mem::take(&mut slot.1)));
            }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

/// Creates a node storing only non-`None` arguments, sizing its arg vector once.
pub(crate) fn create_compact(
    ast: &mut Ast,
    kind: Kind,
    args: &mut [(&'static str, Value)],
) -> NodeId {
    let remaining = args.iter().filter(|(_, value)| !value.is_none()).count();
    let id = ast.push(kind);
    ast.init(
        id,
        CompactArgs {
            args,
            index: 0,
            remaining,
        },
    );
    id
}

// py: parser.py::Parser
pub struct Parser {
    pub dialect: Dialect,
    pub class: ParserClass,
    pub flags: &'static ParserFlags,
    pub(crate) tables: &'static ParserTables,
    pub(crate) hooks: &'static ParserHooks,
    pub options: ParserOptions,
    pub ast: Ast,
    pub sql: String,
    /// The byte offset of every [`STRIDE`]th character of `sql`, built on first use.
    char_offsets: OnceCell<Vec<usize>>,
    errors: Vec<ParseError>,
    pub tokens: Vec<Token>,
    pub index: isize,
    curr_type: TokenType,
    next_type: TokenType,
    pub prev_comments: Vec<String>,
    pub(crate) chunks: Vec<Vec<Token>>,
    /// Statements of a T-SQL script are being read, which no `;` need separate
    pub(crate) script: bool,
    pub(crate) chunk_index: usize,
    node_count: i64,
    /// Read at every position outside the tokens.
    sentinel: Token,
    depth: usize,
    /// `PRIOR` is a no paren function inside `CONNECT BY`.
    pub(crate) prior_is_function: bool,
    pub(crate) pipe_cte_counter: usize,
    /// Joins already parsed ahead of `index`, the next one last.
    joins_ahead: Vec<query::JoinAhead>,
    /// The position of the statement's last `THEN`, or -1; found on first use.
    last_then: OnceCell<isize>,
    /// Cursor moves so far.
    steps: usize,
    /// See [`BASE_BUDGET`].
    budget: usize,
    pub(crate) token_flags: u8,
    pub schema: Option<MappingSchema>,
    pub user: Option<Arc<dyn Overrides>>,
    unported: Unported<ParserClass>,
}

/// The hook table of `class`, built once per class.
fn parser_hooks(class: ParserClass) -> &'static ParserHooks {
    const _: () = assert!((ParserClass::Teradata as usize) < 64);
    static CACHE: [OnceLock<Box<ParserHooks>>; 64] = [const { OnceLock::new() }; 64];
    CACHE[class as usize].get_or_init(|| {
        let mut hooks = ParserHooks::BASE;
        for class in class.lineage() {
            (crate::parsers::port(*class).hooks)(&mut hooks);
        }
        Box::new(hooks)
    })
}

/// The methods `class` lacks, worked out once per class.
fn unported(class: ParserClass) -> Unported<ParserClass> {
    type Missing = Arc<[(&'static str, ParserClass)]>;
    static CACHE: [OnceLock<Missing>; 64] = [const { OnceLock::new() }; 64];
    let find = || {
        Unported::new(class.lineage(), ParserClass::overrides, |class, name| {
            crate::parsers::port(class).ported.contains(&name)
        })
    };
    match CACHE.get(class as usize) {
        Some(cached) => Unported::of(cached.get_or_init(|| find().missing).clone()),
        None => find(),
    }
}

fn sentinel() -> Token {
    Token {
        token_type: TokenType::SENTINEL,
        text: "SENTINEL".into(),
        line: 1,
        col: 1,
        start: 0,
        end: 0,
        comments: Vec::new(),
    }
}

/// Case-insensitive equality, allocating only for non-ASCII text.
#[inline]
pub(crate) fn upper_is(text: &crate::tokens::Text, upper: &str) -> bool {
    let bytes = text.as_bytes();
    if !bytes.is_ascii() {
        return text.to_uppercase() == upper;
    }
    let mut pairs = bytes.iter().zip(upper.bytes());
    bytes.len() == upper.len() && pairs.all(|(c, u)| c.to_ascii_uppercase() == u)
}

/// Writes the ASCII-uppercased `text` into `buf` when it is ASCII and fits.
#[inline]
pub(crate) fn upper_buf<'a>(text: &str, buf: &'a mut [u8; 64]) -> Option<&'a str> {
    let len = text.len();
    if !text.is_ascii() || len > buf.len() {
        return None;
    }
    for (dst, &src) in buf[..len].iter_mut().zip(text.as_bytes()) {
        *dst = src.to_ascii_uppercase();
    }
    std::str::from_utf8(&buf[..len]).ok()
}

/// Runs `f` with `text` uppercased, using a stack buffer for short ASCII text.
#[inline]
pub(crate) fn with_upper<R>(text: &str, f: impl FnOnce(&str) -> R) -> R {
    let mut buf = [0u8; 64];
    match upper_buf(text, &mut buf) {
        Some(upper) => f(upper),
        None => f(&text.to_uppercase()),
    }
}

/// Uppercased token text stored inline in `Text` when it is short ASCII.
#[inline]
pub(crate) fn upper_text(text: &str) -> crate::tokens::Text {
    let mut buf = [0u8; 22];
    let len = text.len();
    if text.is_ascii() && len <= buf.len() {
        for (dst, &src) in buf[..len].iter_mut().zip(text.as_bytes()) {
            *dst = src.to_ascii_uppercase();
        }
        if let Ok(upper) = std::str::from_utf8(&buf[..len]) {
            return upper.into();
        }
    }
    text.to_uppercase().into()
}

pub(crate) fn token_get<V: Copy>(table: &[(TokenType, V)], token_type: TokenType) -> Option<V> {
    let entry = table.iter().find(|(key, _)| *key == token_type);
    entry.map(|(_, value)| *value)
}

impl Parser {
    // py: parser.py::Parser.__init__
    pub fn new(dialect: Dialect, options: ParserOptions) -> Res<Self> {
        let class = dialect.data.parser;
        Self::with_class(dialect, class, options)
    }

    /// A parser whose class is not its dialect's, as Athena builds them.
    pub(crate) fn with_class(
        dialect: Dialect,
        class: ParserClass,
        options: ParserOptions,
    ) -> Res<Self> {
        let hooks = parser_hooks(class);
        let tables = parser_tables(class);
        Ok(Self {
            flags: class.flags(),
            tables,
            user: dialect.user.clone(),
            schema: None,
            dialect,
            class,
            hooks,
            options,
            ast: Ast::new(),
            sql: String::new(),
            char_offsets: OnceCell::new(),
            errors: Vec::new(),
            tokens: Vec::new(),
            index: 0,
            curr_type: TokenType::SENTINEL,
            next_type: TokenType::SENTINEL,
            prev_comments: Vec::new(),
            chunks: Vec::new(),
            script: false,
            chunk_index: 0,
            node_count: 0,
            sentinel: sentinel(),
            depth: 0,
            prior_is_function: false,
            pipe_cte_counter: 0,
            joins_ahead: Vec::new(),
            last_then: OnceCell::new(),
            steps: 0,
            budget: BASE_BUDGET,
            token_flags: 0,
            unported: unported(class),
        })
    }

    /// The base method `name` is running: see [`Unported`].
    pub(crate) fn reach(&self, name: &str) {
        self.unported.reach(name);
    }

    pub fn token(&self, index: isize) -> &Token {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.tokens.get(index))
            .unwrap_or(&self.sentinel)
    }

    pub fn curr(&self) -> &Token {
        self.token(self.index)
    }

    pub fn next_token(&self) -> &Token {
        self.token(self.index + 1)
    }

    pub fn prev(&self) -> &Token {
        self.token(self.index - 1)
    }

    #[inline]
    pub fn curr_type(&self) -> TokenType {
        self.curr_type
    }

    #[inline]
    pub fn next_type(&self) -> TokenType {
        self.next_type
    }

    pub fn prev_type(&self) -> TokenType {
        self.prev().token_type
    }

    pub fn has_curr(&self) -> bool {
        self.curr_type() != TokenType::SENTINEL
    }

    pub fn has_next(&self) -> bool {
        self.next_type() != TokenType::SENTINEL
    }

    pub fn curr_upper(&self) -> String {
        self.curr().text.to_uppercase()
    }

    pub fn prev_upper(&self) -> String {
        self.prev().text.to_uppercase()
    }

    pub fn prev_text(&self) -> String {
        self.prev().text.to_string()
    }

    // py: parser.py::Parser._advance
    pub fn advance_by(&mut self, times: isize) {
        self.index += times;
        self.steps += 1;
        let cur = usize::try_from(self.index).ok();
        self.curr_type = cur
            .and_then(|i| self.tokens.get(i))
            .map_or(TokenType::SENTINEL, |t| t.token_type);
        self.next_type = cur
            .and_then(|i| self.tokens.get(i + 1))
            .map_or(TokenType::SENTINEL, |t| t.token_type);
        let index = usize::try_from(self.index - 1).ok();
        let prev = index.and_then(|index| self.tokens.get(index));
        match prev {
            Some(prev) if !prev.comments.is_empty() => {
                self.prev_comments = prev.comments.clone();
            }
            _ if !self.prev_comments.is_empty() => self.prev_comments.clear(),
            _ => {}
        }
    }

    pub fn advance(&mut self) {
        self.advance_by(1);
    }

    /// Hands the comments of the token just read on to the current one.
    pub(crate) fn comments_to_current(&mut self) {
        let Ok(at) = usize::try_from(self.index) else {
            return;
        };
        let comments = std::mem::take(&mut self.prev_comments);
        if let Some([prev, curr]) = self.tokens.get_mut(at.wrapping_sub(1)..=at) {
            prev.comments.clear();
            curr.comments.splice(0..0, comments);
        }
    }

    pub(crate) fn has_next_chunk(&self) -> bool {
        self.chunk_index < self.chunks.len()
    }

    // py: parser.py::Parser._advance_chunk
    pub(crate) fn advance_chunk(&mut self) {
        self.index = -1;
        self.joins_ahead.clear();
        self.last_then.take();
        // Keep the previous chunk: the batch end may look back at it.
        if self.chunk_index > 0 {
            self.chunks[self.chunk_index - 1] = std::mem::take(&mut self.tokens);
        }
        self.tokens = std::mem::take(&mut self.chunks[self.chunk_index]);
        self.chunk_index += 1;
        self.advance();
    }

    // py: parser.py::Parser._retreat
    pub fn retreat(&mut self, index: isize) {
        if index != self.index {
            self.advance_by(index - self.index);
        }
    }

    /// Whether the statement has a `THEN` at `index` or later.
    pub(crate) fn then_ahead(&self) -> bool {
        let last = self.last_then.get_or_init(|| {
            let mut tokens = self.tokens.iter();
            let found = tokens.rposition(|token| token.token_type == TokenType::THEN);
            found.map_or(-1, |at| at as isize)
        });
        *last >= self.index
    }

    // py: parser.py::Parser._add_comments
    pub fn add_comments(&mut self, expression: Option<NodeId>) {
        if let Some(expression) = expression
            && !self.prev_comments.is_empty()
        {
            let comments = std::mem::take(&mut self.prev_comments);
            self.ast.add_comments(expression, &comments, false);
        }
    }

    // py: parser.py::Parser._match
    pub fn match_(&mut self, token_type: TokenType) -> bool {
        self.match_expr(token_type, None)
    }

    pub fn match_expr(&mut self, token_type: TokenType, expression: Option<NodeId>) -> bool {
        if self.curr_type() == token_type {
            self.advance();
            self.add_comments(expression);
            return true;
        }
        false
    }

    pub fn peek(&self, token_type: TokenType) -> bool {
        self.curr_type() == token_type
    }

    // py: parser.py::Parser._match_set
    pub fn match_set(&mut self, types: &TokenSet) -> bool {
        let matched = types.contains(self.curr_type());
        if matched {
            self.advance();
        }
        matched
    }

    pub fn match_any(&mut self, types: &[TokenType]) -> bool {
        let matched = types.contains(&self.curr_type());
        if matched {
            self.advance();
        }
        matched
    }

    // py: parser.py::Parser._match_pair
    pub fn match_pair(&mut self, a: TokenType, b: TokenType) -> bool {
        let matched = self.peek_pair(a, b);
        if matched {
            self.advance_by(2);
        }
        matched
    }

    pub fn peek_pair(&self, a: TokenType, b: TokenType) -> bool {
        self.curr_type() == a && self.next_type() == b
    }

    fn curr_matches_text(&self) -> bool {
        !self
            .flags
            .text_match_excluded_tokens
            .contains(self.curr_type())
    }

    pub fn peek_texts(&self, texts: &[&str]) -> bool {
        self.curr_matches_text() && texts.iter().any(|text| upper_is(&self.curr().text, text))
    }

    // py: parser.py::Parser._match_texts
    pub fn match_texts(&mut self, texts: &[&str]) -> bool {
        let matched = self.peek_texts(texts);
        if matched {
            self.advance();
        }
        matched
    }

    pub fn peek_text_seq(&mut self, texts: &[&str]) -> bool {
        let index = self.index;
        let matched = self.step_over(texts);
        self.retreat(index);
        matched
    }

    fn step_over(&mut self, texts: &[&str]) -> bool {
        let index = self.index;
        for text in texts {
            if self.curr_matches_text() && upper_is(&self.curr().text, text) {
                self.advance();
            } else {
                self.retreat(index);
                return false;
            }
        }
        true
    }

    // py: parser.py::Parser._match_text_seq
    pub fn match_text_seq(&mut self, texts: &[&str]) -> bool {
        let index = self.index;
        if !self.step_over(texts) {
            return false;
        }
        if texts.len() > 1 {
            let matched = index.max(0) as usize..self.index.max(0) as usize;
            let comments: Vec<String> = self.tokens[matched.clone()]
                .iter()
                .flat_map(|token| token.comments.iter().cloned())
                .collect();
            if !comments.is_empty() {
                for token in &mut self.tokens[matched.clone()] {
                    token.comments.clear();
                }
                if let Some(last) = matched.last() {
                    self.tokens[last].comments = comments.clone();
                }
                self.prev_comments = comments;
            }
        }
        true
    }

    // py: parser.py::Parser._is_connected
    pub fn is_connected(&self) -> bool {
        let (prev, curr) = (self.prev(), self.curr());
        prev.token_type != TokenType::SENTINEL
            && curr.token_type != TokenType::SENTINEL
            && prev.end + 1 == curr.start
    }

    /// The text between two character positions. Only the piece is measured, not what precedes it.
    pub(crate) fn sql_between(&self, start: usize, end: usize) -> &str {
        let offsets = self.char_offsets.get_or_init(|| {
            let starts = self.sql.char_indices().map(|(at, _)| at);
            starts.step_by(STRIDE).collect()
        });
        let byte = |index: usize| {
            let Some(&from) = offsets.get(index / STRIDE) else {
                return self.sql.len();
            };
            let found = self.sql[from..].char_indices().nth(index % STRIDE);
            found.map_or(self.sql.len(), |(at, _)| from + at)
        };
        &self.sql[byte(start)..byte(end.max(start))]
    }

    // py: parser.py::Parser._find_sql
    pub fn find_sql(&self, start: &Token, end: &Token) -> String {
        self.sql_between(start.start, end.end + 1).to_owned()
    }

    /// Highlights a span, passing `highlight_sql` only the text around it.
    fn highlight(&self, start: usize, end: usize) -> Result<Highlight, HighlightError> {
        let context = self.options.error_message_context;
        // A negative context shows the whole string.
        let (from, to) = match usize::try_from(context) {
            Ok(context) => (
                start.saturating_sub(context),
                end.max(start).saturating_add(1).saturating_add(context),
            ),
            Err(_) => (0, usize::MAX),
        };
        let positions = [((start - from) as i64, end as i64 - from as i64)];
        highlight_sql(self.sql_between(from, to), &positions, context)
    }

    // py: parser.py::Parser._make_error
    fn make_error(&self, message: &str, token: Option<&Token>) -> SqlglotError {
        let token = [token, Some(self.curr()), Some(self.prev())]
            .into_iter()
            .flatten()
            .find(|token| token.token_type != TokenType::SENTINEL);
        let (start, end, line, col) = token.map_or((0, 0, 1, 1), |token| {
            (token.start, token.end, token.line, token.col)
        });
        let highlight = match self.highlight(start, end) {
            Ok(highlight) => highlight,
            Err(error) => return SqlglotError::Value(error.to_string()),
        };
        let formatted = format!(
            "{message}. Line {line}, Col: {col}.\n  {}",
            highlight.formatted_sql
        );
        let detail = ErrorDetail {
            description: Some(message.to_owned()),
            line: Some(line as i64),
            col: Some(col as i64),
            start_context: Some(highlight.start_context),
            highlight: Some(highlight.highlight),
            end_context: Some(highlight.end_context),
            into_expression: None,
        };
        SqlglotError::Parse(ParseError::new(&formatted, detail))
    }

    // py: parser.py::Parser.raise_error
    pub fn raise_error(&mut self, message: &str) -> Res<()> {
        self.raise_at(message, None)
    }

    pub fn raise_at(&mut self, message: &str, token: Option<&Token>) -> Res<()> {
        match self.make_error(message, token) {
            SqlglotError::Parse(error) if self.options.error_level != ErrorLevel::Immediate => {
                self.errors.push(error);
                Ok(())
            }
            error => Err(error),
        }
    }

    /// The errors collected so far.
    pub fn errors(&self) -> &[ParseError] {
        &self.errors
    }

    // py: parser.py::Parser.validate_expression
    pub fn validate_expression(&mut self, id: NodeId, args_len: Option<usize>) -> Res<NodeId> {
        // Some functions copy their arguments while the parser returns from them.
        if self.ast.over_limit() {
            return Err(self.make_error(crate::errors::BUDGET, None));
        }
        if self.options.max_nodes > -1 {
            self.node_count += 1;
            if self.node_count > self.options.max_nodes {
                let message = format!(
                    "Maximum number of AST nodes ({}) exceeded",
                    self.options.max_nodes
                );
                self.raise_error(&message)?;
            }
        }
        if self.options.error_level != ErrorLevel::Ignore
            && self.ast.has_error_messages(id, args_len)
        {
            for message in self.ast.error_messages(id, args_len) {
                self.raise_error(&message)?;
            }
        }
        Ok(id)
    }

    // py: parser.py::Parser._try_parse
    /// Runs `parse`, and retreats if `retreat` is set or `ok` rejects the result.
    pub fn try_parse<T: Default>(
        &mut self,
        retreat: bool,
        ok: impl Fn(&T) -> bool,
        parse: impl FnOnce(&mut Self) -> Res<T>,
    ) -> Res<T> {
        let (index, chunk) = (self.index, self.chunk_index);
        let error_level = self.options.error_level;
        self.options.error_level = ErrorLevel::Immediate;
        let result = match parse(self) {
            Err(SqlglotError::Parse(error)) if !error.is_recursion() => Ok(T::default()),
            result => result,
        };
        if retreat || !result.as_ref().is_ok_and(&ok) {
            // A block in the attempt may have moved to later chunks: put them back.
            while self.chunk_index > chunk {
                self.chunks[self.chunk_index - 1] = std::mem::take(&mut self.tokens);
                self.chunk_index -= 1;
                self.tokens = std::mem::take(&mut self.chunks[self.chunk_index - 1]);
                self.advance_by(index - self.index);
            }
            self.retreat(index);
        }
        self.options.error_level = error_level;
        result
    }

    // py: parser.py::Parser.expression
    pub fn expression<const N: usize>(
        &mut self,
        kind: Kind,
        mut args: [(&'static str, Value); N],
    ) -> Res<NodeId> {
        self.expression_from_slice(kind, &mut args)
    }

    #[inline(never)]
    pub(crate) fn expression_from_slice(
        &mut self,
        kind: Kind,
        args: &mut [(&'static str, Value)],
    ) -> Res<NodeId> {
        let id = self.ast.create_from_slice(kind, args);
        self.finish(id, Vec::new())
    }

    /// Completes a node: attaches comments and validates it.
    pub fn finish(&mut self, id: NodeId, comments: Vec<String>) -> Res<NodeId> {
        if comments.is_empty() {
            self.add_comments(Some(id));
        } else {
            self.ast.add_comments(id, &comments, false);
        }
        if self.ast[id].kind.info().is_primitive {
            return Ok(id);
        }
        self.validate_expression(id, None)
    }

    /// Like `finish`, also taking the token's positions.
    pub fn finish_at(&mut self, id: NodeId, token: &Token, comments: Vec<String>) -> Res<NodeId> {
        self.update_positions(id, token);
        self.finish(id, comments)
    }

    pub fn update_positions(&mut self, id: NodeId, token: &Token) {
        self.update_positions_raw(id, token.line, token.col, token.start, token.end);
    }

    pub(crate) fn update_positions_raw(
        &mut self,
        id: NodeId,
        line: usize,
        col: usize,
        start: usize,
        end: usize,
    ) {
        let positions = [line, col, start, end];
        self.ast
            .update_positions(id, positions.map(|position| Some(position as i64)));
    }

    #[inline]
    pub(crate) fn nested<T>(&mut self, parse: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        if self.depth >= MAX_DEPTH {
            return Err(self.recursion_error());
        }
        // Every way the parser recurses passes here.
        if self.steps > self.budget || self.ast.over_limit() {
            return Err(self.make_error(crate::errors::BUDGET, None));
        }
        if cfg!(debug_assertions) || self.depth & 15 == 0 {
            return self.nested_grow(parse);
        }
        self.depth += 1;
        let result = parse(self);
        self.depth -= 1;
        result
    }

    #[cold]
    fn nested_grow<T>(&mut self, parse: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        ferrosql_base::helper::maybe_grow(|| {
            self.depth += 1;
            let result = parse(self);
            self.depth -= 1;
            result
        })
    }

    // py: parser.py::Parser._parse
    /// The error for exceeding the recursion limit.
    pub fn recursion_error(&mut self) -> SqlglotError {
        self.make_error(crate::errors::RECURSION, None)
    }

    pub(crate) fn parser_entry(
        &self,
        entry: Option<Entry<ParserClass>>,
        table: Table,
        key: Key,
    ) -> Res<Option<ParseFn>> {
        match entry {
            None | Some(Entry::Null) => Ok(None),
            Some(_) => ported(entry, table, key, |port| (port.parser)(table, key)).map(Some),
        }
    }

    // py: parser.py::Parser.parse
    pub fn parse(
        self,
        raw_tokens: Vec<Token>,
        sql: &str,
    ) -> Result<(Ast, Vec<Option<NodeId>>), SqlglotError> {
        self.parse_with_flags(raw_tokens, sql, 0)
    }

    pub(crate) fn parse_with_flags(
        mut self,
        raw_tokens: Vec<Token>,
        sql: &str,
        token_flags: u8,
    ) -> Result<(Ast, Vec<Option<NodeId>>), SqlglotError> {
        self.reach("parse");
        self.token_flags = token_flags;
        self.run(Self::parse_statement, raw_tokens, sql)
    }

    // py: parser.py::Parser.parse_into
    pub fn parse_into(
        self,
        kind: Kind,
        raw_tokens: Vec<Token>,
        sql: &str,
    ) -> Result<(Ast, Vec<Option<NodeId>>), SqlglotError> {
        self.parse_into_with_flags(kind, raw_tokens, sql, 0)
    }

    pub(crate) fn parse_into_with_flags(
        mut self,
        kind: Kind,
        raw_tokens: Vec<Token>,
        sql: &str,
        token_flags: u8,
    ) -> Result<(Ast, Vec<Option<NodeId>>), SqlglotError> {
        self.reach("parse_into");
        self.token_flags = token_flags;
        let key = Key::Kind(kind);
        let entry = self.class.entry(|flags| flags.expression_parsers, &kind);
        let Some(parse) = self.parser_entry(entry, Table::Expression, key)? else {
            return Err(SqlglotError::Value(format!(
                "No parser registered for {}",
                kind.info().name
            )));
        };
        let result = self.run(parse, raw_tokens, sql);
        result.map_err(|error| into_error(kind, sql, error))
    }

    // py: parser.py::Parser.check_errors
    pub(crate) fn check_errors(&mut self) -> Res<()> {
        if self.options.error_level == ErrorLevel::Warn {
            for error in &self.errors {
                crate::log::log(crate::log::Source::ParserError, error.to_string());
            }
        }
        if self.options.error_level == ErrorLevel::Raise && !self.errors.is_empty() {
            return Err(SqlglotError::Parse(ParseError::with_errors(
                &concat_messages(&self.errors, self.options.max_errors),
                merge_errors(&self.errors).into_iter().cloned().collect(),
            )));
        }
        Ok(())
    }

    pub(crate) fn is_tsql(&self) -> bool {
        matches!(self.dialect.data.name, "tsql" | "fabric")
    }

    /// Whether nothing of the statement is left: the tokens end, or in a T-SQL script the next
    /// statement starts.
    pub(crate) fn at_end(&self) -> bool {
        !self.has_curr() || self.script && self.may_follow()
    }

    /// Whether the current word of a T-SQL script starts a statement or labels one, so names
    /// nothing.
    #[inline]
    pub(crate) fn reserved(&self) -> bool {
        self.script
            && usize::try_from(self.index).is_ok_and(|at| {
                crate::parsers::tsql::starter(&self.tokens, at).is_some()
                    || crate::parsers::tsql::labels(&self.tokens, at)
            })
    }

    /// Whether a statement may start here: after another of its chunk only as a T-SQL statement's
    /// word says it does.
    pub(crate) fn may_follow(&self) -> bool {
        !self.script
            || self.index <= 0
            // Nothing follows a bare `SELECT`: `SELECT SELECT 1` is no T-SQL
            || self.prev().token_type != TokenType::SELECT
                && crate::parsers::tsql::follows(&self.tokens, self.index as usize)
                // A `BEGIN` which ends the script after a statement opens nothing: `SELECT begin`
                && (self.curr_type() != TokenType::BEGIN || self.has_next() || self.has_next_chunk())
    }

    /// The whole of a T-SQL script which cannot be read, as one `Command`.
    pub(crate) fn parse_as_written(
        mut self,
        tokens: &[Token],
        sql: &str,
    ) -> Option<(Ast, Vec<Option<NodeId>>)> {
        // not the tokens `statements()` puts before a piece, which are on no line
        let first = tokens.iter().find(|token| token.line > 0)?;
        let last = tokens.last()?;
        self.sql = sql.to_owned();
        self.char_offsets = OnceCell::new();
        let text = self.sql_between(first.start, last.end + 1).to_owned();
        let size = first.text.chars().count();
        let split = text
            .char_indices()
            .nth(size)
            .map_or(text.len(), |(at, _)| at);
        let (this, expression) = text.split_at(split);
        let command = make!(self.ast, Kind::Command, this, expression);
        Some((self.ast, vec![Some(command)]))
    }

    /// The `BEGIN` of a plain block: T-SQL's `BEGIN TRY`, `BEGIN CATCH` and `BEGIN TRAN` are
    /// statements.
    pub(crate) fn match_block_begin(&mut self) -> bool {
        let tried = self.is_tsql()
            && self
                .tokens
                .get((self.index + 1) as usize)
                .is_some_and(|next| {
                    let next = crate::parsers::tsql::keyword(next);
                    ["TRY", "CATCH"]
                        .iter()
                        .chain(crate::parsers::tsql::NOT_BLOCKS)
                        .any(|word| next.eq_ignore_ascii_case(word.as_bytes()))
                });
        !tried && self.match_(TokenType::BEGIN)
    }

    // py: parser.py::Parser._parse_batch_end
    pub(crate) fn parse_batch_end_base(&mut self) -> Res<NodeId> {
        self.reach("_parse_batch_end");
        Ok(make!(self.ast, Kind::EndStatement))
    }

    // py: parser.py::Parser._parse_batch_statements
    pub(crate) fn parse_batch_statements_base(
        &mut self,
        parse_method: ParseFn,
        sep_first_statement: bool,
    ) -> Res<Vec<Option<NodeId>>> {
        self.reach("_parse_batch_statements");
        let mut expressions = Vec::with_capacity(
            self.chunks
                .len()
                .saturating_sub(self.chunk_index)
                .saturating_add(usize::from(sep_first_statement)),
        );
        if sep_first_statement {
            // In T-SQL a `BEGIN` after the one already matched opens a block of its own
            if !(self.is_tsql() && self.index > 0 && self.prev().token_type == TokenType::BEGIN) {
                self.match_block_begin();
            }
            // In T-SQL the first statement may start the next chunk.
            if self.has_curr() || !self.is_tsql() || !self.has_next_chunk() {
                expressions.push(parse_method(self)?);
                // The next chunk must not swallow what is left of this one.
                if self.is_tsql() && !self.script && self.has_curr() && self.has_next_chunk() {
                    self.raise_error("Invalid expression / Unexpected token")?;
                    self.check_errors()?;
                }
            }
        }
        self.parse_remaining_chunks(parse_method, sep_first_statement, &mut expressions)?;
        Ok(expressions)
    }

    fn parse_remaining_chunks(
        &mut self,
        parse_method: ParseFn,
        sep_first_statement: bool,
        expressions: &mut Vec<Option<NodeId>>,
    ) -> Res<()> {
        loop {
            // A T-SQL chunk may hold further statements
            if self.script && self.has_curr() {
                if !self.may_follow() {
                    self.raise_error("Invalid expression / Unexpected token")?;
                    self.check_errors()?;
                }
            } else if self.chunk_index < self.chunks.len() {
                self.advance_chunk();
            } else {
                return Ok(());
            }
            if self.peek(TokenType::ELSE) {
                // At the top level the rest of the script would be dropped; a BigQuery script
                // keeps it as written.
                if !sep_first_statement {
                    if self.dialect.data.name == "bigquery" {
                        let start = self.curr().clone();
                        self.advance();
                        expressions.push(Some(self.parse_as_command(&start)?));
                        continue;
                    }
                    self.raise_error("Invalid expression / Unexpected token")?;
                    self.check_errors()?;
                }
                return Ok(());
            }
            let index = (self.chunk_index, self.index);
            // `GO` ends the body of a T-SQL module
            if sep_first_statement && self.script && self.peek_go() {
                return Ok(());
            }
            let ends = self.script && sep_first_statement || !self.has_next();
            if !expressions.is_empty()
                && ends
                && !self.peek_end_conversation()
                && self.match_(TokenType::END)
            {
                expressions.push(Some(self.parse_batch_end()?));
                continue;
            }
            expressions.push(parse_method(self)?);
            // A T-SQL `IF` body may hold its own `ELSE`
            if sep_first_statement && self.is_tsql() && self.peek(TokenType::ELSE) {
                return Ok(());
            }
            if self.index < self.tokens.len() as isize
                && (!self.script || index == (self.chunk_index, self.index))
            {
                self.raise_error("Invalid expression / Unexpected token")?;
                self.check_errors()?;
                // A script which does not move on would not end
                if self.script {
                    return Ok(());
                }
            }
            self.check_errors()?;
        }
    }

    fn peek_go(&self) -> bool {
        usize::try_from(self.index)
            .is_ok_and(|at| crate::parsers::tsql::starter(&self.tokens, at) == Some("GO"))
    }

    // py: parser.py::Parser._parse
    fn run(
        mut self,
        parse_method: ParseFn,
        mut raw_tokens: Vec<Token>,
        sql: &str,
    ) -> Result<(Ast, Vec<Option<NodeId>>), SqlglotError> {
        self.sql = sql.to_owned();
        self.char_offsets = OnceCell::new();
        let total = raw_tokens.len();
        // Nearly every token becomes at most one node
        self.ast.reserve(total);
        self.budget = BASE_BUDGET.saturating_add(total.saturating_mul(BUDGET_PER_TOKEN));
        // Past this, copies are empty and the parse fails.
        let nodes = total.saturating_mul(NODES_PER_TOKEN);
        self.ast
            .set_limit(nodes.saturating_add(BASE_BUDGET + COPIED_NODES));
        let splits =
            |token: &Token| matches!(token.token_type, TokenType::SEMICOLON | TokenType::UESCAPE);
        // T-SQL statements need no `;`. A plain query could only hold one for each
        self.script = self.is_tsql() && !crate::dialects::is_plain_query(&raw_tokens);
        if self.script {
            crate::parsers::tsql::mark_update_functions(&mut raw_tokens);
        }
        let expected = match self.script {
            true => destructive_keywords(&raw_tokens),
            false => Vec::new(),
        };
        let (kept, heads) = match self.script {
            true => crate::parsers::tsql::modules(&raw_tokens),
            false => Default::default(),
        };
        let flags_valid = self.token_flags & crate::tokenizer_core::TOKEN_FLAG_VALID != 0;
        if !flags_valid || self.token_flags & crate::tokenizer_core::TOKEN_FLAG_HAS_COMMENTS != 0 {
            keep_query_comments(&mut raw_tokens);
        }
        // PostgreSQL and its kin read these words as they wrote them
        let value_words = !matches!(
            self.dialect.data.name,
            "postgres" | "datafusion" | "redshift" | "materialize" | "risingwave"
        ) && raw_tokens.iter().any(|token| {
            // read once, as bytes: this runs for every token of every query
            let text = token.text.as_bytes();
            // none is shorter than `user` or starts otherwise
            text.len() >= 4
                && matches!(text[0] | 32, b'c' | b'd' | b'l' | b's' | b'u')
                && crate::ast::VALUE_WORDS
                    .iter()
                    .any(|word| text.eq_ignore_ascii_case(word.as_bytes()))
        });
        // Most inputs are a single statement (optionally ending in a bare `;`), so reuse `raw_tokens` in place.
        let has_semi_or_uescape = !flags_valid
            || self.token_flags & crate::tokenizer_core::TOKEN_FLAG_HAS_SEMI_OR_UESCAPE != 0;
        let trailing_bare_semi = has_semi_or_uescape
            && raw_tokens
                .last()
                .is_some_and(|t| t.token_type == TokenType::SEMICOLON && t.comments.is_empty());
        let single_stmt = !self.script
            && (!has_semi_or_uescape
                || !raw_tokens[..raw_tokens.len() - usize::from(trailing_bare_semi)]
                    .iter()
                    .any(splits));
        let statements = if single_stmt && self.tables.default_batch_statements {
            if trailing_bare_semi {
                raw_tokens.pop();
            }
            self.tokens = raw_tokens;
            self.index = -1;
            self.advance();
            (|| -> Res<Vec<Option<NodeId>>> {
                if self.peek(TokenType::ELSE) {
                    if self.dialect.data.name == "bigquery" {
                        let start = self.curr().clone();
                        self.advance();
                        return Ok(vec![Some(self.parse_as_command(&start)?)]);
                    }
                    self.raise_error("Invalid expression / Unexpected token")?;
                    self.check_errors()?;
                    return Ok(Vec::new());
                }
                let statement = parse_method(&mut self)?;
                if self.index < self.tokens.len() as isize {
                    self.raise_error("Invalid expression / Unexpected token")?;
                }
                self.check_errors()?;
                if self.chunks.is_empty() {
                    return Ok(vec![statement]);
                }
                let mut statements = vec![statement];
                self.parse_remaining_chunks(parse_method, false, &mut statements)?;
                Ok(statements)
            })()
        } else {
            let (mut chunks, raw_tokens) = match !single_stmt {
                true => (vec![Vec::new()], raw_tokens),
                false => {
                    if trailing_bare_semi {
                        raw_tokens.pop();
                    }
                    (vec![raw_tokens], Vec::new())
                }
            };
            let mut tokens = raw_tokens.into_iter().enumerate().peekable();
            while let Some((i, mut token)) = tokens.next() {
                if heads.binary_search(&i).is_ok() {
                    chunks.push(Vec::new());
                }
                let last = chunks.len() - 1;
                // `kept` is in order, as the tokens are
                if token.token_type == TokenType::SEMICOLON
                    && kept
                        .get(kept.partition_point(|module| module.end <= i))
                        .is_none_or(|module| i < module.start)
                {
                    if !token.comments.is_empty() {
                        chunks.push(vec![token]);
                    }
                    if i + 1 < total {
                        chunks.push(Vec::new());
                    }
                } else if token.token_type == TokenType::UESCAPE && !chunks[last].is_empty() {
                    // One identifier covers the whole clause, including its comments
                    if let Some(identifier) = chunks[last].pop() {
                        let mut comments = identifier.comments;
                        comments.append(&mut token.comments);
                        while let Some((_, next)) =
                            tokens.next_if(|(_, next)| next.token_type == TokenType::UESCAPE)
                        {
                            token = next;
                            comments.append(&mut token.comments);
                        }
                        chunks[last].push(Token {
                            token_type: TokenType::IDENTIFIER,
                            text: identifier.text,
                            start: identifier.start,
                            comments,
                            ..token
                        });
                    }
                } else {
                    chunks[last].push(token);
                }
            }
            self.chunks = chunks;
            self.parse_batch_statements(parse_method, false)
        };
        let statements = self.unported.finish("Parser", statements)?;
        if let Some(word) = unseen(&self.ast, expected, &statements) {
            self.raise_error(&format!("{word} was not parsed as a statement"))?;
            self.check_errors()?;
        }
        self.ast.set_limit(0);
        if value_words {
            self.note_value_words(&statements);
        }
        Ok((self.ast, statements))
    }
}

/// The keyword of each destructive statement that T-SQL `tokens` start.
pub(crate) fn destructive_keywords(tokens: &[Token]) -> Vec<&'static str> {
    let mut expected = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        if matches!(token.token_type, TokenType::STRING | TokenType::IDENTIFIER) {
            continue;
        }
        let text = token.text.as_str();
        let candidate = text.eq_ignore_ascii_case("DELETE")
            || text.eq_ignore_ascii_case("DROP")
            || text.eq_ignore_ascii_case("TRUNCATE")
            || text.eq_ignore_ascii_case("ALTER")
            || text.eq_ignore_ascii_case("MERGE");
        if candidate && let Some(word) = crate::parsers::tsql::destructive(tokens, i) {
            expected.push(word);
        }
    }
    expected
}

/// The first of these keywords which is not in the trees, as its node or as the `Command` it names.
pub(crate) fn unseen(
    ast: &Ast,
    expected: Vec<&'static str>,
    roots: &[Option<NodeId>],
) -> Option<&'static str> {
    if expected.is_empty() {
        return None;
    }
    let slot = |word: &str| {
        ["DELETE", "DROP", "TRUNCATE", "ALTER", "MERGE"]
            .iter()
            .position(|keyword| keyword.eq_ignore_ascii_case(word))
    };
    // counted, as a script may hold many of each
    let mut counts = [0_usize; 5];
    for id in roots.iter().flatten().flat_map(|&root| ast.dfs(root)) {
        let found = match ast[id].kind {
            Kind::Delete => "DELETE",
            Kind::Drop | Kind::DropPartition => "DROP",
            Kind::AlterColumn if ast.get(id, "drop").truthy() => "DROP",
            Kind::TruncateTable => "TRUNCATE",
            Kind::Alter => "ALTER",
            Kind::Merge => "MERGE",
            // `ALTER PROCEDURE` stands for no `ALTER TABLE`
            Kind::Command => match ast.text(id, "this") {
                word if word.eq_ignore_ascii_case("ALTER")
                    && !after_comments(ast.text(id, "expression"))
                        .get(..5)
                        .is_some_and(|next| next.eq_ignore_ascii_case("TABLE")) =>
                {
                    continue;
                }
                word => word,
            },
            _ => continue,
        };
        if let Some(at) = slot(found) {
            counts[at] += 1;
        }
    }
    expected.into_iter().find(|word| {
        slot(word).is_some_and(|at| {
            let missing = counts[at] == 0;
            counts[at] = counts[at].saturating_sub(1);
            missing
        })
    })
}

/// `sql` from its first word on.
fn after_comments(mut sql: &str) -> &str {
    loop {
        sql = sql.trim_start();
        let rest = match sql.get(..2) {
            Some("/*") => sql.split_once("*/"),
            Some("--") => sql.split_once('\n'),
            _ => None,
        };
        let Some((_, rest)) = rest else {
            return sql;
        };
        sql = rest;
    }
}

/// The `(` which hold a `UNION`, `INTERSECT` or `EXCEPT` of their own.
fn set_operation_parens(tokens: &[Token]) -> Vec<bool> {
    let mut holds = vec![false; tokens.len()];
    let mut open = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        match token.token_type {
            TokenType::L_PAREN => open.push(i),
            TokenType::R_PAREN => drop(open.pop()),
            TokenType::UNION | TokenType::INTERSECT | TokenType::EXCEPT => {
                if let Some(&at) = open.last() {
                    holds[at] = true;
                }
            }
            _ => {}
        }
    }
    holds
}

/// A comment on the `(` of a CTE, `IN`, `EXISTS`, `ARRAY`, `WITH` or set operation query is lost or moves
/// again on the next pass: it goes to the query's first word (docs/fixes.md).
fn keep_query_comments(tokens: &mut [Token]) {
    let mut set_operations = None;
    for i in 1..tokens.len() {
        if tokens[i - 1].token_type != TokenType::L_PAREN || tokens[i - 1].comments.is_empty() {
            continue;
        }
        // `None`: the `(` starts the statement
        let before = i.checked_sub(2).map(|at| &tokens[at]);
        let opens = match tokens[i].token_type {
            TokenType::WITH => before.is_some(),
            TokenType::SELECT => {
                before.is_none_or(|before| {
                    matches!(
                        before.token_type,
                        TokenType::ALIAS
                            | TokenType::IN
                            | TokenType::EXISTS
                            | TokenType::ALL
                            | TokenType::UNION
                            | TokenType::EXCEPT
                            | TokenType::INTERSECT
                            | TokenType::SEMICOLON
                    ) || ["ARRAY", "MATERIALIZED"]
                        .iter()
                        .any(|word| before.text.eq_ignore_ascii_case(word))
                }) || set_operations.get_or_insert_with(|| set_operation_parens(tokens))[i - 1]
            }
            _ => false,
        };
        if opens {
            let mut comments = std::mem::take(&mut tokens[i - 1].comments);
            comments.append(&mut tokens[i].comments);
            tokens[i].comments = comments;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The window handed to `highlight_sql` must change nothing, whatever the characters.
    #[test]
    fn highlight_of_a_window_equals_highlight_of_the_whole_text() {
        let sql = "SELECT 'é€😀' AS ü, b\n".repeat(20);
        let len = sql.chars().count();
        let dialect = Dialect::get_or_raise("").unwrap();
        for context in [-300, -3, 0, 1, 7, 100, i64::MAX] {
            let options = ParserOptions {
                error_message_context: context,
                ..ParserOptions::default()
            };
            let mut parser = Parser::new(dialect.clone(), options).unwrap();
            parser.sql = sql.clone();
            for start in (0..len + 70).step_by(3) {
                for end in [start, start + 1, start + 65, len.saturating_sub(1)] {
                    let whole = highlight_sql(&sql, &[(start as i64, end as i64)], context);
                    assert_eq!(
                        parser.highlight(start, end),
                        whole,
                        "{context} {start} {end}"
                    );
                    let text: String = sql
                        .chars()
                        .skip(start)
                        .take((end + 1).saturating_sub(start))
                        .collect();
                    assert_eq!(parser.sql_between(start, end + 1), text);
                }
            }
        }
    }
}
