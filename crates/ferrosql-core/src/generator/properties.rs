//! Table properties: their placement and SQL.

use super::{Expressions, Generator, Sql, SqlFn, csv};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::PropertiesLocation;
use crate::errors::SqlglotError;

/// Transforms that are fixed text.
const CONSTANT: &[(Kind, &str)] = &[
    (Kind::ApiProperty, "API"),
    (Kind::ApplicationProperty, "APPLICATION"),
    (Kind::CalledOnNullInputProperty, "CALLED ON NULL INPUT"),
    (Kind::CatalogProperty, "CATALOG"),
    (Kind::ComputeProperty, "COMPUTE"),
    (Kind::CopyGrantsProperty, "COPY GRANTS"),
    (Kind::CopyTagsProperty, "COPY TAGS"),
    (Kind::DatabaseProperty, "DATABASE"),
    (Kind::DynamicProperty, "DYNAMIC"),
    (Kind::EmptyProperty, "EMPTY"),
    (Kind::ExternalProperty, "EXTERNAL"),
    (Kind::ForceProperty, "FORCE"),
    (Kind::GlobalProperty, "GLOBAL"),
    (Kind::HeapProperty, "HEAP"),
    (Kind::HybridProperty, "HYBRID"),
    (Kind::IcebergProperty, "ICEBERG"),
    (Kind::IgnoreGrantsProperty, "IGNORE GRANTS"),
    (Kind::MaskingProperty, "MASKING"),
    (Kind::MaterializedProperty, "MATERIALIZED"),
    (Kind::NetworkProperty, "NETWORK"),
    (Kind::NoPrimaryIndexProperty, "NO PRIMARY INDEX"),
    (Kind::RowAccessProperty, "ROW ACCESS"),
    (Kind::SecureProperty, "SECURE"),
    (Kind::SecurityIntegrationProperty, "SECURITY"),
    (Kind::StreamingTableProperty, "STREAMING"),
    (Kind::StrictProperty, "STRICT"),
    (Kind::TemporaryProperty, "TEMPORARY"),
    (Kind::TransientProperty, "TRANSIENT"),
    (Kind::UnloggedProperty, "UNLOGGED"),
    (Kind::VirtualProperty, "VIRTUAL"),
    (Kind::VolatileProperty, "VOLATILE"),
    (Kind::WithoutRowidProperty, "WITHOUT ROWID"),
];

/// Transforms that are a keyword before `this`.
const PREFIXED: &[(Kind, &str)] = &[
    (Kind::AutoRefreshProperty, "AUTO REFRESH "),
    (Kind::BackupProperty, "BACKUP "),
    (Kind::HandlerProperty, "HANDLER "),
    (Kind::InputModelProperty, "INPUT"),
    (Kind::OnProperty, "ON "),
    (Kind::OutputModelProperty, "OUTPUT"),
    (Kind::ParameterStyleProperty, "PARAMETER STYLE "),
    (
        Kind::RemoteWithConnectionModelProperty,
        "REMOTE WITH CONNECTION ",
    ),
    (Kind::SampleProperty, "SAMPLE BY "),
    (Kind::SharingProperty, "SHARING="),
    (Kind::SqlSecurityProperty, "SQL SECURITY "),
    (Kind::UsingTemplateProperty, "USING TEMPLATE "),
    (Kind::ViewAttributeProperty, "WITH "),
    (Kind::WithJournalTableProperty, "WITH JOURNAL TABLE="),
    (Kind::WithSchemaBindingProperty, "WITH SCHEMA "),
];

/// Transforms that are a flat list between two texts.
const LISTED: &[(Kind, &str, &str)] = &[
    (Kind::AllowedValuesProperty, "ALLOWED_VALUES ", ""),
    (Kind::EnviromentProperty, "ENVIRONMENT (", ")"),
    (Kind::InheritsProperty, "INHERITS (", ")"),
    (Kind::WithProcedureOptions, "WITH ", ""),
];

