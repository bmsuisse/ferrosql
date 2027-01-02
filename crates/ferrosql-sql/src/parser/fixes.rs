//! What the parser notes for the generator's fixes; see `docs/fixes.md`.

use crate::ast::{
    DType, FROM_DUCKDB, FROM_SPARK, GROUP_SYNTAX, GROUPED, GroupSyntax, Kind, LIKE_ESCAPE, NodeId,
    VALUE_WORD, VALUE_WORDS,
};
use crate::dialects::ParserClass;
use crate::generator::INTEGER_TYPES;

use super::Parser;

/// How a source reads an unquoted word of `VALUE_WORDS`, by its docs (docs/fixes.md): the
/// dialects, the words they read as a value where no column has the name, and the words which are
/// only values there. Any other word is a name to them; a dialect not listed is not known.
type Readings = (
    &'static [&'static str],
    &'static [&'static str],
    &'static [&'static str],
);
const WORD_READINGS: &[Readings] = &[
    (
        &["spark", "spark2", "databricks"],
        &[
            "current_date",
            "current_time",
            "current_timestamp",
            "current_user",
            "localtime",
            "session_user",
            "user",
        ],
        &[],
    ),
    (
        &["duckdb"],
        &[
            "current_catalog",
            "current_date",
            "current_role",
            "current_schema",
            "current_time",
            "current_timestamp",
            "current_user",
            "localtime",
            "localtimestamp",
            "session_user",
            "user",
        ],
        &[],
    ),
    (
        &["bigquery", "sqlite"],
        &[],
        &["current_date", "current_time", "current_timestamp"],
    ),
    (
        &["mysql", "snowflake"],
        &[],
        &[
            "current_date",
            "current_time",
            "current_timestamp",
            "current_user",
            "localtime",
            "localtimestamp",
        ],
    ),
    (
        &["tsql", "fabric"],
        &[],
        &[
            "current_date",
            "current_time",
            "current_timestamp",
            "current_user",
            "session_user",
            "system_user",
            "user",
        ],
    ),
    (
        &["presto"],
        &[],
        &[
            "current_date",
            "current_time",
            "current_timestamp",
            "current_user",
            "localtime",
            "localtimestamp",
        ],
    ),
    (
        &["trino"],
        &[],
        &[
            "current_catalog",
            "current_date",
            "current_role",
            "current_schema",
            "current_time",
            "current_timestamp",
            "current_user",
            "localtime",
            "localtimestamp",
        ],
    ),
];

impl Parser {
    /// Marks what Spark or Databricks wrote, a call or a type.
    pub(crate) fn note_spark(&mut self, node: NodeId) {
        if matches!(self.dialect.data.name, "spark" | "spark2" | "databricks") {
            self.ast[node].meta.insert(FROM_SPARK.into(), true);
        }
    }

    /// Marks the tables and unqualified columns whose name PostgreSQL reads as a value, where the
    /// source reads a name (`true`) or is not known (`false`).
    pub(super) fn note_value_words(&mut self, statements: &[Option<NodeId>]) {
        let dialect = self.dialect.data.name;
        let reading = WORD_READINGS
            .iter()
            .find(|(dialects, ..)| dialects.contains(&dialect));
        let marks: Vec<(NodeId, bool)> = statements
            .iter()
            .flatten()
            .flat_map(|&statement| self.ast.walk(statement, false))
            .filter_map(|node| {
                let column = match self.ast[node].kind {
                    Kind::Table => false,
                    Kind::Column if !self.ast.get(node, "table").truthy() => true,
                    _ => return None,
                };
                let name = self.ast.child(node, "this")?;
                if !self.ast.is(name, Kind::Identifier) || self.ast.get(name, "quoted").truthy() {
                    return None;
                }
                let word = self.ast.name(name).to_ascii_lowercase();
                if !VALUE_WORDS.contains(&word.as_str()) {
                    return None;
                }
                if !column {
                    return Some((name, true));
                }
                if word == "default" && self.is_default_keyword(node) {
                    return None;
                }
                let Some((_, either, value)) = reading else {
                    return Some((name, false));
                };
                if value.contains(&word.as_str())
                    || either.contains(&word.as_str()) && !self.in_column_scope(node, &word)
                {
                    return None;
                }
                Some((name, true))
            })
            .collect();
        for (name, known) in marks {
            self.ast[name].meta.insert(VALUE_WORD.into(), known);
        }
    }

