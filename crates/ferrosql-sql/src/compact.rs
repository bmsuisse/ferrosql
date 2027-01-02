//! A second, much shorter way through parsing and writing for ordinary queries: borrowed tokens,
//! a tree of 20-byte nodes and one output buffer.
//!
//! It knows a small grammar and answers `None` for everything else, which then takes the normal
//! way. What it writes comes from [`Compact::new`], which asks the normal way how the two
//! dialects write each construct, and leaves out those it changes in a way not described here.

use std::cell::Cell;
use std::sync::OnceLock;

use crate::ast::Kind;
use crate::dialects::Dialect;
use crate::generator::GeneratorOptions;
use crate::parser::ParserOptions;

/// Words that are more than a name somewhere, which a test in `ferrosql-core` finds.
const SPOKEN: &str = include_str!("compact_words.txt");

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum T {
    Name,
    Quoted,
    Number,
    String,
    Open,
    Close,
    Comma,
    Dot,
    Star,
    Plus,
    Minus,
    Slash,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Semi,
    End,
    // Keywords
    And,
    As,
    Asc,
    Between,
    By,
    Case,
    Cast,
    Cross,
    Desc,
    Distinct,
    Else,
    CaseEnd,
    Exists,
    All,
    False,
    For,
    From,
    Group,
    Having,
    In,
    Inner,
    Interval,
    Is,
    Join,
    Left,
    Like,
    Limit,
    Not,
    Null,
    Nulls,
    Offset,
    On,
    Or,
    Order,
    Outer,
    Right,
    Full,
    Select,
    Then,
    True,
    Union,
    When,
    Where,
    With,
    // With an index in `Token::at`
    Side,
    Type,
    Function,
    Unit,
    /// Not known here.
    Other,
}

const KEYWORDS: &[(&str, T)] = &[
    ("ALL", T::All),
    ("AND", T::And),
    ("AS", T::As),
    ("ASC", T::Asc),
    ("BETWEEN", T::Between),
    ("BY", T::By),
    ("CASE", T::Case),
    ("CAST", T::Cast),
    ("CROSS", T::Cross),
    ("DESC", T::Desc),
    ("DISTINCT", T::Distinct),
    ("ELSE", T::Else),
    ("END", T::CaseEnd),
    ("EXISTS", T::Exists),
    ("FALSE", T::False),
    ("FOR", T::For),
    ("FROM", T::From),
    ("GROUP", T::Group),
    ("HAVING", T::Having),
    ("IN", T::In),
    ("INNER", T::Inner),
    ("INTERVAL", T::Interval),
    ("IS", T::Is),
    ("JOIN", T::Join),
    ("LEFT", T::Left),
    ("LIKE", T::Like),
    ("LIMIT", T::Limit),
    ("NOT", T::Not),
    ("NULL", T::Null),
    ("OFFSET", T::Offset),
    ("ON", T::On),
    ("OR", T::Or),
    ("ORDER", T::Order),
    ("OUTER", T::Outer),
    ("RIGHT", T::Right),
    ("FULL", T::Full),
    ("SELECT", T::Select),
    ("THEN", T::Then),
    ("TRUE", T::True),
    ("UNION", T::Union),
    ("WHEN", T::When),
    ("WHERE", T::Where),
    ("WITH", T::With),
];
const TYPES: &[&str] = &[
    "DATE",
    "INT",
    "INTEGER",
    "BIGINT",
    "SMALLINT",
    "DOUBLE",
    "FLOAT",
    "VARCHAR",
    "TEXT",
    "STRING",
    "BOOLEAN",
    "TIMESTAMP",
    "DECIMAL",
    "TINYINT",
    "BOOL",
    "REAL",
    "NUMERIC",
];
const SIDES: &[&str] = &["FIRST", "LAST"];
const UNITS: &[&str] = &["YEAR", "MONTH", "DAY", "HOUR", "MINUTE", "SECOND"];
const FUNCTIONS: &[&str] = &[
    "COUNT",
    "SUM",
    "MIN",
    "MAX",
    "AVG",
    "COALESCE",
    "ABS",
    "UPPER",
    "LOWER",
    "SUBSTRING",
    "NULLIF",
    "ROUND",
    "LENGTH",
    "TRIM",
    "FLOOR",
    "CEIL",
    "SQRT",
    "EXTRACT",
    "STDDEV_SAMP",
    "STDDEV_POP",
    "STDDEV",
    "VARIANCE",
    "VAR_SAMP",
    "VAR_POP",
    "CEILING",
    "EXP",
    "LN",
    "POWER",
    "POW",
    "SIGN",
    "MOD",
    "GREATEST",
    "LEAST",
    "IFNULL",
    "NVL",
    "CONCAT",
];
/// Constructs that both dialects write alike, or that are not known here.
const SAME: [&str; 8] = [
    "SELECT SUM(a) / SUM(b), a / 7.0, a / b FROM t",
    "WITH x(y, z) AS (SELECT a, b FROM t) SELECT a FROM t AS x(y)",
    "SELECT a - INTERVAL '1' DAY FROM t",
    "SELECT EXTRACT(YEAR FROM a) FROM t",
    "SELECT SUBSTRING(a, 1, 2) FROM t",
    "SELECT SUBSTRING(a, 1) FROM t",
    "SELECT CAST(a AS DECIMAL(1, 2)), CAST(a AS DECIMAL(1)) FROM t",
    "SELECT a % b FROM t",
];
const DIVIDE: usize = 0;
const ALIAS_COLUMNS: usize = 1;
const INTERVALS: usize = 2;
const EXTRACT: usize = 3;
const SUBSTRING: usize = 4;
const SUBSTRING2: usize = 5;
const DECIMALS: usize = 6;
const MOD: usize = 7;

/// Set in [`Token::at`] for a word that may also be a name.
const NAME: u8 = 0x80;
const LONGEST: usize = u16::MAX as usize;
const DEEPEST: usize = 100;
/// Enough for the deepest query without optimisation: one check instead of one at every level.
const STACK: usize = 1 << 20;
/// Operators of a query: the normal way has a limit on their depth, somewhere above.
const MOST_OPERATORS: usize = 2000;
/// Bytes past the end of the source, so that any 16 from a token on can be read.
const PADDING: [u8; 32] = [b' '; 32];

/// Up to 16 bytes, so that writing them is one move of a register.
#[derive(Clone, Copy, Debug)]
struct Short([u8; 16], usize);

const fn short(text: &str) -> Short {
    let mut bytes = [0; 16];
    let mut at = 0;
    while at < text.len() {
        bytes[at] = text.as_bytes()[at];
        at += 1;
    }
    Short(bytes, at)
}

macro_rules! lit {
    ($text:literal) => {
        const { short($text) }
    };
}

#[derive(Clone, Copy, Debug)]
struct Token {
    start: u32,
    len: u16,
    kind: T,
    at: u8,
}

type Id = u32;
const NONE: Id = u32::MAX;

#[derive(Clone, Copy, PartialEq, Debug)]
enum N {
    /// `op` parts from `tok` on, as in `a.b.c`.
    Column,
    /// The same with a star for the last part.
    Star,
    /// A number or a string.
    Literal,
    /// `NULL`, `TRUE` or `FALSE`, whose kind of token is `at`.
    Constant,
    Paren,
    Neg,
    Not,
    /// `a op b`; `at` is the kind of the operator.
    Binary,
    /// `a IS NULL`, `a IS TRUE`, or `a IS FALSE`; `at` is the RHS token kind.
    IsNull,
    In,
    Between,
    /// Arguments from `a`; `op` 1 for `DISTINCT`.
    Call,
    Extract,
    Exists,
    /// `a` as a type, whose arguments are from `b`.
    Cast,
    /// A string as a type.
    Typed,
    Interval,
    /// Branches from `a`, the operand in `b`.
    Case,
    When,
    Else,
    /// `a` indexes the selects.
    Select,
    /// `a` named by `tok`.
    Alias,
    /// `op` indexes [`Compact::orders`]: 1 for `ASC`, 2 for `DESC`, and 3 more for `NULLS FIRST`,
    /// 6 for `NULLS LAST`.
    Order,
    /// `a` is what is joined, `b` the condition, `op` how, `at` 1 if `OUTER` was written.
    Join,
    /// `a` named by `tok`, with columns from `b`; `op` 0 in `WITH`.
    Source,
}

