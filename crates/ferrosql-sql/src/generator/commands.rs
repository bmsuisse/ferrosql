//! `DECLARE`, `GRANT`, `COMMENT`, `ANALYZE`, `COPY` and the other one-off statements.

use super::{Expressions, Generator, Sql, SqlFn};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::GeneratorClass;

pub(super) fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Declare => Generator::declare_sql,
        Kind::DeclareItem => Generator::declareitem_sql,
        Kind::Grant => Generator::grant_sql,
        Kind::Revoke => Generator::revoke_sql,
        Kind::GrantPrivilege => Generator::grantprivilege_sql,
        Kind::GrantPrincipal => Generator::grantprincipal_sql,
        Kind::Comment => Generator::comment_sql,
        Kind::Transaction => Generator::transaction_sql,
        Kind::Commit => Generator::commit_sql,
        Kind::Rollback => Generator::rollback_sql,
        Kind::TruncateTable => Generator::truncatetable_sql,
        Kind::Analyze => Generator::analyze_sql,
        Kind::AnalyzeStatistics => Generator::analyzestatistics_sql,
        Kind::AnalyzeHistogram => Generator::analyzehistogram_sql,
        Kind::AnalyzeSample => Generator::analyzesample_sql,
        Kind::AnalyzeListChainedRows => Generator::analyzelistchainedrows_sql,
        Kind::AnalyzeDelete => Generator::analyzedelete_sql,
        Kind::AnalyzeValidate => Generator::analyzevalidate_sql,
        Kind::Describe => Generator::describe_sql,
        Kind::Copy => Generator::copy_sql,
        Kind::CopyParameter => Generator::copyparameter_sql,
        Kind::Credentials => Generator::credentials_sql,
        Kind::Pragma => Generator::pragma_sql,
        Kind::Cache => Generator::cache_sql,
        Kind::Uncache => Generator::uncache_sql,
        Kind::Use => Generator::use_sql,
        Kind::Match => Generator::match_sql,
        Kind::Attach => Generator::attach_sql,
        Kind::ModuleProperty => Generator::moduleproperty_sql,
        Kind::ConditionalInsert => Generator::conditionalinsert_sql,
        Kind::LockingStatement => Generator::lockingstatement_sql,
        Kind::QueryBand => Generator::queryband_sql,
        Kind::Kill => Generator::kill_sql,
        // py: generator.py::Generator.pseudocolumn_sql
        Kind::Pseudocolumn => Generator::column_sql,
        Kind::LoadData => Generator::loaddata_sql,
        Kind::UsingProperty => Generator::usingproperty_sql,
        Kind::Show
        | Kind::Install
        | Kind::StoredProcedure
        | Kind::FunctionSpecification
        | Kind::IfBlock
        | Kind::CaseStatement
        | Kind::WhileBlock
        | Kind::LoopBlock
        | Kind::RepeatBlock
        | Kind::Leave
        | Kind::Iterate
        | Kind::Execute
        | Kind::ExecuteSql => Generator::unsupported_statement,
        _ => return None,
    })
}

// py: generator.py::Generator.show_sql, install_sql, functionspecification_sql, ... execute_sql: each only reports itself
const UNSUPPORTED: &[(Kind, &str)] = &[
    (Kind::Show, "Unsupported SHOW statement"),
    (Kind::Install, "Unsupported INSTALL statement"),
    (Kind::StoredProcedure, "Unsupported Stored Procedure syntax"),
    (
        Kind::FunctionSpecification,
        "Unsupported Inline UDFs syntax",
    ),
    (Kind::IfBlock, "Unsupported If block syntax"),
    (Kind::CaseStatement, "Unsupported Case statement syntax"),
    (Kind::WhileBlock, "Unsupported While block syntax"),
    (Kind::LoopBlock, "Unsupported Loop block syntax"),
    (Kind::RepeatBlock, "Unsupported Repeat block syntax"),
    (Kind::Leave, "Unsupported Leave syntax"),
    (Kind::Iterate, "Unsupported Iterate syntax"),
    (Kind::Execute, "Unsupported Execute syntax"),
    (Kind::ExecuteSql, "Unsupported Execute syntax"),
];

