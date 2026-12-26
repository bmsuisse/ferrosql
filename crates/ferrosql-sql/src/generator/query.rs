use super::{Expressions, Generator, GeneratorOptions, Sql, csv, is_space};
use super::{prefixed, spaced};
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::dialects::helpers::{boolean, is_outer_generator};
use crate::errors::SqlglotError;
use crate::expressions::Name;

hooks! { query;
    join_sql => join_sql_base(id: NodeId, join_op: Option<&str>) -> Sql;
    order_sql => order_sql_base(id: NodeId, flat: bool) -> Sql;
    limit_sql => limit_sql_base(id: NodeId, top: bool) -> Sql;
    table_parts => table_parts_base(id: NodeId) -> Sql;
    set_operations => set_operations_base(id: NodeId) -> Sql;
    set_operation => set_operation_base(id: NodeId) -> Sql;
    options_modifier => options_modifier_base(id: NodeId) -> Sql;
    createable_sql => createable_sql_base(id: NodeId, located: &mut Vec<(crate::dialects::PropertiesLocation, NodeId)>) -> Sql;
    lateral_op => lateral_op_base(id: NodeId) -> Sql;
    offset_limit_modifiers => offset_limit_modifiers_base(id: NodeId, fetch: bool, limit: Option<NodeId>) -> Result<[String; 2], SqlglotError>;
    after_limit_modifiers => after_limit_modifiers_base(id: NodeId) -> Result<Vec<String>, SqlglotError>;
    refresh_options => refresh_options_base(id: NodeId) -> Sql;
    locate_properties => locate_properties_base(id: NodeId) -> Result<Vec<(crate::dialects::PropertiesLocation, NodeId)>, SqlglotError>;
    with_properties => with_properties_base(id: NodeId) -> Sql;
    root_properties => root_properties_base(id: NodeId) -> Sql;
}

// py: expressions/core.py::QUERY_MODIFIERS
const QUERY_MODIFIERS: [&str; 22] = [
    "laterals",
    "joins",
    "connect",
    "pivots",
    "prewhere",
    "where",
    "group",
    "having",
    "qualify",
    "windows",
    "distribute",
    "sort",
    "cluster",
    "order",
    "limit",
    "offset",
    "locks",
    "sample",
    "settings",
    "format",
    "options",
    "for_",
];

impl Generator {
    // py: generator.py::Generator.prepend_ctes
    pub fn prepend_ctes(&mut self, id: NodeId, sql: String) -> Sql {
        let with = self.sql_key(id, "with_")?;
        Ok(match with.is_empty() {
            true => sql,
            false => format!("{with}{}{sql}", self.sep(" ")),
        })
    }

    // py: generator.py::Generator.cte_sql
    pub fn cte_sql(&mut self, id: NodeId) -> Sql {
        self.reach("cte_sql");
        if let Some(alias) = self.ast.child(id, "alias") {
            let comments = self.ast.pop_comments(id);
            self.ast.add_comments(alias, &comments, false);
        }
        let alias = self.sql_key(id, "alias")?;
        let materialized = match self.ast.get(id, "materialized") {
            Value::Bool(false) => "NOT MATERIALIZED ",
            value if value.truthy() => "MATERIALIZED ",
            _ => "",
        };
        let keys = self.expressions(id, Expressions::flat("key_expressions"))?;
        let keys = match keys.is_empty() {
            true => keys,
            false => format!(" USING KEY ({keys})"),
        };
        let query = self.wrap(id)?;
        Ok(format!("{alias}{keys} AS {materialized}{query}"))
    }

    // py: generator.py::Generator.with_sql
    pub fn with_sql(&mut self, id: NodeId) -> Sql {
        let udfs = self.expressions(id, Expressions::flat("udfs"))?;
        let udfs = prefixed("WITH ", udfs);
        let sql = self.expressions(id, Expressions::flat("expressions"))?;
        let recursive = if self.flags.cte_recursive_keyword_required && self.flag(id, "recursive") {
            "RECURSIVE "
        } else {
            ""
        };
        let search = spaced(self.sql_key(id, "search")?);
        let cycle = spaced(self.sql_key(id, "cycle")?);
        let sql = match sql.is_empty() {
            true => sql,
            false => format!("WITH {recursive}{sql}{search}{cycle}"),
        };
        Ok(csv(&[udfs, sql], " "))
    }

    // py: generator.py::Generator.tablealias_sql
    pub fn tablealias_sql(&mut self, id: NodeId) -> Sql {
        let mut alias = self.sql_key(id, "this")?;
        let columns = self.expressions(id, Expressions::flat("columns"))?;
        let mut columns = match columns.is_empty() {
            true => columns,
            false => format!("({columns})"),
        };
        let in_cte = self.ast[id]
            .parent
            .is_some_and(|parent| self.ast.is(parent, Kind::CTE));
        if !columns.is_empty()
            && !self.flags.supports_table_alias_columns
            && !(self.flags.supports_named_cte_columns && in_cte)
        {
            columns.clear();
            self.unsupported("Named columns are not supported in table alias.")?;
        }
        if alias.is_empty() && !self.dialect.unnest_column_only {
            alias = self.next_name();
        }
        Ok(format!("{alias}{columns}"))
    }

    // py: generator.py::Generator.table_parts
    pub(crate) fn table_parts_base(&mut self, id: NodeId) -> Sql {
        self.reach("table_parts");
        let mut parts = Vec::new();
        for key in ["catalog", "db", "this"] {
            if !self.ast.get(id, key).is_none() {
                parts.push(self.sql_key(id, key)?);
            }
        }
        Ok(parts.join("."))
    }

    pub fn table_sql(&mut self, id: NodeId) -> Sql {
        self.table_sql_sep(id, " AS ")
    }

    // py: generator.py::Generator.table_sql
    pub(crate) fn table_sql_sep(&mut self, id: NodeId, sep: &str) -> Sql {
        self.reach("table_sql");
        let mut table = self.table_parts(id)?;
        let only = if self.flag(id, "only") { "ONLY " } else { "" };
        let partition = spaced(self.sql_key(id, "partition")?);
        let version = spaced(self.sql_key(id, "version")?);
        let alias = self.sql_key(id, "alias")?;
        let mut alias = match alias.is_empty() {
            true => alias,
            false => format!("{sep}{alias}"),
        };
        let sample = self.sql_key(id, "sample")?;
        let (mut pre_alias, mut post_alias) = match self.dialect.alias_post_tablesample {
            true => (sample, String::new()),
            false => (String::new(), sample),
        };
        if self.dialect.alias_post_version {
            pre_alias.push_str(&version);
        } else {
            post_alias.push_str(&version);
        }
        let hints = self.expressions(
            id,
            Expressions {
                sep: " ",
                ..Expressions::key("hints")
            },
        )?;
        let hints = match self.flags.table_hints {
            true => spaced(hints),
            false => String::new(),
        };
        let pivots = self.expressions(
            id,
            Expressions {
                sep: "",
                ..Expressions::flat("pivots")
            },
        )?;
        let joins = self.expressions(
            id,
            Expressions {
                sep: "",
                ..Expressions::flat("joins")
            },
        )?;
        let joins = self.indent(&joins, 0, None, true, false);
        let laterals = self.expressions(
            id,
            Expressions {
                sep: "",
                ..Expressions::key("laterals")
            },
        )?;
        let mut file_format = self.sql_key(id, "format")?;
        let mut pattern = self.sql_key(id, "pattern")?;
        if !file_format.is_empty() {
            if !pattern.is_empty() {
                pattern = format!(", PATTERN => {pattern}");
            }
            file_format = format!(" (FILE_FORMAT => {file_format}{pattern})");
        } else if !pattern.is_empty() {
            file_format = format!(" (PATTERN => {pattern})");
        }
        let mut ordinality = String::new();
        if self.flag(id, "ordinality") {
            ordinality = format!(" WITH ORDINALITY{alias}");
            alias.clear();
        }
        let when = self.sql_key(id, "when")?;
        if !when.is_empty() {
            if self.flags.historical_data_post_alias {
                alias = format!("{alias} {when}");
            } else {
                table = format!("{table} {when}");
            }
        }
        let changes = spaced(self.sql_key(id, "changes")?);
        let rows_from = self.expressions(id, Expressions::key("rows_from"))?;
        if !rows_from.is_empty() {
            table = format!("ROWS FROM {}", self.wrap_sql(&rows_from));
        }
        let indexed = match self.ast.get(id, "indexed") {
            Value::None => String::new(),
            value if value.truthy() => {
                format!(" INDEXED BY {}", self.sql_key(id, "indexed")?)
            }
            _ => " NOT INDEXED".to_owned(),
        };
        Ok(format!(
            "{only}{table}{changes}{partition}{file_format}{pre_alias}{alias}{indexed}{hints}{pivots}{post_alias}{joins}{laterals}{ordinality}"
        ))
    }

    pub fn subquery_sql(&mut self, id: NodeId) -> Sql {
        self.subquery_sql_sep(id, " AS ")
    }

