//! `INSERT`, `UPDATE`, `DELETE` and `MERGE`.

use super::{Expressions, Generator, Sql, SqlFn};
use crate::ast::{Kind, NodeId, Value};

pub(super) fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Insert => Generator::insert_sql,
        Kind::Update => Generator::update_sql,
        Kind::Delete => Generator::delete_sql,
        Kind::Merge => Generator::merge_sql,
        Kind::When => Generator::when_sql,
        Kind::Whens => Generator::whens_sql,
        Kind::Directory => Generator::directory_sql,
        Kind::OnConflict => Generator::onconflict_sql,
        Kind::Returning => Generator::returning_sql,
        _ => return None,
    })
}

impl Generator {
    // py: generator.py::Generator.directory_sql
    pub fn directory_sql(&mut self, id: NodeId) -> Sql {
        self.reach("directory_sql");
        let local = if self.flag(id, "local") { "LOCAL " } else { "" };
        let format = self.clause_of(id, "row_format", " ")?;
        let this = self.sql_key(id, "this")?;
        Ok(format!("{local}DIRECTORY {this}{format}"))
    }

    // py: generator.py::Generator.delete_sql
    pub fn delete_sql(&mut self, id: NodeId) -> Sql {
        self.reach("delete_sql");
        let hint = self.sql_key(id, "hint")?;
        let this = self.clause_of(id, "this", " FROM ")?;
        let mut using = self.expressions(id, Expressions::key("using"))?;
        if !using.is_empty() {
            using = format!(" USING {using}");
        }
        let cluster = self.clause_of(id, "cluster", " ")?;
        let where_ = self.sql_key(id, "where")?;
        let returning = self.sql_key(id, "returning")?;
        let order = self.sql_key(id, "order")?;
        let (top, limit) = self.dml_limit(id)?;
        let mut tables = self.expressions(id, Expressions::key("tables"))?;
        if !tables.is_empty() {
            tables.insert(0, ' ');
        }
        // T-SQL's `OUTPUT` follows the table which is deleted from: `DELETE FROM t OUTPUT ..`, but
        // `DELETE t OUTPUT .. FROM u`
        let after_this = self.flags.returning_end || tables.is_empty() && self.dialect.is_tsql();
        let body = match (self.flags.returning_end, after_this) {
            (true, _) => format!("{this}{using}{cluster}{where_}{returning}{order}{limit}"),
            (false, true) => format!("{this}{returning}{using}{cluster}{where_}{order}{limit}"),
            (false, false) => format!("{returning}{this}{using}{cluster}{where_}{order}{limit}"),
        };
        self.prepend_ctes(id, format!("DELETE{hint}{top}{tables}{body}"))
    }

    /// T-SQL's `TOP (n) [PERCENT]` of a `DELETE`, `UPDATE` or `INSERT`, and elsewhere the `LIMIT`.
    /// It is written where it cannot run too: dropped, the statement would change every row.
    fn dml_limit(&mut self, id: NodeId) -> Result<(String, String), crate::errors::SqlglotError> {
        let Some(limit) = self.ast.child(id, "limit") else {
            return Ok((String::new(), String::new()));
        };
        let name = self.dialect.data.name;
        // An offset has no `TOP`: written as it is, which T-SQL refuses
        if matches!(name, "tsql" | "fabric") && self.ast.child(limit, "offset").is_none() {
            let number = self.sql_key(limit, "expression")?;
            let options = self.sql_key(limit, "limit_options")?;
            return Ok((format!(" TOP ({number}){options}"), String::new()));
        }
        if !matches!(
            name,
            "" | "mysql" | "doris" | "starrocks" | "singlestore" | "sqlite"
        ) || self.ast.child(limit, "limit_options").is_some()
            || self.ast.is(id, Kind::Insert)
        {
            self.unsupported("A row limit of DELETE, UPDATE or INSERT is not supported")?;
        }
        Ok((String::new(), self.sql(limit)?))
    }