impl Generator {
    fn unsupported_statement(&mut self, id: NodeId) -> Sql {
        let kind = self.ast[id].kind;
        if let Some((_, message)) = UNSUPPORTED.iter().find(|(entry, _)| *entry == kind) {
            self.unsupported(message)?;
        }
        Ok(String::new())
    }

    // py: generator.py::Generator.usingproperty_sql
    pub fn usingproperty_sql(&mut self, id: NodeId) -> Sql {
        let kind = match self.ast.get(id, "kind").is_none() {
            true => "None".to_owned(),
            false => self.str_of(id, "kind")?,
        };
        let this = self.sql_key(id, "this")?;
        Ok(format!("USING {kind} {this}"))
    }

    fn around(&mut self, id: NodeId, key: &str, before: &str, after: &str) -> Sql {
        let sql = self.sql_key(id, key)?;
        Ok(match sql.is_empty() {
            true => sql,
            false => format!("{before}{sql}{after}"),
        })
    }

    // py: generator.py::Generator.declare_sql
    pub fn declare_sql(&mut self, id: NodeId) -> Sql {
        self.reach("declare_sql");
        let replace = if self.flag(id, "replace") {
            "OR REPLACE "
        } else {
            ""
        };
        let expressions = self.expressions(id, Expressions::flat("expressions"))?;
        Ok(format!("DECLARE {replace}{expressions}"))
    }

    // py: generator.py::Generator.declareitem_sql
    pub fn declareitem_sql(&mut self, id: NodeId) -> Sql {
        self.reach("declareitem_sql");
        let variables = self.expressions(id, Expressions::key("this"))?;
        let assign = self.flags.declare_default_assignment;
        let default = self.sql_key(id, "default")?;
        let default = match default.is_empty() {
            true => default,
            false => format!(" {assign} {default}"),
        };

        let mut kind = self.sql_key(id, "kind")?;
        if self
            .ast
            .child(id, "kind")
            .is_some_and(|kind| self.ast.is(kind, Kind::Schema))
        {
            kind = format!("TABLE {kind}");
        }
        if !kind.is_empty() {
            kind.insert(0, ' ');
        }
        Ok(format!("{variables}{kind}{default}"))
    }

    // py: generator.py::Generator.grant_sql
    pub fn grant_sql(&mut self, id: NodeId) -> Sql {
        self.reach("grant_sql");
        self.grant_or_revoke_sql(id, "GRANT", "TO", "", " WITH GRANT OPTION")
    }

    // py: generator.py::Generator.revoke_sql
    pub fn revoke_sql(&mut self, id: NodeId) -> Sql {
        self.reach("revoke_sql");
        self.grant_or_revoke_sql(id, "REVOKE", "FROM", "GRANT OPTION FOR ", "")
    }

    // py: generator.py::Generator._grant_or_revoke_sql
    fn grant_or_revoke_sql(
        &mut self,
        id: NodeId,
        keyword: &str,
        preposition: &str,
        prefix: &str,
        suffix: &str,
    ) -> Sql {
        self.reach("_grant_or_revoke_sql");
        let granted = self.flag(id, "grant_option");
        let prefix = if granted { prefix } else { "" };
        let privileges = self.expressions(id, Expressions::flat("privileges"))?;
        let kind = self.around(id, "kind", " ", "")?;
        let securable = self.around(id, "securable", " ", "")?;
        let principals = self.expressions(id, Expressions::flat("principals"))?;
        let suffix = if granted { suffix } else { "" };
        let cascade = self.around(id, "cascade", " ", "")?;
        Ok(format!(
            "{keyword} {prefix}{privileges} ON{kind}{securable} {preposition} {principals}{suffix}{cascade}"
        ))
    }

