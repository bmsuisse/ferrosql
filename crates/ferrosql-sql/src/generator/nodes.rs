//! Base generator methods of MySQL's session, hint and index nodes.

use super::{Expressions, Generator, Sql};
use crate::ast::NodeId;

impl Generator {
    pub fn introducer_sql(&mut self, id: NodeId) -> Sql {
        self.reach("introducer_sql");
        let this = self.sql_key(id, "this")?;
        let expression = self.sql_key(id, "expression")?;
        Ok(format!("{this} {expression}"))
    }

    pub fn sessionparameter_sql(&mut self, id: NodeId) -> Sql {
        self.reach("sessionparameter_sql");
        let this = self.sql_key(id, "this")?;
        let mut kind = self.ast.text(id, "kind").to_owned();
        if !kind.is_empty() {
            kind.push('.');
        }
        Ok(format!("@@{kind}{this}"))
    }

    pub fn renameindex_sql(&mut self, id: NodeId) -> Sql {
        self.reach("renameindex_sql");
        let this = self.sql_key(id, "this")?;
        let to = self.sql_key(id, "to")?;
        Ok(format!("RENAME INDEX {this} TO {to}"))
    }

    pub fn indextablehint_sql(&mut self, id: NodeId) -> Sql {
        self.reach("indextablehint_sql");
        let this = format!("{} INDEX", self.sql_key(id, "this")?);
        let mut target = self.sql_key(id, "target")?;
        if !target.is_empty() {
            target = format!(" FOR {target}");
        }
        let expressions = self.expressions(id, Expressions::flat("expressions"))?;
        Ok(format!("{this}{target} ({expressions})"))
    }

    pub fn indexconstraintoption_sql(&mut self, id: NodeId) -> Sql {
        self.reach("indexconstraintoption_sql");
        let options = [
            ("key_block_size", "KEY_BLOCK_SIZE = "),
            ("using", "USING "),
            ("parser", "WITH PARSER "),
            ("comment", "COMMENT "),
        ];
        for (key, prefix) in options {
            let sql = self.sql_key(id, key)?;
            if !sql.is_empty() {
                return Ok(format!("{prefix}{sql}"));
            }
        }
        if !self.ast.get(id, "visible").is_none() {
            let visible = self.flag(id, "visible");
            return Ok(if visible { "VISIBLE" } else { "INVISIBLE" }.to_owned());
        }
        let attributes = [
            ("engine_attr", "ENGINE_ATTRIBUTE = "),
            ("secondary_engine_attr", "SECONDARY_ENGINE_ATTRIBUTE = "),
        ];
        for (key, prefix) in attributes {
            let sql = self.sql_key(id, key)?;
            if !sql.is_empty() {
                return Ok(format!("{prefix}{sql}"));
            }
        }
        self.unsupported("Unsupported index constraint option.")?;
        Ok(String::new())
    }

    pub fn executeimmediate_sql(&mut self, id: NodeId) -> Sql {
        self.reach("executeimmediate_sql");
        if !self.flags.supports_execute_immediate {
            self.unsupported("EXECUTE IMMEDIATE is not supported")?;
            return Ok(String::new());
        }
        let mut using = self.expressions(id, Expressions::flat("expressions"))?;
        if !using.is_empty() {
            using = format!(" USING {using}");
        }
        let this = self.sql_key(id, "this")?;
        Ok(format!("EXECUTE IMMEDIATE {this}{using}"))
    }

    pub fn jsonextractquote_sql(&mut self, id: NodeId) -> Sql {
        self.reach("jsonextractquote_sql");
        let scalar = match self.flag(id, "scalar") {
            true => " ON SCALAR STRING",
            false => "",
        };
        let option = self.sql_key(id, "option")?;
        Ok(format!("{option} QUOTES{scalar}"))
    }
}