    // py: generator.py::Generator.insert_sql
    pub fn insert_sql(&mut self, id: NodeId) -> Sql {
        self.reach("insert_sql");
        let hint = self.sql_key(id, "hint")?;
        let overwrite = self.flag(id, "overwrite");
        let directory = self
            .ast
            .child(id, "this")
            .is_some_and(|this| self.ast.is(this, Kind::Directory));
        let mut this = match (overwrite, directory) {
            (true, true) => " OVERWRITE",
            (true, false) => self.flags.insert_overwrite,
            (false, _) => " INTO",
        }
        .to_owned();

        let stored = self.clause_of(id, "stored", " ")?;
        let alternative = match self.str_of(id, "alternative")? {
            text if text.is_empty() => text,
            text => format!(" OR {text}"),
        };
        let ignore = if self.flag(id, "ignore") {
            " IGNORE"
        } else {
            ""
        };
        if self.flag(id, "is_function") {
            this.push_str(" FUNCTION");
        }
        let target = self.sql_key(id, "this")?;
        let alias = self.prefixed_key(id, " AS ", "alias")?;
        let this = format!("{this} {target}{alias}");

        let mut evolution = "";
        if self.flag(id, "schema_evolution") {
            match self.dialect.data.name {
                "databricks" => evolution = " WITH SCHEMA EVOLUTION",
                _ => self.unsupported("INSERT WITH SCHEMA EVOLUTION is not supported")?,
            }
        }

        let exists = if self.flag(id, "exists") {
            " IF EXISTS"
        } else {
            ""
        };
        let mut where_ = self.sql_key(id, "where")?;
        if !where_.is_empty() {
            where_ = format!("{}REPLACE WHERE {where_}", self.sep(" "));
        }
        let mut using = self.expressions(id, Expressions::flat("using"))?;
        if !using.is_empty() {
            using = format!("{}REPLACE USING ({using})", self.sep(" "));
        }
        let mut replace_on = self.sql_key(id, "replace_on")?;
        if !replace_on.is_empty() {
            replace_on = format!("{}REPLACE ON {replace_on}", self.sep(" "));
        }
        if matches!(self.dialect.data.name, "duckdb" | "postgres") {
            let replaced = [
                (!where_.is_empty(), "REPLACE WHERE"),
                (!using.is_empty(), "REPLACE USING"),
                (!replace_on.is_empty(), "REPLACE ON"),
                (overwrite && !directory, "OVERWRITE"),
            ];
            for (present, name) in replaced {
                if present {
                    self.unsupported(&format!("INSERT {name} is not supported"))?;
                }
            }
        }
        let expression = format!("{}{}", self.sep(" "), self.sql_key(id, "expression")?);
        let conflict = self.clause_of(id, "conflict", " ")?;
        let by_name = if self.flag(id, "by_name") {
            " BY NAME"
        } else {
            ""
        };
        let default = if self.flag(id, "default") {
            "DEFAULT VALUES"
        } else {
            ""
        };
        let returning = self.sql_key(id, "returning")?;
        let body = match self.flags.returning_end {
            true => format!("{expression}{conflict}{default}{returning}"),
            false => format!("{returning}{expression}{conflict}{default}"),
        };
        let (top, limit) = self.dml_limit(id)?;
        let partition = self.clause_of(id, "partition", " ")?;
        let settings = self.clause_of(id, "settings", " ")?;
        let source = self.clause_of(id, "source", "TABLE ")?;
        let sql = format!(
            "INSERT{hint}{evolution}{alternative}{ignore}{top}{this}{stored}{by_name}{exists}{partition}{settings}{where_}{using}{replace_on}{body}{source}{limit}"
        );
        self.prepend_ctes(id, sql)
    }

