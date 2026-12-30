//! `CREATE`, `DROP`, triggers, functions and indexes; the rest is in `ddl/`.

use super::query::TableArgs;
use super::statement::SelectArgs;
use super::{Parser, Res};
use crate::ast::{Kind, NodeId, Value};
use crate::expressions::Name;

use crate::tokens::{Token, TokenType};

mod alter;
mod constraints;
mod properties;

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

/// The value if `matched`, else `Bool(false)`.
pub(super) fn after(matched: bool, value: impl Into<Value>) -> Value {
    match matched {
        true => value.into(),
        false => Value::Bool(false),
    }
}

impl Parser {
    /// Creates a node of `kind` from arguments known only at run time.
    fn expression_from(&mut self, kind: Kind, args: Vec<(&'static str, Value)>) -> Res<NodeId> {
        let id = self.ast.create(kind, args);
        self.finish(id, Vec::new())
    }

    fn node_of(&mut self, kind: Kind, this: impl Into<Value>) -> Res<NodeId> {
        self.expression(kind, [("this", this.into())])
    }

    fn list_of(&mut self, kind: Kind, expressions: Vec<NodeId>) -> Res<NodeId> {
        self.expression(kind, [("expressions", expressions.into())])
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
        if self.script {
            // It ends where the next statement starts
            let from = self
                .tokens
                .partition_point(|token| token.start < start.start);
            let end = crate::parsers::tsql::command_end(&self.tokens, from);
            self.retreat(end as isize);
        }
        while !self.script && self.has_curr() {
            self.advance();
        }
        self.command_from(start)
    }

    /// The `Command` of what was read from `start`.
    pub(crate) fn command_from(&mut self, start: &Token) -> Res<NodeId> {
        let text = self.find_sql(start, self.prev());
        let size = start.text.chars().count();
        let split = text
            .char_indices()
            .nth(size)
            .map_or(text.len(), |(at, _)| at);
        let (this, expression) = text.split_at(split);
        self.warn_unsupported();
        // The last token's comments are in `text`.
        Ok(make!(self.ast, Kind::Command, this, expression))
    }

    // py: parser.py::Parser._warn_unsupported
    pub(crate) fn warn_unsupported(&self) {
        let [first, .., last] = &self.tokens[..] else {
            return;
        };
        let context = usize::try_from(self.options.error_message_context).unwrap_or(0);
        // Only what is shown is read: a chunk of many commands would be read once for each
        let end = (last.end + 1).min(first.start.saturating_add(context));
        let sql = self.sql_between(first.start, end);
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
        let if_exists = Value::Bool(exists || self.parse_exists(false));

        let tables = if kind == "COLUMN" {
            // A dropped column named after a keyword, like `any` or `charset`, is only a name
            let is_function = self
                .tables
                .no_paren_function_parsers
                .get_ci(&self.curr().text)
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
        let drop = node!(
            self,
            Kind::Drop,
            exists = if_exists,
            tables,
            expressions,
            kind,
            temporary,
            materialized,
            cascade = cascade.as_deref() == Some("CASCADE"),
            restrict = cascade.as_deref() == Some("RESTRICT"),
            constraints,
            purge,
            cluster,
            concurrently,
            sync,
            iceberg,
            force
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

            // T-SQL's `AS EXECUTE q` is the body, not the property `EXECUTE AS`
            let execute = self.script
                && self.prev().token_type == TokenType::ALIAS
                && self.peek_texts(&["EXECUTE"])
                && self.next_type() != TokenType::ALIAS;
            if !execute {
                let extra = self.parse_function_properties()?;
                // `WITH CALLED ON NULL INPUT AS`: the body's `AS` follows T-SQL's options
                if extra.is_some() && self.is_tsql() {
                    self.match_(TokenType::ALIAS);
                }
                self.extend_properties(&mut properties, extra);
            }

            if expression.is_none() {
                if self.match_(TokenType::COMMAND) {
                    let command = self.prev().clone();
                    expression = Some(self.parse_as_command(&command)?);
                } else {
                    begin = Value::Bool(self.match_block_begin());
                    // T-SQL's `RETURN` in a procedure, or after `BEGIN`, is a statement of the body
                    let body = create_type == TokenType::PROCEDURE || begin == Value::Bool(true);
                    let return_ = !(self.script && body) && self.match_text_seq(&["RETURN"]);

                    if self.peek(TokenType::STRING) {
                        // BigQuery's JavaScript UDF definitions end in an OPTIONS property
                        expression = self.parse_string()?;
                        let extra = self.parse_properties(false)?;
                        self.extend_properties(&mut properties, extra);
                    } else if create_type == TokenType::FUNCTION
                        && self.is_tsql()
                        && !return_
                        && begin == Value::Bool(true)
                    {
                        expression = Some(crate::parsers::tsql::parse_to_end(self)?);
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
            // Postgres allows anonymous indexes, e.g. CREATE INDEX ON t(c).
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
                expression = Some(make!(
                    self.ast,
                    Kind::DataType,
                    this = crate::ast::DType::ENUM,
                    expressions = values
                ));
            } else if self.peek(TokenType::L_PAREN) {
                expression = self.parse_schema(None)?;
            } else {
                return self.parse_as_command(&start).map(Some);
            }
        } else if flags.db_creatables.contains(create_type) {
            let table_parts =
                self.parse_table_parts(true, create_type == TokenType::SCHEMA, false)?;

            self.match_(TokenType::COMMA);
            let extra = self.parse_properties(true)?;
            self.extend_properties(&mut properties, extra);

            this = self.parse_schema(table_parts)?;

            // Properties may also follow the schema or WITH.
            let extra = self.parse_properties(false)?;
            self.extend_properties(&mut properties, extra);

            let has_alias = self.match_(TokenType::ALIAS);
            if !self.peek_set(&flags.ddl_select_tokens) {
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
                // T-SQL's `CREATE TABLE .. AS SELECT` needs its `AS`: a `SELECT` without it is the
                // next statement
                if !(create_type == TokenType::TABLE && !has_alias && self.reserved()) {
                    expression = self.parse_ddl_select()?;
                }

                // Some dialects also support using a table as an alias instead of a SELECT
                if expression.is_none() && has_alias {
                    expression = self.try_parse(false, Option::is_some, |p| {
                        p.parse_table_parts(false, false, false)
                    })?;
                }
            }

            if create_type == TokenType::TABLE {
                let extra = self.parse_properties(false)?;
                self.extend_properties(&mut properties, extra);

                let mut found = Vec::new();
                loop {
                    let index = self.parse_index(None, false)?;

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
                clone = Some(node!(self, Kind::Clone, this = table, shallow, copy)?);
            }
        }

        // What follows `CREATE SCHEMA` belongs to it
        let elements = self.script
            && create_type == TokenType::SCHEMA
            && crate::parsers::tsql::schema_element(&self.tokens, self.index.max(0) as usize)
            && self.has_curr();
        if elements
            || !self.at_end() && !self.peek(TokenType::R_PAREN) && !self.peek(TokenType::COMMA)
        {
            return self.parse_as_command(&start).map(Some);
        }

        let text = create_token.text.to_uppercase();
        let kind = self
            .dialect
            .creatable_kind_mapping
            .iter()
            .find(|(key, _)| *key == text)
            .map_or(text.clone(), |(_, value)| (*value).to_owned());
        let create = node!(
            self,
            Kind::Create,
            this,
            kind,
            replace,
            refresh,
            unique,
            expression,
            exists,
            properties,
            indexes,
            no_schema_binding,
            begin,
            clone,
            concurrently,
            clustered
        )?;
        Ok(Some(create))
    }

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
        let sequence = make!(self.ast, Kind::SequenceProperties);
        let mut options = Vec::new();
        for item in crate::ast::nodes(&self.ast, props, "expressions") {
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

    /// The trigger branch of CREATE: its name and properties, or `None` for a command.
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

        let trigger = node!(
            self,
            Kind::TriggerProperties,
            table,
            timing,
            events,
            execute,
            constraint = is_constraint,
            referenced_table,
            deferrable,
            initially = initially.map_or(Value::None, Value::from),
            referencing,
            for_each = for_each.map_or(Value::None, Value::from),
            when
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
                    // A failed match leaves False, which is not a missing argument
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
        node!(self, Kind::TriggerReferencing, old, new).map(Some)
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
                return node!(
                    self,
                    Kind::Heredoc,
                    this,
                    tag = tag_text.map_or(Value::None, Value::from)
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
        node!(self, Kind::Transaction, this, modes = Value::List(modes)).map(Some)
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
            true => node!(self, Kind::Rollback, savepoint),
            false => node!(self, Kind::Commit, chain),
        };
        node.map(Some)
    }

    // py: parser.py::Parser._parse_block
    pub fn parse_block(&mut self) -> Res<NodeId> {
        self.reach("_parse_block");
        let statements = self.parse_batch_statements(|p| p.parse_statement(), true)?;
        let items = statements.into_iter().map(Value::from).collect();
        node!(self, Kind::Block, expressions = Value::List(items))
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
        node!(
            self,
            Kind::UserDefinedFunction,
            this,
            expressions,
            wrapped = true
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_macro_overloads
    fn parse_macro_overloads(&mut self, udf: NodeId, body: NodeId, is_table: bool) -> Res<NodeId> {
        let params = self.ast.expressions(udf).to_vec();
        let first = node!(
            self,
            Kind::MacroOverload,
            this = body,
            expressions = match params.is_empty() {
                true => Value::None,
                false => Value::List(params),
            },
            is_table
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
            overloads.push(node!(
                self,
                Kind::MacroOverload,
                this = body,
                expressions = params,
                is_table
            )?);
        }
        self.list_of(Kind::MacroOverloads, overloads)
    }

    // py: parser.py::Parser._parse_ddl_select
    pub fn parse_ddl_select_base(&mut self) -> Res {
        self.reach("_parse_ddl_select");
        // sqlglot leaves `CREATE TABLE t AS PIVOT ..`, which DuckDB runs, a command
        let select = if self.match_any(&[TokenType::PIVOT, TokenType::UNPIVOT]) {
            let unpivot = self.prev_type() == TokenType::UNPIVOT;
            self.parse_simplified_pivot(unpivot.then_some(true))?
        } else {
            self.parse_select(SelectArgs {
                nested: true,
                parse_subquery_alias: false,
                ..Default::default()
            })?
        };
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
        node!(
            self,
            Kind::Index,
            this = index,
            table,
            unique,
            primary,
            amp,
            params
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
            return node!(self, Kind::Opclass, this, expression = opclass).map(Some);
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

    /// The ordering suffix of an already parsed column.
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
        node!(self, Kind::Ordered, this, desc, nulls_first, with_fill).map(Some)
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
        node!(self, Kind::WithOperator, this, op).map(Some)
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