#[derive(Clone, Copy, Debug)]
struct Node {
    kind: N,
    op: u8,
    at: u8,
    tok: u32,
    a: Id,
    b: Id,
    next: Id,
}

#[derive(Clone, Copy, Debug)]
struct Select {
    distinct: bool,
    with: Id,
    projections: Id,
    from: Id,
    filter: Id,
    group: Id,
    having: Id,
    order: Id,
    limit: Id,
    offset: Id,
    /// The next `SELECT` of a `UNION`, `ALL` or not.
    union: Id,
    all: bool,
}

const EMPTY: Select = Select {
    distinct: false,
    with: NONE,
    projections: NONE,
    from: NONE,
    filter: NONE,
    group: NONE,
    having: NONE,
    order: NONE,
    limit: NONE,
    offset: NONE,
    union: NONE,
    all: false,
};

/// Reused from one query to the next.
#[derive(Default)]
struct Space {
    source: Vec<u8>,
    tokens: Vec<Token>,
    nodes: Vec<Node>,
    selects: Vec<Select>,
    out: Vec<u8>,
    chain: Vec<Id>,
}

#[derive(Clone, Copy)]
struct Function {
    /// One bit for each number of arguments.
    arity: u8,
    /// Whether what is written depends on the type of an argument: only columns are taken then,
    /// whose types are not known, and literals after the first one.
    typed: bool,
    /// Written after the only argument.
    after: Short,
}

/// Word kinds by [`pack`]; `slots` are places in `keys`.
struct Words {
    slots: Vec<u16>,
    keys: Vec<(u128, T, u8)>,
}

impl Words {
    fn slot(key: u128) -> usize {
        let mixed = (key as u64 ^ (key >> 64) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (mixed >> 52) as usize
    }

    fn add(&mut self, word: &str, kind: T, at: u8) {
        let (known, _) = self.get(padded(word), word.len());
        if known != T::Name || word.is_empty() {
            return;
        }
        let key = pack(padded(word), word.len());
        let mut slot = Self::slot(key);
        while self.slots[slot] != 0 {
            slot = (slot + 1) % self.slots.len();
        }
        self.slots[slot] = self.keys.len() as u16;
        self.keys.push((key, kind, at));
    }

    #[inline]
    fn get(&self, start: [u8; 16], len: usize) -> (T, u8) {
        let key = pack(start, len);
        let mut slot = Self::slot(key);
        loop {
            match self.keys[usize::from(self.slots[slot])] {
                _ if self.slots[slot] == 0 => return (T::Name, NAME),
                (found, kind, at) if found == key => return (kind, at),
                _ => slot = (slot + 1) % self.slots.len(),
            }
        }
    }
}

fn padded(word: &str) -> [u8; 16] {
    let mut bytes = [0; 16];
    let len = word.len().min(16);
    bytes[..len].copy_from_slice(&word.as_bytes()[..len]);
    bytes
}

/// A word whatever its case. Longer words differ by length and start only, which is enough to
/// leave one alone that might be known.
#[inline]
fn pack(start: [u8; 16], len: usize) -> u128 {
    let word = u128::from_le_bytes(start) & u128::from_le_bytes([0xDF; 16]);
    match len {
        ..16 => word & ((1 << (8 * len)) - 1),
        16 => word,
        // No letter has the lowest value a byte of a word can take
        _ => word ^ (len as u128) << 120 ^ 1,
    }
}

/// Lazily parsed compact representation of a single `SELECT` or `UNION` statement.
/// Avoids building the full `Ast` arena when callers only inspect the root kind or call `.sql()`.
#[derive(Clone)]
pub struct CompactTree {
    sql: String,
    read: &'static str,
    root: Id,
    root_kind: Kind,
    source: Vec<u8>,
    tokens: Vec<Token>,
    nodes: Vec<Node>,
    selects: Vec<Select>,
}

impl CompactTree {
    pub fn root_kind(&self) -> Kind {
        self.root_kind
    }

    pub fn sql_source(&self) -> &str {
        &self.sql
    }

    pub fn read_dialect(&self) -> &'static str {
        self.read
    }

    pub fn write(&self, write: &Dialect, generator: &GeneratorOptions) -> Option<String> {
        if !write.is_stock() || *generator != GeneratorOptions::default() {
            return None;
        }
        if write.data.name == self.read {
            return with_way(write, write, |way| {
                let out = vec![0; self.source.len() * 2 + 256];
                let mut writer = Writer {
                    compact: way,
                    source: &self.source,
                    tokens: &self.tokens,
                    nodes: &self.nodes,
                    selects: &self.selects,
                    out,
                    chain: Vec::new(),
                    at: 0,
                };
                writer.node(self.root);
                let end = writer.at;
                writer.out.truncate(end);
                String::from_utf8(writer.out).ok()
            });
        }
        let read = Dialect::get_or_raise(self.read).ok()?;
        with_way(&read, write, |way| way.transpile(&self.sql))
    }
}

fn with_way<R>(
    read: &Dialect,
    write: &Dialect,
    fun: impl FnOnce(&Compact) -> Option<R>,
) -> Option<R> {
    /// Others change whole statements, which asking for one construct at a time does not show.
    const KNOWN: [&str; 2] = ["duckdb", "databricks"];
    static WAYS: [[OnceLock<Option<Compact>>; 2]; 2] =
        [const { [const { OnceLock::new() }; 2] }; 2];
    let at = |dialect: &Dialect| KNOWN.iter().position(|name| *name == dialect.data.name);
    let way = &WAYS[at(read)?][at(write)?];
    let off = || std::env::var_os("FERROSQL_COMPACT").is_some_and(|value| value == "0");
    // The first call asks the normal way, which needs more than a small thread has;
    // deep compact queries also run inside this single stack guard.
    stacker::maybe_grow(STACK, 2 * STACK, || {
        let way = way.get_or_init(|| {
            if off() {
                None
            } else {
                crate::log::quietly(|| Compact::new(read, write))
            }
        });
        fun(way.as_ref()?)
    })
}

/// Parses a single stock `duckdb`/`databricks` query into a lazy [`CompactTree`], or returns `None`
/// to fall back to the full parser.
pub fn parse_tree(sql: &str, read: &Dialect, parser: &ParserOptions) -> Option<CompactTree> {
    if !read.is_stock() || *parser != ParserOptions::default() {
        return None;
    }
    let rest = sql.find(';').map_or("", |at| &sql[at + 1..]);
    if !rest.trim_ascii_start().is_empty() {
        return None;
    }
    with_way(read, read, |way| {
        with_space(|space| {
            way.scan(sql, space)?;
            let root = way.parse(space)?;
            let root_node = space.nodes.get(root as usize)?;
            if root_node.kind != N::Select {
                return None;
            }
            let select = space.selects.get(root_node.a as usize)?;
            let root_kind = if select.union != NONE {
                Kind::Union
            } else {
                Kind::Select
            };
            Some(CompactTree {
                sql: sql.to_owned(),
                read: read.data.name,
                root,
                root_kind,
                source: space.source.clone(),
                tokens: space.tokens.clone(),
                nodes: space.nodes.clone(),
                selects: space.selects.clone(),
            })
        })
    })
}