    // py: generator.py::Generator.onconflict_sql
    pub fn onconflict_sql(&mut self, id: NodeId) -> Sql {
        self.reach("onconflict_sql");
        let conflict = match self.flag(id, "duplicate") {
            true => "ON DUPLICATE KEY",
            false => "ON CONFLICT",
        };
        let constraint = self.clause_of(id, "constraint", " ON CONSTRAINT ")?;
        let mut keys = self.expressions(id, Expressions::flat("conflict_keys"))?;
        if !keys.is_empty() {
            keys = format!("({keys})");
        }
        let predicate = self.sql_key(id, "index_predicate")?;
        let action = self.sql_key(id, "action")?;
        let mut expressions = self.expressions(id, Expressions::flat("expressions"))?;
        if !expressions.is_empty() {
            let set = match self.flags.duplicate_key_update_with_set {
                true => "SET ",
                false => "",
            };
            expressions = format!(" {set}{expressions}");
        }
        let where_ = self.sql_key(id, "where")?;
        Ok(format!(
            "{conflict}{constraint}{keys}{predicate} {action}{expressions}{where_}"
        ))
    }

    // py: generator.py::Generator.returning_sql
    pub fn returning_sql(&mut self, id: NodeId) -> Sql {
        self.reach("returning_sql");
        let items = self.expressions(id, Expressions::flat("expressions"))?;
        Ok(format!("{} {items}", self.seg("RETURNING", " ")))
    }

    // py: generator.py::Generator._update_from_joins_sql
    fn update_from_joins_sql(
        &mut self,
        id: NodeId,
    ) -> Result<(String, String), crate::errors::SqlglotError> {
        self.reach("_update_from_joins_sql");
        let from = self.ast.child(id, "from_");
        let Some(from) = from.filter(|_| !self.flags.update_statement_supports_from) else {
            return Ok((String::new(), self.sql_key(id, "from_")?));
        };

        // MySQL requires qualified column names in a multi table UPDATE
        if let Some(target) = self.ast.child(id, "this")
            && self.ast.is(target, Kind::Table)
        {
            let name = self.ast.alias_or_name(target).to_owned();
            let name = self.ast.identifier(&name, None);
            for eq in self.nodes(id, "expressions") {
                if let Some(column) = self.ast.child(eq, "this")
                    && self.ast.is(column, Kind::Column)
                    && self.ast.text(column, "table").is_empty()
                {
                    let name = self.ast.copy(name);
                    self.ast.set(column, "table", name);
                }
            }
        }

        let Some(table) = self.ast.child(from, "this") else {
            return Ok((String::new(), String::new()));
        };
        let nested = self.nodes(table, "joins");
        if !nested.is_empty() {
            self.ast.set(table, "joins", Value::None);
        }
        let on = make!(self.ast, Kind::Boolean, this = true);
        let join = make!(self.ast, Kind::Join, this = table, on);
        let mut sql = self.sql(join)?;
        for join in nested {
            if !self.ast.get(join, "on").truthy() && !self.ast.get(join, "using").truthy() {
                let on = make!(self.ast, Kind::Boolean, this = true);
                self.ast.set(join, "on", on);
            }
            sql.push_str(&self.sql(join)?);
        }
        Ok((sql, String::new()))
    }

    // py: generator.py::Generator.update_sql
    pub fn update_sql(&mut self, id: NodeId) -> Sql {
        self.reach("update_sql");
        let hint = self.sql_key(id, "hint")?;
        let mut alternative = self.sql_key(id, "alternative")?;
        if !alternative.is_empty() {
            if self.dialect.supports_update_or || self.dialect.data.name.is_empty() {
                alternative = format!(" OR {alternative}");
            } else {
                self.unsupported(&format!("UPDATE OR {alternative} is not supported"))?;
                alternative.clear();
            }
        }
        let this = self.sql_key(id, "this")?;
        let (join, from) = self.update_from_joins_sql(id)?;
        let set = self.expressions(id, Expressions::flat("expressions"))?;
        let where_ = self.sql_key(id, "where")?;
        let returning = self.sql_key(id, "returning")?;
        let order = self.sql_key(id, "order")?;
        let (top, limit) = self.dml_limit(id)?;
        let body = match self.flags.returning_end {
            true => format!("{from}{where_}{returning}"),
            false => format!("{returning}{from}{where_}"),
        };
        let mut options = self.expressions(id, Expressions::key("options"))?;
        if !options.is_empty() {
            options = format!(" OPTION({options})");
        }
        let sql = format!(
            "UPDATE{hint}{alternative}{top} {this}{join} SET {set}{body}{order}{limit}{options}"
        );
        self.prepend_ctes(id, sql)
    }

