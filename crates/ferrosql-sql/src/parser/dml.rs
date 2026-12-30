//! INSERT, UPDATE, DELETE and MERGE.

use super::ddl::after;
use super::query::TableArgs;
use super::{Parser, Res};
use crate::ast::{Kind, NodeId, Value};
use crate::expressions::Name;
use crate::tokens::TokenType;

hooks! { dml;
    parse_insert_table => parse_insert_table_base() -> Res;
    parse_insert => parse_insert_base() -> Res;
    parse_delete => parse_delete_base(alias_tokens: Option<crate::dialects::TokenSet>) -> Res;
    parse_update => parse_update_base() -> Res;
    parse_merge => parse_merge_base() -> Res;
}

impl Parser {
    fn parse_table_joined(&mut self, alias_tokens: Option<crate::dialects::TokenSet>) -> Res {
        self.parse_table(TableArgs {
            joins: true,
            alias_tokens,
            consume_pipe: false,
            ..Default::default()
        })
    }

    fn parse_table_plain(&mut self) -> Res {
        self.parse_table(TableArgs {
            consume_pipe: false,
            ..Default::default()
        })
    }

    // py: parser.py::Parser._parse_insert
    pub fn parse_insert_base(&mut self) -> Res {
        self.reach("_parse_insert");
        let flags = self.flags;
        let mut comments = Vec::new();
        let hint = self.parse_hint()?;
        let evolution = self.match_text_seq(&["WITH", "SCHEMA", "EVOLUTION"]);
        let overwrite = Value::Bool(self.match_(TokenType::OVERWRITE));
        let ignore = Value::Bool(self.match_(TokenType::IGNORE));
        let local = Value::Bool(self.match_text_seq(&["LOCAL"]));
        let mut alternative = Value::None;
        let mut is_function = Value::None;
        let mut top = None;

        let mut this = if self.match_text_seq(&["DIRECTORY"]) {
            let path = self.parse_var_or_string(false)?;
            let row_format = self.parse_row_format(true)?;
            Some(node!(
                self,
                Kind::Directory,
                this = path,
                local,
                row_format
            )?)
        } else {
            // Oracle's ALL keyword is optional.
            if self.match_any(&[TokenType::FIRST, TokenType::ALL]) {
                comments.extend(self.prev_comments.clone());
                return self.parse_multitable_inserts(comments, None).map(Some);
            }
            if self.peek(TokenType::WHEN) {
                return self
                    .parse_multitable_inserts(comments, Some("ALL"))
                    .map(Some);
            }
            if self.match_(TokenType::OR) && self.match_texts(flags.insert_alternatives) {
                alternative = self.prev_text().into();
            }
            top = self.parse_dml_top()?;
            self.match_(TokenType::INTO);
            comments.extend(self.prev_comments.clone());
            self.match_(TokenType::TABLE);
            is_function = Value::Bool(self.match_(TokenType::FUNCTION));
            match is_function.truthy() {
                true => self.parse_function(false, true, false)?,
                false => self.parse_insert_table()?,
            }
        };

        // Databricks: `t (a, b) AS x`, and an alias without `AS` before `REPLACE`
        let mut target_alias = None;
        let replaced = |at| self.token(self.index + at).token_type == TokenType::REPLACE;
        if self.curr_type() == TokenType::ALIAS && replaced(2)
            || matches!(self.curr_type(), TokenType::VAR | TokenType::IDENTIFIER) && replaced(1)
        {
            self.match_(TokenType::ALIAS);
            target_alias = self.parse_id_var_default()?;
        }

        // MySQL's INSERT ... SET form is a plain INSERT.
        let mut set_values = None;
        if self.match_(TokenType::SET) {
            let mut columns = Vec::new();
            let mut values = Vec::new();
            self.parse_csv(|p| {
                let target = p.parse_column()?;
                if let Some(target) = target
                    && p.ast.is(target, Kind::Column)
                    && p.match_(TokenType::EQ)
                {
                    let value = if p.dialect.supports_values_default && p.match_(TokenType::DEFAULT)
                    {
                        let text = p.prev_upper();
                        Some(p.ast.var(Name::Str(&text))?)
                    } else {
                        p.parse_disjunction()?
                    };
                    if let Some(value) = value {
                        columns.push(p.ast.get(target, "this").clone());
                        values.push(Value::from(value));
                        return Ok(Some(value));
                    }
                }
                p.raise_error("Expected column assignment in INSERT ... SET")?;
                Ok(None)
            })?;
            this = Some(node!(
                self,
                Kind::Schema,
                this,
                expressions = Value::List(columns)
            )?);
            let tuple = node!(self, Kind::Tuple, expressions = Value::List(values))?;
            let alias = self.parse_table_alias(None)?;
            set_values = Some(node!(self, Kind::Values, expressions = vec![tuple], alias)?);
        }

        let returning = self.parse_returning()?; // TSQL allows RETURNING before source

        let stored = match self.match_text_seq(&["STORED"]) {
            true => self.parse_stored()?.into(),
            false => Value::Bool(false),
        };
        let by_name = Value::Bool(self.match_text_seq(&["BY", "NAME"]));
        let exists = Value::Bool(self.parse_exists(false));
        let mut replace_where = None;
        let mut replace_using = Value::None;
        let mut replace_on = None;
        let mut aliased_query = false;
        if self.match_(TokenType::REPLACE) {
            if self.match_(TokenType::WHERE) {
                replace_where = self.parse_disjunction()?;
            } else if self.match_(TokenType::USING) {
                replace_using = self.parse_using_identifiers()?.into();
            } else if self.match_(TokenType::ON) {
                (replace_on, aliased_query) = self.parse_replace_on()?;
            }
        }

        let partition = match self.match_(TokenType::PARTITION_BY) {
            true => self.parse_partitioned_by()?.into(),
            false => Value::Bool(false),
        };
        let settings = match self.match_text_seq(&["SETTINGS"]) {
            true => self.parse_settings_property()?.into(),
            false => Value::Bool(false),
        };
        let default = Value::Bool(self.match_text_seq(&["DEFAULT", "VALUES"]));
        let expression = match set_values {
            Some(values) => Some(values),
            // In a T-SQL script the next statement may be a query
            None if self.script && default == Value::Bool(true) => None,
            // `INSERT INTO t EXEC p`
            None if self.is_tsql() && ["EXEC", "EXECUTE"].contains(&self.curr_upper().as_str()) => {
                self.parse_statement()?
            }
            None if aliased_query => Some(self.parse_replacing_query()?),
            None => match self.parse_derived_table_values(true)? {
                Some(values) => Some(values),
                None => self.parse_ddl_select()?,
            },
        };
        let conflict = self.parse_on_conflict()?;
        let returning = match returning {
            Some(returning) => Some(returning),
            None => self.parse_returning()?,
        };
        let source = match self.match_(TokenType::TABLE) {
            true => self.parse_table_plain()?.into(),
            false => Value::Bool(false),
        };
        if self.script
            && expression.is_none()
            && default == Value::Bool(false)
            && source == Value::Bool(false)
        {
            self.raise_error("Expected VALUES or a query")?;
        }
        let insert = self.ast.create(
            Kind::Insert,
            [
                ("hint", hint.into()),
                ("is_function", is_function),
                ("this", this.into()),
                ("stored", stored),
                ("by_name", by_name),
                ("exists", exists),
                ("where", replace_where.into()),
                ("using", replace_using),
                ("partition", partition),
                ("settings", settings),
                ("default", default),
                ("expression", expression.into()),
                ("conflict", conflict.into()),
                ("returning", returning.into()),
                ("overwrite", overwrite),
                ("alternative", alternative),
                ("ignore", ignore),
                ("source", source),
            ],
        );
        if let Some(top) = top {
            self.ast.set(insert, "limit", top);
        }
        for (key, value) in [("alias", target_alias), ("replace_on", replace_on)] {
            self.ast.set(insert, key, value);
        }
        if evolution {
            self.ast.set(insert, "schema_evolution", true);
        }
        self.finish(insert, comments).map(Some)
    }