    // py: generator.py::Generator.subquery_sql
    pub(crate) fn subquery_sql_sep(&mut self, id: NodeId, sep: &str) -> Sql {
        self.reach("subquery_sql");
        let alias = self.sql_key(id, "alias")?;
        let mut alias = match alias.is_empty() {
            true => alias,
            false => format!("{sep}{alias}"),
        };
        let sample = self.sql_key(id, "sample")?;
        if self.dialect.alias_post_tablesample && !sample.is_empty() {
            alias = format!("{sample}{alias}");
            self.ast.set(id, "sample", Value::None);
        }
        let pivots = self.expressions(
            id,
            Expressions {
                sep: "",
                ..Expressions::flat("pivots")
            },
        )?;
        let query = self.wrap(id)?;
        let sql = self.query_modifiers(id, vec![query, alias, pivots])?;
        self.prepend_ctes(id, sql)
    }

    // py: generator.py::Generator.select_sql
    fn select_as_struct(&mut self, id: NodeId) -> Sql {
        let projections: Vec<NodeId> = self
            .ast
            .expressions(id)
            .iter()
            .filter_map(Value::as_node)
            .collect();
        let mut fields = Vec::with_capacity(projections.len());
        for projection in projections {
            if !self.ast.is(projection, Kind::Alias) {
                fields.push(Value::Node(projection));
                continue;
            }
            let this = self.ast.get(projection, "alias").clone();
            let expression = self.ast.get(projection, "this").clone();
            fields.push(Value::Node(make!(
                self.ast,
                Kind::PropertyEQ,
                this,
                expression
            )));
        }
        let fields = Value::List(fields);
        let node = make!(self.ast, Kind::Struct, expressions = fields);
        let sql = Value::from(self.sql(node)?);
        self.join_expressions(&[sql], Expressions::default())
    }

    // py: generator.py::Generator.select_sql
    pub fn select_sql(&mut self, id: NodeId) -> Sql {
        self.reach("select_sql");
        let into = self.ast.child(id, "into");
        if !self.flags.supports_select_into
            && let Some(into) = into
        {
            self.ast.pop(into);
        }

        let hint = self.sql_key(id, "hint")?;
        let distinct = spaced(self.sql_key(id, "distinct")?);
        let mut kind = self.sql_key(id, "kind")?;
        let mut top = String::new();
        if self.flags.limit_is_top
            && let Some(limit) = self.ast.child(id, "limit")
            && self.ast.is(limit, Kind::Limit)
        {
            top = self.limit_sql(limit, true)?;
            self.ast.pop(limit);
        }
        let mut expressions = self.expressions(id, Expressions::default())?;

        if !kind.is_empty() {
            if self.flags.select_kinds.contains(&kind.as_str()) {
                kind = format!(" AS {kind}");
            } else {
                if kind == "STRUCT" {
                    expressions = self.select_as_struct(id)?;
                }
                kind.clear();
            }
        }

        let modifiers = self.expressions(
            id,
            Expressions {
                sep: " ",
                ..Expressions::key("operation_modifiers")
            },
        )?;
        let modifiers = match modifiers.is_empty() {
            true => modifiers,
            false => format!("{}{modifiers}", self.sep(" ")),
        };

        let exclude = self.ast.get(id, "exclude").items().to_vec();
        if !self.flags.star_exclude_requires_derived_table && !exclude.is_empty() {
            let exclude = self.join_expressions(
                &exclude,
                Expressions {
                    flat: true,
                    ..Expressions::default()
                },
            )?;
            expressions = format!("{expressions}{} ({exclude})", self.seg("EXCLUDE", " "));
        }

        let top_distinct = match self.flags.limit_is_top {
            true => format!("{distinct}{hint}{top}"),
            false => format!("{top}{hint}{distinct}"),
        };
        if !expressions.is_empty() {
            expressions = format!("{}{expressions}", self.sep(" "));
        }

        // `comment=False` has no effect when a key is given
        let into_sql = self.sql_key(id, "into")?;
        let from = self.sql_key(id, "from_")?;
        let select = format!("SELECT{top_distinct}{modifiers}{kind}{expressions}");
        let mut sql = self.query_modifiers(id, vec![select, into_sql, from])?;

        // the comments go before the CTEs
        if self.flag(id, "with_") {
            sql = self.maybe_comment(sql, id);
            self.ast.pop_comments(id);
        }
        sql = self.prepend_ctes(id, sql)?;

        if self.flags.star_exclude_requires_derived_table && !exclude.is_empty() {
            self.ast.set(id, "exclude", Value::None);
            let subquery = self.ast.subquery(id, None, false)?;
            let star = make!(self.ast, Kind::Star, except_ = exclude);
            let select = self.ast.select(&[star], true)?;
            self.ast.from_(select, subquery, false);
            sql = self.sql(select)?;
        }

        if !self.flags.supports_select_into
            && let Some(into) = into
        {
            let table_kind = if self.flag(into, "temporary") {
                " TEMPORARY"
            } else if self.flags.supports_unlogged_tables && self.flag(into, "unlogged") {
                " UNLOGGED"
            } else {
                ""
            };
            let table = self.sql_key(into, "this")?;
            sql = format!("CREATE{table_kind} TABLE {table} AS {sql}");
        }
        Ok(sql)
    }

    // py: generator.py::Generator.query_modifiers
    pub fn query_modifiers(&mut self, id: NodeId, mut sqls: Vec<String>) -> Sql {
        let mut limit = self.ast.child(id, "limit");
        if let Some(node) = limit {
            if self.flags.limit_fetch == "LIMIT" && self.ast.is(node, Kind::Fetch) {
                let count = match self.ast.child(node, "count") {
                    Some(count) => self.ast.copy(count),
                    None => self.ast.number("1"),
                };
                limit = Some(make!(self.ast, Kind::Limit, expression = count));
            } else if self.flags.limit_fetch == "FETCH"
                && self.ast.is(node, Kind::Limit)
                && !self.is_limit_all(node)
            {
                let count = self.ast.child(node, "expression").map(|c| self.ast.copy(c));
                limit = Some(make!(
                    self.ast,
                    Kind::Fetch,
                    direction = Value::Str("FIRST".to_owned()),
                    count
                ));
            }
        }

        for join in self.nodes(id, "joins") {
            sqls.push(self.sql(join)?);
        }
        for lateral in self.nodes(id, "laterals") {
            sqls.push(self.sql(lateral)?);
        }
        for key in ["prewhere", "where", "connect", "group", "having"] {
            sqls.push(self.sql_key(id, key)?);
        }
        // py: generator.py::Generator.AFTER_HAVING_MODIFIER_TRANSFORMS
        for &(key, _) in self.flags.after_having_modifier_transforms {
            sqls.push(match key {
                "windows" if self.flag(id, "windows") => {
                    let windows = self.expressions(id, Expressions::flat("windows"))?;
                    format!("{}{windows}", self.seg("WINDOW ", " "))
                }
                "windows" => String::new(),
                key => self.sql_key(id, key)?,
            });
        }
        sqls.push(self.sql_key(id, "order")?);
        let fetch = limit.is_some_and(|limit| self.ast.is(limit, Kind::Fetch));
        sqls.extend(self.offset_limit_modifiers(id, fetch, limit)?);
        sqls.extend(self.after_limit_modifiers(id)?);
        sqls.push(self.sql_key(id, "for_")?);
        sqls.push(self.options_modifier(id)?);
        Ok(csv(&sqls, ""))
    }

    // py: expressions/query.py::Limit.is_limit_all
    pub(crate) fn is_limit_all(&self, id: NodeId) -> bool {
        self.ast.child(id, "expression").is_some_and(|expression| {
            self.ast.is(expression, Kind::Var)
                && self.ast.name(expression).eq_ignore_ascii_case("ALL")
        })
    }

    // py: generator.py::Generator.options_modifier
    pub fn options_modifier_base(&mut self, id: NodeId) -> Sql {
        self.reach("options_modifier");
        Ok(spaced(self.expressions(id, Expressions::key("options"))?))
    }

    // py: generator.py::Generator.offset_limit_modifiers
    pub(crate) fn offset_limit_modifiers_base(
        &mut self,
        id: NodeId,
        fetch: bool,
        limit: Option<NodeId>,
    ) -> Result<[String; 2], SqlglotError> {
        self.reach("offset_limit_modifiers");
        let limit_sql = |generator: &mut Self| match limit {
            Some(limit) => generator.sql(limit),
            None => Ok(String::new()),
        };
        Ok(match fetch {
            true => [self.sql_key(id, "offset")?, limit_sql(self)?],
            false => [limit_sql(self)?, self.sql_key(id, "offset")?],
        })
    }

    // py: generator.py::Generator.after_limit_modifiers
    fn after_limit_modifiers_base(&mut self, id: NodeId) -> Result<Vec<String>, SqlglotError> {
        self.reach("after_limit_modifiers");
        let locks = self.expressions(
            id,
            Expressions {
                sep: " ",
                ..Expressions::key("locks")
            },
        )?;
        Ok(vec![spaced(locks), self.sql_key(id, "sample")?])
    }

