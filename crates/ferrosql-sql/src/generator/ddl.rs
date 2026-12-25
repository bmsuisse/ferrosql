//! `CREATE`, `DROP`, `ALTER`, schemas and their constraints.

use super::{Expressions, Generator, Identify, Sql, SqlFn, is_space};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::PropertiesLocation;
use crate::tokens::TokenType;

/// Transforms that are a keyword before `this`.
const PREFIXED: &[(Kind, &str)] = &[
    (Kind::CharacterSetColumnConstraint, "CHARACTER SET "),
    (Kind::CollateColumnConstraint, "COLLATE "),
    (Kind::CommentColumnConstraint, "COMMENT "),
    (Kind::DateFormatColumnConstraint, "FORMAT "),
    (Kind::DefaultColumnConstraint, "DEFAULT "),
    (Kind::EncodeColumnConstraint, "ENCODE "),
    (Kind::InlineLengthColumnConstraint, "INLINE LENGTH "),
    (Kind::OnUpdateColumnConstraint, "ON UPDATE "),
    (Kind::PathColumnConstraint, "PATH "),
    (Kind::ProjectionPolicyColumnConstraint, "PROJECTION POLICY "),
    (Kind::SwapTable, "SWAP WITH "),
    (Kind::TitleColumnConstraint, "TITLE "),
    (Kind::TriggerExecute, "EXECUTE FUNCTION "),
    (Kind::UsingData, "USING DATA "),
];

/// Transforms that are fixed text.
const CONSTANT: &[(Kind, &str)] = &[
    (Kind::BinaryColumnConstraint, "BINARY"),
    (Kind::InvisibleColumnConstraint, "INVISIBLE"),
    (
        Kind::NotForReplicationColumnConstraint,
        "NOT FOR REPLICATION",
    ),
    (Kind::UppercaseColumnConstraint, "UPPERCASE"),
    (Kind::ZeroFillColumnConstraint, "ZEROFILL"),
];

fn found(table: &'static [(Kind, &str)], kind: Kind) -> Option<&'static str> {
    let entry = table.iter().find(|(entry, _)| *entry == kind);
    entry.map(|(_, text)| *text)
}

fn prefixed_entry(generator: &mut Generator, id: NodeId) -> Sql {
    let prefix = found(PREFIXED, generator.ast[id].kind).unwrap_or_default();
    Ok(format!("{prefix}{}", generator.sql_key(id, "this")?))
}

fn constant_entry(generator: &mut Generator, id: NodeId) -> Sql {
    let text = found(CONSTANT, generator.ast[id].kind);
    Ok(text.unwrap_or_default().to_owned())
}

/// The statement and constraint entries of `Generator.TRANSFORMS`.
// py: generator.py::Generator.TRANSFORMS
pub(super) fn transform(kind: Kind) -> Option<SqlFn> {
    if found(PREFIXED, kind).is_some() {
        return Some(prefixed_entry);
    }
    if found(CONSTANT, kind).is_some() {
        return Some(constant_entry);
    }
    Some(match kind {
        Kind::AssumeColumnConstraint => |g, id| Ok(format!("ASSUME ({})", g.sql_key(id, "this")?)),
        Kind::CaseSpecificColumnConstraint => |g, id| {
            let not = if g.flag(id, "not_") { "NOT " } else { "" };
            Ok(format!("{not}CASESPECIFIC"))
        },
        Kind::ClusteredColumnConstraint => |g, id| g.indexed_constraint("CLUSTERED", id),
        Kind::NonClusteredColumnConstraint => |g, id| g.indexed_constraint("NONCLUSTERED", id),
        Kind::EphemeralColumnConstraint => |g, id| {
            let this = match g.ast.get(id, "this").truthy() {
                true => format!(" {}", g.sql_key(id, "this")?),
                false => String::new(),
            };
            Ok(format!("EPHEMERAL{this}"))
        },
        Kind::ExcludeColumnConstraint => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("EXCLUDE {}", this.trim_start_matches(is_space)))
        },
        Kind::PartitionedByBucket => |g, id| g.binary_call("BUCKET", id),
        Kind::PartitionByTruncate => |g, id| g.binary_call("TRUNCATE", id),
        _ => return None,
    })
}