    // py: generator.py::Generator.grantprivilege_sql
    pub fn grantprivilege_sql(&mut self, id: NodeId) -> Sql {
        self.reach("grantprivilege_sql");
        let this = self.sql_key(id, "this")?;
        let columns = self.expressions(id, Expressions::flat("expressions"))?;
        Ok(match columns.is_empty() {
            true => this,
            false => format!("{this}({columns})"),
        })
    }

    // py: generator.py::Generator.grantprincipal_sql
    pub fn grantprincipal_sql(&mut self, id: NodeId) -> Sql {
        self.reach("grantprincipal_sql");
        let this = self.sql_key(id, "this")?;
        let kind = self.around(id, "kind", "", " ")?;
        Ok(format!("{kind}{this}"))
    }

    // py: generator.py::Generator.comment_sql
    pub fn comment_sql(&mut self, id: NodeId) -> Sql {
        self.reach("comment_sql");
        let this = self.sql_key(id, "this")?;
        let kind = self.str_of(id, "kind")?;
        let materialized = if self.flag(id, "materialized") {
            " MATERIALIZED"
        } else {
            ""
        };
        let exists = if self.flag(id, "exists") {
            " IF EXISTS "
        } else {
            " "
        };
        let expression = self.sql_key(id, "expression")?;
        Ok(format!(
            "COMMENT{exists}ON{materialized} {kind} {this} IS {expression}"
        ))
    }

    // py: generator.py::Generator.transaction_sql
    pub fn transaction_sql(&mut self, id: NodeId) -> Sql {
        self.reach("transaction_sql");
        let mut modes = self.expressions(id, Expressions::key("modes"))?;
        if !modes.is_empty() {
            modes.insert(0, ' ');
        }
        Ok(format!("BEGIN{modes}"))
    }

    // py: generator.py::Generator.commit_sql
    pub fn commit_sql(&mut self, id: NodeId) -> Sql {
        self.reach("commit_sql");
        let chain = match self.ast.get(id, "chain") {
            Value::None => "",
            chain if chain.truthy() => " AND CHAIN",
            _ => " AND NO CHAIN",
        };
        Ok(format!("COMMIT{chain}"))
    }

    // py: generator.py::Generator.rollback_sql
    pub fn rollback_sql(&mut self, id: NodeId) -> Sql {
        self.reach("rollback_sql");
        Ok(match self.ast.child(id, "savepoint") {
            Some(savepoint) => format!("ROLLBACK TO {}", self.default_sql(savepoint)?),
            None => "ROLLBACK".to_owned(),
        })
    }

    // py: generator.py::Generator.truncatetable_sql
    pub fn truncatetable_sql(&mut self, id: NodeId) -> Sql {
        self.reach("truncatetable_sql");
        let target = if self.flag(id, "is_database") {
            "DATABASE"
        } else {
            "TABLE"
        };
        let tables = self.expressions(id, Expressions::default())?;
        let exists = if self.flag(id, "exists") {
            " IF EXISTS"
        } else {
            ""
        };
        let cluster = self.around(id, "cluster", " ", "")?;
        let identity = self.around(id, "identity", " ", " IDENTITY")?;
        let option = self.around(id, "option", " ", "")?;
        let partition = self.around(id, "partition", " ", "")?;
        Ok(format!(
            "TRUNCATE {target}{exists} {tables}{cluster}{identity}{option}{partition}"
        ))
    }