    // py: generator.py::Generator.when_sql
    pub fn when_sql(&mut self, id: NodeId) -> Sql {
        self.reach("when_sql");
        let matched = match self.flag(id, "matched") {
            true => "MATCHED",
            false => "NOT MATCHED",
        };
        let source = match self.flags.matched_by_source && self.flag(id, "source") {
            true => " BY SOURCE",
            false => "",
        };
        let condition = self.clause_of(id, "condition", " AND ")?;

        let then_node = self.ast.child(id, "then");
        let then_kind = then_node.map(|node| self.ast[node].kind);
        let all_by_name = self.flags.merge_all_by_name;
        let then = match (then_node, then_kind) {
            (Some(insert), Some(Kind::Insert)) => {
                let star = self
                    .ast
                    .child(insert, "this")
                    .is_some_and(|this| self.ast.is(this, Kind::Star));
                let this = match all_by_name && star {
                    true => "ALL BY NAME".to_owned(),
                    false => self.sql_key(insert, "this")?,
                };
                let this = match this.is_empty() {
                    true => "INSERT".to_owned(),
                    false => format!("INSERT {this}"),
                };
                let values = self.sql_key(insert, "expression")?;
                match values.is_empty() {
                    true => this,
                    false => format!("{this} VALUES {values}"),
                }
            }
            (Some(update), Some(Kind::Update)) => {
                let expressions = self.ast.get(update, "expressions");
                let is_star = expressions
                    .as_node()
                    .is_some_and(|node| self.ast.is(node, Kind::Star));
                let only_star = match expressions.items() {
                    [Value::Node(node)] => self.ast.is(*node, Kind::Star),
                    _ => false,
                };
                if is_star {
                    match all_by_name {
                        true => "UPDATE ALL BY NAME".to_owned(),
                        false => format!("UPDATE {}", self.sql_key(update, "expressions")?),
                    }
                } else if all_by_name && only_star {
                    "UPDATE ALL BY NAME".to_owned()
                } else if let [Value::Node(node)] = expressions.items()
                    && self.ast.is(*node, Kind::Var)
                {
                    format!("UPDATE {}", self.ast.name(*node))
                } else {
                    let items = self.expressions(update, Expressions::default())?;
                    match items.is_empty() {
                        true => "UPDATE".to_owned(),
                        false => format!("UPDATE SET{}{items}", self.sep(" ")),
                    }
                }
            }
            _ => self.sql_key(id, "then")?,
        };

        let mut then = then;
        if let (Some(node), Some(kind @ (Kind::Insert | Kind::Update))) = (then_node, then_kind) {
            let mut where_ = self.sql_key(node, "where")?;
            if !where_.is_empty() && !self.flags.supports_merge_where {
                let clause = if kind == Kind::Insert {
                    "INSERT"
                } else {
                    "UPDATE"
                };
                self.unsupported(&format!("WHERE clause in MERGE {clause} is not supported"))?;
                where_.clear();
            }
            then.push_str(&where_);
        }
        Ok(format!("WHEN {matched}{source}{condition} THEN {then}"))
    }

    // py: generator.py::Generator.whens_sql
    pub fn whens_sql(&mut self, id: NodeId) -> Sql {
        self.reach("whens_sql");
        self.expressions(
            id,
            Expressions {
                sep: " ",
                indent: false,
                ..Expressions::default()
            },
        )
    }

