//! Apache DataFusion dialect flags and dispatch tables, inheriting from PostgreSQL.

use super::data::{POSTGRES_DIALECTFLAGS, POSTGRES_GENERATORFLAGS, POSTGRES_PARSERFLAGS};
use super::{DialectFlags, Entry, GeneratorClass, GeneratorFlags, ParserClass, ParserFlags};
use crate::ast::{DType, Kind};
use crate::tokens::TokenType;

const DATAFUSION_BITWISE: &[(TokenType, Option<Entry<ParserClass>>)] = &[
    // DataFusion uses `^` for bitwise XOR rather than exponentiation.
    (TokenType::CARET, Some(Entry::Kind(Kind::BitwiseXor))),
    (TokenType::HASH, None),
];

const DATAFUSION_FUNCTIONS: &[(&str, Option<Entry<ParserClass>>)] = &[
    (
        "APPROX_DISTINCT",
        Some(Entry::FromArgList(Kind::ApproxDistinct)),
    ),
    ("ARRAY_APPEND", Some(Entry::FromArgList(Kind::ArrayAppend))),
    ("ARRAY_CONCAT", Some(Entry::FromArgList(Kind::ArrayConcat))),
    (
        "ARRAY_CONTAINS",
        Some(Entry::FromArgList(Kind::ArrayContains)),
    ),
    (
        "ARRAY_DISTINCT",
        Some(Entry::FromArgList(Kind::ArrayDistinct)),
    ),
    ("ARRAY_EXCEPT", Some(Entry::FromArgList(Kind::ArrayExcept))),
    ("ARRAY_HAS", Some(Entry::FromArgList(Kind::ArrayContains))),
    (
        "ARRAY_INTERSECT",
        Some(Entry::FromArgList(Kind::ArrayIntersect)),
    ),
    ("ARRAY_LENGTH", Some(Entry::FromArgList(Kind::ArraySize))),
    (
        "ARRAY_POSITION",
        Some(Entry::FromArgList(Kind::ArrayPosition)),
    ),
    (
        "ARRAY_REMOVE_ALL",
        Some(Entry::FromArgList(Kind::ArrayRemove)),
    ),
    (
        "ARRAY_REVERSE",
        Some(Entry::FromArgList(Kind::ArrayReverse)),
    ),
    ("ARRAY_SLICE", Some(Entry::FromArgList(Kind::ArraySlice))),
    ("ARRAY_SORT", Some(Entry::FromArgList(Kind::ArraySort))),
    (
        "ARRAY_TO_STRING",
        Some(Entry::FromArgList(Kind::ArrayToString)),
    ),
    ("ARRAY_UNION", Some(Entry::FromArgList(Kind::ArrayUnion))),
    ("ARROW_TYPEOF", Some(Entry::FromArgList(Kind::Typeof))),
    ("CONTAINS", Some(Entry::FromArgList(Kind::Contains))),
    ("DATE_BIN", Some(Entry::FromArgList(Kind::DateBin))),
    ("ENDS_WITH", Some(Entry::FromArgList(Kind::EndsWith))),
    ("FLATTEN", Some(Entry::FromArgList(Kind::Flatten))),
    ("FROM_UNIXTIME", Some(Entry::FromArgList(Kind::UnixToTime))),
    ("IFNULL", Some(Entry::FromArgList(Kind::Coalesce))),
    ("INSTR", Some(Entry::Ported(ParserClass::DataFusion))),
    ("LIST_APPEND", Some(Entry::FromArgList(Kind::ArrayAppend))),
    ("LIST_CONCAT", Some(Entry::FromArgList(Kind::ArrayConcat))),
    (
        "LIST_CONTAINS",
        Some(Entry::FromArgList(Kind::ArrayContains)),
    ),
    (
        "LIST_DISTINCT",
        Some(Entry::FromArgList(Kind::ArrayDistinct)),
    ),
    ("LIST_EXCEPT", Some(Entry::FromArgList(Kind::ArrayExcept))),
    ("LIST_HAS", Some(Entry::FromArgList(Kind::ArrayContains))),
    (
        "LIST_INTERSECT",
        Some(Entry::FromArgList(Kind::ArrayIntersect)),
    ),
    ("LIST_LENGTH", Some(Entry::FromArgList(Kind::ArraySize))),
    (
        "LIST_POSITION",
        Some(Entry::FromArgList(Kind::ArrayPosition)),
    ),
    ("LIST_PREPEND", Some(Entry::Ported(ParserClass::DataFusion))),
    (
        "LIST_REMOVE_ALL",
        Some(Entry::FromArgList(Kind::ArrayRemove)),
    ),
    ("LIST_REVERSE", Some(Entry::FromArgList(Kind::ArrayReverse))),
    ("LIST_SLICE", Some(Entry::FromArgList(Kind::ArraySlice))),
    ("LIST_SORT", Some(Entry::FromArgList(Kind::ArraySort))),
    ("LIST_UNION", Some(Entry::FromArgList(Kind::ArrayUnion))),
    ("MAKE_ARRAY", Some(Entry::Ported(ParserClass::DataFusion))),
    ("NAMED_STRUCT", Some(Entry::Ported(ParserClass::DataFusion))),
    ("NVL", Some(Entry::FromArgList(Kind::Coalesce))),
    ("REGEXP_COUNT", Some(Entry::FromArgList(Kind::RegexpCount))),
    ("REGEXP_LIKE", Some(Entry::FromArgList(Kind::RegexpLike))),
    ("SHA256", Some(Entry::Ported(ParserClass::DataFusion))),
    ("STARTS_WITH", Some(Entry::FromArgList(Kind::StartsWith))),
    ("STRPOS", Some(Entry::FromArgList(Kind::StrPosition))),
    (
        "TO_TIMESTAMP_MICROS",
        Some(Entry::Ported(ParserClass::DataFusion)),
    ),
    (
        "TO_TIMESTAMP_MILLIS",
        Some(Entry::Ported(ParserClass::DataFusion)),
    ),
    (
        "TO_TIMESTAMP_NANOS",
        Some(Entry::Ported(ParserClass::DataFusion)),
    ),
    (
        "TO_TIMESTAMP_SECONDS",
        Some(Entry::Ported(ParserClass::DataFusion)),
    ),
    ("TO_UNIXTIME", Some(Entry::FromArgList(Kind::TimeToUnix))),
];