/// The statements of `sql` as [`Dialect::transpile`] writes them, or `None` to take the normal way:
/// with other options or dialects than those below, and for whatever this module does not know. The
/// environment variable `FERROSQL_COMPACT=0` turns it off; a process reads it at its first such
/// call. A statement of a script of queries may be written the normal way here, and log as it does.
pub fn transpile(
    sql: &str,
    read: &Dialect,
    write: &Dialect,
    parser: &ParserOptions,
    generator: &GeneratorOptions,
) -> Option<Vec<String>> {
    let settled = read.is_stock()
        && write.is_stock()
        && *parser == ParserOptions::default()
        && *generator == GeneratorOptions::default();
    if !settled {
        return None;
    }
    with_way(read, write, |way| {
        let rest = sql.find(';').map_or("", |at| &sql[at + 1..]);
        if rest.trim_ascii_start().is_empty() {
            return way.transpile(sql).map(|found| vec![found]);
        }
        way.script(&queries(sql)?, read, write)
    })
}

/// The statements of a script whose statements can each be taken alone: queries, ended by `;`
/// outside quotes, without comments, escapes or dollar quotes. `None` for any other script.
fn queries(sql: &str) -> Option<Vec<&str>> {
    let bytes = sql.as_bytes();
    let (mut found, mut start, mut quote) = (Vec::new(), 0, None);
    for (at, &byte) in bytes.iter().enumerate() {
        match (byte, quote) {
            (b'\\', _) => return None,
            (_, Some(end)) => quote = (byte != end).then_some(end),
            (b'\'' | b'"' | b'`', _) => quote = Some(byte),
            (b';', _) => {
                found.push(&sql[start..at]);
                start = at + 1;
            }
            (b'$' | b'#' | b'{', _) => return None,
            (b'-', _) if bytes.get(at + 1) == Some(&b'-') => return None,
            (b'/', _) if bytes.get(at + 1) == Some(&b'*') => return None,
            _ => {}
        }
    }
    let last = &sql[start..];
    if !last.trim_ascii().is_empty() {
        found.push(last);
    }
    // Nothing else is sure to end at its `;`
    let query = |statement: &&str| {
        let statement = statement.trim_ascii_start().as_bytes();
        let end = statement
            .iter()
            .position(|byte| !byte.is_ascii_alphabetic());
        let word = &statement[..end.unwrap_or(statement.len())];
        word.eq_ignore_ascii_case(b"SELECT") || word.eq_ignore_ascii_case(b"WITH")
    };
    (quote.is_none() && found.iter().all(query)).then_some(found)
}

/// The compact way from one dialect to another.
struct Compact {
    class: [T; 256],
    words: Words,
    quote: Short,
    types: Vec<Option<Short>>,
    functions: Vec<Function>,
    same: [bool; SAME.len()],
    is_bool: bool,
    double_literal: bool,
    double_type: u8,
    orders: Vec<Option<Short>>,
    comma: Short,
}

impl Compact {
    /// `None` if the dialects write even plain queries in a way not described here.
    fn new(read: &Dialect, write: &Dialect) -> Option<Self> {
        let config = read.tokenizer_config().ok()?;
        let ask = |sql: &str| {
            let (mut ast, roots) = read.parse(sql, ParserOptions::default()).ok()?;
            let options = GeneratorOptions::default();
            let mut found = write.generate_all(&mut ast, &roots, &options).ok()?;
            let quiet = crate::log::take().is_empty();
            found.pop().filter(|_| quiet && found.is_empty())
        };
        let between = |sql: &str, before: &str, after: &str| {
            let found = ask(sql)?;
            let found = found.strip_prefix(before)?.strip_suffix(after)?;
            (found.len() <= 16).then(|| short(found))
        };
        let plain = "SELECT a, 'x', t.b AS c FROM t WHERE a = 1 AND b LIKE 'y'";
        if ask(plain)? != plain
            || !config
                .identifiers
                .iter()
                .any(|(_, end)| end == "\"" || end == "`")
        {
            return None;
        }

        let mut words = Words {
            slots: vec![0; 4096],
            keys: vec![(0, T::Name, NAME)],
        };
        let name = |word: &str| match SPOKEN.lines().any(|spoken| spoken == word) {
            true => 0,
            false => NAME,
        };
        for (word, kind) in KEYWORDS {
            words.add(word, *kind, 0);
        }
        for (list, kind) in [
            (TYPES, T::Type),
            (UNITS, T::Unit),
            (FUNCTIONS, T::Function),
            (&["NULLS"], T::Nulls),
            (SIDES, T::Side),
        ] {
            for (at, word) in list.iter().enumerate() {
                words.add(word, kind, at as u8 | name(word));
            }
        }
        for word in SPOKEN.lines() {
            words.add(word, T::Other, 0);
        }

        let mut class = [T::Other; 256];
        for byte in b'a'..=b'z' {
            class[usize::from(byte)] = T::Name;
            class[usize::from(byte.to_ascii_uppercase())] = T::Name;
        }
        class[usize::from(b'_')] = T::Name;
        class[usize::from(b'0')..=usize::from(b'9')].fill(T::Number);
        for (byte, kind) in [
            (b'\'', T::String),
            (b'(', T::Open),
            (b')', T::Close),
            (b',', T::Comma),
            (b'.', T::Dot),
            (b'*', T::Star),
            (b'+', T::Plus),
            (b'-', T::Minus),
            (b'/', T::Slash),
            (b'%', T::Mod),
            (b'=', T::Eq),
            (b'<', T::Lt),
            (b'>', T::Gt),
            (b';', T::Semi),
            (b' ', T::End),
            (b'\r', T::End),
            (b'\n', T::End),
            (b'\t', T::End),
        ] {
            class[usize::from(byte)] = kind;
        }
        for (start, end) in &config.identifiers {
            if let ([start], true) = (start.as_bytes(), start == end) {
                class[usize::from(*start)] = T::Quoted;
            }
        }

        let ty = |name: &&str| {
            let sql = format!("SELECT CAST(a AS {name}) FROM t");
            between(&sql, "SELECT CAST(a AS ", ") FROM t")
        };
        let casts = TYPES.iter().map(|ty| format!("CAST(a AS {ty})"));
        let others = [
            "1", "2.5", "'x'", "NULL", "TRUE", "a = b", "a / b", "COUNT(a)", "a LIKE b",
        ];
        let args: Vec<_> = casts.chain(others.map(str::to_owned)).collect();
        let alone = ask(&format!("SELECT {} FROM t", args.join(" AS x, ")));
        let alone = alone.as_deref().and_then(|found| {
            let found = found.strip_prefix("SELECT ")?.strip_suffix(" FROM t")?;
            Some(found.split(" AS x, ").collect::<Vec<_>>())
        })?;
        let function = |name: &&str| {
            let same = |args: &str| {
                let sql = format!("SELECT {name}({args}) FROM t");
                ask(&sql).is_some_and(|found| found == sql)
            };
            let arity =
                |count: usize| u8::from(same(&["a + 1", "b", "2"][..count].join(", "))) << count;
            let column = format!("SELECT {name}(a) FROM t");
            let after = between(&column, &format!("SELECT {name}(a"), ") FROM t");
            let after = after.unwrap_or(short(""));
            let arity = match after.1 {
                0 => arity(1) | arity(2) | arity(3),
                _ => 1 << 1,
            };
            // One question for all: each takes as long as a query
            let calls = |args: &[&str]| {
                let calls: Vec<_> = args.iter().map(|arg| format!("{name}({arg})")).collect();
                format!("SELECT {} FROM t", calls.join(", "))
            };
            let given: Vec<_> = args.iter().map(String::as_str).collect();
            let typed = ask(&calls(&given)).is_none_or(|found| found != calls(&alone));
            Function {
                arity,
                typed,
                after,
            }
        };
        let order = |written: &str| {
            let sql = format!("SELECT a FROM t ORDER BY a{written}");
            between(&sql, "SELECT a FROM t ORDER BY a", "")
        };
        let types: Vec<_> = TYPES.iter().map(ty).collect();
        let double_type = TYPES.iter().position(|&t| t == "DOUBLE").unwrap_or(0);
        let double_literal = types[double_type].is_some_and(|t| t.1 == 6 && &t.0[..6] == b"DOUBLE")
            && ask("SELECT 1.0D").is_some_and(|found| found == "SELECT CAST(1.0 AS DOUBLE)")
            && ask("SELECT 1.0d").is_some_and(|found| found == "SELECT CAST(1.0 AS DOUBLE)")
            && ask("SELECT 1D").is_some_and(|found| found == "SELECT CAST(1 AS DOUBLE)");
        let is_bool = ask("SELECT a IS TRUE, a IS FALSE, a IS NOT TRUE, a IS NOT FALSE FROM t")
            .is_some_and(|found| {
                found == "SELECT a IS TRUE, a IS FALSE, NOT a IS TRUE, NOT a IS FALSE FROM t"
            });
        Some(Self {
            class,
            words,
            quote: short(write.identifier_start),
            types,
            functions: FUNCTIONS.iter().map(function).collect(),
            same: SAME.map(|sql| ask(sql).is_some_and(|found| found == sql)),
            is_bool,
            double_literal,
            double_type: double_type as u8,
            comma: between("SELECT a FROM t, u", "SELECT a FROM t", "u")?,
            orders: ["", " NULLS FIRST", " NULLS LAST"]
                .iter()
                .flat_map(|nulls| ["", " ASC", " DESC"].map(|way| order(&format!("{way}{nulls}"))))
                .collect(),
        })
    }