    // py: generator.py::Generator.merge_sql
    pub fn merge_sql(&mut self, id: NodeId) -> Sql {
        self.reach("merge_sql");
        let mut evolution = "";
        if self.flag(id, "schema_evolution") {
            let version = self.dialect.version;
            let supported = self
                .flags
                .merge_schema_evolution_min_version
                .is_some_and(|min| [version.0, version.1, version.2].as_slice() >= min);
            if supported {
                evolution = " WITH SCHEMA EVOLUTION";
            } else {
                self.unsupported("MERGE WITH SCHEMA EVOLUTION is not supported")?;
            }
        }

        let table = self.ast.child(id, "this");
        let mut table_alias = String::new();
        if let Some(table) = table
            && !self.ast.alias(table).is_empty()
            && self
                .nodes(table, "hints")
                .first()
                .is_some_and(|hint| self.ast.is(*hint, Kind::WithTableHint))
            && let Some(alias) = self.ast.child(table, "alias")
        {
            // T-SQL writes the hint before the alias
            self.ast.pop(alias);
            table_alias = format!(" AS {}", self.sql(alias)?);
        }

        let this = self.sql_key(id, "this")?;
        let using = format!("USING {}", self.sql_key(id, "using")?);
        let mut whens = self.sql_key(id, "whens")?;
        let mut on = self.clause_of(id, "on", "ON ")?;
        if on.is_empty() {
            on = self.expressions(id, Expressions::key("using_cond"))?;
            if !on.is_empty() {
                on = format!("USING ({on})");
            }
        }
        whens.push_str(&self.sql_key(id, "returning")?);
        let sep = self.sep(" ");
        let sql =
            format!("MERGE{evolution} INTO {this}{table_alias}{sep}{using}{sep}{on}{sep}{whens}");
        self.prepend_ctes(id, sql)
    }
}

impl Generator {
    // py: generator.py::Generator.setitem_sql
    pub fn setitem_sql(&mut self, id: NodeId) -> Sql {
        self.reach("setitem_sql");
        let mut kind = self.sql_key(id, "kind")?;
        if !self.flags.set_assignment_requires_variable_keyword && kind == "VARIABLE" {
            kind.clear();
        } else if !kind.is_empty() {
            kind.push(' ');
        }
        let this = self.sql_key(id, "this")?;
        let expressions = self.expressions(id, Expressions::default())?;
        let mut collate = self.sql_key(id, "collate")?;
        if !collate.is_empty() {
            collate = format!(" COLLATE {collate}");
        }
        let global = match self.flag(id, "global_") {
            true => "GLOBAL ",
            false => "",
        };
        Ok(format!("{global}{kind}{this}{expressions}{collate}"))
    }

    // py: generator.py::Generator.set_sql
    pub fn set_sql(&mut self, id: NodeId) -> Sql {
        self.reach("set_sql");
        let expressions = self.expressions(id, Expressions::flat("expressions"))?;
        let tag = if self.flag(id, "tag") { " TAG" } else { "" };
        let keyword = if self.flag(id, "unset") {
            "UNSET"
        } else {
            "SET"
        };
        Ok(format!("{keyword}{tag} {expressions}"))
    }

    // py: generator.py::Generator.refresh_sql
    pub fn refresh_sql(&mut self, id: NodeId) -> Sql {
        self.reach("refresh_sql");
        let this = self.sql_key(id, "this")?;
        let literal = self
            .ast
            .child(id, "this")
            .is_some_and(|this| self.ast.is(this, Kind::Literal));
        let kind = match literal {
            true => String::new(),
            false => format!("{} ", self.ast.text(id, "kind")),
        };
        let options = match self.dialect.data.name {
            "databricks" => self.prefixed_key(id, " ", "mode")?,
            _ => self.refresh_options(id)?,
        };
        Ok(format!("REFRESH {kind}{this}{options}"))
    }

    // py: generator.py::Generator.refresh_options
    pub(crate) fn refresh_options_base(&mut self, id: NodeId) -> Sql {
        self.reach("refresh_options");
        let args = [
            "partition_start",
            "partition_end",
            "force",
            "mode",
            "method",
            "partitions",
        ];
        crate::dialects::helpers::unsupported_args(self, id, &args)?;
        Ok(String::new())
    }
}