/// `Properties.PROPERTY_TO_NAME`.
// py: expressions/properties.py::Properties.NAME_TO_PROPERTY
const PROPERTY_TO_NAME: &[(Kind, &str)] = &[
    (Kind::AlgorithmProperty, "ALGORITHM"),
    (Kind::AutoIncrementProperty, "AUTO_INCREMENT"),
    (Kind::CharacterSetProperty, "CHARACTER SET"),
    (Kind::ClusteredByProperty, "CLUSTERED_BY"),
    (Kind::CollateProperty, "COLLATE"),
    (Kind::SchemaCommentProperty, "COMMENT"),
    (Kind::CredentialsProperty, "CREDENTIALS"),
    (Kind::DefinerProperty, "DEFINER"),
    (Kind::DistKeyProperty, "DISTKEY"),
    (Kind::DistributedByProperty, "DISTRIBUTED_BY"),
    (Kind::DistStyleProperty, "DISTSTYLE"),
    (Kind::EngineProperty, "ENGINE"),
    (Kind::ExecuteAsProperty, "EXECUTE AS"),
    (Kind::FileFormatProperty, "FORMAT"),
    (Kind::LanguageProperty, "LANGUAGE"),
    (Kind::LocationProperty, "LOCATION"),
    (Kind::LockProperty, "LOCK"),
    (Kind::PartitionedByProperty, "PARTITIONED_BY"),
    (Kind::ReturnsProperty, "RETURNS"),
    (Kind::RowFormatProperty, "ROW_FORMAT"),
    (Kind::SortKeyProperty, "SORTKEY"),
    (Kind::EncodeProperty, "ENCODE"),
    (Kind::IncludeProperty, "INCLUDE"),
];

fn found(table: &'static [(Kind, &str)], kind: Kind) -> Option<&'static str> {
    let entry = table.iter().find(|(entry, _)| *entry == kind);
    entry.map(|(_, text)| *text)
}

fn constant_entry(generator: &mut Generator, id: NodeId) -> Sql {
    let text = found(CONSTANT, generator.ast[id].kind);
    Ok(text.unwrap_or_default().to_owned())
}

fn prefixed_entry(generator: &mut Generator, id: NodeId) -> Sql {
    let prefix = found(PREFIXED, generator.ast[id].kind).unwrap_or_default();
    Ok(format!("{prefix}{}", generator.sql_key(id, "this")?))
}

fn listed_entry(generator: &mut Generator, id: NodeId) -> Sql {
    let kind = generator.ast[id].kind;
    let (before, after) = LISTED
        .iter()
        .find(|(entry, ..)| *entry == kind)
        .map_or(("", ""), |(_, before, after)| (*before, *after));
    let items = generator.expressions(id, Expressions::flat("expressions"))?;
    Ok(format!("{before}{items}{after}"))
}

/// The property entries of `Generator.TRANSFORMS`.
// py: generator.py::Generator.TRANSFORMS
pub(super) fn transform(kind: Kind) -> Option<SqlFn> {
    if found(CONSTANT, kind).is_some() {
        return Some(constant_entry);
    }
    if found(PREFIXED, kind).is_some() {
        return Some(prefixed_entry);
    }
    if LISTED.iter().any(|(entry, ..)| *entry == kind) {
        return Some(listed_entry);
    }
    Some(match kind {
        Kind::LanguageProperty | Kind::LocationProperty | Kind::ExecuteAsProperty => {
            Generator::naked_property
        }
        Kind::CharacterSetProperty => |g, id| {
            let default = if g.flag(id, "default") {
                "DEFAULT "
            } else {
                ""
            };
            Ok(format!("{default}CHARACTER SET={}", g.sql_key(id, "this")?))
        },
        Kind::CredentialsProperty => |g, id| {
            let options = Expressions {
                sep: " ",
                ..Expressions::default()
            };
            Ok(format!("CREDENTIALS=({})", g.expressions(id, options)?))
        },
        Kind::LogProperty => |g, id| {
            let no = if g.flag(id, "no") { "NO " } else { "" };
            Ok(format!("{no}LOG"))
        },
        Kind::OnCommitProperty => |g, id| {
            let delete = if g.flag(id, "delete") {
                "DELETE"
            } else {
                "PRESERVE"
            };
            Ok(format!("ON COMMIT {delete} ROWS"))
        },
        Kind::ReturnsProperty => |g, id| match g.flag(id, "null") {
            true => Ok("RETURNS NULL ON NULL INPUT".to_owned()),
            false => g.naked_property(id),
        },
        Kind::SetConfigProperty => Generator::this_sql,
        Kind::SetProperty => |g, id| {
            let multi = if g.flag(id, "multi") { "MULTI" } else { "" };
            Ok(format!("{multi}SET"))
        },
        Kind::SettingsProperty => |g, id| {
            let items = g.expressions(id, Expressions::default())?;
            Ok(format!("SETTINGS{}{items}", g.seg("", " ")))
        },
        Kind::SqlReadWriteProperty | Kind::StabilityProperty => {
            |g, id| Ok(g.ast.name(id).to_owned())
        }
        Kind::ToTableProperty => |g, id| Ok(format!("TO {}", g.sql_key(id, "this")?)),
        Kind::TransformModelProperty => |g, id| {
            let args = g.ast.expressions(id).to_vec();
            g.func("TRANSFORM", &args)
        },
        Kind::Tags => |g, id| {
            let items = g.expressions(id, Expressions::flat("expressions"))?;
            Ok(format!("TAG ({items})"))
        },
        _ => return None,
    })
}

/// The property methods of `generator.py`.
pub(super) fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Properties => Generator::properties_sql,
        Kind::Property => Generator::property_sql,
        Kind::LikeProperty => Generator::likeproperty_sql,
        Kind::FallbackProperty => Generator::fallbackproperty_sql,
        Kind::JournalProperty => Generator::journalproperty_sql,
        Kind::FreespaceProperty => Generator::freespaceproperty_sql,
        Kind::ChecksumProperty => Generator::checksumproperty_sql,
        Kind::MergeBlockRatioProperty => Generator::mergeblockratioproperty_sql,
        Kind::DataBlocksizeProperty => Generator::datablocksizeproperty_sql,
        Kind::BlockCompressionProperty => Generator::blockcompressionproperty_sql,
        Kind::IsolatedLoadingProperty => Generator::isolatedloadingproperty_sql,
        Kind::PartitionBoundSpec => Generator::partitionboundspec_sql,
        Kind::PartitionedOfProperty => Generator::partitionedofproperty_sql,
        Kind::LockingProperty => Generator::lockingproperty_sql,
        Kind::WithDataProperty => Generator::withdataproperty_sql,
        Kind::WithSystemVersioningProperty => Generator::withsystemversioningproperty_sql,
        Kind::DataDeletionProperty => Generator::datadeletionproperty_sql,
        Kind::RowFormatDelimitedProperty => Generator::rowformatdelimitedproperty_sql,
        Kind::ClusterProperty => Generator::clusterproperty_sql,
        Kind::DictProperty => Generator::dictproperty_sql,
        Kind::DictRange => Generator::dictrange_sql,
        Kind::DictSubProperty => Generator::dictsubproperty_sql,
        Kind::DuplicateKeyProperty => Generator::duplicatekeyproperty_sql,
        Kind::BuildProperty => |g, id| Ok(format!("BUILD {}", g.sql_key(id, "this")?)),
        Kind::RefreshTriggerProperty => Generator::refreshtriggerproperty_sql,
        Kind::AggregateKeyProperty => |g, id| wrapped_key(g, id, "AGGREGATE KEY"),
        Kind::UniqueKeyProperty => |g, id| wrapped_key(g, id, "UNIQUE KEY"),
        Kind::RollupProperty => |g, id| wrapped_key(g, id, "ROLLUP"),
        Kind::RollupIndex => Generator::rollupindex_sql,
        Kind::PartitionByRangePropertyDynamic => Generator::partitionbyrangepropertydynamic_sql,
        Kind::DistributedByProperty => Generator::distributedbyproperty_sql,
        Kind::ClusteredByProperty => Generator::clusteredbyproperty_sql,
        Kind::InputOutputFormat => Generator::inputoutputformat_sql,
        Kind::MergeTreeTTLAction => Generator::mergetreettlaction_sql,
        Kind::MergeTreeTTL => Generator::mergetreettl_sql,
        _ => return None,
    })
}