    // py: generator.py::Generator.from_sql
    pub fn from_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        Ok(format!("{} {this}", self.seg("FROM", " ")))
    }

    // py: generator.py::Generator.join_sql
    pub fn join_sql_base(&mut self, mut id: NodeId, join_op: Option<&str>) -> Sql {
        self.reach("join_sql");
        if self.flag(id, "match_condition") && !self.flags.supports_match_condition {
            match self.ast.child(id, "match_condition") {
                Some(condition) if self.flags.match_condition_in_on && !self.flag(id, "using") => {
                    id = self.ast.on(id, &[condition], true, true)?;
                    self.ast.set(id, "match_condition", Value::None);
                    // Snowflake ASOF joins preserve unmatched left rows.
                    self.ast.set(id, "side", "LEFT");
                }
                _ => self.unsupported("MATCH_CONDITION is not supported")?,
            }
        }

        self.keep_outer_rows(id)?;
        let kind = self.ast.text(id, "kind").to_uppercase();
        let side = match !self.flags.semi_anti_join_with_side && (kind == "SEMI" || kind == "ANTI")
        {
            true => String::new(),
            false => self.ast.text(id, "side").to_uppercase(),
        };
        let global = if self.flag(id, "global_") {
            "GLOBAL"
        } else {
            ""
        };
        let hint = match self.flags.join_hints {
            true => self.ast.text(id, "hint").to_uppercase(),
            false => String::new(),
        };
        let directed = match self.flag(id, "directed") && self.flags.directed_joins {
            true => "DIRECTED",
            false => "",
        };
        let method = self.ast.text(id, "method").to_uppercase();
        let mut op = csv(
            &[
                method,
                global.to_owned(),
                side,
                kind,
                hint,
                directed.to_owned(),
            ],
            " ",
        );

        let match_cond = self.sql_key(id, "match_condition")?;
        let match_cond = match match_cond.is_empty() {
            true => match_cond,
            false => format!(" MATCH_CONDITION ({match_cond})"),
        };
        let nearest = spaced(self.sql_key(id, "nearest")?);

        let mut on = self.sql_key(id, "on")?;
        let using = self.ast.get(id, "using").items().to_vec();
        if on.is_empty() && !using.is_empty() {
            let mut columns = Vec::with_capacity(using.len());
            for column in &using {
                columns.push(self.sql_value(column)?);
            }
            on = csv(&columns, ", ");
        }

        let this = self.ast.child(id, "this");
        let mut this_sql = self.sql_key(id, "this")?;
        if self.captures_join(id) {
            this_sql = self.wrap_sql(&this_sql);
        }
        let expressions = self.expressions(id, Expressions::default())?;
        if !expressions.is_empty() {
            this_sql = format!("{this_sql},{}", self.seg(&expressions, " "));
        }

        if !on.is_empty() {
            on = self.indent(&on, 0, None, true, false);
            let space = match self.options.pretty {
                true => self.seg(&" ".repeat(self.options.pad), " "),
                false => " ".to_owned(),
            };
            on = match using.is_empty() {
                true => format!("{space}ON {on}"),
                false => format!("{space}USING ({on})"),
            };
        } else if op.is_empty() && nearest.is_empty() {
            let applied = this.is_some_and(|this| {
                self.ast.is(this, Kind::Lateral) && !self.ast.get(this, "cross_apply").is_none()
            });
            return Ok(match applied {
                true => format!(" {this_sql}"),
                false => format!(", {this_sql}"),
            });
        }

        if let Some(join_op) = join_op.filter(|join_op| !join_op.is_empty()) {
            op = join_op.to_owned();
        } else if op != "STRAIGHT_JOIN" {
            op = csv(&[op, "JOIN".to_owned()], " ");
        }

        let pivots = self.expressions(
            id,
            Expressions {
                sep: "",
                ..Expressions::flat("pivots")
            },
        )?;
        Ok(format!(
            "{} {this_sql}{match_cond}{nearest}{on}{pivots}",
            self.seg(&op, " ")
        ))
    }

    /// `JOIN LATERAL EXPLODE_OUTER(..)` becomes a left join where the generator turns into
    /// `UNNEST`, which drops NULL and empty arrays otherwise. The condition of an inner join
    /// then filters in `WHERE` (docs/fixes.md).
    fn keep_outer_rows(&mut self, id: NodeId) -> Result<(), SqlglotError> {
        let unnests = self.dialect.data.class_name == "DuckDB"
            || self.flags.supports_left_join_unnest == Some(true);
        let outer = self.ast.child(id, "this").is_some_and(|lateral| {
            self.ast.is(lateral, Kind::Lateral)
                && !self.flag(lateral, "view")
                && self
                    .ast
                    .child(lateral, "this")
                    .is_some_and(|this| is_outer_generator(&self.ast, this))
        });
        if !unnests || !outer || self.ast.text(id, "side").eq_ignore_ascii_case("LEFT") {
            return Ok(());
        }
        let inner = matches!(
            self.ast.text(id, "kind").to_uppercase().as_str(),
            "" | "CROSS" | "INNER"
        ) && ["side", "method", "using"]
            .iter()
            .all(|key| !self.flag(id, key));
        let condition = self
            .ast
            .child(id, "on")
            .filter(|&on| !(self.ast.is(on, Kind::Boolean) && self.ast.get(on, "this").truthy()));
        let select = self.ast[id].parent.filter(|&parent| {
            // A later RIGHT or FULL join would see rows that `WHERE` has not removed yet
            self.ast.is(parent, Kind::Select)
                && self.ast.get(parent, "joins").items().iter().all(|join| {
                    join.as_node().is_none_or(|join| {
                        !matches!(
                            self.ast.text(join, "side").to_uppercase().as_str(),
                            "RIGHT" | "FULL"
                        )
                    })
                })
        });
        if !inner || (condition.is_some() && select.is_none()) {
            return Err(SqlglotError::Unsupported(
                "Cannot keep the NULL or empty arrays of an outer generator in this join"
                    .to_owned(),
            ));
        }
        if let (Some(condition), Some(select)) = (condition, select) {
            self.ast.where_(select, &[condition], true, false)?;
        }
        let on = boolean(&mut self.ast, true);
        self.ast.set(id, "on", on);
        self.ast.set(id, "kind", Value::None);
        self.ast.set(id, "side", "LEFT");
        Ok(())
    }

    pub(crate) fn join_entry(&mut self, id: NodeId) -> Sql {
        self.join_sql(id, None)
    }

    // py: generator.py::Generator.lateral_sql
    pub fn lateral_sql(&mut self, id: NodeId) -> Sql {
        self.reach("lateral_sql");
        let this = self.sql_key(id, "this")?;
        if self.flag(id, "view") {
            let alias = self.ast.child(id, "alias");
            let (columns, name) = match alias {
                Some(alias) => (
                    self.expressions(alias, Expressions::flat("columns"))?,
                    self.ast.name(alias).to_owned(),
                ),
                None => return Err(SqlglotError::Value("LATERAL VIEW without alias".to_owned())),
            };
            let table = spaced(name);
            let columns = prefixed(" AS ", columns);
            let outer = if self.flag(id, "outer") { " OUTER" } else { "" };
            let op = self.seg(&format!("LATERAL VIEW{outer}"), " ");
            return Ok(format!("{op}{}{this}{table}{columns}", self.sep(" ")));
        }

        let mut alias = self.ast.child(id, "alias");
        if self.flags.unnest_with_ordinality
            && let Some(table_alias) = alias
            && let Some(unnest) = self.ast.child(id, "this")
            && self.ast.is(unnest, Kind::Unnest)
            && let Some(offset) = self.ast.child(unnest, "offset")
            && self.ast.is(offset, Kind::Identifier)
        {
            let copy = self.ast.copy(table_alias);
            let offset = self.ast.copy(offset);
            self.ast.append(copy, "columns", offset);
            alias = Some(copy);
        }
        let alias = match alias {
            Some(alias) => self.sql(alias)?,
            None => String::new(),
        };
        let mut alias = prefixed(" AS ", alias);
        let mut ordinality = String::new();
        if self.flag(id, "ordinality") {
            ordinality = format!(" WITH ORDINALITY{alias}");
            alias.clear();
        }
        let op = self.lateral_op(id)?;
        Ok(format!("{op} {this}{alias}{ordinality}"))
    }

    // py: generator.py::Generator.lateral_op
    fn lateral_op_base(&mut self, id: NodeId) -> Sql {
        self.reach("lateral_op");
        let op = match self.ast.get(id, "cross_apply") {
            Value::Bool(true) => "INNER JOIN ",
            Value::Bool(false) => "LEFT JOIN ",
            _ => "",
        };
        Ok(format!("{op}LATERAL"))
    }

    fn clause(&mut self, keyword: &str, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let this = self.indent(&this, 0, None, false, false);
        Ok(format!("{}{}{this}", self.seg(keyword, " "), self.sep(" ")))
    }

    // py: generator.py::Generator.prewhere_sql
    pub fn prewhere_sql(&mut self, _id: NodeId) -> Sql {
        Ok(String::new())
    }

    // py: generator.py::Generator.where_sql
    pub fn where_sql(&mut self, id: NodeId) -> Sql {
        self.clause("WHERE", id)
    }

    // py: generator.py::Generator.having_sql
    pub fn having_sql(&mut self, id: NodeId) -> Sql {
        self.clause("HAVING", id)
    }

    // py: generator.py::Generator.qualify_sql
    pub fn qualify_sql(&mut self, id: NodeId) -> Sql {
        self.clause("QUALIFY", id)
    }

    // py: generator.py::Generator.op_expressions
    pub fn op_expressions(&mut self, op: &str, id: NodeId, flat: bool) -> Sql {
        let flat = flat
            || self.ast[id]
                .parent
                .is_some_and(|parent| self.ast.is(parent, Kind::Properties));
        let expressions = self.expressions(
            id,
            Expressions {
                flat,
                ..Expressions::default()
            },
        )?;
        if flat {
            return Ok(format!("{op} {expressions}"));
        }
        let sep = match expressions.is_empty() {
            true => String::new(),
            false => self.sep(" "),
        };
        Ok(format!("{}{sep}{expressions}", self.seg(op, " ")))
    }

    // py: generator.py::Generator.group_sql
    pub fn group_sql(&mut self, id: NodeId) -> Sql {
        self.reach("group_sql");
        let modifier = match self.ast.get(id, "all") {
            Value::Bool(true) => " ALL",
            Value::Bool(false) => " DISTINCT",
            _ => "",
        };
        let mut group_by = self.op_expressions(&format!("GROUP BY{modifier}"), id, false)?;
        let grouping_sets = self.expressions(id, Expressions::key("grouping_sets"))?;
        let cube = self.expressions(id, Expressions::key("cube"))?;
        let rollup = self.expressions(id, Expressions::key("rollup"))?;
        let totals = if self.flag(id, "totals") {
            self.seg("WITH TOTALS", " ")
        } else {
            String::new()
        };
        let segment = |sql: &str| match sql.is_empty() {
            true => String::new(),
            false => self.seg(sql, " "),
        };
        let groupings = csv(
            &[
                segment(&grouping_sets),
                segment(&cube),
                segment(&rollup),
                totals,
            ],
            self.flags.groupings_sep,
        );

        if self.flag(id, "expressions")
            && !groupings.is_empty()
            && !matches!(
                groupings.trim_matches(super::is_space),
                "WITH CUBE" | "WITH ROLLUP"
            )
        {
            let mut add_separator = true;
            if !grouping_sets.is_empty() {
                if self.flags.supports_grouping_sets_as_suffix {
                    add_separator = false;
                } else {
                    self.unsupported(
                        "GROUPING SETS without a comma after GROUP BY expressions is not supported",
                    )?;
                }
            }
            if add_separator {
                group_by.push_str(self.flags.groupings_sep);
            }
        }
        Ok(format!("{group_by}{groupings}"))
    }

    fn grouping(&mut self, keyword: &str, id: NodeId) -> Sql {
        let expressions = self.expressions(
            id,
            Expressions {
                indent: false,
                ..Expressions::default()
            },
        )?;
        if expressions.is_empty() && keyword != "GROUPING SETS" {
            return Ok(format!("WITH {keyword}"));
        }
        Ok(format!("{keyword} {}", self.wrap_sql(&expressions)))
    }

    // py: generator.py::Generator.rollup_sql
    pub fn rollup_sql(&mut self, id: NodeId) -> Sql {
        self.grouping("ROLLUP", id)
    }

    // py: generator.py::Generator.cube_sql
    pub fn cube_sql(&mut self, id: NodeId) -> Sql {
        self.grouping("CUBE", id)
    }

    // py: generator.py::Generator.groupingsets_sql
    pub fn groupingsets_sql(&mut self, id: NodeId) -> Sql {
        self.grouping("GROUPING SETS", id)
    }

    // py: generator.py::Generator.order_sql
    fn order_sql_base(&mut self, id: NodeId, flat: bool) -> Sql {
        let mut this = self.sql_key(id, "this")?;
        if !this.is_empty() {
            this.push(' ');
        }
        let siblings = if self.flag(id, "siblings") {
            "SIBLINGS "
        } else {
            ""
        };
        let flat = flat || !this.is_empty();
        self.op_expressions(&format!("{this}ORDER {siblings}BY"), id, flat)
    }

    pub(crate) fn order_entry(&mut self, id: NodeId) -> Sql {
        self.order_sql(id, false)
    }

    // py: generator.py::Generator.cluster_sql
    pub fn cluster_sql(&mut self, id: NodeId) -> Sql {
        self.op_expressions("CLUSTER BY", id, false)
    }

    // py: generator.py::Generator.distribute_sql
    pub fn distribute_sql(&mut self, id: NodeId) -> Sql {
        self.op_expressions("DISTRIBUTE BY", id, false)
    }

    // py: generator.py::Generator.sort_sql
    pub fn sort_sql(&mut self, id: NodeId) -> Sql {
        self.op_expressions("SORT BY", id, false)
    }

    // py: generator.py::Generator.ordered_sql
    pub fn ordered_sql(&mut self, id: NodeId) -> Sql {
        self.reach("ordered_sql");
        let desc_value = self.ast.get(id, "desc").clone();
        let desc = desc_value.truthy();
        let asc = !desc;
        let nulls_first = self.flag(id, "nulls_first");
        let nulls_last = !nulls_first;
        let large = self.dialect.null_ordering == "nulls_are_large";
        let small = self.dialect.null_ordering == "nulls_are_small";
        let last = self.dialect.null_ordering == "nulls_are_last";

        let mut this = self.sql_key(id, "this")?;
        let sort_order = match desc_value {
            _ if desc => " DESC",
            Value::Bool(false) => " ASC",
            _ => "",
        };
        let mut change = "";
        if nulls_first && ((asc && large) || (desc && small) || last) {
            change = " NULLS FIRST";
        } else if nulls_last && ((asc && small) || (desc && large)) && !last {
            change = " NULLS LAST";
        }

        if !change.is_empty() && self.flags.null_ordering_supported != Some(true) {
            change = self.unsupported_null_ordering(id, &mut this, change, sort_order)?;
        }

        let with_fill = spaced(self.sql_key(id, "with_fill")?);
        Ok(format!("{this}{sort_order}{change}{with_fill}"))
    }

    // py: generator.py::Generator.ordered_sql
    fn unsupported_null_ordering(
        &mut self,
        id: NodeId,
        this: &mut String,
        change: &'static str,
        sort_order: &str,
    ) -> Result<&'static str, SqlglotError> {
        const WITH_NULL_ORDERING: [Kind; 11] = [
            Kind::CumeDist,
            Kind::DenseRank,
            Kind::FirstValue,
            Kind::Lag,
            Kind::LastValue,
            Kind::Lead,
            Kind::NthValue,
            Kind::Ntile,
            Kind::PercentRank,
            Kind::Rank,
            Kind::RowNumber,
        ];
        let window = self.ast.find_ancestor(id, &[Kind::Window, Kind::Select]);
        let window = window.filter(|&node| self.ast.is(node, Kind::Window));
        let mut function = window.and_then(|window| self.ast.child(window, "this"));
        if let Some(node) = function
            && self
                .ast
                .is_any(node, &[Kind::IgnoreNulls, Kind::RespectNulls])
        {
            function = self.ast.child(node, "this");
        }
        let spec = window.and_then(|window| self.ast.child(window, "spec"));
        let rows = spec.is_none_or(|spec| self.ast.text(spec, "kind").to_uppercase() == "ROWS");
        let bigquery = self.flags.null_ordering_supported == Some(false);
        if bigquery
            && rows
            && function.is_some_and(|node| WITH_NULL_ORDERING.contains(&self.ast[node].kind))
        {
            return Ok(change);
        }
        if let (Some(function), Some(_)) = (function, spec) {
            let name = self.ast[function].kind.info().sql_names.first();
            let message = format!(
                "'{}' translation not supported in window function {}",
                change.trim(),
                name.copied().unwrap_or_default()
            );
            self.unsupported(&message)?;
            return Ok("");
        }
        if self.flags.null_ordering_supported.is_none() {
            self.simulate_null_ordering(id, this, change)?;
            return Ok("");
        }
        // BigQuery refuses these under an aggregate, or under a window holding one
        let restricted = match sort_order == " DESC" {
            true => change == " NULLS FIRST",
            false => change == " NULLS LAST",
        };
        if !restricted {
            return Ok(change);
        }
        let mut ancestor = self
            .ast
            .find_ancestor(id, &[Kind::AggFunc, Kind::Window, Kind::Select]);
        if let Some(node) = ancestor
            && self.ast.is(node, Kind::Window)
        {
            ancestor = self.ast.child(node, "this");
        }
        let Some(function) = ancestor.filter(|&node| self.ast.is(node, Kind::AggFunc)) else {
            return Ok(change);
        };
        let name = self.ast[function].kind.info().sql_names.first();
        let message = format!(
            "'{}' translation not supported for aggregate function {} with {sort_order} sort order",
            change.trim(),
            name.copied().unwrap_or_default()
        );
        self.unsupported(&message)?;
        Ok("")
    }

    // py: generator.py::Generator.ordered_sql
    fn simulate_null_ordering(
        &mut self,
        id: NodeId,
        this: &mut String,
        change: &str,
    ) -> Result<(), SqlglotError> {
        let key = self.ast.child(id, "this");
        if key.is_some_and(|key| self.ast.is_int(key)) {
            let message = format!(
                "'{}' translation not supported with positional ordering",
                change.trim()
            );
            return self.unsupported(&message);
        }
        if key.is_some_and(|key| self.ast.is(key, Kind::Rand)) {
            return Ok(());
        }
        let target = match self.resolve_ordered_for_null_ordering_simulation(id)? {
            Some(resolved) => self.sql(resolved)?,
            None => this.clone(),
        };
        let order = if change == " NULLS FIRST" {
            " DESC"
        } else {
            ""
        };
        *this = format!("CASE WHEN {target} IS NULL THEN 1 ELSE 0 END{order}, {target}");
        Ok(())
    }

    // py: generator.py::Generator._resolve_ordered_for_null_ordering_simulation
    fn resolve_ordered_for_null_ordering_simulation(
        &mut self,
        id: NodeId,
    ) -> Result<Option<NodeId>, SqlglotError> {
        let Some(column) = self.ast.child(id, "this") else {
            return Ok(None);
        };
        if !self.ast.is(column, Kind::Column) || !self.ast.text(column, "table").is_empty() {
            return Ok(None);
        }
        let order = self.ast[id].parent;
        let select = order
            .filter(|&order| self.ast.is(order, Kind::Order))
            .and_then(|order| self.ast[order].parent);
        let Some(select) = select.filter(|&select| self.ast.is(select, Kind::Select)) else {
            return Ok(None);
        };
        let name = self.ast.name(column).to_string();
        let mut matched = self.ast.selects(select)?;
        matched.retain(|&projection| self.ast.output_name(projection) == name);
        let &[projection] = matched.as_slice() else {
            return Ok(None);
        };
        let resolved = match self.ast.is(projection, Kind::Alias) {
            true => self.ast.child(projection, "this"),
            false => Some(projection),
        };
        Ok(resolved.filter(|&node| {
            !(self.ast.is(node, Kind::Column)
                && self.ast.text(node, "table").is_empty()
                && self.ast.name(node) == name)
        }))
    }

    // py: generator.py::Generator._simplify_unless_literal
    pub(crate) fn simplify_unless_literal(&mut self, id: NodeId) -> Result<NodeId, SqlglotError> {
        match self.ast.is(id, Kind::Literal) {
            true => Ok(id),
            false => {
                crate::optimizer::simplify::simplify(&mut self.ast, id, false, false, &self.dialect)
            }
        }
    }

    // py: generator.py::Generator.limit_sql
    fn limit_sql_base(&mut self, id: NodeId, top: bool) -> Sql {
        let this = self.sql_key(id, "this")?;
        if self.is_limit_all(id) && !self.dialect.supports_limit_all {
            return Ok(this);
        }
        let mut args = Vec::new();
        for key in ["offset", "expression"] {
            if let Some(node) = self.ast.child(id, key) {
                args.push(match self.flags.limit_only_literals {
                    true => self.simplify_unless_literal(node)?,
                    false => node,
                });
            }
        }
        let mut sqls = Vec::with_capacity(args.len());
        for &node in &args {
            sqls.push(self.sql(node)?);
        }
        let mut args_sql = sqls.join(", ");
        if top && args.iter().any(|&node| !self.ast.is_number(node)) {
            args_sql = format!("({args_sql})");
        }
        let by = self.expressions(id, Expressions::flat("expressions"))?;
        let options = self.sql_key(id, "limit_options")?;
        let by = prefixed(" BY ", by);
        let keyword = self.seg(if top { "TOP" } else { "LIMIT" }, " ");
        Ok(format!("{this}{keyword} {args_sql}{options}{by}"))
    }

    pub(crate) fn limit_entry(&mut self, id: NodeId) -> Sql {
        self.limit_sql(id, false)
    }

    // py: generator.py::Generator.offset_sql
    pub fn offset_sql(&mut self, id: NodeId) -> Sql {
        self.reach("offset_sql");
        let this = self.sql_key(id, "this")?;
        let value = match self.ast.child(id, "expression") {
            Some(node) => {
                let node = match self.flags.limit_only_literals {
                    true => self.simplify_unless_literal(node)?,
                    false => node,
                };
                self.sql(node)?
            }
            None => String::new(),
        };
        let by = self.expressions(id, Expressions::flat("expressions"))?;
        let by = prefixed(" BY ", by);
        Ok(format!("{this}{} {value}{by}", self.seg("OFFSET", " ")))
    }

    // py: generator.py::Generator.fetch_sql
    pub fn fetch_sql(&mut self, id: NodeId) -> Sql {
        let direction = spaced(self.str_of(id, "direction")?);
        let count = spaced(self.sql_key(id, "count")?);
        let mut options = self.sql_key(id, "limit_options")?;
        if options.is_empty() {
            options = " ROWS ONLY".to_owned();
        }
        Ok(format!(
            "{}{direction}{count}{options}",
            self.seg("FETCH", " ")
        ))
    }

    // py: generator.py::Generator.limitoptions_sql
    pub fn limitoptions_sql(&mut self, id: NodeId) -> Sql {
        let percent = if self.flag(id, "percent") {
            " PERCENT"
        } else {
            ""
        };
        let rows = if self.flag(id, "rows") { " ROWS" } else { "" };
        let mut ties = if self.flag(id, "with_ties") {
            " WITH TIES"
        } else {
            ""
        };
        if ties.is_empty() && !rows.is_empty() {
            ties = " ONLY";
        }
        Ok(format!("{percent}{rows}{ties}"))
    }

    // py: generator.py::Generator.lock_sql
    pub fn lock_sql(&mut self, id: NodeId) -> Sql {
        if !self.flags.locking_reads_supported {
            self.unsupported("Locking reads using 'FOR UPDATE/SHARE' are not supported")?;
            return Ok(String::new());
        }
        let key = self.flag(id, "key");
        let lock = match (self.flag(id, "update"), key) {
            (true, true) => "FOR NO KEY UPDATE",
            (true, false) => "FOR UPDATE",
            (false, true) => "FOR KEY SHARE",
            (false, false) => "FOR SHARE",
        };
        let expressions = self.expressions(id, Expressions::flat("expressions"))?;
        let expressions = prefixed(" OF ", expressions);
        let wait = match self.ast.child(id, "wait") {
            Some(node) if self.ast.is(node, Kind::Literal) => {
                format!(" WAIT {}", self.sql(node)?)
            }
            _ => match self.ast.get(id, "wait") {
                Value::None => String::new(),
                value if value.truthy() => " NOWAIT".to_owned(),
                _ => " SKIP LOCKED".to_owned(),
            },
        };
        Ok(format!("{lock}{expressions}{wait}"))
    }

    // py: generator.py::Generator.set_operations
    pub fn set_operations_base(&mut self, id: NodeId) -> Sql {
        self.reach("set_operations");
        const MODIFIERS: [&str; 3] = ["limit", "order", "offset"];
        if !self.flags.set_op_modifiers && MODIFIERS.iter().any(|key| self.flag(id, key)) {
            let alias = Some(Name::Str("_l_0"));
            let select = self.ast.select_from_subquery(id, alias, false)?;
            let star = make!(self.ast, Kind::Star);
            self.ast.append(select, "expressions", star);
            // py: generator.py::Generator._move_ctes_to_top_level
            let nested = self
                .flags
                .expressions_without_nested_ctes
                .contains(&Kind::Select)
                && self
                    .ast
                    .find_all(select, &[Kind::With], true)
                    .any(|with| self.ast[with].parent != Some(select));
            let select = match nested {
                true => crate::transforms::move_ctes_to_top_level(&mut self.ast, select)?,
                false => select,
            };
            for key in MODIFIERS {
                if let Some(value) = self.ast.child(id, key) {
                    self.ast.pop(value);
                    self.ast.set(select, key, value);
                }
            }
            return self.sql(select);
        }

        enum Step {
            Node(NodeId),
            Sql(String),
            Close(usize),
        }
        let mut sqls: Vec<String> = Vec::new();
        let mut stack = vec![Step::Node(id)];
        let mut depth = 0;
        let mut open_parens = String::new();

        while let Some(step) = stack.pop() {
            match step {
                Step::Close(level) => {
                    depth = level;
                    let indented = self.indent(")", depth, Some(0), false, false);
                    let close = format!("{}{indented}", self.sep(""));
                    if let Some(last) = sqls.last_mut() {
                        last.push_str(&close);
                    }
                }
                Step::Sql(sql) => {
                    let sql = self.indent(&sql, depth, Some(0), false, false);
                    sqls.push(format!("{}{sql}", std::mem::take(&mut open_parens)));
                }
                Step::Node(node) if self.ast.is(node, Kind::SetOperation) => {
                    // a missing operand is an empty string, joined like any other
                    let operand = |child: Option<NodeId>| match child {
                        Some(child) => Step::Node(child),
                        None => Step::Sql(String::new()),
                    };
                    stack.push(operand(self.ast.child(node, "expression")));
                    let op = self.set_operation(node)?;
                    let comments = self.ast[node].comments.clone();
                    stack.push(Step::Sql(self.comment_with(op, None, &comments, true)));
                    let Some(mut left) = self.ast.child(node, "this") else {
                        stack.push(Step::Sql(String::new()));
                        continue;
                    };
                    let parenthesized = self.flags.set_op_parenthesized_operands;
                    if !parenthesized && !self.dialect.intersect_binds_tighter_than_union_and_except
                    {
                        let mut wrappers = Vec::new();
                        let mut inner = left;
                        while self.ast.is(inner, Kind::Subquery) && self.is_wrapper(inner) {
                            wrappers.push(inner);
                            match self.ast.child(inner, "this") {
                                Some(this) => inner = this,
                                None => break,
                            }
                        }
                        if self.is_bare_set_operation(inner) {
                            for wrapper in wrappers {
                                let comments = self.ast.pop_comments(wrapper);
                                self.ast.add_comments(inner, &comments, false);
                            }
                            left = inner;
                        }
                    } else if parenthesized
                        && self.ast.is(left, Kind::Subquery)
                        && self.is_wrapper(left)
                        && self.ast[left].comments.is_empty()
                        && let Some(this) = self.ast.child(left, "this")
                        && self.is_bare_set_operation(this)
                    {
                        open_parens += &self.indent("(", depth, Some(0), false, false);
                        open_parens += &self.sep("");
                        stack.push(Step::Close(depth));
                        depth += 1;
                        left = this;
                    }
                    stack.push(Step::Node(left));
                }
                Step::Node(mut node) => {
                    if !self.flags.set_op_limits
                        && self.ast.is(node, Kind::Select)
                        && self.flag(node, "limit")
                    {
                        node = self.ast.subquery(node, None, false)?;
                    }
                    if !self.flags.set_op_parenthesized_operands
                        && self.ast.is(node, Kind::Subquery)
                    {
                        let star = make!(self.ast, Kind::Star);
                        let from = make!(self.ast, Kind::From, this = node);
                        node = make!(
                            self.ast,
                            Kind::Select,
                            expressions = vec![star],
                            from_ = from
                        );
                    }
                    let sql = self.sql(node)?;
                    let sql = self.indent(&sql, depth, Some(0), false, false);
                    sqls.push(format!("{}{sql}", std::mem::take(&mut open_parens)));
                }
            }
        }

        let sql = sqls.join(&self.sep(" "));
        let sql = self.query_modifiers(id, vec![sql])?;
        self.prepend_ctes(id, sql)
    }

    // py: expressions/query.py::Subquery.is_wrapper
    fn is_wrapper(&self, id: NodeId) -> bool {
        let args = &self.ast[id].args;
        args.iter()
            .all(|(key, value)| key == "this" || value.is_none())
    }

    fn is_bare_set_operation(&self, id: NodeId) -> bool {
        self.ast.is(id, Kind::SetOperation)
            && !self.flag(id, "with_")
            && !QUERY_MODIFIERS.iter().any(|key| self.flag(id, key))
    }

    // py: generator.py::Generator.set_operation
    pub fn set_operation_base(&mut self, id: NodeId) -> Sql {
        self.reach("set_operation");
        let kind = self.ast[id].kind;
        let name = kind.info().key.to_uppercase();
        let distinct = self.ast.get(id, "distinct").clone();
        if distinct == Value::Bool(false)
            && matches!(kind, Kind::Except | Kind::Intersect)
            && !self.flags.except_intersect_support_all_clause
        {
            self.unsupported(&format!("{name} ALL is not supported"))?;
        }
        let default = self
            .dialect
            .set_op_distinct_by_default
            .iter()
            .find(|(op, _)| *op == kind)
            .and_then(|(_, distinct)| *distinct);
        // `distinct == default` holds for the default itself and for a boolean equal to it
        let distinct_or_all = match distinct {
            Value::None => {
                if default.is_none() {
                    self.unsupported(&format!("{name} requires DISTINCT or ALL to be specified"))?;
                }
                ""
            }
            Value::Bool(value) if Some(value) == default => "",
            value if value.truthy() => " DISTINCT",
            _ => " ALL",
        };
        let side_kind = csv(
            &[
                self.ast.text(id, "side").to_uppercase(),
                self.ast.text(id, "kind").to_uppercase(),
            ],
            " ",
        );
        let side_kind = match side_kind.is_empty() {
            true => side_kind,
            false => format!("{side_kind} "),
        };
        let by_name = if self.flag(id, "by_name") {
            " BY NAME"
        } else {
            ""
        };
        let on = self.expressions(id, Expressions::flat("on"))?;
        let on = match on.is_empty() {
            true => on,
            false => format!(" ON ({on})"),
        };
        Ok(format!("{side_kind}{name}{distinct_or_all}{by_name}{on}"))
    }

    // py: generator.py::Generator.unnest_sql
    pub fn unnest_sql(&mut self, id: NodeId) -> Sql {
        self.reach("unnest_sql");
        let args = self.expressions(id, Expressions::flat("expressions"))?;
        let alias = self.ast.child(id, "alias");
        let offset = self.ast.get(id, "offset").clone();
        if self.flags.unnest_with_ordinality
            && let Some(alias) = alias
            && let Value::Node(column) = offset
        {
            self.ast.append(alias, "columns", column);
            self.ast.set(id, "offset", Value::None);
        }
        let alias = match alias {
            Some(alias) if self.dialect.unnest_column_only => {
                match self.nodes(alias, "columns").first() {
                    Some(&column) => self.sql(column)?,
                    None => String::new(),
                }
            }
            Some(alias) => self.sql(alias)?,
            None => String::new(),
        };
        let alias = prefixed(" AS ", alias);
        let suffix = if self.flags.unnest_with_ordinality {
            match offset.truthy() {
                true => format!(" WITH ORDINALITY{alias}"),
                false => alias,
            }
        } else if matches!(offset, Value::Node(_)) {
            let offset = self.sql_value(&offset)?;
            format!("{alias} WITH OFFSET AS {offset}")
        } else if offset.truthy() {
            format!("{alias} WITH OFFSET")
        } else {
            alias
        };
        Ok(format!("UNNEST({args}){suffix}"))
    }

    // py: generator.py::Generator.tuple_sql
    pub fn tuple_sql(&mut self, id: NodeId) -> Sql {
        let expressions = self.expressions(
            id,
            Expressions {
                dynamic: true,
                new_line: true,
                skip_first: true,
                skip_last: true,
                ..Expressions::default()
            },
        )?;
        Ok(format!("({expressions})"))
    }

    // py: generator.py::Generator.values_sql
    pub fn values_sql(&mut self, id: NodeId) -> Sql {
        self.values_sql_as(id, true)
    }

    pub(crate) fn values_sql_as(&mut self, id: NodeId, values_as_table: bool) -> Sql {
        self.reach("values_sql");
        let derived = self
            .ast
            .find_ancestor(id, &[Kind::From, Kind::Join])
            .is_some();
        if !(values_as_table && self.flags.values_as_table) && derived {
            return self.values_as_union(id);
        }
        let args = self.expressions(id, Expressions::default())?;
        let alias = self.sql_key(id, "alias")?;
        let mut values = format!("VALUES{}{args}", self.seg("", " "));
        let in_table = self.ast[id].parent.is_some_and(|parent| {
            self.ast
                .is_any(parent, &[Kind::From, Kind::Table, Kind::MatchRecognize])
        });
        if self.flags.wrap_derived_values && (!alias.is_empty() || in_table) {
            values = format!("({values})");
        }
        let values = self.query_modifiers(id, vec![values])?;
        let pivots = self.expressions(
            id,
            Expressions {
                sep: "",
                ..Expressions::flat("pivots")
            },
        )?;
        Ok(match alias.is_empty() {
            true => format!("{values}{pivots}"),
            false => format!("{values} AS {alias}{pivots}"),
        })
    }
}

