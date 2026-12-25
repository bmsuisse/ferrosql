
use super::{Expressions, Generator, Sql};
use crate::ast::{DType, Kind, NodeId, Value};

impl Generator {
    fn func_of_keys(&mut self, name: &str, id: NodeId, keys: &[&str]) -> Sql {
        let args: Vec<Value> = keys
            .iter()
            .map(|key| self.ast.get(id, key).clone())
            .collect();
        self.func(name, &args)
    }

    fn cast_of(&mut self, node: NodeId, to: DType) -> Result<NodeId, crate::errors::SqlglotError> {
        Ok(self.ast.cast(node, &Value::DType(to), &[], true)?)
    }

    pub fn strtotime_sql(&mut self, id: NodeId) -> Sql {
        self.func_of_keys("STR_TO_TIME", id, &["this", "format"])
    }

    pub fn parsedatetime_sql(&mut self, id: NodeId) -> Sql {
        self.func_of_keys("PARSE_DATETIME", id, &["this", "format", "zone"])
    }

    pub fn directorystage_sql(&mut self, id: NodeId) -> Sql {
        self.func_of_keys("DIRECTORY", id, &["this"])
    }

    fn flat(&mut self, id: NodeId) -> Sql {
        self.expressions(
            id,
            Expressions {
                flat: true,
                ..Expressions::default()
            },
        )
    }

    pub fn toarray_sql(&mut self, id: NodeId) -> Sql {
        let arg = self.required(self.ast.child(id, "this"))?;
        if self.is_array_arg(arg)? {
            return self.sql(arg);
        }
        let copy = self.ast.copy(arg);
        let null = self.ast.create(Kind::Null, []);
        let is_null = self.ast.create(
            Kind::Is,
            [("this", copy.into()), ("expression", null.into())],
        );
        let null = self.ast.create(Kind::Null, []);
        let array = self.ast.array(Kind::Array, &[arg], false);
        let args = [
            ("this", is_null.into()),
            ("true", null.into()),
            ("false", array.into()),
        ];
        let node = self.ast.create(Kind::If, args);
        self.sql(node)
    }

    pub fn string_sql(&mut self, id: NodeId) -> Sql {
        let mut this = self.ast.child(id, "this");
        if self.flag(id, "zone") {
            let utc = self.ast.literal_string("UTC");
            let args = [
                ("source_tz", utc.into()),
                ("target_tz", self.ast.get(id, "zone").clone()),
                ("timestamp", this.into()),
            ];
            this = Some(self.ast.create(Kind::ConvertTimezone, args));
        }
        let this = self.required(this)?;
        let cast = self.cast_of(this, DType::VARCHAR)?;
        self.sql(cast)
    }

    pub fn unixdate_sql(&mut self, id: NodeId) -> Sql {
        let epoch = self.ast.literal_string("1970-01-01");
        let epoch = self.cast_of(epoch, DType::DATE)?;
        let day = self.ast.identifier("day", None);
        let day = self.ast.create(Kind::Column, [("this", day.into())]);
        let args = [
            ("this", self.required(self.ast.child(id, "this"))?.into()),
            ("expression", epoch.into()),
            ("unit", day.into()),
        ];
        let node = self.ast.create(Kind::DateDiff, args);
        self.sql(node)
    }

    pub fn maskingpolicycolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let mut expressions = self.flat(id)?;
        if !expressions.is_empty() {
            expressions = format!(" USING ({expressions})");
        }
        Ok(format!("MASKING POLICY {this}{expressions}"))
    }

    pub fn summarize_sql(&mut self, id: NodeId) -> Sql {
        let table = if self.flag(id, "table") { " TABLE" } else { "" };
        let this = self.sql_key(id, "this")?;
        Ok(format!("SUMMARIZE{table} {this}"))
    }

    pub fn altersession_sql(&mut self, id: NodeId) -> Sql {
        let items = self.flat(id)?;
        let keyword = if self.flag(id, "unset") {
            "UNSET"
        } else {
            "SET"
        };
        Ok(format!("{keyword} {items}"))
    }

    pub fn partitionrange_sql(&mut self, id: NodeId) -> Sql {
        let low = self.sql_key(id, "this")?;
        let high = self.sql_key(id, "expression")?;
        Ok(format!("{low} TO {high}"))
    }

    pub fn watermarkcolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let expression = self.sql_key(id, "expression")?;
        Ok(format!("WATERMARK FOR {this} AS {expression}"))
    }

    pub fn encodeproperty_sql(&mut self, id: NodeId) -> Sql {
        let keyword = if self.flag(id, "key") {
            "KEY ENCODE"
        } else {
            "ENCODE"
        };
        let mut encode = format!("{keyword} {}", self.sql_key(id, "this")?);
        if let Some(properties) = self.ast.child(id, "properties") {
            let properties = self.properties(properties, "", ", ", true)?;
            encode = format!("{encode} {properties}");
        }
        Ok(encode)
    }

    pub fn timeserieskey_sql(&mut self, id: NodeId) -> Sql {
        self.unsupported("TIMESERIES primary key columns are not supported")?;
        self.sql_key(id, "this")
    }

    pub fn disconnect_sql(&mut self, _id: NodeId) -> Sql {
        Ok("DISCONNECT".to_owned())
    }

    pub fn unpivotcolumns_sql(&mut self, id: NodeId) -> Sql {
        let name = self.sql_key(id, "this")?;
        let values = self.flat(id)?;
        Ok(format!("NAME {name} VALUE {values}"))
    }

    pub fn block_statement_sql(&mut self, id: NodeId) -> Sql {
        let name = match self.ast[id].kind {
            Kind::WhileBlock => "While block",
            Kind::LoopBlock => "Loop block",
            Kind::RepeatBlock => "Repeat block",
            Kind::Leave => "Leave",
            _ => "Iterate",
        };
        self.unsupported(&format!("Unsupported {name} syntax"))?;
        Ok(String::new())
    }
}