    /// Each of the `queries` the compact way, or the normal one where this module does not know
    /// it. `None` for the normal way on the whole script, which alone says where an error is.
    fn script(&self, queries: &[&str], read: &Dialect, write: &Dialect) -> Option<Vec<String>> {
        let mut logs = Vec::new();
        // What a failed attempt logs is dropped: the normal way logs it again
        let found = crate::log::quietly(|| {
            let found = self.each(queries, read, write);
            logs = crate::log::take();
            found
        })?;
        for (source, message) in logs {
            crate::log::log(source, message);
        }
        Some(found)
    }

    fn each(&self, queries: &[&str], read: &Dialect, write: &Dialect) -> Option<Vec<String>> {
        // All are read before any is written, so warnings come in the order of the normal way
        let read_one = |sql: &&str| match self.transpile(sql) {
            Some(short) => Some(Ok(short)),
            None => read.parse(sql, ParserOptions::default()).ok().map(Err),
        };
        let found: Vec<_> = queries.iter().map(read_one).collect::<Option<_>>()?;
        let written = found.into_iter().map(|query| match query {
            Ok(short) => Some(short),
            Err((mut ast, roots)) => {
                let options = GeneratorOptions::default();
                let mut sqls = write.generate_all(&mut ast, &roots, &options).ok()?;
                sqls.pop().filter(|_| sqls.is_empty())
            }
        });
        written.collect()
    }

    /// The one statement `sql` in the other dialect, or `None` to take the normal way.
    fn transpile(&self, sql: &str) -> Option<String> {
        with_space(|space| {
            self.scan(sql, space)?;
            let root = self.parse(space)?;
            self.write(space, root);
            String::from_utf8(space.out.as_slice().into()).ok()
        })
    }

    fn scan(&self, sql: &str, space: &mut Space) -> Option<()> {
        let Space { source, tokens, .. } = space;
        source.clear();
        tokens.clear();
        if sql.len() > 1 << 30 {
            return None;
        }
        source.extend_from_slice(sql.as_bytes());
        source.extend_from_slice(&PADDING);
        let bytes = source.as_slice();
        let class = |at: usize| self.class[usize::from(bytes[at])];
        let mut at = 0;
        while at < sql.len() {
            let start = at;
            let (mut kind, mut flag) = (class(at), 0);
            at += 1;
            let mut text = start;
            let mut suffix = 0;
            match kind {
                T::End => continue,
                T::Name => {
                    while matches!(class(at), T::Name | T::Number) {
                        at += 1;
                    }
                    (kind, flag) = self.words.get(*bytes[start..].first_chunk()?, at - start);
                }
                T::Number => {
                    while class(at) == T::Number {
                        at += 1;
                    }
                    if class(at) == T::Dot {
                        at += 1;
                        if class(at) != T::Number {
                            return None;
                        }
                        while class(at) == T::Number {
                            at += 1;
                        }
                    }
                    if self.double_literal && matches!(bytes[at], b'd' | b'D') {
                        at += 1;
                        suffix = 1;
                        flag = 1;
                    }
                    if matches!(class(at), T::Name | T::Number | T::Dot | T::Other) {
                        return None;
                    }
                }
                T::String | T::Quoted => {
                    let quote = bytes[start];
                    text = at;
                    while bytes[at] != quote {
                        // An escape, a line break or the other dialect's quote is written another way
                        let other = kind == T::Quoted && matches!(bytes[at], b'"' | b'`');
                        if other
                            || bytes[at] == b'\\'
                            || bytes[at].is_ascii_control()
                            || at == sql.len()
                        {
                            return None;
                        }
                        at += 1;
                    }
                    if at == text || bytes[at + 1] == quote || at >= sql.len() {
                        return None;
                    }
                    at += 1;
                }
                T::Lt
                | T::Gt
                | T::Eq
                | T::Star
                | T::Slash
                | T::Mod
                | T::Minus
                | T::Plus
                | T::Dot => {
                    let longer = match (kind, bytes[at]) {
                        (T::Lt, b'=') => T::Le,
                        (T::Gt, b'=') => T::Ge,
                        (T::Lt, b'>') => T::Ne,
                        _ => kind,
                    };
                    at += usize::from(longer != kind);
                    kind = longer;
                    // Part of a longer operator, a comment or a number
                    let next = class(at);
                    let glued = matches!(
                        next,
                        T::Lt
                            | T::Gt
                            | T::Eq
                            | T::Star
                            | T::Slash
                            | T::Mod
                            | T::Minus
                            | T::Plus
                            | T::Other
                    );
                    if glued && !(kind == T::Dot && next == T::Star)
                        || kind == T::Dot && next == T::Number
                    {
                        return None;
                    }
                }
                T::Open | T::Close | T::Comma | T::Semi => {}
                _ if bytes[start] == b'!' && bytes[at] == b'=' => {
                    at += 1;
                    kind = T::Ne;
                }
                _ => {}
            }
            if kind == T::Other {
                return None;
            }
            let end = at - usize::from(text != start) - suffix;
            if end - text > LONGEST {
                return None;
            }
            tokens.push(Token {
                start: text as u32,
                len: (end - text) as u16,
                kind,
                at: flag,
            });
        }
        // Looking ahead stops here
        let end = Token {
            start: 0,
            len: 0,
            kind: T::End,
            at: 0,
        };
        tokens.extend([end; 4]);
        Some(())
    }

    fn parse(&self, space: &mut Space) -> Option<Id> {
        space.nodes.clear();
        space.selects.clear();
        let mut parser = Parser {
            compact: self,
            source: &space.source,
            tokens: &space.tokens,
            nodes: &mut space.nodes,
            selects: &mut space.selects,
            at: 0,
            depth: 0,
            operators: 0,
        };
        let root = parser.select()?;
        parser.eat(T::Semi);
        (parser.kind() == T::End).then_some(root)
    }

    fn write(&self, space: &mut Space, root: Id) {
        let size = space.source.len() * 2 + 256;
        if space.out.len() < size {
            space.out.resize(size, 0);
        }
        let mut writer = Writer {
            compact: self,
            source: &space.source,
            tokens: &space.tokens,
            nodes: &space.nodes,
            selects: &space.selects,
            out: std::mem::take(&mut space.out),
            chain: std::mem::take(&mut space.chain),
            at: 0,
        };
        writer.node(root);
        let end = writer.at;
        (space.out, space.chain) = (writer.out, writer.chain);
        space.out.truncate(end);
    }
}

fn with_space<R>(fun: impl FnOnce(&mut Space) -> R) -> R {
    thread_local! {
        static SPACE: Cell<Space> = Cell::default();
    }
    let mut space = SPACE.take();
    let found = fun(&mut space);
    // One huge query must not hold its memory for ever
    if space.source.len() < 1 << 20 {
        SPACE.set(space);
    }
    found
}

