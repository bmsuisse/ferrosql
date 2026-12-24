//! The type and definition methods of `sqlglot/generator.py`.

use super::{Expressions, Generator, Sql};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::errors::SqlglotError;
use crate::generators::tsql::base_sql;

impl Generator {
    // py: generator.py::Generator.datatype_sql
    pub fn datatype_sql(&mut self, id: NodeId) -> Sql {
        self.reach("datatype_sql");
        let is_nested = self.flag(id, "nested");
        let type_value = self.ast.this(id).clone();
        let dtype = type_value.as_dtype();
        if !is_nested && let Some(dtype) = dtype {
            self.limit_type_params(id, dtype)?;
        }
        let interior = if is_nested && self.options.pretty {
            self.expressions(
                id,
                Expressions {
                    dynamic: true,
                    new_line: true,
                    skip_first: true,
                    skip_last: true,
                    ..Expressions::default()
                },
            )?
        } else {
            self.expressions(id, Expressions::flat("expressions"))?
        };
        if let Some(dtype) = dtype
            && self.flags.unsupported_types.contains(&dtype)
        {
            let dialect = self.dialect.data.class_name;
            self.unsupported(&format!(
                "Data type {} is not supported when targeting {dialect}",
                dtype.value()
            ))?;
        }
        let type_sql = match dtype {
            Some(DType::USERDEFINED) if self.flag(id, "kind") => self.sql_key(id, "kind")?,
            Some(DType::CHARACTERSET) => {
                let char = match interior.is_empty() {
                    true => "CHAR".to_owned(),
                    false => format!("CHAR({interior})"),
                };
                let set = self.sql_key(id, "kind")?;
                return Ok(format!("{char} CHARACTER SET {set}"));
            }
            Some(dtype) => self
                .flags
                .type_mapping
                .iter()
                .find(|(from, _)| *from == dtype)
                .map_or(dtype.value(), |(_, to)| to)
                .to_owned(),
            // `type_sql` is the `Interval` itself, which the f-string below prints as base SQL
            None => match type_value.as_node() {
                Some(node) => base_sql(self, node)?,
                None => self.sql_value(&type_value)?,
            },
        };

        let mut nested = String::new();
        let mut values = String::new();
        if !interior.is_empty() {
            if is_nested {
                let delimiter = |i: usize| self.flags.struct_delimiter.get(i).copied();
                nested = format!(
                    "{}{interior}{}",
                    delimiter(0).unwrap_or(""),
                    delimiter(1).unwrap_or("")
                );
                if !self.ast.get(id, "values").is_none() {
                    let (open, close) = match dtype {
                        Some(DType::ARRAY) => ('[', ']'),
                        _ => ('(', ')'),
                    };
                    let list = self.expressions(id, Expressions::flat("values"))?;
                    values = format!("{open}{list}{close}");
                }
            } else if dtype == Some(DType::INTERVAL) {
                nested = format!(" {interior}");
            } else {
                nested = format!("({interior})");
            }
        }

        let mut sql = format!("{type_sql}{nested}{values}");
        if self.flags.tz_to_with_time_zone
            && matches!(dtype, Some(DType::TIMETZ | DType::TIMESTAMPTZ))
        {
            sql.push_str(" WITH TIME ZONE");
        }
        let collate = self.sql_key(id, "collate")?;
        if !collate.is_empty() {
            sql.push_str(" COLLATE ");
            sql.push_str(&collate);
        }
        Ok(sql)
    }

    // py: generator.py::Generator.datatype_param_bound_limiter
    fn limit_type_params(&mut self, id: NodeId, dtype: DType) -> Result<(), SqlglotError> {
        let settings = self.flags.type_param_settings.iter();
        let Some(&(_, settings)) = settings.clone().find(|(from, _)| *from == dtype) else {
            return Ok(());
        };
        let defaults = settings.first().copied().unwrap_or(&[]);
        let bounds = settings.get(1).copied().unwrap_or(&[]);
        if self.ast.expressions(id).is_empty() {
            if !defaults.is_empty() {
                let params: Vec<NodeId> = defaults
                    .iter()
                    .map(|default| {
                        let number = self.ast.number(&default.to_string());
                        self.ast
                            .create(Kind::DataTypeParam, [("this", Value::Node(number))])
                    })
                    .collect();
                self.ast.set(id, "expressions", params);
            }
            return Ok(());
        }
        let params = self.ast.expressions(id).to_vec();
        let mut capped = params.clone();
        for (param, &bound) in capped.iter_mut().zip(bounds) {
            let Some(node) = param.as_node() else {
                continue;
            };
            let value = match self.ast.is(node, Kind::DataTypeParam) {
                true => self.ast.child(node, "this"),
                false => Some(node),
            };
            let Some(value) = value
                .filter(|&value| self.ast.is(value, Kind::Literal) && !self.ast.is_string(value))
            else {
                continue;
            };
            let name = self.ast.name(value).to_owned();
            // a float tells which side of a small bound any number literal is on
            if name
                .parse::<f64>()
                .is_ok_and(|number| number > bound as f64)
            {
                let dialect = self.dialect.data.class_name;
                self.unsupported(&format!(
                    "{} parameter {name} exceeds {dialect}'s maximum of {bound}; capping",
                    dtype.value()
                ))?;
                let number = self.ast.number(&bound.to_string());
                let args = [("this", Value::Node(number))];
                *param = self.ast.create(Kind::DataTypeParam, args).into();
            }
        }
        if capped != params {
            let capped: Vec<NodeId> = capped.iter().filter_map(Value::as_node).collect();
            self.ast.set(id, "expressions", capped);
        }
        Ok(())
    }

    // py: generator.py::Generator.datatypeparam_sql
    pub fn datatypeparam_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let specifier = self.sql_key(id, "expression")?;
        Ok(
            match !specifier.is_empty() && self.flags.data_type_specifiers_allowed {
                true => format!("{this} {specifier}"),
                false => this,
            },
        )
    }

    // py: generator.py::Generator.pseudotype_sql
    pub fn name_sql(&mut self, id: NodeId) -> Sql {
        Ok(self.ast.name(id).to_owned())
    }

    pub fn columndef_sql(&mut self, id: NodeId) -> Sql {
        self.columndef_sql_sep(id, " ")
    }

    // py: generator.py::Generator.columndef_sql
    pub(crate) fn columndef_sql_sep(&mut self, id: NodeId, sep: &str) -> Sql {
        self.reach("columndef_sql");
        let column = self.sql_key(id, "this")?;
        let mut kind = self.sql_key(id, "kind")?;
        let constraints = self.expressions(
            id,
            Expressions {
                sep: " ",
                ..Expressions::flat("constraints")
            },
        )?;
        let exists = if self.flag(id, "exists") {
            "IF NOT EXISTS "
        } else {
            ""
        };
        if !kind.is_empty() {
            kind.insert_str(0, sep);
        }
        let constraints = match constraints.is_empty() {
            true => constraints,
            false => format!(" {constraints}"),
        };
        let mut position = self.sql_key(id, "position")?;
        if !position.is_empty() {
            position.insert(0, ' ');
        }
        let computed = &[Kind::ComputedColumnConstraint];
        if self.ast.find(id, computed, true).is_some() && !self.flags.computed_column_with_type {
            kind.clear();
        }
        Ok(format!("{exists}{column}{kind}{constraints}{position}"))
    }
}