    /// `VALUES (DEFAULT)` and `SET a = DEFAULT`, which some parsers read as a column.
    fn is_default_keyword(&self, column: NodeId) -> bool {
        let Some(parent) = self.ast[column].parent else {
            return false;
        };
        match self.ast[parent].kind {
            Kind::Tuple => true,
            Kind::EQ => self.ast[parent]
                .parent
                .is_some_and(|set| self.ast.is_any(set, &[Kind::Update, Kind::OnConflict])),
            _ => false,
        }
    }

    /// Whether a column named `word` can exist where `column` stands: a statement or query with a
    /// source holds it, outer ones included, or a parameter of its function has the name.
    fn in_column_scope(&self, column: NodeId, word: &str) -> bool {
        let mut child = column;
        while let Some(parent) = self.ast[child].parent {
            let arg = self.ast[child].arg_key.as_deref().unwrap_or("");
            match self.ast[parent].kind {
                // a default refers to no column
                Kind::DefaultColumnConstraint => return false,
                Kind::AlterColumn if arg == "default" => return false,
                // the columns of the table being defined, changed or indexed
                Kind::Schema | Kind::Alter | Kind::Index => return true,
                // `ORDER BY` after a set operation reads its output columns
                Kind::Union | Kind::Except | Kind::Intersect
                    if !matches!(arg, "this" | "expression" | "with_") =>
                {
                    return true;
                }
                Kind::Update | Kind::Delete | Kind::Merge if arg != "with_" => return true,
                // not the `VALUES` or query which fills the table
                Kind::Insert if matches!(arg, "conflict" | "where" | "returning") => return true,
                // a joined function reads the tables before it, a subquery without LATERAL does not
                Kind::Join if !self.ast.is(child, Kind::Subquery) => return true,
                // Spark reads the value before a parameter
                Kind::Create if arg == "expression" && self.dialect.data.name == "duckdb" => {
                    let function = self.ast.child(parent, "this");
                    let named = function.is_some_and(|function| {
                        self.ast.expressions(function).iter().any(|parameter| {
                            parameter
                                .as_node()
                                .and_then(|parameter| self.ast.child(parameter, "this"))
                                .is_some_and(|name| self.ast.name(name).eq_ignore_ascii_case(word))
                        })
                    });
                    if named {
                        return true;
                    }
                }
                _ => {
                    // a source sees neither its siblings nor, as a CTE, the query's
                    if !matches!(arg, "from_" | "joins" | "with_")
                        && (arg == "order" || self.ast.get(parent, "from_").truthy())
                    {
                        return true;
                    }
                }
            }
            child = parent;
        }
        // a part of a query, as `where("user = 'x'")` reads: its source is not known
        !self.ast.is_any(child, &[Kind::Query, Kind::DDL])
    }

