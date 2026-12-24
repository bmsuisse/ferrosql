//! `SET`, `DECLARE`, `GRANT`, `COMMENT`, `ANALYZE`, `COPY` and the other one-off statements.

use super::ddl::after;
use super::query::TableArgs;
use super::statement::SelectArgs;
use super::{Parser, Res};
use crate::ast::{Kind, NodeId, Value};
use crate::expressions::Name;
use crate::parsers::{Key, Table};
use crate::tokens::TokenType;

/// `ANALYZE_EXPRESSION_PARSERS`, the same for every dialect.
// py: parser.py::Parser.ANALYZE_EXPRESSION_PARSERS
const ANALYZE_EXPRESSIONS: [&str; 9] = [
    "ALL",
    "COMPUTE",
    "DELETE",
    "DROP",
    "ESTIMATE",
    "LIST",
    "PREDICATE",
    "UPDATE",
    "VALIDATE",
];

impl Parser {
    /// `_find_parser(SET_PARSERS, SET_TRIE)`: the longest walk of the trie, one token at a time.
    // py: parser.py::Parser._find_parser
    pub(crate) fn find_keyword(&mut self, keys: &[&'static str]) -> Option<&'static str> {
        let index = self.index;
        let mut words: Vec<String> = Vec::new();
        while self.has_curr() {
            let current = self.curr_upper();
            words.extend(current.split(' ').map(str::to_owned));
            self.advance();
            let mut exists = None;
            let mut prefix = false;
            for key in keys {
                let mut parts = key.split(' ');
                if words.iter().all(|word| parts.next() == Some(word.as_str())) {
                    prefix = true;
                    if parts.next().is_none() {
                        exists = Some(*key);
                    }
                }
            }
            if exists.is_some() {
                return exists;
            }
            if !prefix {
                break;
            }
        }
        self.retreat(index);
        None
    }

    // py: parser.py::Parser._parse_set_item_assignment
    pub fn parse_set_item_assignment(&mut self, kind: Option<&str>) -> Res {
        self.reach("_parse_set_item_assignment");
        let index = self.index;

        if matches!(kind, Some("GLOBAL" | "SESSION")) && self.match_text_seq(&["TRANSACTION"]) {
            return self.parse_set_transaction(kind == Some("GLOBAL"));
        }

        let left = match self.parse_primary()? {
            Some(left) => Some(left),
            None => self.parse_column()?,
        };
        let flags = self.flags;
        let delimited = self.match_texts(flags.set_assignment_delimiters);

        let Some(left) = left.filter(|_| delimited || !flags.set_requires_assignment_delimiter)
        else {
            self.retreat(index);
            return Ok(None);
        };

        let mut right = match self.parse_statement()? {
            Some(right) => Some(right),
            None => self.parse_id_var_default()?,
        };
        if let Some(node) = right
            && (self.ast.is(node, Kind::Column) || self.ast.is(node, Kind::Identifier))
        {
            let name = self.ast.name(node).to_owned();
            right = Some(self.ast.var(Name::Str(&name))?);
        }

        let this = self.expression(
            Kind::EQ,
            [("this", left.into()), ("expression", right.into())],
        )?;
        self.expression(
            Kind::SetItem,
            [
                ("this", this.into()),
                ("kind", kind.map(str::to_owned).into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_set_transaction
    pub fn parse_set_transaction(&mut self, global: bool) -> Res {
        self.reach("_parse_set_transaction");
        self.match_text_seq(&["TRANSACTION"]);
        let flags = self.flags;
        let characteristics =
            self.parse_csv(|p| p.parse_var_from_options(flags.transaction_characteristics, true))?;
        self.expression(
            Kind::SetItem,
            [
                ("expressions", characteristics.into()),
                ("kind", "TRANSACTION".into()),
                ("global_", global.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_set_item
    pub fn parse_set_item(&mut self) -> Res {
        self.reach("_parse_set_item");
        // `SET_PARSERS` of the root class; a dialect's own entries are its port's.
        let keys: Vec<&str> = self.flags.set_parsers.iter().map(|(key, _)| *key).collect();
        let found = self.find_keyword(&keys);
        match found {
            None => self.parse_set_item_assignment(None),
            Some(name) => {
                let entry = self.class.entry(|flags| flags.set_parsers, &name);
                match (entry, name) {
                    (
                        Some(crate::dialects::Entry::Ported(crate::dialects::ParserClass::Root)),
                        "GLOBAL" | "LOCAL" | "SESSION",
                    ) => self.parse_set_item_assignment(Some(name)),
                    (
                        Some(crate::dialects::Entry::Ported(crate::dialects::ParserClass::Root)),
                        "TRANSACTION",
                    ) => self.parse_set_transaction(false),
                    _ => Err(crate::parsers::not_ported(
                        Table::Statement,
                        Key::Str(name),
                        entry,
                    )),
                }
            }
        }
    }

    // py: parser.py::Parser._parse_set
    pub fn parse_set(&mut self, unset: bool, tag: bool) -> Res<NodeId> {
        self.reach("_parse_set");
        let index = self.index;
        let items = self.parse_csv(Self::parse_set_item)?;
        let set = self.expression(
            Kind::Set,
            [
                ("expressions", items.into()),
                ("unset", unset.into()),
                ("tag", tag.into()),
            ],
        )?;
        if self.has_curr() {
            self.retreat(index);
            let start = self.prev().clone();
            return self.parse_as_command(&start);
        }
        Ok(set)
    }

    // py: parser.py::Parser._parse_declareitem
    pub fn parse_declareitem(&mut self) -> Res {
        self.reach("_parse_declareitem");
        self.match_texts(&["VAR", "VARIABLE"]);

        let vars = self.parse_csv(Self::parse_id_var_default)?;
        if vars.is_empty() {
            return Ok(None);
        }

        self.match_(TokenType::ALIAS);
        let kind = match self.match_(TokenType::TABLE) {
            true => self.parse_schema(None)?,
            false => self.parse_types(false, false, true, false)?,
        };
        let default = match self.match_(TokenType::DEFAULT) || self.match_(TokenType::EQ) {
            true => self.parse_bitwise()?.into(),
            false => Value::Bool(false),
        };
        self.expression(
            Kind::DeclareItem,
            [
                ("this", vars.into()),
                ("kind", kind.into()),
                ("default", default),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_declare
    pub fn parse_declare(&mut self) -> Res<NodeId> {
        self.reach("_parse_declare");
        let start = self.prev().clone();
        let replace = self.match_text_seq(&["OR", "REPLACE"]);
        let expressions = self.try_parse(
            false,
            |items: &Vec<NodeId>| !items.is_empty(),
            |p| p.parse_csv(Self::parse_declareitem),
        )?;

        if expressions.is_empty() || self.has_curr() {
            return self.parse_as_command(&start);
        }
        self.expression(
            Kind::Declare,
            [
                ("expressions", expressions.into()),
                ("replace", replace.into()),
            ],
        )
    }

    // py: parser.py::Parser._parse_grant_privilege
    pub fn parse_grant_privilege(&mut self) -> Res {
        self.reach("_parse_grant_privilege");
        let flags = self.flags;
        let mut parts = Vec::new();
        while self.has_curr() && !flags.privilege_follow_tokens.contains(self.curr_type()) {
            parts.push(self.curr_upper());
            self.advance();
        }
        if parts.is_empty() {
            self.raise_error("Expected privilege")?;
            return Ok(None);
        }

        let this = self.ast.var(Name::Str(&parts.join(" ")))?;
        let expressions = match self.peek(TokenType::L_PAREN) {
            true => Some(self.parse_wrapped_csv(false, Self::parse_column)?),
            false => None,
        };
        self.expression(
            Kind::GrantPrivilege,
            [("this", this.into()), ("expressions", expressions.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_grant_principal
    pub fn parse_grant_principal(&mut self) -> Res {
        self.reach("_parse_grant_principal");
        let kind = after(self.match_texts(&["ROLE", "GROUP"]), self.prev_upper());
        let Some(principal) = self.parse_id_var_default()? else {
            return Ok(None);
        };
        self.expression(
            Kind::GrantPrincipal,
            [("this", principal.into()), ("kind", kind)],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_grant_revoke_common
    fn parse_grant_revoke_common(&mut self) -> Res<(Vec<NodeId>, Option<String>, Option<NodeId>)> {
        self.reach("_parse_grant_revoke_common");
        let privileges = self.parse_csv(Self::parse_grant_privilege)?;

        self.match_(TokenType::ON);
        let flags = self.flags;
        let kind = self.match_set(&flags.creatables).then(|| self.prev_upper());

        // MySQL allows names such as "foo.*", "*.*" which are not easily parseable yet
        let securable = self.try_parse(false, Option::is_some, Self::parse_table_parts_default)?;
        Ok((privileges, kind, securable))
    }

    // py: parser.py::Parser._parse_grant
    pub fn parse_grant(&mut self) -> Res<NodeId> {
        self.reach("_parse_grant");
        let start = self.prev().clone();
        let (privileges, kind, securable) = self.parse_grant_revoke_common()?;

        if securable.is_none() || !self.match_text_seq(&["TO"]) {
            return self.parse_as_command(&start);
        }
        let principals = self.parse_csv(Self::parse_grant_principal)?;
        let grant_option = self.match_text_seq(&["WITH", "GRANT", "OPTION"]);

        if self.has_curr() {
            return self.parse_as_command(&start);
        }
        self.expression(
            Kind::Grant,
            [
                ("privileges", privileges.into()),
                ("kind", kind.into()),
                ("securable", securable.into()),
                ("principals", principals.into()),
                ("grant_option", grant_option.into()),
            ],
        )
    }

    // py: parser.py::Parser._parse_revoke
    pub fn parse_revoke(&mut self) -> Res<NodeId> {
        self.reach("_parse_revoke");
        let start = self.prev().clone();
        let grant_option = self.match_text_seq(&["GRANT", "OPTION", "FOR"]);
        let (privileges, kind, securable) = self.parse_grant_revoke_common()?;

        if securable.is_none() || !self.match_text_seq(&["FROM"]) {
            return self.parse_as_command(&start);
        }
        let principals = self.parse_csv(Self::parse_grant_principal)?;
        let cascade = self
            .match_texts(&["CASCADE", "RESTRICT"])
            .then(|| self.prev_upper());

        if self.has_curr() {
            return self.parse_as_command(&start);
        }
        self.expression(
            Kind::Revoke,
            [
                ("privileges", privileges.into()),
                ("kind", kind.into()),
                ("securable", securable.into()),
                ("principals", principals.into()),
                ("grant_option", grant_option.into()),
                ("cascade", cascade.into()),
            ],
        )
    }

    // py: parser.py::Parser._parse_comment
    pub fn parse_comment(&mut self) -> Res<NodeId> {
        self.reach("_parse_comment");
        let start = self.prev().clone();
        let exists = self.parse_exists(false);

        self.match_(TokenType::ON);

        let materialized = self.match_text_seq(&["MATERIALIZED"]);
        let flags = self.flags;
        if !self.match_set(&flags.creatables) {
            return self.parse_as_command(&start);
        }
        let kind = self.prev().clone();

        let this = match kind.token_type {
            TokenType::FUNCTION | TokenType::PROCEDURE => {
                self.parse_user_defined_function(Some(kind.token_type))?
            }
            TokenType::TABLE => self.parse_table(TableArgs {
                alias_tokens: Some(flags.comment_table_alias_tokens),
                ..Default::default()
            })?,
            TokenType::COLUMN => self.parse_column()?,
            _ => self.parse_table_parts(true, false, false)?,
        };

        self.match_(TokenType::IS);

        let expression = self.parse_string()?;
        self.expression(
            Kind::Comment,
            [
                ("this", this.into()),
                ("kind", kind.text.into()),
                ("expression", expression.into()),
                ("exists", exists.into()),
                ("materialized", materialized.into()),
            ],
        )
    }

    // py: parser.py::Parser._parse_truncate_table
    pub fn parse_truncate_table(&mut self) -> Res {
        self.reach("_parse_truncate_table");
        let start = self.prev().clone();

        // Not to be confused with TRUNCATE(number, decimals) function call
        if self.match_(TokenType::L_PAREN) {
            self.retreat(self.index - 2);
            return self.parse_function(false, false, true);
        }

        // Clickhouse supports TRUNCATE DATABASE as well
        let is_database = self.match_(TokenType::DATABASE);
        self.match_(TokenType::TABLE);
        let exists = self.parse_exists(false);

        let expressions = self.parse_csv(|p| {
            p.parse_table(TableArgs {
                schema: true,
                is_db_reference: is_database,
                ..Default::default()
            })
        })?;

        let cluster = match self.match_(TokenType::ON) {
            true => self.parse_on_property()?,
            false => None,
        };

        let identity = if self.match_text_seq(&["RESTART", "IDENTITY"]) {
            Some("RESTART")
        } else if self.match_text_seq(&["CONTINUE", "IDENTITY"]) {
            Some("CONTINUE")
        } else {
            None
        };

        let option = (self.match_text_seq(&["CASCADE"]) || self.match_text_seq(&["RESTRICT"]))
            .then(|| self.prev_text());

        let partition = self.parse_partition()?;

        // Fallback case
        if self.has_curr() {
            return self.parse_as_command(&start).map(Some);
        }
        self.expression(
            Kind::TruncateTable,
            [
                ("expressions", expressions.into()),
                ("is_database", is_database.into()),
                ("exists", exists.into()),
                ("cluster", cluster.into()),
                ("identity", identity.map(str::to_owned).into()),
                ("option", option.into()),
                ("partition", partition.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_use
    pub fn parse_use(&mut self) -> Res<NodeId> {
        self.reach("_parse_use");
        let flags = self.flags;
        let kind = self.parse_var_from_options(flags.usables, false)?;
        let this = self.parse_table(TableArgs::default())?;
        self.expression(Kind::Use, [("kind", kind.into()), ("this", this.into())])
    }

    // py: parser.py::Parser._parse_kill
    pub fn parse_kill(&mut self) -> Res<NodeId> {
        self.reach("_parse_kill");
        let kind = match self.match_texts(&["CONNECTION", "QUERY"]) {
            true => {
                let text = self.prev_text();
                Some(self.ast.var(Name::Str(&text))?)
            }
            false => None,
        };
        let this = self.parse_primary()?;
        self.expression(Kind::Kill, [("this", this.into()), ("kind", kind.into())])
    }

    // py: parser.py::Parser.STATEMENT_PARSERS
    pub(crate) fn parse_pragma(&mut self) -> Res<NodeId> {
        let this = self.parse_expression()?;
        self.expression(Kind::Pragma, [("this", this.into())])
    }

    // py: parser.py::Parser._parse_refresh
    pub fn parse_refresh(&mut self) -> Res<NodeId> {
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

        let mut this = self.parse_string()?;
        if kind.is_empty() && !this.is_some_and(|node| self.ast.is(node, Kind::Literal)) {
            return self.parse_as_command(&start);
        }
        if this.is_none() {
            this = self.parse_table(TableArgs::default())?;
        }
        self.expression(
            Kind::Refresh,
            [("this", this.into()), ("kind", kind.into())],
        )
    }

    // py: parser.py::Parser._parse_cache
    pub fn parse_cache(&mut self) -> Res<NodeId> {
        self.reach("_parse_cache");
        let lazy = self.match_text_seq(&["LAZY"]);
        self.match_(TokenType::TABLE);
        let table = self.parse_table(TableArgs {
            schema: true,
            ..Default::default()
        })?;

        let mut options = Vec::new();
        if self.match_text_seq(&["OPTIONS"]) {
            self.match_l_paren(None)?;
            let key = self.parse_string()?;
            self.match_(TokenType::EQ);
            let value = self.parse_string()?;
            options = vec![Value::from(key), Value::from(value)];
            self.match_r_paren(None)?;
        }

        self.match_(TokenType::ALIAS);
        let expression = self.parse_select(SelectArgs {
            nested: true,
            ..Default::default()
        })?;
        self.expression(
            Kind::Cache,
            [
                ("this", table.into()),
                ("lazy", lazy.into()),
                ("options", Value::List(options)),
                ("expression", expression.into()),
            ],
        )
    }

    // py: parser.py::Parser._parse_uncache
    pub fn parse_uncache(&mut self) -> Res<NodeId> {
        self.reach("_parse_uncache");
        if !self.match_(TokenType::TABLE) {
            self.raise_error("Expecting TABLE after UNCACHE")?;
        }
        let exists = self.parse_exists(false);
        let this = self.parse_table(TableArgs {
            schema: true,
            ..Default::default()
        })?;
        self.expression(
            Kind::Uncache,
            [("exists", exists.into()), ("this", this.into())],
        )
    }

    // py: parser.py::Parser._parse_load
    pub fn parse_load(&mut self) -> Res<NodeId> {
        self.reach("_parse_load");
        if !self.match_text_seq(&["DATA"]) {
            let start = self.prev().clone();
            return self.parse_as_command(&start);
        }
        let local = self.match_text_seq(&["LOCAL"]);
        self.match_text_seq(&["INPATH"]);
        let inpath = self.parse_string()?;
        let overwrite = self.match_(TokenType::OVERWRITE);
        let temp = match self.match_(TokenType::INTO) {
            true => {
                let temp = self.match_(TokenType::TEMPORARY);
                self.match_(TokenType::TABLE);
                Some(temp)
            }
            false => None,
        };
        let this = self.parse_table(TableArgs {
            schema: true,
            ..Default::default()
        })?;
        let files = match self.match_text_seq(&["FROM", "FILES"]) {
            true => {
                let properties = self.parse_wrapped_properties()?;
                Value::from(
                    self.expression(Kind::Properties, [("expressions", properties.into())])?,
                )
            }
            false => Value::Bool(false),
        };
        let partition = self.parse_partition()?;
        let input_format = match self.match_text_seq(&["INPUTFORMAT"]) {
            true => self.parse_string()?.into(),
            false => Value::Bool(false),
        };
        let serde = match self.match_text_seq(&["SERDE"]) {
            true => self.parse_string()?.into(),
            false => Value::Bool(false),
        };
        self.expression(
            Kind::LoadData,
            [
                ("this", this.into()),
                ("local", local.into()),
                ("overwrite", overwrite.into()),
                ("temp", temp.into()),
                ("inpath", inpath.into()),
                ("files", files),
                ("partition", partition.into()),
                ("input_format", input_format),
                ("serde", serde),
            ],
        )
    }

    // py: parser.py::Parser._parse_describe
    pub fn parse_describe(&mut self) -> Res<NodeId> {
        self.reach("_parse_describe");
        let flags = self.flags;
        let kind = self.match_set(&flags.creatables).then(|| self.prev_text());
        let mut style = self
            .match_texts(flags.describe_styles)
            .then(|| self.prev_upper());
        if (kind.is_some() || style.is_some()) && self.match_(TokenType::DOT) {
            style = None;
            self.retreat(self.index - 2);
        }

        let format = match self.peek(TokenType::FORMAT) {
            true => self.parse_property()?,
            false => Vec::new(),
        };

        let curr = self.curr_type();
        let statement = self.has_curr()
            && self
                .class
                .entry(|flags| flags.statement_parsers, &curr)
                .is_some();
        let this = match statement {
            true => self.parse_statement()?,
            false => self.parse_table(TableArgs {
                schema: true,
                ..Default::default()
            })?,
        };

        let properties = self.parse_properties(false)?;
        let expressions = properties.map(|id| self.ast.expressions(id).to_vec());
        let partition = self.parse_partition()?;
        let as_json = self.match_text_seq(&["AS", "JSON"]);
        let format = match format.as_slice() {
            [] => Value::None,
            [property] => (*property).into(),
            _ => format.into(),
        };
        self.expression(
            Kind::Describe,
            [
                ("this", this.into()),
                ("style", style.into()),
                ("kind", kind.into()),
                ("expressions", expressions.map(Value::List).into()),
                ("partition", partition.into()),
                ("format", format),
                ("as_json", as_json.into()),
            ],
        )
    }

    // py: parser.py::Parser._parse_copy
    pub fn parse_copy(&mut self) -> Res<NodeId> {
        self.reach("_parse_copy");
        let start = self.prev().clone();
        self.match_(TokenType::INTO);

        let this = match self.peek(TokenType::L_PAREN) {
            true => self.parse_select(SelectArgs {
                nested: true,
                parse_subquery_alias: false,
                ..Default::default()
            })?,
            false => self.parse_table(TableArgs {
                schema: true,
                ..Default::default()
            })?,
        };

        let kind = self.match_(TokenType::FROM) || !self.match_text_seq(&["TO"]);

        // `_parse_file_location` is `_parse_field`; Snowflake overrides it.
        self.reach("_parse_file_location");
        let mut files = self.parse_csv(|p| p.parse_field(false, None, false))?;
        if self.peek(TokenType::EQ) {
            // Backtrack one token since the lhs of a parameter assignment was consumed here.
            self.retreat(self.index - 1);
            files = Vec::new();
        }

        let credentials = self.parse_credentials()?;
        self.match_text_seq(&["WITH"]);
        let params = self.parse_wrapped(true, Self::parse_copy_parameters)?;

        // Fallback case
        if self.has_curr() {
            return self.parse_as_command(&start);
        }
        self.expression(
            Kind::Copy,
            [
                ("this", this.into()),
                ("kind", kind.into()),
                ("credentials", credentials.into()),
                ("files", files.into()),
                ("params", params.into()),
            ],
        )
    }

    // py: parser.py::Parser._parse_copy_parameters
    pub fn parse_copy_parameters(&mut self) -> Res<Vec<NodeId>> {
        self.reach("_parse_copy_parameters");
        let flags = self.flags;
        let comma = self.dialect.copy_params_are_csv;

        let mut options = Vec::new();
        while self.has_curr() && !self.peek(TokenType::R_PAREN) {
            let Some(option) = self.parse_var(true, None, false)? else {
                break;
            };
            let prev = self.prev_upper();

            // Different dialects might separate options and values by white space, "=" and "AS"
            self.match_(TokenType::EQ);
            self.match_(TokenType::ALIAS);

            let param = self.expression(Kind::CopyParameter, [("this", option.into())])?;

            if flags.copy_into_varlen_options.contains(&prev.as_str())
                && self.peek(TokenType::L_PAREN)
            {
                let values = self.parse_wrapped_options()?;
                self.ast.set(param, "expressions", values);
            } else if prev == "FILE_FORMAT" {
                // T-SQL's external file format case, Snowflake's possibly qualified format name
                let value = match self.parse_string()? {
                    Some(value) => Some(value),
                    None => self.parse_table_parts_default()?,
                };
                self.ast.set(param, "expression", value);
            } else if prev == "FORMAT"
                && self.prev().token_type == TokenType::ALIAS
                && self.match_texts(&["AVRO", "JSON"])
            {
                let name = format!("FORMAT AS {}", self.prev_upper());
                let name = self.ast.var(Name::Str(&name))?;
                self.ast.set(param, "this", name);
                let value = self.parse_field(false, None, false)?;
                self.ast.set(param, "expression", value);
            } else {
                let value = match self.parse_unquoted_field()? {
                    Some(value) => Some(value),
                    None => self.parse_bracket(None)?,
                };
                self.ast.set(param, "expression", value);
            }

            options.push(param);

            if comma {
                self.match_(TokenType::COMMA);
            }
        }
        Ok(options)
    }

    // py: parser.py::Parser._parse_wrapped_options
    pub fn parse_wrapped_options(&mut self) -> Res<Vec<NodeId>> {
        self.reach("_parse_wrapped_options");
        self.match_(TokenType::EQ);
        self.match_(TokenType::L_PAREN);

        let mut options = Vec::new();
        while self.has_curr() && !self.match_(TokenType::R_PAREN) {
            let parsed = match self.match_text_seq(&["FORMAT_NAME", "="]) {
                true => vec![self.parse_format_name()?],
                false => self.parse_property()?,
            };
            if parsed.is_empty() {
                self.raise_error("Unable to parse option")?;
                break;
            }
            options.extend(parsed);
        }
        Ok(options)
    }

    // py: parser.py::Parser._parse_format_name
    fn parse_format_name(&mut self) -> Res<NodeId> {
        let this = self.ast.var(Name::Str("FORMAT_NAME"))?;
        let value = match self.parse_string()? {
            Some(value) => Some(value),
            None => self.parse_table_parts_default()?,
        };
        self.expression(
            Kind::Property,
            [("this", this.into()), ("value", value.into())],
        )
    }

    // py: parser.py::Parser._parse_credentials
    pub fn parse_credentials(&mut self) -> Res {
        self.reach("_parse_credentials");
        let expr = self.expression(Kind::Credentials, [])?;

        if self.match_text_seq(&["STORAGE_INTEGRATION", "="]) {
            let value = self.parse_field(false, None, false)?;
            self.ast.set(expr, "storage", value);
        }
        if self.match_text_seq(&["CREDENTIALS"]) {
            // Snowflake case: CREDENTIALS = (...), Redshift case: CREDENTIALS <string>
            let value: Value = match self.match_(TokenType::EQ) {
                true => self.parse_wrapped_options()?.into(),
                false => self.parse_field(false, None, false)?.into(),
            };
            self.ast.set(expr, "credentials", value);
        }
        if self.match_text_seq(&["ENCRYPTION"]) {
            let value = self.parse_wrapped_options()?;
            self.ast.set(expr, "encryption", value);
        }
        if self.match_text_seq(&["IAM_ROLE"]) {
            let value = match self.match_(TokenType::DEFAULT) {
                true => {
                    let text = self.prev_text();
                    Some(self.ast.var(Name::Str(&text))?)
                }
                false => self.parse_field(false, None, false)?,
            };
            self.ast.set(expr, "iam_role", value);
        }
        if self.match_text_seq(&["REGION"]) {
            let value = self.parse_field(false, None, false)?;
            self.ast.set(expr, "region", value);
        }
        Ok(Some(expr))
    }

    // py: parser.py::Parser._parse_analyze
    pub fn parse_analyze(&mut self) -> Res<NodeId> {
        self.reach("_parse_analyze");
        let start = self.prev().clone();
        // https://duckdb.org/docs/sql/statements/analyze
        if !self.has_curr() {
            return self.expression(Kind::Analyze, []);
        }

        let flags = self.flags;
        let mut options = Vec::new();
        while self.match_texts(flags.analyze_styles) {
            let style = self.prev_upper();
            options.push(match style.as_str() {
                "BUFFER_USAGE_LIMIT" => {
                    let number = self.parse_number()?;
                    let text = number.map_or("None", |number| self.ast.name(number));
                    Value::from(format!("BUFFER_USAGE_LIMIT {text}"))
                }
                _ => Value::from(style),
            });
        }

        let mut tables: Vec<NodeId> = Vec::new();
        let mut inner = None;
        let mut kind = self.has_curr().then(|| self.curr_upper());

        if self.match_(TokenType::TABLE) {
            tables = self.parse_csv(Self::parse_table_parts_default)?;
        } else if self.match_(TokenType::INDEX) {
            tables.extend(self.parse_table_parts_default()?);
        } else if self.match_text_seq(&["TABLES"]) {
            if self.match_any(&[TokenType::FROM, TokenType::IN]) {
                kind = kind.map(|kind| format!("{kind} {}", self.prev_upper()));
                tables.extend(self.parse_table(TableArgs {
                    schema: true,
                    is_db_reference: true,
                    ..Default::default()
                })?);
            }
        } else if self.match_text_seq(&["DATABASE"]) {
            tables.extend(self.parse_table(TableArgs {
                schema: true,
                is_db_reference: true,
                ..Default::default()
            })?);
        } else if self.match_text_seq(&["CLUSTER"]) {
            tables.extend(self.parse_table(TableArgs::default())?);
        } else if self.match_texts(&ANALYZE_EXPRESSIONS) {
            // Try matching inner expr keywords before falling back to parse table.
            kind = None;
            inner = self.parse_analyze_expression()?;
        } else {
            // Empty kind  https://prestodb.io/docs/current/sql/analyze.html
            kind = None;
            tables = self.parse_csv(Self::parse_table_parts_default)?;
        }

        let partition = self.try_parse(false, Option::is_some, Self::parse_partition)?;
        if partition.is_none() && self.match_texts(flags.partition_keywords) {
            return self.parse_as_command(&start);
        }

        // https://docs.starrocks.io/docs/sql-reference/sql-statements/cbo_stats/ANALYZE_TABLE/
        let mode = (self.match_text_seq(&["WITH", "SYNC", "MODE"])
            || self.match_text_seq(&["WITH", "ASYNC", "MODE"]))
        .then(|| {
            let word = self.token(self.index - 2).text.to_uppercase();
            format!("WITH {word} MODE")
        });

        if self.match_texts(&ANALYZE_EXPRESSIONS) {
            inner = self.parse_analyze_expression()?;
        }

        let properties = self.parse_properties(false)?;
        self.expression(
            Kind::Analyze,
            [
                ("kind", kind.into()),
                ("tables", tables.into()),
                ("mode", mode.into()),
                ("partition", partition.into()),
                ("properties", properties.into()),
                ("expression", inner.into()),
                ("options", Value::List(options)),
            ],
        )
    }

    /// The `ANALYZE_EXPRESSION_PARSERS` entry of the keyword just matched.
    // py: parser.py::Parser.ANALYZE_EXPRESSION_PARSERS
    fn parse_analyze_expression(&mut self) -> Res {
        match self.prev_upper().as_str() {
            "ALL" | "PREDICATE" => self.parse_analyze_columns(),
            "COMPUTE" | "ESTIMATE" => self.parse_analyze_statistics(),
            "DELETE" => self.parse_analyze_delete(),
            "LIST" => self.parse_analyze_list(),
            "VALIDATE" => self.parse_analyze_validate(),
            _ => self.parse_analyze_histogram(),
        }
    }

    // py: parser.py::Parser._parse_analyze_statistics
    fn parse_analyze_statistics(&mut self) -> Res {
        self.reach("_parse_analyze_statistics");
        let mut this = None;
        let kind = self.prev_upper();
        let option = self.match_text_seq(&["DELTA"]).then(|| self.prev_upper());
        let mut expressions = Vec::new();

        if !self.match_text_seq(&["STATISTICS"]) {
            self.raise_error("Expecting token STATISTICS")?;
        }

        if self.match_text_seq(&["NOSCAN"]) {
            this = Some("NOSCAN");
        } else if self.match_(TokenType::FOR) {
            if self.match_text_seq(&["ALL", "COLUMNS"]) {
                this = Some("FOR ALL COLUMNS");
            }
            if self.match_text_seq(&["COLUMNS"]) {
                this = Some("FOR COLUMNS");
                expressions = self.parse_csv(Self::parse_column_reference)?;
            }
        } else if self.match_text_seq(&["SAMPLE"]) {
            let sample = self.parse_number()?;
            let percent = self.match_(TokenType::PERCENT).then(|| self.prev_upper());
            expressions = vec![self.expression(
                Kind::AnalyzeSample,
                [("sample", sample.into()), ("kind", percent.into())],
            )?];
        }

        self.expression(
            Kind::AnalyzeStatistics,
            [
                ("kind", kind.into()),
                ("option", option.into()),
                ("this", this.map(str::to_owned).into()),
                ("expressions", expressions.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_analyze_validate
    fn parse_analyze_validate(&mut self) -> Res {
        self.reach("_parse_analyze_validate");
        let mut kind = None;
        let mut this = None;
        let mut expression = None;
        if self.match_text_seq(&["REF", "UPDATE"]) {
            kind = Some("REF");
            this = Some("UPDATE".to_owned());
            if self.match_text_seq(&["SET", "DANGLING", "TO", "NULL"]) {
                this = Some("UPDATE SET DANGLING TO NULL".to_owned());
            }
        } else if self.match_text_seq(&["STRUCTURE"]) {
            kind = Some("STRUCTURE");
            if self.match_text_seq(&["CASCADE", "FAST"]) {
                this = Some("CASCADE FAST".to_owned());
            } else if self.match_text_seq(&["CASCADE", "COMPLETE"])
                && self.match_texts(&["ONLINE", "OFFLINE"])
            {
                this = Some(format!("CASCADE COMPLETE {}", self.prev_upper()));
                expression = self.parse_into_clause()?;
            }
        }
        self.expression(
            Kind::AnalyzeValidate,
            [
                ("kind", kind.map(str::to_owned).into()),
                ("this", this.into()),
                ("expression", expression.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_analyze_columns
    fn parse_analyze_columns(&mut self) -> Res {
        self.reach("_parse_analyze_columns");
        let this = self.prev_upper();
        if !self.match_text_seq(&["COLUMNS"]) {
            return Ok(None);
        }
        let this = format!("{this} {}", self.prev_upper());
        self.expression(Kind::AnalyzeColumns, [("this", this.into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_analyze_delete
    fn parse_analyze_delete(&mut self) -> Res {
        self.reach("_parse_analyze_delete");
        let kind = self.match_text_seq(&["SYSTEM"]).then(|| self.prev_upper());
        if !self.match_text_seq(&["STATISTICS"]) {
            return Ok(None);
        }
        self.expression(Kind::AnalyzeDelete, [("kind", kind.into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_analyze_list
    fn parse_analyze_list(&mut self) -> Res {
        self.reach("_parse_analyze_list");
        if !self.match_text_seq(&["CHAINED", "ROWS"]) {
            return Ok(None);
        }
        let into = self.parse_into_clause()?;
        self.expression(Kind::AnalyzeListChainedRows, [("expression", into.into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_analyze_histogram
    fn parse_analyze_histogram(&mut self) -> Res {
        self.reach("_parse_analyze_histogram");
        let this = self.prev_upper();
        let mut expression = None;
        let mut expressions = Vec::new();
        let mut update_options = None;

        if self.match_text_seq(&["HISTOGRAM", "ON"]) {
            expressions = self.parse_csv(Self::parse_column_reference)?;
            let mut with_expressions = Vec::new();
            while self.match_(TokenType::WITH) {
                if self.match_texts(&["SYNC", "ASYNC"]) {
                    if self.peek_texts(&["MODE"]) {
                        with_expressions.push(Value::from(format!("{} MODE", self.prev_upper())));
                        self.advance();
                    }
                } else {
                    let buckets = self.parse_number()?;
                    if self.match_text_seq(&["BUCKETS"]) {
                        let text = buckets.map_or("None", |number| self.ast.name(number));
                        with_expressions.push(Value::from(format!("{text} BUCKETS")));
                    }
                }
            }
            if !with_expressions.is_empty() {
                expression = Some(self.expression(
                    Kind::AnalyzeWith,
                    [("expressions", Value::List(with_expressions))],
                )?);
            }

            if self.match_texts(&["MANUAL", "AUTO"]) && self.peek(TokenType::UPDATE) {
                update_options = Some(self.prev_upper());
                self.advance();
            } else if self.match_text_seq(&["USING", "DATA"]) {
                let data = self.parse_string()?;
                expression = Some(self.expression(Kind::UsingData, [("this", data.into())])?);
            }
        }

        self.expression(
            Kind::AnalyzeHistogram,
            [
                ("this", this.into()),
                ("expressions", expressions.into()),
                ("expression", expression.into()),
                ("update_options", update_options.into()),
            ],
        )
        .map(Some)
    }
}