    // py: generator.py::Generator.analyze_sql
    pub fn analyze_sql(&mut self, id: NodeId) -> Sql {
        self.reach("analyze_sql");
        let mut options = self.expressions(
            id,
            Expressions {
                sep: " ",
                ..Expressions::key("options")
            },
        )?;
        if !options.is_empty() {
            options.insert(0, ' ');
        }
        let kind = self.around(id, "kind", " ", "")?;
        let mut tables = self.expressions(id, Expressions::flat("tables"))?;
        if !tables.is_empty() {
            tables.insert(0, ' ');
        }
        let mode = self.around(id, "mode", " ", "")?;
        let properties = self.around(id, "properties", " ", "")?;
        let partition = self.around(id, "partition", " ", "")?;
        let inner = self.around(id, "expression", " ", "")?;
        Ok(format!(
            "ANALYZE{options}{kind}{tables}{partition}{mode}{inner}{properties}"
        ))
    }

    // py: generator.py::Generator.analyzestatistics_sql
    pub fn analyzestatistics_sql(&mut self, id: NodeId) -> Sql {
        self.reach("analyzestatistics_sql");
        let kind = self.sql_key(id, "kind")?;
        let option = self.around(id, "option", " ", "")?;
        let this = self.around(id, "this", " ", "")?;
        let mut columns = self.expressions(id, Expressions::default())?;
        if !columns.is_empty() {
            columns.insert(0, ' ');
        }
        Ok(format!("{kind}{option} STATISTICS{this}{columns}"))
    }

    // py: generator.py::Generator.analyzehistogram_sql
    pub fn analyzehistogram_sql(&mut self, id: NodeId) -> Sql {
        self.reach("analyzehistogram_sql");
        let this = self.sql_key(id, "this")?;
        let columns = self.expressions(id, Expressions::default())?;
        let inner = self.around(id, "expression", " ", "")?;
        let update = self.around(id, "update_options", " ", " UPDATE")?;
        Ok(format!("{this} HISTOGRAM ON {columns}{inner}{update}"))
    }

    // py: generator.py::Generator.analyzesample_sql
    pub fn analyzesample_sql(&mut self, id: NodeId) -> Sql {
        self.reach("analyzesample_sql");
        let kind = self.sql_key(id, "kind")?;
        let sample = self.sql_key(id, "sample")?;
        Ok(format!("SAMPLE {sample} {kind}"))
    }

    // py: generator.py::Generator.analyzelistchainedrows_sql
    pub fn analyzelistchainedrows_sql(&mut self, id: NodeId) -> Sql {
        self.reach("analyzelistchainedrows_sql");
        let inner = self.sql_key(id, "expression")?;
        Ok(format!("LIST CHAINED ROWS{inner}"))
    }

    // py: generator.py::Generator.analyzedelete_sql
    pub fn analyzedelete_sql(&mut self, id: NodeId) -> Sql {
        self.reach("analyzedelete_sql");
        let kind = self.around(id, "kind", " ", "")?;
        Ok(format!("DELETE{kind} STATISTICS"))
    }

    // py: generator.py::Generator.TRANSFORMS[AnalyzeWith]
    pub(super) fn analyzewith_entry(&mut self, id: NodeId) -> Sql {
        self.expressions(
            id,
            Expressions {
                prefix: "WITH ",
                sep: " ",
                ..Expressions::default()
            },
        )
    }