    /// Presto and Trino type `DECIMAL '1.23'` by its digits, while a cast to `DECIMAL` has scale 0.
    pub(super) fn size_decimal_literal(&mut self, literal: NodeId, data_type: NodeId) {
        if !self.class.lineage().contains(&ParserClass::Presto)
            || !self.ast.is_type(data_type, &[DType::DECIMAL])
            || !self.ast.expressions(data_type).is_empty()
            || !self.ast.is_string(literal)
        {
            return;
        }
        // Trino allows `_` between digits, but not in a cast from a string.
        let text = self.ast.name(literal).replace('_', "");
        let digits = text.strip_prefix(['+', '-']).unwrap_or(&text);
        let (integer, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        let precision = integer.len() + fraction.len();
        let numeric = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
        if !(1..=38).contains(&precision) || !numeric(integer) || !numeric(fraction) {
            return;
        }
        let params = [precision, fraction.len()].map(|size| {
            let this = self.ast.number(&size.to_string());
            make!(self.ast, Kind::DataTypeParam, this)
        });
        self.ast.set(data_type, "expressions", params.to_vec());
        self.ast.set(literal, "this", text);
    }

    /// Marks the clauses of a DuckDB statement which its generator drops for other sources.
    pub(super) fn note_properties(&mut self, properties: &[NodeId], kinds: &[Kind]) {
        if self.dialect.data.name != "duckdb" {
            return;
        }
        for &property in properties {
            if self.ast.is_any(property, kinds) {
                self.ast[property].meta.insert(FROM_DUCKDB.into(), true);
            }
        }
    }

    /// Notes whether the backslash of a `LIKE` pattern escapes, as it does not in DuckDB.
    pub(super) fn note_like(&mut self, like: NodeId) {
        if !self.ast.is_any(like, &[Kind::Like, Kind::ILike]) {
            return;
        }
        let escapes = match self.dialect.data.name {
            "spark" | "spark2" | "databricks" | "hive" | "postgres" => true,
            "duckdb" => false,
            _ => return,
        };
        let pattern = self.ast.child(like, "expression");
        let backslash = pattern.is_some_and(|pattern| {
            self.ast.walk(pattern, false).any(|node| {
                (self.ast.is_string(node)
                    || self.ast.is_any(node, &[Kind::RawString, Kind::ByteString]))
                    && self.ast.name(node).contains('\\')
            })
        });
        if backslash {
            self.ast[like].meta.insert(LIKE_ESCAPE.into(), escapes);
        }
    }

    /// Notes where an integer cast was written: the engines differ on a fraction.
    pub(crate) fn note_cast(&mut self, cast: NodeId) {
        let source = match self.dialect.data.name {
            "spark" | "spark2" | "databricks" => FROM_SPARK,
            "duckdb" => FROM_DUCKDB,
            _ => return,
        };
        let to = self.ast.child(cast, "to");
        if to.is_some_and(|to| self.ast.is_type(to, &INTEGER_TYPES)) {
            self.ast[cast].meta.insert(source.into(), true);
        }
    }

    /// Records in `meta`, which trees do not compare, what a function call says about its source.
    pub(super) fn note_call(&mut self, mut call: NodeId) {
        use std::sync::OnceLock;
        const BIT_OUTER: u8 = 1 << 0;
        const BIT_LIKE: u8 = 1 << 1;
        const BIT_BITWISE: u8 = 1 << 2;
        const BIT_DUCKDB: u8 = 1 << 3;
        const BIT_SPARK: u8 = 1 << 4;
        const BIT_EXTRACT_RINT: u8 = 1 << 5;
        const BIT_DATE_TRUNC: u8 = 1 << 6;
        const BIT_REGEXP_REPLACE: u8 = 1 << 7;
        static TABLE: OnceLock<Vec<u8>> = OnceLock::new();
        let table = TABLE.get_or_init(|| {
            const OUTER: &[Kind] = &[
                Kind::Window,
                Kind::Filter,
                Kind::IgnoreNulls,
                Kind::RespectNulls,
            ];
            const MEANING: &[Kind] = &[
                Kind::Log,
                Kind::Anonymous,
                Kind::ArgMax,
                Kind::ArgMin,
                Kind::Dayname,
                Kind::Monthname,
                Kind::ArrayAgg,
                Kind::Avg,
                Kind::Quantile,
                Kind::Corr,
                Kind::RegrSlope,
                Kind::ArrayConcat,
                Kind::ArrayDistinct,
                Kind::ArrayPosition,
                Kind::GenerateSeries,
                Kind::IsNan,
                Kind::JSONKeys,
                Kind::TimeToUnix,
                Kind::UnixToTime,
                Kind::ToBinary,
                Kind::Hash,
                Kind::Extract,
                Kind::ArrayFilter,
                Kind::Transform,
                Kind::Left,
                Kind::Right,
                Kind::Substring,
                Kind::TimeToStr,
            ];
            const SPARK: &[Kind] = &[
                Kind::StrPosition,
                Kind::Quantile,
                Kind::Reduce,
                Kind::TimestampTrunc,
                Kind::ArrayFilter,
                Kind::Transform,
                Kind::MapContainsKey,
                Kind::ArrayPosition,
                Kind::TimeToStr,
                Kind::FromJson,
                Kind::StrToMap,
                Kind::ZipWith,
                Kind::Nanvl,
                Kind::RegexpSubstr,
                Kind::ArrayUnion,
                Kind::Negative,
                Kind::Elt,
                Kind::SubstringIndex,
                Kind::DateFromUnixDate,
                Kind::TimestampFromParts,
                Kind::CurrentTimezone,
                Kind::Dayname,
                Kind::Monthname,
                Kind::DateDiff,
                Kind::TimestampDiff,
                Kind::TimestampAdd,
                Kind::ConvertTimezone,
                Kind::AddMonths,
                Kind::DateBin,
                Kind::NextDay,
                Kind::UnixToStr,
                Kind::UnixSeconds,
                Kind::StrToUnix,
                Kind::TimeTrunc,
                Kind::CountIf,
                Kind::MonthsBetween,
            ];
            crate::ast::KIND_INFO
                .iter()
                .map(|info| {
                    let k = info.kind;
                    let mut bits = 0u8;
                    if OUTER.iter().any(|&t| k.is_subclass(t)) {
                        bits |= BIT_OUTER;
                    }
                    if k.is_subclass(Kind::Like) || k.is_subclass(Kind::ILike) {
                        bits |= BIT_LIKE;
                    }
                    if k.is_bitwise_binary() {
                        bits |= BIT_BITWISE;
                    }
                    if MEANING.iter().any(|&t| k.is_subclass(t)) {
                        bits |= BIT_DUCKDB;
                    }
                    if SPARK.iter().any(|&t| k.is_subclass(t)) {
                        bits |= BIT_SPARK;
                    }
                    if k.is_subclass(Kind::Extract) || k.is_subclass(Kind::Rint) {
                        bits |= BIT_EXTRACT_RINT;
                    }
                    if k.is_subclass(Kind::DateTrunc) {
                        bits |= BIT_DATE_TRUNC;
                    }
                    if k.is_subclass(Kind::RegexpReplace) {
                        bits |= BIT_REGEXP_REPLACE;
                    }
                    bits
                })
                .collect()
        });
        // `f(x) OVER (...)` and `f(x) FILTER (...)` arrive as the outer node.
        while table[self.ast[call].kind as usize] & BIT_OUTER != 0 {
            let Some(inner) = self.ast.child(call, "this") else {
                break;
            };
            call = inner;
        }
        let kind = self.ast[call].kind;
        let bits = table[kind as usize];
        if bits == 0 && !self.ast.is(call, Kind::Anonymous) {
            return;
        }
        if bits & BIT_LIKE != 0 {
            self.note_like(call);
        }
        // A bitwise operation written as a function stays grouped, whatever infix precedence says.
        if bits & BIT_BITWISE != 0 {
            self.ast[call].meta.insert(GROUPED.into(), true);
        }
        let dialect = self.dialect.data.name;
        if dialect == "duckdb" && bits & BIT_DUCKDB != 0 {
            self.ast[call].meta.insert(FROM_DUCKDB.into(), true);
        }
        if bits & BIT_SPARK != 0 {
            self.note_spark(call);
        }
        let is_anon = self.ast.is(call, Kind::Anonymous);
        if is_anon && crate::generator::fixes_duckdb::is_known_spark_fn(self.ast.name(call)) {
            self.note_spark(call);
        }
        // the fields of a date are named and counted differently; DuckDB has no `RINT`
        if bits & BIT_EXTRACT_RINT != 0
            || (is_anon
                && ["DATE_PART", "DATEPART", "WEEKDAY"]
                    .iter()
                    .any(|name| self.ast.name(call).eq_ignore_ascii_case(name)))
        {
            self.note_spark(call);
        }
        // parsed from elsewhere is `false`, as a tree built by hand keeps sqlglot's text
        if bits & BIT_DATE_TRUNC != 0 {
            let spark = matches!(dialect, "spark" | "spark2" | "databricks" | "hive");
            self.ast[call].meta.insert(FROM_SPARK.into(), spark);
        }
        if bits & BIT_REGEXP_REPLACE == 0 {
            return;
        }
        let refers = self
            .ast
            .child(call, "replacement")
            .filter(|&node| self.ast.is(node, Kind::Literal))
            .is_some_and(|node| self.ast.name(node).contains(['$', '\\']));
        if let Some(syntax) = GroupSyntax::of(dialect).filter(|_| refers) {
            self.ast[call]
                .meta
                .insert(GROUP_SYNTAX.into(), syntax.mark());
        }
    }
}
