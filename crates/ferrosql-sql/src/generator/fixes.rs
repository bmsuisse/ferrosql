use std::sync::OnceLock;

use crate::ast::{
    DType, FROM_DUCKDB, FROM_POSTGRES, FROM_SPARK, GROUP_SYNTAX, GROUPED, GroupSyntax, IS_DATE,
    KIND_INFO, KNOWN_UNIT, Kind, LIKE_ESCAPE, MASK_CLAUSE, NodeId, UNREACHED_TABLE, VALUE_WORD,
    VALUE_WORDS, Value, nodes,
};
use crate::dialects::GeneratorClass;

use super::{Generator, INTEGER_TYPES, Sql};
use crate::dialects::PropertiesLocation;
use crate::dialects::helpers::{TEXT_TYPES, int_value};
use crate::errors::SqlglotError;
use crate::expressions::Convert;
use crate::tokens::TokenType;

/// Meta keys of T-SQL date arithmetic: `CURRENT_DATE` is below, and the node is a date.
const HOLDS_DATE: &str = "holds_current_date";
const TAKES_DATE: &str = "takes_tsql_date";

/// `pg_get_keywords()` of PostgreSQL 18, categories R and T: no plain name (docs/fixes.md).
const POSTGRES_RESERVED: &[&str] = &[
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "asymmetric",
    "authorization",
    "binary",
    "both",
    "case",
    "cast",
    "check",
    "collate",
    "collation",
    "column",
    "concurrently",
    "constraint",
    "create",
    "cross",
    "current_catalog",
    "current_date",
    "current_role",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "default",
    "deferrable",
    "desc",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "false",
    "fetch",
    "for",
    "foreign",
    "freeze",
    "from",
    "full",
    "grant",
    "group",
    "having",
    "ilike",
    "in",
    "initially",
    "inner",
    "intersect",
    "into",
    "is",
    "isnull",
    "join",
    "lateral",
    "leading",
    "left",
    "like",
    "limit",
    "localtime",
    "localtimestamp",
    "natural",
    "not",
    "notnull",
    "null",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "outer",
    "overlaps",
    "placing",
    "primary",
    "references",
    "returning",
    "right",
    "select",
    "session_user",
    "similar",
    "some",
    "symmetric",
    "system_user",
    "table",
    "tablesample",
    "then",
    "to",
    "trailing",
    "true",
    "union",
    "unique",
    "user",
    "using",
    "variadic",
    "verbose",
    "when",
    "where",
    "window",
    "with",
];

#[derive(Clone, Copy, Debug)]
pub(super) enum FixDialect {
    Other,
    Databricks,
    Spark,
    DuckDb,
    Postgres,
    Tsql,
    Mysql,
    ClickHouse,
}

impl FixDialect {
    pub(super) fn of(name: &str) -> Self {
        match name {
            "databricks" => Self::Databricks,
            "spark" => Self::Spark,
            "duckdb" => Self::DuckDb,
            "postgres" => Self::Postgres,
            "tsql" | "fabric" => Self::Tsql,
            "mysql" => Self::Mysql,
            "clickhouse" => Self::ClickHouse,
            _ => Self::Other,
        }
    }
}

/// Per-dialect 1-byte table of `Kind`s that `fixed_sql` may inspect or rewrite.
pub(super) fn fixed_kinds(dialect: FixDialect) -> &'static [bool; KIND_INFO.len()] {
    const _: () = assert!((FixDialect::ClickHouse as usize) < 8);
    static CACHE: [OnceLock<[bool; KIND_INFO.len()]>; 8] = [const { OnceLock::new() }; 8];
    CACHE[dialect as usize].get_or_init(|| {
        let mut table = [false; KIND_INFO.len()];
        for info in &KIND_INFO {
            let kind = info.kind;
            let is_a = |base: Kind| kind == base || info.ancestors.contains(&base);
            let mut hit = is_a(Kind::RegexpReplace)
                || is_a(Kind::ArrayPosition)
                || matches!(
                    kind,
                    Kind::Like
                        | Kind::ILike
                        | Kind::Anonymous
                        | Kind::Window
                        | Kind::PositionalColumn
                        | Kind::Column
                        | Kind::Constraint
                        | Kind::Create
                        | Kind::Var
                        | Kind::WithinGroup
                        | Kind::PercentileCont
                        | Kind::PercentileDisc
                );
            hit |= match dialect {
                FixDialect::Tsql => matches!(kind, Kind::CurrentDate | Kind::Add | Kind::Sub),
                FixDialect::Mysql => is_a(Kind::Values),
                FixDialect::Postgres => {
                    is_a(Kind::Table)
                        || matches!(
                            kind,
                            Kind::IgnoreNulls
                                | Kind::Aliases
                                | Kind::Group
                                | Kind::Dot
                                | Kind::Bracket
                                | Kind::SqlSecurityProperty
                                | Kind::RegexpSplit
                                | Kind::Map
                                | Kind::VarMap
                                | Kind::StarMap
                                | Kind::ToMap
                                | Kind::StrToMap
                                | Kind::MapCat
                                | Kind::MapContainsKey
                                | Kind::MapDelete
                                | Kind::MapInsert
                                | Kind::MapKeys
                                | Kind::MapPick
                                | Kind::MapSize
                                | Kind::MapValues
                                | Kind::Cast
                                | Kind::TryCast
                                | Kind::Create
                                | Kind::DefaultColumnConstraint
                                | Kind::Ordered
                                | Kind::Inline
                                | Kind::Posexplode
                                | Kind::PosexplodeOuter
                                | Kind::ExplodeOuter
                                | Kind::_ExplodeOuter
                                | Kind::Lateral
                                | Kind::DataType
                        )
                }
                FixDialect::DuckDb => {
                    is_a(Kind::Table)
                        || matches!(
                            kind,
                            Kind::Aliases
                                | Kind::Cast
                                | Kind::TryCast
                                | Kind::Lateral
                                | Kind::Select
                                | Kind::Create
                                | Kind::DefaultColumnConstraint
                                | Kind::Inline
                                | Kind::PosexplodeOuter
                                | Kind::ExplodeOuter
                                | Kind::_ExplodeOuter
                                | Kind::Anonymous
                                | Kind::Explode
                                | Kind::Unnest
                                | Kind::PartitionedByProperty
                                | Kind::Property
                                | Kind::FileFormatProperty
                                | Kind::LocationProperty
                                | Kind::PartitionedByBucket
                                | Kind::PartitionByTruncate
                                | Kind::Reduce
                                | Kind::Update
                                | Kind::Merge
                                | Kind::DateTrunc
                                | Kind::TimestampTrunc
                                | Kind::IgnoreNulls
                                | Kind::TimeToStr
                                | Kind::Rint
                                | Kind::IntDiv
                                | Kind::Extract
                                | Kind::ArrayFilter
                                | Kind::Transform
                                | Kind::Quantile
                                | Kind::MapContainsKey
                                | Kind::StrToUnix
                                | Kind::SafeAdd
                                | Kind::SafeMultiply
                                | Kind::SafeSubtract
                                | Kind::RegexpSplit
                                | Kind::ArraySize
                                | Kind::FromJson
                                | Kind::AtTimeZone
                                | Kind::FromTimeZone
                                | Kind::ArrayPosition
                                | Kind::ArrayUnion
                                | Kind::ZipWith
                                | Kind::Nanvl
                                | Kind::RegexpSubstr
                                | Kind::Negative
                                | Kind::Elt
                                | Kind::SubstringIndex
                                | Kind::StrToMap
                                | Kind::DateFromUnixDate
                                | Kind::TimestampFromParts
                                | Kind::CurrentTimezone
                                | Kind::Dayname
                                | Kind::Monthname
                                | Kind::DateDiff
                                | Kind::TimestampDiff
                                | Kind::TimestampAdd
                                | Kind::ConvertTimezone
                                | Kind::AddMonths
                                | Kind::DateBin
                                | Kind::NextDay
                                | Kind::UnixToStr
                                | Kind::UnixSeconds
                                | Kind::TimeTrunc
                        )
                }
                FixDialect::Spark | FixDialect::Databricks => {
                    let spark = is_a(Kind::Table)
                        || is_a(Kind::ToMap)
                        || is_a(Kind::Paren)
                        || kind.spark_bitwise_level().is_some()
                        || matches!(
                            kind,
                            Kind::ArrayFilter
                                | Kind::Transform
                                | Kind::Left
                                | Kind::Right
                                | Kind::Substring
                                | Kind::DateTrunc
                                | Kind::TimestampTrunc
                                | Kind::Cast
                                | Kind::TryCast
                                | Kind::StrPosition
                        );
                    let dbx = matches!(dialect, FixDialect::Databricks)
                        && (is_a(Kind::Window)
                            || is_a(Kind::Filter)
                            || matches!(
                                kind,
                                Kind::Transaction
                                    | Kind::Create
                                    | Kind::DateAdd
                                    | Kind::DateDiff
                                    | Kind::ArgMax
                                    | Kind::ArgMin
                                    | Kind::Extract
                                    | Kind::Anonymous
                                    | Kind::Log
                                    | Kind::Dayname
                                    | Kind::Monthname
                                    | Kind::ArrayAgg
                                    | Kind::Corr
                                    | Kind::RegrSlope
                                    | Kind::Avg
                                    | Kind::Quantile
                                    | Kind::ArrayConcat
                                    | Kind::ArrayDistinct
                                    | Kind::ArrayPosition
                                    | Kind::GenerateSeries
                                    | Kind::IsNan
                                    | Kind::JSONKeys
                                    | Kind::TimeToUnix
                                    | Kind::UnixToTime
                                    | Kind::ToBinary
                                    | Kind::Hash
                            ));
                    spark || dbx
                }
                FixDialect::ClickHouse | FixDialect::Other => false,
            };
            table[kind as usize] = hit;
        }
        table
    })
}

impl Generator {
    pub(super) fn fixed_sql(&mut self, id: NodeId) -> Option<Sql> {
        if self.ast.is(id, Kind::RegexpReplace)
            && let Err(error) = self.rewrite_group_references(id)
        {
            return Some(Err(error));
        }
        if self.ast.is(id, Kind::ArrayPosition)
            && *self.ast.get(id, "zero_based") == Value::Bool(true)
            && self.dialect.data.name != "snowflake"
        {
            return Some(self.zero_based_position_sql(id));
        }
        if matches!(self.ast[id].kind, Kind::Like | Kind::ILike) {
            return self.like_escape_sql(id).transpose();
        }
        match (self.dialect.data.name, self.ast[id].kind) {
            // a time window of Spark's, which buckets rows (not DATE_PART / DATEPART / WEEKDAY)
            (name, Kind::Anonymous)
                if !name.is_empty()
                    && !self.class.lineage().contains(&GeneratorClass::Spark2)
                    && self.marked(id, FROM_SPARK)
                    && ["WINDOW", "SESSION_WINDOW", "WINDOW_TIME"]
                        .iter()
                        .any(|w| self.ast.name(id).eq_ignore_ascii_case(w)) =>
            {
                if let Err(error) = self.unsupported("Spark's time windows are not supported") {
                    return Some(Err(error));
                }
            }
            // no engine takes one, which an emulated `DISTINCT ON` can ask for under `*`
            (_, Kind::Window) if self.window_over_window(id) => {
                let message = "A window function in a window definition is not supported";
                if let Err(error) = self.unsupported(message) {
                    return Some(Err(error));
                }
            }
            // `CURRENT_DATE` needs SQL Server 2025, and `GETDATE()` is a datetime
            ("tsql" | "fabric", Kind::CurrentDate) if self.is_date(id) && self.takes_a_date(id) => {
                return Some(Ok("CAST(GETDATE() AS DATE)".to_owned()));
            }
            // SQL Server has no `+` or `-` on a date
            ("tsql" | "fabric", Kind::Add | Kind::Sub) => {
                if let Some(sql) = self.current_date_arithmetic(id).transpose() {
                    return Some(sql);
                }
            }
            // Bare `BEGIN` opens a compound statement in Databricks
            ("databricks", Kind::Transaction) if self.ast.get(id, "modes").items().is_empty() => {
                return Some(Ok("BEGIN TRANSACTION".to_owned()));
            }
            ("databricks", Kind::Create) => {
                if let Err(error) = self.fit_temporary_table(id) {
                    return Some(Err(error));
                }
            }
            (name, Kind::PositionalColumn) if name != "duckdb" => {
                if let Err(error) = self.unsupported("Columns by position are not supported") {
                    return Some(Err(error));
                }
            }
            (_, Kind::Column) if self.marked(id, UNREACHED_TABLE) => {
                if let Err(error) =
                    self.unsupported("A table name does not reach past this pipe operator")
                {
                    return Some(Err(error));
                }
            }
            // PostgreSQL 19 has it for window functions, where that version is asked for
            ("postgres", Kind::IgnoreNulls)
                if self.given_version_from((19, 0, 0)) && self.skips_nulls_in_window(id) =>
            {
                return Some(
                    self.sql_key(id, "this")
                        .map(|this| format!("{this} IGNORE NULLS")),
                );
            }
            // Written all the same: dropping a mask or a row filter would show what it hides
            (name, Kind::Constraint | Kind::Create | Kind::Var)
                if name != "databricks" && self.is_databricks_only(id) =>
            {
                if let Err(error) = self.unsupported("A Databricks clause is not supported") {
                    return Some(Err(error));
                }
            }
            _ => {}
        }
        if self.ast.is(id, Kind::Table)
            && matches!(self.dialect.data.name, "spark" | "databricks")
            && let Err(error) = self.time_travel(id)
        {
            return Some(Err(error));
        }
        if matches!(self.dialect.data.name, "duckdb" | "postgres") {
            match self.strict_sql(id) {
                Ok(None) => (),
                written => return written.transpose(),
            }
        }
        if self.ast.is(id, Kind::Values)
            && self.dialect.data.name == "mysql"
            && self.ast[id].parent.is_none()
        {
            return Some(self.values_statement_sql(id));
        }
        let percentile = matches!(
            self.ast[id].kind,
            Kind::WithinGroup | Kind::PercentileCont | Kind::PercentileDisc
        );
        if percentile && self.has_two_percentile_arguments(id) {
            return Some(self.withingroup_sql(id));
        }
        if percentile && self.dialect.data.name == "clickhouse" {
            return self.clickhouse_percentile_sql(id).transpose();
        }
        let written = match self.dialect.data.name {
            "databricks" => self.databricks_sql(id).and_then(|sql| match sql {
                None => self.spark_sql(id),
                sql => Ok(sql),
            }),
            "spark" => self.spark_sql(id),
            "duckdb" => self.duckdb_sql(id),
            _ => return None,
        };
        written.transpose()
    }

    /// Some dialects rewrite a CREATE (`SELECT INTO`, a temporary view, no column list) and leave
    /// Databricks clauses out on the way. Without a mask or a row filter a table shows what it hid.
    pub(super) fn create_reporting_dropped(&mut self, id: NodeId) -> Sql {
        let clauses: Vec<NodeId> = ["this", "properties"]
            .iter()
            .filter_map(|key| self.ast.child(id, key))
            .flat_map(|child| self.ast.find_all(child, &[Kind::Var], true))
            .filter(|&var| self.is_databricks_only(var))
            .collect();
        let sql = self.dispatch_node(id)?;
        if !clauses.is_empty() {
            let written = self.words(&sql);
            for clause in clauses {
                let clause = self.words(self.ast.name(clause));
                let kept = written
                    .as_ref()
                    .zip(clause)
                    .is_some_and(|(written, clause)| {
                        written.windows(clause.len()).any(|words| words == clause)
                    });
                if !kept {
                    self.unsupported(
                        "A Databricks clause, a mask or row filter among them, is dropped",
                    )?;
                }
            }
        }
        Ok(sql)
    }

    /// The tokens of `sql`, so that white space does not count and a comment is no code.
    fn words(&self, sql: &str) -> Option<Vec<(TokenType, String)>> {
        let tokens = self.dialect.tokenize(sql).ok()?;
        Some(
            tokens
                .into_iter()
                .map(|token| (token.token_type, token.text.to_string()))
                .collect(),
        )
    }

