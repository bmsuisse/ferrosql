use crate::ast::{
    DType, FROM_DUCKDB, GROUP_SYNTAX, GROUPED, GroupSyntax, Kind, NodeId, Value, nodes,
};

use super::{Generator, Sql};
use crate::dialects::PropertiesLocation;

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
        if self.dialect.data.name == "databricks" {
            return self.databricks_sql(id).transpose();
        }
        if self.dialect.data.name == "duckdb" {
            return self.duckdb_sql(id).transpose();
        }
        None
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
            "duckdb" | "postgres" | "materialize" | "risingwave"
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

    /// Where DuckDB keeps a clause that is dropped when it comes from another dialect.
    pub(super) fn fixed_location(&self, id: NodeId) -> Option<PropertiesLocation> {
        let node = &self.ast[id];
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

    fn duckdb_sql(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        let marked = |node: NodeId| self.ast[node].meta.get(FROM_DUCKDB).truthy();
        Ok(Some(match self.ast[id].kind {
            Kind::PartitionedByProperty if marked(id) => {
                format!("PARTITIONED BY {}", self.sql_key(id, "this")?)
            }
            Kind::Property if marked(id) => {
                let name = self.sql_key(id, "this")?;
                format!("{name}={}", self.sql_key(id, "value")?)
            }
            Kind::FileFormatProperty | Kind::LocationProperty if marked(id) => {
                self.property_sql(id)?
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
                self.func(name, &args)?
            }
            _ => return Ok(None),
        }))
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
            Kind::PercentileCont => self.within_group(id, "PERCENTILE_CONT"),
            Kind::PercentileDisc => self.within_group(id, "PERCENTILE_DISC"),
            Kind::DateAdd => self.add_interval(id),
            Kind::DateDiff => {
                self.truncate_to_unit(id)?;
                Ok(None)
            }
            Kind::ArgMax => self.with_count(id, "MAX_BY"),
            Kind::ArgMin => self.with_count(id, "MIN_BY"),
            Kind::Anonymous => self.renamed_function(id),
            Kind::Log => self.log10(id),
            _ => Ok(None),
        }
    }

    /// Databricks has no two argument `percentile_cont` or `percentile_disc`.
    fn within_group(
        &mut self,
        id: NodeId,
        name: &str,
    ) -> Result<Option<String>, super::SqlglotError> {
        let (Some(value), Some(level)) =
            (self.ast.child(id, "this"), self.ast.child(id, "expression"))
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
        let Some(unit) = self.ast.child(id, "unit").filter(|&unit| {
            self.flag(id, "date_part_boundary")
                && matches!(
                    self.ast.name(unit).to_ascii_uppercase().as_str(),
                    "YEAR" | "QUARTER" | "MONTH" | "DAY" | "HOUR" | "MINUTE" | "SECOND"
                )
        }) else {
            return Ok(());
        };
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

    /// `max_by` and `min_by` take the count as a third argument.
    fn with_count(
        &mut self,
        id: NodeId,
        name: &str,
    ) -> Result<Option<String>, super::SqlglotError> {
        if self.ast.child(id, "count").is_none() || self.ast.child(id, "expression").is_none() {
            return Ok(None);
        }
        let args = ["this", "expression", "count"].map(|key| self.ast.get(id, key).clone());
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
            _ => Ok(None),
        }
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
        if name == "DATE_PART" {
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
        let mut lists = Vec::with_capacity(args.len());
        for list in args.iter().filter_map(Value::as_node) {
            let sql = self.sql(list)?;
            lists.push(Value::from(match self.ast.is(list, Kind::Array) {
                true => sql,
                false => format!("COALESCE({sql}, ARRAY())"),
            }));
        }
        self.func(renamed, &lists).map(Some)
    }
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
                '\\' => match chars.next() {
                    Some('0' | '&') => out.push_str("$0"),
                    Some(digit @ '1'..='9') => out.extend(['$', digit]),
                    _ => {
                        out.push_str("\\\\");
                        chars.next_if_eq(&'\\');
                    }
                },
                '$' => out.push_str("\\$"),
                _ => out.push(c),
            },
        }
    }
    Some(out)
}