const DATAFUSION_TYPE_MAPPING: &[(DType, &str)] = &[
    (DType::BINARY, "BYTEA"),
    (DType::BLOB, "BYTEA"),
    (DType::DATETIME, "TIMESTAMP"),
    (DType::DATETIME2, "TIMESTAMP"),
    (DType::DOUBLE, "DOUBLE"),
    (DType::FLOAT, "FLOAT"),
    (DType::LONGBLOB, "BYTEA"),
    (DType::LONGTEXT, "TEXT"),
    (DType::MEDIUMBLOB, "BYTEA"),
    (DType::MEDIUMTEXT, "TEXT"),
    (DType::NCHAR, "CHAR"),
    (DType::NVARCHAR, "VARCHAR"),
    (DType::ROWVERSION, "BYTEA"),
    (DType::SMALLDATETIME, "TIMESTAMP"),
    (DType::TIMESTAMPNTZ, "TIMESTAMP"),
    (DType::TINYBLOB, "BYTEA"),
    (DType::TINYINT, "TINYINT"),
    (DType::TINYTEXT, "TEXT"),
    (DType::UBIGINT, "BIGINT UNSIGNED"),
    (DType::UINT, "INT UNSIGNED"),
    (DType::USMALLINT, "SMALLINT UNSIGNED"),
    (DType::UTINYINT, "TINYINT UNSIGNED"),
    (DType::VARBINARY, "BYTEA"),
];

const DATAFUSION_TRANSFORMS: &[(Kind, Option<Entry<GeneratorClass>>)] = &[
    (Kind::ApproxDistinct, Some(Entry::Rename("APPROX_DISTINCT"))),
    (
        Kind::ArrayConcat,
        Some(Entry::Ported(GeneratorClass::DataFusion)),
    ),
    (Kind::ArrayRemove, Some(Entry::Rename("ARRAY_REMOVE_ALL"))),
    (
        Kind::BitwiseXor,
        Some(Entry::Ported(GeneratorClass::DataFusion)),
    ),
    (
        Kind::CountIf,
        Some(Entry::Ported(GeneratorClass::DataFusion)),
    ),
    (
        Kind::DateDiff,
        Some(Entry::Ported(GeneratorClass::DataFusion)),
    ),
    (
        Kind::FileFormatProperty,
        Some(Entry::Ported(GeneratorClass::DataFusion)),
    ),
    (
        Kind::MakeInterval,
        Some(Entry::Ported(GeneratorClass::DataFusion)),
    ),
    (Kind::Pow, Some(Entry::Ported(GeneratorClass::DataFusion))),
    (
        Kind::Select,
        Some(Entry::Ported(GeneratorClass::DataFusion)),
    ),
    (Kind::TimeToUnix, Some(Entry::Rename("TO_UNIXTIME"))),
    (Kind::TryCast, None),
    (
        Kind::TsOrDsDiff,
        Some(Entry::Ported(GeneratorClass::DataFusion)),
    ),
    (Kind::Typeof, Some(Entry::Rename("ARROW_TYPEOF"))),
    (
        Kind::UnixToTime,
        Some(Entry::Ported(GeneratorClass::DataFusion)),
    ),
    (Kind::Uuid, Some(Entry::Ported(GeneratorClass::DataFusion))),
];

pub(super) const DATAFUSION_METHODS: &[(Kind, GeneratorClass)] = &[
    (Kind::ArrayContains, GeneratorClass::DataFusion),
    (Kind::ArraySize, GeneratorClass::DataFusion),
    (Kind::DataType, GeneratorClass::DataFusion),
    (Kind::RegexpLike, GeneratorClass::DataFusion),
    (Kind::Star, GeneratorClass::DataFusion),
    (Kind::Struct, GeneratorClass::DataFusion),
];

pub(super) const DATAFUSION_PARSER_OVERRIDES: &[&str] = &[];
pub(super) const DATAFUSION_GENERATOR_OVERRIDES: &[&str] = &[];

pub(super) const DATAFUSION_DIALECTFLAGS: DialectFlags = DialectFlags {
    // DataFusion formats timestamps with chrono strftime rather than Postgres TO_CHAR patterns.
    time_format: "'%Y-%m-%d %H:%M:%S'",
    time_mapping: &[],
    inverse_time_mapping: &[],
    ..POSTGRES_DIALECTFLAGS
};

pub(super) const DATAFUSION_PARSERFLAGS: ParserFlags = ParserFlags {
    exponent: &[],
    bitwise: DATAFUSION_BITWISE,
    functions: DATAFUSION_FUNCTIONS,
    ..POSTGRES_PARSERFLAGS
};

pub(super) const DATAFUSION_GENERATORFLAGS: GeneratorFlags = GeneratorFlags {
    array_concat_is_var_len: true,
    array_size_dim_required: Some(false),
    cast_to_int_rounds: false,
    limit_fetch: "LIMIT",
    nvl2_supported: true,
    supports_median: true,
    try_supported: true,
    type_mapping: DATAFUSION_TYPE_MAPPING,
    transforms: DATAFUSION_TRANSFORMS,
    ..POSTGRES_GENERATORFLAGS
};