    fn is_databricks_only(&self, id: NodeId) -> bool {
        match self.ast[id].kind {
            Kind::Create => self.ast.text(id, "kind") == "FLOW",
            Kind::Var => self.ast[id].parent.is_some_and(|parent| {
                self.ast.is(parent, Kind::Properties)
                    || self.ast.is(parent, Kind::ColumnConstraint)
                        && self.ast[id].meta.get(MASK_CLAUSE).truthy()
            }),
            _ => self.ast.expressions(id).iter().any(|item| {
                item.as_node().is_some_and(|item| {
                    self.ast.is(item, Kind::Anonymous)
                        && self.ast.name(item).eq_ignore_ascii_case("EXPECT")
                })
            }),
        }
    }

    fn given_version_from(&self, min: (i64, i64, i64)) -> bool {
        // without one the version is the highest there is
        self.dialect.version.0 != i64::MAX && self.dialect.version >= min
    }

    /// Databricks has temporary tables from 18.1 on, and not on dedicated clusters. So a `CTAS`
    /// is one as the version asked for says, or without one where it was written for Databricks,
    /// and a view, which runs everywhere, otherwise.
    pub(crate) fn keeps_temporary_table(&self, id: NodeId) -> bool {
        self.ast.child(id, "expression").is_none()
            || match self.dialect.version.0 {
                i64::MAX => self.marked(id, FROM_SPARK),
                _ => self.given_version_from((18, 1, 0)),
            }
    }

    fn window_over_window(&self, id: NodeId) -> bool {
        let partitions = self.ast.get(id, "partition_by").items().iter();
        partitions
            .filter_map(Value::as_node)
            .chain(self.ast.child(id, "order"))
            .any(|key| {
                let inner = self.ast.find(key, &[Kind::Window, Kind::Query], true);
                inner.is_some_and(|inner| self.ast.is(inner, Kind::Window))
            })
    }

    /// Databricks has no `IF NOT EXISTS` or `ON COMMIT` on a temporary table, which keeps its rows.
    /// The view written instead of one has neither.
    fn fit_temporary_table(&mut self, id: NodeId) -> Result<(), SqlglotError> {
        if !self.ast.text(id, "kind").eq_ignore_ascii_case("TABLE") {
            return Ok(());
        }
        let Some(properties) = self.ast.child(id, "properties") else {
            return Ok(());
        };
        let properties = self.nodes(properties, "expressions");
        let temporary = |&property| self.ast.is(property, Kind::TemporaryProperty);
        if !properties.iter().any(temporary) {
            return Ok(());
        }
        if self.flag(id, "exists") {
            self.ast.set(id, "exists", Value::None);
            self.unsupported("IF NOT EXISTS on a temporary table")?;
        }
        for property in properties {
            if !self.ast.is(property, Kind::OnCommitProperty) {
                continue;
            }
            match self.flag(property, "delete") {
                true => self.unsupported("ON COMMIT DELETE ROWS")?,
                false => {
                    self.ast.pop(property);
                }
            }
        }
        Ok(())
    }