    fn parse_replacing_query(&mut self) -> Res<NodeId> {
        let query = self.parse_wrapped(false, |p| p.parse_ddl_select())?;
        let alias = self.parse_table_alias(None)?;
        node!(self, Kind::Subquery, this = query, alias)
    }

    /// The condition of Databricks `REPLACE ON`, and whether `(query) [AS] alias` follows it.
    fn parse_replace_on(&mut self) -> Res<(Option<NodeId>, bool)> {
        let Some(open) = self.trailing_query_start() else {
            return Ok((self.parse_disjunction()?, false));
        };
        // `s.a (SELECT ..)` would read as a call: the condition ends at the parenthesis
        let kept = std::mem::replace(&mut self.tokens[open].token_type, TokenType::SEMICOLON);
        self.advance_by(0);
        let condition = self.parse_disjunction();
        self.tokens[open].token_type = kept;
        self.advance_by(0);
        Ok((condition?, self.index as usize == open))
    }

    /// The `(` of a query in parentheses which ends the statement, with or without an alias.
    fn trailing_query_start(&self) -> Option<usize> {
        let rest = &self.tokens[self.index as usize..];
        let end = (rest.iter())
            .position(|token| token.token_type == TokenType::SEMICOLON)
            .unwrap_or(rest.len());
        let close = (rest[..end].iter())
            .rposition(|token| token.token_type == TokenType::R_PAREN)
            .filter(|&close| end - close <= 3)?;
        let mut depth = 0;
        for at in (0..=close).rev() {
            match rest[at].token_type {
                TokenType::R_PAREN => depth += 1,
                TokenType::L_PAREN => depth -= 1,
                _ => continue,
            }
            if depth == 0 {
                let query = [
                    TokenType::SELECT,
                    TokenType::VALUES,
                    TokenType::WITH,
                    TokenType::FROM,
                    TokenType::L_PAREN,
                ];
                return (query.contains(&rest.get(at + 1)?.token_type))
                    .then_some(self.index as usize + at);
            }
        }
        None
    }