/// `text` when the flag is set.
fn word(on: bool, text: &'static str) -> &'static str {
    if on { text } else { "" }
}

impl Generator {
    /// `self.sql(expression, key)` with `before` it, or nothing.
    pub(super) fn clause_of(&mut self, id: NodeId, key: &str, before: &str) -> Sql {
        let sql = self.sql_key(id, key)?;
        Ok(match sql.is_empty() {
            true => sql,
            false => format!("{before}{sql}"),
        })
    }

    /// `self.expressions(expression, key, flat=True, sep=" ")`.
    pub(super) fn words_of(&mut self, id: NodeId, key: &'static str) -> Sql {
        self.expressions(
            id,
            Expressions {
                sep: " ",
                ..Expressions::flat(key)
            },
        )
    }

    /// `PROPERTIES_LOCATION[kind]`: a property the dialect does not list is Python's `KeyError`.
    pub(super) fn location(&self, kind: Kind) -> Result<PropertiesLocation, SqlglotError> {
        let mut table = self.flags.properties_location.iter();
        match table.find(|(entry, _)| *entry == kind) {
            Some((_, location)) => Ok(*location),
            None => Err(SqlglotError::Value(format!(
                "<class 'sqlglot.expressions.{}.{}'>",
                kind.info().module,
                kind.info().name
            ))),
        }
    }

    /// A `Properties` node over nodes which stay where they are in the tree.
    pub(crate) fn detached_properties(
        &mut self,
        expressions: Vec<NodeId>,
        parent: Option<NodeId>,
    ) -> NodeId {
        let parents: Vec<_> = expressions
            .iter()
            .map(|id| (*id, self.ast[*id].parent))
            .collect();
        let properties = self
            .ast
            .create(Kind::Properties, [("expressions", expressions.into())]);
        self.ast[properties].parent = parent;
        for (id, original) in parents {
            if original.is_some() {
                self.ast[id].parent = Some(properties);
            }
        }
        properties
    }

    // py: generator.py::Generator.properties_sql
    pub fn properties_sql(&mut self, id: NodeId) -> Sql {
        self.reach("properties_sql");
        let mut root = Vec::new();
        let mut with = Vec::new();
        for item in self.nodes(id, "expressions") {
            match self.location(self.ast[item].kind)? {
                PropertiesLocation::PostWith => with.push(item),
                PropertiesLocation::PostSchema => root.push(item),
                _ => {}
            }
        }
        let parent = self.ast[id].parent;
        let root = self.detached_properties(root, parent);
        let with = self.detached_properties(with, parent);
        let root = self.root_properties(root)?;
        let mut with = self.with_properties(with)?;
        if !root.is_empty() && !with.is_empty() && !self.options.pretty {
            with.insert(0, ' ');
        }
        Ok(root + &with)
    }

    // py: generator.py::Generator.root_properties
    pub(crate) fn root_properties_base(&mut self, id: NodeId) -> Sql {
        self.reach("root_properties");
        self.expressions(
            id,
            Expressions {
                indent: false,
                sep: " ",
                ..Expressions::default()
            },
        )
    }

    // py: generator.py::Generator.properties
    pub fn properties(
        &mut self,
        id: NodeId,
        prefix: &str,
        sep: &'static str,
        wrapped: bool,
    ) -> Sql {
        self.reach("properties");
        let mut items = self.expressions(
            id,
            Expressions {
                indent: false,
                sep,
                ..Expressions::default()
            },
        )?;
        if items.is_empty() {
            return Ok(items);
        }
        if wrapped {
            items = self.wrap_sql(&items);
        }
        let space = word(!prefix.trim().is_empty(), " ");
        Ok(format!("{prefix}{space}{items}"))
    }

    // py: generator.py::Generator.with_properties
    pub fn with_properties_base(&mut self, id: NodeId) -> Sql {
        self.reach("with_properties");
        let prefix = self.seg(self.flags.with_properties_prefix, "");
        self.properties(id, &prefix, ", ", true)
    }

    // py: generator.py::Generator.locate_properties
    pub fn locate_properties_base(
        &mut self,
        id: NodeId,
    ) -> Result<Vec<(PropertiesLocation, NodeId)>, crate::errors::SqlglotError> {
        self.reach("locate_properties");
        let mut located = Vec::new();
        for item in self.nodes(id, "expressions") {
            let location = self.location(self.ast[item].kind)?;
            if location == PropertiesLocation::Unsupported {
                let message = format!("Unsupported property {}", self.ast[item].kind.info().key);
                self.unsupported(&message)?;
            } else {
                located.push((location, item));
            }
        }
        Ok(located)
    }

    // py: generator.py::Generator.property_name
    pub fn property_name(&mut self, id: NodeId) -> Sql {
        self.reach("property_name");
        match self.ast.child(id, "this") {
            Some(this) if self.ast.is(this, Kind::Dot) => self.sql(this),
            _ => Ok(self.ast.name(id).to_owned()),
        }
    }

    // py: generator.py::Generator.property_sql
    pub fn property_sql(&mut self, id: NodeId) -> Sql {
        self.reach("property_sql");
        let kind = self.ast[id].kind;
        if kind == Kind::Property {
            let name = self.property_name(id)?;
            return Ok(format!("{name}={}", self.sql_key(id, "value")?));
        }
        let Some(name) = found(PROPERTY_TO_NAME, kind) else {
            self.unsupported(&format!("Unsupported property {}", kind.info().key))?;
            return Ok(String::new());
        };
        Ok(format!("{name}={}", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.naked_property
    pub fn naked_property(&mut self, id: NodeId) -> Sql {
        self.reach("naked_property");
        let kind = self.ast[id].kind;
        let name = found(PROPERTY_TO_NAME, kind);
        if name.is_none() {
            let message = format!("Unsupported property {}", kind.info().name);
            self.unsupported(&message)?;
        }
        let this = self.sql_key(id, "this")?;
        Ok(format!("{} {this}", name.unwrap_or("None")))
    }

    // py: generator.py::Generator.uuidproperty_sql
    pub fn uuidproperty_sql(&mut self, id: NodeId) -> Sql {
        Ok(format!("UUID {}", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.oncluster_sql
    pub fn oncluster_sql(&mut self, _id: NodeId) -> Sql {
        Ok(String::new())
    }

    // py: generator.py::Generator.likeproperty_sql
    pub fn likeproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("likeproperty_sql");
        if self.flags.supports_create_table_like {
            let mut options = Vec::new();
            for option in self.nodes(id, "expressions") {
                let name = self.ast.name(option).to_owned();
                options.push(format!("{name} {}", self.sql_key(option, "value")?));
            }
            let mut options = options.join(" ");
            if !options.is_empty() {
                options.insert(0, ' ');
            }
            let like = format!("LIKE {}{options}", self.sql_key(id, "this")?);
            let in_schema = self.ast[id]
                .parent
                .is_some_and(|parent| self.ast.is(parent, Kind::Schema));
            return Ok(match self.flags.like_property_inside_schema && !in_schema {
                true => format!("({like})"),
                false => like,
            });
        }
        if !self.ast.expressions(id).is_empty() {
            self.unsupported("Transpilation of LIKE property options is unsupported")?;
        }
        let Some(table) = self.ast.child(id, "this") else {
            return Err(SqlglotError::parse("SQL cannot be None".to_owned()));
        };
        let table = self.ast.copy(table);
        let star = self.ast.create(Kind::Star, []);
        let from = self.ast.create(Kind::From, [("this", table.into())]);
        let zero = self.ast.literal_number("0");
        let limit = self.ast.create(Kind::Limit, [("expression", zero.into())]);
        let select = self.ast.create(
            Kind::Select,
            [
                ("expressions", vec![star].into()),
                ("from_", from.into()),
                ("limit", limit.into()),
            ],
        );
        Ok(format!("AS {}", self.sql(select)?))
    }

    // py: generator.py::Generator.fallbackproperty_sql
    pub fn fallbackproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("fallbackproperty_sql");
        let no = word(self.flag(id, "no"), "NO ");
        let protection = word(self.flag(id, "protection"), " PROTECTION");
        Ok(format!("{no}FALLBACK{protection}"))
    }

    // py: generator.py::Generator.journalproperty_sql
    pub fn journalproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("journalproperty_sql");
        let no = word(self.flag(id, "no"), "NO ");
        let mut local = self.str_of(id, "local")?;
        if !local.is_empty() {
            local.push(' ');
        }
        let dual = word(self.flag(id, "dual"), "DUAL ");
        let before = word(self.flag(id, "before"), "BEFORE ");
        let after = word(self.flag(id, "after"), "AFTER ");
        Ok(format!("{no}{local}{dual}{before}{after}JOURNAL"))
    }

    // py: generator.py::Generator.freespaceproperty_sql
    pub fn freespaceproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("freespaceproperty_sql");
        let this = self.sql_key(id, "this")?;
        let percent = word(self.flag(id, "percent"), " PERCENT");
        Ok(format!("FREESPACE={this}{percent}"))
    }

    // py: generator.py::Generator.checksumproperty_sql
    pub fn checksumproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("checksumproperty_sql");
        let value = if self.flag(id, "default") {
            "DEFAULT"
        } else if self.flag(id, "on") {
            "ON"
        } else {
            "OFF"
        };
        Ok(format!("CHECKSUM={value}"))
    }

    // py: generator.py::Generator.mergeblockratioproperty_sql
    pub fn mergeblockratioproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("mergeblockratioproperty_sql");
        if self.flag(id, "no") {
            return Ok("NO MERGEBLOCKRATIO".to_owned());
        }
        if self.flag(id, "default") {
            return Ok("DEFAULT MERGEBLOCKRATIO".to_owned());
        }
        let percent = word(self.flag(id, "percent"), " PERCENT");
        let this = self.sql_key(id, "this")?;
        Ok(format!("MERGEBLOCKRATIO={this}{percent}"))
    }

    // py: generator.py::Generator.datablocksizeproperty_sql
    pub fn datablocksizeproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("datablocksizeproperty_sql");
        for (key, name) in [
            ("default", "DEFAULT"),
            ("minimum", "MINIMUM"),
            ("maximum", "MAXIMUM"),
        ] {
            if self.flag(id, key) {
                return Ok(format!("{name} DATABLOCKSIZE"));
            }
        }
        let units = self.str_of(id, "units")?;
        let space = word(!units.is_empty(), " ");
        let size = self.sql_key(id, "size")?;
        Ok(format!("DATABLOCKSIZE={size}{space}{units}"))
    }

    // py: generator.py::Generator.blockcompressionproperty_sql
    pub fn blockcompressionproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("blockcompressionproperty_sql");
        let value = if let Some(autotemp) = self.ast.child(id, "autotemp") {
            let items = self.expressions(autotemp, Expressions::default())?;
            format!("AUTOTEMP({items})")
        } else {
            let keys = [
                ("always", "ALWAYS"),
                ("default", "DEFAULT"),
                ("manual", "MANUAL"),
                ("never", "NEVER"),
            ];
            let Some((_, name)) = keys.iter().find(|(key, _)| self.flag(id, key)) else {
                return Err(crate::errors::SqlglotError::Value(
                    "BLOCKCOMPRESSION without a setting".to_owned(),
                ));
            };
            (*name).to_owned()
        };
        Ok(format!("BLOCKCOMPRESSION={value}"))
    }

    // py: generator.py::Generator.isolatedloadingproperty_sql
    pub fn isolatedloadingproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("isolatedloadingproperty_sql");
        let no = word(self.flag(id, "no"), " NO");
        let concurrent = word(self.flag(id, "concurrent"), " CONCURRENT");
        let target = self.clause_of(id, "target", " ")?;
        Ok(format!("WITH{no}{concurrent} ISOLATED LOADING{target}"))
    }

    // py: generator.py::Generator.partitionboundspec_sql
    pub fn partitionboundspec_sql(&mut self, id: NodeId) -> Sql {
        self.reach("partitionboundspec_sql");
        if matches!(self.ast.get(id, "this"), Value::List(_)) {
            let items = self.expressions(id, Expressions::flat("this"))?;
            return Ok(format!("IN ({items})"));
        }
        if self.ast.get(id, "this").truthy() {
            let modulus = self.sql_key(id, "this")?;
            let remainder = self.sql_key(id, "expression")?;
            return Ok(format!("WITH (MODULUS {modulus}, REMAINDER {remainder})"));
        }
        let from = self.expressions(id, Expressions::flat("from_expressions"))?;
        let to = self.expressions(id, Expressions::flat("to_expressions"))?;
        Ok(format!("FROM ({from}) TO ({to})"))
    }

    // py: generator.py::Generator.partitionedofproperty_sql
    pub fn partitionedofproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("partitionedofproperty_sql");
        let this = self.sql_key(id, "this")?;
        let values = match self.ast.child(id, "expression") {
            Some(spec) if self.ast.is(spec, Kind::PartitionBoundSpec) => {
                format!(" FOR VALUES {}", self.sql(spec)?)
            }
            _ => " DEFAULT".to_owned(),
        };
        Ok(format!("PARTITION OF {this}{values}"))
    }

    // py: generator.py::Generator.lockingproperty_sql
    pub fn lockingproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("lockingproperty_sql");
        let mut required = |key: &str| match self.ast.get(id, key).is_none() {
            true => Ok("None".to_owned()),
            false => self.str_of(id, key),
        };
        let (kind, lock_type) = (required("kind")?, required("lock_type")?);
        let mut for_or_in = self.str_of(id, "for_or_in")?;
        if !for_or_in.is_empty() {
            for_or_in.insert(0, ' ');
        }
        let override_ = word(self.flag(id, "override"), " OVERRIDE");
        let this = self.clause_of(id, "this", " ")?;
        Ok(format!(
            "LOCKING {kind}{this}{for_or_in} {lock_type}{override_}"
        ))
    }

    // py: generator.py::Generator.withdataproperty_sql
    pub fn withdataproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("withdataproperty_sql");
        let no = word(self.flag(id, "no"), "NO ");
        let statistics = match self.ast.get(id, "statistics") {
            Value::None => "",
            value if value.truthy() => " AND STATISTICS",
            _ => " AND NO STATISTICS",
        };
        Ok(format!("WITH {no}DATA{statistics}"))
    }

    // py: generator.py::Generator.withsystemversioningproperty_sql
    pub fn withsystemversioningproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("withsystemversioningproperty_sql");
        let this = self.clause_of(id, "this", "HISTORY_TABLE=")?;
        let consistency = self.clause_of(id, "data_consistency", "DATA_CONSISTENCY_CHECK=")?;
        let retention = self.clause_of(id, "retention_period", "HISTORY_RETENTION_PERIOD=")?;
        let on = if this.is_empty() {
            word(self.flag(id, "on"), "ON").to_owned()
        } else {
            let args: Vec<Value> = [this, consistency, retention]
                .into_iter()
                .filter(|arg| !arg.is_empty())
                .map(Value::from)
                .collect();
            self.func("ON", &args)?
        };
        let on = if on.is_empty() { "OFF".to_owned() } else { on };
        let sql = format!("SYSTEM_VERSIONING={on}");
        Ok(match self.flag(id, "with_") {
            true => format!("WITH({sql})"),
            false => sql,
        })
    }

    // py: generator.py::Generator.datadeletionproperty_sql
    pub fn datadeletionproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("datadeletionproperty_sql");
        let mut on = if self.flag(id, "on") { "ON" } else { "OFF" }.to_owned();
        let filter = self.clause_of(id, "filter_column", "FILTER_COLUMN=")?;
        let retention = self.clause_of(id, "retention_period", "RETENTION_PERIOD=")?;
        let args: Vec<Value> = [filter, retention]
            .into_iter()
            .filter(|arg| !arg.is_empty())
            .map(Value::from)
            .collect();
        if !args.is_empty() {
            on = self.func("ON", &args)?;
        }
        Ok(format!("DATA_DELETION={on}"))
    }

    // py: generator.py::Generator.rowformatdelimitedproperty_sql
    pub fn rowformatdelimitedproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("rowformatdelimitedproperty_sql");
        let mut sql = "ROW FORMAT DELIMITED".to_owned();
        for (key, clause) in [
            ("fields", " FIELDS TERMINATED BY "),
            ("escaped", " ESCAPED BY "),
            ("collection_items", " COLLECTION ITEMS TERMINATED BY "),
            ("map_keys", " MAP KEYS TERMINATED BY "),
            ("lines", " LINES TERMINATED BY "),
            ("null", " NULL DEFINED AS "),
        ] {
            sql.push_str(&self.clause_of(id, key, clause)?);
        }
        Ok(sql)
    }

    // py: generator.py::Generator.clusterproperty_sql
    pub fn clusterproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("clusterproperty_sql");
        if self.ast.get(id, "this").truthy() {
            let message = format!("Unsupported CLUSTER BY {}", self.sql_key(id, "this")?);
            self.unsupported(&message)?;
            return Ok(String::new());
        }
        let items = self.expressions(id, Expressions::flat("expressions"))?;
        Ok(format!("CLUSTER BY ({items})"))
    }

    // py: generator.py::Generator.dictproperty_sql
    pub fn dictproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("dictproperty_sql");
        let this = self.sql_key(id, "this")?;
        let kind = self.sql_key(id, "kind")?;
        let settings = self.expressions(
            id,
            Expressions {
                sep: " ",
                ..Expressions::key("settings")
            },
        )?;
        let args = match settings.is_empty() {
            true => "()".to_owned(),
            false => format!("({}{settings}{}", self.sep(""), self.seg(")", "")),
        };
        Ok(format!("{this}({kind}{args})"))
    }

    // py: generator.py::Generator.dictrange_sql
    pub fn dictrange_sql(&mut self, id: NodeId) -> Sql {
        self.reach("dictrange_sql");
        let this = self.sql_key(id, "this")?;
        let max = self.sql_key(id, "max")?;
        let min = self.sql_key(id, "min")?;
        Ok(format!("{this}(MIN {min} MAX {max})"))
    }

    // py: generator.py::Generator.dictsubproperty_sql
    pub fn dictsubproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("dictsubproperty_sql");
        let this = self.sql_key(id, "this")?;
        Ok(format!("{this} {}", self.sql_key(id, "value")?))
    }

    // py: generator.py::Generator.refreshtriggerproperty_sql
    pub fn refreshtriggerproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("refreshtriggerproperty_sql");
        let method = self.sql_key(id, "method")?;
        let kind = self.sql_key(id, "kind")?;
        if self.ast.get(id, "kind") == &Value::None {
            return Ok(format!("REFRESH {method}"));
        }
        let mut every = self.sql_key(id, "every")?;
        if !every.is_empty() {
            every = format!(" EVERY {every} {}", self.sql_key(id, "unit")?);
        }
        let mut starts = self.sql_key(id, "starts")?;
        if !starts.is_empty() {
            starts = format!(" STARTS {starts}");
        }
        Ok(format!("REFRESH {method} ON {kind}{every}{starts}"))
    }

    // py: generator.py::Generator.partitionbyrangepropertydynamic_sql
    pub fn partitionbyrangepropertydynamic_sql(&mut self, id: NodeId) -> Sql {
        self.reach("partitionbyrangepropertydynamic_sql");
        let start = self.sql_key(id, "start")?;
        let end = self.sql_key(id, "end")?;
        let every = self.ast.child(id, "every");
        if let Some(every) = every
            && self.ast.is(every, Kind::Interval)
            && let Some(this) = self.ast.child(every, "this")
            && self.ast.is_string(this)
        {
            let name = self.ast.name(every).to_owned();
            let number = self.ast.number(&name);
            self.ast.replace(this, number);
        }
        let every = self.sql_key(id, "every")?;
        let [start, end, every] = [start, end, every].map(|sql| self.wrap_sql(&sql));
        Ok(format!("START {start} END {end} EVERY {every}"))
    }

    // py: generator.py::Generator.rollupindex_sql
    pub fn rollupindex_sql(&mut self, id: NodeId) -> Sql {
        self.reach("rollupindex_sql");
        let this = self.sql_key(id, "this")?;
        let columns = self.expressions(id, Expressions::flat("expressions"))?;
        let mut from = self.sql_key(id, "from_index")?;
        if !from.is_empty() {
            from = format!(" FROM {from}");
        }
        let properties = match self.ast.child(id, "properties") {
            Some(properties) => {
                format!(
                    " {}",
                    self.properties(properties, "PROPERTIES", ", ", true)?
                )
            }
            None => String::new(),
        };
        Ok(format!("{this}({columns}){from}{properties}"))
    }

    // py: generator.py::Generator.duplicatekeyproperty_sql
    pub fn duplicatekeyproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("duplicatekeyproperty_sql");
        let items = self.expressions(id, Expressions::flat("expressions"))?;
        Ok(format!("DUPLICATE KEY ({items})"))
    }

    // py: generator.py::Generator.distributedbyproperty_sql
    pub fn distributedbyproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("distributedbyproperty_sql");
        let mut items = self.expressions(id, Expressions::flat("expressions"))?;
        if !items.is_empty() {
            items = format!(" {}", self.wrap_sql(&items));
        }
        let buckets = self.clause_of(id, "buckets", " BUCKETS ")?;
        let kind = self.sql_key(id, "kind")?;
        let order = self.sql_key(id, "order")?;
        Ok(format!("DISTRIBUTED BY {kind}{items}{buckets}{order}"))
    }

    // py: generator.py::Generator.clusteredbyproperty_sql
    pub fn clusteredbyproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("clusteredbyproperty_sql");
        let items = self.expressions(id, Expressions::flat("expressions"))?;
        let mut sorted = self.expressions(id, Expressions::flat("sorted_by"))?;
        if !sorted.is_empty() {
            sorted = format!(" SORTED BY ({sorted})");
        }
        let buckets = self.sql_key(id, "buckets")?;
        Ok(format!(
            "CLUSTERED BY ({items}){sorted} INTO {buckets} BUCKETS"
        ))
    }

    // py: generator.py::Generator.inputoutputformat_sql
    pub fn inputoutputformat_sql(&mut self, id: NodeId) -> Sql {
        self.reach("inputoutputformat_sql");
        let input = self.clause_of(id, "input_format", "INPUTFORMAT ")?;
        let output = self.clause_of(id, "output_format", "OUTPUTFORMAT ")?;
        Ok([input, output].join(&self.sep(" ")))
    }

    // py: generator.py::Generator.mergetreettlaction_sql
    pub fn mergetreettlaction_sql(&mut self, id: NodeId) -> Sql {
        self.reach("mergetreettlaction_sql");
        let this = self.sql_key(id, "this")?;
        let delete = word(self.flag(id, "delete"), " DELETE");
        let recompress = self.clause_of(id, "recompress", " RECOMPRESS ")?;
        let disk = self.clause_of(id, "to_disk", " TO DISK ")?;
        let volume = self.clause_of(id, "to_volume", " TO VOLUME ")?;
        Ok(csv(
            &[this, delete.to_owned(), recompress, disk, volume],
            "",
        ))
    }

    // py: generator.py::Generator.mergetreettl_sql
    pub fn mergetreettl_sql(&mut self, id: NodeId) -> Sql {
        self.reach("mergetreettl_sql");
        let where_ = self.sql_key(id, "where")?;
        let group = self.sql_key(id, "group")?;
        let mut aggregates = self.expressions(id, Expressions::key("aggregates"))?;
        if !aggregates.is_empty() {
            aggregates = self.seg("SET", " ") + &self.seg(&aggregates, " ");
        }
        if where_.is_empty()
            && group.is_empty()
            && aggregates.is_empty()
            && self.ast.expressions(id).len() == 1
        {
            let items = self.expressions(id, Expressions::flat("expressions"))?;
            return Ok(format!("TTL {items}"));
        }
        let items = self.expressions(id, Expressions::default())?;
        Ok(format!(
            "TTL{}{where_}{group}{aggregates}",
            self.seg(&items, " ")
        ))
    }
}

/// `aggregatekeyproperty_sql`, `uniquekeyproperty_sql` and `rollupproperty_sql`.
fn wrapped_key(g: &mut Generator, id: NodeId, prefix: &str) -> Sql {
    let columns = g.expressions(id, Expressions::flat("expressions"))?;
    Ok(format!("{prefix} ({columns})"))
}
