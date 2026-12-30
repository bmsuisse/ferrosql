//! Column and schema constraints.

use super::{Parser, Res};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::{Entry, ParserClass};
use crate::parsers::{Key, Table, listed};
use crate::tokens::TokenType;

impl Parser {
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
            // `IF` of the next T-SQL statement is no function
            if self.reserved() {
                break;
            }
            let constraint = match self.parse_unnamed_constraint(None)? {
                Some(constraint) => Some(constraint),
                None => self.parse_function(false, true, false)?,
            };
            let Some(constraint) = constraint else { break };
            constraints.push(constraint);
        }
        node!(
            self,
            Kind::Constraint,
            this = name,
            expressions = constraints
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

    /// Runs the constraint parser for `name`, after its keyword.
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
            "CASESPECIFIC" => node!(self, Kind::CaseSpecificColumnConstraint, not_ = false)?,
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
            "NULL" => node!(self, Kind::NotNullColumnConstraint, allow_null = true)?,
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
            "UPPERCASE" => node!(self, Kind::UppercaseColumnConstraint)?,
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
        node!(self, kind, this, expression).map(Some)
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
            return Ok(make!(
                self.ast,
                Kind::GeneratedAsIdentityColumnConstraint,
                start,
                increment,
                this = false,
                order = order.map_or(Value::None, Value::Bool)
            ));
        }
        Ok(make!(self.ast, Kind::AutoIncrementColumnConstraint))
    }

    // py: parser.py::Parser._parse_check_constraint
    pub(super) fn parse_check_constraint_base(&mut self) -> Res {
        self.reach("_parse_check_constraint");
        if !self.peek(TokenType::L_PAREN) {
            return Ok(None);
        }
        let this = self.parse_wrapped(false, |p| p.parse_assignment())?;
        let enforced = Value::Bool(self.match_text_seq(&["ENFORCED"]));
        node!(self, Kind::CheckColumnConstraint, this, enforced).map(Some)
    }

    // py: parser.py::Parser._parse_generated_as_identity
    pub fn parse_generated_as_identity_base(&mut self) -> Res<NodeId> {
        self.reach("_parse_generated_as_identity");
        let this = if self.match_text_seq(&["BY", "DEFAULT"]) {
            let on_null = self.match_pair(TokenType::ON, TokenType::NULL);
            node!(
                self,
                Kind::GeneratedAsIdentityColumnConstraint,
                this = false,
                on_null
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
            return node!(self, Kind::GeneratedAsRowColumnConstraint, start, hidden);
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
                    self.ast.set(this, name, value);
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
                self.ast
                    .set(this, "start", Value::from(args.first().copied()));
                self.ast
                    .set(this, "increment", Value::from(args.get(1).copied()));
            }
            self.match_r_paren(None)?;
        }
        Ok(this)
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
            return node!(self, Kind::NotNullColumnConstraint, on_conflict).map(Some);
        }
        if self.match_text_seq(&["CASESPECIFIC"]) {
            return node!(self, Kind::CaseSpecificColumnConstraint, not_ = true).map(Some);
        }
        if self.match_text_seq(&["FOR", "REPLICATION"]) {
            return node!(self, Kind::NotForReplicationColumnConstraint).map(Some);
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
        node!(
            self,
            Kind::UniqueColumnConstraint,
            nulls,
            this,
            index_type,
            on_conflict,
            options
        )
    }

    // py: parser.py::Parser._parse_key_constraint_options
    pub(crate) fn parse_key_constraint_options(&mut self) -> Res<Value> {
        self.reach("_parse_key_constraint_options");
        let flags = self.flags;
        let mut options = Vec::new();
        while self.has_curr() {
            // T-SQL: `PRIMARY KEY CLUSTERED` without a column list (docs/fixes.md).
            if self.is_tsql()
                && self.next_type() != TokenType::L_PAREN
                && self.match_texts(&["CLUSTERED", "NONCLUSTERED"])
            {
                options.push(self.prev_upper().into());
            } else if self.match_(TokenType::ON) {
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
        node!(
            self,
            Kind::Reference,
            this,
            expressions = Value::None,
            options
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
        node!(
            self,
            Kind::PeriodForSystemTimeConstraint,
            this = ids.first().copied(),
            expression = ids.get(1).copied()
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
            return node!(
                self,
                Kind::PrimaryKeyColumnConstraint,
                desc,
                on_conflict,
                options
            );
        }
        let expressions =
            self.parse_wrapped_csv(wrapped_optional, |p| p.parse_primary_key_part())?;
        let include = self.parse_index_params()?;
        let options = self.parse_key_constraint_options()?;
        node!(self, Kind::PrimaryKey, this, expressions, include, options)
    }
}