/// The sqlglot grammar for what [`T`] covers; `None` at anything else.
struct Parser<'a> {
    compact: &'a Compact,
    source: &'a [u8],
    tokens: &'a [Token],
    nodes: &'a mut Vec<Node>,
    selects: &'a mut Vec<Select>,
    at: usize,
    depth: usize,
    operators: usize,
}

/// How tightly each binary operator binds.
const fn power(kind: T) -> u8 {
    match kind {
        T::Or => 1,
        T::And => 2,
        T::Eq | T::Ne => 4,
        T::Lt | T::Le | T::Gt | T::Ge => 5,
        T::Like | T::In | T::Between | T::Is | T::Not => 6,
        T::Plus | T::Minus => 7,
        T::Star | T::Slash | T::Mod => 8,
        _ => 0,
    }
}

impl Parser<'_> {
    #[inline]
    fn token(&self) -> Token {
        self.tokens[self.at]
    }

    #[inline]
    fn kind(&self) -> T {
        self.token().kind
    }

    #[inline]
    fn peek(&self, ahead: usize) -> T {
        self.tokens[self.at + ahead].kind
    }

    #[inline]
    fn eat(&mut self, kind: T) -> bool {
        let found = self.kind() == kind;
        self.at += usize::from(found);
        found
    }

    #[inline]
    fn expect(&mut self, kind: T) -> Option<()> {
        self.eat(kind).then_some(())
    }

    #[inline]
    fn push(&mut self, kind: N, op: u8, tok: usize, a: Id, b: Id) -> Id {
        self.nodes.push(Node {
            kind,
            op,
            at: 0,
            tok: tok as u32,
            a,
            b,
            next: NONE,
        });
        self.nodes.len() as Id - 1
    }

    /// One or more items between commas, as a chain.
    fn list(&mut self, item: impl Fn(&mut Self) -> Option<Id>) -> Option<Id> {
        let first = item(self)?;
        let mut last = first;
        while self.eat(T::Comma) {
            let next = item(self)?;
            self.nodes[last as usize].next = next;
            last = next;
        }
        Some(first)
    }

    #[inline]
    fn is_name(&self) -> bool {
        let token = self.token();
        token.kind == T::Quoted || token.at & NAME != 0
    }

    fn name(&mut self) -> Option<usize> {
        let found = self.is_name().then_some(self.at);
        self.at += 1;
        found
    }

    fn select(&mut self) -> Option<Id> {
        self.deeper()?;
        let mut select = EMPTY;
        // Some dialects move an inner one to the top
        if self.depth == 1 && self.eat(T::With) {
            select.with = self.list(|p| {
                let name = p.name()?;
                let columns = p.columns()?;
                p.expect(T::As)?;
                let query = p.subquery()?;
                Some(p.push(N::Source, 0, name, query, columns))
            })?;
        }
        self.expect(T::Select)?;
        select.distinct = self.eat(T::Distinct);
        if select.distinct && self.kind() == T::Open {
            return None;
        }
        select.projections = self.list(Self::projection)?;
        if self.eat(T::From) {
            select.from = self.sources()?;
        }
        if self.eat(T::Where) {
            select.filter = self.expression(0)?;
        }
        if self.eat(T::Group) {
            self.expect(T::By)?;
            select.group = self.list(|p| p.expression(0))?;
        }
        if self.eat(T::Having) {
            select.having = self.expression(0)?;
        }
        if self.eat(T::Union) {
            select.all = self.eat(T::All);
            // What follows the last one belongs to all of them, and is written there as well
            select.union = self.select()?;
        } else if self.eat(T::Order) {
            self.expect(T::By)?;
            select.order = self.list(|p| {
                let key = p.expression(0)?;
                let op = match p.kind() {
                    T::Asc => 1,
                    T::Desc => 2,
                    _ => 0,
                };
                p.at += usize::from(op > 0);
                let op = match p.eat(T::Nulls) {
                    true => {
                        let side = p.token().at & !NAME;
                        p.expect(T::Side)?;
                        op + 3 * (side + 1)
                    }
                    false => op,
                };
                p.compact.orders[usize::from(op)]?;
                Some(p.push(N::Order, op, 0, key, NONE))
            })?;
        }
        if select.union == NONE {
            if self.eat(T::Limit) {
                select.limit = self.number()?;
            }
            if self.eat(T::Offset) {
                select.offset = self.number()?;
            }
        }
        self.depth -= 1;
        self.selects.push(select);
        let at = self.selects.len() as Id - 1;
        Some(self.push(N::Select, 0, 0, at, NONE))
    }

    fn projection(&mut self) -> Option<Id> {
        let value = self.expression(0)?;
        // Without `AS`, only a plain name (not in `compact_words.txt`) or quoted name is an alias
        if !self.eat(T::As) && !matches!(self.kind(), T::Name | T::Quoted) {
            return Some(value);
        }
        let name = self.name()?;
        let star = self.nodes[value as usize].kind == N::Star;
        (!star).then(|| self.push(N::Alias, 0, name, value, NONE))
    }

    fn sources(&mut self) -> Option<Id> {
        let first = self.source()?;
        let first = self.push(N::Join, 0, 0, first, NONE);
        let mut last = first;
        loop {
            let kind = self.kind();
            let mut outer = false;
            match kind {
                T::Comma => {
                    self.at += 1;
                }
                T::Join => self.at += 1,
                T::Left | T::Right | T::Full | T::Inner | T::Cross => {
                    self.at += 1;
                    outer = !matches!(kind, T::Inner | T::Cross) && self.eat(T::Outer);
                    self.expect(T::Join)?;
                }
                _ => return Some(first),
            }
            let source = self.source()?;
            let condition = match kind {
                T::Comma | T::Cross => NONE,
                _ => {
                    self.expect(T::On)?;
                    self.expression(0)?
                }
            };
            let next = self.push(N::Join, kind as u8, 0, source, condition);
            self.nodes[next as usize].at = outer.into();
            self.nodes[last as usize].next = next;
            last = next;
        }
    }

    /// A query in parentheses.
    fn subquery(&mut self) -> Option<Id> {
        self.expect(T::Open)?;
        let query = self.select()?;
        self.expect(T::Close)?;
        Some(query)
    }

    fn source(&mut self) -> Option<Id> {
        let what = if self.kind() == T::Open {
            let query = self.subquery()?;
            self.push(N::Paren, 0, 0, query, NONE)
        } else {
            self.path()?
        };
        if self.nodes[what as usize].kind == N::Star {
            return None;
        }
        if !self.eat(T::As) && !self.is_name() {
            return Some(what);
        }
        let name = self.name()?;
        let columns = self.columns()?;
        Some(self.push(N::Source, 1, name, what, columns))
    }

    /// `(a, b)` after a name, or none.
    fn columns(&mut self) -> Option<Id> {
        if !self.eat(T::Open) {
            return Some(NONE);
        }
        let found = self.list(|p| {
            let name = p.name()?;
            Some(p.push(N::Column, 1, name, NONE, NONE))
        })?;
        self.expect(T::Close)?;
        self.compact.same[ALIAS_COLUMNS].then_some(found)
    }

    /// `a.b.c`, or `a.*`.
    fn path(&mut self) -> Option<Id> {
        let start = self.name()?;
        let mut parts: u8 = 1;
        while self.eat(T::Dot) {
            if parts >= 3 {
                return None;
            }
            parts += 1;
            if self.eat(T::Star) {
                return (parts == 2).then(|| self.push(N::Star, parts, start, NONE, NONE));
            }
            self.name()?;
        }
        (self.kind() != T::Open).then(|| self.push(N::Column, parts, start, NONE, NONE))
    }

    fn expression(&mut self, least: u8) -> Option<Id> {
        let mut left = if self.kind() == T::Not {
            if least > 3 {
                return None;
            }
            self.at += 1;
            self.deeper()?;
            let operand = self.expression(3)?;
            self.depth -= 1;
            self.push(N::Not, 0, 0, operand, NONE)
        } else {
            self.primary()?
        };
        let mut compared = false;
        loop {
            let kind = self.kind();
            let binds = power(kind);
            if binds <= least {
                return Some(left);
            }
            // Of one comparison within another some are errors and some get parentheses
            let compares = (4..=6).contains(&binds);
            if self.nodes[left as usize].kind == N::Star
                || binds > 3 && compared
                || compares && least > 3
            {
                return None;
            }
            compared |= compares;
            self.operators += 1;
            if self.operators > MOST_OPERATORS {
                return None;
            }
            self.at += 1;
            if binds == 6 {
                left = self.range(kind, left)?;
                continue;
            }
            let right = self.expression(if compares { 6 } else { binds })?;
            if kind == T::Slash && !self.compact.same[DIVIDE]
                || kind == T::Mod && !self.compact.same[MOD]
            {
                return None;
            }
            left = self.push(N::Binary, 0, 0, left, right);
            self.nodes[left as usize].at = kind as u8;
        }
    }

    fn range(&mut self, kind: T, left: Id) -> Option<Id> {
        if kind == T::Is {
            let not = self.eat(T::Not);
            let rhs = match self.kind() {
                T::Null => T::Null,
                T::True | T::False if self.compact.is_bool => self.kind(),
                _ => return None,
            };
            self.at += 1;
            let found = self.push(N::IsNull, 0, 0, left, NONE);
            self.nodes[found as usize].at = rhs as u8;
            return Some(self.negated(not, found));
        }
        let not = kind == T::Not;
        let kind = if not { self.kind() } else { kind };
        self.at += usize::from(not);
        let found = match kind {
            T::Like => {
                let right = self.expression(6)?;
                let found = self.push(N::Binary, 0, 0, left, right);
                // Written as `NOT LIKE`, unlike the others
                self.nodes[found as usize].at = if not { T::Not } else { T::Like } as u8;
                return Some(found);
            }
            T::Between => {
                let low = self.expression(6)?;
                self.expect(T::And)?;
                let high = self.expression(6)?;
                self.nodes[low as usize].next = high;
                self.push(N::Between, 0, 0, left, low)
            }
            T::In => {
                self.expect(T::Open)?;
                let items = match self.kind() {
                    T::Select | T::With => self.select()?,
                    _ => self.list(|p| p.expression(0))?,
                };
                self.expect(T::Close)?;
                self.push(N::In, 0, 0, left, items)
            }
            _ => return None,
        };
        Some(self.negated(not, found))
    }

    fn negated(&mut self, not: bool, found: Id) -> Id {
        if not {
            self.push(N::Not, 0, 0, found, NONE)
        } else {
            found
        }
    }

    /// Whether nothing in `id` shows a fraction: an integer cast of it is written as it is.
    fn whole(&self, mut id: Id) -> bool {
        loop {
            let node = self.nodes[id as usize];
            match node.kind {
                N::Column | N::Constant => return true,
                N::Literal => {
                    let token = self.tokens[node.tok as usize];
                    let text = &self.source[token.start as usize..][..usize::from(token.len)];
                    return token.kind == T::String
                        || !text.iter().any(|byte| matches!(byte, b'.' | b'e' | b'E'));
                }
                // not a tuple
                N::Paren if self.nodes[node.a as usize].next == NONE => id = node.a,
                N::Neg => id = node.a,
                N::Binary if node.at != T::Slash as u8 && self.whole(node.b) => id = node.a,
                _ => return false,
            }
        }
    }

    /// A number without a suffix.
    fn number(&mut self) -> Option<Id> {
        if self.token().at != 0 {
            return None;
        }
        let found = self.push(N::Literal, 0, self.at, NONE, NONE);
        self.expect(T::Number)?;
        Some(found)
    }

    fn deeper(&mut self) -> Option<()> {
        self.depth += 1;
        (self.depth <= DEEPEST).then_some(())
    }

    fn primary(&mut self) -> Option<Id> {
        self.deeper()?;
        let found = self.operand();
        self.depth -= 1;
        found
    }

    fn operand(&mut self) -> Option<Id> {
        let start = self.at;
        let token = self.token();
        // A function or type is a name where nothing makes it more
        let called = self.tokens[start + 1].kind == T::Open;
        match token.kind {
            T::Function if called => return self.call(usize::from(token.at & !NAME)),
            T::Type if self.peek(1) == T::String => {
                // Other types write other literals
                self.at += 2;
                let ty = token.at & !NAME;
                let known = TYPES[usize::from(ty)] == "DATE"
                    && self.compact.types[usize::from(ty)].is_some();
                let found = self.push(N::Typed, 0, start + 1, NONE, NONE);
                self.nodes[found as usize].at = ty;
                return known.then_some(found);
            }
            T::Name | T::Quoted => return self.path(),
            _ if token.at & NAME != 0 => return self.path(),
            _ => {}
        }
        self.at += 1;
        Some(match token.kind {
            T::Number | T::String => {
                if matches!(self.kind(), T::String | T::Dot | T::Open) {
                    return None;
                }
                let lit = self.push(N::Literal, 0, start, NONE, NONE);
                if token.kind == T::Number && token.at == 1 {
                    let cast = self.push(N::Cast, 0, 0, lit, NONE);
                    self.nodes[cast as usize].at = self.compact.double_type;
                    cast
                } else {
                    lit
                }
            }
            T::Null | T::True | T::False => {
                let found = self.push(N::Constant, 0, 0, NONE, NONE);
                self.nodes[found as usize].at = token.kind as u8;
                found
            }
            // `x > * REPLACE`: the parser reads the word as the star's, not as an alias
            T::Star if !matches!(self.kind(), T::Name | T::Quoted | T::As) => {
                self.push(N::Star, 1, start, NONE, NONE)
            }
            T::Minus => {
                if !matches!(
                    self.kind(),
                    T::Number | T::Name | T::Quoted | T::Open | T::Function | T::Cast
                ) {
                    return None;
                }
                let operand = self.primary()?;
                self.push(N::Neg, 0, 0, operand, NONE)
            }
            T::Open => {
                let inner = match self.kind() {
                    T::Select | T::With => self.select()?,
                    _ => self.list(|p| p.expression(0))?,
                };
                self.expect(T::Close)?;
                if self.nodes[inner as usize].kind == N::Star {
                    return None;
                }
                self.push(N::Paren, 0, 0, inner, NONE)
            }
            T::Exists => {
                let query = self.subquery()?;
                self.push(N::Exists, 0, 0, query, NONE)
            }
            T::Cast => {
                self.expect(T::Open)?;
                let value = self.expression(0)?;
                self.expect(T::As)?;
                let ty = self.token().at & !NAME;
                self.expect(T::Type)?;
                self.compact.types[usize::from(ty)]?;
                let mut args = NONE;
                if self.eat(T::Open) {
                    if TYPES[usize::from(ty)] != "DECIMAL" || !self.compact.same[DECIMALS] {
                        return None;
                    }
                    args = self.list(Self::number)?;
                    self.expect(T::Close)?;
                }
                self.expect(T::Close)?;
                // an integer cast of anything but a column may truncate or round a fraction
                let integer = matches!(
                    TYPES[usize::from(ty)],
                    "INT" | "INTEGER" | "BIGINT" | "SMALLINT" | "TINYINT"
                );
                if integer && !self.whole(value) {
                    return None;
                }
                let found = self.push(N::Cast, 0, 0, value, args);
                self.nodes[found as usize].at = ty;
                found
            }
            T::Interval => {
                let digits = self.token();
                self.at += 1;
                let unit = self.token().at & !NAME;
                self.expect(T::Unit)?;
                let text = &self.source[digits.start as usize..][..usize::from(digits.len)];
                // Other texts hold units of their own, and multi-part intervals take the normal parser
                let count = digits.kind == T::String && text.iter().all(u8::is_ascii_digit);
                if !count
                    || !self.compact.same[INTERVALS]
                    || matches!(self.kind(), T::Plus | T::Number | T::String)
                {
                    return None;
                }
                let found = self.push(N::Interval, 0, start + 1, NONE, NONE);
                self.nodes[found as usize].at = unit;
                found
            }
            T::Case => {
                let operand = match self.kind() {
                    T::When => NONE,
                    _ => self.expression(0)?,
                };
                let (mut first, mut last) = (NONE, NONE);
                loop {
                    let next = match self.kind() {
                        T::When => {
                            self.at += 1;
                            let condition = self.expression(0)?;
                            self.expect(T::Then)?;
                            let value = self.expression(0)?;
                            self.push(N::When, 0, 0, condition, value)
                        }
                        T::Else if first != NONE => {
                            self.at += 1;
                            let value = self.expression(0)?;
                            self.push(N::Else, 0, 0, value, NONE)
                        }
                        _ => return None,
                    };
                    match last {
                        NONE => first = next,
                        _ => self.nodes[last as usize].next = next,
                    }
                    last = next;
                    if self.eat(T::CaseEnd) {
                        break;
                    }
                    if self.nodes[last as usize].kind == N::Else {
                        return None;
                    }
                }
                self.push(N::Case, 0, 0, first, operand)
            }
            _ => return None,
        })
    }

    fn call(&mut self, function: usize) -> Option<Id> {
        self.at += 2;
        let name = FUNCTIONS[function];
        if name == "EXTRACT" {
            let unit = self.token().at & !NAME;
            self.expect(T::Unit)?;
            // counted differently by the two dialects
            if UNITS[usize::from(unit)] == "SECOND" {
                return None;
            }
            self.expect(T::From)?;
            // No comparison, as with the words between arguments below
            let value = self.expression(6)?;
            let node = self.nodes[value as usize];
            // Of other types some units are errors
            let date =
                matches!(node.kind, N::Cast | N::Typed) && TYPES[usize::from(node.at)] == "DATE";
            if node.kind != N::Column && !date {
                return None;
            }
            self.expect(T::Close)?;
            let found = self.push(N::Extract, 0, 0, value, NONE);
            self.nodes[found as usize].at = unit;
            return self.compact.same[EXTRACT].then_some(found);
        }
        let distinct = self.eat(T::Distinct);
        let least = if matches!(name, "TRIM" | "SUBSTRING") {
            6
        } else {
            0
        };
        let args = self.expression(least)?;
        let kind = self.nodes[args as usize].kind;
        let mut bare = !self.compact.functions[function].typed || kind == N::Column;
        let (mut last, mut count) = (args, 1);
        // `SUBSTRING(a FROM 1 FOR 2)` is `SUBSTRING(a, 1, 2)`
        let spoken = name == "SUBSTRING" && self.kind() == T::From;
        let separators = if spoken {
            [T::From, T::For]
        } else {
            [T::Comma; 2]
        };
        while count < 3 && self.eat(separators[count - 1]) {
            // DuckDB and Databricks start `substring(s, 0, n)` elsewhere
            let token = self.token();
            if name == "SUBSTRING"
                && count == 1
                && token.kind == T::Number
                && self.source[token.start as usize] == b'0'
            {
                return None;
            }
            let next = self.expression(least)?;
            let kind = self.nodes[next as usize].kind;
            bare &=
                !self.compact.functions[function].typed || matches!(kind, N::Column | N::Literal);
            self.nodes[last as usize].next = next;
            last = next;
            count += 1;
        }
        self.expect(T::Close)?;
        let star = kind == N::Star;
        let aggregate = matches!(name, "COUNT" | "SUM" | "MIN" | "MAX" | "AVG");
        let single = name != "COUNT" && star || distinct && (count > 1 || !aggregate);
        let known = match name {
            "SUBSTRING" => {
                (count == 3 && self.compact.same[SUBSTRING])
                    || (count == 2 && self.compact.same[SUBSTRING2])
            }
            // The third argument decides the function: `ROUND_EVEN` in DuckDB
            "ROUND" if count == 3 => false,
            _ => self.compact.functions[function].arity >> count & 1 == 1,
        };
        let found = self.push(N::Call, distinct.into(), 0, args, NONE);
        self.nodes[found as usize].at = function as u8;
        (known && bare && !single).then_some(found)
    }
}

