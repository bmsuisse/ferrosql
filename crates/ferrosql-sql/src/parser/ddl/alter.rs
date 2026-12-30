//! `ALTER`.

use super::{Parser, Res, after};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::{Entry, ParserClass};
use crate::parser::query::TableArgs;
use crate::parser::statement::SelectArgs;
use crate::parsers::{Key, Table, listed};
use crate::tokens::TokenType;

impl Parser {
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
                return node!(
                    self,
                    Kind::Alter,
                    this,
                    kind,
                    exists,
                    actions,
                    only,
                    options,
                    cluster,
                    not_valid,
                    check,
                    cascade,
                    iceberg
                )
                .map(Some);
            }
        }
        self.parse_as_command(&start).map(Some)
    }

    fn try_parse_properties(&mut self) -> Res<Vec<NodeId>> {
        let found = self.try_parse(false, Option::is_some, |p| p.parse_properties(false))?;
        Ok(found.map_or_else(Vec::new, |found| {
            crate::ast::nodes(&self.ast, found, "expressions")
        }))
    }

    fn alter_entry(&self, name: &str) -> Option<Entry<ParserClass>> {
        self.class
            .entry(|flags| flags.alter_parsers, name)
            .filter(|entry| !matches!(entry, Entry::Null))
    }

    /// Matches an ALTER keyword and returns it.
    fn match_alter_parser(&mut self) -> Option<String> {
        let name = self.curr_upper();
        if self.alter_entry(&name).is_none() || !self.match_texts(&[name.as_str()]) {
            return None;
        }
        Some(name)
    }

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
                self.parse_csv(|p| {
                    // T-SQL: `DROP COLUMN a, COLUMN b`
                    if p.is_tsql() {
                        p.match_(TokenType::COLUMN);
                    }
                    p.parse_column()
                })?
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
                return node!(p, Kind::AddPartition, exists, this, location).map(Some);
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
                return node!(
                    self,
                    Kind::AlterColumn,
                    this = column,
                    drop = true,
                    allow_null = true,
                    exists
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
                return node!(
                    self,
                    Kind::AlterColumn,
                    this = column,
                    dtype,
                    collate,
                    using,
                    exists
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
            return node!(
                self,
                Kind::AlterSortKey,
                expressions = columns,
                compound = none_or(compound)
            );
        }
        self.match_texts(&["AUTO", "NONE"]);
        let text = self.prev_upper();
        let var = self.var_of(&text)?;
        node!(
            self,
            Kind::AlterSortKey,
            this = var,
            compound = none_or(compound)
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
        node!(self, Kind::DropPartition, expressions = partitions, exists)
    }

    // py: parser.py::Parser._parse_alter_table_rename
    pub fn parse_alter_table_rename_base(&mut self) -> Res {
        self.reach("_parse_alter_table_rename");
        // DuckDB's `COLUMN` is optional too: `RENAME a TO b`, `RENAME s.a TO b`.
        let bare_column = self.class.lineage().contains(&ParserClass::DuckDB)
            && (self.next_type() == TokenType::DOT
                || self.next_token().text.eq_ignore_ascii_case("TO"));
        if self.match_(TokenType::COLUMN)
            || ((!self.flags.alter_rename_requires_column || bare_column)
                && !self.peek_text_seq(&["TO"]))
        {
            let exists = Value::Bool(self.parse_exists(false));
            let old = self.parse_column()?;
            let to = self.match_text_seq(&["TO"]);
            let new = self.parse_column()?;
            let (Some(old), true, Some(new)) = (old, to, new) else {
                return Ok(None);
            };
            return node!(self, Kind::RenameColumn, this = old, to = new, exists).map(Some);
        }
        self.match_text_seq(&["TO"]);
        let table = self.parse_table_schema()?;
        self.node_of(Kind::AlterRename, table).map(Some)
    }

    // py: parser.py::Parser._parse_alter_table_set
    pub fn parse_alter_table_set_base(&mut self) -> Res<NodeId> {
        self.reach("_parse_alter_table_set");
        let alter = node!(self, Kind::AlterSet)?;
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
        } else if self.match_texts(&["LOGGED", "UNLOGGED", "EXTERNAL"]) {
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
        self.ast.set(alter, name, value);
        Ok(alter)
    }
}

fn none_or(given: bool) -> Value {
    match given {
        true => Value::Bool(true),
        false => Value::None,
    }
}