    // py: parser.py::Parser._parse_insert_table
    pub(crate) fn parse_insert_table_base(&mut self) -> Res {
        self.reach("_parse_insert_table");
        let this = self.parse_table(TableArgs {
            schema: true,
            parse_partition: true,
            consume_pipe: false,
            ..Default::default()
        })?;
        // T-SQL's `INSERT INTO t WITH (TABLOCK) (a)` is no `WITH` of a common table
        if self.is_tsql()
            && let Some(table) = this
            && self.ast.is(table, Kind::Table)
            && self.peek_pair(TokenType::WITH, TokenType::L_PAREN)
        {
            let hints = self.parse_table_hints()?;
            self.ast.set(table, "hints", hints);
            return self.parse_schema(this);
        }
        if let Some(table) = this
            && self.ast.is(table, Kind::Table)
            && self.match_(TokenType::ALIAS)
        {
            // The column list belongs to INSERT.
            if let Some(alias) = self.parse_id_var_default()? {
                let comments = self.ast.pop_comments(alias);
                let node = make!(self.ast, Kind::TableAlias, this = alias);
                let node = self.finish(node, comments)?;
                self.ast.set(table, "alias", node);
            }
            return self.parse_schema(this);
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_multitable_inserts
    fn parse_multitable_inserts(
        &mut self,
        comments: Vec<String>,
        kind: Option<&str>,
    ) -> Res<NodeId> {
        self.reach("_parse_multitable_inserts");
        let kind = kind.map_or_else(|| self.prev_upper(), str::to_owned);
        let mut expressions = Vec::new();
        loop {
            let expression = match self.match_(TokenType::WHEN) {
                true => {
                    let condition = self.parse_disjunction()?;
                    self.match_(TokenType::THEN);
                    condition
                }
                false => None,
            };
            let else_ = Value::Bool(self.match_(TokenType::ELSE));
            if !self.match_(TokenType::INTO) {
                break;
            }
            let table = self.parse_table(TableArgs {
                schema: true,
                consume_pipe: false,
                ..Default::default()
            })?;
            let values = self.parse_derived_table_values(false)?;
            let insert = node!(self, Kind::Insert, this = table, expression = values)?;
            expressions.push(node!(
                self,
                Kind::ConditionalInsert,
                this = insert,
                expression,
                else_
            )?);
        }
        let source = self.parse_table_plain()?;
        let node = make!(self.ast, Kind::MultitableInserts, kind, expressions, source);
        self.finish(node, comments)
    }

    // py: parser.py::Parser._parse_on_conflict
    pub fn parse_on_conflict(&mut self) -> Res {
        self.reach("_parse_on_conflict");
        let conflict = self.match_text_seq(&["ON", "CONFLICT"]);
        let duplicate = self.match_text_seq(&["ON", "DUPLICATE", "KEY"]);
        if !conflict && !duplicate {
            return Ok(None);
        }
        let mut conflict_keys = Value::None;
        let mut constraint = None;
        if conflict {
            if self.match_text_seq(&["ON", "CONSTRAINT"]) {
                constraint = self.parse_id_var_default()?;
            } else if self.match_(TokenType::L_PAREN) {
                conflict_keys = self.parse_csv(|p| p.parse_indexed_column())?.into();
                self.match_r_paren(None)?;
            }
        }
        let index_predicate = self.parse_where(false)?;
        let flags = self.flags;
        let action = self.parse_var_from_options(flags.conflict_actions, true)?;
        let expressions = match self.prev_type() == TokenType::UPDATE {
            true => {
                self.match_(TokenType::SET);
                self.parse_csv(|p| p.parse_update_assignment())?.into()
            }
            false => Value::None,
        };
        let where_ = self.parse_where(false)?;
        self.expression(
            Kind::OnConflict,
            [
                ("duplicate", Value::Bool(duplicate)),
                ("expressions", expressions),
                ("action", action.into()),
                ("conflict_keys", conflict_keys),
                ("index_predicate", index_predicate.into()),
                ("constraint", constraint.into()),
                ("where", where_.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_returning
    pub fn parse_returning(&mut self) -> Res {
        self.reach("_parse_returning");
        if !self.match_(TokenType::RETURNING) {
            return Ok(None);
        }
        let expressions = self.parse_csv(|p| p.parse_expression())?;
        let into = match self.match_(TokenType::INTO) {
            true => self.parse_table_part(false)?.into(),
            false => Value::Bool(false),
        };
        node!(self, Kind::Returning, expressions, into).map(Some)
    }

    // py: parser.py::Parser._parse_delete
    pub fn parse_delete_base(&mut self, alias_tokens: Option<crate::dialects::TokenSet>) -> Res {
        self.reach("_parse_delete");
        let hint = self.parse_hint()?;

        let top = self.parse_dml_top()?;

        // MySQL's multiple-table syntax.
        let mut tables = Value::None;
        if !self.peek(TokenType::FROM) {
            let found = self.parse_csv(|p| {
                p.parse_table(TableArgs {
                    alias_tokens,
                    consume_pipe: false,
                    ..Default::default()
                })
            })?;
            if !found.is_empty() {
                tables = found.into();
            }
        }

        let returning = self.parse_returning()?;
        let this = match self.match_(TokenType::FROM) {
            true => self.parse_table_joined(alias_tokens)?.into(),
            false => Value::Bool(false),
        };
        let using = match self.match_(TokenType::USING) {
            true => self.parse_csv(|p| p.parse_table_joined(None))?.into(),
            false => Value::Bool(false),
        };
        let cluster = match self.match_(TokenType::ON) {
            true => self.parse_on_property()?.into(),
            false => Value::Bool(false),
        };
        // T-SQL's `OUTPUT` comes before `WHERE`
        let returning = match returning {
            None if self.is_tsql() => self.parse_returning()?,
            returning => returning,
        };
        let where_ = self.parse_where(false)?;
        let returning = match returning {
            Some(returning) => Some(returning),
            None => self.parse_returning()?,
        };
        let order = self.parse_order(None, false, true)?;
        let limit = match top {
            Some(top) => Some(top),
            None => self.parse_limit(None, false, false)?,
        };
        self.expression(
            Kind::Delete,
            [
                ("hint", hint.into()),
                ("tables", tables),
                ("this", this),
                ("using", using),
                ("cluster", cluster),
                ("where", where_.into()),
                ("returning", returning.into()),
                ("order", order.into()),
                ("limit", limit.into()),
            ],
        )
        .map(Some)
    }

    /// T-SQL's `TOP (n) [PERCENT]` of a `DELETE`, `UPDATE` or `INSERT`; sqlglot reads it as a name.
    fn parse_dml_top(&mut self) -> Res {
        if matches!(self.dialect.data.name, "tsql" | "fabric")
            && self.curr_type() == TokenType::TOP
            && self.next_type() == TokenType::L_PAREN
        {
            return self.parse_limit(None, true, false);
        }
        Ok(None)
    }

    // py: parser.py::Parser._parse_update_assignment
    pub fn parse_update_assignment(&mut self) -> Res {
        self.reach("_parse_update_assignment");
        let this = self.parse_comparison(None)?;
        if self.match_(TokenType::EQ) {
            let comments = self.prev_comments.clone();
            let mut value = self.parse_disjunction()?;
            // As in VALUES: a column named DEFAULT would be quoted or qualified later. Decided
            // after parsing, since `default.f(b)` and `default + 1` start with a column.
            if self.dialect.supports_values_default
                && let Some(column) = value
                && self.ast.is(column, Kind::Column)
                && self.ast.child(column, "table").is_none()
                && let Some(name) = self.ast.child(column, "this")
                && !self.ast.get(name, "quoted").truthy()
                && self.ast.name(name).eq_ignore_ascii_case("DEFAULT")
            {
                value = Some(self.ast.var(Name::Str("DEFAULT"))?);
            }
            let node = make!(self.ast, Kind::EQ, this, expression = value);
            return self.finish(node, comments).map(Some);
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_update
    pub fn parse_update_base(&mut self) -> Res {
        self.reach("_parse_update");
        let flags = self.flags;
        let hint = self.parse_hint()?;
        let mut args: Vec<(&'static str, Value)> = vec![("hint", hint.into())];
        if (self.dialect.supports_update_or || self.dialect.data.name.is_empty())
            && self.match_(TokenType::OR)
        {
            if self.match_texts(flags.conflict_algorithms) {
                args.push(("alternative", self.prev_upper().into()));
            } else {
                self.raise_error("Expected conflict resolution algorithm after UPDATE OR")?;
            }
        }
        let top = self.parse_dml_top()?;
        let table = self.parse_table_joined(Some(flags.update_alias_tokens))?;
        args.push(("this", table.into()));
        if let Some(top) = top {
            args.push(("limit", top.into()));
        }

        let mut set = |name: &'static str, value: Value| {
            // Keeps the position of the first occurrence.
            match args.iter_mut().find(|(key, _)| *key == name) {
                Some(entry) => entry.1 = value,
                None => args.push((name, value)),
            }
        };
        // T-SQL: a second `SET` is the next statement, which must not replace the first
        let (tsql, mut assigned) = (self.is_tsql(), false);
        while self.has_curr() {
            if !(tsql && assigned) && self.match_(TokenType::SET) {
                assigned = true;
                let items = self.parse_csv(|p| p.parse_update_assignment())?;
                set("expressions", items.into());
            } else if self.peek(TokenType::RETURNING) {
                set("returning", self.parse_returning()?.into());
            } else if self.peek(TokenType::FROM) {
                let from = self.parse_from(true, false, true)?;
                let table = from.and_then(|from| self.ast.child(from, "this"));
                if let Some(table) = table
                    && self.ast.is(table, Kind::Subquery)
                    && self.peek(TokenType::JOIN)
                {
                    let joins = self.parse_joins(None)?;
                    let joins = match joins.is_empty() {
                        true => Value::None,
                        false => joins.into(),
                    };
                    self.ast.set(table, "joins", joins);
                }
                set("from_", from.into());
            } else if self.peek(TokenType::WHERE) {
                set("where", self.parse_where(false)?.into());
            } else if self.peek(TokenType::ORDER_BY) {
                set("order", self.parse_order(None, false, true)?.into());
            } else if self.peek(TokenType::LIMIT) {
                set("limit", self.parse_limit(None, false, false)?.into());
            } else {
                break;
            }
        }
        let update = self.ast.create(Kind::Update, args);
        self.note_spark(update);
        self.finish(update, Vec::new()).map(Some)
    }

    // py: parser.py::Parser._parse_merge
    pub fn parse_merge_base(&mut self) -> Res {
        self.reach("_parse_merge");
        let evolution = match self.match_text_seq(&["WITH", "SCHEMA", "EVOLUTION"]) {
            true => Value::Bool(true),
            false => Value::None,
        };
        self.match_(TokenType::INTO);
        let target = self.parse_table_plain()?;
        if let Some(target) = target
            && self.peek(TokenType::ALIAS)
        {
            let alias = self.parse_table_alias(None)?;
            self.ast.set(target, "alias", Value::from(alias));
        }
        self.match_(TokenType::USING);
        let using = self.parse_table_plain()?;
        let matched = self.match_(TokenType::ON);
        let on = match matched {
            true => self.parse_disjunction()?,
            false => None,
        };
        let on = after(matched, on);
        let using_cond = match self.match_(TokenType::USING) {
            true => self.parse_using_identifiers()?.into(),
            false => Value::Bool(false),
        };
        let whens = self.parse_when_matched()?;
        let returning = self.parse_returning()?;
        let merge = node!(
            self,
            Kind::Merge,
            this = target,
            using,
            on,
            using_cond,
            whens,
            returning,
            schema_evolution = evolution
        )?;
        self.note_spark(merge);
        Ok(Some(merge))
    }

    // DuckDB's `INSERT BY NAME`, `UPDATE BY POSITION` and `INSERT DEFAULT VALUES` in `MERGE`.
    fn parse_merge_shorthand(&mut self) -> Option<&'static str> {
        ["BY NAME", "BY POSITION", "DEFAULT VALUES"]
            .into_iter()
            .find(|words| self.match_text_seq(&words.split(' ').collect::<Vec<_>>()))
    }

    // py: parser.py::Parser._parse_when_matched
    pub fn parse_when_matched(&mut self) -> Res<NodeId> {
        self.reach("_parse_when_matched");
        let flags = self.flags;
        let mut whens = Vec::new();
        while self.match_(TokenType::WHEN) {
            let matched = !self.match_(TokenType::NOT);
            self.match_text_seq(&["MATCHED"]);
            let source = match self.match_text_seq(&["BY", "TARGET"]) {
                true => Value::Bool(false),
                false => Value::Bool(self.match_text_seq(&["BY", "SOURCE"])),
            };
            let condition = match self.match_(TokenType::AND) {
                true => self.parse_disjunction()?,
                false => None,
            };
            self.match_(TokenType::THEN);

            let then = if self.match_(TokenType::INSERT) {
                let star = match self.match_text_seq(&["ALL", "BY", "NAME"]) {
                    true => Some(make!(self.ast, Kind::Star)),
                    false => self.parse_star()?,
                };
                Some(match star {
                    Some(star) => node!(self, Kind::Insert, this = star)?,
                    None => {
                        let this = match self.parse_merge_shorthand() {
                            Some(words) => Some(self.ast.var(Name::Str(words))?),
                            None if self.match_text_seq(&["ROW"]) => {
                                Some(self.ast.var(Name::Str("ROW"))?)
                            }
                            None => self.parse_value(false)?,
                        };
                        let values = match self.match_text_seq(&["VALUES"]) {
                            true => self.parse_value(true)?.into(),
                            false => Value::Bool(false),
                        };
                        let where_ = self.parse_where(false)?;
                        self.expression(
                            Kind::Insert,
                            [
                                ("this", this.into()),
                                ("expression", values),
                                ("where", where_.into()),
                            ],
                        )?
                    }
                })
            } else if self.match_(TokenType::UPDATE) {
                Some(if let Some(star) = self.parse_star()? {
                    node!(self, Kind::Update, expressions = star)?
                } else if self.match_text_seq(&["ALL", "BY", "NAME"]) {
                    let star = make!(self.ast, Kind::Star);
                    node!(self, Kind::Update, expressions = vec![star])?
                } else if let Some(words) = self.parse_merge_shorthand() {
                    let words = self.ast.var(Name::Str(words))?;
                    node!(self, Kind::Update, expressions = vec![words])?
                } else {
                    let items = match self.match_(TokenType::SET) {
                        true => self.parse_csv(|p| p.parse_update_assignment())?.into(),
                        false => Value::Bool(false),
                    };
                    let where_ = self.parse_where(false)?;
                    self.expression(
                        Kind::Update,
                        [("expressions", items), ("where", where_.into())],
                    )?
                })
            } else if self.match_(TokenType::DELETE) {
                let text = self.prev_text();
                Some(node!(self, Kind::Var, this = text)?)
            } else {
                self.parse_var_from_options(flags.conflict_actions, true)?
            };

            whens.push(node!(self, Kind::When, matched, source, condition, then)?);
        }
        node!(self, Kind::Whens, expressions = whens)
    }
}