    /// `+` or `-` with `CURRENT_DATE` for SQL Server. `None` to write it as it stands.
    fn current_date_arithmetic(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(left), Some(right)) =
            (self.ast.child(id, "this"), self.ast.child(id, "expression"))
        else {
            return Ok(None);
        };
        if !self.holds_current_date(id) {
            return Ok(None);
        }
        let add = self.ast.is(id, Kind::Add);
        let (date_left, date_right) = (self.is_date(left), self.is_date(right));
        if !add && date_left && date_right {
            // T-SQL adds no number to a `date`: the sums on both sides become `DATEADD` too
            let sums: Vec<NodeId> = [left, right]
                .iter()
                .flat_map(|&side| self.ast.find_all(side, &[Kind::Add, Kind::Sub], true))
                .collect();
            for sum in sums {
                self.ast[sum].meta.insert(HOLDS_DATE.into(), true);
            }
            let (left, right) = (self.sql(left)?, self.sql(right)?);
            return Ok(Some(format!("DATEDIFF(DAY, {right}, {left})")));
        }
        if self.is_date(id) && self.takes_a_date(id) {
            let (date, days) = match date_left {
                true => (left, right),
                false => (right, left),
            };
            let mut count = self.sql(days)?;
            if !add {
                count = match self.ast[days].kind {
                    Kind::Literal | Kind::Paren => format!("-{count}"),
                    _ => format!("-({count})"),
                };
            }
            let date = self.sql(date)?;
            return Ok(Some(format!("DATEADD(DAY, {count}, {date})")));
        }
        // the generator writes a chain of one operator without asking for its links
        if matches!(self.ast[left].kind, Kind::Add | Kind::Sub) {
            let operator = if add { "+" } else { "-" };
            let (left, right) = (self.sql(left)?, self.sql(right)?);
            return Ok(Some(format!("{left} {operator} {right}")));
        }
        Ok(None)
    }

    fn holds_current_date(&mut self, id: NodeId) -> bool {
        if !std::mem::replace(&mut self.dates_marked, true) {
            let mut root = id;
            while let Some(parent) = self.ast[root].parent {
                root = parent;
            }
            let dates: Vec<NodeId> = self
                .ast
                .find_all(root, &[Kind::CurrentDate], true)
                .collect();
            for date in dates {
                let mut node = Some(date);
                while let Some(id) = node.filter(|&id| !self.marked(id, HOLDS_DATE)) {
                    self.ast[id].meta.insert(HOLDS_DATE.into(), true);
                    node = self.ast[id].parent;
                }
            }
        }
        self.marked(id, HOLDS_DATE)
    }

    pub(super) fn marked(&self, id: NodeId, key: &str) -> bool {
        self.ast[id].meta.get(key).truthy()
    }

    /// Whether `id` is certainly a date: `CURRENT_DATE`, a cast to `DATE`, or days added to one
    /// of them. Kept on the node, as every level of a chain of sums asks again.
    fn is_date(&mut self, id: NodeId) -> bool {
        if let &Value::Bool(known) = self.ast[id].meta.get(IS_DATE) {
            return known;
        }
        let this = self.ast.child(id, "this");
        let other = self.ast.child(id, "expression");
        let known = match (self.ast[id].kind, this, other) {
            (Kind::CurrentDate, None, _) => true,
            (Kind::Cast | Kind::TryCast, ..) => self.ast.is_type(id, &[DType::DATE]),
            (Kind::Paren, Some(this), _) => self.is_date(this),
            (Kind::Add, Some(left), Some(right)) => {
                self.counts_days(right, true) && self.is_date(left)
                    || self.counts_days(left, true) && self.is_date(right)
            }
            (Kind::Sub, Some(left), Some(right)) => {
                self.counts_days(right, false) && self.is_date(left)
            }
            _ => false,
        };
        self.ast[id].meta.insert(IS_DATE.into(), known);
        known
    }

    /// Whether the date at `id` may be written as a T-SQL `date`: only where one is certainly
    /// accepted. Elsewhere `GETDATE()`, a `datetime`, stays.
    fn takes_a_date(&mut self, id: NodeId) -> bool {
        const DATE_UNITS: [&str; 5] = ["DAY", "WEEK", "MONTH", "QUARTER", "YEAR"];
        if let &Value::Bool(known) = self.ast[id].meta.get(TAKES_DATE) {
            return known;
        }
        let parent = self.ast[id]
            .parent
            .map(|parent| (parent, self.ast[parent].kind));
        let known = match parent {
            None => true,
            Some((parent, kind)) => match kind {
                Kind::Paren | Kind::Alias => self.takes_a_date(parent),
                // a column of the result; one of a subquery may be computed with
                Kind::Select => {
                    // `ORDER BY` repeats what `DISTINCT` selects
                    self.ast[parent].parent.is_none()
                        && self.ast.child(parent, "distinct").is_none()
                        && !self.groups_by_today(id)
                }
                Kind::Cast | Kind::TryCast => {
                    self.ast.is_type(parent, TEXT_TYPES) && !self.groups_by_today(id)
                }
                Kind::Add | Kind::Sub if self.is_date(parent) => self.takes_a_date(parent),
                // the other side of a `DATEDIFF`
                Kind::Sub => ["this", "expression"].iter().all(|key| {
                    let side = self.ast.child(parent, key);
                    side.is_some_and(|side| self.is_date(side))
                }),
                Kind::DateAdd | Kind::DateSub | Kind::DateTrunc | Kind::TimestampTrunc => {
                    self.ast.child(parent, "this") == Some(id)
                        && self.ast.child(parent, "unit").is_none_or(|unit| {
                            let unit = self.ast.name(unit);
                            DATE_UNITS
                                .iter()
                                .any(|date| unit.eq_ignore_ascii_case(date))
                        })
                        && self.takes_a_date(parent)
                }
                _ => {
                    kind != Kind::Is
                        && self.ast.is(parent, Kind::Predicate)
                        && !self.groups_by_today(id)
                }
            },
        };
        self.ast[id].meta.insert(TAKES_DATE.into(), known);
        known
    }

    /// Whether the query of `id` groups by `CURRENT_DATE`: it must be written the same everywhere.
    fn groups_by_today(&self, id: NodeId) -> bool {
        self.ast
            .find_ancestor(id, &[Kind::Select])
            .and_then(|select| self.ast.child(select, "group"))
            .is_some_and(|group| {
                let mut dates = self.ast.find_all(group, &[Kind::CurrentDate], true);
                dates.next().is_some()
            })
    }

    /// A number of days. A column is one when added, as two dates cannot be.
    fn counts_days(&self, id: NodeId, added: bool) -> bool {
        match self.ast[id].kind {
            Kind::Literal => {
                !self.ast.is_string(id) && self.ast.name(id).bytes().all(|b| b.is_ascii_digit())
            }
            Kind::Placeholder | Kind::Parameter => true,
            Kind::Column => added,
            Kind::Neg | Kind::Paren | Kind::Add | Kind::Sub | Kind::Mul => ["this", "expression"]
                .iter()
                .filter_map(|key| self.ast.child(id, key))
                .all(|child| self.counts_days(child, added)),
            _ => false,
        }
    }

    fn skips_nulls_in_window(&self, id: NodeId) -> bool {
        // Not `FIRST_VALUE` and its kin, where sqlglot's tests expect the warning
        const FUNCTIONS: &[Kind] = &[Kind::Lag, Kind::Lead];
        let node = &self.ast[id];
        node.parent
            .is_some_and(|parent| self.ast.is(parent, Kind::Window))
            && self
                .ast
                .child(id, "this")
                .is_some_and(|this| self.ast.is_any(this, FUNCTIONS))
    }

    /// What DuckDB and PostgreSQL do not read as sqlglot writes it (docs/fixes.md). `None` goes
    /// on the usual way, after a warning or a change to the tree.
    fn strict_sql(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let postgres = self.dialect.data.name == "postgres";
        match self.ast[id].kind {
            Kind::Aliases if self.ast.expressions(id).len() > 1 => {
                return self.several_aliases_sql(id);
            }
            Kind::Group if postgres => return self.group_by_all_sql(id),
            // PostgreSQL takes a field or an index of a name or of parentheses only
            Kind::Dot | Kind::Bracket if postgres => {
                if let Some(base) = self.ast.child(id, "this")
                    && !self.takes_field(base)
                {
                    let paren = self.ast.paren(base, false);
                    self.ast.set(id, "this", paren);
                }
            }
            Kind::SqlSecurityProperty if postgres => return self.security_sql(id),
            Kind::RegexpSplit if postgres => {
                // Spark's limit of 0 or less is no limit
                let limit = self
                    .ast
                    .child(id, "limit")
                    .filter(|&limit| !self.ast.is(limit, Kind::Neg) && self.ast.name(limit) != "0");
                if limit.is_some() {
                    self.unsupported("A split with a limit is not supported")?;
                } else {
                    let args = ["this", "expression"].map(|key| self.ast.get(id, key).clone());
                    return self.func("REGEXP_SPLIT_TO_ARRAY", &args).map(Some);
                }
            }
            Kind::Map
            | Kind::VarMap
            | Kind::StarMap
            | Kind::ToMap
            | Kind::StrToMap
            | Kind::MapCat
            | Kind::MapContainsKey
            | Kind::MapDelete
            | Kind::MapInsert
            | Kind::MapKeys
            | Kind::MapPick
            | Kind::MapSize
            | Kind::MapValues
                if postgres =>
            {
                self.unsupported("STRUCT and MAP types are not supported")?;
            }
            Kind::Table => {
                self.time_travel(id)?;
                return self.generator_source_sql(id);
            }
            Kind::Cast | Kind::TryCast if self.ast[id].meta.get(FROM_SPARK).truthy() => {
                return self.integer_cast_sql(id, true);
            }
            Kind::Lateral if !postgres => {
                self.lateral_inline_outer(id)?;
                self.name_generator_columns(id)?;
            }
            Kind::Select if !postgres => self.star_over_struct(id)?,
            Kind::Create => self.fix_function(id)?,
            Kind::DefaultColumnConstraint
                if self
                    .ast
                    .find_ancestor(id, &[Kind::UserDefinedFunction])
                    .is_some() =>
            {
                let refers = self
                    .ast
                    .find_all(id, &[Kind::Column], true)
                    .any(|column| !self.is_value_word(column));
                if refers {
                    self.unsupported("A default which refers to a column is not supported")?;
                }
                if !postgres {
                    return Ok(Some(format!(":= {}", self.sql_key(id, "this")?)));
                }
            }
            Kind::Ordered if postgres => {
                let all = self.ast.child(id, "this").is_some_and(|key| {
                    self.ast.is(key, Kind::Var) && self.ast.name(key).eq_ignore_ascii_case("ALL")
                });
                if all {
                    self.unsupported("ORDER BY ALL is not supported")?;
                }
            }
            Kind::Inline if !postgres => {
                let parent = self.ast[id].parent;
                let is = |kind| parent.is_some_and(|parent| self.ast.is(parent, kind));
                let (select, alias) = (is(Kind::Select), is(Kind::Alias));
                if select || alias {
                    let array = self.sql_key(id, "this")?;
                    return Ok(Some(match select {
                        true => format!("UNNEST({array}, max_depth := 2)"),
                        false => format!("STRUCT_EXTRACT_AT(UNNEST({array}), 1)"),
                    }));
                }
            }
            Kind::Inline
            | Kind::Posexplode
            | Kind::PosexplodeOuter
            | Kind::ExplodeOuter
            | Kind::_ExplodeOuter
                if postgres =>
            {
                self.unsupported("INLINE, POSEXPLODE and EXPLODE_OUTER are not supported")?;
            }
            // What reaches the output as a call: DuckDB has no such function
            Kind::PosexplodeOuter | Kind::ExplodeOuter | Kind::_ExplodeOuter => {
                self.unsupported("EXPLODE_OUTER and POSEXPLODE_OUTER are not supported")?;
            }
            Kind::Anonymous
                if !postgres
                    && self
                        .ast
                        .text(id, "this")
                        .eq_ignore_ascii_case("INLINE_OUTER") =>
            {
                self.unsupported("INLINE_OUTER is not supported")?;
            }
            // ponytail: only a map written out is known to be one, as no types are at hand
            Kind::Explode | Kind::Unnest if !postgres => {
                let first = self.ast.expressions(id).first().and_then(Value::as_node);
                let value = self.ast.child(id, "this").or(first);
                let maps = [Kind::Map, Kind::VarMap, Kind::StarMap];
                if value.is_some_and(|value| self.ast.is_any(value, &maps)) {
                    self.unsupported("UNNEST of a MAP is not supported")?;
                }
            }
            Kind::Lateral if postgres => {
                let call = self.ast.child(id, "this");
                let columns = self.ast.child(id, "alias");
                if self.flag(id, "view") {
                    self.unsupported("LATERAL VIEW is not supported")?;
                } else if call.is_some_and(|call| self.ast.is(call, Kind::Explode))
                    && columns.is_some_and(|alias| self.nodes(alias, "columns").len() > 1)
                {
                    self.unsupported("Several column aliases for one generator are not supported")?;
                }
            }
            Kind::DataType if postgres && self.ast.is_type(id, &[DType::STRUCT, DType::MAP]) => {
                self.unsupported("STRUCT and MAP types are not supported")?;
            }
            _ => (),
        }
        Ok(None)
    }

    /// `EXPLODE(m) AS (k, v)` and the like: DuckDB unnests each column of its own, side by side.
    fn several_aliases_sql(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let names = self.nodes(id, "expressions");
        if self.dialect.data.name == "duckdb"
            && let Some(call) = self.ast.child(id, "this")
        {
            if let Some(columns) = self.unnested_columns_sql(call, &names)? {
                return Ok(Some(columns));
            }
            // Two columns of a `POSEXPLODE` are written the usual way
            if self.ast.is(call, Kind::Posexplode) && names.len() == 2 {
                return Ok(None);
            }
        }
        self.unsupported("Several column aliases for one expression are not supported")?;
        Ok(None)
    }

    /// Spark calls the column of `explode` `col`, those of a map `key` and `value`, and DuckDB only
    /// knows a name which is written.
    fn name_generator_columns(&mut self, source: NodeId) -> Result<(), SqlglotError> {
        let Some(call) = self.ast.child(source, "this") else {
            return Ok(());
        };
        if !self.ast.is(call, Kind::Explode) || self.ast.is(call, Kind::Posexplode) {
            return Ok(());
        }
        let alias = self.ast.child(source, "alias");
        // `LATERAL VIEW` without a table name is in no parsed query
        if alias.is_none() && self.flag(source, "view") {
            return Ok(());
        }
        if alias.is_some_and(|alias| !self.nodes(alias, "columns").is_empty()) {
            return Ok(());
        }
        let maps = [Kind::Map, Kind::VarMap, Kind::StarMap, Kind::MapFromEntries];
        let map = self.ast.child(call, "this").is_some_and(|value| {
            self.ast.is_any(value, &maps) || self.ast.is_type(value, &[DType::MAP])
        });
        let names: &[&str] = if map { &["key", "value"] } else { &["col"] };
        let mut columns = Vec::with_capacity(names.len());
        for &name in names {
            columns.push(self.ast.identifier(name, None));
        }
        let alias = match alias {
            Some(alias) => alias,
            None => {
                // one name for each source of the query
                let parent = self.ast[source].parent;
                let join = parent.filter(|&parent| self.ast.is(parent, Kind::Join));
                let name = match join.and_then(|join| self.ast[join].index) {
                    Some(at) => format!("_u_{at}"),
                    None => "_u".to_owned(),
                };
                let name = self.ast.identifier(&name, None);
                let alias = self.ast.create(Kind::TableAlias, [("this", name.into())]);
                self.ast.set(source, "alias", alias);
                alias
            }
        };
        self.ast.set(alias, "columns", columns);
        Ok(())
    }

    /// Whether `value` may be written twice. One with a query inside may hold the same rewrite,
    /// and the text would double with each level.
    pub(super) fn repeatable(&mut self, value: NodeId) -> Result<bool, SqlglotError> {
        let nests = [Kind::Query, Kind::AggFunc];
        Ok(self.ast.find(value, &nests, true).is_none() && !self.volatile(value)?)
    }

    /// `LATERAL inline_outer(x)`: the `inline` of a list which has a row of NULLs when empty.
    fn lateral_inline_outer(&mut self, lateral: NodeId) -> Result<(), SqlglotError> {
        let call = self.ast.child(lateral, "this");
        let Some(call) = call.filter(|&call| self.is_inline_outer(call)) else {
            return Ok(());
        };
        let value = self.ast.expressions(call).first().and_then(Value::as_node);
        let Some(value) = value.filter(|_| !self.flag(lateral, "view")) else {
            return Ok(());
        };
        if !self.repeatable(value)? {
            return Ok(());
        }
        let again = self.ast.copy(value);
        let length = self.ast.create(
            Kind::Anonymous,
            [("this", "LEN".into()), ("expressions", vec![again].into())],
        );
        let zero = Convert::Node(self.ast.number("0"));
        let filled = self.ast.binop(length, Kind::GT, &zero, false);
        let value = self.ast.copy(value);
        let branch = self
            .ast
            .create(Kind::If, [("this", filled.into()), ("true", value.into())]);
        let null = self.ast.create(Kind::Null, []);
        let row = self
            .ast
            .create(Kind::Array, [("expressions", vec![null].into())]);
        let rows = self.ast.create(
            Kind::Case,
            [("ifs", vec![branch].into()), ("default", row.into())],
        );
        let inline = self.ast.create(Kind::Inline, [("this", rows.into())]);
        self.ast.set(lateral, "this", inline);
        Ok(())
    }

    /// A generator as a source: `FROM EXPLODE(m) AS t(k, v)`.
    fn generator_source_sql(&mut self, table: NodeId) -> Result<Option<String>, SqlglotError> {
        let duckdb = self.dialect.data.name == "duckdb";
        if duckdb {
            self.name_generator_columns(table)?;
        }
        let Some(call) = self.ast.child(table, "this") else {
            return Ok(None);
        };
        let inline_outer = self.is_inline_outer(call);
        let inline = self.ast.is(call, Kind::Inline) || inline_outer;
        let more = ["joins", "laterals", "pivots", "sample"];
        if !(inline || self.ast.is(call, Kind::Explode))
            || more.iter().any(|key| self.flag(table, key))
        {
            return Ok(None);
        }
        let alias = self.ast.child(table, "alias");
        let names = alias.map_or_else(Vec::new, |alias| self.nodes(alias, "columns"));
        let outer = self.ast.is(call, Kind::ExplodeOuter) && !self.ast.is(call, Kind::Posexplode);
        // what DuckDB reads as written: the fields of a struct and the NULL row of an outer call
        let whole = duckdb && (inline && names.len() < 2 || outer && names.len() == 1);
        let columns = if whole {
            self.whole_generator_sql(call, &names)?
        } else if names.len() < 2 {
            return Ok(None);
        } else if self.dialect.data.name == "postgres" {
            self.unsupported("Several column aliases for one generator are not supported")?;
            return Ok(None);
        } else {
            self.unnested_columns_sql(call, &names)?
        };
        let Some(columns) = columns else {
            return Ok(None);
        };
        let mut name = match alias {
            Some(alias) => self.sql_key(alias, "this")?,
            None => String::new(),
        };
        // the one name of `inline` is that of its field
        if whole && inline && !names.is_empty() {
            if name.is_empty() {
                return Ok(None);
            }
            name = format!("{name}({})", self.sql(names[0])?);
        }
        if !name.is_empty() {
            name = format!(" AS {name}");
        }
        Ok(Some(format!("(SELECT {columns}){name}")))
    }

    /// `UNNEST` of the whole value: every field of a struct, or a list under one name.
    fn whole_generator_sql(
        &mut self,
        call: NodeId,
        names: &[NodeId],
    ) -> Result<Option<String>, SqlglotError> {
        let Some(value) = self.generator_node(call) else {
            return Ok(None);
        };
        let inline_outer = self.is_inline_outer(call);
        let outer = inline_outer || self.ast.is(call, Kind::ExplodeOuter);
        if outer && !self.repeatable(value)? {
            return Ok(None);
        }
        let mut rows = self.sql(value)?;
        if outer {
            rows = format!("CASE WHEN LEN({rows}) > 0 THEN {rows} ELSE [NULL] END");
        }
        Ok(Some(
            match inline_outer || self.ast.is(call, Kind::Inline) {
                true => format!("UNNEST({rows}, max_depth => 2)"),
                false => format!("UNNEST({rows}) AS {}", self.sql(names[0])?),
            },
        ))
    }

    fn is_inline_outer(&self, call: NodeId) -> bool {
        self.ast.is(call, Kind::Anonymous)
            && self
                .ast
                .text(call, "this")
                .eq_ignore_ascii_case("INLINE_OUTER")
    }

    /// What a generator unnests.
    fn generator_node(&self, call: NodeId) -> Option<NodeId> {
        match self.is_inline_outer(call) {
            true => self.ast.expressions(call).first().and_then(Value::as_node),
            false => self.ast.child(call, "this"),
        }
    }

    fn generator_value(&mut self, call: NodeId) -> Result<Option<String>, SqlglotError> {
        let value = self.generator_node(call);
        value.map(|value| self.sql(value)).transpose()
    }

    /// The DuckDB columns `names` of a map or struct generator, or `None` for any other call.
    fn unnested_columns_sql(
        &mut self,
        call: NodeId,
        names: &[NodeId],
    ) -> Result<Option<String>, SqlglotError> {
        let is = |kind| self.ast.is(call, kind);
        let position = is(Kind::Posexplode) || is(Kind::PosexplodeOuter);
        let map = names.len() == if position { 3 } else { 2 } && (position || is(Kind::Explode));
        let inline_outer = self.is_inline_outer(call);
        let inline = is(Kind::Inline) || inline_outer;
        let mut outer =
            inline_outer || !position && (is(Kind::ExplodeOuter) || is(Kind::_ExplodeOuter));
        if position && is(Kind::PosexplodeOuter) {
            self.unsupported("POSEXPLODE_OUTER is not supported")?;
            outer = false;
        }
        if !(map || inline) {
            return Ok(None);
        }
        let Some(value) = self.generator_value(call)? else {
            return Ok(None);
        };
        // The outer forms give one row of NULLs where there is nothing to unnest
        let size = if inline { "LEN" } else { "CARDINALITY" };
        let unnest = |list: String| match outer {
            true => format!("UNNEST(CASE WHEN {size}({value}) > 0 THEN {list} ELSE [NULL] END)"),
            false => format!("UNNEST({list})"),
        };
        let mut columns = Vec::new();
        if position {
            columns.push(format!("GENERATE_SUBSCRIPTS(MAP_KEYS({value}), 1) - 1"));
        }
        if inline {
            for at in 1..=names.len() {
                let element = unnest(value.clone());
                columns.push(format!("STRUCT_EXTRACT_AT({element}, {at})"));
            }
        } else {
            columns.push(unnest(format!("MAP_KEYS({value})")));
            columns.push(unnest(format!("MAP_VALUES({value})")));
        }
        for (column, &name) in columns.iter_mut().zip(names) {
            *column = format!("{column} AS {}", self.sql(name)?);
        }
        Ok(Some(columns.join(", ")))
    }

    /// PostgreSQL has no `GROUP BY ALL`: the positions of the columns without an aggregate.
    fn group_by_all_sql(&mut self, group: NodeId) -> Result<Option<String>, SqlglotError> {
        if *self.ast.get(group, "all") != Value::Bool(true) {
            return Ok(None);
        }
        // `GROUP BY ALL a` and `ALL ROLLUP (..)` are PostgreSQL's own, where ALL keeps duplicates
        let listed = ["expressions", "grouping_sets", "cube", "rollup"];
        if listed.iter().any(|key| self.flag(group, key)) {
            return Ok(None);
        }
        if self.flag(group, "totals") {
            self.unsupported("GROUP BY ALL is not supported for these columns")?;
            return Ok(None);
        }
        let mut keys = Vec::new();
        let select = self.ast[group]
            .parent
            .filter(|&parent| self.ast.is(parent, Kind::Select));
        let projections = select.map(|select| self.nodes(select, "expressions"));
        for (at, projection) in projections.iter().flatten().copied().enumerate() {
            let column = self.ast.child(projection, "this");
            let star = self.ast.is(projection, Kind::Star)
                || self.ast.is(projection, Kind::Column)
                    && column.is_some_and(|this| self.ast.is(this, Kind::Star));
            // An unknown function may be an aggregate
            let unclear = [
                Kind::Anonymous,
                // Databricks `any(x)` reads as the quantifier
                Kind::Any,
                Kind::Window,
                Kind::Query,
                Kind::Explode,
                Kind::Unnest,
                Kind::Inline,
            ];
            if star || self.ast.find(projection, &unclear, true).is_some() {
                keys.clear();
                break;
            }
            if self.ast.find(projection, &[Kind::AggFunc], true).is_none() {
                keys.push(Value::from(self.ast.number(&(at + 1).to_string())));
            } else if keys.is_empty() && at + 1 == projections.as_ref().map_or(0, Vec::len) {
                // Only aggregates: one group, as without the clause
                self.ast.set(group, "all", Value::None);
                return Ok(Some(String::new()));
            }
        }
        if keys.is_empty() {
            self.unsupported("GROUP BY ALL is not supported for these columns")?;
        } else {
            self.ast.set(group, "all", Value::None);
            self.ast.set(group, "expressions", Value::List(keys));
        }
        Ok(None)
    }

    /// A `RETURN` query needs parentheses; PostgreSQL has no temporary or `RETURN` table functions.
    fn fix_function(&mut self, create: NodeId) -> Result<(), SqlglotError> {
        let postgres = self.dialect.data.name == "postgres";
        let kind = self.ast.text(create, "kind");
        let function = kind.eq_ignore_ascii_case("FUNCTION");
        if postgres && (function || kind.eq_ignore_ascii_case("PROCEDURE")) {
            self.fix_characteristics(create)?;
        }
        if !function {
            return Ok(());
        }
        let properties = self.ast.child(create, "properties");
        let property = |kind| properties.and_then(|all| self.ast.find(all, &[kind], true));
        let temporary = property(Kind::TemporaryProperty).is_some();
        let untyped = property(Kind::ReturnsProperty).is_none();
        let table = property(Kind::ReturnsProperty).is_some_and(|returns| {
            self.flag(returns, "is_table")
                || self
                    .ast
                    .child(returns, "this")
                    .is_some_and(|this| self.ast.is(this, Kind::Schema))
        });
        if postgres && temporary {
            self.unsupported("Temporary functions are not supported")?;
        }
        if postgres && self.flag(create, "exists") {
            self.unsupported("CREATE FUNCTION IF NOT EXISTS is not supported")?;
        }
        let body = self.ast.child(create, "expression");
        let Some(body) = body.filter(|&body| self.ast.is(body, Kind::Return)) else {
            return Ok(());
        };
        // `OUT` parameters give the result type
        let out = self
            .ast
            .find_all(create, &[Kind::InOutColumnConstraint], true)
            .any(|mode| self.flag(mode, "output"));
        if postgres && untyped && !out {
            self.unsupported("A function without RETURNS is not supported")?;
        }
        if table {
            if postgres {
                self.unsupported("Table functions with a RETURN body are not supported")?;
            }
        } else if let Some(query) = self.ast.child(body, "this")
            && self.ast.is(query, Kind::Query)
            && !self.ast.is(query, Kind::Subquery)
        {
            let query = self.ast.subquery(query, None, false)?;
            self.ast.set(body, "this", query);
        }
        Ok(())
    }

    pub(super) fn takes_field(&self, base: NodeId) -> bool {
        match self.ast[base].kind {
            // a field of a field, not a call after a schema name
            Kind::Dot => self
                .ast
                .child(base, "expression")
                .is_none_or(|field| !self.ast.is(field, Kind::Func)),
            // `@1.5` is read as `1` and `.5`
            Kind::Literal => !self.ast.is_string(base),
            kind => matches!(
                kind,
                Kind::Column
                    | Kind::Bracket
                    | Kind::Paren
                    | Kind::Subquery
                    | Kind::Table
                    | Kind::Identifier
                    | Kind::Var
                    | Kind::Parameter
                    | Kind::Placeholder
                    | Kind::StructExtract
            ),
        }
    }

    /// PostgreSQL's clause is `SECURITY DEFINER|INVOKER`, of a function or procedure only.
    fn security_sql(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let create = self.ast[id].parent.and_then(|all| self.ast[all].parent);
        let routine = create.is_some_and(|create| {
            let kind = self.ast.text(create, "kind");
            kind.eq_ignore_ascii_case("FUNCTION") || kind.eq_ignore_ascii_case("PROCEDURE")
        });
        if !routine {
            self.unsupported("SQL SECURITY is not supported")?;
            return Ok(None);
        }
        let this = self.sql_key(id, "this")?;
        let known = ["DEFINER", "INVOKER"]
            .iter()
            .any(|word| this.eq_ignore_ascii_case(word));
        Ok(known.then(|| format!("SECURITY {this}")))
    }

    /// `VERSION AS OF` of Spark and `AT (VERSION => ..)` of DuckDB, each in the other's words.
    fn time_travel(&mut self, table: NodeId) -> Result<(), SqlglotError> {
        let (from, to) = match self.dialect.data.name {
            "spark" | "databricks" => ("when", "version"),
            _ => ("version", "when"),
        };
        let Some(clause) = self.ast.child(table, from) else {
            return Ok(());
        };
        // a version is `this` `AS OF`, DuckDB's clause is `AT (kind => ..)`
        let (point, kind, is) = match from {
            "when" => ("kind", "this", "AT"),
            _ => ("this", "kind", "AS OF"),
        };
        let point = self.ast.text(clause, point).to_ascii_uppercase();
        if self.dialect.data.name == "postgres"
            || !self.ast.text(clause, kind).eq_ignore_ascii_case(is)
            || !matches!(point.as_str(), "TIMESTAMP" | "VERSION")
        {
            return self.unsupported("This time travel clause is not supported");
        }
        let Some(expression) = self.ast.child(clause, "expression") else {
            return Ok(());
        };
        let travel = match to {
            "when" => make!(
                self.ast,
                Kind::HistoricalData,
                this = "AT",
                kind = point.as_str(),
                expression
            ),
            _ => make!(
                self.ast,
                Kind::Version,
                this = point.as_str(),
                expression,
                kind = "AS OF"
            ),
        };
        let comments = self.ast.pop_comments(clause);
        self.ast.add_comments(travel, &comments, false);
        self.ast.pop(clause);
        self.ast.set(table, to, travel);
        Ok(())
    }

    /// DuckDB takes one name before `.*`: a field's star after a relation is `UNNEST`.
    fn star_over_struct(&mut self, select: NodeId) -> Result<(), SqlglotError> {
        for projection in self.nodes(select, "expressions") {
            if !self.ast.is(projection, Kind::Column)
                || !self
                    .ast
                    .child(projection, "this")
                    .is_some_and(|this| self.ast.is(this, Kind::Star))
                || self.ast.child(projection, "db").is_none()
            {
                continue;
            }
            let path: Vec<NodeId> = ["catalog", "db", "table"]
                .iter()
                .filter_map(|key| self.ast.child(projection, key))
                .collect();
            // `db.table.*` is a relation's star
            if self.names_relation(select, &path) {
                continue;
            }
            let plain = self.ast.child(projection, "this").is_some_and(|star| {
                ["except_", "replace", "rename"]
                    .iter()
                    .all(|key| !self.flag(star, key))
            });
            if !plain || !(1..path.len()).any(|end| self.names_relation(select, &path[..end])) {
                self.unsupported("A star over a struct of an unknown relation is not supported")?;
                continue;
            }
            let mut names = path.iter().rev().copied();
            let (this, table, db) = (names.next(), names.next(), names.next());
            let column = make!(self.ast, Kind::Column, this = this, table = table, db = db);
            let unnest = make!(
                self.ast,
                Kind::Anonymous,
                this = "UNNEST",
                expressions = vec![Value::from(column)]
            );
            let comments = self.ast.pop_comments(projection);
            self.ast.add_comments(unnest, &comments, false);
            self.ast.replace(projection, unnest);
        }
        Ok(())
    }

    /// Whether `path` names a source of this query or of one around it.
    fn names_relation(&self, select: NodeId, path: &[NodeId]) -> bool {
        let same = |a: NodeId, b: NodeId| self.ast.name(a).eq_ignore_ascii_case(self.ast.name(b));
        let named = |source: NodeId| {
            let alias = self
                .ast
                .child(source, "alias")
                .and_then(|alias| self.ast.child(alias, "this"));
            if let Some(alias) = alias {
                return path.len() == 1 && same(path[0], alias);
            }
            let parts: Vec<NodeId> = ["catalog", "db", "this"]
                .iter()
                .filter_map(|key| self.ast.child(source, key))
                .collect();
            self.ast.is(source, Kind::Table)
                && parts.len() >= path.len()
                && parts[parts.len() - path.len()..]
                    .iter()
                    .zip(path)
                    .all(|(&part, &name)| same(part, name))
        };
        let mut query = Some(select);
        while let Some(node) = query {
            if self.ast.is(node, Kind::Select) {
                let from = self.ast.child(node, "from_");
                let from = from.and_then(|from| self.ast.child(from, "this"));
                let joins = self.ast.get(node, "joins").items();
                let joins = joins
                    .iter()
                    .filter_map(Value::as_node)
                    .filter_map(|join| self.ast.child(join, "this"));
                let laterals = self.ast.get(node, "laterals").items();
                let laterals = laterals.iter().filter_map(Value::as_node);
                if from.into_iter().chain(joins).chain(laterals).any(named) {
                    return true;
                }
            }
            query = self.ast[node].parent;
        }
        false
    }

    /// What PostgreSQL has no clause for (`docs/fixes.md`).
    fn fix_characteristics(&mut self, create: NodeId) -> Result<(), SqlglotError> {
        let Some(properties) = self.ast.child(create, "properties") else {
            return Ok(());
        };
        let body = self.ast.child(create, "expression");
        let reads = body.is_some_and(|body| self.ast.find(body, &[Kind::Table], true).is_some());
        for property in self.nodes(properties, "expressions") {
            match self.ast[property].kind {
                // only describes the body
                Kind::SqlReadWriteProperty => {
                    let data = self.ast.name(property).starts_with("READS");
                    self.ast.pop(property);
                    if data {
                        self.stable_if_immutable(properties, false);
                    }
                }
                // Spark's `DETERMINISTIC` may read tables, PostgreSQL's `IMMUTABLE` may not
                Kind::StabilityProperty if reads => self.stable_if_immutable(properties, true),
                Kind::LanguageProperty => {
                    let language = self.ast.child(property, "this");
                    let language = language.map_or("", |name| self.ast.name(name));
                    if ["python", "scala", "java", "r"]
                        .iter()
                        .any(|other| language.eq_ignore_ascii_case(other))
                    {
                        let message = format!("LANGUAGE {language} is not supported");
                        self.unsupported(&message)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn stable_if_immutable(&mut self, properties: NodeId, only_spark: bool) {
        let immutable = self
            .nodes(properties, "expressions")
            .into_iter()
            .find(|&property| {
                self.ast.is(property, Kind::StabilityProperty)
                    && (!only_spark || self.ast[property].meta.get(FROM_SPARK).truthy())
                    && self.ast.name(property) == "IMMUTABLE"
            });
        if let Some(property) = immutable {
            let stable = self.ast.string("STABLE");
            self.ast.set(property, "this", stable);
        }
    }

    /// Whether `name` is a reserved word of PostgreSQL used as a name, which is quoted: a column,
    /// alias, table or parameter, not syntax kept as a name (`TO CURRENT_USER`, `LIMIT ALL`).
    pub(super) fn quotes_reserved(&self, name: NodeId, lower: &str) -> bool {
        if !POSTGRES_RESERVED.contains(&lower) {
            return false;
        }
        let Some(parent) = self.ast[name].parent else {
            return false;
        };
        let this = self.ast.child(parent, "this") == Some(name);
        let qualified = ["table", "db"].iter().any(|key| self.flag(parent, key));
        match self.ast[parent].kind {
            // PostgreSQL reads any word after a dot
            Kind::Column | Kind::Table if this && qualified => false,
            Kind::Column | Kind::Table if this && VALUE_WORDS.contains(&lower) => {
                *self.ast[name].meta.get(VALUE_WORD) == Value::Bool(true)
            }
            Kind::Column => !self.ast[parent]
                .parent
                .is_some_and(|clause| self.ast.is_any(clause, &[Kind::Limit, Kind::Offset])),
            // sqlglot reads `variadic x` and a lone `INITIALLY IMMEDIATE` as column definitions
            Kind::ColumnDef => !matches!(lower, "variadic" | "initially"),
            Kind::Table
            | Kind::TableAlias
            | Kind::Alias
            | Kind::Aliases
            | Kind::Schema
            // The pipe syntax's rewrite groups by the bare alias
            | Kind::Group
            | Kind::Join
            | Kind::UserDefinedFunction
            | Kind::PrimaryKey
            | Kind::ForeignKey
            | Kind::Constraint => true,
            _ => false,
        }
    }

    pub(super) fn check_value_word(&mut self, column: NodeId) -> Result<(), SqlglotError> {
        let unclear = !self.flag(column, "table")
            && self
                .ast
                .child(column, "this")
                .is_some_and(|name| *self.ast[name].meta.get(VALUE_WORD) == Value::Bool(false));
        if unclear {
            self.unsupported("An unqualified word which PostgreSQL reads as a value")?;
        }
        Ok(())
    }

    /// An unqualified word of `VALUE_WORDS` which is left to be read as the value.
    fn is_value_word(&self, column: NodeId) -> bool {
        !self.flag(column, "table")
            && self.ast.child(column, "this").is_some_and(|name| {
                !self.flag(name, "quoted")
                    && *self.ast[name].meta.get(VALUE_WORD) != Value::Bool(true)
                    && VALUE_WORDS
                        .iter()
                        .any(|word| self.ast.name(name).eq_ignore_ascii_case(word))
            })
    }

    /// Whether a joined `MATCH_RECOGNIZE` needs parentheses: Databricks reads
    /// `a JOIN b MATCH_RECOGNIZE (...)` as a match over the join.
    pub(super) fn captures_join(&self, join: NodeId) -> bool {
        self.dialect.data.name == "databricks"
            && self
                .ast
                .child(join, "this")
                .is_some_and(|this| self.ast.is(this, Kind::MatchRecognize))
            && ["on", "using", "side", "kind", "method", "nearest"]
                .iter()
                .any(|key| self.flag(join, key))
    }

    /// Snowflake counts from 0 and gives NULL for a missing element; the others count from 1.
    fn zero_based_position_sql(&mut self, id: NodeId) -> Sql {
        let args = ["this", "expression"].map(|key| self.ast.get(id, key).clone());
        let mut position = self.func("ARRAY_POSITION", &args)?;
        // Those that give NULL for a missing element too; Spark and Presto give 0.
        if !matches!(
            self.dialect.data.name,
            "duckdb" | "postgres" | "datafusion" | "materialize" | "risingwave"
        ) {
            position = format!("NULLIF({position}, 0)");
        }
        let operand = self.ast[id].parent.is_some_and(|parent| {
            self.ast
                .is_any(parent, &[Kind::Binary, Kind::Neg, Kind::BitwiseNot])
        });
        Ok(match operand {
            true => format!("({position} - 1)"),
            false => format!("{position} - 1"),
        })
    }

    /// Engines that reject a DECIMAL array index get a scale-zero one as BIGINT.
    pub(super) fn integer_index(
        &mut self,
        this: Option<NodeId>,
        items: Vec<NodeId>,
    ) -> Result<Vec<NodeId>, super::SqlglotError> {
        let &[item] = &items[..] else {
            return Ok(items);
        };
        let index = self.ast.unnest(item);
        let strict = matches!(
            self.dialect.data.name,
            "duckdb"
                | "presto"
                | "trino"
                | "athena"
                | "clickhouse"
                | "spark"
                | "spark2"
                | "databricks"
        );
        let this = this.map(|this| self.container_of(this));
        let integral = strict
            && self.ast.type_of(index).is_some_and(|dtype| {
                let params = self.ast.expressions(dtype);
                self.ast.is_type(dtype, &[DType::DECIMAL])
                    && match params {
                        [_] => true,
                        [_, Value::Node(scale)] => self.ast.name(*scale) == "0",
                        _ => false,
                    }
            });
        if !integral || !self.shifts_container(this)? {
            return Ok(items);
        }
        let index = self.ast.copy(index);
        Ok(vec![self.cast_node(index, DType::BIGINT, false)?])
    }

    /// A MySQL `VALUES` statement needs `ROW(..)`; after `INSERT` it does not.
    fn values_statement_sql(&mut self, id: NodeId) -> Sql {
        let mut rows = Vec::new();
        for row in self.nodes(id, "expressions") {
            rows.push(format!("ROW{}", self.sql(row)?));
        }
        let values = format!("VALUES {}", rows.join(", "));
        let values = self.query_modifiers(id, vec![values])?;
        let alias = self.sql_key(id, "alias")?;
        Ok(match alias.is_empty() {
            true => values,
            false => format!("{values} AS {alias}"),
        })
    }

    /// Where DuckDB keeps a clause that is dropped when it comes from another dialect.
    pub(super) fn fixed_location(&self, id: NodeId) -> Option<PropertiesLocation> {
        let node = &self.ast[id];
        // A Databricks clause kept as its text
        if node.kind == Kind::Var {
            return Some(PropertiesLocation::PostSchema);
        }
        // Fabric Warehouse clusters inside `WITH (..)`
        if matches!(self.dialect.data.name, "tsql" | "fabric")
            && node.kind == Kind::ClusterProperty
            // `AUTO` and `NONE` write nothing there, which would leave a comma
            && !self.ast.expressions(id).is_empty()
        {
            return Some(PropertiesLocation::PostWith);
        }
        if self.dialect.data.name != "duckdb" {
            return None;
        }
        // Without this one the table gets rows, whatever the source.
        if node.kind == Kind::WithDataProperty && self.flag(id, "no") {
            return Some(PropertiesLocation::PostExpression);
        }
        if !node.meta.get(FROM_DUCKDB).truthy() {
            return None;
        }
        match node.kind {
            Kind::SecureProperty => Some(PropertiesLocation::PostCreate),
            Kind::FileFormatProperty | Kind::LocationProperty | Kind::Property => {
                Some(PropertiesLocation::PostWith)
            }
            Kind::OnCommitProperty | Kind::WithDataProperty => {
                Some(PropertiesLocation::PostExpression)
            }
            // `USING ICEBERG PARTITIONED BY` is not DuckDB's: both go.
            Kind::PartitionedByProperty => {
                let format = |&item: &NodeId| {
                    self.ast.is(item, Kind::FileFormatProperty)
                        && !self.ast[item].meta.get(FROM_DUCKDB).truthy()
                };
                let all = node
                    .parent
                    .map(|parent| nodes(&self.ast, parent, "expressions"));
                (!all.is_some_and(|all| all.iter().any(format)))
                    .then_some(PropertiesLocation::PostSchema)
            }
            _ => None,
        }
    }

    /// `PERCENTILE_CONT(a, b) WITHIN GROUP (..)` is no valid call: it is written as it came.
    fn has_two_percentile_arguments(&self, within: NodeId) -> bool {
        self.ast.is(within, Kind::WithinGroup)
            && self.ast.child(within, "this").is_some_and(|call| {
                self.ast
                    .is_any(call, &[Kind::PercentileCont, Kind::PercentileDisc])
                    && self.ast.child(call, "expression").is_some()
            })
    }

    /// Backslash escapes a `LIKE` pattern by default in Spark and PostgreSQL, not in DuckDB.
    // ponytail: literal patterns only; a column or an expression as the pattern is left alone
    fn like_escape_sql(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let &Value::Bool(written) = self.ast[id].meta.get(LIKE_ESCAPE) else {
            return Ok(None);
        };
        let target = match self.dialect.data.name {
            "spark" | "spark2" | "databricks" | "hive" | "postgres" => true,
            "duckdb" => false,
            _ => return Ok(None),
        };
        let escaped = self.ast[id]
            .parent
            .is_some_and(|parent| self.ast.is(parent, Kind::Escape));
        let Some(pattern) = self.ast.child(id, "expression") else {
            return Ok(None);
        };
        if written == target || escaped {
            return Ok(None);
        }
        if target {
            // the literals which are pattern text: not the arguments of a function, nor conditions
            let (mut parts, mut literals) = (vec![pattern], Vec::new());
            while let Some(part) = parts.pop() {
                let keys: &[&str] = match self.ast[part].kind {
                    Kind::Paren => &["this"],
                    Kind::DPipe => &["this", "expression"],
                    Kind::Concat => &["expressions"],
                    Kind::Coalesce => &["this", "expressions"],
                    Kind::Case => &["ifs", "default"],
                    Kind::If => &["true", "false"],
                    Kind::ByteString => {
                        literals.push(part);
                        &[]
                    }
                    _ => {
                        if self.ast.is_string(part) {
                            literals.push(part);
                        }
                        &[]
                    }
                };
                for &key in keys {
                    match self.ast.get(part, key) {
                        &Value::Node(node) => parts.push(node),
                        Value::List(nodes) => parts.extend(nodes.iter().filter_map(Value::as_node)),
                        _ => {}
                    }
                }
            }
            for literal in literals {
                let doubled = self.ast.name(literal).replace('\\', "\\\\");
                self.ast.set(literal, "this", doubled);
            }
            self.ast[id].meta.insert(LIKE_ESCAPE.into(), true);
            return Ok(None);
        }
        // a lone backslash at the end fails with the clause, and is read as it is without
        let lone = self.ast.is_string(pattern) && {
            let written = self.ast.name(pattern);
            (written.len() - written.trim_end_matches('\\').len()) % 2 == 1
        };
        if lone {
            return Ok(None);
        }
        // `LIKE ANY` is written as one `LIKE` for each pattern, which gets the clause
        if self.ast.is_any(pattern, &[Kind::Any, Kind::All]) {
            return Ok(None);
        }
        self.ast[id].meta.insert(LIKE_ESCAPE.into(), false);
        let like = self.sql(id);
        self.ast[id].meta.insert(LIKE_ESCAPE.into(), true);
        Ok(Some(format!("{} ESCAPE '\\'", like?)))
    }

    /// Whether the infix form of a bitwise function must be parenthesized under its parent.
    pub(super) fn loses_grouping(&self, id: NodeId) -> bool {
        let node = &self.ast[id];
        let Some(parent) = node
            .parent
            .filter(|_| node.meta.get(GROUPED).truthy() && node.kind.is_bitwise_binary())
        else {
            return false;
        };
        let above = self.ast[parent].kind;
        // DuckDB's shifts already parenthesize themselves under an operator.
        let shift = |kind| matches!(kind, Kind::BitwiseLeftShift | Kind::BitwiseRightShift);
        if self.dialect.data.name == "duckdb" && shift(node.kind) {
            return false;
        }
        if above.is_bitwise_binary() {
            return above != node.kind
                || (shift(above) && node.arg_key.as_deref() == Some("expression"));
        }
        matches!(
            above,
            Kind::BitwiseNot
                | Kind::Neg
                | Kind::Add
                | Kind::Sub
                | Kind::Mul
                | Kind::Div
                | Kind::Mod
                | Kind::IntDiv
        )
    }

    fn rewrite_group_references(&mut self, id: NodeId) -> Result<(), super::SqlglotError> {
        let target = GroupSyntax::of(self.dialect.data.name);
        let source = match self.ast[id].meta.get(GROUP_SYNTAX).as_str() {
            Some("$") => GroupSyntax::Dollar,
            Some("\\") => GroupSyntax::Backslash,
            _ => return Ok(()),
        };
        let Some(target) = target.filter(|&target| target != source) else {
            return Ok(());
        };
        let Some(replacement) = self.ast.child(id, "replacement") else {
            return Ok(());
        };
        let whole = match self.dialect.data.name {
            "postgres" => "\\&",
            _ => "\\0",
        };
        match translate(self.ast.name(replacement), source, whole) {
            Some(text) => {
                let literal = self.ast.string(&text);
                self.ast.replace(replacement, literal);
                self.ast[id].meta.insert(GROUP_SYNTAX.into(), target.mark());
                Ok(())
            }
            None => self.unsupported("REGEXP_REPLACE group reference has no equivalent"),
        }
    }

    /// ClickHouse has no `PERCENTILE_CONT` or `PERCENTILE_DISC`.
    // ponytail: a Decimal column is not cast to Float64, as quantileExactInclusive would need.
    fn clickhouse_percentile_sql(
        &mut self,
        id: NodeId,
    ) -> Result<Option<String>, super::SqlglotError> {
        if self.ast[id].parent.is_some_and(|parent| {
            self.ast
                .is_any(parent, &[Kind::IgnoreNulls, Kind::RespectNulls])
        }) {
            return Ok(None);
        }
        let ordered = self.ast.is(id, Kind::WithinGroup);
        let call = match ordered {
            true => self.ast.child(id, "this"),
            false => Some(id),
        };
        let Some(call) = call else { return Ok(None) };
        let discrete = self.ast.is(call, Kind::PercentileDisc);
        if !discrete && !self.ast.is(call, Kind::PercentileCont) {
            return Ok(None);
        }
        let (value, level, descending) = if ordered {
            let order = self.ast.child(id, "expression");
            let keys = order.map(|order| self.nodes(order, "expressions"));
            let Some(&[key]) = keys.as_deref() else {
                return Ok(None);
            };
            (
                self.ast.child(key, "this"),
                self.ast.child(call, "this"),
                self.flag(key, "desc"),
            )
        } else {
            (
                self.ast.child(call, "this"),
                self.ast.child(call, "expression"),
                false,
            )
        };
        let (Some(value), Some(level)) = (value, level) else {
            return Ok(None);
        };
        // DuckDB's list of levels and ordered arguments have no equivalent here.
        if self.ast.is(level, Kind::Array) || self.ast.is(level, Kind::Order) {
            return Ok(None);
        }
        // Complementing the level picks another row where level * count is whole.
        if discrete && descending {
            self.unsupported("Descending PERCENTILE_DISC is unsupported in ClickHouse")?;
            return Ok(None);
        }
        let mut level = self.sql(level)?;
        if descending {
            level = format!("1 - {level}");
        }
        let value = self.sql(value)?;
        Ok(Some(match discrete {
            true => format!("quantileExactWeighted({level})({value}, 1)"),
            false => format!("quantileExactInclusive({level})({value})"),
        }))
    }

    /// Where sqlglot writes SQL that Databricks rejects or reads differently (docs/fixes.md).
    fn databricks_sql(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        match self.ast[id].kind {
            Kind::PercentileCont => self.within_group(id, "PERCENTILE_CONT", "expression"),
            Kind::PercentileDisc => self.within_group(id, "PERCENTILE_DISC", "expression"),
            Kind::DateAdd => self.add_interval(id),
            Kind::DateDiff => {
                self.truncate_to_unit(id)?;
                Ok(None)
            }
            Kind::ArgMax => self.with_count(id, "MAX_BY"),
            Kind::ArgMin => self.with_count(id, "MIN_BY"),
            Kind::Extract | Kind::Anonymous
                if !self.ast[id].meta.get(FROM_SPARK).truthy()
                    && self
                        .date_field(id)
                        .is_some_and(|(field, _)| field == "epoch") =>
            {
                self.epoch_sql(id)
            }
            Kind::Anonymous => self.renamed_function(id),
            Kind::Log => self.log10(id),
            Kind::Dayname => self.full_name(id, "EEEE"),
            Kind::Monthname => self.full_name(id, "MMMM"),
            _ => self.duckdb_source_sql(id),
        }
    }

    /// `v:a` becomes GET_JSON_OBJECT on Spark, which reads a string, so there a PARSE_JSON in
    /// the same statement stays a string too.
    // ponytail: per statement, not per value; follow the columns if a mix has to keep a VARIANT
    pub(super) fn string_json_for_colon_access(&mut self, root: NodeId) {
        if !self.class.lineage().contains(&GeneratorClass::Spark)
            || !self.ast.may_hold(Kind::JSONExtract)
        {
            return;
        }
        let colon = |id| self.ast.is(id, Kind::JSONExtract) && self.flag(id, "variant_extract");
        if !self
            .ast
            .find_all(root, &[Kind::JSONExtract], true)
            .any(colon)
        {
            return;
        }
        let calls: Vec<NodeId> = self.ast.find_all(root, &[Kind::ParseJSON], true).collect();
        for call in calls {
            self.ast[call].meta.insert(FROM_SPARK.into(), false);
        }
    }

    /// `5 | 2 & 4` of DuckDB is `(5 | 2) & 4`, which Spark reads otherwise without parentheses.
    fn group_looser_bitwise(
        &mut self,
        mut node: NodeId,
        mut level: u8,
    ) -> Result<(), super::SqlglotError> {
        // down the left side, as a chain of one operator is written in one go
        while let Some(left) = self.ast.child(node, "this") {
            let Some(below @ ..3) = self.ast[left].kind.spark_bitwise_level() else {
                break;
            };
            if below < level {
                // each pair of parentheses is a level of recursion, and there is a limit to those
                if self.depth > 500 {
                    return self.unsupported("Too many bitwise operators to group");
                }
                let grouped = self.ast.create(Kind::Paren, [("this", left.into())]);
                self.ast.set(node, "this", grouped);
                break;
            }
            (node, level) = (left, below);
        }
        Ok(())
    }

    /// Parentheses the parser added around what Spark reads that way without them.
    fn is_needless_paren(&self, paren: NodeId) -> bool {
        let level = |node: NodeId| self.ast[node].kind.spark_bitwise_level();
        let parent = self.ast[paren].parent;
        self.ast[paren].meta.get(GROUPED).truthy()
            && parent.is_some_and(|parent| {
                self.ast.child(parent, "expression") == Some(paren)
                    && self.ast.child(paren, "this").is_some_and(|inner| {
                        level(parent).is_some_and(|outer| level(inner) > Some(outer))
                    })
            })
    }

    /// What Spark and Databricks wrote and can read back, where sqlglot loses part of it.
    fn spark_sql(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        // DuckDB's map literal: Spark writes none.
        if self.ast.is(id, Kind::ToMap) && self.ast[id].meta.get(FROM_DUCKDB).truthy() {
            return self.map_literal(id);
        }
        let indexed = matches!(self.ast[id].kind, Kind::ArrayFilter | Kind::Transform);
        if indexed && self.ast[id].meta.get(FROM_DUCKDB).truthy() {
            self.rebase_lambda_index(id, Kind::Add)?;
        }
        if self.ast[id].meta.get(FROM_DUCKDB).truthy()
            && let Some(sql) = self.duckdb_string_bounds(id)?
        {
            return Ok(Some(sql));
        }
        if self.ast.is(id, Kind::Paren) && self.is_needless_paren(id) {
            return self.sql_key(id, "this").map(Some);
        }
        // not for a shift, which Spark writes as a call
        if let Some(level @ ..3) = self.ast[id].kind.spark_bitwise_level() {
            self.group_looser_bitwise(id, level)?;
        }
        if !self.ast[id].meta.get(FROM_SPARK).truthy() {
            match self.ast[id].kind {
                Kind::DateTrunc | Kind::TimestampTrunc => self.singular_unit(id),
                Kind::Cast | Kind::TryCast => {
                    if let Some(sql) = self.seconds_back(id)? {
                        return Ok(Some(sql));
                    }
                    if self.ast[id].meta.get(FROM_DUCKDB).truthy() {
                        return self.integer_cast_sql(id, false);
                    }
                }
                _ => {}
            }
            return Ok(None);
        }
        match self.ast[id].kind {
            // LOCATE has no occurrence.
            Kind::StrPosition if self.ast.child(id, "occurrence").is_some() => {
                let one = self.ast.number("1");
                let position = self.ast.child(id, "position").unwrap_or(one);
                let mut args: Vec<Value> = ["this", "substr", "position", "occurrence"]
                    .map(|key| self.ast.get(id, key).clone())
                    .into();
                args[2] = position.into();
                self.func("INSTR", &args).map(Some)
            }
            _ => Ok(None),
        }
    }

    fn duckdb_sql(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        let marked = |node: NodeId| self.ast[node].meta.get(FROM_DUCKDB).truthy();
        match self.ast[id].kind {
            Kind::PartitionedByProperty if marked(id) => Ok(Some(format!(
                "PARTITIONED BY {}",
                self.sql_key(id, "this")?
            ))),
            Kind::Property if marked(id) => {
                let name = self.sql_key(id, "this")?;
                Ok(Some(format!("{name}={}", self.sql_key(id, "value")?)))
            }
            Kind::FileFormatProperty | Kind::LocationProperty if marked(id) => {
                self.property_sql(id).map(Some)
            }
            // The number comes first: `bucket(8, a)`.
            kind @ (Kind::PartitionedByBucket | Kind::PartitionByTruncate)
                if self
                    .ast
                    .find_ancestor(id, &[Kind::PartitionedByProperty])
                    .is_some_and(marked) =>
            {
                let name = match kind {
                    Kind::PartitionedByBucket => "BUCKET",
                    _ => "TRUNCATE",
                };
                let args = ["expression", "this"].map(|key| self.ast.get(id, key).clone());
                self.func(name, &args).map(Some)
            }
            Kind::Reduce if self.ast[id].meta.get(FROM_SPARK).truthy() => self.reduce_finish(id),
            Kind::Update | Kind::Merge if self.ast[id].meta.get(FROM_SPARK).truthy() => {
                self.unqualify_set_columns(id);
                Ok(None)
            }
            Kind::Cast | Kind::TryCast => {
                self.unquote_variant_string(id);
                Ok(None)
            }
            Kind::DateTrunc | Kind::TimestampTrunc
                if self.ast[id].meta.get(FROM_SPARK).truthy() =>
            {
                self.spell_unit(id)
            }
            Kind::IgnoreNulls => self.last_value_of_all(id),
            Kind::TimeToStr if self.ast[id].meta.get(FROM_POSTGRES).truthy() => {
                self.day_names(id)?;
                Ok(None)
            }
            Kind::Rint if self.ast[id].meta.get(FROM_SPARK).truthy() => self.rint_sql(id),
            Kind::IntDiv if self.ast[id].meta.get(FROM_SPARK).truthy() => {
                self.truncated_int_div(id)
            }
            Kind::Extract | Kind::Anonymous if self.ast[id].meta.get(FROM_SPARK).truthy() => {
                match self.spark_date_part(id)? {
                    Some(sql) => Ok(Some(sql)),
                    None => self.duckdb_extra_sql(id),
                }
            }
            Kind::ArrayFilter | Kind::Transform if self.ast[id].meta.get(FROM_SPARK).truthy() => {
                self.rebase_lambda_index(id, Kind::Sub)?;
                Ok(None)
            }
            // Spark's `percentile` interpolates, DuckDB's `quantile` picks a value.
            Kind::Quantile if self.ast[id].meta.get(FROM_SPARK).truthy() => {
                if self.ast.child(id, "weight").is_some() {
                    self.unsupported("DuckDB has no weighted percentile")?;
                }
                let args = ["this", "quantile"].map(|key| self.ast.get(id, key).clone());
                self.func("QUANTILE_CONT", &args).map(Some)
            }
            _ => self.duckdb_extra_sql(id),
        }
    }

    /// `list_reduce` has no final function: it is applied to a list of the one result. A NULL list
    /// stays NULL, whatever the function makes of a NULL.
    fn reduce_finish(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        let (Some(list), Some(finish)) = (self.ast.child(id, "this"), self.ast.child(id, "finish"))
        else {
            return Ok(None);
        };
        let list = self.operand(list)?;
        let reduced = ["this", "merge", "initial"].map(|key| self.ast.get(id, key).clone());
        let reduced = self.func("LIST_REDUCE", &reduced)?;
        let finish = self.sql(finish)?;
        Ok(Some(format!(
            "CASE WHEN NOT {list} IS NULL THEN LIST_TRANSFORM([{reduced}], {finish})[1] END"
        )))
    }

    /// DuckDB rejects `t.v` on the left of `SET`, and in the column list of a `MERGE` insert.
    fn unqualify_set_columns(&mut self, id: NodeId) {
        let Some(table) = self.ast.child(id, "this") else {
            return;
        };
        let alias = self.ast.child(table, "alias");
        let targets: Vec<String> = [Some(table), alias]
            .into_iter()
            .flatten()
            .filter_map(|node| self.ast.child(node, "this"))
            .map(|name| self.ast.name(name).to_lowercase())
            .collect();
        let updates = match self.ast.child(id, "whens") {
            Some(whens) => nodes(&self.ast, whens, "expressions")
                .into_iter()
                .filter_map(|when| self.ast.child(when, "then"))
                .collect(),
            None => vec![id],
        };
        let mut columns = Vec::new();
        for then in updates {
            if self.ast.is(then, Kind::Update) {
                let sets = nodes(&self.ast, then, "expressions");
                columns.extend(sets.into_iter().filter_map(|eq| self.ast.child(eq, "this")));
            } else if self.ast.is(then, Kind::Insert)
                && let Some(list) = self.ast.child(then, "this")
                && self.ast.is(list, Kind::Tuple)
            {
                columns.extend(nodes(&self.ast, list, "expressions"));
            }
        }
        for column in columns {
            // With a schema in front, `table` may be a struct column: those stay.
            if self.ast.is(column, Kind::Column)
                && self.ast.child(column, "db").is_none()
                && targets.contains(&self.ast.text(column, "table").to_lowercase())
                && let Some(this) = self.ast.child(column, "this")
            {
                let bare = self.ast.create(Kind::Column, [("this", this.into())]);
                self.ast.replace(column, bare);
            }
        }
    }

    /// Spark's `v:a::STRING` is the string itself, while DuckDB's `->` keeps the JSON quotes. And
    /// `:` on a string gives a string, so `123` is no BOOLEAN there, as the number of a VARIANT is.
    /// A column may be either, so that one stays `->`.
    fn unquote_variant_string(&mut self, id: NodeId) {
        let text = [DType::TEXT, DType::VARCHAR, DType::CHAR];
        let Some(to) = self.ast.child(id, "to") else {
            return;
        };
        let Some(extract) = self.ast.child(id, "this").filter(|&this| {
            self.ast.is(this, Kind::JSONExtract)
                && self.flag(this, "variant_extract")
                && self.ast[this].meta.get(FROM_SPARK).truthy()
        }) else {
            return;
        };
        // the operand of `:a:b` is that of `:a`
        let mut source = self.ast.child(extract, "this");
        while let Some(inner) = source.filter(|&inner| {
            self.ast.is(inner, Kind::Paren)
                || self.ast.is(inner, Kind::JSONExtract) && self.flag(inner, "variant_extract")
        }) {
            source = self.ast.child(inner, "this");
        }
        let string = source
            .is_some_and(|source| self.ast.is_string(source) || self.ast.is_type(source, &text));
        // `[*]` gives a list, which `->>` would not write as JSON.
        if !(self.ast.is_type(to, &text) || string && self.ast.is_type(to, &[DType::BOOLEAN]))
            || self
                .ast
                .find(extract, &[Kind::JSONPathWildcard], true)
                .is_some()
        {
            return;
        }
        let parts = ["this", "expression"].map(|key| (key, self.ast.get(extract, key).clone()));
        let scalar = self.ast.create(Kind::JSONExtractScalar, parts);
        self.ast.replace(extract, scalar);
    }

    /// Spark has no `MAP {k: v}`: the entries become the arguments of `MAP`.
    fn map_literal(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        let Some(mut entries) = self.ast.child(id, "this") else {
            return Ok(None);
        };
        // The parser puts `[key]` under the map: `MAP {..}[k]` is a lookup in the finished one.
        let outer = entries;
        while self.ast.is(entries, Kind::Bracket)
            && let Some(inner) = self.ast.child(entries, "this")
        {
            entries = inner;
        }
        if !self.ast.is(entries, Kind::Struct) {
            return Ok(None);
        }
        if outer != entries {
            let copy = self.ast.copy(entries);
            let map = self.ast.create(Kind::ToMap, [("this", copy.into())]);
            self.ast[map].meta.insert(FROM_DUCKDB.into(), true);
            self.ast.replace(entries, map);
            return self.sql(outer).map(Some);
        }
        let entries = nodes(&self.ast, entries, "expressions");
        if !entries.iter().all(|&e| self.ast.is(e, Kind::PropertyEQ)) {
            return Ok(None);
        }
        let mut args = Vec::with_capacity(entries.len() * 2);
        for entry in entries {
            let (Some(mut key), Some(value)) = (
                self.ast.child(entry, "this"),
                self.ast.child(entry, "expression"),
            ) else {
                return Ok(None);
            };
            if self.ast.is(key, Kind::Identifier) {
                // `{a: 1}` and `{'a': 1}` are the same key.
                let name = self.ast.name(key).to_owned();
                key = self.ast.string(&name);
            }
            args.extend([Value::from(key), Value::from(value)]);
        }
        self.func("MAP", &args).map(Some)
    }

    /// DuckDB's `dayname` and `monthname` are full words, Databricks' are three letters.
    fn full_name(
        &mut self,
        id: NodeId,
        format: &str,
    ) -> Result<Option<String>, super::SqlglotError> {
        if !self.ast[id].meta.get(FROM_DUCKDB).truthy() {
            return Ok(None);
        }
        let format = self.ast.string(format);
        let value = self.ast.get(id, "this").clone();
        self.func("DATE_FORMAT", &[value, format.into()]).map(Some)
    }

    /// Databricks has no two argument `percentile_cont` or `percentile_disc`.
    pub(super) fn within_group(
        &mut self,
        id: NodeId,
        name: &str,
        level: &str,
    ) -> Result<Option<String>, super::SqlglotError> {
        let (Some(value), Some(level)) = (self.ast.child(id, "this"), self.ast.child(id, level))
        else {
            return Ok(None);
        };
        let nulls_modified = self.ast[id].parent.is_some_and(|parent| {
            self.ast
                .is_any(parent, &[Kind::IgnoreNulls, Kind::RespectNulls])
        });
        let within = self.ast[id].parent;
        if within.is_some_and(|parent| self.ast.is(parent, Kind::WithinGroup)) {
            return Ok(None);
        }
        if nulls_modified || self.ast.is_any(value, &[Kind::Order, Kind::Distinct]) {
            return Ok(None);
        }
        let value = self.sql(value)?;
        let level = self.sql(level)?;
        Ok(Some(format!(
            "{name}({level}) WITHIN GROUP (ORDER BY {value})"
        )))
    }

    /// `DATEADD` takes a number, so an interval is added with `+`.
    fn add_interval(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        let Some(amount) = self
            .ast
            .child(id, "expression")
            .filter(|&amount| self.ast.is(amount, Kind::Interval))
        else {
            return Ok(None);
        };
        if self.ast.child(id, "unit").is_some() {
            return Ok(None);
        }
        let date = self.sql_key(id, "this")?;
        let sum = format!("{date} + {}", self.sql(amount)?);
        let operand = self.ast[id]
            .parent
            .is_some_and(|parent| self.ast.is(parent, Kind::Binary));
        Ok(Some(if operand { format!("({sum})") } else { sum }))
    }

    /// `DATEDIFF` counts whole units, so counting boundaries needs truncated operands.
    fn truncate_to_unit(&mut self, id: NodeId) -> Result<(), super::SqlglotError> {
        let Some(written) = self
            .ast
            .child(id, "unit")
            .filter(|_| self.flag(id, "date_part_boundary"))
        else {
            return Ok(());
        };
        // `d`, `days` and `yr` are units too, under names Databricks does not know.
        let name = self.ast.name(written).to_ascii_uppercase();
        let name = self.dialect.date_part(&name).unwrap_or(&name).to_owned();
        let name = match name.as_str() {
            "DAYOFWEEK" | "DAYOFYEAR" => "DAY".to_owned(),
            "YEAR" | "QUARTER" | "MONTH" | "DAY" | "HOUR" | "MINUTE" | "SECOND" | "MILLISECOND"
            | "MICROSECOND" => name,
            _ => return Ok(()),
        };
        let unit = self.ast.create(Kind::Var, [("this", name.into())]);
        self.ast.set(id, "unit", unit);
        for key in ["this", "expression"] {
            let Some(operand) = self.ast.child(id, key) else {
                continue;
            };
            let unit = self.ast.copy(unit);
            let operand = self.ast.copy(operand);
            // TimestampTrunc, as TRUNC has no units below the week.
            let parts = [("this", operand.into()), ("unit", unit.into())];
            let truncated = self.ast.create(Kind::TimestampTrunc, parts);
            self.ast.set(id, key, truncated);
        }
        // Once only, should the node be written again.
        self.ast.set(id, "date_part_boundary", Value::None);
        Ok(())
    }

    /// `max_by` and `min_by` take the count as a third argument. DuckDB's `arg_max` also skips a
    /// NULL value, which a NULL ordering key does here.
    fn with_count(
        &mut self,
        id: NodeId,
        name: &str,
    ) -> Result<Option<String>, super::SqlglotError> {
        let (Some(value), Some(key)) =
            (self.ast.child(id, "this"), self.ast.child(id, "expression"))
        else {
            return Ok(None);
        };
        let skips_nulls = self.ast[id].meta.get(FROM_DUCKDB).truthy()
            && !self.flag(id, "include_nulls")
            && !self
                .ast
                .is_any(value, &[Kind::Order, Kind::Distinct, Kind::Literal]);
        let count = self.ast.child(id, "count");
        if count.is_none() && !skips_nulls {
            return Ok(None);
        }
        let key = match skips_nulls {
            true => {
                let value = self.operand(value)?;
                let key = self.sql(key)?;
                Value::from(format!("CASE WHEN NOT {value} IS NULL THEN {key} END"))
            }
            false => key.into(),
        };
        let mut args = vec![value.into(), key];
        args.extend(count.map(Value::from));
        self.func(name, &args).map(Some)
    }

    /// DuckDB's one argument `log` is base 10, Databricks' is natural.
    fn log10(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        if !self.ast[id].meta.get(FROM_DUCKDB).truthy()
            || self.ast.child(id, "expression").is_some()
        {
            return Ok(None);
        }
        let value = self.ast.get(id, "this").clone();
        self.func("LOG10", &[value]).map(Some)
    }

    /// DuckDB counts weekdays from Sunday = 0, Databricks from 1, and names the ISO one `DOW_ISO`.
    fn weekday_part(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        let &[Value::Node(field), Value::Node(date)] = self.ast.expressions(id) else {
            return Ok(None);
        };
        if !self.ast[id].meta.get(FROM_DUCKDB).truthy() || !self.ast.is(field, Kind::Literal) {
            return Ok(None);
        }
        match self.ast.name(field).to_ascii_lowercase().as_str() {
            "dow" | "dayofweek" | "weekday" => {
                let date = self.sql(date)?;
                Ok(Some(format!("(DAYOFWEEK({date}) - 1)")))
            }
            "isodow" => {
                let iso = self.ast.string("DOW_ISO");
                self.func("DATE_PART", &[iso.into(), date.into()]).map(Some)
            }
            // Spark's seconds have a fraction
            field if SECONDS.contains(&field) => {
                let args = self.ast.expressions(id).to_vec();
                let seconds = self.func("DATE_PART", &args)?;
                Ok(Some(format!("CAST({seconds} AS INT)")))
            }
            _ => Ok(None),
        }
    }

    /// DuckDB's `left(s, -n)` drops the last `n`, and its `substring(s, 0, n)` counts a position
    /// before the string. Spark gives an empty string and starts at the first character.
    // ponytail: literal arguments only; a negative column value still gives Spark's answer
    fn duckdb_string_bounds(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        match self.ast[id].kind {
            Kind::Left | Kind::Right => {
                let (Some(this), Some(count)) =
                    (self.ast.child(id, "this"), self.ast.child(id, "expression"))
                else {
                    return Ok(None);
                };
                let Some(dropped @ ..0) = int_value(&self.ast, count) else {
                    return Ok(None);
                };
                // a position is an INT in Spark
                let Some(start @ ..0x8000_0000) = dropped.unsigned_abs().checked_add(1) else {
                    return Ok(None);
                };
                // the operand is named once: these nest
                let right = self.ast[id].kind == Kind::Right;
                let this = self.sql(this)?;
                return Ok(Some(match right {
                    true => format!("SUBSTRING({this}, {start})"),
                    false => format!("REVERSE(SUBSTRING(REVERSE({this}), {start}))"),
                }));
            }
            Kind::Substring => {
                let (Some(start), Some(length)) =
                    (self.ast.child(id, "start"), self.ast.child(id, "length"))
                else {
                    return Ok(None);
                };
                if int_value(&self.ast, start) != Some(0) {
                    return Ok(None);
                }
                let length = match int_value(&self.ast, length) {
                    Some(length) => self
                        .ast
                        .number(&length.saturating_sub(1).max(0).to_string()),
                    None => {
                        let one = Convert::Node(self.ast.number("1"));
                        self.ast.binop(length, Kind::Sub, &one, false)
                    }
                };
                let first = self.ast.number("1");
                self.ast.set(id, "start", first);
                self.ast.set(id, "length", length);
            }
            _ => {}
        }
        Ok(None)
    }

    /// Spark counts the index of `(x, i) -> ..` from 0, DuckDB from 1.
    fn rebase_lambda_index(&mut self, call: NodeId, step: Kind) -> Result<(), super::SqlglotError> {
        let lambda = self.ast.child(call, "expression");
        let Some(lambda) = lambda.filter(|&lambda| self.ast.is(lambda, Kind::Lambda)) else {
            return Ok(());
        };
        let (&[_, Value::Node(index)], Some(body)) =
            (self.ast.expressions(lambda), self.ast.child(lambda, "this"))
        else {
            return Ok(());
        };
        let ast = &self.ast;
        let named = |node| ast.name(node).eq_ignore_ascii_case(ast.name(index));
        let reads = |node: NodeId| {
            let Some(parent) = ast[node].parent else {
                return false;
            };
            let value = match ast[node].kind {
                Kind::Column => !ast.get(node, "table").truthy(),
                // not a part of a column, a field or a key
                Kind::Identifier => match ast[parent].kind {
                    Kind::Column | Kind::TableAlias | Kind::ColumnDef | Kind::DataType => false,
                    Kind::Lambda | Kind::Dot | Kind::Alias => {
                        ast.child(parent, "this") == Some(node)
                    }
                    Kind::PropertyEQ => ast.child(parent, "expression") == Some(node),
                    _ => true,
                },
                _ => false,
            };
            if !value || !named(node) {
                return false;
            }
            // nor where a nested lambda has that name
            ast.ancestors(node)
                .take_while(|&above| above != lambda)
                .filter(|&above| ast.is(above, Kind::Lambda))
                .all(|above| {
                    let mut params = ast.expressions(above).iter();
                    !params.any(|param| param.as_node().is_some_and(named))
                })
        };
        let reads: Vec<NodeId> = ast.walk(body, false).filter(|&node| reads(node)).collect();
        for node in reads {
            if !self.rebasable(node, lambda)? {
                continue;
            }
            let one = self.ast.number("1");
            let read = self.ast.copy(node);
            // known to be an integer, so that a subscript around it is shifted as any other
            let integer = self.ast.data_type(DType::INT);
            self.ast[read].dtype = Some(integer);
            let shifted = self.ast.binop(read, step, &Convert::Node(one), false);
            let shifted = self.ast.paren(shifted, false);
            self.ast.replace(node, shifted);
        }
        // once only, should the node be written again
        for source in [FROM_DUCKDB, FROM_SPARK] {
            if self.ast[call].meta.get(source).truthy() {
                self.ast[call].meta.insert(source.into(), false);
            }
        }
        Ok(())
    }

    /// Whether the read of a lambda's index at `node` moves. Under a subscript which is to be
    /// shifted only where that is certainly a map, or a list, whose shift adds up. A direct
    /// `list[i]` stays, as the two cancel; of an unknown container all stays.
    fn rebasable(&mut self, mut node: NodeId, lambda: NodeId) -> Result<bool, SqlglotError> {
        let target = self.dialect.index_offset;
        let mut direct = true;
        while let Some(above) = self.ast[node].parent.filter(|&above| above != lambda) {
            let container = self.ast.child(above, "this");
            // `MAP {..}[i]` parses with the subscript inside the map
            let in_map = self.ast[above].parent;
            if self.ast.is(above, Kind::Bracket)
                && !in_map.is_some_and(|parent| self.ast.is(parent, Kind::ToMap))
                && let Some(container) = container.filter(|&container| container != node)
                && !matches!(self.ast.index_offset(above), Value::Int(own) if own == target)
            {
                let of = self.container_of(container);
                if self.shifts_container(Some(of))? {
                    if direct {
                        return Ok(false);
                    }
                } else if !self.is_known_map(container)? {
                    return Ok(false);
                }
            }
            direct &= self.ast.is(above, Kind::Paren);
            node = above;
        }
        Ok(true)
    }

    /// Databricks' short unit names which DuckDB does not know, and NULL for a unit which
    /// Databricks itself does not know.
    fn spell_unit(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        let kind = match self.ast[id].kind {
            Kind::DateTrunc => "DATE",
            _ => "TIMESTAMP",
        };
        match *self.ast[id].meta.get(KNOWN_UNIT) {
            Value::Bool(true) => {}
            Value::Bool(false) => {
                // an aggregate stays, as it decides how many rows there are
                let kinds = [Kind::AggFunc, Kind::Anonymous, Kind::UDTF];
                let value = self.ast.child(id, "this");
                let value = value.filter(|&value| self.ast.find(value, &kinds, true).is_some());
                let null = match value {
                    Some(value) => format!("CASE WHEN FALSE THEN {} END", self.sql(value)?),
                    None => "NULL".to_owned(),
                };
                return Ok(Some(format!("CAST({null} AS {kind})")));
            }
            // no string: a column of that name is left as it was
            _ => return Ok(None),
        }
        if let Some(unit) = self.ast.child(id, "unit") {
            let full = match self.ast.name(unit).to_ascii_uppercase().as_str() {
                "YY" | "YYYY" => Some("YEAR"),
                "MM" | "MON" => Some("MONTH"),
                "DD" => Some("DAY"),
                _ => None,
            };
            if let Some(full) = full {
                self.ast.set(unit, "this", full);
            }
        }
        if kind != "DATE" {
            return Ok(None);
        }
        // Spark's `TRUNC` gives a date, DuckDB's and PostgreSQL's `DATE_TRUNC` a timestamp
        self.ast[id].meta.insert(KNOWN_UNIT.into(), Value::None);
        let sql = self.sql(id);
        self.ast[id]
            .meta
            .insert(KNOWN_UNIT.into(), Value::Bool(true));
        Ok(Some(format!("CAST({} AS DATE)", sql?)))
    }

    /// Spark is NULL for `days` or `weeks`, which DuckDB and PostgreSQL read.
    fn singular_unit(&mut self, id: NodeId) {
        let Some(unit) = self.ast.child(id, "unit") else {
            return;
        };
        let written = self.ast.name(unit).to_ascii_uppercase();
        let one = written.strip_suffix('S').filter(|one| {
            [
                "YEAR",
                "QUARTER",
                "MONTH",
                "WEEK",
                "DAY",
                "HOUR",
                "MINUTE",
                "SECOND",
                "MILLISECOND",
                "MICROSECOND",
            ]
            .contains(one)
        });
        if let Some(one) = one {
            let one = one.to_owned();
            self.ast.set(unit, "this", one);
        }
    }

    /// The exact seconds as Spark's are written for DuckDB, back to `EXTRACT(SECOND ..)`: Spark
    /// knows no `MICROSECOND` field.
    fn seconds_back(&mut self, cast: NodeId) -> Result<Option<String>, super::SqlglotError> {
        let to = self.ast.child(cast, "to");
        let division = self.ast.child(cast, "this");
        let (Some(to), Some(division)) = (to, division) else {
            return Ok(None);
        };
        let sizes: Vec<&str> = self
            .ast
            .expressions(to)
            .iter()
            .filter_map(Value::as_node)
            .map(|size| self.ast.name(size))
            .collect();
        if !self.ast.is_type(to, &[DType::DECIMAL])
            || sizes != ["8", "6"]
            || !self.ast.is(division, Kind::Div)
            || self
                .ast
                .child(division, "expression")
                .is_none_or(|by| !self.ast.is_int(by) || self.ast.name(by) != "1000000")
        {
            return Ok(None);
        }
        let micros = self.ast.child(division, "this");
        let micros = micros.filter(|&call| self.ast[call].meta.get(FROM_DUCKDB).truthy());
        let Some((field, value)) = micros.and_then(|call| self.date_field(call)) else {
            return Ok(None);
        };
        if field != "microsecond" {
            return Ok(None);
        }
        Ok(Some(format!("EXTRACT(SECOND FROM {})", self.sql(value)?)))
    }

    /// Spark's `last(x, true)` outside a window: DuckDB's `last` takes no `IGNORE NULLS`.
    fn last_value_of_all(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        let windowed = self.ast[id]
            .parent
            .is_some_and(|parent| self.ast.is_any(parent, &[Kind::Window, Kind::Filter]));
        let last = self.ast.child(id, "this");
        let Some(last) = last.filter(|&last| !windowed && self.ast.is(last, Kind::Last)) else {
            return Ok(None);
        };
        let Some(value) = self.ast.child(last, "this") else {
            return Ok(None);
        };
        if !self.repeatable(value)? {
            return Ok(None);
        }
        let (all, value) = (self.sql(last)?, self.operand(value)?);
        Ok(Some(format!("{all} FILTER(WHERE NOT {value} IS NULL)")))
    }

    /// PostgreSQL's `Day` and `Dy` arrive as `%u` (its `D`) followed by the other letters.
    fn day_names(&mut self, id: NodeId) -> Result<(), super::SqlglotError> {
        let Some(format) = self.ast.child(id, "format") else {
            return Ok(());
        };
        let written = self.ast.name(format);
        if !written.contains("%u") {
            return Ok(());
        }
        // `FM` asks for no padding, `%A` and `%a` never pad.
        let mut names = written.to_owned();
        for fm in ["FM", "fm"] {
            names = names
                .replace(&format!("{fm}%uay"), "%A")
                .replace(&format!("{fm}%uy"), "%a");
        }
        names = names.replace("%uy", "%a");
        if ["%uay", "%uAY", "%uY"]
            .iter()
            .any(|name| names.contains(name))
        {
            self.unsupported("Day names are neither padded with blanks nor upper case")?;
            names = names
                .replace("%uay", "%A")
                .replace("%uAY", "%A")
                .replace("%uY", "%a");
        }
        self.ast.set(format, "this", names);
        Ok(())
    }

    /// Spark's `date_part` and `EXTRACT` where DuckDB reads the field otherwise or not at all.
    fn spark_date_part(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        let (field, date) = match (self.ast[id].kind, self.ast.expressions(id)) {
            // Spark counts `weekday` from 0 on Monday, DuckDB from 0 on Sunday
            (Kind::Anonymous, &[Value::Node(date)])
                if self.ast.name(id).eq_ignore_ascii_case("WEEKDAY") =>
            {
                return Ok(Some(format!("(ISODOW({}) - 1)", self.sql(date)?)));
            }
            (Kind::Extract, _) => (self.ast.child(id, "this"), self.ast.child(id, "expression")),
            (_, &[Value::Node(field), Value::Node(date)]) if self.ast.is(field, Kind::Literal) => {
                (Some(field), Some(date))
            }
            _ => return Ok(None),
        };
        let (Some(field), Some(date)) = (field, date) else {
            return Ok(None);
        };
        let field = self.ast.name(field).to_ascii_lowercase();
        Ok(Some(match field.as_str() {
            "dow" | "dayofweek" => format!("(DAYOFWEEK({}) + 1)", self.sql(date)?),
            "dow_iso" | "dayofweek_iso" | "dayofweekiso" => format!("ISODOW({})", self.sql(date)?),
            "yearofweek" => format!("CAST(STRFTIME({}, '%G') AS INT)", self.sql(date)?),
            "qtr" => format!("QUARTER({})", self.sql(date)?),
            field if SECONDS.contains(&field) && self.exact_fraction(id, true) => {
                let date = self.sql(date)?;
                format!("CAST(DATE_PART('MICROSECOND', {date}) / 1000000 AS DECIMAL(8, 6))")
            }
            _ => return Ok(None),
        }))
    }

    /// The lower case field and the operand of `EXTRACT` or `date_part`.
    fn date_field(&self, id: NodeId) -> Option<(String, NodeId)> {
        let (field, value) = match (self.ast[id].kind, self.ast.expressions(id)) {
            (Kind::Extract, _) => (
                self.ast.child(id, "this")?,
                self.ast.child(id, "expression")?,
            ),
            (Kind::Anonymous, &[Value::Node(field), Value::Node(value)])
                if is_date_part(self.ast.text(id, "this")) =>
            {
                (field, value)
            }
            _ => return None,
        };
        // not a column or a path which happens to have the name of a field
        (self.ast.is(field, Kind::Var) || self.ast.is_string(field))
            .then(|| (self.ast.name(field).to_ascii_lowercase(), value))
    }

    /// Whether the fraction of `id` reaches the result or a comparison as it is. DuckDB rounds a
    /// fraction cast to an integer where Spark truncates it, so whatever may flow into such a
    /// cast keeps the whole seconds, or the loud text, of before. Spark writes a large DOUBLE in
    /// scientific notation, so `text` is only for a DECIMAL.
    fn reaches_as_is(&self, id: NodeId, text: bool) -> bool {
        let mut node = id;
        while let Some(above) = self.ast[node].parent {
            match self.ast[above].kind {
                // compared or counted, not passed on
                Kind::EQ
                | Kind::NEQ
                | Kind::GT
                | Kind::GTE
                | Kind::LT
                | Kind::LTE
                | Kind::NullSafeEQ
                | Kind::NullSafeNEQ
                | Kind::Between
                | Kind::In
                | Kind::Is
                | Kind::Count
                // rounds the fraction itself
                | Kind::Rint => return true,
                Kind::Case if self.ast.child(above, "this") == Some(node) => return true,
                Kind::Paren
                | Kind::Alias
                | Kind::Add
                | Kind::Sub
                | Kind::Mul
                | Kind::Div
                | Kind::Mod
                | Kind::Neg
                | Kind::Abs
                | Kind::Round
                | Kind::Floor
                | Kind::Ceil
                | Kind::Trunc
                | Kind::Sqrt
                | Kind::Exp
                | Kind::Ln
                | Kind::Log
                | Kind::Pow
                | Kind::Nullif
                | Kind::Coalesce
                | Kind::Greatest
                | Kind::Least
                | Kind::Sum
                | Kind::Max
                | Kind::Min
                | Kind::Avg
                | Kind::Distinct
                | Kind::Case
                | Kind::If
                | Kind::Window
                | Kind::Filter
                | Kind::Ordered
                | Kind::Order
                | Kind::Group => {}
                Kind::Concat | Kind::DPipe if text => {}
                // the cast truncates or rounds as its source did (`integer_cast_sql`)
                Kind::Cast | Kind::TryCast if self.is_integer_cast(above) => {
                    let meta = &self.ast[above].meta;
                    return meta.get(FROM_DUCKDB).truthy() || meta.get(FROM_SPARK).truthy();
                }
                Kind::Cast | Kind::TryCast => {
                    let to = self.ast.child(above, "to");
                    let fraction = [DType::DECIMAL, DType::DOUBLE, DType::FLOAT];
                    let written = [DType::TEXT, DType::VARCHAR, DType::CHAR];
                    let keeps = to.is_some_and(|to| {
                        self.ast.is_type(to, &fraction) || text && self.ast.is_type(to, &written)
                    });
                    if !keeps {
                        return false;
                    }
                }
                // `number` doesn't see through a set operation read as one value
                Kind::Subquery
                    if self.ast.is_any(node, &[Kind::Union, Kind::Intersect, Kind::Except])
                        && self.ast[above]
                            .parent
                            .is_some_and(|parent| !self.ast.is_any(parent, &[Kind::Union, Kind::Intersect, Kind::Except])) =>
                {
                    return false;
                }
                // up to the result, also as a scalar subquery; what a CTE or a source of rows
                // gives may be cast anywhere
                Kind::Select | Kind::Union | Kind::Intersect | Kind::Except | Kind::Subquery => {}
                _ => return false,
            }
            node = above;
        }
        // no parent does not tell that nothing is around: the generator builds such trees, a
        // `CASE` for `IF`
        let queries = [Kind::Select, Kind::Union, Kind::Intersect, Kind::Except];
        self.ast.is_any(node, &queries)
    }

    /// `reaches_as_is`, and the same for every like field of a SELECT which groups by one: the
    /// GROUP BY has to repeat the projection. Decided once for all of them.
    fn exact_fraction(&mut self, id: NodeId, text: bool) -> bool {
        if !self.reaches_as_is(id, text) {
            return false;
        }
        let Some((field, _)) = self.date_field(id) else {
            return true;
        };
        let select = self
            .ast
            .ancestors(id)
            .find(|&above| self.ast.is(above, Kind::Select));
        let Some(select) = select else {
            return true;
        };
        let key = format!("exact_{field}");
        if let &Value::Bool(exact) = self.ast[select].meta.get(&key) {
            return exact;
        }
        let alike = |node: NodeId| {
            self.date_field(node)
                .is_some_and(|(other, _)| other == field)
        };
        let group = self.ast.child(select, "group");
        let exact = !group.is_some_and(|group| self.ast.walk(group, false).any(alike))
            || self
                .ast
                .walk(select, false)
                .all(|node| !alike(node) || self.reaches_as_is(node, text));
        self.ast[select].meta.insert(key.into(), exact);
        exact
    }

    /// Spark has no `EPOCH` field. `UNIX_MICROS` reads what is certainly a date or a timestamp, one
    /// without a zone as such: Spark's `TIMESTAMP` would move it into the session's time zone.
    fn epoch_sql(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        let Some((_, value)) = self.date_field(id) else {
            return Ok(None);
        };
        let Some(typed) = self.unparen(Some(value)) else {
            return Ok(None);
        };
        let date = self.ast.is_type(typed, &[DType::DATE]);
        let timestamps = [DType::TIMESTAMPNTZ, DType::TIMESTAMPTZ, DType::TIMESTAMPLTZ];
        if !(date || self.ast.is_type(typed, &timestamps)) || !self.exact_fraction(id, false) {
            self.unsupported(
                "EPOCH is only translated for a date or timestamp of known type, used as it is",
            )?;
            return Ok(None);
        }
        let mut value = self.sql(typed)?;
        if date {
            value = format!("CAST({value} AS TIMESTAMP_NTZ)");
        }
        let seconds = format!("UNIX_MICROS({value}) / 1000000");
        let operand = self.ast[id]
            .parent
            .is_some_and(|parent| self.ast.is_any(parent, &[Kind::Binary, Kind::Unary]));
        Ok(Some(match operand {
            true => format!("({seconds})"),
            false => seconds,
        }))
    }

    fn unparen(&self, mut node: Option<NodeId>) -> Option<NodeId> {
        while let Some(paren) = node.filter(|&node| self.ast.is(node, Kind::Paren)) {
            node = self.ast.child(paren, "this");
        }
        node
    }

    pub(super) fn is_integer_cast(&self, id: NodeId) -> bool {
        self.ast.is_any(id, &[Kind::Cast, Kind::TryCast])
            && self
                .ast
                .child(id, "to")
                .is_some_and(|to| self.ast.is_type(to, &INTEGER_TYPES))
    }

    /// What kind of number `id` is, as far as the statement and known types show it. The same
    /// for both directions, so that a cast is changed on the way back only if it was on the way
    /// out.
    fn number(&self, id: NodeId) -> Number {
        ferrosql_base::helper::maybe_grow(|| {
            if self.ast.is_type(id, &[DType::DECIMAL]) {
                return Number::DECIMAL;
            }
            if self.ast.is_type(id, &[DType::DOUBLE, DType::FLOAT]) {
                return Number::DOUBLE;
            }
            if self.ast.is_type(id, &INTEGER_TYPES) {
                return Number::WHOLE;
            }
            let part = |key| {
                self.ast
                    .child(id, key)
                    .map_or(Number::WHOLE, |part| self.number(part))
            };
            let all = |key| match self.ast.get(id, key) {
                Value::List(nodes) => nodes
                    .iter()
                    .filter_map(Value::as_node)
                    .fold(Number::WHOLE, |all, node| all.with(self.number(node))),
                _ => Number::WHOLE,
            };
            match self.ast[id].kind {
                Kind::Literal if self.ast.is_string(id) => Number::UNKNOWN,
                Kind::Literal if self.ast.name(id).contains(['e', 'E']) => Number::DOUBLE,
                Kind::Literal if self.ast.name(id).contains('.') => Number::DECIMAL,
                Kind::Literal | Kind::Null | Kind::Length | Kind::Count => Number::WHOLE,
                Kind::Rint => Number::new(Fraction::Whole, Computed::Double),
                Kind::Paren
                | Kind::Neg
                | Kind::Abs
                | Kind::Window
                | Kind::Filter
                | Kind::Distinct
                | Kind::Alias
                | Kind::Sum
                | Kind::Max
                | Kind::Min
                | Kind::Nullif => part("this"),
                // without digits the result is whole, of the type of what was rounded
                Kind::Round | Kind::Trunc if self.ast.child(id, "decimals").is_none() => {
                    Number::new(Fraction::Whole, part("this").computed)
                }
                // and DuckDB's `floor` of an integer is a DOUBLE
                Kind::Floor | Kind::Ceil if self.ast.child(id, "decimals").is_none() => {
                    let computed = match part("this").computed {
                        Computed::Integer => Computed::Double,
                        of => of,
                    };
                    Number::new(Fraction::Whole, computed)
                }
                Kind::Round | Kind::Trunc => part("this"),
                // to some digits, which DuckDB gets by a division
                Kind::Floor | Kind::Ceil => Number::DOUBLE,
                Kind::Div
                | Kind::Avg
                | Kind::Sqrt
                | Kind::Exp
                | Kind::Ln
                | Kind::Log
                | Kind::Pow
                | Kind::Cbrt
                | Kind::Rand
                | Kind::Stddev
                | Kind::StddevPop
                | Kind::StddevSamp
                | Kind::Variance
                | Kind::VariancePop
                | Kind::Kurtosis
                | Kind::Skewness
                | Kind::Corr
                | Kind::CovarPop
                | Kind::CovarSamp
                | Kind::RegrSlope
                | Kind::RegrR2
                | Kind::CumeDist
                | Kind::PercentRank
                | Kind::Normal
                | Kind::ApproximateSimilarity
                | Kind::MonthsBetween
                | Kind::SafeDivide
                | Kind::ToDouble
                | Kind::ToNumber => Number::DOUBLE,
                Kind::Add | Kind::Sub | Kind::Mul | Kind::Mod => {
                    part("this").with(part("expression"))
                }
                // Spark's `DIV` is written truncated
                Kind::IntDiv if self.ast[id].meta.get(FROM_SPARK).truthy() => Number::WHOLE,
                // `DIV` becomes DuckDB's `//`, which keeps the fraction of fractions, in a DOUBLE
                Kind::IntDiv => {
                    let both = part("this").with(part("expression"));
                    match both.fraction {
                        Fraction::Visible => Number::DOUBLE,
                        _ => both,
                    }
                }
                Kind::Coalesce | Kind::Greatest | Kind::Least => {
                    part("this").with(all("expressions"))
                }
                Kind::Case => all("ifs").with(part("default")),
                Kind::If => part("true").with(part("false")),
                Kind::TimeToUnix if self.ast[id].meta.get(FROM_DUCKDB).truthy() => {
                    match self.parses_whole_seconds(self.ast.child(id, "this")) {
                        true => Number::new(Fraction::Whole, Computed::Double),
                        false => Number::DOUBLE,
                    }
                }
                // doubled parentheses nest one subquery in another
                Kind::Subquery => match self.ast.child(id, "this") {
                    Some(query) if self.ast.is(query, Kind::Select) => {
                        match self.ast.expressions(query) {
                            &[Value::Node(only)] => self.number(only),
                            _ => Number::UNKNOWN,
                        }
                    }
                    _ => part("this"),
                },
                Kind::Anonymous if self.ast.name(id).eq_ignore_ascii_case("ROUND_EVEN") => {
                    match self.ast.expressions(id) {
                        [value, places] => {
                            let of = value
                                .as_node()
                                .map_or(Number::UNKNOWN, |value| self.number(value));
                            match places.as_node().map(|places| self.ast.name(places)) {
                                Some("0") => Number::new(Fraction::Whole, of.computed),
                                _ => of,
                            }
                        }
                        _ => Number::UNKNOWN,
                    }
                }
                Kind::Extract | Kind::Anonymous => match self.date_field(id) {
                    Some((field, _)) if field == "epoch" => Number::DOUBLE,
                    Some((field, _)) if !SECONDS.contains(&field.as_str()) => Number::WHOLE,
                    // Spark's seconds have the fraction
                    Some(_) if self.ast[id].meta.get(FROM_SPARK).truthy() => Number::DECIMAL,
                    Some(_) => Number::WHOLE,
                    None => Number::UNKNOWN,
                },
                _ => Number::UNKNOWN,
            }
        })
    }

    /// Spark's `DIV` gives a BIGINT also of fractions, which DuckDB's `//` keeps.
    fn truncated_int_div(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        let operand = |key| {
            self.ast
                .child(id, key)
                .map_or(Number::WHOLE, |part| self.number(part))
        };
        if operand("this").with(operand("expression")).fraction != Fraction::Visible {
            return Ok(None);
        }
        let sql = self.intdiv_sql(id)?;
        Ok(Some(format!("CAST(TRUNC({sql}) AS BIGINT)")))
    }

    /// `rint` gives a DOUBLE, `ROUND_EVEN` the type of its argument.
    fn rint_sql(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        let Some(value) = self.ast.child(id, "this") else {
            return Ok(None);
        };
        let mut sql = self.sql(value)?;
        if self.cast_to_double(value).is_none() {
            sql = format!("CAST({sql} AS DOUBLE)");
        }
        Ok(Some(format!("ROUND_EVEN({sql}, 0)")))
    }

    /// The argument of `CAST(x AS DOUBLE)`.
    fn cast_to_double(&self, id: NodeId) -> Option<NodeId> {
        let to = self.ast.child(id, "to")?;
        (self.ast.is(id, Kind::Cast) && self.ast.is_type(to, &[DType::DOUBLE]))
            .then(|| self.ast.child(id, "this"))?
    }

    /// DuckDB's `strptime` with a format which reads no fraction of a second.
    fn parses_whole_seconds(&self, value: Option<NodeId>) -> bool {
        value.is_some_and(|value| {
            let format = self.ast.child(value, "format");
            self.ast.is(value, Kind::StrToTime)
                && format.is_some_and(|format| {
                    let format = self.ast.name(format);
                    !format.contains("%f") && !format.contains("%n")
                })
        })
    }

    /// Spark truncates a fraction it casts to an integer. DuckDB rounds it, a DECIMAL half away
    /// from zero and a DOUBLE half to even, and so does PostgreSQL.
    fn integer_cast_sql(
        &mut self,
        id: NodeId,
        from_spark: bool,
    ) -> Result<Option<String>, super::SqlglotError> {
        let (Some(to), Some(value)) = (
            self.ast.child(id, "to"),
            self.unparen(self.ast.child(id, "this")),
        ) else {
            return Ok(None);
        };
        if !self.is_integer_cast(id) || self.ast.child(id, "format").is_some() {
            return Ok(None);
        }
        let truncation =
            self.ast.is(value, Kind::Trunc) && self.ast.child(value, "decimals").is_none();
        let (value, call) = if from_spark {
            if self.number(value).fraction != Fraction::Visible {
                return Ok(None);
            }
            (value, "TRUNC")
        } else if let Some(inner) = self.ast.child(value, "this").filter(|&inner| {
            // `CAST` of Spark truncates by itself; of an unknown fraction the way back would
            // not know that it has to
            truncation && self.number(inner).fraction == Fraction::Visible
        }) {
            (inner, "")
        } else {
            let number = self.number(value);
            // DuckDB rounds a half of a DOUBLE to even; which to write of an unknown is unknown
            let call = match number.computed {
                Computed::Decimal => "ROUND",
                Computed::Double => "RINT",
                _ => return Ok(None),
            };
            if number.fraction != Fraction::Visible {
                return Ok(None);
            }
            (value, call)
        };
        let mut cast = "CAST";
        if self.ast.is(id, Kind::TryCast) {
            match self.dialect.data.name {
                "postgres" => self.unsupported(
                    "TRY_CAST is unsupported. CAST may not return NULL on conversion failure.",
                )?,
                _ => cast = "TRY_CAST",
            }
        }
        let (value, to) = (self.sql(value)?, self.sql(to)?);
        Ok(Some(match call {
            "" => format!("{cast}({value} AS {to})"),
            _ => format!("{cast}({call}({value}) AS {to})"),
        }))
    }

    /// DuckDB functions that pass through by name and that Databricks calls something else.
    fn renamed_function(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        if self.ast[id]
            .parent
            .is_some_and(|parent| self.ast.is(parent, Kind::Dot))
        {
            return Ok(None);
        }
        let mut args = self.ast.expressions(id).to_vec();
        let name = self.ast.name(id).to_ascii_uppercase();
        // `mean` is DuckDB's `avg`, which is in DOUBLE.
        if name == "MEAN" && args.len() == 1 && self.ast[id].meta.get(FROM_DUCKDB).truthy() {
            if self.divides(id)? {
                return Ok(None);
            }
            return self.in_double(args[0].as_node(), |g| {
                let args = g.ast.expressions(id).to_vec();
                g.func("AVG", &args).map(Some)
            });
        }
        if name == "JSON_ARRAY_LENGTH"
            && args.len() == 1
            && self.ast[id].meta.get(FROM_DUCKDB).truthy()
            && let Some(json) = args[0].as_node()
            && !self.volatile(json)?
        {
            let json = self.operand(json)?;
            let length = self.func(&name, &args)?;
            return Ok(Some(format!(
                "CASE WHEN NOT {json} IS NULL THEN COALESCE({length}, 0) END"
            )));
        }
        // DuckDB's second argument says what to do with bad bytes, Spark's is a charset.
        if name == "DECODE" && args.len() == 2 && self.ast[id].meta.get(FROM_DUCKDB).truthy() {
            self.unsupported("DECODE has no mode for bytes which are not UTF-8")?;
            args[1] = "'utf-8'".into();
            return self.func(&name, &args).map(Some);
        }
        // of a DOUBLE only, as `rint` is one and `ROUND_EVEN` keeps the type
        if name == "ROUND_EVEN"
            && self.ast[id].meta.get(FROM_DUCKDB).truthy()
            && let [value, places] = args.as_slice()
            && places
                .as_node()
                .is_some_and(|node| self.ast.name(node) == "0")
            && let Some(value) = value.as_node().and_then(|value| self.cast_to_double(value))
        {
            return self.func("RINT", &[value.into()]).map(Some);
        }
        if is_date_part(&name) {
            return self.weekday_part(id);
        }
        let renamed = match (name.as_str(), args.len()) {
            ("PREFIX", 2) => "STARTSWITH",
            ("SUFFIX", 2) => "ENDSWITH",
            ("STRLEN", 1) => "OCTET_LENGTH",
            ("LIST_ZIP", 1..) => "ARRAYS_ZIP",
            _ => return Ok(None),
        };
        if renamed != "ARRAYS_ZIP" {
            return self.func(renamed, &args).map(Some);
        }
        // LIST_ZIP's last argument may be its `truncate` flag, which ARRAYS_ZIP has no form for.
        let flag = args
            .last()
            .and_then(Value::as_node)
            .filter(|&last| self.ast.is(last, Kind::Boolean));
        if let Some(flag) = flag {
            if self.ast.get(flag, "this").truthy() {
                return Ok(None);
            }
            args.pop();
        }
        // LIST_ZIP reads a NULL list as empty, ARRAYS_ZIP returns NULL.
        let lists = self.nulls_as_empty(&args)?;
        self.func(renamed, &lists).map(Some)
    }
}

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Fraction {
    Whole,
    /// Nothing shows one.
    Unknown,
    Visible,
}

/// The type DuckDB computes in; the later one wins. A guess may be a DOUBLE.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Computed {
    Integer,
    Decimal,
    Unknown,
    Double,
}

#[derive(Clone, Copy)]
struct Number {
    fraction: Fraction,
    computed: Computed,
}

impl Number {
    const WHOLE: Self = Self::new(Fraction::Whole, Computed::Integer);
    const UNKNOWN: Self = Self::new(Fraction::Unknown, Computed::Unknown);
    const DECIMAL: Self = Self::new(Fraction::Visible, Computed::Decimal);
    const DOUBLE: Self = Self::new(Fraction::Visible, Computed::Double);

    const fn new(fraction: Fraction, computed: Computed) -> Self {
        Self { fraction, computed }
    }

    fn with(self, other: Self) -> Self {
        let fraction = match self.fraction > other.fraction {
            true => self.fraction,
            false => other.fraction,
        };
        let computed = match self.computed > other.computed {
            true => self.computed,
            false => other.computed,
        };
        Self::new(fraction, computed)
    }
}

pub(super) const SECONDS: [&str; 5] = ["second", "seconds", "s", "sec", "secs"];

fn is_date_part(name: &str) -> bool {
    name.eq_ignore_ascii_case("DATE_PART") || name.eq_ignore_ascii_case("DATEPART")
}

fn translate(replacement: &str, source: GroupSyntax, whole: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = replacement.chars().peekable();
    while let Some(c) = chars.next() {
        match source {
            GroupSyntax::Dollar => match c {
                '$' => match chars.next()? {
                    '0' => out.push_str(whole),
                    digit @ '1'..='9' => out.extend(['\\', digit]),
                    _ => return None,
                },
                // Java: a backslash makes the next character literal.
                '\\' => match chars.next()? {
                    '\\' => out.push_str("\\\\"),
                    literal => out.push(literal),
                },
                _ => out.push(c),
            },
            GroupSyntax::Backslash => match c {
                // Before anything else the backslash is literal and what follows is kept.
                '\\' => match chars.next_if(|&c| matches!(c, '0'..='9' | '&' | '\\')) {
                    Some('0' | '&') => out.push_str("$0"),
                    Some(digit @ '1'..='9') => out.extend(['$', digit]),
                    _ => out.push_str("\\\\"),
                },
                '$' => out.push_str("\\$"),
                _ => out.push(c),
            },
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_kinds_covers_hot_and_subclass_entries() {
        let other = fixed_kinds(FixDialect::Other);
        assert!(!other[Kind::Identifier as usize]);
        assert!(!other[Kind::Literal as usize]);
        assert!(other[Kind::Like as usize]);
        assert!(other[Kind::RegexpReplace as usize]);
        assert!(fixed_kinds(FixDialect::Tsql)[Kind::Add as usize]);
        assert!(!other[Kind::Add as usize]);
        assert!(fixed_kinds(FixDialect::Databricks)[Kind::Avg as usize]);
        assert!(fixed_kinds(FixDialect::Databricks)[Kind::BitwiseOr as usize]);
        assert!(fixed_kinds(FixDialect::DuckDb)[Kind::Select as usize]);
        assert!(!other[Kind::Select as usize]);
        assert!(fixed_kinds(FixDialect::Postgres)[Kind::Group as usize]);
        assert!(fixed_kinds(FixDialect::Mysql)[Kind::Values as usize]);
        assert!(!other[Kind::Values as usize]);
    }
}
