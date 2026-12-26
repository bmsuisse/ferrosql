use std::collections::BTreeMap;
/// The enum as written, plus `VARIANTS`: every variant in declaration order.
macro_rules! token_types {
    ($(#[$meta:meta])* pub enum $name:ident { $($(#[$doc:meta])* $variant:ident,)* }) => {
        $(#[$meta])*
        pub enum $name {
            $($(#[$doc])* $variant,)*
        }

        impl $name {
            pub const VARIANTS: &[Self] = &[$(Self::$variant,)*];
        }
    };
}

token_types! {
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
#[repr(u16)]
#[expect(non_camel_case_types, reason = "names match sqlglot")]
#[non_exhaustive]
pub enum TokenType {
    L_PAREN,
    R_PAREN,
    L_BRACKET,
    R_BRACKET,
    L_BRACE,
    R_BRACE,
    COMMA,
    DOT,
    DASH,
    PLUS,
    COLON,
    DOTCOLON,
    DOTCARET,
    DCOLON,
    DCOLONDOLLAR,
    DCOLONPERCENT,
    DCOLONQMARK,
    DQMARK,
    SEMICOLON,
    STAR,
    BACKSLASH,
    SLASH,
    LT,
    LTE,
    GT,
    GTE,
    NOT,
    EQ,
    NEQ,
    NULLSAFE_EQ,
    LT_EQ_GT,
    COLON_EQ,
    COLON_GT,
    NCOLON_GT,
    AND,
    OR,
    AMP,
    DPIPE,
    PIPE_GT,
    PIPE,
    PIPE_SLASH,
    DPIPE_SLASH,
    CARET,
    CARET_AT,
    TILDE,
    ARROW,
    DARROW,
    FARROW,
    HASH,
    HASH_ARROW,
    DHASH_ARROW,
    LR_ARROW,
    LLRR_ARROW,
    DAT,
    AT_SIGN,
    AT_QMARK,
    LT_AT,
    AT_GT,
    DOLLAR,
    PARAMETER,
    SESSION,
    SESSION_PARAMETER,
    SESSION_USER,
    DAMP,
    AMP_LT,
    AMP_GT,
    ADJACENT,
    XOR,
    DSTAR,
    QMARK_AMP,
    QMARK_PIPE,
    HASH_DASH,
    EXCLAMATION,
    URI_START,
    STAGE_PATH,
    BLOCK_START,
    BLOCK_END,
    SPACE,
    BREAK,
    STRING,
    NUMBER,
    IDENTIFIER,
    DATABASE,
    COLUMN,
    COLUMN_DEF,
    SCHEMA,
    TABLE,
    WAREHOUSE,
    STAGE,
    STREAM,
    STREAMLIT,
    VAR,
    BIT_STRING,
    HEX_STRING,
    BYTE_STRING,
    NATIONAL_RAW_STRING,
    NATIONAL_STRING,
    RAW_STRING,
    HEREDOC_STRING,
    UNICODE_STRING,
    UNICODE_IDENTIFIER,
    UESCAPE,
    BIT,
    BOOLEAN,
    TINYINT,
    UTINYINT,
    SMALLINT,
    USMALLINT,
    MEDIUMINT,
    UMEDIUMINT,
    INT,
    UINT,
    BIGINT,
    UBIGINT,
    BIGNUM,
    INT128,
    UINT128,
    INT256,
    UINT256,
    FLOAT,
    DOUBLE,
    UDOUBLE,
    DECIMAL,
    DECIMAL32,
    DECIMAL64,
    DECIMAL128,
    DECIMAL256,
    DECFLOAT,
    UDECIMAL,
    BIGDECIMAL,
    CHAR,
    NCHAR,
    VARCHAR,
    NVARCHAR,
    BPCHAR,
    TEXT,
    MEDIUMTEXT,
    LONGTEXT,
    BLOB,
    MEDIUMBLOB,
    LONGBLOB,
    TINYBLOB,
    TINYTEXT,
    NAME,
    BINARY,
    VARBINARY,
    JSON,
    JSONB,
    TIME,
    TIMETZ,
    TIME_NS,
    TIMESTAMP,
    TIMESTAMPTZ,
    TIMESTAMPLTZ,
    TIMESTAMPNTZ,
    TIMESTAMP_S,
    TIMESTAMP_MS,
    TIMESTAMP_NS,
    DATETIME,
    DATETIME2,
    DATETIME64,
    SMALLDATETIME,
    DATE,
    DATE32,
    INT4RANGE,
    INT4MULTIRANGE,
    INT8RANGE,
    INT8MULTIRANGE,
    NUMRANGE,
    NUMMULTIRANGE,
    TSRANGE,
    TSMULTIRANGE,
    TSTZRANGE,
    TSTZMULTIRANGE,
    DATERANGE,
    DATEMULTIRANGE,
    UUID,
    GEOGRAPHY,
    GEOGRAPHYPOINT,
    NULLABLE,
    GEOMETRY,
    HASHTYPE,
    POINT,
    RING,
    LINESTRING,
    LOCALTIME,
    LOCALTIMESTAMP,
    SYSTIMESTAMP,
    MULTILINESTRING,
    POLYGON,
    MULTIPOLYGON,
    HLLSKETCH,
    HSTORE,
    SUPER,
    SERIAL,
    SMALLSERIAL,
    BIGSERIAL,
    XML,
    YEAR,
    USERDEFINED,
    MONEY,
    SMALLMONEY,
    ROWVERSION,
    IMAGE,
    VARIANT,
    OBJECT,
    REF,
    INET,
    IPADDRESS,
    IPPREFIX,
    IPV4,
    IPV6,
    ENUM,
    ENUM8,
    ENUM16,
    FIXEDSTRING,
    LOWCARDINALITY,
    NESTED,
    AGGREGATEFUNCTION,
    SIMPLEAGGREGATEFUNCTION,
    TDIGEST,
    UNKNOWN,
    VECTOR,
    DYNAMIC,
    VOID,
    ALIAS,
    ALTER,
    ALL,
    ANTI,
    ANY,
    APPLY,
    ARRAY,
    ASC,
    ASOF,
    ATTACH,
    AUTO_INCREMENT,
    BEGIN,
    BETWEEN,
    BULK_COLLECT_INTO,
    CACHE,
    CASE,
    CHARACTER_SET,
    CLUSTER_BY,
    COLLATE,
    COMMAND,
    COMMENT,
    COMMIT,
    CONNECT,
    CONNECT_BY,
    CONSTRAINT,
    COPY,
    CREATE,
    CROSS,
    CUBE,
    CURRENT_DATE,
    CURRENT_DATETIME,
    CURRENT_SCHEMA,
    CURRENT_TIME,
    CURRENT_TIMESTAMP,
    CURRENT_USER,
    CURRENT_USER_ID,
    CURRENT_ROLE,
    CURRENT_CATALOG,
    DECLARE,
    DEFAULT,
    DELETE,
    DESC,
    DESCRIBE,
    DETACH,
    DISCONNECT,
    DICTIONARY,
    DISTINCT,
    DISTRIBUTE_BY,
    DIV,
    DROP,
    ELSE,
    END,
    ESCAPE,
    EXCEPT,
    EXECUTE,
    EXISTS,
    FALSE,
    FETCH,
    FILE,
    FILE_FORMAT,
    FILTER,
    FINAL,
    FIRST,
    FOR,
    FORCE,
    FOREIGN_KEY,
    FORMAT,
    FROM,
    FULL,
    FUNCTION,
    GET,
    GLOB,
    GLOBAL,
    GRANT,
    GROUP_BY,
    GROUPING_SETS,
    HAVING,
    HINT,
    IGNORE,
    ILIKE,
    IN,
    INDEX,
    INDEXED_BY,
    INNER,
    INSERT,
    INSTALL,
    INTEGRATION,
    INTERSECT,
    INTERVAL,
    INTO,
    INTRODUCER,
    IRLIKE,
    IS,
    ISNULL,
    JOIN,
    JOIN_MARKER,
    KEEP,
    KEY,
    KILL,
    LANGUAGE,
    LATERAL,
    LEFT,
    LIKE,
    LIMIT,
    LIST,
    LOAD,
    LOCK,
    MAP,
    MATCH,
    MATCH_CONDITION,
    MATCH_RECOGNIZE,
    MEMBER_OF,
    MERGE,
    MOD,
    MODEL,
    NATURAL,
    NEXT,
    NOTHING,
    NOTNULL,
    NULL,
    OBJECT_IDENTIFIER,
    OFFSET,
    ON,
    ONLY,
    OPERATOR,
    ORDER_BY,
    ORDER_SIBLINGS_BY,
    ORDERED,
    ORDINALITY,
    OUT,
    INOUT,
    OUTER,
    OVER,
    OVERLAPS,
    OVERWRITE,
    PACKAGE,
    PARTITION,
    PARTITION_BY,
    PASTE,
    PERCENT,
    PIVOT,
    PLACEHOLDER,
    POLICY,
    POOL,
    POSITIONAL,
    PRAGMA,
    PREWHERE,
    PRIMARY_KEY,
    PROCEDURE,
    PROPERTIES,
    PROJECTION,
    PSEUDO_TYPE,
    PUT,
    QUALIFY,
    QUOTE,
    QDCOLON,
    RANGE,
    RECURSIVE,
    REFRESH,
    RENAME,
    REPLACE,
    RETURNING,
    REVOKE,
    REFERENCES,
    RIGHT,
    RLIKE,
    ROLE,
    ROLLBACK,
    ROLLUP,
    ROW,
    ROWS,
    RULE,
    SELECT,
    SEMI,
    SEPARATOR,
    SEQUENCE,
    SERDE_PROPERTIES,
    SET,
    SETTINGS,
    SHOW,
    SIMILAR_TO,
    SOME,
    SORT_BY,
    SOUNDS_LIKE,
    SQL_SECURITY,
    START_WITH,
    STORAGE_INTEGRATION,
    STRAIGHT_JOIN,
    STRUCT,
    SUMMARIZE,
    TABLE_SAMPLE,
    TAG,
    TEMPORARY,
    TOP,
    THEN,
    TRUE,
    TRUNCATE,
    TRIGGER,
    TYPE,
    UNCACHE,
    UNDROP,
    UNION,
    UNNEST,
    UNPIVOT,
    UPDATE,
    USE,
    USING,
    VALUES,
    VARIADIC,
    VIEW,
    SEMANTIC_VIEW,
    VOLATILE,
    VOLUME,
    WHEN,
    WHERE,
    WINDOW,
    WITH,
    UNIQUE,
    UTC_DATE,
    UTC_TIME,
    UTC_TIMESTAMP,
    OPTION,
    SINK,
    SOURCE,
    ANALYZE,
    OPTIMIZE,
    NAMESPACE,
    EXPORT,
    HIVE_TOKEN_STREAM,
    SENTINEL,
}
}
/// The longest text a [`Text`] holds without allocating; it keeps `Text` as small as a `String`.
const INLINE: usize = 22;

/// The text of a token. Nearly every token is short, so making and copying one allocates nothing.
///
/// ```
/// use ferrosql_core::tokens::Text;
///
/// assert_eq!(Text::from("SELECT"), "SELECT");
/// ```
#[derive(Clone)]
pub struct Text(Repr);

#[derive(Clone)]
enum Repr {
    Inline(u8, [u8; INLINE]),
    Heap(Box<str>),
    /// See [`crate::holes`].
    Hole(u8, Box<str>),
}

impl Text {
    pub fn as_str(&self) -> &str {
        match &self.0 {
            // Always a whole `str`, so the check cannot fail
            Repr::Inline(len, bytes) => {
                std::str::from_utf8(&bytes[..usize::from(*len)]).unwrap_or_default()
            }
            Repr::Heap(text) => text,
            Repr::Hole(hole, text) => {
                crate::holes::read(*hole);
                text
            }
        }
    }

    /// `text` as a hole that records when it is read; it must not be empty.
    pub fn hole(hole: u8, text: &str) -> Self {
        Self(Repr::Hole(hole, text.into()))
    }

    /// What the generator writes in place of an unread hole.
    pub fn mark(&self) -> Option<String> {
        match &self.0 {
            Repr::Hole(hole, text) => crate::holes::mark(*hole, text.len()),
            _ => None,
        }
    }

    pub fn is_empty(&self) -> bool {
        match &self.0 {
            Repr::Inline(len, _) => *len == 0,
            Repr::Heap(text) | Repr::Hole(_, text) => text.is_empty(),
        }
    }

    /// The same text as collecting `chars` into a `String`.
    pub(crate) fn from_chars(chars: &[char]) -> Self {
        let mut bytes = [0; INLINE];
        let mut len = 0;
        for c in chars {
            if len + c.len_utf8() > INLINE {
                return chars.iter().collect::<String>().into();
            }
            len += c.encode_utf8(&mut bytes[len..]).len();
        }
        Self(Repr::Inline(len as u8, bytes))
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Self {
        let mut bytes = [0; INLINE];
        match bytes.get_mut(..text.len()) {
            Some(inline) => {
                inline.copy_from_slice(text.as_bytes());
                Self(Repr::Inline(text.len() as u8, bytes))
            }
            None => Self(Repr::Heap(text.into())),
        }
    }
}

impl From<String> for Text {
    fn from(text: String) -> Self {
        match text.len() > INLINE {
            true => Self(Repr::Heap(text.into_boxed_str())),
            false => text.as_str().into(),
        }
    }
}

impl From<Text> for String {
    fn from(text: Text) -> Self {
        text.as_str().to_owned()
    }
}

impl std::ops::Deref for Text {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for Text {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl std::borrow::Borrow<str> for Text {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl std::fmt::Display for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self.as_str(), f)
    }
}

impl std::fmt::Debug for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.as_str(), f)
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for Text {}

impl PartialEq<str> for Text {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for Text {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for Text {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Token {
    pub token_type: TokenType,
    pub text: Text,
    pub line: usize,
    pub col: usize,
    pub start: usize,
    pub end: usize,
    pub comments: Vec<String>,
}
/// Every setting `TokenizerCore` receives. A plain quote `"x"` is the pair `("x", "x")`.
#[derive(Clone, Debug, PartialEq)]
pub struct TokenizerConfig {
    pub single_tokens: BTreeMap<char, TokenType>,
    pub keywords: BTreeMap<String, TokenType>,
    pub quotes: Vec<(String, String)>,
    pub identifiers: Vec<(String, String)>,
    pub bit_strings: Vec<(String, String)>,
    pub byte_strings: Vec<(String, String)>,
    pub hex_strings: Vec<(String, String)>,
    /// The chars removed before hex decoding.
    pub hex_string_whitespace: Option<HexStringWhitespace>,
    pub national_raw_strings: Vec<(String, String)>,
    pub raw_strings: Vec<(String, String)>,
    pub heredoc_strings: Vec<(String, String)>,
    pub unicode_strings: Vec<(String, String)>,
    pub unicode_identifiers: Vec<(String, String)>,
    pub string_escapes: Vec<String>,
    pub byte_string_escapes: Vec<String>,
    pub identifier_escapes: Vec<String>,
    pub hint_start: String,
    /// `(start, None)` for line comments, `(start, Some(end))` for block ones.
    pub comments: Vec<(String, Option<String>)>,
    pub numeric_literals: BTreeMap<String, String>,
    pub var_single_tokens: Vec<char>,
    pub commands: Vec<TokenType>,
    pub command_prefix_tokens: Vec<TokenType>,
    pub tokens_preceding_hint: Vec<TokenType>,
    /// Matches the heredoc tag at a position and returns its length.
    pub heredoc_tag_pattern: Option<HeredocTagPattern>,
    pub heredoc_tag_is_identifier: bool,
    pub heredoc_string_alternative: TokenType,
    pub string_escapes_allowed_in_raw_strings: bool,
    /// The char after a backslash (or "0" for octal) to `(base, min digits, max digits, max value)`.
    pub numeric_escapes: BTreeMap<String, (i64, usize, usize, i64)>,
    pub drop_unknown_escapes: bool,
    pub numeric_escapes_are_bytes: bool,
    pub lone_surrogate_replacement: String,
    pub nested_comments: bool,
    pub dash_comment_requires_boundary: bool,
    pub comments_terminate_at_newline_only: bool,
    pub unquoted_path_terminators: Vec<char>,
    pub numbers_can_have_decimals: bool,
    pub numbers_can_be_underscore_separated: bool,
    pub identifiers_can_start_with_digit: bool,
    pub unescaped_sequences: BTreeMap<String, String>,
    pub byte_strings_are_bytes: bool,
}

impl Default for TokenizerConfig {
    /// py: sqlglot/tokens.py::Tokenizer (base class attributes, default dialect)
    fn default() -> Self {
        let single_tokens = BTreeMap::from([
            ('(', TokenType::L_PAREN),
            (')', TokenType::R_PAREN),
            ('[', TokenType::L_BRACKET),
            (']', TokenType::R_BRACKET),
            ('{', TokenType::L_BRACE),
            ('}', TokenType::R_BRACE),
            (',', TokenType::COMMA),
            ('.', TokenType::DOT),
            ('-', TokenType::DASH),
            ('+', TokenType::PLUS),
            (':', TokenType::COLON),
            (';', TokenType::SEMICOLON),
            ('*', TokenType::STAR),
            ('\\', TokenType::BACKSLASH),
            ('/', TokenType::SLASH),
            ('%', TokenType::MOD),
            ('<', TokenType::LT),
            ('>', TokenType::GT),
            ('=', TokenType::EQ),
            ('&', TokenType::AMP),
            ('|', TokenType::PIPE),
            ('^', TokenType::CARET),
            ('~', TokenType::TILDE),
            ('#', TokenType::HASH),
            ('?', TokenType::PLACEHOLDER),
            ('!', TokenType::NOT),
            ('@', TokenType::PARAMETER),
            ('\'', TokenType::UNKNOWN),
            ('`', TokenType::UNKNOWN),
            ('"', TokenType::UNKNOWN),
        ]);
        let mut keywords = BTreeMap::new();
        keywords.insert("{%".into(), TokenType::BLOCK_START);
        keywords.insert("{%+".into(), TokenType::BLOCK_START);
        keywords.insert("{%-".into(), TokenType::BLOCK_START);
        keywords.insert("%}".into(), TokenType::BLOCK_END);
        keywords.insert("+%}".into(), TokenType::BLOCK_END);
        keywords.insert("-%}".into(), TokenType::BLOCK_END);
        keywords.insert("{{+".into(), TokenType::BLOCK_START);
        keywords.insert("{{-".into(), TokenType::BLOCK_START);
        keywords.insert("+}}".into(), TokenType::BLOCK_END);
        keywords.insert("-}}".into(), TokenType::BLOCK_END);
        keywords.insert("/*+".into(), TokenType::HINT);
        keywords.insert("&<".into(), TokenType::AMP_LT);
        keywords.insert("&>".into(), TokenType::AMP_GT);
        keywords.insert("==".into(), TokenType::EQ);
        keywords.insert("::".into(), TokenType::DCOLON);
        keywords.insert("||".into(), TokenType::DPIPE);
        keywords.insert("|>".into(), TokenType::PIPE_GT);
        keywords.insert(">=".into(), TokenType::GTE);
        keywords.insert("<=".into(), TokenType::LTE);
        keywords.insert("<>".into(), TokenType::NEQ);
        keywords.insert("!=".into(), TokenType::NEQ);
        keywords.insert(":=".into(), TokenType::COLON_EQ);
        keywords.insert("<=>".into(), TokenType::LT_EQ_GT);
        keywords.insert("->".into(), TokenType::ARROW);
        keywords.insert("->>".into(), TokenType::DARROW);
        keywords.insert("=>".into(), TokenType::FARROW);
        keywords.insert("#>".into(), TokenType::HASH_ARROW);
        keywords.insert("#>>".into(), TokenType::DHASH_ARROW);
        keywords.insert("<->".into(), TokenType::LR_ARROW);
        keywords.insert("<<->>".into(), TokenType::LLRR_ARROW);
        keywords.insert("&&".into(), TokenType::DAMP);
        keywords.insert("??".into(), TokenType::DQMARK);
        keywords.insert("~~~".into(), TokenType::GLOB);
        keywords.insert("~~".into(), TokenType::LIKE);
        keywords.insert("~~*".into(), TokenType::ILIKE);
        keywords.insert("~*".into(), TokenType::IRLIKE);
        keywords.insert("-|-".into(), TokenType::ADJACENT);
        keywords.insert("ALL".into(), TokenType::ALL);
        keywords.insert("AND".into(), TokenType::AND);
        keywords.insert("ANTI".into(), TokenType::ANTI);
        keywords.insert("ANY".into(), TokenType::ANY);
        keywords.insert("ASC".into(), TokenType::ASC);
        keywords.insert("AS".into(), TokenType::ALIAS);
        keywords.insert("ASOF".into(), TokenType::ASOF);
        keywords.insert("AUTOINCREMENT".into(), TokenType::AUTO_INCREMENT);
        keywords.insert("AUTO_INCREMENT".into(), TokenType::AUTO_INCREMENT);
        keywords.insert("BEGIN".into(), TokenType::BEGIN);
        keywords.insert("BETWEEN".into(), TokenType::BETWEEN);
        keywords.insert("CACHE".into(), TokenType::CACHE);
        keywords.insert("UNCACHE".into(), TokenType::UNCACHE);
        keywords.insert("CASE".into(), TokenType::CASE);
        keywords.insert("CLUSTER BY".into(), TokenType::CLUSTER_BY);
        keywords.insert("COLLATE".into(), TokenType::COLLATE);
        keywords.insert("COLUMN".into(), TokenType::COLUMN);
        keywords.insert("COMMIT".into(), TokenType::COMMIT);
        keywords.insert("CONNECT BY".into(), TokenType::CONNECT_BY);
        keywords.insert("CONSTRAINT".into(), TokenType::CONSTRAINT);
        keywords.insert("COPY".into(), TokenType::COPY);
        keywords.insert("CREATE".into(), TokenType::CREATE);
        keywords.insert("CROSS".into(), TokenType::CROSS);
        keywords.insert("CUBE".into(), TokenType::CUBE);
        keywords.insert("CURRENT_DATE".into(), TokenType::CURRENT_DATE);
        keywords.insert("CURRENT_SCHEMA".into(), TokenType::CURRENT_SCHEMA);
        keywords.insert("CURRENT_TIME".into(), TokenType::CURRENT_TIME);
        keywords.insert("CURRENT_TIMESTAMP".into(), TokenType::CURRENT_TIMESTAMP);
        keywords.insert("CURRENT_USER".into(), TokenType::CURRENT_USER);
        keywords.insert("CURRENT_CATALOG".into(), TokenType::CURRENT_CATALOG);
        keywords.insert("DATABASE".into(), TokenType::DATABASE);
        keywords.insert("DEFAULT".into(), TokenType::DEFAULT);
        keywords.insert("DELETE".into(), TokenType::DELETE);
        keywords.insert("DESC".into(), TokenType::DESC);
        keywords.insert("DESCRIBE".into(), TokenType::DESCRIBE);
        keywords.insert("DISTINCT".into(), TokenType::DISTINCT);
        keywords.insert("DISTRIBUTE BY".into(), TokenType::DISTRIBUTE_BY);
        keywords.insert("DIV".into(), TokenType::DIV);
        keywords.insert("DROP".into(), TokenType::DROP);
        keywords.insert("ELSE".into(), TokenType::ELSE);
        keywords.insert("END".into(), TokenType::END);
        keywords.insert("ENUM".into(), TokenType::ENUM);
        keywords.insert("ESCAPE".into(), TokenType::ESCAPE);
        keywords.insert("EXCEPT".into(), TokenType::EXCEPT);
        keywords.insert("EXECUTE".into(), TokenType::EXECUTE);
        keywords.insert("EXISTS".into(), TokenType::EXISTS);
        keywords.insert("FALSE".into(), TokenType::FALSE);
        keywords.insert("FETCH".into(), TokenType::FETCH);
        keywords.insert("FILTER".into(), TokenType::FILTER);
        keywords.insert("FILE".into(), TokenType::FILE);
        keywords.insert("FIRST".into(), TokenType::FIRST);
        keywords.insert("FULL".into(), TokenType::FULL);
        keywords.insert("FUNCTION".into(), TokenType::FUNCTION);
        keywords.insert("FOR".into(), TokenType::FOR);
        keywords.insert("FOREIGN KEY".into(), TokenType::FOREIGN_KEY);
        keywords.insert("FORMAT".into(), TokenType::FORMAT);
        keywords.insert("FROM".into(), TokenType::FROM);
        keywords.insert("GEOGRAPHY".into(), TokenType::GEOGRAPHY);
        keywords.insert("GEOMETRY".into(), TokenType::GEOMETRY);
        keywords.insert("GLOB".into(), TokenType::GLOB);
        keywords.insert("GROUP BY".into(), TokenType::GROUP_BY);
        keywords.insert("GROUPING SETS".into(), TokenType::GROUPING_SETS);
        keywords.insert("HAVING".into(), TokenType::HAVING);
        keywords.insert("ILIKE".into(), TokenType::ILIKE);
        keywords.insert("IN".into(), TokenType::IN);
        keywords.insert("INDEX".into(), TokenType::INDEX);
        keywords.insert("INET".into(), TokenType::INET);
        keywords.insert("INNER".into(), TokenType::INNER);
        keywords.insert("INSERT".into(), TokenType::INSERT);
        keywords.insert("INTERVAL".into(), TokenType::INTERVAL);
        keywords.insert("INTERSECT".into(), TokenType::INTERSECT);
        keywords.insert("INTO".into(), TokenType::INTO);
        keywords.insert("IS".into(), TokenType::IS);
        keywords.insert("ISNULL".into(), TokenType::ISNULL);
        keywords.insert("JOIN".into(), TokenType::JOIN);
        keywords.insert("KEEP".into(), TokenType::KEEP);
        keywords.insert("KILL".into(), TokenType::KILL);
        keywords.insert("LATERAL".into(), TokenType::LATERAL);
        keywords.insert("LEFT".into(), TokenType::LEFT);
        keywords.insert("LIKE".into(), TokenType::LIKE);
        keywords.insert("LIMIT".into(), TokenType::LIMIT);
        keywords.insert("LOAD".into(), TokenType::LOAD);
        keywords.insert("LOCALTIME".into(), TokenType::LOCALTIME);
        keywords.insert("LOCALTIMESTAMP".into(), TokenType::LOCALTIMESTAMP);
        keywords.insert("LOCK".into(), TokenType::LOCK);
        keywords.insert("MERGE".into(), TokenType::MERGE);
        keywords.insert("NAMESPACE".into(), TokenType::NAMESPACE);
        keywords.insert("NATURAL".into(), TokenType::NATURAL);
        keywords.insert("NEXT".into(), TokenType::NEXT);
        keywords.insert("NOT".into(), TokenType::NOT);
        keywords.insert("NOTNULL".into(), TokenType::NOTNULL);
        keywords.insert("NULL".into(), TokenType::NULL);
        keywords.insert("OBJECT".into(), TokenType::OBJECT);
        keywords.insert("REF".into(), TokenType::REF);
        keywords.insert("OFFSET".into(), TokenType::OFFSET);
        keywords.insert("ON".into(), TokenType::ON);
        keywords.insert("OR".into(), TokenType::OR);
        keywords.insert("XOR".into(), TokenType::XOR);
        keywords.insert("ORDER BY".into(), TokenType::ORDER_BY);
        keywords.insert("ORDINALITY".into(), TokenType::ORDINALITY);
        keywords.insert("OUT".into(), TokenType::OUT);
        keywords.insert("OUTER".into(), TokenType::OUTER);
        keywords.insert("OVER".into(), TokenType::OVER);
        keywords.insert("OVERLAPS".into(), TokenType::OVERLAPS);
        keywords.insert("OVERWRITE".into(), TokenType::OVERWRITE);
        keywords.insert("PARTITION".into(), TokenType::PARTITION);
        keywords.insert("PARTITION BY".into(), TokenType::PARTITION_BY);
        keywords.insert("PARTITIONED BY".into(), TokenType::PARTITION_BY);
        keywords.insert("PARTITIONED_BY".into(), TokenType::PARTITION_BY);
        keywords.insert("PERCENT".into(), TokenType::PERCENT);
        keywords.insert("PIVOT".into(), TokenType::PIVOT);
        keywords.insert("PRAGMA".into(), TokenType::PRAGMA);
        keywords.insert("PRIMARY KEY".into(), TokenType::PRIMARY_KEY);
        keywords.insert("PROCEDURE".into(), TokenType::PROCEDURE);
        keywords.insert("OPERATOR".into(), TokenType::OPERATOR);
        keywords.insert("QUALIFY".into(), TokenType::QUALIFY);
        keywords.insert("RANGE".into(), TokenType::RANGE);
        keywords.insert("RECURSIVE".into(), TokenType::RECURSIVE);
        keywords.insert("REGEXP".into(), TokenType::RLIKE);
        keywords.insert("RENAME".into(), TokenType::RENAME);
        keywords.insert("REPLACE".into(), TokenType::REPLACE);
        keywords.insert("RETURNING".into(), TokenType::RETURNING);
        keywords.insert("REFERENCES".into(), TokenType::REFERENCES);
        keywords.insert("RIGHT".into(), TokenType::RIGHT);
        keywords.insert("RLIKE".into(), TokenType::RLIKE);
        keywords.insert("ROLLBACK".into(), TokenType::ROLLBACK);
        keywords.insert("ROLLUP".into(), TokenType::ROLLUP);
        keywords.insert("ROW".into(), TokenType::ROW);
        keywords.insert("ROWS".into(), TokenType::ROWS);
        keywords.insert("SCHEMA".into(), TokenType::SCHEMA);
        keywords.insert("SELECT".into(), TokenType::SELECT);
        keywords.insert("SEMI".into(), TokenType::SEMI);
        keywords.insert("SESSION".into(), TokenType::SESSION);
        keywords.insert("SESSION_USER".into(), TokenType::SESSION_USER);
        keywords.insert("SET".into(), TokenType::SET);
        keywords.insert("SETTINGS".into(), TokenType::SETTINGS);
        keywords.insert("SHOW".into(), TokenType::SHOW);
        keywords.insert("SIMILAR TO".into(), TokenType::SIMILAR_TO);
        keywords.insert("SOME".into(), TokenType::SOME);
        keywords.insert("SORT BY".into(), TokenType::SORT_BY);
        keywords.insert("SQL SECURITY".into(), TokenType::SQL_SECURITY);
        keywords.insert("STRAIGHT_JOIN".into(), TokenType::STRAIGHT_JOIN);
        keywords.insert("TABLE".into(), TokenType::TABLE);
        keywords.insert("TABLESAMPLE".into(), TokenType::TABLE_SAMPLE);
        keywords.insert("TEMP".into(), TokenType::TEMPORARY);
        keywords.insert("TEMPORARY".into(), TokenType::TEMPORARY);
        keywords.insert("THEN".into(), TokenType::THEN);
        keywords.insert("TRUE".into(), TokenType::TRUE);
        keywords.insert("TRUNCATE".into(), TokenType::TRUNCATE);
        keywords.insert("TRIGGER".into(), TokenType::TRIGGER);
        keywords.insert("UNION".into(), TokenType::UNION);
        keywords.insert("UNKNOWN".into(), TokenType::UNKNOWN);
        keywords.insert("UNNEST".into(), TokenType::UNNEST);
        keywords.insert("UNPIVOT".into(), TokenType::UNPIVOT);
        keywords.insert("UPDATE".into(), TokenType::UPDATE);
        keywords.insert("USE".into(), TokenType::USE);
        keywords.insert("USING".into(), TokenType::USING);
        keywords.insert("UUID".into(), TokenType::UUID);
        keywords.insert("VALUES".into(), TokenType::VALUES);
        keywords.insert("VIEW".into(), TokenType::VIEW);
        keywords.insert("VOLATILE".into(), TokenType::VOLATILE);
        keywords.insert("WHEN".into(), TokenType::WHEN);
        keywords.insert("WHERE".into(), TokenType::WHERE);
        keywords.insert("WINDOW".into(), TokenType::WINDOW);
        keywords.insert("WITH".into(), TokenType::WITH);
        keywords.insert("APPLY".into(), TokenType::APPLY);
        keywords.insert("ARRAY".into(), TokenType::ARRAY);
        keywords.insert("BIT".into(), TokenType::BIT);
        keywords.insert("BOOL".into(), TokenType::BOOLEAN);
        keywords.insert("BOOLEAN".into(), TokenType::BOOLEAN);
        keywords.insert("BYTE".into(), TokenType::TINYINT);
        keywords.insert("MEDIUMINT".into(), TokenType::MEDIUMINT);
        keywords.insert("INT1".into(), TokenType::TINYINT);
        keywords.insert("TINYINT".into(), TokenType::TINYINT);
        keywords.insert("INT16".into(), TokenType::SMALLINT);
        keywords.insert("SHORT".into(), TokenType::SMALLINT);
        keywords.insert("SMALLINT".into(), TokenType::SMALLINT);
        keywords.insert("HUGEINT".into(), TokenType::INT128);
        keywords.insert("UHUGEINT".into(), TokenType::UINT128);
        keywords.insert("INT2".into(), TokenType::SMALLINT);
        keywords.insert("INTEGER".into(), TokenType::INT);
        keywords.insert("INT".into(), TokenType::INT);
        keywords.insert("INT4".into(), TokenType::INT);
        keywords.insert("INT32".into(), TokenType::INT);
        keywords.insert("INT64".into(), TokenType::BIGINT);
        keywords.insert("INT128".into(), TokenType::INT128);
        keywords.insert("INT256".into(), TokenType::INT256);
        keywords.insert("LONG".into(), TokenType::BIGINT);
        keywords.insert("BIGINT".into(), TokenType::BIGINT);
        keywords.insert("INT8".into(), TokenType::TINYINT);
        keywords.insert("UINT".into(), TokenType::UINT);
        keywords.insert("UINT128".into(), TokenType::UINT128);
        keywords.insert("UINT256".into(), TokenType::UINT256);
        keywords.insert("DEC".into(), TokenType::DECIMAL);
        keywords.insert("DECIMAL".into(), TokenType::DECIMAL);
        keywords.insert("DECIMAL32".into(), TokenType::DECIMAL32);
        keywords.insert("DECIMAL64".into(), TokenType::DECIMAL64);
        keywords.insert("DECIMAL128".into(), TokenType::DECIMAL128);
        keywords.insert("DECIMAL256".into(), TokenType::DECIMAL256);
        keywords.insert("DECFLOAT".into(), TokenType::DECFLOAT);
        keywords.insert("BIGDECIMAL".into(), TokenType::BIGDECIMAL);
        keywords.insert("BIGNUMERIC".into(), TokenType::BIGDECIMAL);
        keywords.insert("BIGNUM".into(), TokenType::BIGNUM);
        keywords.insert("LIST".into(), TokenType::LIST);
        keywords.insert("MAP".into(), TokenType::MAP);
        keywords.insert("NULLABLE".into(), TokenType::NULLABLE);
        keywords.insert("NUMBER".into(), TokenType::DECIMAL);
        keywords.insert("NUMERIC".into(), TokenType::DECIMAL);
        keywords.insert("FIXED".into(), TokenType::DECIMAL);
        keywords.insert("REAL".into(), TokenType::FLOAT);
        keywords.insert("FLOAT".into(), TokenType::FLOAT);
        keywords.insert("FLOAT4".into(), TokenType::FLOAT);
        keywords.insert("FLOAT8".into(), TokenType::DOUBLE);
        keywords.insert("DOUBLE".into(), TokenType::DOUBLE);
        keywords.insert("DOUBLE PRECISION".into(), TokenType::DOUBLE);
        keywords.insert("JSON".into(), TokenType::JSON);
        keywords.insert("JSONB".into(), TokenType::JSONB);
        keywords.insert("CHAR".into(), TokenType::CHAR);
        keywords.insert("CHARACTER".into(), TokenType::CHAR);
        keywords.insert("CHAR VARYING".into(), TokenType::VARCHAR);
        keywords.insert("CHARACTER VARYING".into(), TokenType::VARCHAR);
        keywords.insert("NCHAR".into(), TokenType::NCHAR);
        keywords.insert("VARCHAR".into(), TokenType::VARCHAR);
        keywords.insert("VARCHAR2".into(), TokenType::VARCHAR);
        keywords.insert("NVARCHAR".into(), TokenType::NVARCHAR);
        keywords.insert("NVARCHAR2".into(), TokenType::NVARCHAR);
        keywords.insert("BPCHAR".into(), TokenType::BPCHAR);
        keywords.insert("STR".into(), TokenType::TEXT);
        keywords.insert("STRING".into(), TokenType::TEXT);
        keywords.insert("TEXT".into(), TokenType::TEXT);
        keywords.insert("LONGTEXT".into(), TokenType::LONGTEXT);
        keywords.insert("MEDIUMTEXT".into(), TokenType::MEDIUMTEXT);
        keywords.insert("TINYTEXT".into(), TokenType::TINYTEXT);
        keywords.insert("CLOB".into(), TokenType::TEXT);
        keywords.insert("LONGVARCHAR".into(), TokenType::TEXT);
        keywords.insert("BINARY".into(), TokenType::BINARY);
        keywords.insert("BLOB".into(), TokenType::VARBINARY);
        keywords.insert("LONGBLOB".into(), TokenType::LONGBLOB);
        keywords.insert("MEDIUMBLOB".into(), TokenType::MEDIUMBLOB);
        keywords.insert("TINYBLOB".into(), TokenType::TINYBLOB);
        keywords.insert("BYTEA".into(), TokenType::VARBINARY);
        keywords.insert("VARBINARY".into(), TokenType::VARBINARY);
        keywords.insert("TIME".into(), TokenType::TIME);
        keywords.insert("TIMETZ".into(), TokenType::TIMETZ);
        keywords.insert("TIME_NS".into(), TokenType::TIME_NS);
        keywords.insert("TIMESTAMP".into(), TokenType::TIMESTAMP);
        keywords.insert("TIMESTAMPTZ".into(), TokenType::TIMESTAMPTZ);
        keywords.insert("TIMESTAMPLTZ".into(), TokenType::TIMESTAMPLTZ);
        keywords.insert("TIMESTAMP_LTZ".into(), TokenType::TIMESTAMPLTZ);
        keywords.insert("TIMESTAMPNTZ".into(), TokenType::TIMESTAMPNTZ);
        keywords.insert("TIMESTAMP_NTZ".into(), TokenType::TIMESTAMPNTZ);
        keywords.insert("DATE".into(), TokenType::DATE);
        keywords.insert("DATETIME".into(), TokenType::DATETIME);
        keywords.insert("INT4RANGE".into(), TokenType::INT4RANGE);
        keywords.insert("INT4MULTIRANGE".into(), TokenType::INT4MULTIRANGE);
        keywords.insert("INT8RANGE".into(), TokenType::INT8RANGE);
        keywords.insert("INT8MULTIRANGE".into(), TokenType::INT8MULTIRANGE);
        keywords.insert("NUMRANGE".into(), TokenType::NUMRANGE);
        keywords.insert("NUMMULTIRANGE".into(), TokenType::NUMMULTIRANGE);
        keywords.insert("TSRANGE".into(), TokenType::TSRANGE);
        keywords.insert("TSMULTIRANGE".into(), TokenType::TSMULTIRANGE);
        keywords.insert("TSTZRANGE".into(), TokenType::TSTZRANGE);
        keywords.insert("TSTZMULTIRANGE".into(), TokenType::TSTZMULTIRANGE);
        keywords.insert("DATERANGE".into(), TokenType::DATERANGE);
        keywords.insert("DATEMULTIRANGE".into(), TokenType::DATEMULTIRANGE);
        keywords.insert("UNIQUE".into(), TokenType::UNIQUE);
        keywords.insert("VECTOR".into(), TokenType::VECTOR);
        keywords.insert("STRUCT".into(), TokenType::STRUCT);
        keywords.insert("SEQUENCE".into(), TokenType::SEQUENCE);
        keywords.insert("VARIANT".into(), TokenType::VARIANT);
        keywords.insert("ALTER".into(), TokenType::ALTER);
        keywords.insert("ANALYZE".into(), TokenType::ANALYZE);
        keywords.insert("CALL".into(), TokenType::COMMAND);
        keywords.insert("COMMENT".into(), TokenType::COMMENT);
        keywords.insert("EXPLAIN".into(), TokenType::COMMAND);
        keywords.insert("GRANT".into(), TokenType::GRANT);
        keywords.insert("REVOKE".into(), TokenType::REVOKE);
        keywords.insert("OPTIMIZE".into(), TokenType::COMMAND);
        keywords.insert("PREPARE".into(), TokenType::COMMAND);
        keywords.insert("RELEASE".into(), TokenType::COMMAND);
        keywords.insert("SAVEPOINT".into(), TokenType::COMMAND);
        keywords.insert("VACUUM".into(), TokenType::COMMAND);
        keywords.insert("USER-DEFINED".into(), TokenType::USERDEFINED);
        Self {
            single_tokens,
            keywords,
            quotes: pairs(&["'"]),
            identifiers: pairs(&["\""]),
            bit_strings: vec![],
            byte_strings: vec![],
            hex_strings: vec![],
            hex_string_whitespace: None,
            national_raw_strings: vec![],
            raw_strings: vec![],
            heredoc_strings: vec![],
            unicode_strings: vec![],
            unicode_identifiers: vec![],
            string_escapes: vec!["'".into()],
            byte_string_escapes: vec!["'".into()],
            identifier_escapes: vec![],
            hint_start: "/*+".into(),
            comments: vec![("--".into(), None), ("/*".into(), Some("*/".into()))],
            numeric_literals: BTreeMap::new(),
            var_single_tokens: vec![],
            commands: vec![
                TokenType::COMMAND,
                TokenType::EXECUTE,
                TokenType::FETCH,
                TokenType::SHOW,
                TokenType::RENAME,
            ],
            command_prefix_tokens: vec![TokenType::SEMICOLON, TokenType::BEGIN],
            tokens_preceding_hint: vec![
                TokenType::SELECT,
                TokenType::INSERT,
                TokenType::UPDATE,
                TokenType::DELETE,
            ],
            heredoc_tag_pattern: None,
            heredoc_tag_is_identifier: false,
            heredoc_string_alternative: TokenType::VAR,
            string_escapes_allowed_in_raw_strings: true,
            numeric_escapes: BTreeMap::new(),
            drop_unknown_escapes: false,
            numeric_escapes_are_bytes: false,
            lone_surrogate_replacement: String::new(),
            nested_comments: true,
            dash_comment_requires_boundary: false,
            comments_terminate_at_newline_only: false,
            unquoted_path_terminators: vec![],
            numbers_can_have_decimals: true,
            numbers_can_be_underscore_separated: false,
            identifiers_can_start_with_digit: false,
            unescaped_sequences: BTreeMap::new(),
            byte_strings_are_bytes: false,
        }
    }
}

/// The tag patterns the dialects use; other regexes cannot be represented.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeredocTagPattern {
    /// py: sqlglot/tokens.py::_IDENTIFIER_HEREDOC_TAG
    /// `[A-Za-z_\x80-\U0010ffff][A-Za-z_0-9\x80-\U0010ffff]*`
    Identifier,
    /// py: sqlglot/dialects/materialize.py::Tokenizer.HEREDOC_TAG_PATTERN `[^0-9$][^$]*`
    /// `[^0-9$][^$]*`
    Materialize,
    /// py: sqlglot/dialects/risingwave.py::Tokenizer.HEREDOC_TAG_PATTERN `\w+`
    /// `\w+`
    Risingwave,
}

impl HeredocTagPattern {
    /// Length of the tag matched at the start of `sql`, 0 when the pattern does not match.
    pub fn match_len(self, sql: &[char]) -> usize {
        let is_start = |c: char| c.is_ascii_alphabetic() || c == '_' || c as u32 >= 0x80;
        match (self, sql.first()) {
            (HeredocTagPattern::Identifier, Some(&first)) if is_start(first) => {
                1 + sql[1..]
                    .iter()
                    .take_while(|&&c| is_start(c) || c.is_ascii_digit())
                    .count()
            }
            (HeredocTagPattern::Materialize, Some(&first))
                if !first.is_ascii_digit() && first != '$' =>
            {
                1 + sql[1..].iter().take_while(|&&c| c != '$').count()
            }
            (HeredocTagPattern::Risingwave, _) => sql
                .iter()
                .take_while(|&&c| c.is_alphanumeric() || c == '_')
                .count(),
            _ => 0,
        }
    }
}

/// py: sqlglot/dialects/trino.py::Tokenizer.HEX_STRING_WHITESPACE `[^\S\x1c-\x1f]`
/// `[^\S\x1c-\x1f]`
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HexStringWhitespace {
    Trino,
}

impl HexStringWhitespace {
    /// Whether the regex removes this char.
    pub fn is_removed(self, c: char) -> bool {
        match self {
            HexStringWhitespace::Trino => {
                crate::tokenizer_core::py_isspace(c) && !matches!(c, '\u{1c}'..='\u{1f}')
            }
        }
    }
}

/// py: sqlglot/tokens.py::_convert_quotes for plain strings
/// Each plain string as a pair of itself.
fn pairs(items: &[&str]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|s| ((*s).to_owned(), (*s).to_owned()))
        .collect()
}