struct Writer<'a> {
    compact: &'a Compact,
    source: &'a [u8],
    tokens: &'a [Token],
    nodes: &'a [Node],
    selects: &'a [Select],
    out: Vec<u8>,
    at: usize,
    /// Operators whose left side is being written.
    chain: Vec<Id>,
}

impl Writer<'_> {
    #[inline]
    fn short(&mut self, Short(text, len): Short) {
        if let Some(out) = self.out.get_mut(self.at..self.at + 16) {
            out.copy_from_slice(&text);
        } else {
            self.long(&text[..len]);
            return;
        }
        self.at += len;
    }

    #[cold]
    fn long(&mut self, text: &[u8]) {
        let end = self.at + text.len();
        if self.out.len() < end + 16 {
            self.out.resize(end * 2 + 64, 0);
        }
        self.out[self.at..end].copy_from_slice(text);
        self.at = end;
    }

    #[inline]
    fn text(&mut self, token: Token) {
        let (start, len) = (token.start as usize, usize::from(token.len));
        match self.source[start..].first_chunk() {
            Some(text) if len <= 16 => self.short(Short(*text, len)),
            _ => {
                let source = self.source;
                self.long(&source[start..start + len]);
            }
        }
    }

    #[inline]
    fn name(&mut self, token: usize) {
        let token = self.tokens[token];
        if token.kind != T::Quoted {
            return self.text(token);
        }
        self.short(self.compact.quote);
        self.text(token);
        self.short(self.compact.quote);
    }

    fn string(&mut self, token: usize) {
        self.short(lit!("'"));
        self.text(self.tokens[token]);
        self.short(lit!("'"));
    }

    fn list(&mut self, mut id: Id) {
        loop {
            self.node(id);
            id = self.nodes[id as usize].next;
            if id == NONE {
                return;
            }
            self.short(lit!(", "));
        }
    }

    fn clause(&mut self, word: Short, id: Id) {
        if id != NONE {
            self.short(word);
            self.list(id);
        }
    }

    fn node(&mut self, id: Id) {
        let node = self.nodes[id as usize];
        let at = usize::from(node.at);
        match node.kind {
            N::Column | N::Star => {
                let first = node.tok as usize;
                for part in 0..usize::from(node.op) {
                    if part > 0 {
                        self.short(lit!("."));
                    }
                    // Dots are tokens too
                    self.name(first + 2 * part);
                }
            }
            N::Literal => match self.tokens[node.tok as usize].kind {
                T::String => self.string(node.tok as usize),
                _ => self.text(self.tokens[node.tok as usize]),
            },
            N::Constant => self.short(OPERATORS[at]),
            N::Paren => {
                self.short(lit!("("));
                self.list(node.a);
                self.short(lit!(")"));
            }
            N::Neg => {
                self.short(lit!("-"));
                self.node(node.a);
            }
            N::Not => {
                self.short(lit!("NOT "));
                self.node(node.a);
            }
            N::Binary => {
                // `a + b + c` leans to the left, as deep as it is long
                let (start, mut first) = (self.chain.len(), id);
                while self.nodes[first as usize].kind == N::Binary {
                    self.chain.push(first);
                    first = self.nodes[first as usize].a;
                }
                self.node(first);
                while self.chain.len() > start {
                    let next = self.chain.pop().map_or(node, |id| self.nodes[id as usize]);
                    self.short(OPERATORS[usize::from(next.at)]);
                    self.node(next.b);
                }
            }
            N::IsNull => {
                self.node(node.a);
                self.short(lit!(" IS "));
                self.short(OPERATORS[at]);
            }
            N::In => {
                self.node(node.a);
                self.short(lit!(" IN ("));
                self.list(node.b);
                self.short(lit!(")"));
            }
            N::Between => {
                self.node(node.a);
                self.short(lit!(" BETWEEN "));
                self.node(node.b);
                self.short(lit!(" AND "));
                self.node(self.nodes[node.b as usize].next);
            }
            N::Call => {
                self.short(NAMES[at]);
                self.short(lit!("("));
                if node.op == 1 {
                    self.short(lit!("DISTINCT "));
                }
                self.list(node.a);
                self.short(self.compact.functions[at].after);
                self.short(lit!(")"));
            }
            N::Extract => {
                self.short(lit!("EXTRACT("));
                self.short(short(UNITS[at]));
                self.short(lit!(" FROM "));
                self.node(node.a);
                self.short(lit!(")"));
            }
            N::Exists => {
                self.short(lit!("EXISTS("));
                self.node(node.a);
                self.short(lit!(")"));
            }
            N::Cast | N::Typed => {
                self.short(lit!("CAST("));
                match node.kind {
                    N::Cast => self.node(node.a),
                    _ => self.string(node.tok as usize),
                }
                self.short(lit!(" AS "));
                if node.b == NONE {
                    self.short(self.compact.types[at].unwrap_or(lit!("")));
                } else {
                    self.short(lit!("DECIMAL("));
                    self.list(node.b);
                    self.short(lit!(")"));
                }
                self.short(lit!(")"));
            }
            N::Interval => {
                self.short(lit!("INTERVAL "));
                self.string(node.tok as usize);
                self.short(lit!(" "));
                self.short(short(UNITS[at]));
            }
            N::Case => {
                self.short(lit!("CASE"));
                if node.b != NONE {
                    self.short(lit!(" "));
                    self.node(node.b);
                }
                let mut branch = node.a;
                while branch != NONE {
                    let Node {
                        kind, a, b, next, ..
                    } = self.nodes[branch as usize];
                    self.short(if kind == N::When {
                        lit!(" WHEN ")
                    } else {
                        lit!(" ELSE ")
                    });
                    self.node(a);
                    if kind == N::When {
                        self.short(lit!(" THEN "));
                        self.node(b);
                    }
                    branch = next;
                }
                self.short(lit!(" END"));
            }
            N::Alias => {
                self.node(node.a);
                self.short(lit!(" AS "));
                self.name(node.tok as usize);
            }
            N::Source => {
                if node.op == 1 {
                    self.node(node.a);
                    self.short(lit!(" AS "));
                }
                self.name(node.tok as usize);
                if node.b != NONE {
                    self.short(lit!("("));
                    self.list(node.b);
                    self.short(lit!(")"));
                }
                if node.op == 0 {
                    self.short(lit!(" AS ("));
                    self.node(node.a);
                    self.short(lit!(")"));
                }
            }
            N::Order => {
                self.node(node.a);
                self.short(self.compact.orders[usize::from(node.op)].unwrap_or(lit!("")));
            }
            N::Select => self.select(self.selects[node.a as usize]),
            N::When | N::Else | N::Join => {}
        }
    }

    fn select(&mut self, select: Select) {
        if select.with != NONE {
            self.short(lit!("WITH "));
            self.list(select.with);
            self.short(lit!(" "));
        }
        self.short(lit!("SELECT "));
        if select.distinct {
            self.short(lit!("DISTINCT "));
        }
        self.list(select.projections);
        let mut source = select.from;
        let mut before = lit!(" FROM ");
        let mut outer = false;
        while source != NONE {
            let node = self.nodes[source as usize];
            self.short(before);
            if outer {
                self.short(lit!(" JOIN "));
            }
            self.node(node.a);
            if node.b != NONE {
                self.short(lit!(" ON "));
                self.node(node.b);
            }
            source = node.next;
            if source != NONE {
                let node = self.nodes[source as usize];
                outer = node.at == 1;
                before = match node.op == T::Comma as u8 {
                    true => self.compact.comma,
                    false => JOINS[usize::from(node.at)][usize::from(node.op)],
                };
            }
        }
        self.clause(lit!(" WHERE "), select.filter);
        self.clause(lit!(" GROUP BY "), select.group);
        self.clause(lit!(" HAVING "), select.having);
        let union = if select.all {
            lit!(" UNION ALL ")
        } else {
            lit!(" UNION ")
        };
        self.clause(union, select.union);
        self.clause(lit!(" ORDER BY "), select.order);
        self.clause(lit!(" LIMIT "), select.limit);
        self.clause(lit!(" OFFSET "), select.offset);
    }
}

