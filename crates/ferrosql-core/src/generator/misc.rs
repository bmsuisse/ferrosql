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

    // py: generator.py::Generator.indexconstraintoption_sql
    pub fn indexconstraintoption_sql(&mut self, id: NodeId) -> Sql {
        for (key, prefix) in [
            ("key_block_size", "KEY_BLOCK_SIZE = "),
            ("using", "USING "),
            ("parser", "WITH PARSER "),
            ("comment", "COMMENT "),
        ] {
            let value = self.sql_key(id, key)?;
            if !value.is_empty() {
                return Ok(format!("{prefix}{value}"));
            }
        }
        if !matches!(self.ast.get(id, "visible"), Value::None) {
            let visible = self.flag(id, "visible");
            return Ok(if visible { "VISIBLE" } else { "INVISIBLE" }.to_owned());
        }
        for (key, prefix) in [
            ("engine_attr", "ENGINE_ATTRIBUTE = "),
            ("secondary_engine_attr", "SECONDARY_ENGINE_ATTRIBUTE = "),
        ] {
            let value = self.sql_key(id, key)?;
            if !value.is_empty() {
                return Ok(format!("{prefix}{value}"));
            }
        }
        self.unsupported("Unsupported index constraint option.")?;
        Ok(String::new())
    }

    // py: generator.py::Generator.indextablehint_sql
    pub fn indextablehint_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let mut target = self.sql_key(id, "target")?;
        if !target.is_empty() {
            target = format!(" FOR {target}");
        }
        let expressions = self.flat(id)?;
        Ok(format!("{this} INDEX{target} ({expressions})"))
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

    // py: generator.py::Generator.executeimmediate_sql
    pub fn executeimmediate_sql(&mut self, id: NodeId) -> Sql {
        if !self.flags.supports_execute_immediate {
            self.unsupported("EXECUTE IMMEDIATE is not supported")?;
            return Ok(String::new());
        }
        let mut using = self.flat(id)?;
        if !using.is_empty() {
            using = format!(" USING {using}");
        }
        let this = self.sql_key(id, "this")?;
        Ok(format!("EXECUTE IMMEDIATE {this}{using}"))
    }

    // py: generator.py::Generator.jsonextractquote_sql
    pub fn jsonextractquote_sql(&mut self, id: NodeId) -> Sql {
        let scalar = if self.flag(id, "scalar") {
            " ON SCALAR STRING"
        } else {
            ""
        };
        let option = self.sql_key(id, "option")?;
        Ok(format!("{option} QUOTES{scalar}"))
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

    // py: generator.py::Generator.renameindex_sql
    pub fn renameindex_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let to = self.sql_key(id, "to")?;
        Ok(format!("RENAME INDEX {this} TO {to}"))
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

    // py: generator.py::Generator.introducer_sql
    pub fn introducer_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let expression = self.sql_key(id, "expression")?;
        Ok(format!("{this} {expression}"))
    }

    // py: generator.py::Generator.sessionparameter_sql
    pub fn sessionparameter_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let mut kind = self.ast.text(id, "kind").to_owned();
        if !kind.is_empty() {
            kind.push('.');
        }
        Ok(format!("@@{kind}{this}"))
    }

    // py: generator.py::Generator.unpivotcolumns_sql
    pub fn unpivotcolumns_sql(&mut self, id: NodeId) -> Sql {
        let name = self.sql_key(id, "this")?;
        let values = self.flat(id)?;
        Ok(format!("NAME {name} VALUE {values}"))
    }
}
