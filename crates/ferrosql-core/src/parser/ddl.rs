//! `CREATE`, `DROP`, `ALTER`, properties and column or schema constraints.

use super::query::TableArgs;
use super::statement::SelectArgs;
use super::{Parser, Res};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::{Entry, ParserClass};
use crate::expressions::Name;
use crate::parsers::bigquery::base_sql;
use crate::parsers::{Key, Table, listed};
use crate::tokens::{Token, TokenType};

hooks! { ddl;
    parse_index_params => parse_index_params_base() -> Res<NodeId>;
    parse_ddl_on_conflict => parse_ddl_on_conflict_base() -> Res;
    parse_on_property => parse_on_property_base() -> Res;
    parse_definer => parse_definer_base() -> Res;
    parse_partitioned_by => parse_partitioned_by_base() -> Res<NodeId>;
    parse_check_constraint => parse_check_constraint_base() -> Res;
    parse_create => parse_create_base() -> Res;
    parse_describe => parse_describe_base() -> Res<NodeId>;
    parse_use => parse_use_base() -> Res<NodeId>;
    parse_set => parse_set_base(unset: bool, tag: bool) -> Res;
    parse_file_location => parse_file_location_base() -> Res;
    parse_copy_property => parse_copy_property_base() -> Res;
    parse_with_property => parse_with_property_base() -> Res<Vec<NodeId>>;
    parse_property_before => parse_property_before_base() -> Res<Vec<NodeId>>;
    parse_ddl_select => parse_ddl_select_base() -> Res;
    parse_alter_table_alter => parse_alter_table_alter_base() -> Res;
    parse_alter_table_set => parse_alter_table_set_base() -> Res<NodeId>;
    parse_unique => parse_unique_base() -> Res<NodeId>;
    parse_returns => parse_returns_base() -> Res<NodeId>;
    parse_transaction => parse_transaction_base() -> Res;
    parse_commit_or_rollback => parse_commit_or_rollback_base() -> Res;
    parse_function_properties => parse_function_properties_base() -> Res;
    parse_trigger_execute => parse_trigger_execute_base() -> Res;
    parse_drop => parse_drop_base(exists: bool, kind: Option<String>) -> Res;
    parse_alter => parse_alter_base() -> Res;
    parse_property => parse_property_base() -> Res<Vec<NodeId>>;
    parse_constraint => parse_constraint_base() -> Res;
    parse_drop_column => parse_drop_column_base() -> Res;
    parse_generated_as_identity => parse_generated_as_identity_base() -> Res<NodeId>;
    parse_primary_key_part => parse_primary_key_part_base() -> Res;
    parse_primary_key => parse_primary_key_base(wrapped_optional: bool, in_props: bool, named_primary_key: bool) -> Res<NodeId>;
    parse_foreign_key => parse_foreign_key_base() -> Res<NodeId>;
    parse_alter_table_rename => parse_alter_table_rename_base() -> Res;
    parse_alter_drop_action => parse_alter_drop_action_base() -> Res;
    parse_refresh => parse_refresh_base() -> Res;
    parse_cluster_property => parse_cluster_property_base() -> Res<NodeId>;
    parse_user_defined_function => parse_user_defined_function_base(kind: Option<TokenType>) -> Res;
    parse_user_defined_function_expression => parse_user_defined_function_expression_base() -> Res;
}