impl Generator {
    // py: generator.py::Generator.values_sql
    fn values_as_union(&mut self, id: NodeId) -> Sql {
        let alias = self.ast.child(id, "alias");
        let columns = alias.map_or_else(Vec::new, |alias| self.nodes(alias, "columns"));
        let mut selects = Vec::new();
        for (i, tuple) in self.nodes(id, "expressions").into_iter().enumerate() {
            let mut row = self.nodes(tuple, "expressions");
            if i == 0 && !columns.is_empty() {
                let mut aliased = Vec::new();
                for (&value, &column) in row.iter().zip(&columns) {
                    let name = Some(Name::Node(column));
                    aliased.push(self.ast.alias_(value, name, None, None, true)?);
                }
                row = aliased;
            }
            selects.push(make!(self.ast, Kind::Select, expressions = row));
        }
        let pivots = Expressions {
            sep: "",
            ..Expressions::flat("pivots")
        };

        if self.options.pretty {
            let mut selects = selects.into_iter();
            let Some(mut query) = selects.next() else {
                return Err(SqlglotError::Value(
                    "reduce() of empty iterable with no initial value".to_owned(),
                ));
            };
            for select in selects {
                query = make!(
                    self.ast,
                    Kind::Union,
                    this = query,
                    expression = select,
                    distinct = false
                );
            }
            for key in ["order", "limit", "offset"] {
                if let Some(value) = self.ast.child(id, key) {
                    self.ast.pop(value);
                    self.ast.set(query, key, value);
                }
            }
            let name = alias.and_then(|alias| self.ast.child(alias, "this"));
            let table_alias = name.map(|name| make!(self.ast, Kind::TableAlias, this = name));
            let subquery = make!(self.ast, Kind::Subquery, this = query, alias = table_alias);
            let taken = self.ast.get(id, "pivots").clone();
            self.ast.set(id, "pivots", Value::None);
            self.ast.set(subquery, "pivots", taken);
            return self.subquery_sql(subquery);
        }

        let alias = match alias {
            Some(alias) => format!(" AS {}", self.sql_key(alias, "this")?),
            None => String::new(),
        };
        let mut unions = Vec::with_capacity(selects.len());
        for select in selects {
            unions.push(self.sql(select)?);
        }
        let pivots = self.expressions(id, pivots)?;
        let unions = self.query_modifiers(id, vec![unions.join(" UNION ALL ")])?;
        Ok(format!("({unions}){alias}{pivots}"))
    }

