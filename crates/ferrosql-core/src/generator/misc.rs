//! `generator.py` methods for single node kinds which fit no other topic.

use super::{Expressions, Generator, Sql};
use crate::ast::{DType, Kind, NodeId, Value};

impl Generator {
    /// `self.func(name, *[expression.args.get(key) for key in keys])`.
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

    // py: generator.py::Generator.strtotime_sql
    pub fn strtotime_sql(&mut self, id: NodeId) -> Sql {
        self.func_of_keys("STR_TO_TIME", id, &["this", "format"])
    }

    // py: generator.py::Generator.parsedatetime_sql
    pub fn parsedatetime_sql(&mut self, id: NodeId) -> Sql {
        self.func_of_keys("PARSE_DATETIME", id, &["this", "format", "zone"])
    }

    // py: generator.py::Generator.directorystage_sql
    pub fn directorystage_sql(&mut self, id: NodeId) -> Sql {
        self.func_of_keys("DIRECTORY", id, &["this"])
    }

    /// `self.expressions(expression, flat=True)`.
    fn flat(&mut self, id: NodeId) -> Sql {
        self.expressions(
            id,
            Expressions {
                flat: true,
                ..Expressions::default()
            },
        )
    }

    // py: generator.py::Generator.toarray_sql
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

    // py: generator.py::Generator.string_sql
    pub fn string_sql(&mut self, id: NodeId) -> Sql {
        let mut this = self.required(self.ast.child(id, "this"))?;
        if self.flag(id, "zone") {
            let utc = self.ast.literal_string("UTC");
            let args = [
                ("source_tz", utc.into()),
                ("target_tz", self.ast.get(id, "zone").clone()),
                ("timestamp", this.into()),
            ];
            this = self.ast.create(Kind::ConvertTimezone, args);
        }
        let cast = self.cast_of(this, DType::VARCHAR)?;
        self.sql(cast)
    }

    // py: generator.py::Generator.unixdate_sql
    pub fn unixdate_sql(&mut self, id: NodeId) -> Sql {
        let epoch = self.ast.literal_string("1970-01-01");
        let epoch = self.cast_of(epoch, DType::DATE)?;
        let day = self.ast.identifier("day", None);
        let day = self.ast.create(Kind::Column, [("this", day.into())]);
        let args = [
            ("this", self.ast.get(id, "this").clone()),
            ("expression", epoch.into()),
            ("unit", day.into()),
        ];
        let node = self.ast.create(Kind::DateDiff, args);
        self.sql(node)
    }

    // py: generator.py::Generator.maskingpolicycolumnconstraint_sql
    pub fn maskingpolicycolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let mut expressions = self.flat(id)?;
        if !expressions.is_empty() {
            expressions = format!(" USING ({expressions})");
        }
        Ok(format!("MASKING POLICY {this}{expressions}"))
    }

    // py: generator.py::Generator.summarize_sql
    pub fn summarize_sql(&mut self, id: NodeId) -> Sql {
        let table = if self.flag(id, "table") { " TABLE" } else { "" };
        let this = self.sql_key(id, "this")?;
        Ok(format!("SUMMARIZE{table} {this}"))
    }

    // py: generator.py::Generator.altersession_sql
    pub fn altersession_sql(&mut self, id: NodeId) -> Sql {
        let items = self.flat(id)?;
        let keyword = if self.flag(id, "unset") {
            "UNSET"
        } else {
            "SET"
        };
        Ok(format!("{keyword} {items}"))
    }

    // py: generator.py::Generator.partitionrange_sql
    pub fn partitionrange_sql(&mut self, id: NodeId) -> Sql {
        let low = self.sql_key(id, "this")?;
        let high = self.sql_key(id, "expression")?;
        Ok(format!("{low} TO {high}"))
    }

    // py: generator.py::Generator.watermarkcolumnconstraint_sql
    pub fn watermarkcolumnconstraint_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let expression = self.sql_key(id, "expression")?;
        Ok(format!("WATERMARK FOR {this} AS {expression}"))
    }

    // py: generator.py::Generator.encodeproperty_sql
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

    // py: generator.py::Generator.timeserieskey_sql
    pub fn timeserieskey_sql(&mut self, id: NodeId) -> Sql {
        self.unsupported("TIMESERIES primary key columns are not supported")?;
        self.sql_key(id, "this")
    }

    // py: generator.py::Generator.disconnect_sql
    pub fn disconnect_sql(&mut self, _id: NodeId) -> Sql {
        Ok("DISCONNECT".to_owned())
    }

    // py: generator.py::Generator.unpivotcolumns_sql
    pub fn unpivotcolumns_sql(&mut self, id: NodeId) -> Sql {
        let name = self.sql_key(id, "this")?;
        let values = self.flat(id)?;
        Ok(format!("NAME {name} VALUE {values}"))
    }

    // py: generator.py::Generator.tag_sql
    pub fn tag_sql(&mut self, id: NodeId) -> Sql {
        let prefix = self.ast.text(id, "prefix").to_owned();
        let this = self.sql_key(id, "this")?;
        let postfix = self.ast.text(id, "postfix");
        Ok(format!("{prefix}{this}{postfix}"))
    }

    // py: generator.py::Generator.partitionbyrangeproperty_sql
    pub fn partitionbyrangeproperty_sql(&mut self, id: NodeId) -> Sql {
        let partitions = self.expressions(id, Expressions::key("partition_expressions"))?;
        let create = self.expressions(id, Expressions::key("create_expressions"))?;
        let partitions = self.wrap_sql(&partitions);
        let create = self.wrap_sql(&create);
        Ok(format!("PARTITION BY RANGE {partitions} {create}"))
    }

    // py: generator.py::Generator.whileblock_sql
    // py: generator.py::Generator.loopblock_sql
    // py: generator.py::Generator.repeatblock_sql
    // py: generator.py::Generator.leave_sql
    // py: generator.py::Generator.iterate_sql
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