const KINDS: usize = T::Other as usize + 1;

/// By [`T`].
const OPERATORS: [Short; KINDS] = {
    let mut table = [short(""); KINDS];
    table[T::Null as usize] = short("NULL");
    table[T::True as usize] = short("TRUE");
    table[T::False as usize] = short("FALSE");
    table[T::Or as usize] = short(" OR ");
    table[T::And as usize] = short(" AND ");
    table[T::Eq as usize] = short(" = ");
    table[T::Ne as usize] = short(" <> ");
    table[T::Lt as usize] = short(" < ");
    table[T::Le as usize] = short(" <= ");
    table[T::Gt as usize] = short(" > ");
    table[T::Ge as usize] = short(" >= ");
    table[T::Like as usize] = short(" LIKE ");
    table[T::Not as usize] = short(" NOT LIKE ");
    table[T::Plus as usize] = short(" + ");
    table[T::Minus as usize] = short(" - ");
    table[T::Star as usize] = short(" * ");
    table[T::Slash as usize] = short(" / ");
    table[T::Mod as usize] = short(" % ");
    table
};

/// By whether `OUTER` was written, which leaves out ` JOIN `, then by [`T`].
const JOINS: [[Short; KINDS]; 2] = {
    let mut table = [[short(""); KINDS]; 2];
    table[0][T::Join as usize] = short(" JOIN ");
    table[0][T::Inner as usize] = short(" INNER JOIN ");
    table[0][T::Cross as usize] = short(" CROSS JOIN ");
    table[0][T::Left as usize] = short(" LEFT JOIN ");
    table[0][T::Right as usize] = short(" RIGHT JOIN ");
    table[0][T::Full as usize] = short(" FULL JOIN ");
    table[1][T::Left as usize] = short(" LEFT OUTER");
    table[1][T::Right as usize] = short(" RIGHT OUTER");
    table[1][T::Full as usize] = short(" FULL OUTER");
    table
};