    // py: generator.py::Generator.hint_sql
    pub fn hint_sql(&mut self, id: NodeId) -> Sql {
        if !self.flags.query_hints {
            self.unsupported("Hints are not supported")?;
            return Ok(String::new());
        }
        let args = Expressions {
            sep: self.flags.query_hint_sep,
            ..Default::default()
        };
        let hints = self.expressions(id, args)?;
        Ok(format!(" /*+ {} */", hints.trim_matches(is_space)))
    }

    // py: generator.py::Generator.historicaldata_sql
    pub fn historicaldata_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let kind = self.sql_key(id, "kind")?;
        let expression = self.sql_key(id, "expression")?;
        Ok(format!("{this} ({kind} => {expression})"))
    }

    // py: generator.py::Generator.tableargument_sql
    pub fn tableargument_sql(&mut self, id: NodeId) -> Sql {
        let Some(table) = self.ast.child(id, "this") else {
            return Ok("TABLE ".to_owned());
        };
        let parts = self.table_parts(table)?;
        Ok(format!("TABLE {}", self.maybe_comment(parts, table)))
    }

    // py: generator.py::Generator.tablefromrows_sql
    pub fn tablefromrows_sql(&mut self, id: NodeId) -> Sql {
        let this = self.ast.get(id, "this").clone();
        let table = self.func("TABLE", &[this])?;
        let alias = self.prefixed_key(id, " AS ", "alias")?;
        let sample = self.sql_key(id, "sample")?;
        let pivots = self.expressions(
            id,
            Expressions {
                sep: "",
                ..Expressions::flat("pivots")
            },
        )?;
        let joins = self.expressions(
            id,
            Expressions {
                sep: "",
                ..Expressions::flat("joins")
            },
        )?;
        let joins = self.indent(&joins, 0, None, true, false);
        Ok(format!("{table}{alias}{pivots}{sample}{joins}"))
    }

    // py: generator.py::Generator.tablesample_sql
    pub fn tablesample_sql(&mut self, id: NodeId) -> Sql {
        self.reach("tablesample_sql");
        if !self.ast.expressions(id).is_empty() {
            self.unsupported("Multiple sample sets are not supported")?;
            return Ok(String::new());
        }
        let mut method = self.sql_key(id, "method")?;
        method = match !method.is_empty() && self.flags.tablesample_with_method {
            true => format!("{method} "),
            false => String::new(),
        };
        let numerator = self.sql_key(id, "bucket_numerator")?;
        let denominator = self.sql_key(id, "bucket_denominator")?;
        let field = self.prefixed_key(id, " ON ", "bucket_field")?;
        let bucket = match numerator.is_empty() {
            true => numerator,
            false => format!("BUCKET {numerator} OUT OF {denominator}{field}"),
        };
        let mut seed = self.sql_key(id, "seed")?;
        if !seed.is_empty() {
            seed = format!(" {} ({seed})", self.flags.tablesample_seed_keyword);
        }
        let mut size = self.sql_key(id, "size")?;
        if !size.is_empty() && self.flags.tablesample_size_is_rows {
            size = format!("{size} ROWS");
        }
        let mut percent = self.sql_key(id, "percent")?;
        if !percent.is_empty() && !self.dialect.tablesample_size_is_percent {
            percent = format!("{percent} PERCENT");
        }
        let mut expression = format!("{bucket}{percent}{size}");
        if self.flags.tablesample_requires_parens {
            expression = format!("({expression})");
        }
        let keywords = self.flags.tablesample_keywords;
        Ok(format!(" {keywords} {method}{expression}{seed}"))
    }

    // py: generator.py::Generator._pivot_in_value_aliases
    fn pivot_in_value_aliases(&mut self, id: NodeId) -> Result<Option<Vec<NodeId>>, SqlglotError> {
        let columns = self.nodes(id, "columns");
        let fields = self.nodes(id, "fields");
        let (false, &[field]) = (columns.is_empty(), fields.as_slice()) else {
            return Ok(None);
        };
        let target = self.dialect.data.parser.flags();
        let flag = |key: &str, default: bool| match self.ast.get(id, key) {
            Value::None => default,
            value => value.truthy(),
        };
        let source_identify = flag("identify_pivot_strings", target.identify_pivot_strings);
        let source_prefixed = flag("prefixed_pivot_columns", target.prefixed_pivot_columns);
        let naming = self.ast.get(id, "pivot_column_naming");
        if source_identify == target.identify_pivot_strings
            && source_prefixed == target.prefixed_pivot_columns
            && naming
                .as_str()
                .is_none_or(|naming| naming == target.pivot_column_naming)
        {
            return Ok(None);
        }

        let values = self.nodes(field, "expressions");
        if values.is_empty() {
            return Ok(None);
        }
        let step = columns.len() / values.len();
        let aggregations = self.nodes(id, "expressions");

        let mut suffix = String::new();
        if aggregations.len() != 1 || !self.ast.alias(aggregations[0]).is_empty() {
            let first_base = match source_identify {
                true => self.default_sql(values[0])?,
                false => self.ast.alias_or_name(values[0]).to_owned(),
            };
            let Some(rest) = self.ast.name(columns[0]).strip_prefix(&first_base) else {
                return Ok(None);
            };
            suffix = rest.to_owned();
        }

        let target_has_suffix = (aggregations.len() > 1
            || target.pivot_column_naming != "agg_name_if_multiple")
            && aggregations.iter().any(|&a| !self.ast.alias(a).is_empty());
        let source_has_suffix = !suffix.is_empty();

        let mut rewritten = Vec::with_capacity(values.len());
        let mut modified = false;
        for (index, &value) in values.iter().enumerate() {
            if self.ast.is(value, Kind::PivotAlias) {
                rewritten.push(value);
                continue;
            }
            let Some(&column) = columns.get(index * step) else {
                return Err(SqlglotError::Value("list index out of range".to_owned()));
            };
            let stored_full = self.ast.name(column).to_owned();
            let keep = stored_full
                .chars()
                .count()
                .saturating_sub(suffix.chars().count());
            let stored: String = stored_full.chars().take(keep).collect();
            let target_value = match target.identify_pivot_strings {
                true => self.default_sql(value)?,
                false => self.ast.alias_or_name(value).to_owned(),
            };
            let alias = if source_has_suffix && !target_has_suffix {
                Some(stored_full)
            } else if stored != target_value {
                Some(stored)
            } else {
                None
            };
            match alias {
                Some(alias) => {
                    let alias = self.ast.identifier(&alias, Some(true));
                    rewritten.push(make!(self.ast, Kind::PivotAlias, this = value, alias));
                    modified = true;
                }
                None => rewritten.push(value),
            }
        }
        Ok(modified.then_some(rewritten))
    }

    pub(super) fn default_sql(&self, node: NodeId) -> Sql {
        let mut ast = Ast::new();
        let root = ast.copy_from(&self.ast, node);
        let dialect = Dialect::get_or_raise("")?;
        Generator::new(dialect, GeneratorOptions::default(), ast)?.generate(root)
    }

    // py: generator.py::Generator.pivot_sql
    pub fn pivot_sql(&mut self, id: NodeId) -> Sql {
        self.reach("pivot_sql");
        let expressions = self.expressions(id, Expressions::flat("expressions"))?;
        let unpivot = self.ast.unpivot(id);
        let direction = if unpivot { "UNPIVOT" } else { "PIVOT" };
        let group = self.sql_key(id, "group")?;

        if self.flag(id, "this") {
            let this = self.sql_key(id, "this")?;
            let sql = if expressions.is_empty() {
                format!("UNPIVOT {this}")
            } else {
                let on = format!("{} {expressions}", self.seg("ON", " "));
                let into = self.seg_clause(id, "INTO", "into")?;
                let mut using = self.expressions(id, Expressions::flat("using"))?;
                if !using.is_empty() {
                    using = format!("{} {using}", self.seg("USING", " "));
                }
                format!("{direction} {this}{on}{into}{using}{group}")
            };
            return self.prepend_ctes(id, sql);
        }

        if !unpivot
            && let Some(values) = self.pivot_in_value_aliases(id)?
            && let Some(&field) = self.nodes(id, "fields").first()
        {
            self.ast.set(field, "expressions", values);
        }

        let mut alias = self.sql_key(id, "alias")?;
        if !alias.is_empty() {
            alias = match self.flags.pivot_alias_with_as {
                true => format!(" AS {alias}"),
                false => format!(" {alias}"),
            };
        }
        let fields = self.expressions(
            id,
            Expressions {
                sep: " ",
                dynamic: true,
                new_line: true,
                skip_first: true,
                skip_last: true,
                ..Expressions::key("fields")
            },
        )?;
        let nulls = match self.ast.get(id, "include_nulls") {
            Value::None => "",
            value if value.truthy() => " INCLUDE NULLS ",
            _ => " EXCLUDE NULLS ",
        };
        let mut default_on_null = self.sql_key(id, "default_on_null")?;
        if !default_on_null.is_empty() {
            default_on_null = format!(" DEFAULT ON NULL ({default_on_null})");
        }
        let start = self.seg(direction, " ");
        let sql =
            format!("{start}{nulls}({expressions} FOR {fields}{default_on_null}{group}){alias}");
        self.prepend_ctes(id, sql)
    }

    fn seg_clause(&mut self, id: NodeId, word: &str, key: &str) -> Sql {
        let sql = self.sql_key(id, key)?;
        Ok(match sql.is_empty() {
            true => sql,
            false => format!("{} {sql}", self.seg(word, " ")),
        })
    }

    // py: generator.py::Generator.version_sql
    pub fn version_sql(&mut self, id: NodeId) -> Sql {
        self.reach("version_sql");
        let this = format!("FOR {}", self.ast.name(id));
        let kind = self.ast.text(id, "kind").to_owned();
        let expression = self.sql_key(id, "expression")?;
        Ok(format!("{this} {kind} {expression}"))
    }

    // py: generator.py::Generator.connectto_sql
    pub fn connectto_sql(&mut self, id: NodeId) -> Sql {
        Ok(format!("CONNECT {}", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.connect_sql
    pub fn connect_sql(&mut self, id: NodeId) -> Sql {
        let mut start = self.sql_key(id, "start")?;
        if !start.is_empty() {
            start = self.seg(&format!("START WITH {start}"), " ");
        }
        let nocycle = if self.flag(id, "nocycle") {
            " NOCYCLE"
        } else {
            ""
        };
        let connect = self.sql_key(id, "connect")?;
        let connect = self.seg(&format!("CONNECT BY{nocycle} {connect}"), " ");
        Ok(start + &connect)
    }

    // py: generator.py::Generator.nearest_sql
    pub fn nearest_sql(&mut self, id: NodeId) -> Sql {
        if !self.flags.supports_nearest_join {
            self.unsupported("NEAREST joins are not supported")?;
        }
        let approximate = if self.flag(id, "approximate") {
            "APPROX "
        } else {
            ""
        };
        let metric = match self.flag(id, "similarity") {
            true => "SIMILARITY",
            false => "DISTANCE",
        };
        let count = self.sql_key(id, "count")?;
        let this = self.sql_key(id, "this")?;
        Ok(format!("{approximate}NEAREST {count} BY {metric} {this}"))
    }

    // py: generator.py::Generator.withfill_sql
    pub fn withfill_sql(&mut self, id: NodeId) -> Sql {
        self.reach("withfill_sql");
        let from = self.prefixed_key(id, " FROM ", "from_")?;
        let to = self.prefixed_key(id, " TO ", "to")?;
        let step = self.prefixed_key(id, " STEP ", "step")?;
        let mut values = Vec::new();
        for node in self.nodes(id, "interpolate") {
            values.push(match self.ast.is(node, Kind::Alias) {
                true => {
                    let alias = self.sql_key(node, "alias")?;
                    format!("{alias} AS {}", self.sql_key(node, "this")?)
                }
                false => self.sql_key(node, "this")?,
            });
        }
        let interpolate = match values.is_empty() {
            true => String::new(),
            false => format!(" INTERPOLATE ({})", values.join(", ")),
        };
        Ok(format!("WITH FILL{from}{to}{step}{interpolate}"))
    }

    // py: generator.py::Generator.matchrecognizemeasure_sql
    pub fn matchrecognizemeasure_sql(&mut self, id: NodeId) -> Sql {
        let mut frame = self.sql_key(id, "window_frame")?;
        if !frame.is_empty() {
            frame.push(' ');
        }
        Ok(format!("{frame}{}", self.sql_key(id, "this")?))
    }

    fn block_clause(&self, word: &str, body: &str) -> String {
        match body.is_empty() {
            true => String::new(),
            false => self.seg(&format!("{word}{}", self.seg(body, " ")), " "),
        }
    }

    // py: generator.py::Generator.matchrecognize_sql
    pub fn matchrecognize_sql(&mut self, id: NodeId) -> Sql {
        let partition = self.partition_by_sql(id)?;
        let order = self.sql_key(id, "order")?;
        let measures = self.expressions(id, Expressions::key("measures"))?;
        let measures = self.block_clause("MEASURES", &measures);
        let mut rows = self.sql_key(id, "rows")?;
        if !rows.is_empty() {
            rows = self.seg(&rows, " ");
        }
        let mut after = self.sql_key(id, "after")?;
        if !after.is_empty() {
            after = self.seg(&after, " ");
        }
        let mut pattern = self.sql_key(id, "pattern")?;
        if !pattern.is_empty() {
            pattern = self.seg(&format!("PATTERN ({pattern})"), " ");
        }
        let subset = self.expressions(id, Expressions::key("subset"))?;
        let subset = self.block_clause("SUBSET", &subset);
        let mut definitions = Vec::new();
        for node in self.nodes(id, "define") {
            let alias = self.sql_key(node, "alias")?;
            let this = self.sql_key(node, "this")?;
            definitions.push(Value::from(format!("{alias} AS {this}")));
        }
        let definitions = self.join_expressions(&definitions, Expressions::default())?;
        let define = self.block_clause("DEFINE", &definitions);
        let body = format!("{partition}{order}{measures}{rows}{after}{pattern}{subset}{define}");
        let body = body.trim_start_matches(is_space);
        let alias = self.prefixed_key(id, " ", "alias")?;
        let sample = self.sql_key(id, "sample")?;
        let joins = self.expressions(
            id,
            Expressions {
                sep: "",
                ..Expressions::flat("joins")
            },
        )?;
        let joins = self.indent(&joins, 0, None, true, false);
        let source = self.sql_key(id, "this")?;
        let keyword = self.seg("MATCH_RECOGNIZE", " ");
        Ok(format!(
            "{source}{keyword} {}{alias}{sample}{joins}",
            self.wrap_sql(body)
        ))
    }

    // py: generator.py::Generator.forclause_sql
    pub fn forclause_sql(&mut self, id: NodeId) -> Sql {
        let kind = self.str_of(id, "kind")?;
        if kind == "BROWSE" {
            return Ok(format!("{}FOR BROWSE", self.sep(" ")));
        }
        let options = self.expressions(id, Expressions::default())?;
        if options.is_empty() {
            return Ok(options);
        }
        Ok(format!(
            "{}FOR {kind}{}",
            self.sep(" "),
            self.seg(&options, " ")
        ))
    }

    // py: generator.py::Generator.queryoption_sql
    pub fn queryoption_sql(&mut self, _: NodeId) -> Sql {
        self.unsupported("Unsupported query option.")?;
        Ok(String::new())
    }

    // py: generator.py::Generator.partitionbyexcluding_sql
    pub fn partitionbyexcluding_sql(&mut self, id: NodeId) -> Sql {
        let list = self.expressions(id, Expressions::flat("expressions"))?;
        Ok(format!("EXCLUDING {list}"))
    }
}
