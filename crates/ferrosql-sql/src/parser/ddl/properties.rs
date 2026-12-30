//! Properties of `CREATE` and `ALTER`.

use super::{Parser, PropertyArgs, Res};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::{Entry, ParserClass};
use crate::parser::query::TableArgs;
use crate::parsers::bigquery::base_sql;
use crate::parsers::{Key, Table, listed};
use crate::tokens::TokenType;

impl Parser {
    // py: parser.py::Parser._parse_on_property
    pub fn parse_on_property_base(&mut self) -> Res {
        self.reach("_parse_on_property");
        if self.match_text_seq(&["COMMIT", "PRESERVE", "ROWS"]) {
            return Ok(Some(make!(self.ast, Kind::OnCommitProperty)));
        }
        if self.match_text_seq(&["COMMIT", "DELETE", "ROWS"]) {
            return Ok(Some(make!(self.ast, Kind::OnCommitProperty, delete = true)));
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
            self.note_properties(
                &found,
                &[
                    Kind::OnCommitProperty,
                    Kind::SecureProperty,
                    Kind::WithDataProperty,
                ],
            );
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

    /// Matches a property keyword and returns it.
    fn match_property_name(&mut self) -> Option<String> {
        if !self.peek_property_name() {
            return None;
        }
        self.advance();
        Some(self.prev_upper())
    }

    pub(super) fn peek_property_name(&self) -> bool {
        let name = self.curr_upper();
        self.peek_texts(&[name.as_str()])
            // In T-SQL `AS SET ..` starts a body, it is no Teradata `SET` property.
            && !(name == "SET" && self.is_tsql())
            && !matches!(
                self.class
                    .entry(|flags| flags.property_parsers, name.as_str()),
                None | Some(Entry::Null)
            )
    }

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
        // Dropping the word would turn `NO CYCLE` into `CYCLE`.
        if self.curr_upper() == "NO" && self.negates_sequence_option(self.index + 1) {
            return Ok(Vec::new());
        }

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

    /// Whether the token at `index` follows `NO` in a sequence option, like `NO CYCLE`.
    fn negates_sequence_option(&self, index: isize) -> bool {
        let token = usize::try_from(index).ok().and_then(|i| self.tokens.get(i));
        token.is_some_and(|token| {
            let options = ["CYCLE", "CACHE", "MAXVALUE", "MINVALUE"];
            options
                .iter()
                .any(|option| token.text.eq_ignore_ascii_case(option))
        })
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
            return node!(self, Kind::CopyGrantsProperty).map(Some);
        }
        self.retreat(self.index - 1);
        Ok(None)
    }

    // py: parser.py::Parser._parse_sequence_properties
    pub(crate) fn parse_sequence_properties(&mut self) -> Res {
        self.reach("_parse_sequence_properties");
        let flags = self.flags;
        let sequence = make!(self.ast, Kind::SequenceProperties);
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

    /// Parses a key-value property with a custom value parser.
    pub(crate) fn parse_key_value_property_with(
        &mut self,
        parse_value: impl FnOnce(&mut Self) -> Res,
    ) -> Res {
        self.reach("_parse_key_value_property");
        // As a column, T-SQL's `IF` would parse the statement it starts
        if self.is_tsql() && self.curr_upper() == "IF" {
            return Ok(None);
        }
        let index = self.index;
        let mut key = self.parse_column()?;
        if !self.match_(TokenType::EQ) {
            self.retreat(index);
            return Ok(None);
        }

        // A dotted key is a Dot node; any other column is a Var.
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
        node!(self, Kind::Property, this = key, value).map(Some)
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

    // py: parser.py::Parser.PROPERTY_PARSERS
    fn root_property(&mut self, name: &str, args: &PropertyArgs) -> Res<Vec<NodeId>> {
        if let Some(kind) = assigned_property(name) {
            return Ok(vec![self.parse_property_assignment(kind, args)?]);
        }
        if let Some(kind) = bare_property(name) {
            return Ok(vec![node!(self, kind)?]);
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
                true => Some(node!(self, Kind::CalledOnNullInputProperty)?),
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
            "DETERMINISTIC" | "IMMUTABLE" => {
                let property = self.stability("IMMUTABLE")?;
                self.note_spark(property);
                Some(property)
            }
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
                Some(node!(self, Kind::FallbackProperty, no, protection)?)
            }
            "FREESPACE" => {
                self.match_(TokenType::EQ);
                let this = self.parse_number()?;
                let percent = Value::Bool(self.match_(TokenType::PERCENT));
                Some(node!(self, Kind::FreespaceProperty, this, percent)?)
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
                Some(node!(self, Kind::LogProperty, no)?)
            }
            "MERGEBLOCKRATIO" => Some(self.parse_mergeblockratio(args)?),
            "MODIFIES" => self.parse_sql_read_write(&["SQL", "DATA"], "MODIFIES SQL DATA")?,
            "READS" => self.parse_sql_read_write(&["SQL", "DATA"], "READS SQL DATA")?,
            "MULTISET" => Some(node!(self, Kind::SetProperty, multi = true)?),
            "SET" => Some(node!(self, Kind::SetProperty, multi = false)?),
            "NO" => {
                if self.match_text_seq(&["PRIMARY", "INDEX"]) {
                    Some(make!(self.ast, Kind::NoPrimaryIndexProperty))
                } else if self.negates_sequence_option(self.index) {
                    self.retreat(self.index - 1);
                    self.parse_sequence_properties()?
                } else {
                    self.parse_sql_read_write(&["SQL"], "NO SQL")?
                }
            }
            "ON" => self.parse_on_property()?,
            "ORDER BY" => self.parse_order(None, true, false)?,
            "PARTITION" => self.parse_partitioned_of()?,
            "PARTITION BY" | "PARTITIONED BY" | "PARTITIONED_BY" => {
                let property = self.parse_partitioned_by()?;
                if name == "PARTITIONED BY" {
                    self.note_properties(&[property], &[Kind::PartitionedByProperty]);
                }
                Some(property)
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
            Some(node!(
                self,
                Kind::InputOutputFormat,
                input_format = input,
                output_format = output
            )?)
        } else if let Some(name) = self.parse_var_or_string(false)? {
            Some(name)
        // Numbers are taken by the branch above.
        } else {
            self.parse_id_var_default()?
        };
        node!(self, Kind::FileFormatProperty, this, hive_format = true)
    }

    // py: parser.py::Parser._parse_character_set
    fn parse_character_set(&mut self, default: bool) -> Res<NodeId> {
        self.reach("_parse_character_set");
        self.match_(TokenType::EQ);
        let this = self.parse_var_or_string(false)?;
        node!(self, Kind::CharacterSetProperty, this, default)
    }

    // py: parser.py::Parser._parse_sortkey
    fn parse_sortkey(&mut self, compound: bool) -> Res<NodeId> {
        self.reach("_parse_sortkey");
        let this = self.parse_wrapped_id_vars(false)?;
        node!(self, Kind::SortKeyProperty, this, compound)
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
        node!(self, Kind::ChecksumProperty, on, default)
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
        node!(
            self,
            Kind::ClusteredByProperty,
            expressions,
            sorted_by,
            buckets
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
        node!(
            self,
            Kind::DataBlocksizeProperty,
            size,
            units,
            default = args.get("default"),
            minimum = args.get("minimum"),
            maximum = args.get("maximum")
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
        node!(
            self,
            Kind::BlockCompressionProperty,
            always,
            manual,
            never,
            default,
            autotemp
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
        node!(self, Kind::IsolatedLoadingProperty, no, concurrent, target).map(Some)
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
        let kind = if self.match_text_seq(&["STREAMING", "TABLE"]) {
            "STREAMING TABLE"
        } else if self.match_text_seq(&["EXTERNAL", "TABLE"]) {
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
        // `FULL`, `SYNC` or `ASYNC`, which sqlglot reads as an alias of the view
        let mut mode = None;
        if let Some(alias) = this.and_then(|this| self.ast.child(this, "alias")) {
            let word = self.ast.alias_or_name(alias).to_owned();
            if ["FULL", "SYNC", "ASYNC"]
                .iter()
                .any(|mode| word.eq_ignore_ascii_case(mode))
            {
                self.ast.pop(alias);
                mode = Some(self.ast.var(crate::expressions::Name::Str(&word))?);
            } else {
                return self.parse_as_command(&start).map(Some);
            }
        }
        if mode.is_none() && self.match_texts(&["FULL", "SYNC", "ASYNC"]) {
            let word = self.prev().text.clone();
            mode = Some(self.ast.var(crate::expressions::Name::Str(&word))?);
        }
        if self.has_curr() && self.curr_type() != TokenType::SEMICOLON {
            return self.parse_as_command(&start).map(Some);
        }
        node!(self, Kind::Refresh, this, kind, mode).map(Some)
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
        node!(
            self,
            Kind::PartitionBoundSpec,
            this,
            expression,
            from_expressions = from,
            to_expressions = to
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
        node!(self, Kind::PartitionedOfProperty, this, expression).map(Some)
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
        node!(self, Kind::WithDataProperty, no, statistics)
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
            options.push(node!(self, Kind::Property, this, value)?);
        }
        node!(
            self,
            Kind::LikeProperty,
            this = table,
            expressions = options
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
                let schema = node!(self, Kind::Schema, this = "TABLE", expressions = columns)?;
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
        node!(self, Kind::ReturnsProperty, this = value, is_table, null)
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
            return Ok(make!(self.ast, Kind::VolatileProperty));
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
        let prop = node!(self, Kind::WithSystemVersioningProperty, on = true, with_)?;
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
        let prop = node!(self, Kind::DataDeletionProperty, on)?;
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
        node!(
            self,
            Kind::DistributedByProperty,
            expressions,
            kind,
            buckets,
            order
        )
    }

    // py: parser.py::Parser._parse_mergeblockratio
    fn parse_mergeblockratio(&mut self, args: &PropertyArgs) -> Res<NodeId> {
        self.reach("_parse_mergeblockratio");
        if self.match_(TokenType::EQ) {
            let this = self.parse_number()?;
            let percent = Value::Bool(self.match_(TokenType::PERCENT));
            return node!(self, Kind::MergeBlockRatioProperty, this, percent);
        }
        let or_false = |value: Value| match value {
            Value::None => Value::Bool(false),
            value => value,
        };
        node!(
            self,
            Kind::MergeBlockRatioProperty,
            no = or_false(args.get("no")),
            default = or_false(args.get("default"))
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
            let found = self.parse_wrapped_properties()?;
            self.note_properties(
                &found,
                &[
                    Kind::FileFormatProperty,
                    Kind::LocationProperty,
                    Kind::Property,
                ],
            );
            return Ok(found);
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
    pub(super) fn parse_definer_base(&mut self) -> Res {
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
        let user = base_sql(self, user)?;
        let this = format!("{user}@{host}");
        Ok(Some(make!(self.ast, Kind::DefinerProperty, this)))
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
        node!(self, Kind::SerdeProperties, expressions, with_).map(Some)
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
            return node!(
                self,
                Kind::RowFormatSerdeProperty,
                this,
                serde_properties = serde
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
                settings.push(node!(self, Kind::DictSubProperty, this = key, value)?);
            }
            self.match_(TokenType::R_PAREN);
        }
        self.match_r_paren(None)?;
        let kind = kind.map_or(Value::None, |kind| self.ast.get(kind, "this").clone());
        node!(self, Kind::DictProperty, this, kind, settings)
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
        node!(self, Kind::DictRange, this, min, max)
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
}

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
