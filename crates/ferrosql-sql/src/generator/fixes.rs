use crate::ast::{
    DType, FROM_DUCKDB, FROM_SPARK, GROUP_SYNTAX, GROUPED, GroupSyntax, Kind, NodeId, Value, nodes,
};
use crate::dialects::GeneratorClass;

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
        let colon = |id| self.ast.is(id, Kind::JSONExtract) && self.flag(id, "variant_extract");
        if !self.class.lineage().contains(&GeneratorClass::Spark)
            || !self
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

    /// What Spark and Databricks wrote and can read back, where sqlglot loses part of it.
    fn spark_sql(&mut self, id: NodeId) -> Result<Option<String>, super::SqlglotError> {
        // DuckDB's map literal: Spark writes none.
        if self.ast.is(id, Kind::ToMap) && self.ast[id].meta.get(FROM_DUCKDB).truthy() {
            return self.map_literal(id);
        }
        if !self.ast[id].meta.get(FROM_SPARK).truthy() {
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
            // Spark's `percentile` interpolates, DuckDB's `quantile` picks a value.
            Kind::Quantile if self.ast[id].meta.get(FROM_SPARK).truthy() => {
                if self.ast.child(id, "weight").is_some() {
                    self.unsupported("DuckDB has no weighted percentile")?;
                }
                let args = ["this", "quantile"].map(|key| self.ast.get(id, key).clone());
                self.func("QUANTILE_CONT", &args).map(Some)
            }
            _ => Ok(None),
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

    /// Spark's `v:a::STRING` is the string itself, while DuckDB's `->` keeps the JSON quotes.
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
        // `[*]` gives a list, which `->>` would not write as JSON.
        if !self.ast.is_type(to, &text)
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
        let lists = self.nulls_as_empty(&args)?;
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
