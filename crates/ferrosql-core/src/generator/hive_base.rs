//! Methods of `sqlglot/generator.py` that the Hive family needed first.

use super::{Expressions, Generator, Sql, SqlFn};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::expressions::{Convert, Name};

/// The base methods of this file, for the root method table.
pub(super) fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::ArrayInsert => |g, id| g.arrayinsert_sql(id, 0),
        Kind::DayOfWeek => Generator::dayofweek_sql,
        Kind::MultitableInserts => Generator::multitableinserts_sql,
        Kind::Optimize => Generator::optimize_sql,
        Kind::QueryTransform => Generator::querytransform_sql,
        Kind::UnixSeconds => Generator::unixseconds_sql,
        _ => return None,
    })
}

impl Generator {
    // py: generator.py::Generator.optimize_sql
    pub fn optimize_sql(&mut self, id: NodeId) -> Sql {
        self.reach("optimize_sql");
        if !self.flags.supports_optimize {
            self.unsupported("OPTIMIZE is only supported in Databricks")?;
        }
        let full = if self.flag(id, "full") { " FULL" } else { "" };
        let filter = self.sql_key(id, "where")?;
        let columns = self.expressions(id, Expressions::flat("zorder"))?;
        let zorder = match columns.is_empty() {
            true => columns,
            false => self.seg(&format!("ZORDER BY ({columns})"), " "),
        };
        let this = self.sql_key(id, "this")?;
        Ok(format!("OPTIMIZE {this}{full}{filter}{zorder}"))
    }

    // py: generator.py::Generator.multitableinserts_sql
    pub fn multitableinserts_sql(&mut self, id: NodeId) -> Sql {
        self.reach("multitableinserts_sql");
        let kind = self.sql_key(id, "kind")?;
        let source = self.sql_key(id, "source")?;
        let sql = if kind.is_empty() {
            // Hive's FROM-first form: FROM x INSERT ... SELECT ... [INSERT ... SELECT ...]
            let mut inserts = Vec::new();
            for node in self.nodes(id, "expressions") {
                inserts.push(self.sql(node)?);
            }
            let inserts = inserts.join(&self.sep(" "));
            format!("FROM {source}{}", self.seg(&inserts, " "))
        } else {
            let args = Expressions {
                sep: " ",
                ..Expressions::default()
            };
            let expressions = self.expressions(id, args)?;
            let expressions = self.seg(&expressions, " ");
            format!("INSERT {kind}{expressions}{}", self.seg(&source, " "))
        };
        self.prepend_ctes(id, sql)
    }

    // py: generator.py::Generator.querytransform_sql
    pub fn querytransform_sql(&mut self, id: NodeId) -> Sql {
        self.reach("querytransform_sql");
        let expressions = self.ast.expressions(id).to_vec();
        let transform = self.func("TRANSFORM", &expressions)?;
        let clause = |g: &mut Generator, key: &str, word: &str| -> Sql {
            let sql = g.sql_key(id, key)?;
            Ok(match sql.is_empty() {
                true => sql,
                false => format!("{word}{sql}"),
            })
        };
        let before = clause(self, "row_format_before", " ")?;
        let writer = clause(self, "record_writer", " RECORDWRITER ")?;
        let using = format!(" USING {}", self.sql_key(id, "command_script")?);
        let schema = clause(self, "schema", " AS ")?;
        let after = clause(self, "row_format_after", " ")?;
        let reader = clause(self, "record_reader", " RECORDREADER ")?;
        Ok(format!(
            "{transform}{before}{writer}{using}{schema}{after}{reader}"
        ))
    }

    // py: generator.py::Generator.arrayinsert_sql
    pub fn arrayinsert_sql(&mut self, id: NodeId, index_offset: i64) -> Sql {
        self.reach("arrayinsert_sql");
        let this = self.required(self.ast.child(id, "this"))?;
        let mut position = self.required(self.ast.child(id, "position"))?;
        let own = match self.ast.get(id, "offset") {
            Value::Int(value) => *value,
            _ => 0,
        };
        let offset = index_offset - own;
        if offset != 0 {
            let value = match self.ast.is(position, Kind::Neg) {
                true => self
                    .ast
                    .child(position, "this")
                    .and_then(|inner| self.ast.name(inner).parse::<i64>().ok())
                    .map(|value| -value),
                false => self.ast.name(position).parse::<i64>().ok(),
            };
            match value.filter(|_| self.ast.is_int(position)) {
                Some(value) if value >= 0 => {
                    position = self.ast.number(&(value + offset).to_string());
                }
                // 1-based -1 appends, which a 0-based position can only express as the size
                Some(-1) if offset < 0 => {
                    let copy = self.ast.copy(this);
                    position = self.ast.create(Kind::ArraySize, [("this", copy.into())]);
                }
                // Negative positions count from the end, so they shift the other way
                Some(value) => position = self.ast.number(&(value - offset).to_string()),
                None => self
                    .unsupported("ARRAY_INSERT position can only be converted if it's a literal")?,
            }
        }
        let expression = self.ast.get(id, "expression").clone();
        self.func("ARRAY_INSERT", &[this.into(), position.into(), expression])
    }

    // py: generator.py::Generator.unixseconds_sql
    pub fn unixseconds_sql(&mut self, id: NodeId) -> Sql {
        self.reach("unixseconds_sql");
        if self.flags.supports_unix_seconds {
            return self.function_fallback_sql(id);
        }
        let epoch = self.ast.string("1970-01-01 00:00:00+00");
        let start = self.ast.cast(
            epoch,
            &DType::TIMESTAMPTZ.into(),
            self.flags.type_mapping,
            true,
        )?;
        let unit = self.ast.var(Name::Str("SECONDS"))?;
        let this = self.ast.get(id, "this").clone();
        let diff = self.ast.create(
            Kind::TimestampDiff,
            [
                ("this", this),
                ("expression", start.into()),
                ("unit", unit.into()),
            ],
        );
        self.sql(diff)
    }

    // py: generator.py::Generator.dayofweek_sql
    pub fn dayofweek_sql(&mut self, id: NodeId) -> Sql {
        self.reach("dayofweek_sql");
        let zero_based = self.flags.dayofweek_zero_based;
        if self.flag(id, "zero_based") == zero_based {
            // py: generator.py::Generator._native_dayofweek_sql
            let name = match self.flags.dayofweek_name {
                "" => self.function_name(id),
                name => name.to_owned(),
            };
            let this = self.ast.get(id, "this").clone();
            return self.func(&name, &[this]);
        }
        let operator = if zero_based { Kind::Add } else { Kind::Sub };
        let adjusted = self.ast.binop(id, operator, &Convert::Number("1"), false);
        if let Some(day) = self.ast.child(adjusted, "this") {
            self.ast.set(day, "zero_based", zero_based);
            // The outer DayOfWeek already emits the function's comments
            self.ast.pop_comments(day);
        }
        let paren = self.ast.paren(adjusted, false);
        self.sql(paren)
    }
}