const NAMES: [Short; FUNCTIONS.len()] = {
    let mut table = [short(""); FUNCTIONS.len()];
    let mut at = 0;
    while at < table.len() {
        table[at] = short(FUNCTIONS[at]);
        at += 1;
    }
    table
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_tree_matches_full_parse_and_generate() {
        let queries = [
            "SELECT a, b FROM t WHERE a = 1 AND b > 2 ORDER BY a DESC LIMIT 10",
            "WITH cte AS (SELECT x, y FROM s WHERE x IS NOT NULL) SELECT x, COUNT(y) AS c FROM cte GROUP BY x",
            "SELECT a FROM t1 UNION SELECT a FROM t2",
            "SELECT a FROM t1 UNION ALL SELECT a FROM t2 ORDER BY a LIMIT 5",
        ];
        for read_name in ["duckdb", "databricks"] {
            let read = Dialect::get_or_raise(read_name).unwrap();
            for sql in queries {
                let Some(tree) = parse_tree(sql, &read, &ParserOptions::default()) else {
                    continue;
                };
                let (mut ast, root) = read.parse_one(sql, ParserOptions::default()).unwrap();
                assert_eq!(tree.root_kind(), ast[root].kind, "{read_name}: {sql}");
                for write_name in ["duckdb", "databricks"] {
                    let write = Dialect::get_or_raise(write_name).unwrap();
                    let expected = write
                        .generate(&mut ast, root, GeneratorOptions::default())
                        .unwrap();
                    if let Some(actual) = tree.write(&write, &GeneratorOptions::default()) {
                        assert_eq!(actual, expected, "{read_name}->{write_name}: {sql}");
                    }
                }
            }
            assert!(parse_tree("SELECT 1; SELECT 2", &read, &ParserOptions::default()).is_none());
        }
    }
}