    // py: generator.py::Generator.TRANSFORMS[UsingData]
    pub(super) fn usingdata_entry(&mut self, id: NodeId) -> Sql {
        Ok(format!("USING DATA {}", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.analyzevalidate_sql
    pub fn analyzevalidate_sql(&mut self, id: NodeId) -> Sql {
        self.reach("analyzevalidate_sql");
        let kind = self.sql_key(id, "kind")?;
        let this = self.around(id, "this", " ", "")?;
        let inner = self.sql_key(id, "expression")?;
        Ok(format!("VALIDATE {kind}{this}{inner}"))
    }

    // py: generator.py::Generator.describe_sql
    pub fn describe_sql(&mut self, id: NodeId) -> Sql {
        self.reach("describe_sql");
        for name in [
            "partition_start",
            "partition_end",
            "force",
            "mode",
            "method",
            "partitions",
        ] {
            self.warn_unsupported_arg(id, name)?;
        }
        let style = match self.str_of(id, "style")? {
            text if text.is_empty() => text,
            text => format!(" {text}"),
        };
        let partition = self.around(id, "partition", " ", "")?;
        let format = self.around(id, "format", " ", "")?;
        let as_json = if self.flag(id, "as_json") {
            " AS JSON"
        } else {
            ""
        };
        let this = self.sql_key(id, "this")?;
        // DESCRIBE alone looks for a table, so Spark's other objects keep their kind
        // (docs/fixes.md)
        let kind = match self.str_of(id, "kind")?.to_uppercase() {
            kind if matches!(
                kind.as_str(),
                "FUNCTION" | "PROCEDURE" | "SCHEMA" | "DATABASE"
            ) && self.class.lineage().contains(&GeneratorClass::Hive)
                && !self.ast[id].meta.get("kind_is_name").truthy() =>
            {
                format!(" {kind}")
            }
            _ => String::new(),
        };
        Ok(format!(
            "DESCRIBE{kind}{style}{format} {this}{partition}{as_json}"
        ))
    }

    // py: generator.py::Generator.copy_sql
    pub fn copy_sql(&mut self, id: NodeId) -> Sql {
        self.reach("copy_sql");
        let this = self.sql_key(id, "this")?;
        let into = if self.flags.copy_has_into_keyword {
            " INTO "
        } else {
            " "
        };

        let mut credentials = self.sql_key(id, "credentials")?;
        if !credentials.is_empty() {
            credentials = self.seg(&credentials, " ");
        }
        let files = self.expressions(id, Expressions::flat("files"))?;
        let kind = match files.is_empty() {
            true => String::new(),
            false => {
                let direction = if self.flag(id, "kind") { "FROM" } else { "TO" };
                self.seg(direction, " ")
            }
        };

        let wrapped = self.flags.copy_params_are_wrapped;
        let sep = if self.dialect.copy_params_are_csv {
            ", "
        } else {
            " "
        };
        let mut params = self.expressions(
            id,
            Expressions {
                sep,
                new_line: true,
                skip_last: true,
                skip_first: true,
                indent: wrapped,
                ..Expressions::key("params")
            },
        )?;
        if !params.is_empty() {
            if wrapped {
                params = format!(" WITH ({params})");
            } else if !self.options.pretty && !(files.is_empty() && credentials.is_empty()) {
                params.insert(0, ' ');
            }
        }
        Ok(format!(
            "COPY{into}{this}{kind} {files}{credentials}{params}"
        ))
    }

    // py: generator.py::Generator.copyparameter_sql
    pub fn copyparameter_sql(&mut self, id: NodeId) -> Sql {
        self.reach("copyparameter_sql");
        let option = self.sql_key(id, "this")?;

        if !self.ast.expressions(id).is_empty() {
            let upper = option.to_uppercase();
            // Snowflake FILE_FORMAT options are separated by whitespace
            let sep = if upper == "FILE_FORMAT" { " " } else { ", " };
            // Databricks copy/format options do not set their list of values with EQ
            let op = if matches!(upper.as_str(), "COPY_OPTIONS" | "FORMAT_OPTIONS") {
                " "
            } else {
                " = "
            };
            let values = self.expressions(
                id,
                Expressions {
                    sep,
                    ..Expressions::flat("expressions")
                },
            )?;
            return Ok(format!("{option}{op}({values})"));
        }

        let value = self.sql_key(id, "expression")?;
        if value.is_empty() {
            return Ok(option);
        }
        let op = if self.flags.copy_params_eq_required {
            " = "
        } else {
            " "
        };
        Ok(format!("{option}{op}{value}"))
    }

    // py: generator.py::Generator.credentials_sql
    pub fn credentials_sql(&mut self, id: NodeId) -> Sql {
        self.reach("credentials_sql");
        let spaced = |key| Expressions {
            sep: " ",
            ..Expressions::flat(key)
        };
        let literal = self
            .ast
            .child(id, "credentials")
            .is_some_and(|value| self.ast.is(value, Kind::Literal));
        let credentials = if literal {
            self.around(id, "credentials", "CREDENTIALS ", "")?
        } else {
            let values = self.expressions(id, spaced("credentials"))?;
            match self.ast.get(id, "credentials") {
                Value::None => String::new(),
                _ => format!("CREDENTIALS = ({values})"),
            }
        };
        let storage = self.around(id, "storage", "STORAGE_INTEGRATION = ", "")?;
        let mut encryption = self.expressions(id, spaced("encryption"))?;
        if !encryption.is_empty() {
            encryption = format!(" ENCRYPTION = ({encryption})");
        }
        let iam_role = self.around(id, "iam_role", "IAM_ROLE ", "")?;
        let region = self.around(id, "region", " REGION ", "")?;
        Ok(format!(
            "{credentials}{storage}{encryption}{iam_role}{region}"
        ))
    }

    // py: generator.py::Generator.pragma_sql
    pub fn pragma_sql(&mut self, id: NodeId) -> Sql {
        self.reach("pragma_sql");
        Ok(format!("PRAGMA {}", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.cache_sql
    pub fn cache_sql(&mut self, id: NodeId) -> Sql {
        self.reach("cache_sql");
        let lazy = if self.flag(id, "lazy") { " LAZY" } else { "" };
        let table = self.sql_key(id, "this")?;
        let pair = match self.ast.child(id, "options") {
            Some(node) => [0, 1]
                .map(|index| {
                    let this = self.ast.copy(node);
                    let index = self.ast.number(&index.to_string());
                    Value::Node(make!(
                        self.ast,
                        Kind::Bracket,
                        this,
                        expressions = vec![index]
                    ))
                })
                .to_vec(),
            None => self.ast.get(id, "options").items().to_vec(),
        };
        let options = match &pair[..] {
            [key, value, ..] => {
                let key = self.sql_value(key)?;
                let value = self.sql_value(value)?;
                format!(" OPTIONS({key} = {value})")
            }
            _ => String::new(),
        };
        let mut sql = self.sql_key(id, "expression")?;
        if !sql.is_empty() {
            sql = format!(" AS{}{sql}", self.sep(" "));
        }
        let sql = format!("CACHE{lazy} TABLE {table}{options}{sql}");
        self.prepend_ctes(id, sql)
    }

    // py: generator.py::Generator.uncache_sql
    pub fn uncache_sql(&mut self, id: NodeId) -> Sql {
        self.reach("uncache_sql");
        let table = self.sql_key(id, "this")?;
        let exists = if self.flag(id, "exists") {
            " IF EXISTS"
        } else {
            ""
        };
        Ok(format!("UNCACHE TABLE{exists} {table}"))
    }

    // py: generator.py::Generator.use_sql
    pub fn use_sql(&mut self, id: NodeId) -> Sql {
        self.reach("use_sql");
        let kind = self.around(id, "kind", " ", "")?;
        let mut this = self.sql_key(id, "this")?;
        if this.is_empty() {
            this = self.expressions(id, Expressions::flat("expressions"))?;
        }
        if !this.is_empty() {
            this.insert(0, ' ');
        }
        Ok(format!("USE{kind}{this}"))
    }

    // py: generator.py::Generator.match_sql
    pub fn match_sql(&mut self, id: NodeId) -> Sql {
        self.reach("match_sql");
        if self.flag(id, "kind") || self.flag(id, "analyzer") {
            self.unsupported(
                "MATCH variants and USING ANALYZER are not supported in this dialect",
            )?;
        }
        self.binary(id, "MATCH")
    }

    // py: generator.py::Generator.attach_sql
    pub fn attach_sql(&mut self, id: NodeId) -> Sql {
        self.reach("attach_sql");
        let this = self.sql_key(id, "this")?;
        let exists = match self.flag(id, "exists") {
            true => " IF NOT EXISTS",
            false => "",
        };
        let mut expressions = self.expressions(id, Expressions::default())?;
        if !expressions.is_empty() {
            expressions = format!(" ({expressions})");
        }
        Ok(format!("ATTACH{exists} {this}{expressions}"))
    }

    // py: generator.py::Generator.moduleproperty_sql
    pub fn moduleproperty_sql(&mut self, id: NodeId) -> Sql {
        self.reach("moduleproperty_sql");
        let mut expressions = self.expressions(id, Expressions::flat("expressions"))?;
        if !expressions.is_empty() {
            expressions = format!("({expressions})");
        }
        Ok(format!("USING {}{expressions}", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.conditionalinsert_sql
    pub fn conditionalinsert_sql(&mut self, id: NodeId) -> Sql {
        self.reach("conditionalinsert_sql");
        let otherwise = if self.flag(id, "else_") { "ELSE " } else { "" };
        let mut condition = self.sql_key(id, "expression")?;
        condition = match condition.is_empty() {
            true => otherwise.to_owned(),
            false => format!("WHEN {condition} THEN "),
        };
        let insert: String = self
            .sql_key(id, "this")?
            .chars()
            .skip("INSERT".len())
            .collect();
        Ok(format!("{condition}{}", insert.trim()))
    }

    // py: generator.py::Generator.lockingstatement_sql
    pub fn lockingstatement_sql(&mut self, id: NodeId) -> Sql {
        self.reach("lockingstatement_sql");
        self.unsupported("LOCKING request modifier is not supported")?;
        self.sql_key(id, "expression")
    }

    // py: generator.py::Generator.queryband_sql
    pub fn queryband_sql(&mut self, id: NodeId) -> Sql {
        self.reach("queryband_sql");
        let this = self.sql_key(id, "this")?;
        let update = if self.flag(id, "update") {
            " UPDATE"
        } else {
            ""
        };
        let scope = self.around(id, "scope", " FOR ", "")?;
        Ok(format!("QUERY_BAND = {this}{update}{scope}"))
    }

    // py: generator.py::Generator.kill_sql
    pub fn kill_sql(&mut self, id: NodeId) -> Sql {
        self.reach("kill_sql");
        let kind = self.around(id, "kind", " ", "")?;
        let this = self.around(id, "this", " ", "")?;
        Ok(format!("KILL{kind}{this}"))
    }

    // py: generator.py::Generator.loaddata_sql
    pub fn loaddata_sql(&mut self, id: NodeId) -> Sql {
        self.reach("loaddata_sql");
        let overwriting = self.flag(id, "overwrite");
        let overwrite = if overwriting { " OVERWRITE" } else { "" };
        let this = self.sql_key(id, "this")?;

        if let Some(files) = self.ast.child(id, "files") {
            let files = self.expressions(files, Expressions::flat("expressions"))?;
            let files = self.wrap_sql(&files);
            let target = if overwriting {
                " "
            } else if self.flag(id, "temp") {
                " INTO TEMP TABLE "
            } else {
                " INTO TABLE "
            };
            return Ok(format!(
                "LOAD DATA{overwrite}{target}{this} FROM FILES{files}"
            ));
        }

        let local = if self.flag(id, "local") { " LOCAL" } else { "" };
        let inpath = self.sql_key(id, "inpath")?;
        let partition = self.around(id, "partition", " ", "")?;
        let input_format = self.around(id, "input_format", " INPUTFORMAT ", "")?;
        let serde = self.around(id, "serde", " SERDE ", "")?;
        Ok(format!(
            "LOAD DATA{local} INPATH {inpath}{overwrite} INTO TABLE {this}{partition}{input_format}{serde}"
        ))
    }
}