/// The DDL methods of `generator.py`.
pub(super) fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Create => Generator::create_sql,
        Kind::Drop => Generator::drop_sql,
        Kind::Alter => Generator::alter_sql,
        Kind::Schema => Generator::schema_sql,
        Kind::ColumnPosition => Generator::columnposition_sql,
        Kind::ColumnConstraint => Generator::columnconstraint_sql,
        Kind::ComputedColumnConstraint => Generator::computedcolumnconstraint_sql,
        Kind::AutoIncrementColumnConstraint => |g, _| Ok(g.token_sql(TokenType::AUTO_INCREMENT)),
        Kind::CompressColumnConstraint => Generator::compresscolumnconstraint_sql,
        Kind::GeneratedAsIdentityColumnConstraint => {
            Generator::generatedasidentitycolumnconstraint_sql
        }
        Kind::GeneratedAsRowColumnConstraint => Generator::generatedasrowcolumnconstraint_sql,
        Kind::PeriodForSystemTimeConstraint => Generator::periodforsystemtimeconstraint_sql,
        Kind::NotNullColumnConstraint => Generator::notnullcolumnconstraint_sql,
        Kind::PrimaryKeyColumnConstraint => Generator::primarykeycolumnconstraint_sql,
        Kind::UniqueColumnConstraint => Generator::uniquecolumnconstraint_sql,
        Kind::InOutColumnConstraint => Generator::inoutcolumnconstraint_sql,
        Kind::CheckColumnConstraint => Generator::checkcolumnconstraint_sql,
        Kind::IndexColumnConstraint => Generator::indexcolumnconstraint_sql,
        Kind::SequenceProperties => Generator::sequenceproperties_sql,
        Kind::TriggerProperties => Generator::triggerproperties_sql,
        Kind::TriggerReferencing => Generator::triggerreferencing_sql,
        Kind::TriggerEvent => Generator::triggerevent_sql,
        Kind::Clone => Generator::clone_sql,
        Kind::Heredoc => Generator::heredoc_sql,
        Kind::IndexParameters => Generator::indexparameters_sql,
        Kind::Index => Generator::index_sql,
        Kind::Partition => Generator::partition_sql,
        Kind::Constraint => Generator::constraint_sql,
        Kind::ForeignKey => Generator::foreignkey_sql,
        Kind::PrimaryKey => Generator::primarykey_sql,
        Kind::Reference => Generator::reference_sql,
        Kind::Return => |g, id| Ok(format!("RETURN {}", g.sql_key(id, "this")?)),
        Kind::UserDefinedFunction => Generator::userdefinedfunction_sql,
        Kind::MacroOverloads => |g, id| g.expressions(id, Expressions::flat("expressions")),
        Kind::MacroOverload => Generator::macrooverload_sql,
        Kind::Opclass => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("{this} {}", g.sql_key(id, "expression")?))
        },
        Kind::AlterColumn => Generator::altercolumn_sql,
        Kind::AlterIndex => Generator::alterindex_sql,
        Kind::AlterDistStyle => Generator::alterdiststyle_sql,
        Kind::AlterSortKey => Generator::altersortkey_sql,
        Kind::AlterRename => |g, id| g.alterrename_sql(id, true),
        Kind::RenameColumn => Generator::renamecolumn_sql,
        Kind::AlterSet => Generator::alterset_sql,
        Kind::DropPartition => Generator::droppartition_sql,
        Kind::DropPrimaryKey => |_, _| Ok("DROP PRIMARY KEY".to_owned()),
        Kind::AddConstraint => Generator::addconstraint_sql,
        Kind::ReplaceColumns => |g, id| {
            let items = g.expressions(id, Expressions::flat("expressions"))?;
            Ok(format!("REPLACE COLUMNS ({items})"))
        },
        Kind::AddPartition => Generator::addpartition_sql,
        Kind::ModifyColumn => Generator::modifycolumn_sql,
        _ => return None,
    })
}