/// The keyword arguments which Teradata writes before a property name.
#[derive(Default)]
pub(crate) struct PropertyArgs {
    args: Vec<(&'static str, Value)>,
}

impl PropertyArgs {
    fn get(&self, name: &str) -> Value {
        let found = self.args.iter().find(|(key, _)| *key == name);
        found.map_or(Value::None, |(_, value)| value.clone())
    }
}

/// `self._match(..) and value`: `False` without the keyword.
pub(super) fn after(matched: bool, value: impl Into<Value>) -> Value {
    match matched {
        true => value.into(),
        false => Value::Bool(false),
    }
}

impl Parser {
    /// `self.expression(kind(**args))` with a list of arguments made at run time.
    fn expression_from(&mut self, kind: Kind, args: Vec<(&'static str, Value)>) -> Res<NodeId> {
        let id = self.ast.create(kind, args);
        self.finish(id, Vec::new())
    }

    /// `self.expression(kind(this=value))`.
    fn node_of(&mut self, kind: Kind, this: impl Into<Value>) -> Res<NodeId> {
        self.expression(kind, [("this", this.into())])
    }

    fn list_of(&mut self, kind: Kind, expressions: Vec<NodeId>) -> Res<NodeId> {
        self.expression(kind, [("expressions", expressions.into())])
    }

    fn node_list(&self, id: NodeId, key: &str) -> Vec<NodeId> {
        let items = self.ast.get(id, key).items().iter();
        items.filter_map(Value::as_node).collect()
    }

    fn var_of(&mut self, name: &str) -> Res<NodeId> {
        Ok(self.ast.var(Name::Str(name))?)
    }

    fn peek_set(&self, types: &crate::dialects::TokenSet) -> bool {
        self.has_curr() && types.contains(self.curr_type())
    }

    fn parse_wrapped_disjunction(&mut self, optional: bool) -> Res {
        self.parse_wrapped(optional, |p| p.parse_disjunction())
    }

    fn parse_table_schema(&mut self) -> Res {
        self.parse_table(TableArgs {
            schema: true,
            consume_pipe: false,
            ..Default::default()
        })
    }

    // py: parser.py::Parser._parse_exists
    pub fn parse_exists(&mut self, not_: bool) -> bool {
        match not_ {
            true => self.match_text_seq(&["IF", "NOT", "EXISTS"]),
            false => self.match_text_seq(&["IF", "EXISTS"]),
        }
    }

    // py: parser.py::Parser._parse_as_command
    pub fn parse_as_command(&mut self, start: &Token) -> Res<NodeId> {
        self.reach("_parse_as_command");
        while self.has_curr() {
            self.advance();
        }
        let text = self.find_sql(start, self.prev());
        let size = start.text.chars().count();
        let split = text
            .char_indices()
            .nth(size)
            .map_or(text.len(), |(at, _)| at);
        let (this, expression) = text.split_at(split);
        self.warn_unsupported();
        // `exp.Command` is built without `self.expression`: the last token's comments are in `text`
        let args = [("this", this.into()), ("expression", expression.into())];
        Ok(self.ast.create(Kind::Command, args))
    }

    // py: parser.py::Parser._warn_unsupported
    pub(crate) fn warn_unsupported(&self) {
        let [first, .., last] = &self.tokens[..] else {
            return;
        };
        let context = usize::try_from(self.options.error_message_context).unwrap_or(0);
        let sql: String = self.find_sql(first, last).chars().take(context).collect();
        let message =
            format!("'{sql}' contains unsupported syntax. Falling back to parsing as a 'Command'.");
        crate::log::log(crate::log::Source::ParserWarning, message);
    }

    // py: parser.py::Parser._parse_drop
    pub fn parse_drop_base(&mut self, exists: bool, kind: Option<String>) -> Res {
        self.reach("_parse_drop");
        let start = self.prev().clone();
        let flags = self.flags;
        let (temporary, materialized, iceberg, kind) = match kind {
            Some(kind) => (false, false, false, Some(kind)),
            None => {
                let temporary = self.match_(TokenType::TEMPORARY);
                let materialized = self.match_text_seq(&["MATERIALIZED"]);
                let iceberg = self.match_text_seq(&["ICEBERG"]);
                let kind = self.match_set(&flags.creatables).then(|| self.prev_upper());
                (temporary, materialized, iceberg, kind)
            }
        };
        let Some(kind) = kind.filter(|kind| !iceberg || kind == "TABLE") else {
            return self.parse_as_command(&start).map(Some);
        };

        let concurrently: Value = if kind != "INDEX" {
            false.into()
        } else {
            Value::Bool(
                flags.id_var_tokens.contains(self.next_type())
                    && self.match_text_seq(&["CONCURRENTLY"]),
            )
        };
        let if_exists = match exists {
            true => Value::Bool(true),
            false => Value::Bool(self.parse_exists(false)),
        };

        let tables = if kind == "COLUMN" {
            // A dropped column named after a keyword, like `any` or `charset`, is only a name
            let upper = self.curr_upper();
            let is_function = self
                .class
                .entry(|flags| flags.no_paren_function_parsers, upper.as_str())
                .is_some();
            let column = match is_function {
                true => None,
                false => self.parse_column()?,
            };
            let name = match column {
                Some(column) => Some(column),
                None => self.parse_id_var_default()?,
            };
            match name {
                Some(name) if self.ast.is(name, Kind::Identifier) => {
                    Some(self.node_of(Kind::Column, name)?)
                }
                name => name,
            }
            .into_iter()
            .collect()
        } else if kind == "TABLE" || kind == "VIEW" {
            self.parse_csv(|p| p.parse_table_parts(true, false, false))?
        } else {
            self.parse_table_parts(true, kind == "SCHEMA", false)?
                .into_iter()
                .collect()
        };

        let mut cluster = None;
        if self.match_(TokenType::ON) {
            cluster = if kind == "INDEX" || kind == "TRIGGER" {
                let this = self.parse_table_parts(false, false, false)?;
                Some(self.node_of(Kind::OnProperty, this)?)
            } else {
                self.parse_on_property()?
            };
        }

        let expressions = match self.peek(TokenType::L_PAREN) {
            true => Value::from(
                self.parse_wrapped_csv(false, |p| p.parse_types(false, false, true, false))?,
            ),
            false => Value::None,
        };
        let cascade = self
            .match_texts(&["CASCADE", "RESTRICT"])
            .then(|| self.prev_upper());
        let kind = self
            .dialect
            .creatable_kind_mapping
            .iter()
            .find(|(key, _)| *key == kind)
            .map_or(kind.clone(), |(_, value)| (*value).to_owned());
        let constraints = Value::Bool(self.match_text_seq(&["CONSTRAINTS"]));
        let purge = Value::Bool(self.match_text_seq(&["PURGE"]));
        let sync = Value::Bool(self.match_text_seq(&["SYNC"]));
        let force = Value::Bool(self.match_text_seq(&["FORCE"]));
        let drop = self.expression(
            Kind::Drop,
            [
                ("exists", if_exists),
                ("tables", tables.into()),
                ("expressions", expressions),
                ("kind", kind.into()),
                ("temporary", temporary.into()),
                ("materialized", materialized.into()),
                ("cascade", (cascade.as_deref() == Some("CASCADE")).into()),
                ("restrict", (cascade.as_deref() == Some("RESTRICT")).into()),
                ("constraints", constraints),
                ("purge", purge),
                ("cluster", cluster.into()),
                ("concurrently", concurrently),
                ("sync", sync),
                ("iceberg", iceberg.into()),
                ("force", force),
            ],
        )?;
        Ok(Some(drop))
    }

    // py: parser.py::Parser._parse_create
    pub fn parse_create_base(&mut self) -> Res {
        self.reach("_parse_create");
        let start = self.prev().clone();
        let flags = self.flags;

        let replace = Value::Bool(
            start.token_type == TokenType::REPLACE
                || self.match_pair(TokenType::OR, TokenType::REPLACE)
                || self.match_pair(TokenType::OR, TokenType::ALTER),
        );
        let refresh = Value::Bool(self.match_pair(TokenType::OR, TokenType::REFRESH));
        let unique = Value::Bool(self.match_(TokenType::UNIQUE));

        let clustered: Value = if self.match_text_seq(&["CLUSTERED", "COLUMNSTORE"]) {
            true.into()
        } else if self.match_text_seq(&["NONCLUSTERED", "COLUMNSTORE"])
            || self.match_text_seq(&["COLUMNSTORE"])
        {
            false.into()
        } else {
            Value::None
        };

        if self.peek_pair(TokenType::TABLE, TokenType::FUNCTION) {
            self.advance();
        }

        let mut properties = None;
        let mut create_token = self
            .match_set(&flags.creatables)
            .then(|| self.prev().clone());
        if create_token.is_none() {
            // exp.Properties.Location.POST_CREATE
            properties = self.parse_properties(false)?;
            create_token = self
                .match_set(&flags.creatables)
                .then(|| self.prev().clone());
            if properties.is_none() {
                create_token = None;
            }
        }
        let Some(mut create_token) = create_token else {
            return self.parse_as_command(&start).map(Some);
        };
        let create_type = create_token.token_type;

        let concurrently: Value = if create_type != TokenType::INDEX {
            false.into()
        } else {
            Value::Bool(self.match_text_seq(&["CONCURRENTLY"]))
        };
        let exists = Value::Bool(self.parse_exists(true));
        let mut this = None;
        let mut expression = None;
        let mut indexes = Value::None;
        let mut no_schema_binding = Value::None;
        let mut begin = Value::None;
        let mut clone = None;

        if create_type == TokenType::FUNCTION || create_type == TokenType::PROCEDURE {
            this = self.parse_user_defined_function(Some(create_type))?;

            // exp.Properties.Location.POST_SCHEMA ("schema" here is the UDF's type signature)
            let extra = self.parse_properties(false)?;
            self.extend_properties(&mut properties, extra);

            if self.match_(TokenType::ALIAS) {
                expression = self.parse_heredoc()?;
            }

            let mut is_table = false;
            let mut overload_mode = false;
            if expression.is_none()
                && create_type == TokenType::FUNCTION
                && let Some(udf) = this
                && self.ast.is(udf, Kind::UserDefinedFunction)
                && self.ast.get(udf, "wrapped").truthy()
            {
                let pre_table_index = self.index;
                is_table = self.match_(TokenType::TABLE);
                expression = self.parse_expression()?;
                overload_mode = expression.is_some()
                    && self.curr_type() == TokenType::COMMA
                    && self.next_type() == TokenType::L_PAREN;
                if !overload_mode {
                    self.retreat(pre_table_index);
                    is_table = false;
                    expression = None;
                }
            }

            let extra = self.parse_function_properties()?;
            self.extend_properties(&mut properties, extra);

            if expression.is_none() {
                if self.match_(TokenType::COMMAND) {
                    let command = self.prev().clone();
                    expression = Some(self.parse_as_command(&command)?);
                } else {
                    begin = Value::Bool(self.match_(TokenType::BEGIN));
                    let return_ = self.match_text_seq(&["RETURN"]);

                    if self.peek(TokenType::STRING) {
                        // BigQuery's JavaScript UDF definitions end in an OPTIONS property
                        expression = self.parse_string()?;
                        let extra = self.parse_properties(false)?;
                        self.extend_properties(&mut properties, extra);
                    } else if create_type == TokenType::FUNCTION {
                        expression = self.parse_user_defined_function_expression()?;
                    } else {
                        expression = Some(self.parse_block()?);
                    }

                    if return_ {
                        expression = Some(self.node_of(Kind::Return, expression)?);
                    }
                }
            }

            if overload_mode && let (Some(udf), Some(body)) = (this, expression) {
                expression = Some(self.parse_macro_overloads(udf, body, is_table)?);
            }
        } else if create_type == TokenType::INDEX {
            // Postgres allows anonymous indexes, eg. CREATE INDEX IF NOT EXISTS ON t(c)
            let (index, anonymous) = match self.match_(TokenType::ON) {
                false => (self.parse_id_var_default()?, false),
                true => (None, true),
            };
            this = self.parse_index(index, anonymous)?;
        } else if (create_type == TokenType::CONSTRAINT && self.match_(TokenType::TRIGGER))
            || create_type == TokenType::TRIGGER
        {
            let is_constraint = create_type == TokenType::CONSTRAINT;
            if is_constraint {
                create_token = self.prev().clone();
            }
            let Some((name, trigger)) = self.parse_trigger(is_constraint)? else {
                return self.parse_as_command(&start).map(Some);
            };
            this = Some(name);
            let extra = self.list_of(Kind::Properties, vec![trigger])?;
            self.extend_properties(&mut properties, Some(extra));
        } else if create_type == TokenType::TYPE {
            this = self.parse_table_parts(true, false, false)?;
            if this.is_none() || !self.match_(TokenType::ALIAS) {
                return self.parse_as_command(&start).map(Some);
            }
            if self.match_(TokenType::ENUM) {
                let values = self.parse_wrapped_csv(false, |p| p.parse_string())?;
                expression = Some(self.ast.create(
                    Kind::DataType,
                    [
                        ("this", crate::ast::DType::ENUM.into()),
                        ("expressions", values.into()),
                    ],
                ));
            } else if self.peek(TokenType::L_PAREN) {
                expression = self.parse_schema(None)?;
            } else {
                return self.parse_as_command(&start).map(Some);
            }
        } else if flags.db_creatables.contains(create_type) {
            let table_parts =
                self.parse_table_parts(true, create_type == TokenType::SCHEMA, false)?;

            // exp.Properties.Location.POST_NAME
            self.match_(TokenType::COMMA);
            let extra = self.parse_properties(true)?;
            self.extend_properties(&mut properties, extra);

            this = self.parse_schema(table_parts)?;

            // exp.Properties.Location.POST_SCHEMA and POST_WITH
            let extra = self.parse_properties(false)?;
            self.extend_properties(&mut properties, extra);

            let has_alias = self.match_(TokenType::ALIAS);
            if !self.peek_set(&flags.ddl_select_tokens) {
                // exp.Properties.Location.POST_ALIAS
                let extra = self.parse_properties(false)?;
                self.extend_properties(&mut properties, extra);
            }

            if create_type == TokenType::SEQUENCE {
                expression = self.parse_types(false, false, true, false)?;
                if let Some(props) = self.parse_properties(false)? {
                    self.merge_sequence_properties(props);
                    self.extend_properties(&mut properties, Some(props));
                }
            } else {
                expression = self.parse_ddl_select()?;

                // Some dialects also support using a table as an alias instead of a SELECT
                if expression.is_none() && has_alias {
                    expression = self.try_parse(false, Option::is_some, |p| {
                        p.parse_table_parts(false, false, false)
                    })?;
                }
            }

            if create_type == TokenType::TABLE {
                // exp.Properties.Location.POST_EXPRESSION
                let extra = self.parse_properties(false)?;
                self.extend_properties(&mut properties, extra);

                let mut found = Vec::new();
                loop {
                    let index = self.parse_index(None, false)?;

                    // exp.Properties.Location.POST_INDEX
                    let extra = self.parse_properties(false)?;
                    self.extend_properties(&mut properties, extra);
                    let Some(index) = index else { break };
                    self.match_(TokenType::COMMA);
                    found.push(index);
                }
                indexes = found.into();
            } else if create_type == TokenType::VIEW {
                if self.match_text_seq(&["WITH", "NO", "SCHEMA", "BINDING"]) {
                    no_schema_binding = true.into();
                }
            } else if create_type == TokenType::SINK || create_type == TokenType::SOURCE {
                let extra = self.parse_properties(false)?;
                self.extend_properties(&mut properties, extra);
            }

            let shallow = Value::Bool(self.match_text_seq(&["SHALLOW"]));

            if self.match_texts(flags.clone_keywords) {
                let copy = self.prev_upper() == "COPY";
                let table = self.parse_table_schema()?;
                clone = Some(self.expression(
                    Kind::Clone,
                    [
                        ("this", table.into()),
                        ("shallow", shallow),
                        ("copy", copy.into()),
                    ],
                )?);
            }
        }

        if self.has_curr() && !self.peek(TokenType::R_PAREN) && !self.peek(TokenType::COMMA) {
            return self.parse_as_command(&start).map(Some);
        }

        let text = create_token.text.to_uppercase();
        let kind = self
            .dialect
            .creatable_kind_mapping
            .iter()
            .find(|(key, _)| *key == text)
            .map_or(text.clone(), |(_, value)| (*value).to_owned());
        let create = self.expression(
            Kind::Create,
            [
                ("this", this.into()),
                ("kind", kind.into()),
                ("replace", replace),
                ("refresh", refresh),
                ("unique", unique),
                ("expression", expression.into()),
                ("exists", exists),
                ("properties", properties.into()),
                ("indexes", indexes),
                ("no_schema_binding", no_schema_binding),
                ("begin", begin),
                ("clone", clone.into()),
                ("concurrently", concurrently),
                ("clustered", clustered),
            ],
        )?;
        Ok(Some(create))
    }

    /// `extend_props` of `_parse_create`.
    fn extend_properties(&mut self, properties: &mut Option<NodeId>, extra: Option<NodeId>) {
        match (*properties, extra) {
            (Some(all), Some(extra)) => {
                for item in self.ast.expressions(extra).to_vec() {
                    self.ast.append(all, "expressions", item);
                }
            }
            (None, Some(_)) => *properties = extra,
            _ => {}
        }
    }

    /// The `SequenceProperties` of several parsed properties become one.
    fn merge_sequence_properties(&mut self, props: NodeId) {
        let sequence = self.ast.create(Kind::SequenceProperties, []);
        let mut options = Vec::new();
        for item in self.node_list(props, "expressions") {
            if !self.ast.is(item, Kind::SequenceProperties) {
                continue;
            }
            // in the order the property was given its arguments
            let args: Vec<_> = self.ast[item]
                .args
                .iter()
                .filter_map(|(key, value)| {
                    let name = SEQUENCE_ARGS.iter().find(|name| **name == key)?;
                    Some((*name, value.clone()))
                })
                .collect();
            for (key, value) in args {
                match key {
                    "options" => options.extend_from_slice(value.items()),
                    _ => self.ast.set(sequence, key, value),
                }
            }
            self.ast.pop(item);
        }
        if !options.is_empty() {
            self.ast.set(sequence, "options", Value::List(options));
        }
        self.ast.append(props, "expressions", sequence);
    }

    /// The trigger branch of `_parse_create`: its name and `TriggerProperties`, `None` for a
    /// command.
    fn parse_trigger(&mut self, is_constraint: bool) -> Res<Option<(NodeId, NodeId)>> {
        let flags = self.flags;
        let Some(name) = self.parse_id_var_default()? else {
            return Ok(None);
        };
        let timing = self.parse_var_from_options(flags.trigger_timing, false)?;
        let Some(timing) = timing.map(|var| self.ast.get(var, "this").clone()) else {
            return Ok(None);
        };

        let events = self.parse_trigger_events()?;
        if !self.match_(TokenType::ON) {
            self.raise_error("Expected ON in trigger definition")?;
        }
        let table = self.parse_table_parts(false, false, false)?;
        let referenced_table = match self.match_(TokenType::FROM) {
            true => self.parse_table_parts(false, false, false)?,
            false => None,
        };

        let (deferrable, initially) = self.parse_trigger_deferrable()?;

        let referencing = self.parse_trigger_referencing()?;
        let for_each = self.parse_trigger_for_each();
        let matched = self.match_text_seq(&["WHEN"]);
        let condition = match matched {
            true => self.parse_wrapped_disjunction(true)?,
            false => None,
        };
        let when = after(matched, condition);
        let Some(execute) = self.parse_trigger_execute()? else {
            return Ok(None);
        };

        let trigger = self.expression(
            Kind::TriggerProperties,
            [
                ("table", table.into()),
                ("timing", timing),
                ("events", events.into()),
                ("execute", execute.into()),
                ("constraint", is_constraint.into()),
                ("referenced_table", referenced_table.into()),
                ("deferrable", deferrable),
                ("initially", initially.map_or(Value::None, Value::from)),
                ("referencing", referencing.into()),
                ("for_each", for_each.map_or(Value::None, Value::from)),
                ("when", when),
            ],
        )?;
        Ok(Some((name, trigger)))
    }

    // py: parser.py::Parser._parse_trigger_deferrable
    fn parse_trigger_deferrable(&mut self) -> Res<(Value, Option<String>)> {
        self.reach("_parse_trigger_deferrable");
        let flags = self.flags;
        let deferrable = self
            .parse_var_from_options(flags.trigger_deferrable, false)?
            .map_or(Value::None, |var| self.ast.get(var, "this").clone());
        let mut initially = None;
        if deferrable.truthy() && self.match_text_seq(&["INITIALLY"]) {
            initially = self
                .match_texts(&["IMMEDIATE", "DEFERRED"])
                .then(|| self.prev_upper());
        }
        Ok((deferrable, initially))
    }

    // py: parser.py::Parser._parse_trigger_for_each
    fn parse_trigger_for_each(&mut self) -> Option<String> {
        self.reach("_parse_trigger_for_each");
        if !self.match_text_seq(&["FOR", "EACH"]) {
            return None;
        }
        self.match_texts(&["ROW", "STATEMENT"])
            .then(|| self.prev_upper())
    }

    // py: parser.py::Parser._parse_trigger_execute
    pub fn parse_trigger_execute_base(&mut self) -> Res {
        self.reach("_parse_trigger_execute");
        if !self.match_(TokenType::EXECUTE) {
            return Ok(None);
        }
        if !self.match_any(&[TokenType::FUNCTION, TokenType::PROCEDURE]) {
            self.raise_error("Expected FUNCTION or PROCEDURE after EXECUTE")?;
        }
        let call = self.parse_column()?;
        self.node_of(Kind::TriggerExecute, call).map(Some)
    }

    // py: parser.py::Parser._parse_trigger_events
    fn parse_trigger_events(&mut self) -> Res<Vec<NodeId>> {
        let flags = self.flags;
        let mut events = Vec::new();
        loop {
            let event = self
                .match_set(&flags.trigger_events)
                .then(|| self.prev_upper());
            if event.is_none() {
                self.raise_error("Expected trigger event (INSERT, UPDATE, DELETE, TRUNCATE)")?;
            }
            let columns = match event.as_deref() == Some("UPDATE") && self.match_text_seq(&["OF"]) {
                true => self.parse_csv(|p| p.parse_column())?.into(),
                false => Value::None,
            };
            events.push(self.expression(
                Kind::TriggerEvent,
                [
                    // py: a failed `_match_set` leaves False, which is not a missing argument
                    ("this", event.map_or(Value::Bool(false), Value::from)),
                    ("columns", columns),
                ],
            )?);
            if !self.match_(TokenType::OR) {
                return Ok(events);
            }
        }
    }

    // py: parser.py::Parser._parse_trigger_referencing_clause
    fn parse_trigger_referencing_clause(&mut self, keyword: &str) -> Res {
        if !self.match_text_seq(&[keyword]) {
            return Ok(None);
        }
        if !self.match_text_seq(&["TABLE"]) {
            self.raise_error(&format!(
                "Expected TABLE after {keyword} in REFERENCING clause"
            ))?;
        }
        self.match_text_seq(&["AS"]);
        self.parse_id_var_default()
    }

    // py: parser.py::Parser._parse_trigger_referencing
    fn parse_trigger_referencing(&mut self) -> Res {
        if !self.match_text_seq(&["REFERENCING"]) {
            return Ok(None);
        }
        let (mut old, mut new) = (None, None);
        loop {
            if let Some(alias) = self.parse_trigger_referencing_clause("OLD")? {
                if old.is_some() {
                    self.raise_error("Duplicate OLD clause in REFERENCING")?;
                }
                old = Some(alias);
            } else if let Some(alias) = self.parse_trigger_referencing_clause("NEW")? {
                if new.is_some() {
                    self.raise_error("Duplicate NEW clause in REFERENCING")?;
                }
                new = Some(alias);
            } else {
                break;
            }
        }
        if old.is_none() && new.is_none() {
            self.raise_error("REFERENCING clause requires at least OLD TABLE or NEW TABLE")?;
        }
        self.expression(
            Kind::TriggerReferencing,
            [("old", old.into()), ("new", new.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_heredoc
    pub fn parse_heredoc(&mut self) -> Res {
        self.reach("_parse_heredoc");
        if self.match_(TokenType::HEREDOC_STRING) {
            let text = self.prev_text();
            return self.node_of(Kind::Heredoc, text).map(Some);
        }
        if !self.match_text_seq(&["$"]) {
            return Ok(None);
        }
        let mut tags = vec!["$".to_owned()];
        let mut tag_text = None;
        if self.is_connected() {
            self.advance();
            tags.push(self.prev_upper());
        } else {
            self.raise_error("No closing $ found")?;
        }
        if let Some(last) = tags.last().filter(|tag| *tag != "$").cloned() {
            if self.is_connected() && self.match_text_seq(&["$"]) {
                tag_text = Some(last);
                tags.push("$".to_owned());
            } else {
                self.raise_error("No closing $ found")?;
            }
        }
        let start = self.curr().clone();
        let words: Vec<&str> = tags.iter().map(String::as_str).collect();
        while self.has_curr() {
            let index = self.index;
            if self.match_text_seq(&words) {
                self.retreat(index);
                let this = self.find_sql(&start, self.prev());
                self.advance_by(words.len() as isize);
                return self
                    .expression(
                        Kind::Heredoc,
                        [
                            ("this", this.into()),
                            ("tag", tag_text.map_or(Value::None, Value::from)),
                        ],
                    )
                    .map(Some);
            }
            self.advance();
        }
        self.raise_error(&format!("No closing {} found", tags.concat()))?;
        Ok(None)
    }

    // py: parser.py::Parser._parse_transaction
    pub fn parse_transaction_base(&mut self) -> Res {
        self.reach("_parse_transaction");
        let mut this = Value::None;
        if self.match_texts(&["DEFERRED", "IMMEDIATE", "EXCLUSIVE"]) {
            this = self.prev_text().into();
        }
        self.match_texts(&["TRANSACTION", "WORK"]);
        let mut modes = Vec::new();
        loop {
            let mut mode = Vec::new();
            while self.match_(TokenType::VAR) || self.match_(TokenType::NOT) {
                mode.push(self.prev_text());
            }
            if !mode.is_empty() {
                modes.push(Value::from(mode.join(" ")));
            }
            if !self.match_(TokenType::COMMA) {
                break;
            }
        }
        self.expression(
            Kind::Transaction,
            [("this", this), ("modes", Value::List(modes))],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_commit_or_rollback
    pub fn parse_commit_or_rollback_base(&mut self) -> Res {
        self.reach("_parse_commit_or_rollback");
        let mut chain = Value::None;
        let mut savepoint = None;
        let is_rollback = self.prev_type() == TokenType::ROLLBACK;
        self.match_texts(&["TRANSACTION", "WORK"]);
        if self.match_text_seq(&["TO"]) {
            self.match_text_seq(&["SAVEPOINT"]);
            savepoint = self.parse_id_var_default()?;
        }
        if self.match_(TokenType::AND) {
            chain = (!self.match_text_seq(&["NO"])).into();
            self.match_text_seq(&["CHAIN"]);
        }
        let node = match is_rollback {
            true => self.expression(Kind::Rollback, [("savepoint", savepoint.into())]),
            false => self.expression(Kind::Commit, [("chain", chain)]),
        };
        node.map(Some)
    }

    // py: parser.py::Parser._parse_block
    pub fn parse_block(&mut self) -> Res<NodeId> {
        self.reach("_parse_block");
        let statements = self.parse_batch_statements(|p| p.parse_statement(), true)?;
        let items = statements.into_iter().map(Value::from).collect();
        self.expression(Kind::Block, [("expressions", Value::List(items))])
    }

    // py: parser.py::Parser._parse_user_defined_function_expression
    pub fn parse_user_defined_function_expression_base(&mut self) -> Res {
        self.reach("_parse_user_defined_function_expression");
        self.parse_statement()
    }

    // py: parser.py::Parser._parse_user_defined_function
    pub fn parse_user_defined_function_base(&mut self, _kind: Option<TokenType>) -> Res {
        self.reach("_parse_user_defined_function");
        let this = self.parse_table_parts(true, false, false)?;
        if !self.match_(TokenType::L_PAREN) {
            return Ok(this);
        }
        let expressions = self.parse_csv(|p| p.parse_function_parameter())?;
        self.match_r_paren(None)?;
        self.expression(
            Kind::UserDefinedFunction,
            [
                ("this", this.into()),
                ("expressions", expressions.into()),
                ("wrapped", true.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_macro_overloads
    fn parse_macro_overloads(&mut self, udf: NodeId, body: NodeId, is_table: bool) -> Res<NodeId> {
        let params = self.ast.expressions(udf).to_vec();
        let first = self.expression(
            Kind::MacroOverload,
            [
                ("this", body.into()),
                (
                    "expressions",
                    match params.is_empty() {
                        true => Value::None,
                        false => Value::List(params),
                    },
                ),
                ("is_table", is_table.into()),
            ],
        )?;
        let mut overloads = vec![first];
        self.ast.set(udf, "expressions", Value::None);
        self.ast.set(udf, "wrapped", false);

        while self.match_(TokenType::COMMA) {
            if !self.match_(TokenType::L_PAREN) {
                break;
            }
            let params = self.parse_csv(|p| p.parse_function_parameter())?;
            self.match_r_paren(None)?;
            if !self.match_(TokenType::ALIAS) {
                break;
            }
            let is_table = self.match_(TokenType::TABLE);
            let body = self.parse_expression()?;
            overloads.push(self.expression(
                Kind::MacroOverload,
                [
                    ("this", body.into()),
                    ("expressions", params.into()),
                    ("is_table", is_table.into()),
                ],
            )?);
        }
        self.list_of(Kind::MacroOverloads, overloads)
    }

    // py: parser.py::Parser._parse_ddl_select
    pub fn parse_ddl_select_base(&mut self) -> Res {
        self.reach("_parse_ddl_select");
        let select = self.parse_select(SelectArgs {
            nested: true,
            parse_subquery_alias: false,
            ..Default::default()
        })?;
        let this = self.parse_set_operations(select)?;
        self.parse_query_modifiers(this)
    }

    // py: parser.py::Parser._parse_index
    pub fn parse_index(&mut self, index: Option<NodeId>, anonymous: bool) -> Res {
        self.reach("_parse_index");
        let (mut unique, mut primary, mut amp) = (Value::None, Value::None, Value::None);
        let (index, table) = if index.is_some() || anonymous {
            self.match_(TokenType::ON);
            self.match_(TokenType::TABLE); // hive
            (index, self.parse_table_parts(true, false, false)?)
        } else {
            unique = Value::Bool(self.match_(TokenType::UNIQUE));
            primary = Value::Bool(self.match_text_seq(&["PRIMARY"]));
            amp = Value::Bool(self.match_text_seq(&["AMP"]));
            if !self.match_(TokenType::INDEX) {
                return Ok(None);
            }
            (self.parse_id_var_default()?, None)
        };
        let params = self.parse_index_params()?;
        self.expression(
            Kind::Index,
            [
                ("this", index.into()),
                ("table", table.into()),
                ("unique", unique),
                ("primary", primary),
                ("amp", amp),
                ("params", params.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_index_params
    pub fn parse_index_params_base(&mut self) -> Res<NodeId> {
        self.reach("_parse_index_params");
        let tablespace_clause = &["USING", "INDEX", "TABLESPACE"];
        let using = match !self.peek_text_seq(tablespace_clause) && self.match_(TokenType::USING) {
            true => self.parse_var(true, None, false)?,
            false => None,
        };
        let columns = match self.peek(TokenType::L_PAREN) {
            true => self
                .parse_wrapped_csv(false, |p| p.parse_with_operator())?
                .into(),
            false => Value::None,
        };
        let include = match self.match_text_seq(&["INCLUDE"]) {
            true => self.parse_wrapped_id_vars(false)?.into(),
            false => Value::None,
        };
        let partition_by = self.parse_partition_by()?;
        let with_storage = match self.match_(TokenType::WITH) {
            true => self.parse_wrapped_properties()?.into(),
            false => Value::Bool(false),
        };
        let tablespace =
            match self.match_text_seq(tablespace_clause) || self.match_text_seq(&["TABLESPACE"]) {
                true => self.parse_id_var_default()?,
                false => None,
            };
        let where_ = self.parse_where(false)?;
        let on = match self.match_(TokenType::ON) {
            true => self.parse_field(false, None, false)?,
            false => None,
        };
        self.expression(
            Kind::IndexParameters,
            [
                ("using", using.into()),
                ("columns", columns),
                ("include", include),
                ("partition_by", partition_by.into()),
                ("where", where_.into()),
                ("with_storage", with_storage),
                ("tablespace", tablespace.into()),
                ("on", on.into()),
            ],
        )
    }

    // py: parser.py::Parser._parse_opclass
    fn parse_opclass(&mut self) -> Res {
        self.reach("_parse_opclass");
        let flags = self.flags;
        let this = self.parse_disjunction()?;
        if self.peek_texts(flags.opclass_follow_keywords) {
            return Ok(this);
        }
        if !self.peek_set(&flags.optype_follow_tokens) {
            let opclass = self.parse_table_parts(false, false, false)?;
            return self
                .expression(
                    Kind::Opclass,
                    [("this", this.into()), ("expression", opclass.into())],
                )
                .map(Some);
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_indexed_column
    pub fn parse_indexed_column(&mut self) -> Res {
        self.reach("_parse_indexed_column");
        let this = self.parse_opclass()?;
        match this {
            Some(this) => self.parse_ordered_of(this),
            None => self.parse_ordered(),
        }
    }

    /// `_parse_ordered(self._parse_opclass)`: the ordering suffix of an already parsed column.
    pub(crate) fn parse_ordered_of(&mut self, this: NodeId) -> Res {
        let asc = self.match_(TokenType::ASC);
        let desc: Value = if self.match_(TokenType::DESC) {
            true.into()
        } else if asc {
            false.into()
        } else {
            Value::None
        };
        let nulls_first_text = self.match_text_seq(&["NULLS", "FIRST"]);
        let nulls_last = self.match_text_seq(&["NULLS", "LAST"]);
        let mut nulls_first = nulls_first_text;
        let explicit = nulls_first_text || nulls_last;
        let ordering = self.dialect.null_ordering;
        let descending = desc.truthy();
        if !explicit
            && ((!descending && ordering == "nulls_are_small")
                || (descending && ordering != "nulls_are_small"))
            && ordering != "nulls_are_last"
        {
            nulls_first = true;
        }
        let with_fill = self.parse_with_fill()?;
        self.expression(
            Kind::Ordered,
            [
                ("this", this.into()),
                ("desc", desc),
                ("nulls_first", nulls_first.into()),
                ("with_fill", with_fill.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_with_operator
    fn parse_with_operator(&mut self) -> Res {
        self.reach("_parse_with_operator");
        let this = self.parse_indexed_column()?;
        if !self.match_(TokenType::WITH) {
            return Ok(this);
        }
        let flags = self.flags;
        let op = self.parse_var(true, Some(flags.reserved_tokens), false)?;
        self.expression(
            Kind::WithOperator,
            [("this", this.into()), ("op", op.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_on_property
    pub fn parse_on_property_base(&mut self) -> Res {
        self.reach("_parse_on_property");
        if self.match_text_seq(&["COMMIT", "PRESERVE", "ROWS"]) {
            return Ok(Some(self.ast.create(Kind::OnCommitProperty, [])));
        }
        if self.match_text_seq(&["COMMIT", "DELETE", "ROWS"]) {
            return Ok(Some(
                self.ast
                    .create(Kind::OnCommitProperty, [("delete", true.into())]),
            ));
        }
        let name = self.parse_id_var_default()?;
        let this = self.parse_schema(name)?;
        self.node_of(Kind::OnProperty, this).map(Some)
    }

    // py: parser.py::Parser._parse_properties
    pub fn parse_properties(&mut self, before: bool) -> Res {
        self.reach("_parse_properties");
        let mut properties = Vec::new();
        loop {
            let found = match before {
                true => self.parse_property_before()?,
                false => self.parse_property()?,
            };
            if found.is_empty() {
                break;
            }
            properties.extend(found);
            self.match_expr(TokenType::COMMA, properties.last().copied());
        }
        if properties.is_empty() {
            return Ok(None);
        }
        self.list_of(Kind::Properties, properties).map(Some)
    }

    // py: parser.py::Parser._parse_wrapped_properties
    pub fn parse_wrapped_properties(&mut self) -> Res<Vec<NodeId>> {
        self.reach("_parse_wrapped_properties");
        self.parse_wrapped(false, |p| {
            let mut items = p.parse_property()?;
            while p.match_(TokenType::COMMA) {
                p.add_comments(items.last().copied());
                items.extend(p.parse_property()?);
            }
            Ok(items)
        })
    }

    // py: parser.py::Parser._parse_function_properties
    pub fn parse_function_properties_base(&mut self) -> Res {
        self.reach("_parse_function_properties");
        let mut properties = Vec::new();
        loop {
            let (keyword, found) = if let Some(name) = self.match_property_name() {
                let found = self.run_property(&name, &PropertyArgs::default())?;
                (name, found)
            } else if self.match_(TokenType::DEFAULT)
                && let Some(name) = self.match_property_name()
            {
                let args = PropertyArgs {
                    args: vec![("default", true.into())],
                };
                let found = self.run_property(&name, &args)?;
                (name, found)
            } else {
                break;
            };
            if found.is_empty() {
                self.raise_error(&format!("Failed to parse property '{keyword}'"))?;
                break;
            }
            properties.extend(found);
        }
        if properties.is_empty() {
            return Ok(None);
        }
        self.list_of(Kind::Properties, properties).map(Some)
    }

    /// `self._match_texts(self.PROPERTY_PARSERS)`, giving the matched keyword.
    fn match_property_name(&mut self) -> Option<String> {
        if !self.peek_property_name() {
            return None;
        }
        self.advance();
        Some(self.prev_upper())
    }

    fn peek_property_name(&self) -> bool {
        let name = self.curr_upper();
        self.peek_texts(&[name.as_str()])
            && !matches!(
                self.class
                    .entry(|flags| flags.property_parsers, name.as_str()),
                None | Some(Entry::Null)
            )
    }

    /// `self.PROPERTY_PARSERS[name](self, **args)`.
    fn run_property(&mut self, name: &str, args: &PropertyArgs) -> Res<Vec<NodeId>> {
        let entry = self.class.entry(|flags| flags.property_parsers, name);
        if let Some(Entry::Ported(ParserClass::Root)) = entry {
            return self.root_property(name, args);
        }
        if let Some(list) = crate::parsers::mysql::list_property(self, name, entry)? {
            return Ok(list);
        }
        if let (Some(Entry::Ported(ParserClass::BigQuery)), "OPTIONS") = (entry, name) {
            return self.parse_with_property();
        }
        let parse = self.parser_entry(entry, Table::Property, Key::Str(name))?;
        let found = parse.map_or(Ok(None), |parse| parse(self))?;
        Ok(found.into_iter().collect())
    }

    // py: parser.py::Parser._parse_property_before
    pub(crate) fn parse_property_before_base(&mut self) -> Res<Vec<NodeId>> {
        self.reach("_parse_property_before");
        // only used for teradata currently
        self.match_(TokenType::COMMA);

        let mut args = PropertyArgs::default();
        let mut push = |name, matched: bool| {
            if matched {
                args.args.push((name, Value::Bool(true)));
            }
        };
        push("no", self.match_text_seq(&["NO"]));
        push("dual", self.match_text_seq(&["DUAL"]));
        push("before", self.match_text_seq(&["BEFORE"]));
        push("default", self.match_text_seq(&["DEFAULT"]));
        let local = if self.match_text_seq(&["LOCAL"]) {
            Some("LOCAL")
        } else {
            self.match_text_seq(&["NOT", "LOCAL"])
                .then_some("NOT LOCAL")
        };
        if let Some(local) = local {
            args.args.push(("local", local.into()));
        }
        let mut push = |name, matched: bool| {
            if matched {
                args.args.push((name, Value::Bool(true)));
            }
        };
        push("after", self.match_text_seq(&["AFTER"]));
        push("minimum", self.match_texts(&["MIN", "MINIMUM"]));
        push("maximum", self.match_texts(&["MAX", "MAXIMUM"]));

        if let Some(name) = self.match_property_name() {
            let accepted: &[&str] = match name.as_str() {
                "CHARSET" => &["default"],
                "COLLATE" | "JOURNAL" => &[
                    "no", "dual", "before", "default", "local", "after", "minimum", "maximum",
                ],
                "DATABLOCKSIZE" => &["default", "minimum", "maximum"],
                "FALLBACK" | "LOG" => &["no"],
                "MERGEBLOCKRATIO" => &["no", "default"],
                _ => &[],
            };
            if args.args.iter().any(|(key, _)| !accepted.contains(key)) {
                let message = format!("Cannot parse property '{}'", self.prev_text());
                self.raise_error(&message)?;
                return Ok(Vec::new());
            }
            return self.run_property(&name, &args);
        }

        if self.match_pair(TokenType::CHAR, TokenType::SET) {
            let default = args.get("default").truthy();
            return Ok(vec![self.parse_character_set(default)?]);
        }
        Ok(Vec::new())
    }

    // py: parser.py::Parser._parse_property
    pub fn parse_property_base(&mut self) -> Res<Vec<NodeId>> {
        self.reach("_parse_property");
        if let Some(name) = self.match_property_name() {
            return self.run_property(&name, &PropertyArgs::default());
        }
        if self.match_pair(TokenType::CHAR, TokenType::SET) {
            return Ok(vec![self.parse_character_set(false)?]);
        }
        if self.match_(TokenType::DEFAULT) {
            if let Some(name) = self.match_property_name() {
                let args = PropertyArgs {
                    args: vec![("default", true.into())],
                };
                return self.run_property(&name, &args);
            }
            if self.match_pair(TokenType::CHAR, TokenType::SET) {
                return Ok(vec![self.parse_character_set(true)?]);
            }
        }
        if self.match_text_seq(&["COMPOUND", "SORTKEY"]) {
            return Ok(vec![self.parse_sortkey(true)?]);
        }
        if self.match_text_seq(&["PARAMETER", "STYLE", "PANDAS"]) {
            return Ok(vec![self.node_of(Kind::ParameterStyleProperty, "PANDAS")?]);
        }
        if self.match_text_seq(&["NOT", "DETERMINISTIC"]) {
            return Ok(vec![self.stability("VOLATILE")?]);
        }
        let index = self.index;
        if let Some(sequence) = self.parse_sequence_properties()? {
            return Ok(vec![sequence]);
        }
        self.retreat(index);
        Ok(self.parse_key_value_property()?.into_iter().collect())
    }

    fn stability(&mut self, level: &str) -> Res<NodeId> {
        let literal = self.ast.literal_string(level);
        self.node_of(Kind::StabilityProperty, literal)
    }

    // py: parser.py::Parser._parse_copy_property
    pub fn parse_copy_property_base(&mut self) -> Res {
        self.reach("_parse_copy_property");
        if self.match_text_seq(&["GRANTS"]) {
            return self.expression(Kind::CopyGrantsProperty, []).map(Some);
        }
        self.retreat(self.index - 1);
        Ok(None)
    }

    // py: parser.py::Parser._parse_sequence_properties
    pub(crate) fn parse_sequence_properties(&mut self) -> Res {
        self.reach("_parse_sequence_properties");
        let flags = self.flags;
        let sequence = self.ast.create(Kind::SequenceProperties, []);
        let mut options = Vec::new();
        let index = self.index;

        while self.has_curr() {
            self.match_(TokenType::COMMA);
            let (name, value): (&str, Value) = if self.match_text_seq(&["INCREMENT"]) {
                self.match_text_seq(&["BY"]);
                self.match_text_seq(&["="]);
                ("increment", self.parse_term(true)?.into())
            } else if self.match_text_seq(&["MINVALUE"]) {
                ("minvalue", self.parse_term(true)?.into())
            } else if self.match_text_seq(&["MAXVALUE"]) {
                ("maxvalue", self.parse_term(true)?.into())
            } else if self.match_text_seq(&["START"]) {
                self.match_text_seq(&["WITH"]);
                self.match_text_seq(&["="]);
                ("start", self.parse_term(true)?.into())
            } else if self.match_text_seq(&["CACHE"]) {
                // T-SQL allows empty CACHE which is initialized dynamically
                let number = self.parse_number()?;
                ("cache", number.map_or(Value::Bool(true), Value::from))
            } else if self.match_text_seq(&["OWNED", "BY"]) {
                // "OWNED BY NONE" is the default
                let owned = match self.match_text_seq(&["NONE"]) {
                    true => None,
                    false => self.parse_column()?,
                };
                ("owned", owned.into())
            } else {
                match self.parse_var_from_options(flags.create_sequence, false)? {
                    Some(option) => options.push(option),
                    None => break,
                }
                continue;
            };
            self.ast.set(sequence, name, value);
        }

        if !options.is_empty() {
            self.ast.set(sequence, "options", Value::from(options));
        }
        Ok((self.index != index).then_some(sequence))
    }

    // py: parser.py::Parser._parse_key_value_property
    pub(crate) fn parse_key_value_property(&mut self) -> Res {
        self.parse_key_value_property_with(|p| match p.parse_bitwise()? {
            Some(value) => Ok(Some(value)),
            None => p.parse_var(true, None, false),
        })
    }

    /// `_parse_key_value_property` with its `parse_value`.
    pub(crate) fn parse_key_value_property_with(
        &mut self,
        parse_value: impl FnOnce(&mut Self) -> Res,
    ) -> Res {
        self.reach("_parse_key_value_property");
        let index = self.index;
        let mut key = self.parse_column()?;
        if !self.match_(TokenType::EQ) {
            self.retreat(index);
            return Ok(None);
        }

        // A dotted key becomes exp.Dot, any other column exp.Var
        if let Some(column) = key
            && self.ast.is(column, Kind::Column)
        {
            let parts = self.ast.parts(column)?.len();
            key = Some(match parts > 1 {
                true => self.ast.to_dot(column, true)?,
                false => {
                    let name = self.ast.name(column).to_owned();
                    self.var_of(&name)?
                }
            });
        }

        let mut value = parse_value(self)?;
        if let Some(column) = value
            && self.ast.is(column, Kind::Column)
        {
            let name = self.ast.name(column).to_owned();
            value = Some(self.var_of(&name)?);
        }
        self.expression(
            Kind::Property,
            [("this", key.into()), ("value", value.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_unquoted_field
    pub(crate) fn parse_unquoted_field(&mut self) -> Res {
        self.reach("_parse_unquoted_field");
        let field = self.parse_field(false, None, false)?;
        match field {
            Some(field)
                if self.ast.is(field, Kind::Identifier)
                    && !self.ast.get(field, "quoted").truthy() =>
            {
                let name = self.ast.name(field).to_owned();
                let var = self.var_of(&name)?;
                let comments = self.ast[field].comments.clone();
                self.finish(var, comments).map(Some)
            }
            field => Ok(field),
        }
    }

    // py: parser.py::Parser._parse_property_assignment
    pub(crate) fn parse_property_assignment(
        &mut self,
        kind: Kind,
        args: &PropertyArgs,
    ) -> Res<NodeId> {
        self.reach("_parse_property_assignment");
        self.match_(TokenType::EQ);
        self.match_(TokenType::ALIAS);
        let this = self.parse_unquoted_field()?;
        let mut all = vec![("this", Value::from(this))];
        all.extend(args.args.iter().cloned());
        self.expression_from(kind, all)
    }

    /// `PROPERTY_PARSERS` of `parser.py`.
    // py: parser.py::Parser.PROPERTY_PARSERS
    fn root_property(&mut self, name: &str, args: &PropertyArgs) -> Res<Vec<NodeId>> {
        if let Some(kind) = assigned_property(name) {
            return Ok(vec![self.parse_property_assignment(kind, args)?]);
        }
        if let Some(kind) = bare_property(name) {
            return Ok(vec![self.expression(kind, [])?]);
        }
        let node = match name {
            "ALLOWED_VALUES" => {
                let values = self.parse_csv(|p| p.parse_primary())?;
                Some(self.list_of(Kind::AllowedValuesProperty, values)?)
            }
            "AUTO" => return self.parse_auto_property().map(|v| v.into_iter().collect()),
            "BACKUP" => {
                let this = self.parse_var(true, None, false)?;
                Some(self.node_of(Kind::BackupProperty, this)?)
            }
            "BLOCKCOMPRESSION" => Some(self.parse_blockcompression()?),
            "CALLED" => match self.match_text_seq(&["ON", "NULL", "INPUT"]) {
                true => Some(self.expression(Kind::CalledOnNullInputProperty, [])?),
                false => {
                    self.retreat(self.index - 1);
                    None
                }
            },
            "CHARSET" => Some(self.parse_character_set(args.get("default").truthy())?),
            "CHECKSUM" => Some(self.parse_checksum()?),
            "CLUSTER BY" => Some(self.parse_cluster_property()?),
            "CLUSTERED" => Some(self.parse_clustered_by()?),
            "CONTAINS" => self.parse_sql_read_write(&["SQL"], "CONTAINS SQL")?,
            "COPY" => self.parse_copy_property()?,
            "DATABLOCKSIZE" => Some(self.parse_datablocksize(args)?),
            "DATA_DELETION" => Some(self.parse_data_deletion_property()?),
            "DEFINER" => self.parse_definer()?,
            "DETERMINISTIC" | "IMMUTABLE" => Some(self.stability("IMMUTABLE")?),
            "STABLE" => Some(self.stability("STABLE")?),
            "DISTRIBUTED" => Some(self.parse_distributed_property()?),
            "DUPLICATE" => {
                self.match_text_seq(&["KEY"]);
                let keys = self.parse_wrapped_id_vars(false)?;
                Some(self.list_of(Kind::DuplicateKeyProperty, keys)?)
            }
            "DISTKEY" => {
                let this = self.parse_wrapped(false, |p| p.parse_id_var_default())?;
                Some(self.node_of(Kind::DistKeyProperty, this)?)
            }
            "ENVIRONMENT" => {
                let items = self.parse_wrapped_csv(false, |p| p.parse_assignment())?;
                Some(self.list_of(Kind::EnviromentProperty, items)?)
            }
            "FALLBACK" => {
                let protection = Value::Bool(self.match_text_seq(&["PROTECTION"]));
                let no = match args.get("no") {
                    Value::None => Value::Bool(false),
                    no => no,
                };
                Some(self.expression(
                    Kind::FallbackProperty,
                    [("no", no), ("protection", protection)],
                )?)
            }
            "FREESPACE" => {
                self.match_(TokenType::EQ);
                let this = self.parse_number()?;
                let percent = Value::Bool(self.match_(TokenType::PERCENT));
                Some(self.expression(
                    Kind::FreespaceProperty,
                    [("this", this.into()), ("percent", percent)],
                )?)
            }
            "INHERITS" => {
                let tables = self.parse_wrapped_csv(false, |p| {
                    p.parse_table(TableArgs {
                        consume_pipe: false,
                        ..Default::default()
                    })
                })?;
                Some(self.list_of(Kind::InheritsProperty, tables)?)
            }
            "INPUT" => {
                let this = self.parse_schema(None)?;
                Some(self.node_of(Kind::InputModelProperty, this)?)
            }
            "OUTPUT" => {
                let this = self.parse_schema(None)?;
                Some(self.node_of(Kind::OutputModelProperty, this)?)
            }
            "JOURNAL" => Some(self.expression_from(Kind::JournalProperty, args.args.clone())?),
            "LAYOUT" => Some(self.parse_dict_property("LAYOUT")?),
            "SOURCE" => Some(self.parse_dict_property("SOURCE")?),
            "LIFETIME" => Some(self.parse_dict_range("LIFETIME")?),
            "RANGE" => Some(self.parse_dict_range("RANGE")?),
            "LIKE" => self.parse_create_like()?,
            "LOCK" | "LOCKING" => Some(self.parse_locking()?),
            "LOG" => {
                let no = match args.get("no") {
                    Value::None => Value::Bool(false),
                    no => no,
                };
                Some(self.expression(Kind::LogProperty, [("no", no)])?)
            }
            "MERGEBLOCKRATIO" => Some(self.parse_mergeblockratio(args)?),
            "MODIFIES" => self.parse_sql_read_write(&["SQL", "DATA"], "MODIFIES SQL DATA")?,
            "READS" => self.parse_sql_read_write(&["SQL", "DATA"], "READS SQL DATA")?,
            "MULTISET" => Some(self.expression(Kind::SetProperty, [("multi", true.into())])?),
            "SET" => Some(self.expression(Kind::SetProperty, [("multi", false.into())])?),
            "NO" => {
                if self.match_text_seq(&["PRIMARY", "INDEX"]) {
                    Some(self.ast.create(Kind::NoPrimaryIndexProperty, []))
                } else {
                    self.parse_sql_read_write(&["SQL"], "NO SQL")?
                }
            }
            "ON" => self.parse_on_property()?,
            "ORDER BY" => self.parse_order(None, true, false)?,
            "PARTITION" => self.parse_partitioned_of()?,
            "PARTITION BY" | "PARTITIONED BY" | "PARTITIONED_BY" => {
                Some(self.parse_partitioned_by()?)
            }
            "PRIMARY KEY" => Some(self.parse_primary_key(false, true, false)?),
            "REMOTE" => {
                self.match_text_seq(&["WITH", "CONNECTION"]);
                let this = self.parse_table_parts(false, false, false)?;
                Some(self.node_of(Kind::RemoteWithConnectionModelProperty, this)?)
            }
            "RETURNS" => Some(self.parse_returns()?),
            "ROW" => match self.match_(TokenType::FORMAT) {
                true => self.parse_row_format(false)?,
                false => None,
            },
            "SAMPLE" => {
                let this = match self.match_text_seq(&["BY"]) {
                    true => self.parse_bitwise()?.into(),
                    false => Value::Bool(false),
                };
                Some(self.node_of(Kind::SampleProperty, this)?)
            }
            "SECURITY" | "SQL SECURITY" => Some(self.parse_sql_security()?),
            "SETTINGS" => Some(self.parse_settings_property()?),
            "SORTKEY" => Some(self.parse_sortkey(false)?),
            "STORED" => Some(self.parse_stored()?),
            "SYSTEM_VERSIONING" => Some(self.parse_system_versioning_property(false)?),
            "TBLPROPERTIES" => return self.parse_wrapped_properties(),
            "TO" => {
                let table = self.parse_table_parts(true, false, false)?;
                Some(self.node_of(Kind::ToTableProperty, table)?)
            }
            "TRANSFORM" => {
                let items = self.parse_wrapped_csv(false, |p| p.parse_expression())?;
                Some(self.list_of(Kind::TransformModelProperty, items)?)
            }
            "TTL" => Some(self.parse_ttl()?),
            "VOLATILE" => Some(self.parse_volatile_property()?),
            _ => {
                listed("PROPERTY_PARSERS", name, name == "WITH")?;
                return self.parse_with_property();
            }
        };
        Ok(node.into_iter().collect())
    }

    fn parse_sql_read_write(&mut self, words: &[&str], text: &str) -> Res {
        match self.match_text_seq(words) {
            true => self.node_of(Kind::SqlReadWriteProperty, text).map(Some),
            false => Ok(None),
        }
    }

    // py: parser.py::Parser._parse_auto_property
    fn parse_auto_property(&mut self) -> Res {
        self.reach("_parse_auto_property");
        if !self.match_text_seq(&["REFRESH"]) {
            self.retreat(self.index - 1);
            return Ok(None);
        }
        let this = self.parse_var(false, None, true)?;
        self.node_of(Kind::AutoRefreshProperty, this).map(Some)
    }

    // py: parser.py::Parser._parse_stored
    pub fn parse_stored(&mut self) -> Res<NodeId> {
        self.reach("_parse_stored");
        if self.match_text_seq(&["BY"]) {
            let this = self.parse_var_or_string(false)?;
            return self.node_of(Kind::StorageHandlerProperty, this);
        }
        self.match_(TokenType::ALIAS);
        let input = match self.match_text_seq(&["INPUTFORMAT"]) {
            true => self.parse_string()?,
            false => None,
        };
        let output = match self.match_text_seq(&["OUTPUTFORMAT"]) {
            true => self.parse_string()?,
            false => None,
        };
        let this = if input.is_some() || output.is_some() {
            Some(self.expression(
                Kind::InputOutputFormat,
                [
                    ("input_format", input.into()),
                    ("output_format", output.into()),
                ],
            )?)
        } else if let Some(name) = self.parse_var_or_string(false)? {
            Some(name)
        } else if let Some(number) = self.parse_number()? {
            Some(number)
        } else {
            self.parse_id_var_default()?
        };
        self.expression(
            Kind::FileFormatProperty,
            [("this", this.into()), ("hive_format", true.into())],
        )
    }

    // py: parser.py::Parser._parse_character_set
    fn parse_character_set(&mut self, default: bool) -> Res<NodeId> {
        self.reach("_parse_character_set");
        self.match_(TokenType::EQ);
        let this = self.parse_var_or_string(false)?;
        self.expression(
            Kind::CharacterSetProperty,
            [("this", this.into()), ("default", default.into())],
        )
    }

    // py: parser.py::Parser._parse_sortkey
    fn parse_sortkey(&mut self, compound: bool) -> Res<NodeId> {
        self.reach("_parse_sortkey");
        let this = self.parse_wrapped_id_vars(false)?;
        self.expression(
            Kind::SortKeyProperty,
            [("this", this.into()), ("compound", compound.into())],
        )
    }

    // py: parser.py::Parser._parse_checksum
    fn parse_checksum(&mut self) -> Res<NodeId> {
        self.reach("_parse_checksum");
        self.match_(TokenType::EQ);
        let on: Value = if self.match_(TokenType::ON) {
            true.into()
        } else if self.match_text_seq(&["OFF"]) {
            false.into()
        } else {
            Value::None
        };
        let default = Value::Bool(self.match_(TokenType::DEFAULT));
        self.expression(Kind::ChecksumProperty, [("on", on), ("default", default)])
    }

    // py: parser.py::Parser._parse_cluster_property
    pub fn parse_cluster_property_base(&mut self) -> Res<NodeId> {
        self.reach("_parse_cluster_property");
        let columns = self.parse_wrapped_csv(false, |p| p.parse_column())?;
        self.list_of(Kind::ClusterProperty, columns)
    }

    // py: parser.py::Parser._parse_clustered_by
    fn parse_clustered_by(&mut self) -> Res<NodeId> {
        self.reach("_parse_clustered_by");
        self.match_text_seq(&["BY"]);
        self.match_l_paren(None)?;
        let expressions = self.parse_csv(|p| p.parse_column())?;
        self.match_r_paren(None)?;
        let sorted_by = match self.match_text_seq(&["SORTED", "BY"]) {
            true => {
                self.match_l_paren(None)?;
                let sorted = self.parse_csv(|p| p.parse_ordered())?;
                self.match_r_paren(None)?;
                sorted.into()
            }
            false => Value::None,
        };
        self.match_(TokenType::INTO);
        let buckets = self.parse_number()?;
        self.match_text_seq(&["BUCKETS"]);
        self.expression(
            Kind::ClusteredByProperty,
            [
                ("expressions", expressions.into()),
                ("sorted_by", sorted_by),
                ("buckets", buckets.into()),
            ],
        )
    }

    // py: parser.py::Parser._parse_datablocksize
    fn parse_datablocksize(&mut self, args: &PropertyArgs) -> Res<NodeId> {
        self.reach("_parse_datablocksize");
        self.match_(TokenType::EQ);
        let size = self.parse_number()?;
        let units = match self.match_texts(&["BYTES", "KBYTES", "KILOBYTES"]) {
            true => Value::from(self.prev_text()),
            false => Value::None,
        };
        self.expression(
            Kind::DataBlocksizeProperty,
            [
                ("size", size.into()),
                ("units", units),
                ("default", args.get("default")),
                ("minimum", args.get("minimum")),
                ("maximum", args.get("maximum")),
            ],
        )
    }

    // py: parser.py::Parser._parse_blockcompression
    fn parse_blockcompression(&mut self) -> Res<NodeId> {
        self.reach("_parse_blockcompression");
        self.match_(TokenType::EQ);
        let always = Value::Bool(self.match_text_seq(&["ALWAYS"]));
        let manual = Value::Bool(self.match_text_seq(&["MANUAL"]));
        let never = Value::Bool(self.match_text_seq(&["NEVER"]));
        let default = Value::Bool(self.match_text_seq(&["DEFAULT"]));
        let autotemp = match self.match_text_seq(&["AUTOTEMP"]) {
            true => self.parse_schema(None)?,
            false => None,
        };
        self.expression(
            Kind::BlockCompressionProperty,
            [
                ("always", always),
                ("manual", manual),
                ("never", never),
                ("default", default),
                ("autotemp", autotemp.into()),
            ],
        )
    }

    // py: parser.py::Parser._parse_withisolatedloading
    fn parse_withisolatedloading(&mut self) -> Res {
        self.reach("_parse_withisolatedloading");
        let index = self.index;
        let no = Value::Bool(self.match_text_seq(&["NO"]));
        let concurrent = Value::Bool(self.match_text_seq(&["CONCURRENT"]));
        if !self.match_text_seq(&["ISOLATED", "LOADING"]) {
            self.retreat(index);
            return Ok(None);
        }
        let flags = self.flags;
        let target = self.parse_var_from_options(flags.isolated_loading_options, false)?;
        self.expression(
            Kind::IsolatedLoadingProperty,
            [
                ("no", no),
                ("concurrent", concurrent),
                ("target", target.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_locking
    pub(crate) fn parse_locking(&mut self) -> Res<NodeId> {
        self.reach("_parse_locking");
        let kind = if self.match_(TokenType::TABLE) {
            Some("TABLE")
        } else if self.match_(TokenType::VIEW) {
            Some("VIEW")
        } else if self.match_(TokenType::ROW) {
            Some("ROW")
        } else {
            self.match_text_seq(&["DATABASE"]).then_some("DATABASE")
        };
        let this = match kind {
            Some("DATABASE" | "TABLE" | "VIEW") => self.parse_table_parts(false, false, false)?,
            _ => None,
        };
        let for_or_in = if self.match_(TokenType::FOR) {
            Some("FOR")
        } else {
            self.match_(TokenType::IN).then_some("IN")
        };
        let lock_type = if self.match_text_seq(&["ACCESS"]) {
            Some("ACCESS")
        } else if self.match_texts(&["EXCL", "EXCLUSIVE"]) {
            Some("EXCLUSIVE")
        } else if self.match_text_seq(&["SHARE"]) {
            Some("SHARE")
        } else if self.match_text_seq(&["READ"]) {
            Some("READ")
        } else if self.match_text_seq(&["WRITE"]) {
            Some("WRITE")
        } else {
            self.match_text_seq(&["CHECKSUM"]).then_some("CHECKSUM")
        };
        let override_ = Value::Bool(self.match_text_seq(&["OVERRIDE"]));
        let text = |value: Option<&str>| value.map_or(Value::None, Value::from);
        self.expression(
            Kind::LockingProperty,
            [
                ("this", this.into()),
                ("kind", text(kind)),
                ("for_or_in", text(for_or_in)),
                ("lock_type", text(lock_type)),
                ("override", override_),
            ],
        )
    }

    // py: parser.py::Parser._parse_refresh
    pub fn parse_refresh_base(&mut self) -> Res {
        self.reach("_parse_refresh");
        let start = self.prev().clone();
        let kind = if self.match_text_seq(&["EXTERNAL", "TABLE"]) {
            "EXTERNAL TABLE"
        } else if self.match_(TokenType::TABLE) {
            "TABLE"
        } else if self.match_text_seq(&["MATERIALIZED", "VIEW"]) {
            "MATERIALIZED VIEW"
        } else {
            ""
        };
        let this = self.parse_string()?;
        if kind.is_empty() && !this.is_some_and(|this| self.ast.is(this, Kind::Literal)) {
            return self.parse_as_command(&start).map(Some);
        }
        let this = match this {
            Some(this) => Some(this),
            None => self.parse_table(TableArgs::default())?,
        };
        self.expression(
            Kind::Refresh,
            [("this", this.into()), ("kind", kind.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_partition_bound_spec
    fn parse_partition_bound_spec(&mut self) -> Res<NodeId> {
        self.reach("_parse_partition_bound_spec");
        fn bound(p: &mut Parser) -> Res {
            if p.match_text_seq(&["MINVALUE"]) {
                return p.var_of("MINVALUE").map(Some);
            }
            if p.match_text_seq(&["MAXVALUE"]) {
                return p.var_of("MAXVALUE").map(Some);
            }
            p.parse_bitwise()
        }
        let mut this = Value::None;
        let mut expression = None;
        let mut from = Value::None;
        let mut to = Value::None;
        if self.match_(TokenType::IN) {
            this = self.parse_wrapped_csv(false, |p| p.parse_bitwise())?.into();
        } else if self.match_(TokenType::FROM) {
            from = self.parse_wrapped_csv(false, bound)?.into();
            self.match_text_seq(&["TO"]);
            to = self.parse_wrapped_csv(false, bound)?.into();
        } else if self.match_text_seq(&["WITH", "(", "MODULUS"]) {
            this = self.parse_number()?.into();
            self.match_text_seq(&[",", "REMAINDER"]);
            expression = self.parse_number()?;
            self.match_r_paren(None)?;
        } else {
            self.raise_error("Failed to parse partition bound spec.")?;
        }
        self.expression(
            Kind::PartitionBoundSpec,
            [
                ("this", this),
                ("expression", expression.into()),
                ("from_expressions", from),
                ("to_expressions", to),
            ],
        )
    }

    // py: parser.py::Parser._parse_partitioned_of
    fn parse_partitioned_of(&mut self) -> Res {
        self.reach("_parse_partitioned_of");
        if !self.match_text_seq(&["OF"]) {
            self.retreat(self.index - 1);
            return Ok(None);
        }
        let this = self.parse_table_schema()?;
        let expression = if self.match_(TokenType::DEFAULT) {
            Some(self.var_of("DEFAULT")?)
        } else if self.match_text_seq(&["FOR", "VALUES"]) {
            Some(self.parse_partition_bound_spec()?)
        } else {
            self.raise_error("Expecting either DEFAULT or FOR VALUES clause.")?;
            None
        };
        self.expression(
            Kind::PartitionedOfProperty,
            [("this", this.into()), ("expression", expression.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_partitioned_by
    pub fn parse_partitioned_by_base(&mut self) -> Res<NodeId> {
        self.reach("_parse_partitioned_by");
        self.match_(TokenType::EQ);
        let this = match self.parse_schema(None)? {
            Some(schema) => Some(schema),
            None => {
                let field = self.parse_field(false, None, false)?;
                self.parse_bracket(field)?
            }
        };
        self.node_of(Kind::PartitionedByProperty, this)
    }

    // py: parser.py::Parser._parse_withdata
    fn parse_withdata(&mut self, no: bool) -> Res<NodeId> {
        self.reach("_parse_withdata");
        let statistics: Value = if self.match_text_seq(&["AND", "STATISTICS"]) {
            true.into()
        } else if self.match_text_seq(&["AND", "NO", "STATISTICS"]) {
            false.into()
        } else {
            Value::None
        };
        self.expression(
            Kind::WithDataProperty,
            [("no", no.into()), ("statistics", statistics)],
        )
    }

    // py: parser.py::Parser._parse_create_like
    pub fn parse_create_like(&mut self) -> Res {
        self.reach("_parse_create_like");
        let table = self.parse_table_schema()?;
        let mut options = Vec::new();
        while self.match_texts(&["INCLUDING", "EXCLUDING"]) {
            let this = self.prev_upper();
            let Some(id) = self.parse_id_var_default()? else {
                return Ok(None);
            };
            let value = self.ast.text(id, "this").to_uppercase();
            let value = self.var_of(&value)?;
            options.push(self.expression(
                Kind::Property,
                [("this", this.into()), ("value", value.into())],
            )?);
        }
        self.expression(
            Kind::LikeProperty,
            [("this", table.into()), ("expressions", options.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_returns
    pub fn parse_returns_base(&mut self) -> Res<NodeId> {
        self.reach("_parse_returns");
        let mut null = Value::None;
        let is_table = self.match_(TokenType::TABLE);
        let value = if is_table {
            if self.match_(TokenType::LT) {
                let columns = self.parse_csv(|p| p.parse_struct_types(false))?;
                let schema = self.expression(
                    Kind::Schema,
                    [("this", "TABLE".into()), ("expressions", columns.into())],
                )?;
                if !self.match_(TokenType::GT) {
                    self.raise_error("Expecting >")?;
                }
                Some(schema)
            } else {
                let table = self.var_of("TABLE")?;
                self.parse_schema(Some(table))?
            }
        } else if self.match_text_seq(&["NULL", "ON", "NULL", "INPUT"]) {
            null = true.into();
            None
        } else {
            self.parse_types(false, false, true, false)?
        };
        self.expression(
            Kind::ReturnsProperty,
            [
                ("this", value.into()),
                ("is_table", is_table.into()),
                ("null", null),
            ],
        )
    }

    // py: parser.py::Parser._parse_fallback
    // py: parser.py::Parser._parse_sql_security
    fn parse_sql_security(&mut self) -> Res<NodeId> {
        self.reach("_parse_sql_security");
        let flags = self.flags;
        let this = match self.match_texts(flags.security_property_keywords) {
            true => Value::from(self.prev_upper()),
            false => Value::Bool(false),
        };
        self.node_of(Kind::SqlSecurityProperty, this)
    }

    // py: parser.py::Parser._parse_settings_property
    pub fn parse_settings_property(&mut self) -> Res<NodeId> {
        self.reach("_parse_settings_property");
        let items = self.parse_csv(|p| p.parse_assignment())?;
        self.list_of(Kind::SettingsProperty, items)
    }

    // py: parser.py::Parser._parse_volatile_property
    fn parse_volatile_property(&mut self) -> Res<NodeId> {
        self.reach("_parse_volatile_property");
        let flags = self.flags;
        if self.index >= 2
            && flags
                .pre_volatile_tokens
                .contains(self.token(self.index - 2).token_type)
        {
            return Ok(self.ast.create(Kind::VolatileProperty, []));
        }
        self.stability("VOLATILE")
    }

    // py: parser.py::Parser._parse_retention_period
    fn parse_retention_period(&mut self) -> Res<NodeId> {
        self.reach("_parse_retention_period");
        let number = self.parse_number()?;
        let unit = self.parse_var(true, None, false)?;
        let number = number.map_or_else(String::new, |n| format!("{} ", self.ast.name(n)));
        let unit = unit.map_or("None", |unit| self.ast.name(unit));
        let text = format!("{number}{unit}");
        self.var_of(&text)
    }

    // py: parser.py::Parser._parse_system_versioning_property
    fn parse_system_versioning_property(&mut self, with_: bool) -> Res<NodeId> {
        self.reach("_parse_system_versioning_property");
        self.match_(TokenType::EQ);
        let prop = self.expression(
            Kind::WithSystemVersioningProperty,
            [("on", true.into()), ("with_", with_.into())],
        )?;
        if self.match_text_seq(&["OFF"]) {
            self.ast.set(prop, "on", false);
            return Ok(prop);
        }
        self.match_(TokenType::ON);
        if self.match_(TokenType::L_PAREN) {
            while self.has_curr() && !self.match_(TokenType::R_PAREN) {
                let start = self.index;
                if self.match_text_seq(&["HISTORY_TABLE", "="]) {
                    let table = self.parse_table_parts(false, false, false)?;
                    self.ast.set(prop, "this", Value::from(table));
                } else if self.match_text_seq(&["DATA_CONSISTENCY_CHECK", "="]) {
                    if self.advance_any(false) {
                        let check = self.prev_upper();
                        self.ast.set(prop, "data_consistency", check);
                    }
                } else if self.match_text_seq(&["HISTORY_RETENTION_PERIOD", "="]) {
                    let period = self.parse_retention_period()?;
                    self.ast.set(prop, "retention_period", period);
                }
                self.match_(TokenType::COMMA);
                // sqlglot loops forever here
                if self.index == start {
                    self.raise_error("Unsupported option")?;
                    break;
                }
            }
        }
        Ok(prop)
    }

    // py: parser.py::Parser._parse_data_deletion_property
    fn parse_data_deletion_property(&mut self) -> Res<NodeId> {
        self.reach("_parse_data_deletion_property");
        self.match_(TokenType::EQ);
        let on = self.match_text_seq(&["ON"]) || !self.match_text_seq(&["OFF"]);
        let prop = self.expression(Kind::DataDeletionProperty, [("on", on.into())])?;
        if self.match_(TokenType::L_PAREN) {
            while self.has_curr() && !self.match_(TokenType::R_PAREN) {
                let start = self.index;
                if self.match_text_seq(&["FILTER_COLUMN", "="]) {
                    let column = self.parse_column()?;
                    self.ast.set(prop, "filter_column", Value::from(column));
                } else if self.match_text_seq(&["RETENTION_PERIOD", "="]) {
                    let period = self.parse_retention_period()?;
                    self.ast.set(prop, "retention_period", period);
                }
                self.match_(TokenType::COMMA);
                // sqlglot loops forever here
                if self.index == start {
                    self.raise_error("Unsupported option")?;
                    break;
                }
            }
        }
        Ok(prop)
    }

    // py: parser.py::Parser._parse_distributed_property
    fn parse_distributed_property(&mut self) -> Res<NodeId> {
        self.reach("_parse_distributed_property");
        let mut kind = "HASH";
        let mut expressions = Value::None;
        if self.match_text_seq(&["BY", "HASH"]) {
            expressions = self
                .parse_wrapped_csv(false, |p| p.parse_id_var_default())?
                .into();
        } else if self.match_text_seq(&["BY", "RANDOM"]) {
            kind = "RANDOM";
        }
        // Without the BUCKETS keyword the number of buckets is AUTO
        let buckets = match self.match_text_seq(&["BUCKETS"]) && !self.match_text_seq(&["AUTO"]) {
            true => self.parse_number()?,
            false => None,
        };
        let order = self.parse_order(None, false, true)?;
        self.expression(
            Kind::DistributedByProperty,
            [
                ("expressions", expressions),
                ("kind", kind.into()),
                ("buckets", buckets.into()),
                ("order", order.into()),
            ],
        )
    }

    // py: parser.py::Parser._parse_mergeblockratio
    fn parse_mergeblockratio(&mut self, args: &PropertyArgs) -> Res<NodeId> {
        self.reach("_parse_mergeblockratio");
        if self.match_(TokenType::EQ) {
            let this = self.parse_number()?;
            let percent = Value::Bool(self.match_(TokenType::PERCENT));
            return self.expression(
                Kind::MergeBlockRatioProperty,
                [("this", this.into()), ("percent", percent)],
            );
        }
        let or_false = |value: Value| match value {
            Value::None => Value::Bool(false),
            value => value,
        };
        self.expression(
            Kind::MergeBlockRatioProperty,
            [
                ("no", or_false(args.get("no"))),
                ("default", or_false(args.get("default"))),
            ],
        )
    }

    // py: parser.py::Parser._parse_with_property
    pub(crate) fn parse_with_property_base(&mut self) -> Res<Vec<NodeId>> {
        self.reach("_parse_with_property");
        let flags = self.flags;
        if self.match_text_seq(&["(", "SYSTEM_VERSIONING"]) {
            let prop = self.parse_system_versioning_property(true)?;
            self.match_r_paren(None)?;
            return Ok(vec![prop]);
        }
        if self.peek(TokenType::L_PAREN) {
            return self.parse_wrapped_properties();
        }
        if self.match_text_seq(&["JOURNAL"]) {
            self.match_(TokenType::TABLE);
            self.match_(TokenType::EQ);
            let table = self.parse_table_parts(false, false, false)?;
            return Ok(vec![self.node_of(Kind::WithJournalTableProperty, table)?]);
        }
        if self.match_texts(flags.view_attributes) {
            let this = self.prev_upper();
            return Ok(vec![self.node_of(Kind::ViewAttributeProperty, this)?]);
        }
        if self.match_text_seq(&["DATA"]) {
            return Ok(vec![self.parse_withdata(false)?]);
        }
        if self.match_text_seq(&["NO", "DATA"]) {
            return Ok(vec![self.parse_withdata(true)?]);
        }
        if self.peek(TokenType::SERDE_PROPERTIES) {
            return Ok(self.parse_serde_properties(true)?.into_iter().collect());
        }
        if self.match_(TokenType::SCHEMA) {
            let this = self.parse_var_from_options(flags.schema_binding_options, true)?;
            return Ok(vec![self.node_of(Kind::WithSchemaBindingProperty, this)?]);
        }
        let upper = self.curr_upper();
        if self.peek_texts(&[upper.as_str()])
            && flags.procedure_options.iter().any(|(key, _)| *key == upper)
        {
            let options = self.parse_csv(|p| p.parse_procedure_option())?;
            return Ok(vec![self.list_of(Kind::WithProcedureOptions, options)?]);
        }
        if !self.has_next() {
            return Ok(Vec::new());
        }
        Ok(self.parse_withisolatedloading()?.into_iter().collect())
    }

    // py: parser.py::Parser._parse_procedure_option
    fn parse_procedure_option(&mut self) -> Res {
        self.reach("_parse_procedure_option");
        let flags = self.flags;
        if self.match_text_seq(&["EXECUTE", "AS"]) {
            let this = match self.parse_var_from_options(flags.execute_as_options, false)? {
                Some(option) => Some(option),
                None => self.parse_string()?,
            };
            return self.node_of(Kind::ExecuteAsProperty, this).map(Some);
        }
        self.parse_var_from_options(flags.procedure_options, true)
    }

    // py: parser.py::Parser._parse_definer
    fn parse_definer_base(&mut self) -> Res {
        self.reach("_parse_definer");
        self.match_(TokenType::EQ);
        let user = self.parse_id_var_default()?;
        self.match_(TokenType::PARAMETER);
        let host = match self.parse_id_var_default()? {
            Some(host) => Some(base_sql(self, host)?),
            None => self.match_(TokenType::MOD).then(|| self.prev_text()),
        };
        let (Some(user), Some(host)) = (user, host) else {
            return Ok(None);
        };
        // an f-string prints both identifiers as base SQL, quotes included
        let user = base_sql(self, user)?;
        let this = format!("{user}@{host}");
        Ok(Some(
            self.ast
                .create(Kind::DefinerProperty, [("this", this.into())]),
        ))
    }

    // py: parser.py::Parser._parse_serde_properties
    fn parse_serde_properties(&mut self, with_: bool) -> Res {
        self.reach("_parse_serde_properties");
        let index = self.index;
        let with_ = match with_ {
            true => Value::Bool(true),
            false => Value::Bool(self.match_text_seq(&["WITH"])),
        };
        if !self.match_(TokenType::SERDE_PROPERTIES) {
            self.retreat(index);
            return Ok(None);
        }
        let expressions = self.parse_wrapped_properties()?;
        self.expression(
            Kind::SerdeProperties,
            [("expressions", expressions.into()), ("with_", with_)],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_row_format
    pub fn parse_row_format(&mut self, match_row: bool) -> Res {
        self.reach("_parse_row_format");
        if match_row && !self.match_pair(TokenType::ROW, TokenType::FORMAT) {
            return Ok(None);
        }
        if self.match_text_seq(&["SERDE"]) {
            let this = self.parse_string()?;
            let serde = self.parse_serde_properties(false)?;
            return self
                .expression(
                    Kind::RowFormatSerdeProperty,
                    [("this", this.into()), ("serde_properties", serde.into())],
                )
                .map(Some);
        }
        self.match_text_seq(&["DELIMITED"]);

        let mut args = Vec::new();
        let clauses: [(&'static str, &[&str]); 6] = [
            ("fields", &["FIELDS", "TERMINATED", "BY"]),
            ("escaped", &["ESCAPED", "BY"]),
            (
                "collection_items",
                &["COLLECTION", "ITEMS", "TERMINATED", "BY"],
            ),
            ("map_keys", &["MAP", "KEYS", "TERMINATED", "BY"]),
            ("lines", &["LINES", "TERMINATED", "BY"]),
            ("null", &["NULL", "DEFINED", "AS"]),
        ];
        let mut fields = false;
        for (name, words) in clauses {
            // ESCAPED BY only follows FIELDS TERMINATED BY
            if name == "escaped" && !fields {
                continue;
            }
            if self.match_text_seq(words) {
                fields |= name == "fields";
                args.push((name, Value::from(self.parse_string()?)));
            }
        }
        self.expression_from(Kind::RowFormatDelimitedProperty, args)
            .map(Some)
    }

    // py: parser.py::Parser._parse_dict_property
    fn parse_dict_property(&mut self, this: &str) -> Res<NodeId> {
        self.reach("_parse_dict_property");
        let mut settings = Vec::new();
        self.match_l_paren(None)?;
        let kind = self.parse_id_var_default()?;
        if self.match_(TokenType::L_PAREN) {
            loop {
                let key = self.parse_id_var_default()?;
                let value = match self.parse_function(false, true, false)? {
                    Some(value) => Some(value),
                    None => self.parse_primary_or_var()?,
                };
                if key.is_none() && value.is_none() {
                    break;
                }
                settings.push(self.expression(
                    Kind::DictSubProperty,
                    [("this", key.into()), ("value", value.into())],
                )?);
            }
            self.match_(TokenType::R_PAREN);
        }
        self.match_r_paren(None)?;
        let kind = kind.map_or(Value::None, |kind| self.ast.get(kind, "this").clone());
        self.expression(
            Kind::DictProperty,
            [
                ("this", this.into()),
                ("kind", kind),
                ("settings", settings.into()),
            ],
        )
    }

    // py: parser.py::Parser._parse_dict_range
    fn parse_dict_range(&mut self, this: &str) -> Res<NodeId> {
        self.reach("_parse_dict_range");
        fn bound(p: &mut Parser) -> Res {
            match p.parse_var(false, None, false)? {
                Some(var) => Ok(Some(var)),
                None => p.parse_primary(),
            }
        }
        self.match_l_paren(None)?;
        let (min, max) = if self.match_text_seq(&["MIN"]) {
            let min = bound(self)?;
            self.match_text_seq(&["MAX"]);
            (min, bound(self)?)
        } else {
            let max = bound(self)?;
            (Some(self.ast.literal_number("0")), max)
        };
        self.match_r_paren(None)?;
        self.expression(
            Kind::DictRange,
            [
                ("this", this.into()),
                ("min", min.into()),
                ("max", max.into()),
            ],
        )
    }

    // py: parser.py::Parser._parse_ttl
    fn parse_ttl(&mut self) -> Res<NodeId> {
        self.reach("_parse_ttl");
        fn action(p: &mut Parser) -> Res {
            let this = p.parse_bitwise()?;
            let (name, value): (&'static str, Value) = if p.match_text_seq(&["DELETE"]) {
                ("delete", true.into())
            } else if p.match_text_seq(&["RECOMPRESS"]) {
                ("recompress", p.parse_bitwise()?.into())
            } else if p.match_text_seq(&["TO", "DISK"]) {
                ("to_disk", p.parse_string()?.into())
            } else if p.match_text_seq(&["TO", "VOLUME"]) {
                ("to_volume", p.parse_string()?.into())
            } else {
                return Ok(this);
            };
            p.expression(
                Kind::MergeTreeTTLAction,
                [("this", this.into()), (name, value)],
            )
            .map(Some)
        }
        let expressions = self.parse_csv(action)?;
        let where_ = self.parse_where(false)?;
        let group = self.parse_group()?;
        let aggregates = if group.is_some() && self.match_(TokenType::SET) {
            self.parse_csv(|p| p.parse_set_item())?.into()
        } else {
            Value::None
        };
        self.expression(
            Kind::MergeTreeTTL,
            [
                ("expressions", expressions.into()),
                ("where", where_.into()),
                ("group", group.into()),
                ("aggregates", aggregates),
            ],
        )
    }

    // py: parser.py::Parser._parse_constraint
    pub fn parse_constraint_base(&mut self) -> Res {
        self.reach("_parse_constraint");
        let flags = self.flags;
        if !self.match_(TokenType::CONSTRAINT) || self.peek_texts(flags.reserved_constraint_kinds) {
            return self.parse_unnamed_constraint(Some(flags.schema_unnamed_constraints));
        }
        let name = self.parse_id_var_default()?;
        let mut constraints = Vec::new();
        loop {
            let constraint = match self.parse_unnamed_constraint(None)? {
                Some(constraint) => Some(constraint),
                None => self.parse_function(false, true, false)?,
            };
            let Some(constraint) = constraint else { break };
            constraints.push(constraint);
        }
        self.expression(
            Kind::Constraint,
            [("this", name.into()), ("expressions", constraints.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_unnamed_constraint
    fn parse_unnamed_constraint(&mut self, constraints: Option<&[&str]>) -> Res {
        self.reach("_parse_unnamed_constraint");
        let index = self.index;
        let key = self.curr_upper();
        let known = !matches!(
            self.class
                .entry(|flags| flags.constraint_parsers, key.as_str()),
            None | Some(Entry::Null)
        );
        let listed = match constraints {
            Some(constraints) => constraints.contains(&key.as_str()),
            None => known,
        };
        if self.peek(TokenType::IDENTIFIER) || !listed || !self.match_texts(&[key.as_str()]) {
            return Ok(None);
        }
        if !known {
            self.raise_error(&format!("No parser found for schema constraint {key}."))?;
        }
        let result = self.run_constraint(&key)?;
        if result.is_none() {
            self.retreat(index);
        }
        Ok(result)
    }

    /// `self.CONSTRAINT_PARSERS[name](self)`, after the keyword.
    pub(crate) fn run_constraint(&mut self, name: &str) -> Res {
        let entry = self.class.entry(|flags| flags.constraint_parsers, name);
        if let Some(Entry::Ported(ParserClass::Root)) = entry {
            return self.root_constraint(name);
        }
        let parse = self.parser_entry(entry, Table::Constraint, Key::Str(name))?;
        parse.map_or(Ok(None), |parse| parse(self))
    }

    // py: parser.py::Parser.CONSTRAINT_PARSERS
    fn root_constraint(&mut self, name: &str) -> Res {
        let node = match name {
            "AUTOINCREMENT" | "AUTO_INCREMENT" | "IDENTITY" => self.parse_auto_increment()?,
            "CASESPECIFIC" => {
                self.expression(Kind::CaseSpecificColumnConstraint, [("not_", false.into())])?
            }
            "CHECK" => return self.parse_check_constraint(),
            "COLLATE" => {
                let this = match self.parse_identifier()? {
                    Some(this) => Some(this),
                    None => self.parse_column()?,
                };
                self.node_of(Kind::CollateColumnConstraint, this)?
            }
            "COMMENT" => {
                let this = self.parse_string()?;
                self.node_of(Kind::CommentColumnConstraint, this)?
            }
            "COMPRESS" => {
                let this: Value = match self.peek(TokenType::L_PAREN) {
                    true => self.parse_wrapped_csv(false, |p| p.parse_bitwise())?.into(),
                    false => self.parse_bitwise()?.into(),
                };
                self.node_of(Kind::CompressColumnConstraint, this)?
            }
            "CLUSTERED" | "NONCLUSTERED" => {
                let columns = self.parse_wrapped_csv(false, |p| p.parse_ordered())?;
                let kind = match name {
                    "CLUSTERED" => Kind::ClusteredColumnConstraint,
                    _ => Kind::NonClusteredColumnConstraint,
                };
                self.node_of(kind, columns)?
            }
            "DEFAULT" => {
                let this = self.parse_bitwise()?;
                self.node_of(Kind::DefaultColumnConstraint, this)?
            }
            "ENCODE" => {
                let this = self.parse_var(false, None, false)?;
                self.node_of(Kind::EncodeColumnConstraint, this)?
            }
            "EPHEMERAL" => {
                let this = self.parse_bitwise()?;
                self.node_of(Kind::EphemeralColumnConstraint, this)?
            }
            "EXCLUDE" => {
                let this = self.parse_index_params()?;
                self.node_of(Kind::ExcludeColumnConstraint, this)?
            }
            "FOREIGN KEY" => self.parse_foreign_key()?,
            "FORMAT" => {
                let this = self.parse_var_or_string(false)?;
                self.node_of(Kind::DateFormatColumnConstraint, this)?
            }
            "GENERATED" => self.parse_generated_as_identity()?,
            "INLINE" => {
                self.match_text_seq(&["LENGTH"]);
                let this = self.parse_bitwise()?;
                self.node_of(Kind::InlineLengthColumnConstraint, this)?
            }
            "LIKE" => return self.parse_create_like(),
            "NOT" => return self.parse_not_constraint(),
            "NULL" => {
                self.expression(Kind::NotNullColumnConstraint, [("allow_null", true.into())])?
            }
            "ON" => {
                if self.match_(TokenType::UPDATE) {
                    let this = self.parse_function(false, true, false)?;
                    self.node_of(Kind::OnUpdateColumnConstraint, this)?
                } else {
                    let this = self.parse_id_var_default()?;
                    self.node_of(Kind::OnProperty, this)?
                }
            }
            "PATH" => {
                let this = self.parse_string()?;
                self.node_of(Kind::PathColumnConstraint, this)?
            }
            "PERIOD" => return self.parse_period_for_system_time(),
            "PRIMARY KEY" => self.parse_primary_key(false, false, false)?,
            "REFERENCES" => return self.parse_references(false),
            "TITLE" => {
                let this = self.parse_var_or_string(false)?;
                self.node_of(Kind::TitleColumnConstraint, this)?
            }
            "TTL" => {
                let this = self.parse_bitwise()?;
                self.list_of(Kind::MergeTreeTTL, this.into_iter().collect())?
            }
            "UNIQUE" => self.parse_unique()?,
            "UPPERCASE" => self.expression(Kind::UppercaseColumnConstraint, [])?,
            "WITH" => {
                let properties = self.parse_wrapped_properties()?;
                self.list_of(Kind::Properties, properties)?
            }
            "BUCKET" => return self.parse_partitioned_by_bucket_or_truncate(),
            _ => {
                listed("CONSTRAINT_PARSERS", name, name == "TRUNCATE")?;
                return self.parse_partitioned_by_bucket_or_truncate();
            }
        };
        Ok(Some(node))
    }

    // py: parser.py::Parser._parse_partitioned_by_bucket_or_truncate
    fn parse_partitioned_by_bucket_or_truncate(&mut self) -> Res {
        self.reach("_parse_partitioned_by_bucket_or_truncate");
        if !self.peek(TokenType::L_PAREN) {
            // Without parentheses the keyword is an identifier
            self.retreat(self.index - 1);
            return Ok(None);
        }
        let kind = match self.prev_upper() == "BUCKET" {
            true => Kind::PartitionedByBucket,
            false => Kind::PartitionByTruncate,
        };
        let args = self.parse_wrapped_csv(false, |p| match p.parse_primary()? {
            Some(primary) => Ok(Some(primary)),
            None => p.parse_column(),
        })?;
        let (mut this, mut expression) = (args.first().copied(), args.get(1).copied());
        // Hive writes the number first, Trino the column
        if this.is_some_and(|this| self.ast.is(this, Kind::Literal)) {
            std::mem::swap(&mut this, &mut expression);
        }
        self.expression(
            kind,
            [("this", this.into()), ("expression", expression.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_auto_increment
    fn parse_auto_increment(&mut self) -> Res<NodeId> {
        self.reach("_parse_auto_increment");
        let (mut start, mut increment, mut order) = (None, None, None);
        if self.peek(TokenType::L_PAREN) {
            let args = self.parse_wrapped_csv(false, |p| p.parse_bitwise())?;
            start = args.first().copied();
            increment = args.get(1).copied();
        }
        loop {
            if self.match_text_seq(&["START"]) {
                start = self.parse_bitwise()?;
            } else if self.match_text_seq(&["INCREMENT"]) {
                increment = self.parse_bitwise()?;
            } else if self.match_text_seq(&["ORDER"]) {
                order = Some(true);
            } else if self.match_text_seq(&["NOORDER"]) {
                order = Some(false);
            } else {
                break;
            }
        }
        if start.is_some() || increment.is_some() || order.is_some() {
            return Ok(self.ast.create(
                Kind::GeneratedAsIdentityColumnConstraint,
                [
                    ("start", start.into()),
                    ("increment", increment.into()),
                    ("this", false.into()),
                    ("order", order.map_or(Value::None, Value::Bool)),
                ],
            ));
        }
        Ok(self.ast.create(Kind::AutoIncrementColumnConstraint, []))
    }

    // py: parser.py::Parser._parse_check_constraint
    fn parse_check_constraint_base(&mut self) -> Res {
        self.reach("_parse_check_constraint");
        if !self.peek(TokenType::L_PAREN) {
            return Ok(None);
        }
        let this = self.parse_wrapped(false, |p| p.parse_assignment())?;
        let enforced = Value::Bool(self.match_text_seq(&["ENFORCED"]));
        self.expression(
            Kind::CheckColumnConstraint,
            [("this", this.into()), ("enforced", enforced)],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_generated_as_identity
    pub fn parse_generated_as_identity_base(&mut self) -> Res<NodeId> {
        self.reach("_parse_generated_as_identity");
        let this = if self.match_text_seq(&["BY", "DEFAULT"]) {
            let on_null = self.match_pair(TokenType::ON, TokenType::NULL);
            self.expression(
                Kind::GeneratedAsIdentityColumnConstraint,
                [("this", false.into()), ("on_null", on_null.into())],
            )?
        } else {
            self.match_text_seq(&["ALWAYS"]);
            self.node_of(Kind::GeneratedAsIdentityColumnConstraint, true)?
        };
        self.match_(TokenType::ALIAS);
        if self.match_text_seq(&["ROW"]) {
            let start = self.match_text_seq(&["START"]);
            if !start {
                self.match_(TokenType::END);
            }
            let hidden = Value::Bool(self.match_text_seq(&["HIDDEN"]));
            return self.expression(
                Kind::GeneratedAsRowColumnConstraint,
                [("start", Value::Bool(start)), ("hidden", hidden)],
            );
        }
        let identity = self.match_text_seq(&["IDENTITY"]);
        if self.match_(TokenType::L_PAREN) {
            let options: [(&str, &[&str]); 4] = [
                ("start", &["START", "WITH"]),
                ("increment", &["INCREMENT", "BY"]),
                ("minvalue", &["MINVALUE"]),
                ("maxvalue", &["MAXVALUE"]),
            ];
            for (name, words) in options {
                if self.match_text_seq(words) {
                    let value = Value::from(self.parse_bitwise()?);
                    self.set_named(this, name, value);
                }
            }
            if self.match_text_seq(&["CYCLE"]) {
                self.ast.set(this, "cycle", true);
            } else if self.match_text_seq(&["NO", "CYCLE"]) {
                self.ast.set(this, "cycle", false);
            }
            if !identity {
                let expression = Value::from(self.parse_disjunction()?);
                self.ast.set(this, "expression", expression);
            } else if !self.ast.get(this, "start").truthy() && self.peek(TokenType::NUMBER) {
                let args = self.parse_csv(|p| p.parse_bitwise())?;
                self.set_named(this, "start", Value::from(args.first().copied()));
                self.set_named(this, "increment", Value::from(args.get(1).copied()));
            }
            self.match_r_paren(None)?;
        }
        Ok(this)
    }

    fn set_named(&mut self, id: NodeId, name: &str, value: Value) {
        let info = self.ast[id].kind.info();
        if let Some((key, _)) = info.arg_types.iter().find(|(key, _)| *key == name) {
            self.ast.set(id, key, value);
        }
    }

    // py: parser.py::Parser._parse_ddl_on_conflict
    pub(crate) fn parse_ddl_on_conflict_base(&mut self) -> Res {
        self.reach("_parse_ddl_on_conflict");
        self.parse_on_conflict()
    }

    // py: parser.py::Parser._parse_not_constraint
    fn parse_not_constraint(&mut self) -> Res {
        self.reach("_parse_not_constraint");
        if self.match_text_seq(&["NULL"]) {
            let on_conflict = self.parse_ddl_on_conflict()?;
            return self
                .expression(
                    Kind::NotNullColumnConstraint,
                    [("on_conflict", on_conflict.into())],
                )
                .map(Some);
        }
        if self.match_text_seq(&["CASESPECIFIC"]) {
            return self
                .expression(Kind::CaseSpecificColumnConstraint, [("not_", true.into())])
                .map(Some);
        }
        if self.match_text_seq(&["FOR", "REPLICATION"]) {
            return self
                .expression(Kind::NotForReplicationColumnConstraint, [])
                .map(Some);
        }
        self.retreat(self.index - 1);
        Ok(None)
    }

    // py: parser.py::Parser._parse_unique_key
    pub(crate) fn parse_unique_key(&mut self) -> Res {
        self.reach("_parse_unique_key");
        let upper = self.curr_upper();
        if self.has_curr()
            && self.curr_type() != TokenType::IDENTIFIER
            && self
                .class
                .entry(|flags| flags.constraint_parsers, upper.as_str())
                .is_some()
        {
            return Ok(None);
        }
        let flags = self.flags;
        self.parse_id_var(false, Some(flags.id_var_tokens))
    }

    // py: parser.py::Parser._parse_unique
    pub fn parse_unique_base(&mut self) -> Res<NodeId> {
        self.reach("_parse_unique");
        self.match_texts(&["KEY", "INDEX"]);
        let nulls = Value::Bool(self.match_text_seq(&["NULLS", "NOT", "DISTINCT"]));
        let key = self.parse_unique_key()?;
        let this = self.parse_schema(key)?;
        let index_type = match self.match_(TokenType::USING) && self.advance_any(false) {
            true => Value::from(self.prev_text()),
            false => Value::Bool(false),
        };
        let on_conflict = self.parse_ddl_on_conflict()?;
        let options = self.parse_key_constraint_options()?;
        self.expression(
            Kind::UniqueColumnConstraint,
            [
                ("nulls", nulls),
                ("this", this.into()),
                ("index_type", index_type),
                ("on_conflict", on_conflict.into()),
                ("options", options),
            ],
        )
    }

    // py: parser.py::Parser._parse_key_constraint_options
    pub(crate) fn parse_key_constraint_options(&mut self) -> Res<Value> {
        self.reach("_parse_key_constraint_options");
        let flags = self.flags;
        let mut options = Vec::new();
        while self.has_curr() {
            if self.match_(TokenType::ON) {
                let on = match self.advance_any(false) {
                    true => self.prev_text(),
                    false => "None".to_owned(),
                };
                let action = if self.match_text_seq(&["NO", "ACTION"]) {
                    "NO ACTION"
                } else if self.match_text_seq(&["CASCADE"]) {
                    "CASCADE"
                } else if self.match_text_seq(&["RESTRICT"]) {
                    "RESTRICT"
                } else if self.match_pair(TokenType::SET, TokenType::NULL) {
                    "SET NULL"
                } else if self.match_pair(TokenType::SET, TokenType::DEFAULT) {
                    "SET DEFAULT"
                } else {
                    self.raise_error("Invalid key constraint")?;
                    "None"
                };
                options.push(Value::from(format!("ON {on} {action}")));
            } else {
                let Some(var) = self.parse_var_from_options(flags.key_constraint_options, false)?
                else {
                    break;
                };
                options.push(Value::from(self.ast.name(var).to_owned()));
            }
        }
        Ok(Value::List(options))
    }

    // py: parser.py::Parser._parse_references
    fn parse_references(&mut self, match_: bool) -> Res {
        self.reach("_parse_references");
        if match_ && !self.match_(TokenType::REFERENCES) {
            return Ok(None);
        }
        let this = self.parse_table_schema()?;
        let options = self.parse_key_constraint_options()?;
        self.expression(
            Kind::Reference,
            [
                ("this", this.into()),
                ("expressions", Value::None),
                ("options", options),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_foreign_key
    pub fn parse_foreign_key_base(&mut self) -> Res<NodeId> {
        self.reach("_parse_foreign_key");
        let expressions = match self.peek(TokenType::REFERENCES) {
            false => self.parse_wrapped_id_vars(false)?.into(),
            true => Value::None,
        };
        let reference = self.parse_references(true)?;
        // py: `on_options`, in insertion order
        let mut on_options: Vec<(&str, Value)> = Vec::new();
        while self.match_(TokenType::ON) {
            if !self.match_any(&[TokenType::DELETE, TokenType::UPDATE]) {
                self.raise_error("Expected DELETE or UPDATE")?;
            }
            // without DELETE or UPDATE the previous token is the ON itself
            let kind = match self.prev_type() {
                TokenType::DELETE => "delete",
                TokenType::UPDATE => "update",
                _ => "on",
            };
            let action = if self.match_text_seq(&["NO", "ACTION"]) {
                "NO ACTION".to_owned()
            } else if self.match_(TokenType::SET) {
                self.match_any(&[TokenType::NULL, TokenType::DEFAULT]);
                format!("SET {}", self.prev_upper())
            } else {
                self.advance();
                self.prev_upper()
            };
            match on_options.iter_mut().find(|(key, _)| *key == kind) {
                Some(slot) => slot.1 = action.into(),
                None => on_options.push((kind, action.into())),
            }
        }
        let options = self.parse_key_constraint_options()?;
        let mut args = vec![
            ("expressions", expressions),
            ("reference", reference.into()),
            ("options", options),
        ];
        args.extend(on_options);
        let node = self.ast.create(Kind::ForeignKey, args);
        self.finish(node, Vec::new())
    }

    // py: parser.py::Parser._parse_period_for_system_time
    fn parse_period_for_system_time(&mut self) -> Res {
        self.reach("_parse_period_for_system_time");
        if !self.match_text_seq(&["FOR", "SYSTEM_TIME"]) {
            self.retreat(self.index - 1);
            return Ok(None);
        }
        let ids = self.parse_wrapped_id_vars(false)?;
        self.expression(
            Kind::PeriodForSystemTimeConstraint,
            [
                ("this", ids.first().copied().into()),
                ("expression", ids.get(1).copied().into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_primary_key_part
    pub fn parse_primary_key_part_base(&mut self) -> Res {
        self.reach("_parse_primary_key_part");
        self.parse_field(false, None, false)
    }

    // py: parser.py::Parser._parse_primary_key
    pub fn parse_primary_key_base(
        &mut self,
        wrapped_optional: bool,
        in_props: bool,
        named_primary_key: bool,
    ) -> Res<NodeId> {
        self.reach("_parse_primary_key");
        let desc = match self.match_any(&[TokenType::ASC, TokenType::DESC]) {
            true => Value::Bool(self.prev_type() == TokenType::DESC),
            false => Value::None,
        };
        let mut this = None;
        let upper = self.curr_upper();
        if named_primary_key
            && self
                .class
                .entry(|flags| flags.constraint_parsers, upper.as_str())
                .is_none()
            && self.next_type() == TokenType::L_PAREN
        {
            this = self.parse_id_var_default()?;
        }
        if !in_props && !self.peek(TokenType::L_PAREN) {
            let on_conflict = self.parse_ddl_on_conflict()?;
            let options = self.parse_key_constraint_options()?;
            return self.expression(
                Kind::PrimaryKeyColumnConstraint,
                [
                    ("desc", desc),
                    ("on_conflict", on_conflict.into()),
                    ("options", options),
                ],
            );
        }
        let expressions =
            self.parse_wrapped_csv(wrapped_optional, |p| p.parse_primary_key_part())?;
        let include = self.parse_index_params()?;
        let options = self.parse_key_constraint_options()?;
        self.expression(
            Kind::PrimaryKey,
            [
                ("this", this.into()),
                ("expressions", expressions.into()),
                ("include", include.into()),
                ("options", options),
            ],
        )
    }

    // py: parser.py::Parser._parse_alter
    pub fn parse_alter_base(&mut self) -> Res {
        self.reach("_parse_alter");
        let start = self.prev().clone();
        let flags = self.flags;
        let iceberg = self.match_text_seq(&["ICEBERG"]);
        if !self.match_set(&flags.alterables) {
            return self.parse_as_command(&start).map(Some);
        }
        let alter_token = self.prev().clone();
        if iceberg && alter_token.token_type != TokenType::TABLE {
            return self.parse_as_command(&start).map(Some);
        }
        let exists = Value::Bool(self.parse_exists(false));
        let only = Value::Bool(self.match_text_seq(&["ONLY"]));

        let mut this = None;
        let mut check = Value::None;
        let mut cluster = None;
        let parser = if alter_token.token_type == TokenType::SESSION {
            let name = alter_token.text.to_uppercase();
            self.alter_entry(&name).map(|_| name)
        } else {
            this = self.parse_table(TableArgs {
                schema: true,
                parse_partition: flags.alter_table_partitions,
                consume_pipe: false,
                ..Default::default()
            })?;
            check = Value::Bool(self.match_text_seq(&["WITH", "CHECK"]));
            if self.match_(TokenType::ON) {
                cluster = self.parse_on_property()?;
            }
            self.match_alter_parser()
        };

        let mut options = Vec::new();
        if parser.is_none()
            && alter_token.token_type == TokenType::TABLE
            && !flags.alter_table_requires_action
        {
            // Table options may precede the actions, e.g. MySQL's ENGINE=InnoDB, ADD COLUMN a INT
            options = self.try_parse_properties()?;
        }

        let mut actions = match &parser {
            Some(name) => self.run_alter(name)?,
            None => Vec::new(),
        };
        if !actions.is_empty() || !options.is_empty() {
            // Actions of different kinds and table options may alternate. The comma before an
            // item may have already been consumed by the previous parser
            while flags.alter_table_mixed_actions
                && (self.match_(TokenType::COMMA) || self.prev_type() == TokenType::COMMA)
            {
                let name = match self.peek_property_name() {
                    true => None,
                    false => self.match_alter_parser(),
                };
                if let Some(name) = name {
                    let parsed = self.try_parse(
                        false,
                        |found: &Vec<NodeId>| !found.is_empty(),
                        |p| p.run_alter(&name),
                    )?;
                    if parsed.is_empty()
                        || parsed
                            .iter()
                            .any(|action| self.ast.is(*action, Kind::Command))
                    {
                        return self.parse_as_command(&start).map(Some);
                    }
                    actions.extend(parsed);
                } else {
                    let found = self.try_parse_properties()?;
                    if found.is_empty() {
                        break;
                    }
                    options.extend(found);
                }
            }

            let not_valid = Value::Bool(self.match_text_seq(&["NOT", "VALID"]));
            options.extend(self.try_parse_properties()?);
            let cascade = match self.dialect.alter_table_supports_cascade {
                true => Value::Bool(self.match_text_seq(&["CASCADE"])),
                false => false.into(),
            };
            if !self.has_curr() {
                let kind = alter_token.text.to_uppercase();
                return self
                    .expression(
                        Kind::Alter,
                        [
                            ("this", this.into()),
                            ("kind", kind.into()),
                            ("exists", exists),
                            ("actions", actions.into()),
                            ("only", only),
                            ("options", options.into()),
                            ("cluster", cluster.into()),
                            ("not_valid", not_valid),
                            ("check", check),
                            ("cascade", cascade),
                            ("iceberg", Value::Bool(iceberg)),
                        ],
                    )
                    .map(Some);
            }
        }
        self.parse_as_command(&start).map(Some)
    }

    fn try_parse_properties(&mut self) -> Res<Vec<NodeId>> {
        let found = self.try_parse(false, Option::is_some, |p| p.parse_properties(false))?;
        Ok(found.map_or_else(Vec::new, |found| self.node_list(found, "expressions")))
    }

    fn alter_entry(&self, name: &str) -> Option<Entry<ParserClass>> {
        self.class
            .entry(|flags| flags.alter_parsers, name)
            .filter(|entry| !matches!(entry, Entry::Null))
    }

    /// `self._match_texts(self.ALTER_PARSERS)`, giving the matched keyword.
    fn match_alter_parser(&mut self) -> Option<String> {
        let name = self.curr_upper();
        if self.alter_entry(&name).is_none() || !self.match_texts(&[name.as_str()]) {
            return None;
        }
        Some(name)
    }

    /// `ensure_list(self.ALTER_PARSERS[name](self))`.
    // py: parser.py::Parser.ALTER_PARSERS
    fn run_alter(&mut self, name: &str) -> Res<Vec<NodeId>> {
        let entry = self.alter_entry(name);
        // Snowflake's `ALTER` and `MODIFY` answer with a list, which `ParseFn` cannot.
        if matches!(entry, Some(Entry::Ported(ParserClass::Snowflake)))
            && matches!(name, "ALTER" | "MODIFY")
        {
            return self.parse_wrapped_csv(true, Self::parse_alter_table_alter);
        }
        if !matches!(entry, Some(Entry::Ported(ParserClass::Root))) {
            let parse = self.parser_entry(entry, Table::Alter, Key::Str(name))?;
            let found = parse.map_or(Ok(None), |parse| parse(self))?;
            return Ok(found.into_iter().collect());
        }
        let one = match name {
            "ADD" => return self.parse_alter_table_add(),
            "DROP" => return self.parse_alter_table_drop(),
            "AS" => self.parse_select(SelectArgs::default())?,
            "ALTER" => self.parse_alter_table_alter()?,
            "CLUSTER BY" => Some(self.parse_cluster_property()?),
            "DELETE" => {
                let where_ = self.parse_where(false)?;
                Some(self.expression(Kind::Delete, [("where", where_.into())])?)
            }
            "RENAME" => self.parse_alter_table_rename()?,
            "SET" => Some(self.parse_alter_table_set()?),
            _ => {
                listed("ALTER_PARSERS", name, name == "SWAP")?;
                let matched = self.match_(TokenType::WITH);
                let this = match matched {
                    true => self.parse_table_schema()?,
                    false => None,
                };
                let this = after(matched, this);
                Some(self.node_of(Kind::SwapTable, this)?)
            }
        };
        Ok(one.into_iter().collect())
    }

    // py: parser.py::Parser._parse_column_def_with_exists
    fn parse_column_def_with_exists(&mut self) -> Res {
        self.reach("_parse_column_def_with_exists");
        let start = self.index;
        self.match_(TokenType::COLUMN);
        let exists = Value::Bool(self.match_text_seq(&["IF", "NOT", "EXISTS"]));
        match self.parse_field_def()? {
            Some(column) if self.ast.is(column, Kind::ColumnDef) => {
                self.ast.set(column, "exists", exists);
                Ok(Some(column))
            }
            _ => {
                self.retreat(start);
                Ok(None)
            }
        }
    }

    // py: parser.py::Parser._parse_add_column
    pub fn parse_add_column(&mut self) -> Res {
        self.reach("_parse_add_column");
        if self.prev_upper() != "ADD" {
            return Ok(None);
        }
        self.parse_column_def_with_exists()
    }

    // py: parser.py::Parser._parse_drop_column
    pub fn parse_drop_column_base(&mut self) -> Res {
        self.reach("_parse_drop_column");
        if !self.match_(TokenType::DROP) {
            return Ok(None);
        }
        let flags = self.flags;
        let mut kind = None;
        if !flags.alter_drop_requires_column {
            // A bare `DROP [IF EXISTS] c [CASCADE | RESTRICT]` drops a column
            let index = self.index;
            self.parse_exists(false);
            if !matches!(self.curr_type(), TokenType::COLUMN | TokenType::CONSTRAINT)
                && self.match_set(&flags.id_var_tokens)
                && (!self.has_curr()
                    || self.peek(TokenType::COMMA)
                    || self.peek_texts(&["CASCADE", "RESTRICT"]))
            {
                kind = Some("COLUMN".to_owned());
            }
            self.retreat(index);
        }
        self.parse_drop(false, kind)
    }

    // py: parser.py::Parser._parse_alter_drop_action
    pub fn parse_alter_drop_action_base(&mut self) -> Res {
        self.reach("_parse_alter_drop_action");
        let drop = self.parse_drop_column()?;
        if let Some(drop) = drop
            && self.ast.is(drop, Kind::Drop)
            && self.ast.text(drop, "kind") == "COLUMN"
            && !self.dialect.alter_table_drop_required_for_each_column
            && self.match_(TokenType::COMMA)
        {
            let mut tables = self.ast.get(drop, "tables").items().to_vec();
            tables.extend(
                self.parse_csv(|p| p.parse_column())?
                    .into_iter()
                    .map(Value::from),
            );
            self.ast.set(drop, "tables", Value::List(tables));
        }
        Ok(drop)
    }

    // py: parser.py::Parser._parse_alter_table_add
    fn parse_alter_table_add(&mut self) -> Res<Vec<NodeId>> {
        self.reach("_parse_alter_table_add");
        fn alteration(p: &mut Parser) -> Res {
            p.match_text_seq(&["ADD"]);
            let flags = p.flags;
            if p.peek_set(&flags.add_constraint_tokens)
                || p.peek_texts(flags.add_constraint_keywords)
            {
                let constraints = p.parse_csv(|p| p.parse_constraint())?;
                return p.list_of(Kind::AddConstraint, constraints).map(Some);
            }
            if let Some(column) = p.parse_add_column()?
                && p.ast.is(column, Kind::ColumnDef)
            {
                return Ok(Some(column));
            }
            let exists = Value::Bool(p.parse_exists(true));
            if p.peek_pair(TokenType::PARTITION, TokenType::L_PAREN) {
                let this = p.parse_field(true, None, false)?;
                let location = match p.peek_text_seq(&["LOCATION"]) {
                    true => p.parse_property()?.first().copied().into(),
                    false => Value::Bool(false),
                };
                return p
                    .expression(
                        Kind::AddPartition,
                        [
                            ("exists", exists),
                            ("this", this.into()),
                            ("location", location),
                        ],
                    )
                    .map(Some);
            }
            Ok(None)
        }

        let flags = self.flags;
        if !self.peek_set(&flags.add_constraint_tokens)
            && (!self.dialect.alter_table_add_required_for_each_column
                || self.match_text_seq(&["COLUMNS"]))
        {
            return match self.parse_schema(None)? {
                Some(schema) => Ok(vec![schema]),
                None => self.parse_csv(|p| p.parse_column_def_with_exists()),
            };
        }
        self.parse_csv(alteration)
    }

    // py: parser.py::Parser._parse_alter_table_alter
    pub fn parse_alter_table_alter_base(&mut self) -> Res {
        self.reach("_parse_alter_table_alter");
        let name = self.curr_upper();
        let entry = self
            .class
            .entry(|flags| flags.alter_alter_parsers, name.as_str())
            .filter(|entry| !matches!(entry, Entry::Null));
        if entry.is_some() && self.match_texts(&[name.as_str()]) {
            if matches!(entry, Some(Entry::Ported(ParserClass::Root))) {
                return match name.as_str() {
                    "DISTKEY" | "DISTSTYLE" => self.parse_alter_diststyle().map(Some),
                    "SORTKEY" => self.parse_alter_sortkey(false).map(Some),
                    _ => self.parse_alter_sortkey(true).map(Some),
                };
            }
            let parse = self.parser_entry(entry, Table::AlterAlter, Key::Str(&name))?;
            return parse.map_or(Ok(None), |parse| parse(self));
        }

        // Many dialects support ALTER [COLUMN], so it is the default without a keyword
        self.match_(TokenType::COLUMN);
        let exists = match self.parse_exists(false) {
            true => Value::Bool(true),
            false => Value::None,
        };
        let column = self.parse_field(true, None, false)?;

        let (name, value): (&'static str, Value) =
            if self.match_pair(TokenType::DROP, TokenType::DEFAULT) {
                ("drop", true.into())
            } else if self.match_pair(TokenType::SET, TokenType::DEFAULT) {
                ("default", self.parse_disjunction()?.into())
            } else if self.match_(TokenType::COMMENT) {
                ("comment", self.parse_string()?.into())
            } else if self.match_text_seq(&["UNSET", "COMMENT"]) {
                ("unset_comment", true.into())
            } else if self.match_text_seq(&["DROP", "NOT", "NULL"]) {
                return self
                    .expression(
                        Kind::AlterColumn,
                        [
                            ("this", column.into()),
                            ("drop", true.into()),
                            ("allow_null", true.into()),
                            ("exists", exists),
                        ],
                    )
                    .map(Some);
            } else if self.match_text_seq(&["SET", "NOT", "NULL"]) {
                ("allow_null", false.into())
            } else if self.match_text_seq(&["SET", "VISIBLE"]) {
                ("visible", "VISIBLE".into())
            } else if self.match_text_seq(&["SET", "INVISIBLE"]) {
                ("visible", "INVISIBLE".into())
            } else {
                self.match_text_seq(&["SET", "DATA"]);
                let dtype = match self.match_text_seq(&["TYPE"])
                    || !self.flags.alter_column_type_requires_keyword
                {
                    true => self.parse_types(false, false, true, false)?,
                    false => None,
                };
                let Some(dtype) = dtype else { return Ok(None) };
                let matched = self.match_(TokenType::COLLATE);
                let collate = match matched {
                    true => self.parse_term(true)?,
                    false => None,
                };
                let collate = after(matched, collate);
                let matched = self.match_(TokenType::USING);
                let using = match matched {
                    true => self.parse_disjunction()?,
                    false => None,
                };
                let using = after(matched, using);
                return self
                    .expression(
                        Kind::AlterColumn,
                        [
                            ("this", column.into()),
                            ("dtype", dtype.into()),
                            ("collate", collate),
                            ("using", using),
                            ("exists", exists),
                        ],
                    )
                    .map(Some);
            };
        self.expression(
            Kind::AlterColumn,
            [("this", column.into()), (name, value), ("exists", exists)],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_alter_diststyle
    fn parse_alter_diststyle(&mut self) -> Res<NodeId> {
        self.reach("_parse_alter_diststyle");
        if self.match_texts(&["ALL", "EVEN", "AUTO"]) {
            let text = self.prev_upper();
            let var = self.var_of(&text)?;
            return self.node_of(Kind::AlterDistStyle, var);
        }
        self.match_text_seq(&["KEY", "DISTKEY"]);
        let column = self.parse_column()?;
        self.node_of(Kind::AlterDistStyle, column)
    }

    // py: parser.py::Parser._parse_alter_sortkey
    fn parse_alter_sortkey(&mut self, compound: bool) -> Res<NodeId> {
        self.reach("_parse_alter_sortkey");
        if compound {
            self.match_text_seq(&["SORTKEY"]);
        }
        if self.peek(TokenType::L_PAREN) {
            let columns = self.parse_wrapped_id_vars(false)?;
            return self.expression(
                Kind::AlterSortKey,
                [
                    ("expressions", columns.into()),
                    ("compound", none_or(compound)),
                ],
            );
        }
        self.match_texts(&["AUTO", "NONE"]);
        let text = self.prev_upper();
        let var = self.var_of(&text)?;
        self.expression(
            Kind::AlterSortKey,
            [("this", var.into()), ("compound", none_or(compound))],
        )
    }

    // py: parser.py::Parser._parse_alter_table_drop
    fn parse_alter_table_drop(&mut self) -> Res<Vec<NodeId>> {
        self.reach("_parse_alter_table_drop");
        let index = self.index - 1;
        let exists = Value::Bool(self.parse_exists(false));
        if self.peek(TokenType::PARTITION) {
            return self.parse_csv(|p| p.parse_drop_partition(exists.clone()).map(Some));
        }
        self.retreat(index);
        self.parse_csv(|p| p.parse_alter_drop_action())
    }

    // py: parser.py::Parser._parse_drop_partition
    pub fn parse_drop_partition(&mut self, exists: Value) -> Res<NodeId> {
        self.reach("_parse_drop_partition");
        let partitions = self.parse_csv(|p| p.parse_partition())?;
        self.expression(
            Kind::DropPartition,
            [("expressions", partitions.into()), ("exists", exists)],
        )
    }

    // py: parser.py::Parser._parse_alter_table_rename
    pub fn parse_alter_table_rename_base(&mut self) -> Res {
        self.reach("_parse_alter_table_rename");
        if self.match_(TokenType::COLUMN)
            || (!self.flags.alter_rename_requires_column && !self.peek_text_seq(&["TO"]))
        {
            let exists = Value::Bool(self.parse_exists(false));
            let old = self.parse_column()?;
            let to = self.match_text_seq(&["TO"]);
            let new = self.parse_column()?;
            let (Some(old), true, Some(new)) = (old, to, new) else {
                return Ok(None);
            };
            return self
                .expression(
                    Kind::RenameColumn,
                    [("this", old.into()), ("to", new.into()), ("exists", exists)],
                )
                .map(Some);
        }
        self.match_text_seq(&["TO"]);
        let table = self.parse_table_schema()?;
        self.node_of(Kind::AlterRename, table).map(Some)
    }

    // py: parser.py::Parser._parse_alter_table_set
    pub fn parse_alter_table_set_base(&mut self) -> Res<NodeId> {
        self.reach("_parse_alter_table_set");
        let alter = self.expression(Kind::AlterSet, [])?;
        let (name, value): (&str, Value) = if self.peek(TokenType::L_PAREN)
            || self.match_text_seq(&["TABLE", "PROPERTIES"])
        {
            let items = self.parse_wrapped_csv(false, |p| p.parse_assignment())?;
            ("expressions", items.into())
        } else if self.peek_text_seq(&["FILESTREAM_ON"]) {
            (
                "expressions",
                Value::List(vec![self.parse_assignment()?.into()]),
            )
        } else if self.match_texts(&["LOGGED", "UNLOGGED"]) {
            let text = self.prev_upper();
            ("option", self.var_of(&text)?.into())
        } else if self.match_text_seq(&["WITHOUT"]) && self.match_texts(&["CLUSTER", "OIDS"]) {
            let text = format!("WITHOUT {}", self.prev_upper());
            ("option", self.var_of(&text)?.into())
        } else if self.match_text_seq(&["LOCATION"]) {
            ("location", self.parse_field(false, None, false)?.into())
        } else if self.match_text_seq(&["ACCESS", "METHOD"]) {
            (
                "access_method",
                self.parse_field(false, None, false)?.into(),
            )
        } else if self.match_text_seq(&["TABLESPACE"]) {
            ("tablespace", self.parse_field(false, None, false)?.into())
        } else if self.match_text_seq(&["FILE", "FORMAT"]) || self.match_text_seq(&["FILEFORMAT"]) {
            let field = self.parse_field(false, None, false)?;
            ("file_format", Value::List(vec![field.into()]))
        } else if self.match_text_seq(&["STAGE_FILE_FORMAT"]) {
            ("file_format", self.parse_wrapped_options()?.into())
        } else if self.match_text_seq(&["STAGE_COPY_OPTIONS"]) {
            ("copy_options", self.parse_wrapped_options()?.into())
        } else if self.match_text_seq(&["TAG"]) || self.match_text_seq(&["TAGS"]) {
            let tags = self.parse_csv(|p| p.parse_assignment())?;
            ("tag", tags.into())
        } else {
            if self.match_text_seq(&["SERDE"]) {
                let serde = Value::from(self.parse_field(false, None, false)?);
                self.ast.set(alter, "serde", serde);
            }
            let properties = self.parse_wrapped(true, |p| p.parse_properties(false))?;
            ("expressions", Value::List(vec![properties.into()]))
        };
        self.set_named(alter, name, value);
        Ok(alter)
    }
}

/// A `compound: bool | None = None` argument.
fn none_or(given: bool) -> Value {
    match given {
        true => Value::Bool(true),
        false => Value::None,
    }
}

const SEQUENCE_ARGS: &[&str] = &[
    "increment",
    "minvalue",
    "maxvalue",
    "start",
    "cache",
    "owned",
    "options",
];

/// Properties whose parser is `_parse_property_assignment`.
fn assigned_property(name: &str) -> Option<Kind> {
    Some(match name {
        "ALGORITHM" => Kind::AlgorithmProperty,
        "AUTO_INCREMENT" => Kind::AutoIncrementProperty,
        "COLLATE" => Kind::CollateProperty,
        "COMMENT" => Kind::SchemaCommentProperty,
        "DISTSTYLE" => Kind::DistStyleProperty,
        "ENGINE" => Kind::EngineProperty,
        "HANDLER" => Kind::HandlerProperty,
        "EXECUTE" => Kind::ExecuteAsProperty,
        "FORMAT" | "USING" => Kind::FileFormatProperty,
        "LANGUAGE" => Kind::LanguageProperty,
        "LOCATION" => Kind::LocationProperty,
        "ROW_FORMAT" => Kind::RowFormatProperty,
        "SHARING" => Kind::SharingProperty,
        _ => return None,
    })
}

/// Properties which are only their keyword.
fn bare_property(name: &str) -> Option<Kind> {
    Some(match name {
        "DYNAMIC" => Kind::DynamicProperty,
        "EMPTY" => Kind::EmptyProperty,
        "EXTERNAL" => Kind::ExternalProperty,
        "GLOBAL" => Kind::GlobalProperty,
        "HEAP" => Kind::HeapProperty,
        "ICEBERG" => Kind::IcebergProperty,
        "MATERIALIZED" => Kind::MaterializedProperty,
        "SECURE" => Kind::SecureProperty,
        "STRICT" => Kind::StrictProperty,
        "STREAMING" => Kind::StreamingTableProperty,
        "TEMP" | "TEMPORARY" => Kind::TemporaryProperty,
        "TRANSIENT" => Kind::TransientProperty,
        "UNLOGGED" => Kind::UnloggedProperty,
        _ => return None,
    })
}