fn word(on: bool, text: &'static str) -> &'static str {
    if on { text } else { "" }
}

/// A leading space unless `sql` is empty.
fn spaced(sql: String) -> String {
    match sql.is_empty() {
        true => sql,
        false => format!(" {sql}"),
    }
}

impl Generator {
    fn indexed_constraint(&mut self, name: &str, id: NodeId) -> Sql {
        let items = self.expressions(
            id,
            Expressions {
                indent: false,
                ..Expressions::key("this")
            },
        )?;
        Ok(format!("{name} ({items})"))
    }

    fn binary_call(&mut self, name: &str, id: NodeId) -> Sql {
        let args = [
            self.ast.get(id, "this").clone(),
            self.ast.get(id, "expression").clone(),
        ];
        self.func(name, &args)
    }

    // py: generator.py::Generator.token_sql
    pub(crate) fn token_sql(&self, token_type: TokenType) -> String {
        let found = self
            .flags
            .token_mapping
            .iter()
            .find(|(key, _)| *key == token_type);
        found.map_or_else(|| format!("{token_type:?}"), |(_, text)| (*text).to_owned())
    }

    // py: generator.py::Generator.columnposition_sql
    pub fn columnposition_sql(&mut self, id: NodeId) -> Sql {
        self.reach("columnposition_sql");
        let this = spaced(self.sql_key(id, "this")?);
        let position = self.sql_key(id, "position")?;
        Ok(format!("{position}{this}"))
    }

    // py: generator.py::Generator.columnconstraint_sql
    pub fn columnconstraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("columnconstraint_sql");
        let this = self.sql_key(id, "this")?;
        let kind = self.sql_key(id, "kind")?;
        let kind = kind.trim_matches(is_space);
        Ok(match this.is_empty() {
            true => kind.to_owned(),
            false => format!("CONSTRAINT {this} {kind}"),
        })
    }

    // py: generator.py::Generator.computedcolumnconstraint_sql
    pub fn computedcolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("computedcolumnconstraint_sql");
        let this = self.sql_key(id, "this")?;
        let persisted = if self.flag(id, "not_null") {
            " PERSISTED NOT NULL"
        } else {
            word(self.flag(id, "persisted"), " PERSISTED")
        };
        Ok(format!("AS {this}{persisted}"))
    }

    // py: generator.py::Generator.compresscolumnconstraint_sql
    pub fn compresscolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("compresscolumnconstraint_sql");
        let this = match self.ast.get(id, "this") {
            Value::List(_) => {
                let items = self.expressions(id, Expressions::flat("this"))?;
                self.wrap_sql(&items)
            }
            _ => self.sql_key(id, "this")?,
        };
        Ok(format!("COMPRESS {this}"))
    }

    // py: generator.py::Generator.generatedasidentitycolumnconstraint_sql
    pub fn generatedasidentitycolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("generatedasidentitycolumnconstraint_sql");
        let this = match self.ast.get(id, "this") {
            Value::None => String::new(),
            value if value.truthy() => " ALWAYS".to_owned(),
            _ => format!(" BY DEFAULT{}", word(self.flag(id, "on_null"), " ON NULL")),
        };
        // Python formats these four itself, so a node prints as the base dialect writes it
        let mut clauses = [String::new(), String::new(), String::new(), String::new()];
        for (clause, (key, words)) in clauses.iter_mut().zip([
            ("start", "START WITH "),
            ("increment", " INCREMENT BY "),
            ("minvalue", " MINVALUE "),
            ("maxvalue", " MAXVALUE "),
        ]) {
            let value = self.str_of(id, key)?;
            if !value.is_empty() {
                *clause = format!("{words}{value}");
            }
        }
        let [start, increment, minvalue, maxvalue] = clauses;
        let mut cycle = String::new();
        if !self.ast.get(id, "cycle").is_none() {
            cycle = format!("{} CYCLE", word(!self.flag(id, "cycle"), " NO"));
            if start.is_empty() && increment.is_empty() {
                cycle = cycle.trim_matches(is_space).to_owned();
            }
        }
        let mut options = String::new();
        if !start.is_empty() || !increment.is_empty() || !cycle.is_empty() {
            let all = format!("{start}{increment}{minvalue}{maxvalue}{cycle}");
            options = format!(" ({})", all.trim_matches(is_space));
        }
        let expression = self.sql_key(id, "expression")?;
        let expression = match expression.is_empty() {
            true => "IDENTITY".to_owned(),
            false => format!("({expression})"),
        };
        Ok(format!("GENERATED{this} AS {expression}{options}"))
    }

    // py: generator.py::Generator.generatedasrowcolumnconstraint_sql
    pub fn generatedasrowcolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("generatedasrowcolumnconstraint_sql");
        let start = if self.flag(id, "start") {
            "START"
        } else {
            "END"
        };
        let hidden = word(self.flag(id, "hidden"), " HIDDEN");
        Ok(format!("GENERATED ALWAYS AS ROW {start}{hidden}"))
    }

    // py: generator.py::Generator.periodforsystemtimeconstraint_sql
    pub fn periodforsystemtimeconstraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("periodforsystemtimeconstraint_sql");
        let this = self.sql_key(id, "this")?;
        let expression = self.sql_key(id, "expression")?;
        Ok(format!("PERIOD FOR SYSTEM_TIME ({this}, {expression})"))
    }

    // py: generator.py::Generator.notnullcolumnconstraint_sql
    pub fn notnullcolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("notnullcolumnconstraint_sql");
        let conflict = spaced(self.sql_key(id, "on_conflict")?);
        let not = word(!self.flag(id, "allow_null"), "NOT ");
        Ok(format!("{not}NULL{conflict}"))
    }

    // py: generator.py::Generator.primarykeycolumnconstraint_sql
    pub fn primarykeycolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("primarykeycolumnconstraint_sql");
        let conflict = spaced(self.sql_key(id, "on_conflict")?);
        if !self.ast.get(id, "desc").is_none() {
            let order = if self.flag(id, "desc") {
                " DESC"
            } else {
                " ASC"
            };
            return Ok(format!("PRIMARY KEY{order}{conflict}"));
        }
        let options = spaced(self.words_of(id, "options")?);
        let include = self.sql_key(id, "include")?;
        Ok(format!("PRIMARY KEY{conflict}{include}{options}"))
    }

    // py: generator.py::Generator.uniquecolumnconstraint_sql
    pub fn uniquecolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("uniquecolumnconstraint_sql");
        let this = spaced(self.sql_key(id, "this")?);
        let index_type = match self.str_of(id, "index_type")? {
            text if text.is_empty() => text,
            text => format!(" USING {text}"),
        };
        let conflict = spaced(self.sql_key(id, "on_conflict")?);
        let nulls = word(self.flag(id, "nulls"), " NULLS NOT DISTINCT");
        let options = spaced(self.words_of(id, "options")?);
        let include = self.sql_key(id, "include")?;
        Ok(format!(
            "UNIQUE{nulls}{this}{index_type}{conflict}{include}{options}"
        ))
    }

    // py: generator.py::Generator.inoutcolumnconstraint_sql
    pub fn inoutcolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("inoutcolumnconstraint_sql");
        if self.flag(id, "variadic") {
            return Ok("VARIADIC".to_owned());
        }
        Ok(match (self.flag(id, "input_"), self.flag(id, "output")) {
            (true, true) => format!("IN{}OUT", self.flags.inout_separator),
            (true, false) => "IN".to_owned(),
            (false, true) => "OUT".to_owned(),
            (false, false) => String::new(),
        })
    }

    // py: generator.py::Generator.checkcolumnconstraint_sql
    pub fn checkcolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("checkcolumnconstraint_sql");
        let enforced = word(self.flag(id, "enforced"), " ENFORCED");
        Ok(format!("CHECK ({}){enforced}", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.indexcolumnconstraint_sql
    pub fn indexcolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("indexcolumnconstraint_sql");
        let kind = self.sql_key(id, "kind")?;
        let kind = match kind.is_empty() {
            true => "INDEX".to_owned(),
            false => format!("{kind} INDEX"),
        };
        let this = spaced(self.sql_key(id, "this")?);
        let index_type = self.clause_of(id, "index_type", " USING ")?;
        let mut items = self.expressions(id, Expressions::flat("expressions"))?;
        if !items.is_empty() {
            items = format!(" ({items})");
        }
        let options = spaced(self.expressions(
            id,
            Expressions {
                sep: " ",
                ..Expressions::key("options")
            },
        )?);
        Ok(format!("{kind}{this}{index_type}{items}{options}"))
    }

    // py: generator.py::Generator.createable_sql
    pub fn createable_sql_base(
        &mut self,
        id: NodeId,
        _located: &mut Vec<(crate::dialects::PropertiesLocation, NodeId)>,
    ) -> Sql {
        self.reach("createable_sql");
        self.sql_key(id, "this")
    }

    // py: generator.py::Generator.create_sql
    pub fn create_sql(&mut self, id: NodeId) -> Sql {
        self.reach("create_sql");
        let mut kind = self.sql_key(id, "kind")?;
        if let Some((_, name)) = self
            .dialect
            .inverse_creatable_kind_mapping
            .iter()
            .find(|(key, _)| *key == kind)
        {
            kind = (*name).to_owned();
        }
        let properties = self.ast.child(id, "properties");
        if kind == "TRIGGER"
            && let Some(properties) = properties
            && let Some(&first) = self.nodes(properties, "expressions").first()
            && self.ast.is(first, Kind::TriggerProperties)
            && self.flag(first, "constraint")
        {
            kind = format!("CONSTRAINT {kind}");
        }

        let mut located = match properties {
            Some(properties) => self.locate_properties(properties)?,
            None => Vec::new(),
        };
        let this = self.createable_sql(id, &mut located)?;
        let at = |location: PropertiesLocation| -> Vec<NodeId> {
            located
                .iter()
                .filter(|(found, _)| *found == location)
                .map(|(_, node)| *node)
                .collect()
        };

        let mut properties_sql = String::new();
        let post_schema = at(PropertiesLocation::PostSchema);
        let post_with = at(PropertiesLocation::PostWith);
        if !post_schema.is_empty() || !post_with.is_empty() {
            let has_schema = !post_schema.is_empty();
            let all = [post_schema, post_with].concat();
            let props = self.detached_properties(all, Some(id));
            properties_sql = self.sql(props)?;
            if has_schema {
                properties_sql = self.sep(" ") + &properties_sql;
            } else if !self.options.pretty {
                // Standalone POST_WITH properties need a leading space
                properties_sql.insert(0, ' ');
            }
        }

        let begin = word(self.flag(id, "begin"), " BEGIN");

        let mut expression_sql = self.sql_key(id, "expression")?;
        if !expression_sql.is_empty() {
            expression_sql = format!("{begin}{}{expression_sql}", self.sep(" "));
            let body = self.ast.child(id, "expression");
            let is = |kind| body.is_some_and(|body| self.ast.is(body, kind));
            if !is(Kind::MacroOverloads)
                && (self.flags.create_function_return_as || !is(Kind::Return))
            {
                let mut alias_props = String::new();
                let post_alias = at(PropertiesLocation::PostAlias);
                if !post_alias.is_empty() {
                    let props = self.detached_properties(post_alias, None);
                    alias_props = self.properties(props, "", ", ", false)?;
                }
                expression_sql = format!(" AS{}{expression_sql}", spaced(alias_props));
            }
        }

        let mut index_props = String::new();
        let post_index = at(PropertiesLocation::PostIndex);
        if !post_index.is_empty() {
            let props = self.detached_properties(post_index, None);
            index_props = self.properties(props, " ", ", ", false)?;
        }
        let indexes = spaced(self.expressions(
            id,
            Expressions {
                indent: false,
                sep: " ",
                ..Expressions::key("indexes")
            },
        )?);
        let index_sql = indexes + &index_props;

        let replace = word(self.flag(id, "replace"), " OR REPLACE");
        let refresh = word(self.flag(id, "refresh"), " OR REFRESH");
        let unique = word(self.flag(id, "unique"), " UNIQUE");
        let clustered = match self.ast.get(id, "clustered") {
            Value::None => "",
            value if value.truthy() => " CLUSTERED COLUMNSTORE",
            _ => " NONCLUSTERED COLUMNSTORE",
        };

        let mut create_props = String::new();
        let post_create = at(PropertiesLocation::PostCreate);
        if !post_create.is_empty() {
            let props = self.detached_properties(post_create, None);
            create_props = self.properties(props, " ", " ", false)?;
        }
        let modifiers = [clustered, replace, refresh, unique, &create_props].concat();

        let mut after_props = String::new();
        let post_expression = at(PropertiesLocation::PostExpression);
        if !post_expression.is_empty() {
            let props = self.detached_properties(post_expression, None);
            after_props = self.properties(props, " ", " ", false)?;
        }

        let concurrently = word(self.flag(id, "concurrently"), " CONCURRENTLY");
        let exists = word(self.flag(id, "exists"), " IF NOT EXISTS");
        let no_binding = word(
            self.flag(id, "no_schema_binding"),
            " WITH NO SCHEMA BINDING",
        );
        let clone = spaced(self.sql_key(id, "clone")?);

        let precedes = self
            .flags
            .expression_precedes_properties_creatables
            .contains(&kind.as_str());
        let body = match precedes {
            true => format!("{expression_sql}{properties_sql}"),
            false => format!("{properties_sql}{expression_sql}"),
        };
        let sql = format!(
            "CREATE{modifiers} {kind}{concurrently}{exists} {this}{body}{after_props}{index_sql}{no_binding}{clone}"
        );
        self.prepend_ctes(id, sql)
    }

    // py: generator.py::Generator.sequenceproperties_sql
    pub fn sequenceproperties_sql(&mut self, id: NodeId) -> Sql {
        self.reach("sequenceproperties_sql");
        let start = self.clause_of(id, "start", "START WITH ")?;
        let increment = self.clause_of(id, "increment", " INCREMENT BY ")?;
        let minvalue = self.clause_of(id, "minvalue", " MINVALUE ")?;
        let maxvalue = self.clause_of(id, "maxvalue", " MAXVALUE ")?;
        let owned = self.clause_of(id, "owned", " OWNED BY ")?;
        let cache = match self.ast.get(id, "cache") {
            Value::None => String::new(),
            Value::Bool(true) => " CACHE".to_owned(),
            _ => format!(" CACHE {}", self.sql_key(id, "cache")?),
        };
        let options = spaced(self.words_of(id, "options")?);
        let sql = format!("{start}{increment}{minvalue}{maxvalue}{cache}{options}{owned}");
        Ok(sql.trim_start_matches(is_space).to_owned())
    }

    // py: generator.py::Generator.triggerproperties_sql
    pub fn triggerproperties_sql(&mut self, id: NodeId) -> Sql {
        self.reach("triggerproperties_sql");
        let timing = self.str_of(id, "timing")?;
        let mut events = Vec::new();
        for event in self.nodes(id, "events") {
            events.push(self.sql(event)?);
        }
        let events = events.join(" OR ");
        let both = format!("{timing} {events}");
        let mut parts = vec![
            both.trim_matches(is_space).to_owned(),
            "ON".to_owned(),
            self.sql_key(id, "table")?,
        ];
        if self.ast.get(id, "referenced_table").truthy() {
            parts.push("FROM".to_owned());
            parts.push(self.sql_key(id, "referenced_table")?);
        }
        let deferrable = self.str_of(id, "deferrable")?;
        if !deferrable.is_empty() {
            parts.push(deferrable);
        }
        let initially = self.str_of(id, "initially")?;
        if !initially.is_empty() {
            parts.push(format!("INITIALLY {initially}"));
        }
        if self.ast.get(id, "referencing").truthy() {
            parts.push(self.sql_key(id, "referencing")?);
        }
        let for_each = self.str_of(id, "for_each")?;
        if !for_each.is_empty() {
            parts.push(format!("FOR EACH {for_each}"));
        }
        if self.ast.get(id, "when").truthy() {
            parts.push(format!("WHEN ({})", self.sql_key(id, "when")?));
        }
        parts.push(self.sql_key(id, "execute")?);
        Ok(parts.join(&self.sep(" ")))
    }

    // py: generator.py::Generator.triggerreferencing_sql
    pub fn triggerreferencing_sql(&mut self, id: NodeId) -> Sql {
        self.reach("triggerreferencing_sql");
        let mut parts = Vec::new();
        for (key, clause) in [("old", "OLD TABLE AS "), ("new", "NEW TABLE AS ")] {
            if self.ast.get(id, key).truthy() {
                parts.push(format!("{clause}{}", self.sql_key(id, key)?));
            }
        }
        Ok(format!("REFERENCING {}", parts.join(" ")))
    }

    // py: generator.py::Generator.triggerevent_sql
    pub fn triggerevent_sql(&mut self, id: NodeId) -> Sql {
        self.reach("triggerevent_sql");
        if self.ast.get(id, "columns").truthy() {
            let this = self.str_of(id, "this")?;
            let columns = self.expressions(id, Expressions::flat("columns"))?;
            return Ok(format!("{this} OF {columns}"));
        }
        self.sql_key(id, "this")
    }

    // py: generator.py::Generator.clone_sql
    pub fn clone_sql(&mut self, id: NodeId) -> Sql {
        self.reach("clone_sql");
        let this = self.sql_key(id, "this")?;
        let shallow = word(self.flag(id, "shallow"), "SHALLOW ");
        let keyword = match self.flag(id, "copy") && self.flags.supports_table_copy {
            true => "COPY",
            false => "CLONE",
        };
        Ok(format!("{shallow}{keyword} {this}"))
    }

    // py: generator.py::Generator.heredoc_sql
    pub fn heredoc_sql(&mut self, id: NodeId) -> Sql {
        self.reach("heredoc_sql");
        let tag = self.sql_key(id, "tag")?;
        let this = self.sql_key(id, "this")?;
        Ok(format!("${tag}${this}${tag}$"))
    }

    // py: generator.py::Generator.drop_sql
    pub fn drop_sql(&mut self, id: NodeId) -> Sql {
        self.reach("drop_sql");
        let tables = self.expressions(id, Expressions::flat("tables"))?;
        let mut expressions = self.expressions(id, Expressions::flat("expressions"))?;
        let mut kind = self.str_of(id, "kind")?;
        // `f()` names the overload without arguments where routines have signatures.
        let dialect = self.dialect.data.name;
        let by_name_only = match dialect {
            "mysql" | "singlestore" | "tsql" | "fabric" | "oracle" | "databricks" => true,
            "hive" | "spark2" | "spark" | "duckdb" | "exasol" | "clickhouse" => kind == "FUNCTION",
            "bigquery" => kind == "PROCEDURE",
            _ => false,
        };
        let empty_list = matches!(self.ast.get(id, "expressions"), Value::List(_))
            && matches!(kind.as_str(), "FUNCTION" | "PROCEDURE")
            && !by_name_only;
        if !expressions.is_empty() || empty_list {
            expressions = format!(" ({expressions})");
        }
        if let Some((_, name)) = self
            .dialect
            .inverse_creatable_kind_mapping
            .iter()
            .find(|(key, _)| *key == kind)
        {
            kind = (*name).to_owned();
        }
        let iceberg = word(
            self.flag(id, "iceberg") && self.flags.supports_drop_alter_iceberg_property,
            " ICEBERG",
        );
        let exists = if self.flag(id, "exists") {
            " IF EXISTS "
        } else {
            " "
        };
        let concurrently = word(self.flag(id, "concurrently"), " CONCURRENTLY");
        let cluster = spaced(self.sql_key(id, "cluster")?);
        let temporary = word(self.flag(id, "temporary"), " TEMPORARY");
        let materialized = word(self.flag(id, "materialized"), " MATERIALIZED");
        let mut tail = String::new();
        for (key, text) in [
            ("cascade", " CASCADE"),
            ("restrict", " RESTRICT"),
            ("constraints", " CONSTRAINTS"),
            ("purge", " PURGE"),
            ("sync", " SYNC"),
            ("force", " FORCE"),
        ] {
            tail.push_str(word(self.flag(id, key), text));
        }
        Ok(format!(
            "DROP{temporary}{materialized}{iceberg} {kind}{concurrently}{exists}{tables}{cluster}{expressions}{tail}"
        ))
    }

    // py: generator.py::Generator.indexparameters_sql
    pub fn indexparameters_sql(&mut self, id: NodeId) -> Sql {
        self.reach("indexparameters_sql");
        let using = self.clause_of(id, "using", " USING ")?;
        let mut columns = self.expressions(id, Expressions::flat("columns"))?;
        if !columns.is_empty() {
            columns = format!("({columns})");
        }
        let mut partition = self.expressions(id, Expressions::flat("partition_by"))?;
        if !partition.is_empty() {
            partition = format!(" PARTITION BY {partition}");
        }
        let where_ = self.sql_key(id, "where")?;
        let mut include = self.expressions(id, Expressions::flat("include"))?;
        if !include.is_empty() {
            include = format!(" INCLUDE ({include})");
        }
        let mut storage = self.expressions(id, Expressions::flat("with_storage"))?;
        if !storage.is_empty() {
            storage = format!(" WITH ({storage})");
        }
        let mut tablespace = self.sql_key(id, "tablespace")?;
        if !tablespace.is_empty() {
            let in_index = self.ast[id]
                .parent
                .is_some_and(|parent| self.ast.is(parent, Kind::Index));
            let prefix = word(!in_index, " USING INDEX");
            tablespace = format!("{prefix} TABLESPACE {tablespace}");
        }
        let on = self.clause_of(id, "on", " ON ")?;
        Ok(format!(
            "{using}{columns}{include}{storage}{tablespace}{partition}{where_}{on}"
        ))
    }

    // py: generator.py::Generator.index_sql
    pub fn index_sql(&mut self, id: NodeId) -> Sql {
        self.reach("index_sql");
        let unique = word(self.flag(id, "unique"), "UNIQUE ");
        let primary = word(self.flag(id, "primary"), "PRIMARY ");
        let amp = word(self.flag(id, "amp"), "AMP ");
        let mut name = self.sql_key(id, "this")?;
        if !name.is_empty() {
            name.push(' ');
        }
        let mut table = self.sql_key(id, "table")?;
        if !table.is_empty() {
            table = format!("{} {table}", self.flags.index_on);
        }
        let index = word(table.is_empty(), "INDEX ");
        let params = self.sql_key(id, "params")?;
        Ok(format!(
            "{unique}{primary}{amp}{index}{name}{table}{params}"
        ))
    }

    // py: generator.py::Generator.partition_sql
    pub fn partition_sql(&mut self, id: NodeId) -> Sql {
        self.reach("partition_sql");
        let keyword = match self.flag(id, "subpartition") {
            true => "SUBPARTITION",
            false => "PARTITION",
        };
        let items = self.expressions(id, Expressions::flat("expressions"))?;
        Ok(format!("{keyword}({items})"))
    }

    // py: generator.py::Generator.schema_sql
    pub fn schema_sql(&mut self, id: NodeId) -> Sql {
        self.reach("schema_sql");
        let this = self.sql_key(id, "this")?;
        let columns = self.schema_columns_sql(id)?;
        Ok(match (this.is_empty(), columns.is_empty()) {
            (false, false) => format!("{this} {columns}"),
            (false, true) => this,
            _ => columns,
        })
    }

    // py: generator.py::Generator.schema_columns_sql
    pub fn schema_columns_sql(&mut self, id: NodeId) -> Sql {
        self.reach("schema_columns_sql");
        if self.ast.expressions(id).is_empty() {
            return Ok(String::new());
        }
        let items = self.expressions(id, Expressions::default())?;
        Ok(format!("({}{items}{}", self.sep(""), self.seg(")", "")))
    }

    // py: generator.py::Generator.constraint_sql
    pub fn constraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("constraint_sql");
        let this = self.sql_key(id, "this")?;
        let items = self.expressions(id, Expressions::flat("expressions"))?;
        Ok(format!("CONSTRAINT {this} {items}"))
    }

    // py: generator.py::Generator.foreignkey_sql
    pub fn foreignkey_sql(&mut self, id: NodeId) -> Sql {
        self.reach("foreignkey_sql");
        let this = spaced(self.sql_key(id, "this")?);
        let mut columns = self.expressions(id, Expressions::flat("expressions"))?;
        if !columns.is_empty() {
            columns = format!(" ({columns})");
        }
        let reference = spaced(self.sql_key(id, "reference")?);
        let delete = self.clause_of(id, "delete", " ON DELETE ")?;
        let update = self.clause_of(id, "update", " ON UPDATE ")?;
        let options = spaced(self.words_of(id, "options")?);
        Ok(format!(
            "FOREIGN KEY{this}{columns}{reference}{delete}{update}{options}"
        ))
    }

    // py: generator.py::Generator.primarykey_sql
    pub fn primarykey_sql(&mut self, id: NodeId) -> Sql {
        self.reach("primarykey_sql");
        let this = spaced(self.sql_key(id, "this")?);
        let columns = self.expressions(id, Expressions::flat("expressions"))?;
        let include = self.sql_key(id, "include")?;
        let options = spaced(self.words_of(id, "options")?);
        Ok(format!("PRIMARY KEY{this} ({columns}){include}{options}"))
    }

    // py: generator.py::Generator.reference_sql
    pub fn reference_sql(&mut self, id: NodeId) -> Sql {
        self.reach("reference_sql");
        let this = self.sql_key(id, "this")?;
        let mut columns = self.expressions(id, Expressions::flat("expressions"))?;
        if !columns.is_empty() {
            columns = format!("({columns})");
        }
        let options = spaced(self.words_of(id, "options")?);
        Ok(format!("REFERENCES {this}{columns}{options}"))
    }

    /// `self.no_identify(self.expressions, expression)`.
    fn unidentified(&mut self, id: NodeId, args: Expressions) -> Sql {
        let identify = std::mem::replace(&mut self.options.identify, Identify::Never);
        let sql = self.expressions(id, args);
        self.options.identify = identify;
        sql
    }

    // py: generator.py::Generator.userdefinedfunction_sql
    pub fn userdefinedfunction_sql(&mut self, id: NodeId) -> Sql {
        self.reach("userdefinedfunction_sql");
        let this = self.sql_key(id, "this")?;
        let items = self.unidentified(id, Expressions::default())?;
        let items = match self.flag(id, "wrapped") {
            true => self.wrap_sql(&items),
            false => format!(" {items}"),
        };
        Ok(match items.trim_matches(is_space).is_empty() {
            true => this,
            false => format!("{this}{items}"),
        })
    }

    // py: generator.py::Generator.macrooverload_sql
    pub fn macrooverload_sql(&mut self, id: NodeId) -> Sql {
        self.reach("macrooverload_sql");
        let params = self.unidentified(id, Expressions::flat("expressions"))?;
        let body = self.sql_key(id, "this")?;
        let prefix = word(self.flag(id, "is_table"), "TABLE ");
        Ok(format!("({params}) AS {prefix}{body}"))
    }

    // py: generator.py::Generator.altercolumn_sql
    pub fn altercolumn_sql(&mut self, id: NodeId) -> Sql {
        self.reach("altercolumn_sql");
        let this = self.sql_key(id, "this")?;
        let mut exists = "";
        if self.flag(id, "exists") {
            if self.flags.supports_alter_column_if_exists {
                exists = " IF EXISTS";
            } else {
                self.unsupported("ALTER COLUMN IF EXISTS is not supported by this dialect")?;
            }
        }
        let column = format!("ALTER COLUMN{exists} {this}");

        let dtype = self.sql_key(id, "dtype")?;
        if !dtype.is_empty() {
            let collate = self.clause_of(id, "collate", " COLLATE ")?;
            let using = self.clause_of(id, "using", " USING ")?;
            let mut set_type = self.flags.alter_set_type.to_owned();
            if !set_type.is_empty() {
                set_type.push(' ');
            }
            let null = self.alter_column_null_constraint_sql(id)?;
            return Ok(format!("{column} {set_type}{dtype}{collate}{using}{null}"));
        }
        let default = self.sql_key(id, "default")?;
        if !default.is_empty() {
            return Ok(format!("{column} SET DEFAULT {default}"));
        }
        let comment = self.sql_key(id, "comment")?;
        if !comment.is_empty() {
            return Ok(format!("{column} COMMENT {comment}"));
        }
        if self.flag(id, "unset_comment") {
            return Ok(format!("{column} UNSET COMMENT"));
        }
        if self.flag(id, "visible") {
            let visible = self.sql_key(id, "visible")?;
            return Ok(format!("{column} SET {visible}"));
        }
        let nullable = !self.ast.get(id, "allow_null").is_none();
        let drop = self.flag(id, "drop");
        if !drop && !nullable {
            self.unsupported("Unsupported ALTER COLUMN syntax")?;
        }
        if nullable {
            let keyword = if drop { "DROP" } else { "SET" };
            return Ok(format!("{column} {keyword} NOT NULL"));
        }
        Ok(format!("{column} DROP DEFAULT"))
    }

    // py: generator.py::Generator._alter_column_null_constraint_sql
    pub(crate) fn alter_column_null_constraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("_alter_column_null_constraint_sql");
        if self.ast.get(id, "allow_null").is_none() {
            return Ok(String::new());
        }
        if !self.flags.supports_alter_column_nullability {
            self.unsupported("ALTER COLUMN cannot set nullability along with a type")?;
            return Ok(String::new());
        }
        let text = if self.flag(id, "allow_null") {
            " NULL"
        } else {
            " NOT NULL"
        };
        Ok(text.to_owned())
    }

    // py: generator.py::Generator.modifycolumn_sql
    pub fn modifycolumn_sql(&mut self, id: NodeId) -> Sql {
        self.reach("modifycolumn_sql");
        let this = self.sql_key(id, "this")?;
        let from = self.sql_key(id, "rename_from")?;
        if !from.is_empty() {
            if !self.flags.supports_change_column {
                self.unsupported("CHANGE COLUMN is not supported in this dialect")?;
            }
            return Ok(format!("CHANGE COLUMN {from} {this}"));
        }
        if !self.flags.supports_modify_column {
            self.unsupported("MODIFY COLUMN is not supported in this dialect")?;
        }
        Ok(format!("MODIFY COLUMN {this}"))
    }

    // py: generator.py::Generator.alterindex_sql
    pub fn alterindex_sql(&mut self, id: NodeId) -> Sql {
        self.reach("alterindex_sql");
        let this = self.sql_key(id, "this")?;
        let visible = if self.flag(id, "visible") {
            "VISIBLE"
        } else {
            "INVISIBLE"
        };
        Ok(format!("ALTER INDEX {this} {visible}"))
    }

    // py: generator.py::Generator.alterdiststyle_sql
    pub fn alterdiststyle_sql(&mut self, id: NodeId) -> Sql {
        self.reach("alterdiststyle_sql");
        let mut this = self.sql_key(id, "this")?;
        let var = self
            .ast
            .child(id, "this")
            .is_some_and(|this| self.ast.is(this, Kind::Var));
        if !var {
            this = format!("KEY DISTKEY {this}");
        }
        Ok(format!("ALTER DISTSTYLE {this}"))
    }

    // py: generator.py::Generator.altersortkey_sql
    pub fn altersortkey_sql(&mut self, id: NodeId) -> Sql {
        self.reach("altersortkey_sql");
        let compound = word(self.flag(id, "compound"), " COMPOUND");
        let mut this = self.sql_key(id, "this")?;
        let columns = self.expressions(id, Expressions::flat("expressions"))?;
        if this.is_empty() && !columns.is_empty() {
            this = format!("({columns})");
        }
        Ok(format!("ALTER{compound} SORTKEY {this}"))
    }

    // py: generator.py::Generator.alterrename_sql
    pub fn alterrename_sql(&mut self, id: NodeId, include_to: bool) -> Sql {
        self.reach("alterrename_sql");
        let table = self.ast.child(id, "this");
        let this = match table {
            // Remove db from tables
            Some(table) if !self.flags.rename_table_with_db && self.ast.is(table, Kind::Table) => {
                let name = self
                    .ast
                    .child(table, "this")
                    .map(|name| self.ast.copy(name));
                let bare = self.ast.create(Kind::Table, [("this", name.into())]);
                self.sql(bare)?
            }
            _ => self.sql_key(id, "this")?,
        };
        let to = word(include_to, " TO");
        Ok(format!("RENAME{to} {this}"))
    }

    // py: generator.py::Generator.renamecolumn_sql
    pub fn renamecolumn_sql(&mut self, id: NodeId) -> Sql {
        self.reach("renamecolumn_sql");
        let exists = word(self.flag(id, "exists"), " IF EXISTS");
        let old = self.sql_key(id, "this")?;
        let new = self.sql_key(id, "to")?;
        Ok(format!("RENAME COLUMN{exists} {old} TO {new}"))
    }

    // py: generator.py::Generator.alterset_sql
    pub fn alterset_sql(&mut self, id: NodeId) -> Sql {
        self.reach("alterset_sql");
        let mut items = self.expressions(id, Expressions::flat("expressions"))?;
        if self.flags.alter_set_wrapped {
            items = format!("({items})");
        }
        Ok(format!("SET {items}"))
    }

    // py: generator.py::Generator.alter_sql
    pub fn alter_sql(&mut self, id: NodeId) -> Sql {
        self.reach("alter_sql");
        let actions = self.nodes(id, "actions");
        let column_first = actions
            .first()
            .is_some_and(|action| self.ast.is(*action, Kind::ColumnDef));
        let actions_sql = if !self.dialect.alter_table_add_required_for_each_column && column_first
        {
            let items = self.expressions(id, Expressions::flat("actions"))?;
            format!("ADD {items}")
        } else {
            let mut list = Vec::new();
            for action in actions {
                let sql = if self.ast.is_any(action, &[Kind::ColumnDef, Kind::Schema]) {
                    self.add_column_sql(action)?
                } else {
                    let sql = self.sql(action)?;
                    match self.ast.is(action, Kind::Query) {
                        true => format!("AS {sql}"),
                        false => sql,
                    }
                };
                list.push(sql);
            }
            let joined = self.join_args(list, ", ");
            joined.trim_start_matches('\n').to_owned()
        };

        let iceberg = word(
            self.flag(id, "iceberg") && self.flags.supports_drop_alter_iceberg_property,
            "ICEBERG ",
        );
        let exists = word(self.flag(id, "exists"), " IF EXISTS");
        let cluster = spaced(self.sql_key(id, "cluster")?);
        let only = word(self.flag(id, "only"), " ONLY");
        let (partitions, options): (Vec<Value>, Vec<Value>) = self
            .ast
            .get(id, "options")
            .items()
            .to_vec()
            .into_iter()
            .partition(|option| {
                option
                    .as_node()
                    .is_some_and(|node| self.ast.is_any(node, self.flags.alter_partition_options))
            });
        let mut options = self.join_expressions(&options, Expressions::default())?;
        if !options.is_empty() && !actions_sql.is_empty() {
            options = format!(", {options}");
        }
        let mut partitions = self.join_expressions(
            &partitions,
            Expressions {
                sep: " ",
                flat: true,
                ..Expressions::default()
            },
        )?;
        if !partitions.is_empty() && (!actions_sql.is_empty() || !options.is_empty()) {
            partitions.insert(0, ' ');
        }
        let kind = self.sql_key(id, "kind")?;
        let not_valid = word(self.flag(id, "not_valid"), " NOT VALID");
        let check = word(self.flag(id, "check"), " WITH CHECK");
        let cascade = word(
            self.flag(id, "cascade") && self.dialect.alter_table_supports_cascade,
            " CASCADE",
        );
        let this = spaced(self.sql_key(id, "this")?);
        let sep = self.sep(" ");
        Ok(format!(
            "ALTER {iceberg}{kind}{exists}{only}{this}{cluster}{check}{sep}{actions_sql}{not_valid}{options}{partitions}{cascade}"
        ))
    }

    // py: generator.py::Generator.add_column_sql
    pub fn add_column_sql(&mut self, id: NodeId) -> Sql {
        self.reach("add_column_sql");
        let schema = self.ast.is(id, Kind::Schema);
        let mut column = "";
        if self.flags.alter_table_include_column_keyword {
            // the only caller passes a `ColumnDef` or a `Schema`
            column = if schema { " COLUMNS" } else { " COLUMN" };
        }
        let sql = match schema && !self.flags.alter_table_add_columns_wrapped {
            true => self.expressions(id, Expressions::flat("expressions"))?,
            false => self.sql(id)?,
        };
        Ok(format!("ADD{column} {sql}"))
    }

    // py: generator.py::Generator.droppartition_sql
    pub fn droppartition_sql(&mut self, id: NodeId) -> Sql {
        self.reach("droppartition_sql");
        let items = self.expressions(id, Expressions::default())?;
        let exists = if self.flag(id, "exists") {
            " IF EXISTS "
        } else {
            " "
        };
        Ok(format!("DROP{exists}{items}"))
    }

    // py: generator.py::Generator.addconstraint_sql
    pub fn addconstraint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("addconstraint_sql");
        let items = self.expressions(
            id,
            Expressions {
                indent: false,
                ..Expressions::default()
            },
        )?;
        Ok(format!("ADD {items}"))
    }

    // py: generator.py::Generator.addpartition_sql
    pub fn addpartition_sql(&mut self, id: NodeId) -> Sql {
        self.reach("addpartition_sql");
        let exists = word(self.flag(id, "exists"), "IF NOT EXISTS ");
        let location = spaced(self.sql_key(id, "location")?);
        let this = self.sql_key(id, "this")?;
        Ok(format!("ADD {exists}{this}{location}"))
    }
}
