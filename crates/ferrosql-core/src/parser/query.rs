//! FROM, joins, tables and the query modifiers.

use super::statement::SelectArgs;
use super::{Parser, Res};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::{Entry, TokenSet};
use crate::expressions::Name;
use crate::not_ported;
use crate::parsers::{Key, Table};
use crate::tokens::TokenType;

hooks! { query;
    parse_lateral => parse_lateral_base() -> Res;
    parse_from => parse_from_base(joins: bool, skip_from_token: bool, consume_pipe: bool) -> Res;
    parse_join_parts => parse_join_parts_base() -> (Option<crate::tokens::Token>, Option<crate::tokens::Token>, Option<crate::tokens::Token>);
    parse_join => parse_join_base(skip_join_token: bool, parse_bracket: bool, alias_tokens: Option<TokenSet>) -> Res;
    parse_table_part => parse_table_part_base(schema: bool) -> Res;
    parse_table_parts => parse_table_parts_base(schema: bool, is_db_reference: bool, wildcard: bool) -> Res;
    parse_table => parse_table_base(args: TableArgs) -> Res;
    parse_unnest => parse_unnest_base(with_alias: bool) -> Res;
    parse_where => parse_where_base(skip_where_token: bool) -> Res;
    parse_group => parse_group_base() -> Res;
    parse_order => parse_order_base(this: Option<NodeId>, skip_order_token: bool, allow_all: bool) -> Res;
    parse_ordered => parse_ordered_base() -> Res;
    parse_limit => parse_limit_base(this: Option<NodeId>, top: bool, skip_limit_token: bool) -> Res;
    parse_offset => parse_offset_base(this: Option<NodeId>) -> Res;
    parse_query_modifiers => parse_query_modifiers_base(this: Option<NodeId>) -> Res;
}

/// The keyword arguments of `_parse_table`.
#[derive(Clone, Copy, Debug, Default)]
pub struct TableArgs {
    pub schema: bool,
    pub joins: bool,
    pub alias_tokens: Option<TokenSet>,
    pub parse_bracket: bool,
    pub is_db_reference: bool,
    pub parse_partition: bool,
    pub consume_pipe: bool,
}

/// `Join.QUALIFIERS`.
const JOIN_QUALIFIERS: [&str; 6] = ["on", "using", "side", "kind", "method", "nearest"];

impl Parser {
    // py: parser.py::Parser._parse_query_modifiers
    pub fn parse_query_modifiers_base(&mut self, this: Option<NodeId>) -> Res {
        let mut this = this;
        if let Some(node) = this
            && self.ast.is_any(node, self.flags.modifiables)
        {
            let node = self.parse_table_joins(node, None)?;
            this = Some(node);
            while let Some(lateral) = self.parse_lateral()? {
                self.ast.append(node, "laterals", lateral);
            }

            loop {
                if self.peek_query_modifier() {
                    let token = self.curr().clone();
                    // Defer LIMIT/FETCH after TOP until a set op is built so it applies to the
                    // whole result
                    if matches!(token.token_type, TokenType::LIMIT | TokenType::FETCH)
                        && let Some(limit) = self.ast.child(node, "limit")
                        && self.ast[limit].meta.get("top").truthy()
                    {
                        break;
                    }

                    let (key, expression) = self.parse_query_modifier(token.token_type)?;
                    if expression.truthy() {
                        if self.ast.get(node, key).truthy() {
                            let message =
                                format!("Found multiple '{}' clauses", token.text.to_uppercase());
                            self.raise_at(&message, Some(&token))?;
                        }
                        let limit = expression.as_node();
                        self.ast.set(node, key, expression);
                        if key == "limit"
                            && let Some(limit) = limit
                        {
                            let offset = self.ast.get(limit, "offset").clone();
                            self.ast.set(limit, "offset", Value::None);
                            if offset.truthy() {
                                if self.ast.get(node, "offset").truthy() {
                                    self.raise_at("Found multiple 'OFFSET' clauses", Some(&token))?;
                                }
                                let offset =
                                    self.ast.create(Kind::Offset, [("expression", offset)]);
                                self.ast.set(node, "offset", offset);
                                let limit_by = self.ast.get(limit, "expressions").clone();
                                self.ast.set(limit, "expressions", Value::None);
                                self.ast.set(offset, "expressions", limit_by);
                            }
                        }
                        continue;
                    }
                }

                if self.curr_upper() == "START" {
                    let token = self.curr().clone();
                    if let Some(connect) = self.parse_connect(false)? {
                        if self.ast.get(node, "connect").truthy() {
                            self.raise_at("Found multiple 'START WITH' clauses", Some(&token))?;
                        }
                        self.ast.set(node, "connect", connect);
                        continue;
                    }
                }
                break;
            }
        }

        if self.flags.supports_implicit_unnest
            && let Some(node) = this
            && let Some(_) = self.ast.child(node, "from_")
            && self.ast.get(node, "joins").truthy()
        {
            return Err(not_ported(
                "parser.py::Parser._implicit_unnests_to_explicit",
            ));
        }
        Ok(this)
    }

    /// `QUERY_MODIFIER_PARSERS[token_type](self)`: the argument name and its value.
    fn parse_query_modifier(&mut self, token_type: TokenType) -> Res<(&'static str, Value)> {
        let key = Key::Token(token_type);
        let entry = self
            .class
            .entry(|flags| flags.query_modifier_parsers, &token_type);
        let found = match entry {
            Some(Entry::Ported(class)) => (crate::parsers::port(class).modifier)(token_type),
            _ => None,
        };
        match found {
            Some(parse) => parse(self),
            None => Err(crate::parsers::not_ported(Table::QueryModifier, key, entry)),
        }
    }

    // py: parser.py::Parser._parse_hint
    pub fn parse_hint(&mut self) -> Res {
        if self.match_(TokenType::HINT) && !self.prev_comments.is_empty() {
            return Err(not_ported("parser.py::Parser._parse_hint"));
        }
        Ok(None)
    }

    // py: parser.py::Parser._parse_into
    pub fn parse_into_clause(&mut self) -> Res {
        self.reach("_parse_into");
        if !self.match_(TokenType::INTO) {
            return Ok(None);
        }
        let temporary = self.match_(TokenType::TEMPORARY);
        let unlogged = self.match_text_seq(&["UNLOGGED"]);
        self.match_(TokenType::TABLE);
        let this = self.parse_table(TableArgs {
            schema: true,
            ..Default::default()
        })?;
        self.expression(
            Kind::Into,
            [
                ("this", this.into()),
                ("temporary", temporary.into()),
                ("unlogged", unlogged.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_from
    pub fn parse_from_base(
        &mut self,
        joins: bool,
        skip_from_token: bool,
        consume_pipe: bool,
    ) -> Res {
        self.reach("_parse_from");
        if !skip_from_token && !self.match_(TokenType::FROM) {
            return Ok(None);
        }
        let comments = self.prev_comments.clone();
        let this = self.parse_table(TableArgs {
            joins,
            consume_pipe,
            ..Default::default()
        })?;
        let id = self.ast.create(Kind::From, [("this", this.into())]);
        self.finish(id, comments).map(Some)
    }

    // py: parser.py::Parser._parse_lateral
    pub fn parse_lateral_base(&mut self) -> Res {
        self.reach("_parse_lateral");
        let cross_apply = if self.match_pair(TokenType::CROSS, TokenType::APPLY) {
            Some(true)
        } else if self.match_pair(TokenType::OUTER, TokenType::APPLY) {
            Some(false)
        } else {
            None
        };
        let mut view = None;
        let mut outer = None;
        let mut this;
        if cross_apply.is_some() {
            this = self.parse_wrapped_table_select()?;
        } else if self.match_(TokenType::LATERAL) {
            this = self.parse_wrapped_table_select()?;
            view = Some(self.match_(TokenType::VIEW));
            outer = Some(self.match_(TokenType::OUTER));
        } else {
            return Ok(None);
        }

        if this.is_none() {
            this = self.parse_unnest(true)?;
            if this.is_none() {
                this = self.parse_function_default()?;
            }
            if this.is_none() {
                this = self.parse_id_var(false, None)?;
            }
            while self.match_(TokenType::DOT) {
                let mut expression = self.parse_function_default()?;
                if expression.is_none() {
                    expression = self.parse_id_var(false, None)?;
                }
                this = Some(self.ast.create(
                    Kind::Dot,
                    [("this", this.into()), ("expression", expression.into())],
                ));
            }
        }

        let mut ordinality = None;
        let aliased = this.filter(|this| {
            self.ast.is_any(*this, &[Kind::Subquery, Kind::Unnest])
                && !self.ast.alias(*this).is_empty()
        });
        let alias = if view == Some(true) {
            let table = self.parse_id_var(false, None)?;
            let columns = if self.match_(TokenType::ALIAS) {
                self.parse_csv(|parser| parser.parse_id_var_default())?
            } else {
                Vec::new()
            };
            Some(self.expression(
                Kind::TableAlias,
                [("this", table.into()), ("columns", columns.into())],
            )?)
        } else if let Some(aliased) = aliased {
            let alias = self.ast.child(aliased, "alias");
            if let Some(alias) = alias {
                self.ast.pop(alias);
            }
            alias
        } else {
            ordinality = Some(self.match_pair(TokenType::WITH, TokenType::ORDINALITY));
            self.parse_table_alias(None)?
        };

        self.expression(
            Kind::Lateral,
            [
                ("this", this.into()),
                ("view", view.into()),
                ("outer", outer.into()),
                ("alias", alias.into()),
                ("cross_apply", cross_apply.into()),
                ("ordinality", ordinality.into()),
            ],
        )
        .map(Some)
    }

    /// `self._parse_select(table=True)`.
    fn parse_wrapped_table_select(&mut self) -> Res {
        self.parse_select(SelectArgs {
            table: true,
            ..Default::default()
        })
    }

    // py: parser.py::Parser._parse_join_parts
    pub fn parse_join_parts_base(
        &mut self,
    ) -> (
        Option<crate::tokens::Token>,
        Option<crate::tokens::Token>,
        Option<crate::tokens::Token>,
    ) {
        self.reach("_parse_join_parts");
        let flags = self.flags;
        let mut part = |types| self.match_set(types).then(|| self.prev().clone());
        (
            part(&flags.join_methods),
            part(&flags.join_sides),
            part(&flags.join_kinds),
        )
    }

    // py: parser.py::Parser._parse_using_identifiers
    pub fn parse_using_identifiers(&mut self) -> Res<Vec<NodeId>> {
        self.parse_wrapped_csv(true, |parser| {
            let this = parser.parse_column()?;
            Ok(match this {
                Some(column) if parser.ast.is(column, Kind::Column) => {
                    parser.ast.child(column, "this")
                }
                this => this,
            })
        })
    }

    // py: parser.py::Parser._parse_join
    pub fn parse_join_base(
        &mut self,
        skip_join_token: bool,
        parse_bracket: bool,
        alias_tokens: Option<TokenSet>,
    ) -> Res {
        self.reach("_parse_join");
        let flags = self.flags;
        if self.match_(TokenType::COMMA) {
            let table = self.try_parse(false, Option::is_some, |parser| {
                parser.parse_table(TableArgs {
                    alias_tokens,
                    ..Default::default()
                })
            })?;
            let Some(table) = table else {
                return Ok(None);
            };
            let join = self.expression(Kind::Join, [("this", table.into())])?;
            if flags.joins_have_equal_precedence {
                self.ast.set(join, "kind", "CROSS");
            }
            return Ok(Some(join));
        }

        let index = self.index;
        let (mut method, mut side, mut kind) = self.parse_join_parts();
        let directed = flags.supports_directed_join && self.match_text_seq(&["DIRECTED"]);
        let hint = self.match_texts(flags.join_hints).then(|| self.prev_text());
        let join = self.match_(TokenType::JOIN)
            || kind
                .as_ref()
                .is_some_and(|kind| kind.token_type == TokenType::STRAIGHT_JOIN);
        let join_comments = self.prev_comments.clone();

        if !skip_join_token && !join {
            self.retreat(index);
            kind = None;
            method = None;
            side = None;
        }

        let outer_apply = self.peek_pair(TokenType::OUTER, TokenType::APPLY);
        let cross_apply = self.peek_pair(TokenType::CROSS, TokenType::APPLY);

        if !skip_join_token && !join && !outer_apply && !cross_apply {
            return Ok(None);
        }

        let kind_type = kind.as_ref().map(|kind| kind.token_type);
        // The keyword arguments of the Join, in the order Python adds them
        let mut args: Vec<(&'static str, Value)> = Vec::new();
        if kind_type == Some(TokenType::ARRAY) {
            let mut expressions =
                self.parse_csv(|parser| parser.parse_array_join_expression(alias_tokens))?;
            let first = (!expressions.is_empty()).then(|| expressions.remove(0));
            args.push(("this", first.into()));
            args.push(("expressions", expressions.into()));
        } else {
            let this = self.parse_table(TableArgs {
                parse_bracket,
                alias_tokens,
                ..Default::default()
            })?;
            args.push(("this", this.into()));
        }

        let upper = |token: &Option<crate::tokens::Token>| {
            token.as_ref().map(|token| token.text.to_uppercase())
        };
        for (key, value) in [
            ("method", upper(&method)),
            ("side", upper(&side)),
            ("kind", upper(&kind)),
            ("hint", hint),
        ] {
            if let Some(value) = value {
                args.push((key, value.into()));
            }
        }
        if self.match_(TokenType::MATCH_CONDITION) {
            let condition = self.parse_wrapped(false, |parser| parser.parse_comparison(None))?;
            args.push(("match_condition", condition.into()));
        }

        let is = |args: &[(&str, Value)], key: &str, value: &str| {
            args.iter()
                .any(|(k, v)| *k == key && v.as_str() == Some(value))
        };
        let accepts_condition = flags.supports_cross_natural_join_conditions
            || (!is(&args, "kind", "CROSS") && !is(&args, "method", "NATURAL"));
        if accepts_condition && self.match_(TokenType::ON) {
            let on = self.parse_disjunction()?;
            args.push(("on", on.into()));
        } else if accepts_condition && self.match_(TokenType::USING) {
            let using = self.parse_using_identifiers()?;
            args.push(("using", using.into()));
        } else if method.is_none()
            && !(outer_apply || cross_apply)
            && !args[0]
                .1
                .as_node()
                .is_some_and(|this| self.ast.is(this, Kind::Unnest))
            && !matches!(kind_type, Some(TokenType::CROSS | TokenType::ARRAY))
        {
            let index = self.index;
            let joins = self.parse_joins(alias_tokens)?;
            let mut nested = false;
            if !joins.is_empty() && self.match_(TokenType::ON) {
                let on = self.parse_disjunction()?;
                args.push(("on", on.into()));
                nested = true;
            } else if !joins.is_empty() && self.match_(TokenType::USING) {
                let using = self.parse_using_identifiers()?;
                args.push(("using", using.into()));
                nested = true;
            } else {
                self.retreat(index);
            }
            if nested {
                for join in joins {
                    if let Some(this) = args[0].1.as_node() {
                        args[0].1 = self.append_table_join(this, join).into();
                    }
                }
            }
        }

        let pivots = self.parse_pivots()?;
        args.push(("pivots", pivots.into()));
        let mut comments = join_comments;
        for token in [method.take(), side.take(), kind.take()]
            .into_iter()
            .flatten()
        {
            comments.extend(token.comments);
        }

        let given =
            |args: &[(&str, Value)], key: &str| args.iter().any(|(k, v)| *k == key && v.truthy());
        let inner = args
            .iter()
            .find(|(key, _)| *key == "kind")
            .is_none_or(|(_, kind)| matches!(kind.as_str(), Some("INNER" | "OUTER")));
        if flags.add_join_on_true
            && !given(&args, "on")
            && !given(&args, "using")
            && !given(&args, "method")
            && inner
        {
            let true_ = self.ast.create(Kind::Boolean, [("this", true.into())]);
            args.push(("on", true_.into()));
        }
        if directed {
            args.push(("directed", directed.into()));
        }
        if join && !JOIN_QUALIFIERS.iter().any(|key| given(&args, key)) {
            args.retain(|(key, _)| *key != "kind");
            args.push(("kind", "CROSS".into()));
        }
        let id = self.ast.create(Kind::Join, args);
        self.finish(id, comments).map(Some)
    }

    // py: parser.py::Parser._parse_array_join_expression
    fn parse_array_join_expression(&mut self, alias_tokens: Option<TokenSet>) -> Res {
        let this = self.parse_assignment()?;
        if this.is_none() {
            self.raise_error("Expected expression in ARRAY JOIN")?;
        }
        let Some(alias) = self.parse_table_alias(alias_tokens)? else {
            return Ok(this);
        };
        let name = self.ast.get(alias, "this").clone();
        let comments = self.ast[alias].comments.clone();
        let id = self
            .ast
            .create(Kind::Alias, [("this", this.into()), ("alias", name)]);
        self.finish(id, comments).map(Some)
    }

    // py: parser.py::Parser._parse_joins
    pub fn parse_joins(&mut self, alias_tokens: Option<TokenSet>) -> Res<Vec<NodeId>> {
        let mut joins = Vec::new();
        while let Some(join) = self.parse_join(false, false, alias_tokens)? {
            joins.push(join);
        }
        Ok(joins)
    }

    // py: parser.py::Parser._append_table_join
    pub fn append_table_join(&mut self, relation: NodeId, join: NodeId) -> NodeId {
        let mut relation = relation;
        if !self.has_arg(relation, "joins") {
            let moves_alias = self.ast.is(relation, Kind::VectorSearch)
                || (self.ast.is(relation, Kind::Values)
                    && !self.ast.get(relation, "pivots").truthy())
                || (self.ast.is(relation, Kind::Lateral)
                    && self
                        .ast
                        .child(relation, "this")
                        .is_some_and(|this| self.ast.is(this, Kind::Subquery)));
            let alias = if moves_alias {
                self.ast.child(relation, "alias")
            } else {
                None
            };
            if let Some(alias) = alias {
                self.ast.pop(alias);
            }
            relation = self.ast.create(
                Kind::Table,
                [("this", relation.into()), ("alias", alias.into())],
            );
        }
        self.ast.append(relation, "joins", join);
        relation
    }

    // py: parser.py::Parser._parse_table_joins
    pub fn parse_table_joins(
        &mut self,
        this: NodeId,
        alias_tokens: Option<TokenSet>,
    ) -> Res<NodeId> {
        let mut this = this;
        // Joins are appended as they are parsed, so each one sees the previous ones
        while let Some(join) = self.parse_join(false, false, alias_tokens)? {
            this = self.append_table_join(this, join);
            if self.flags.match_recognize_applies_to_joins && self.peek(TokenType::MATCH_RECOGNIZE)
            {
                return Err(not_ported("parser.py::Parser._match_recognize_joins"));
            }
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_match_recognize
    pub fn parse_match_recognize(&mut self, this: NodeId) -> Res<NodeId> {
        if !self.match_(TokenType::MATCH_RECOGNIZE) {
            return Ok(this);
        }
        Err(not_ported("parser.py::Parser._parse_match_recognize"))
    }

    // py: parser.py::Parser._parse_table_hints
    pub fn parse_table_hints(&mut self) -> Res<Option<Vec<NodeId>>> {
        self.reach("_parse_table_hints");
        let mut hints = Vec::new();
        if self.match_pair(TokenType::WITH, TokenType::L_PAREN) {
            let expressions = self.parse_csv(|parser| {
                let function = parser.parse_function_default()?;
                match function {
                    Some(function) => Ok(Some(function)),
                    None => parser.parse_var(true, None, false),
                }
            })?;
            hints
                .push(self.expression(Kind::WithTableHint, [("expressions", expressions.into())])?);
            self.match_r_paren(None)?;
        } else {
            let flags = self.flags;
            while self.match_set(&flags.table_index_hint_tokens) {
                let name = self.prev_upper();
                let hint = self
                    .ast
                    .create(Kind::IndexTableHint, [("this", name.into())]);
                self.match_any(&[TokenType::INDEX, TokenType::KEY]);
                if self.match_(TokenType::FOR) {
                    let target = self.advance_any(false).then(|| self.prev_upper());
                    self.ast.set(hint, "target", target);
                }
                let expressions = self.parse_wrapped_id_vars(false)?;
                self.ast.set(hint, "expressions", expressions);
                hints.push(hint);
            }
        }
        Ok((!hints.is_empty()).then_some(hints))
    }

    // py: parser.py::Parser._parse_table_part
    pub fn parse_table_part_base(&mut self, schema: bool) -> Res {
        self.reach("_parse_table_part");
        let mut part = None;
        if !schema {
            part = self.parse_function(false, false, false)?;
        }
        if part.is_none() {
            part = self.parse_id_var(false, None)?;
        }
        if part.is_none() {
            part = self.parse_string_as_identifier();
        }
        if part.is_none() {
            part = self.parse_placeholder()?;
        }
        Ok(part)
    }

    // py: parser.py::Parser._parse_table_parts_fast
    pub fn parse_table_parts_fast(&mut self, allow_keywords: bool) -> Res {
        let index = self.index;
        let flags = self.flags;
        let identifier_tokens = if allow_keywords {
            &flags.id_var_tokens
        } else {
            &flags.identifier_tokens
        };
        let mut parts = Vec::new();
        let mut all_comments = Vec::new();

        while self.match_set(identifier_tokens) {
            let token = self.prev().clone();
            let mut comments = self.prev_comments.clone();
            let has_dot = self.match_(TokenType::DOT);
            let next = self.curr_type();
            if !has_dot {
                if flags.table_postfix_tokens.contains(next) {
                    self.retreat(index);
                    return Ok(None);
                }
            } else if !identifier_tokens.contains(next) {
                self.retreat(index);
                return Ok(None);
            }

            if has_dot {
                comments.extend(self.prev_comments.iter().cloned());
            }
            if !comments.is_empty() {
                all_comments.append(&mut comments);
                self.prev_comments.clear();
            }

            let quoted = token.token_type == TokenType::IDENTIFIER;
            let part = self.ast.create(
                Kind::Identifier,
                [
                    ("this", token.text.as_str().into()),
                    ("quoted", quoted.into()),
                ],
            );
            parts.push(self.finish_at(part, &token, Vec::new())?);
            if !has_dot {
                break;
            }
        }

        if parts.is_empty() {
            return Ok(None);
        }
        if allow_keywords
            && parts.iter().any(|&part| {
                !self.ast.get(part, "quoted").truthy()
                    && self.ast.name(part).split_whitespace().count() != 1
            })
        {
            return Ok(None);
        }
        let table = match parts[..] {
            [this] => self.ast.create(Kind::Table, [("this", this.into())]),
            [db, this] => self
                .ast
                .create(Kind::Table, [("this", this.into()), ("db", db.into())]),
            _ => {
                let mut this = parts[2];
                for &part in &parts[3..] {
                    this = self.ast.create(
                        Kind::Dot,
                        [("this", this.into()), ("expression", part.into())],
                    );
                }
                self.ast.create(
                    Kind::Table,
                    [
                        ("this", this.into()),
                        ("db", parts[1].into()),
                        ("catalog", parts[0].into()),
                    ],
                )
            }
        };
        if !all_comments.is_empty() {
            self.ast.add_comments(table, &all_comments, false);
        }
        Ok(Some(table))
    }

    /// `self._parse_table_parts()`.
    pub fn parse_table_parts_default(&mut self) -> Res {
        self.parse_table_parts(false, false, false)
    }

    // py: parser.py::Parser._parse_table_parts
    pub fn parse_table_parts_base(
        &mut self,
        schema: bool,
        is_db_reference: bool,
        wildcard: bool,
    ) -> Res {
        self.reach("_parse_table_parts");
        let mut catalog = Value::None;
        let mut db = Value::None;
        let mut table = Value::from(self.parse_table_part(schema)?);

        while self.match_expr(TokenType::DOT, table.as_node()) {
            if catalog.truthy() {
                let expression = self.parse_table_part(schema)?;
                table = self
                    .expression(
                        Kind::Dot,
                        [("this", table), ("expression", expression.into())],
                    )?
                    .into();
            } else {
                catalog = db;
                db = table;
                table = self
                    .parse_table_part(schema)?
                    .map_or_else(|| Value::from(""), Value::Node);
            }
        }

        let identifier = table
            .as_node()
            .filter(|&table| self.ast.is(table, Kind::Identifier));
        if wildcard
            && self.is_connected()
            && (identifier.is_some() || !table.truthy())
            && self.match_(TokenType::STAR)
        {
            if let Some(identifier) = identifier {
                let name = format!("{}*", self.ast.this(identifier).as_str().unwrap_or(""));
                self.ast[identifier].args.insert("this", name);
            } else {
                table = self
                    .ast
                    .create(Kind::Identifier, [("this", "*".into())])
                    .into();
            }
        }

        if is_db_reference {
            catalog = db;
            db = table;
            table = Value::None;
        }

        if !table.truthy() && !is_db_reference {
            let message = format!("Expected table name but got {}", self.describe_curr());
            self.raise_error(&message)?;
        }
        if !db.truthy() && is_db_reference {
            let message = format!("Expected database name but got {}", self.describe_curr());
            self.raise_error(&message)?;
        }

        let table = self.expression(
            Kind::Table,
            [("this", table), ("db", db), ("catalog", catalog)],
        )?;

        // Bubble up comments from identifier parts to the Table
        let mut comments = Vec::new();
        for part in self.ast.parts(table)? {
            comments.extend(self.ast.pop_comments(part));
        }
        if !comments.is_empty() {
            self.ast.add_comments(table, &comments, false);
        }

        if let Some(changes) = self.parse_changes()? {
            self.ast.set(table, "changes", changes);
        }
        if let Some(when) = self.parse_historical_data()? {
            self.ast.set(table, "when", when);
        }
        if let Some(pivots) = self.parse_pivots()? {
            self.ast.set(table, "pivots", pivots);
        }
        Ok(Some(table))
    }

    /// `str(self._curr)`, as `Token.__repr__` writes it.
    fn describe_curr(&self) -> String {
        let token = self.curr();
        let comments: Vec<_> = token
            .comments
            .iter()
            .map(|comment| crate::ast::str_repr(comment))
            .collect();
        format!(
            "<Token token_type: TokenType.{:?}, text: {}, line: {}, col: {}, start: {}, end: {}, \
             comments: [{}]>",
            token.token_type,
            token.text,
            token.line,
            token.col,
            token.start,
            token.end,
            comments.join(", ")
        )
    }

    // py: parser.py::Parser._parse_table
    pub fn parse_table_base(&mut self, args: TableArgs) -> Res {
        self.reach("_parse_table");
        let TableArgs {
            schema,
            joins,
            alias_tokens,
            parse_bracket,
            is_db_reference,
            parse_partition,
            consume_pipe,
        } = args;
        let flags = self.flags;
        if !schema && !is_db_reference && !consume_pipe && !joins {
            let index = self.index;
            if let Some(table) = self.parse_table_parts_fast(false)? {
                let terminators = &flags.table_terminators;
                if terminators.contains(self.curr_type())
                    && self.next_type() != TokenType::MATCH_CONDITION
                {
                    return Ok(Some(table));
                }
                let postfix = &flags.table_postfix_tokens;
                if !postfix.contains(self.curr_type()) && !postfix.contains(self.next_type()) {
                    let tokens = alias_tokens.unwrap_or(flags.table_alias_tokens);
                    if let Some(alias) = self.parse_table_alias(Some(tokens))? {
                        self.ast.set(table, "alias", alias);
                    }
                    if terminators.contains(self.curr_type()) {
                        return Ok(Some(table));
                    }
                }
                self.retreat(index);
            }
        }

        let mut relation = self.parse_stream()?;
        if relation.is_none() {
            relation = self.parse_lateral()?;
        }
        if relation.is_none() {
            relation = self.parse_unnest(true)?;
        }
        if let Some(relation) = relation {
            let source = self.parse_match_recognize(relation)?;
            return self.joined(source, joins, alias_tokens);
        }

        if let Some(values) = self.parse_derived_table_values(false)? {
            let pivots = self.parse_pivots()?;
            self.ast.set(values, "pivots", pivots);
            let source = self.parse_match_recognize(values)?;
            return self.joined(source, joins, alias_tokens);
        }

        if let Some(subquery) = self.parse_select(SelectArgs {
            table: true,
            consume_pipe,
            ..Default::default()
        })? {
            if !self.ast.get(subquery, "pivots").truthy() {
                let pivots = self.parse_pivots()?;
                self.ast.set(subquery, "pivots", pivots);
            }
            let source = self.parse_match_recognize(subquery)?;
            return self.joined(source, joins, None);
        }

        let source_token = self.prev_type();
        let mut bracket = None;
        if parse_bracket && let Some(this) = self.parse_bracket(None)? {
            bracket = Some(self.expression(Kind::Table, [("this", this.into())])?);
        }

        let rows_from_tables = if self.match_text_seq(&["ROWS", "FROM"]) {
            self.parse_wrapped_csv(false, |parser| parser.parse_table(TableArgs::default()))?
        } else {
            Vec::new()
        };
        let rows_from = if rows_from_tables.is_empty() {
            None
        } else {
            Some(self.expression(Kind::Table, [("rows_from", rows_from_tables.into())])?)
        };

        let only = self.match_(TokenType::ONLY);

        let mut this = bracket.or(rows_from);
        if this.is_none() {
            let parts = self.parse_table_parts(schema, is_db_reference, false)?;
            this = self.parse_bracket(parts)?;
        }
        let Some(mut this) = this else {
            return Ok(None);
        };

        if only {
            self.ast.set(this, "only", only);
        }

        // Postgres supports a wildcard (table) suffix operator, which is a no-op in this context
        self.match_(TokenType::STAR);

        let parse_partition = parse_partition || flags.supports_partition_selection;
        if parse_partition && self.peek(TokenType::PARTITION) {
            let partition = self.parse_partition()?;
            self.ast.set(this, "partition", partition);
        }

        if schema {
            return self.parse_schema(Some(this));
        }

        if self.dialect.alias_post_version {
            let version = self.parse_version()?;
            self.ast.set(this, "version", version);
        }

        if self.dialect.alias_post_tablesample {
            let sample = self.parse_table_sample(false)?;
            self.ast.set(this, "sample", sample);
            if self.ast.get(this, "sample").truthy()
                && self.dialect.alias_post_version
                && !self.ast.get(this, "version").truthy()
            {
                let version = self.parse_version()?;
                self.ast.set(this, "version", version);
            }
        }

        let tokens = alias_tokens.unwrap_or(flags.table_alias_tokens);
        if let Some(alias) = self.parse_table_alias(Some(tokens))? {
            self.ast.set(this, "alias", alias);
            if self.ast.is(this, Kind::Table) && !self.ast.get(this, "when").truthy() {
                let when = self.parse_historical_data()?;
                self.ast.set(this, "when", when);
            }
        }

        // SQLite table index modifiers come after the alias: t [AS a] INDEXED BY idx
        if self.match_(TokenType::INDEXED_BY) {
            let indexed = self.parse_table_parts_default()?;
            self.ast.set(this, "indexed", indexed);
        } else if self.match_text_seq(&["NOT", "INDEXED"]) {
            self.ast.set(this, "indexed", false);
        }

        if self.ast.is(this, Kind::Table) && self.match_text_seq(&["AT"]) {
            return Err(not_ported("parser.py::Parser._parse_table (AT)"));
        }

        let hints = self.parse_table_hints()?;
        self.ast.set(this, "hints", hints);

        if !self.ast.get(this, "pivots").truthy() {
            let pivots = self.parse_pivots()?;
            self.ast.set(this, "pivots", pivots);
        }

        if !self.dialect.alias_post_tablesample {
            let sample = self.parse_table_sample(false)?;
            self.ast.set(this, "sample", sample);
        }

        if !self.dialect.alias_post_version {
            let version = self.parse_version()?;
            self.ast.set(this, "version", version);
        }

        if self.match_pair(TokenType::WITH, TokenType::ORDINALITY) {
            self.ast.set(this, "ordinality", true);
            let alias = self.parse_table_alias(None)?;
            self.ast.set(this, "alias", alias);
        }

        if self.ast.is(this, Kind::Table)
            && let Some(inner) = self.ast.child(this, "this")
            && self.ast.is(inner, Kind::TableFromRows)
        {
            for (arg, _) in Kind::TableFromRows.info().arg_types {
                if *arg != "this" {
                    let value = self.ast.get(this, arg).clone();
                    self.ast.set(inner, arg, value);
                }
            }
            this = inner;
        } else if self.ast.is(this, Kind::Table)
            && let Some(inner) = self.ast.child(this, "this")
            && self.ast.is(inner, Kind::VectorSearch)
            && !joins
            && matches!(
                source_token,
                TokenType::FROM | TokenType::JOIN | TokenType::COMMA
            )
            && !self.ast[this]
                .args
                .iter()
                .any(|(key, value)| key != "this" && key != "alias" && value.truthy())
        {
            let alias = self.ast.get(this, "alias").clone();
            self.ast.set(inner, "alias", alias);
            let comments = self.ast.pop_comments(this);
            self.ast.add_comments(inner, &comments, false);
            this = inner;
        }

        let this = self.parse_match_recognize(this)?;
        self.joined(this, joins, alias_tokens)
    }

    /// `self._parse_table_joins(source) if joins else source`.
    fn joined(&mut self, source: NodeId, joins: bool, alias_tokens: Option<TokenSet>) -> Res {
        if joins {
            return self.parse_table_joins(source, alias_tokens).map(Some);
        }
        Ok(Some(source))
    }

    // py: parser.py::Parser._parse_stream
    pub fn parse_stream(&mut self) -> Res {
        let index = self.index;
        if self.match_(TokenType::STREAM) {
            if let Some(this) = self.try_parse(false, Option::is_some, |parser| {
                parser.parse_table(TableArgs::default())
            })? {
                return self
                    .expression(Kind::Stream, [("this", this.into())])
                    .map(Some);
            }
            self.retreat(index);
        }
        Ok(None)
    }

    // py: parser.py::Parser._parse_changes
    pub fn parse_changes(&mut self) -> Res {
        if !self.match_text_seq(&["CHANGES", "(", "INFORMATION", "=>"]) {
            return Ok(None);
        }
        Err(not_ported("parser.py::Parser._parse_changes"))
    }

    // py: parser.py::Parser._parse_historical_data
    pub fn parse_historical_data(&mut self) -> Res {
        let index = self.index;
        let flags = self.flags;
        if !self.match_texts(flags.historical_data_prefix) {
            return Ok(None);
        }
        let this = self.prev_upper();
        let kind =
            if self.match_(TokenType::L_PAREN) && self.match_texts(flags.historical_data_kind) {
                Value::from(self.prev_upper())
            } else {
                Value::from(false)
            };
        let expression = if self.match_(TokenType::FARROW) {
            self.parse_bitwise()?
        } else {
            None
        };
        if expression.is_none() {
            self.retreat(index);
            return Ok(None);
        }
        self.match_r_paren(None)?;
        self.expression(
            Kind::HistoricalData,
            [
                ("this", this.into()),
                ("kind", kind),
                ("expression", expression.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_partition
    pub fn parse_partition(&mut self) -> Res {
        self.reach("_parse_partition");
        let flags = self.flags;
        if !self.match_texts(flags.partition_keywords) {
            return Ok(None);
        }
        let subpartition = self.prev_upper() == "SUBPARTITION";
        let expressions = self.parse_wrapped_csv(false, |parser| parser.parse_disjunction())?;
        self.expression(
            Kind::Partition,
            [
                ("subpartition", subpartition.into()),
                ("expressions", expressions.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_version
    pub fn parse_version(&mut self) -> Res {
        let flags = self.flags;
        let Some((_, this)) = flags
            .version_phrases
            .iter()
            .find(|(phrase, _)| self.match_text_seq(phrase))
        else {
            return Ok(None);
        };

        let (kind, expression) = if self.match_any(&[TokenType::FROM, TokenType::BETWEEN]) {
            let kind = self.prev_upper();
            let start = self.parse_bitwise()?;
            self.match_texts(&["TO", "AND"]);
            let end = self.parse_bitwise()?;
            let expressions: Vec<Value> = vec![start.into(), end.into()];
            let tuple = self.expression(Kind::Tuple, [("expressions", expressions.into())])?;
            (kind, Some(tuple))
        } else if self.match_text_seq(&["CONTAINED", "IN"]) {
            let expressions = self.parse_wrapped_csv(false, |parser| parser.parse_bitwise())?;
            let tuple = self.expression(Kind::Tuple, [("expressions", expressions.into())])?;
            ("CONTAINED IN".to_owned(), Some(tuple))
        } else if self.match_(TokenType::ALL) {
            ("ALL".to_owned(), None)
        } else {
            self.match_text_seq(&["AS", "OF"]);
            ("AS OF".to_owned(), self.parse_bitwise()?)
        };

        self.expression(
            Kind::Version,
            [
                ("this", (*this).into()),
                ("expression", expression.into()),
                ("kind", kind.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_unnest
    pub fn parse_unnest_base(&mut self, with_alias: bool) -> Res {
        self.reach("_parse_unnest");
        if !self.peek_pair(TokenType::UNNEST, TokenType::L_PAREN) {
            return Ok(None);
        }
        self.advance();
        let expressions = self.parse_wrapped_csv(false, |parser| parser.parse_equality(true))?;
        let mut offset = Value::from(self.match_pair(TokenType::WITH, TokenType::ORDINALITY));
        let mut offset_base = None;
        let alias = match with_alias {
            true => self.parse_table_alias(None)?,
            false => None,
        };

        if let Some(alias) = alias {
            if self.dialect.unnest_column_only {
                if self.ast.get(alias, "columns").truthy() {
                    self.raise_error("Unexpected extra column alias in unnest.")?;
                }
                let this = self.ast.get(alias, "this").clone();
                self.ast.set(alias, "columns", Value::List(vec![this]));
                self.ast.set(alias, "this", Value::None);
            }
            let columns = self.ast.get(alias, "columns").items();
            if offset.truthy()
                && expressions.len() < columns.len()
                && let Some(last) = columns.last().and_then(Value::as_node)
            {
                self.ast.pop(last);
                offset = last.into();
            }
        }

        if !offset.truthy() && self.match_pair(TokenType::WITH, TokenType::OFFSET) {
            offset_base = Some(0i64);
            self.match_(TokenType::ALIAS);
            let tokens = self.flags.unnest_offset_alias_tokens;
            let name = match self.parse_id_var(false, Some(tokens))? {
                Some(name) => name,
                None => self.ast.identifier("offset", None),
            };
            offset = name.into();
        }

        self.expression(
            Kind::Unnest,
            [
                ("expressions", expressions.into()),
                ("alias", alias.into()),
                ("offset", offset),
                ("offset_base", offset_base.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_derived_table_values
    pub fn parse_derived_table_values(&mut self, allow_value_synonym: bool) -> Res {
        let index = self.index;
        let is_derived = self.match_pair(TokenType::L_PAREN, TokenType::VALUES);
        if !is_derived
            && !(self.match_text_seq(&["VALUES"])
                || self.match_text_seq(&["FORMAT", "VALUES"])
                || (allow_value_synonym && self.match_text_seq(&["VALUE"])))
        {
            return Ok(None);
        }
        let expressions = self.parse_csv(|parser| parser.parse_value(true))?;
        let alias = self.parse_table_alias(None)?;
        if is_derived && !self.match_(TokenType::R_PAREN) {
            self.retreat(index);
            return Ok(None);
        }
        let alias = match alias {
            Some(alias) => Some(alias),
            None => self.parse_table_alias(None)?,
        };
        self.expression(
            Kind::Values,
            [("expressions", expressions.into()), ("alias", alias.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_value
    pub fn parse_value(&mut self, _values: bool) -> Res {
        self.reach("_parse_value");
        if self.match_(TokenType::L_PAREN) {
            let expressions = self.parse_csv(|parser| {
                if parser.dialect.supports_values_default && parser.match_(TokenType::DEFAULT) {
                    let name = parser.prev_upper();
                    return Ok(Some(parser.ast.var(Name::Str(&name))?));
                }
                parser.parse_expression()
            })?;
            self.match_r_paren(None)?;
            return self
                .expression(Kind::Tuple, [("expressions", expressions.into())])
                .map(Some);
        }
        // In some dialects (e.g. Presto) we can also have VALUES 1, 2 which results in 1 column
        let Some(expression) = self.parse_expression()? else {
            return Ok(None);
        };
        self.expression(Kind::Tuple, [("expressions", vec![expression].into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_table_sample
    pub fn parse_table_sample(&mut self, as_modifier: bool) -> Res {
        self.reach("_parse_table_sample");
        if !self.match_(TokenType::TABLE_SAMPLE)
            && !(as_modifier && self.match_text_seq(&["USING", "SAMPLE"]))
        {
            return Ok(None);
        }

        let mut bucket_numerator = None;
        let mut bucket_denominator = None;
        let mut bucket_field = None;
        let mut percent = None;
        let mut size = None;
        let mut seed = Value::None;

        let row = TokenSet::new(&[TokenType::ROW]);
        let mut method = self.parse_var(false, Some(row), true)?;
        let matched_l_paren = self.match_(TokenType::L_PAREN);

        let flags = self.flags;
        let (num, expressions) = if flags.tablesample_csv {
            (None, Some(self.parse_csv(|parser| parser.parse_primary())?))
        } else {
            let num = if self.peek(TokenType::NUMBER) {
                self.parse_factor(false)?
            } else {
                match self.parse_primary()? {
                    Some(primary) => Some(primary),
                    None => self.parse_placeholder()?,
                }
            };
            (num, None)
        };

        if self.match_text_seq(&["BUCKET"]) {
            bucket_numerator = self.parse_number()?;
            self.match_text_seq(&["OUT", "OF"]);
            bucket_denominator = self.parse_number()?;
            self.match_(TokenType::ON);
            bucket_field = self.parse_field(false, None, false)?;
        } else if self.match_any(&[TokenType::PERCENT, TokenType::MOD]) {
            percent = num;
        } else if self.match_(TokenType::ROWS) || !self.dialect.tablesample_size_is_percent {
            size = num;
        } else {
            percent = num;
        }

        if matched_l_paren {
            self.match_r_paren(None)?;
        }

        if self.match_(TokenType::L_PAREN) {
            method = self.parse_var(false, None, true)?;
            if self.match_(TokenType::COMMA) {
                seed = self.parse_number()?.into();
            } else {
                seed = false.into();
            }
            self.match_r_paren(None)?;
        } else if self.match_texts(&["SEED", "REPEATABLE"]) {
            seed = self
                .parse_wrapped(false, |parser| parser.parse_number())?
                .into();
        }

        if method.is_none()
            && let Some(name) = flags.default_sampling_method
        {
            method = Some(self.ast.var(Name::Str(name))?);
        }

        self.expression(
            Kind::TableSample,
            [
                ("expressions", expressions.into()),
                ("method", method.into()),
                ("bucket_numerator", bucket_numerator.into()),
                ("bucket_denominator", bucket_denominator.into()),
                ("bucket_field", bucket_field.into()),
                ("percent", percent.into()),
                ("size", size.into()),
                ("seed", seed),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_pivots
    pub fn parse_pivots(&mut self) -> Res<Option<Vec<NodeId>>> {
        if !matches!(self.curr_type(), TokenType::PIVOT | TokenType::UNPIVOT) {
            return Ok(None);
        }
        Err(not_ported("parser.py::Parser._parse_pivot"))
    }

    // py: parser.py::Parser._parse_where
    pub fn parse_where_base(&mut self, skip_where_token: bool) -> Res {
        if !skip_where_token && !self.match_(TokenType::WHERE) {
            return Ok(None);
        }
        self.parse_condition(Kind::Where)
    }

    /// The body shared by PREWHERE, WHERE, HAVING.
    fn parse_condition(&mut self, kind: Kind) -> Res {
        let comments = self.prev_comments.clone();
        let this = self.parse_disjunction()?;
        let id = self.ast.create(kind, [("this", this.into())]);
        self.finish(id, comments).map(Some)
    }

    // py: parser.py::Parser._parse_prewhere
    pub fn parse_prewhere(&mut self) -> Res {
        if !self.match_(TokenType::PREWHERE) {
            return Ok(None);
        }
        self.parse_condition(Kind::PreWhere)
    }

    // py: parser.py::Parser._parse_having
    pub fn parse_having(&mut self) -> Res {
        if !self.match_(TokenType::HAVING) {
            return Ok(None);
        }
        self.parse_condition(Kind::Having)
    }

    // py: parser.py::Parser._parse_qualify
    pub fn parse_qualify(&mut self) -> Res {
        if !self.match_(TokenType::QUALIFY) {
            return Ok(None);
        }
        let this = self.parse_disjunction()?;
        self.expression(Kind::Qualify, [("this", this.into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_group
    pub fn parse_group_base(&mut self) -> Res {
        if !self.match_(TokenType::GROUP_BY) {
            return Ok(None);
        }
        let comments = self.prev_comments.clone();

        // `defaultdict(list)`: the keys in the order they are first written
        let mut elements: Vec<(&'static str, Value)> = Vec::new();
        let append =
            |elements: &mut Vec<(&'static str, Value)>, key: &'static str, items: Vec<NodeId>| {
                let at = match elements.iter().position(|(k, _)| *k == key) {
                    Some(at) => at,
                    None => {
                        elements.push((key, Value::List(Vec::new())));
                        elements.len() - 1
                    }
                };
                if let Value::List(list) = &mut elements[at].1 {
                    list.extend(items.into_iter().map(Value::Node));
                }
            };

        if self.match_(TokenType::ALL) {
            elements.push(("all", true.into()));
        } else if self.match_(TokenType::DISTINCT) {
            elements.push(("all", false.into()));
        }

        let mut parse_elements = true;
        loop {
            if self.peek_query_modifier() {
                break;
            }
            if parse_elements {
                let items = self.parse_csv(|parser| parser.parse_grouping_element())?;
                append(&mut elements, "expressions", items);
            }

            let before_with_index = self.index;
            let cube_or_rollup = if self.match_(TokenType::WITH) {
                self.parse_cube_or_rollup(true)?
            } else {
                None
            };
            if let Some(node) = cube_or_rollup {
                let key = if self.ast.is(node, Kind::Rollup) {
                    "rollup"
                } else {
                    "cube"
                };
                append(&mut elements, key, vec![node]);
            } else if let Some(sets) = self.parse_grouping_sets()? {
                append(&mut elements, "grouping_sets", vec![sets]);
                break;
            } else if self.match_text_seq(&["TOTALS"]) {
                match elements.iter_mut().find(|(key, _)| *key == "totals") {
                    Some(slot) => slot.1 = true.into(),
                    None => elements.push(("totals", true.into())),
                }
            }

            if before_with_index <= self.index && self.index <= before_with_index + 1 {
                self.retreat(before_with_index);
                break;
            }
            parse_elements = self.match_(TokenType::COMMA);
        }

        let id = self.ast.create(Kind::Group, elements);
        self.finish(id, comments).map(Some)
    }

    // py: parser.py::Parser._parse_grouping_element
    pub fn parse_grouping_element(&mut self) -> Res {
        if self.flags.supports_group_by_auto && self.match_text_seq(&["AUTO"]) {
            return self
                .expression(Kind::Var, [("this", "AUTO".into())])
                .map(Some);
        }
        let mut element = self.parse_grouping_sets()?;
        if element.is_none() {
            element = self.parse_cube_or_rollup(false)?;
        }
        if element.is_none() {
            element = self.parse_disjunction()?;
        }
        Ok(element)
    }

    // py: parser.py::Parser._parse_cube_or_rollup
    pub fn parse_cube_or_rollup(&mut self, with_prefix: bool) -> Res {
        let kind = if self.match_(TokenType::CUBE) {
            Kind::Cube
        } else if self.match_(TokenType::ROLLUP) {
            Kind::Rollup
        } else {
            return Ok(None);
        };
        let expressions = match with_prefix {
            true => Vec::new(),
            false => self.parse_wrapped_csv(false, |parser| parser.parse_bitwise())?,
        };
        self.expression(kind, [("expressions", expressions.into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_grouping_sets
    pub fn parse_grouping_sets(&mut self) -> Res {
        if !self.match_(TokenType::GROUPING_SETS) {
            return Ok(None);
        }
        let expressions = self.parse_wrapped_csv(false, |parser| parser.parse_grouping_set())?;
        self.expression(Kind::GroupingSets, [("expressions", expressions.into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_grouping_set
    pub fn parse_grouping_set(&mut self) -> Res {
        self.nested(|parser| {
            let mut set = parser.parse_grouping_sets()?;
            if set.is_none() {
                set = parser.parse_cube_or_rollup(false)?;
            }
            if set.is_none() {
                set = parser.parse_bitwise()?;
            }
            Ok(set)
        })
    }

    // py: parser.py::Parser._parse_connect
    pub fn parse_connect(&mut self, skip_start_token: bool) -> Res {
        if !skip_start_token && !self.match_text_seq(&["START", "WITH"]) {
            return Ok(None);
        }
        Err(not_ported("parser.py::Parser._parse_connect"))
    }

    // py: parser.py::Parser._parse_order
    pub fn parse_order_base(
        &mut self,
        this: Option<NodeId>,
        skip_order_token: bool,
        allow_all: bool,
    ) -> Res {
        let mut siblings = None;
        if !skip_order_token && !self.match_(TokenType::ORDER_BY) {
            if !self.match_(TokenType::ORDER_SIBLINGS_BY) {
                return Ok(this);
            }
            siblings = Some(true);
        }
        let comments = self.prev_comments.clone();
        let expressions = self.parse_csv(|parser| match allow_all {
            true => parser.parse_ordered_with_all(),
            false => parser.parse_ordered(),
        })?;
        let id = self.ast.create(
            Kind::Order,
            [
                ("this", this.into()),
                ("expressions", expressions.into()),
                ("siblings", siblings.into()),
            ],
        );
        self.finish(id, comments).map(Some)
    }

    // py: parser.py::Parser._parse_sort
    pub fn parse_sort(&mut self, kind: Kind, token: TokenType) -> Res {
        if !self.match_(token) {
            return Ok(None);
        }
        let expressions = self.parse_csv(|parser| parser.parse_ordered())?;
        self.expression(kind, [("expressions", expressions.into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_ordered
    pub fn parse_ordered_base(&mut self) -> Res {
        self.reach("_parse_ordered");
        let Some(this) = self.parse_disjunction()? else {
            return Ok(None);
        };

        let asc = self.match_(TokenType::ASC);
        let desc = if self.match_(TokenType::DESC) {
            Some(true)
        } else {
            asc.then_some(false)
        };

        let is_nulls_first = self.match_text_seq(&["NULLS", "FIRST"]);
        let is_nulls_last = self.match_text_seq(&["NULLS", "LAST"]);

        let mut nulls_first = is_nulls_first;
        let explicitly_null_ordered = is_nulls_first || is_nulls_last;

        let ordering = self.dialect.null_ordering;
        let descending = desc == Some(true);
        if !explicitly_null_ordered
            && ((!descending && ordering == "nulls_are_small")
                || (descending && ordering != "nulls_are_small"))
            && ordering != "nulls_are_last"
        {
            nulls_first = true;
        }

        let with_fill = self.parse_with_fill()?;
        self.expression(
            Kind::Ordered,
            [
                ("this", this.into()),
                ("desc", desc.into()),
                ("nulls_first", nulls_first.into()),
                ("with_fill", with_fill.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_with_fill
    pub fn parse_with_fill(&mut self) -> Res {
        if !self.match_text_seq(&["WITH", "FILL"]) {
            return Ok(None);
        }
        Err(not_ported("parser.py::Parser._parse_with_fill"))
    }

    // py: parser.py::Parser._parse_ordered_with_all
    pub fn parse_ordered_with_all(&mut self) -> Res {
        let token = self.curr().clone();
        let starts_with_all =
            token.token_type == TokenType::ALL && self.prev_type() != TokenType::COMMA;
        let ordered = self.parse_ordered()?;
        if starts_with_all
            && self.dialect.supports_order_by_all
            && let Some(ordered) = ordered
            && let Some(column) = self.ast.child(ordered, "this")
            && self.ast.is(column, Kind::Column)
            && self.ast.text(column, "table").is_empty()
            && !self.peek(TokenType::COMMA)
        {
            let comments = self.ast[column].comments.clone();
            let all = self.ast.var(Name::Str("ALL"))?;
            let all = self.finish_at(all, &token, comments)?;
            self.ast.set(ordered, "this", all);
        }
        Ok(ordered)
    }

    // py: parser.py::Parser._parse_limit_options
    pub fn parse_limit_options(&mut self) -> Res {
        let percent = self.match_any(&[TokenType::PERCENT, TokenType::MOD]);
        let rows = self.match_texts(&["ROW", "ROWS"]);
        self.match_text_seq(&["ONLY"]);
        let with_ties = self.match_text_seq(&["WITH", "TIES"]);
        if !(percent || rows || with_ties) {
            return Ok(None);
        }
        self.expression(
            Kind::LimitOptions,
            [
                ("percent", percent.into()),
                ("rows", rows.into()),
                ("with_ties", with_ties.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_limit
    pub fn parse_limit_base(
        &mut self,
        this: Option<NodeId>,
        top: bool,
        skip_limit_token: bool,
    ) -> Res {
        self.reach("_parse_limit");
        if skip_limit_token
            || self.match_(if top {
                TokenType::TOP
            } else {
                TokenType::LIMIT
            })
        {
            let comments = self.prev_comments.clone();
            let mut expression;
            if top {
                let limit_paren = self.match_(TokenType::L_PAREN);
                if limit_paren {
                    expression = self.parse_term(true)?;
                    if expression.is_none() {
                        expression = self.parse_select(SelectArgs::default())?;
                    }
                    self.match_r_paren(None)?;
                } else {
                    expression = self.parse_number()?;
                }
            } else if self.dialect.supports_limit_all && self.match_(TokenType::ALL) {
                expression = Some(self.ast.var(Name::Str("ALL"))?);
            } else {
                // Parsing LIMIT x% as a modulo operator would be ambiguous here
                expression = self.parse_term(false)?;
            }
            let limit_options = self.parse_limit_options()?;

            let mut offset = None;
            if self.match_(TokenType::COMMA) {
                if top {
                    let prev = self.prev().clone();
                    self.raise_at("Unexpected comma after TOP", Some(&prev))?;
                } else {
                    offset = expression;
                    expression = self.parse_term(true)?;
                }
            }

            let limit_by = self.parse_limit_by()?;
            let id = self.ast.create(
                Kind::Limit,
                [
                    ("this", this.into()),
                    ("expression", expression.into()),
                    ("offset", offset.into()),
                    ("limit_options", limit_options.into()),
                    ("expressions", limit_by.into()),
                ],
            );
            let limit = self.finish(id, comments)?;
            if top {
                self.ast[limit].meta.insert("top".into(), true);
            }
            return Ok(Some(limit));
        }

        if self.match_(TokenType::FETCH) {
            let direction = if self.match_any(&[TokenType::FIRST, TokenType::NEXT]) {
                self.prev_upper()
            } else {
                "FIRST".to_owned()
            };
            let count = if self.peek_texts(&["ROW", "ROWS"]) {
                None
            } else {
                let tokens = self.flags.fetch_tokens;
                self.parse_field(false, Some(tokens), false)?
            };
            let limit_options = self.parse_limit_options()?;
            return self
                .expression(
                    Kind::Fetch,
                    [
                        ("direction", direction.into()),
                        ("count", count.into()),
                        ("limit_options", limit_options.into()),
                    ],
                )
                .map(Some);
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_limit_by
    pub fn parse_limit_by(&mut self) -> Res<Option<Vec<NodeId>>> {
        if !self.match_text_seq(&["BY"]) {
            return Ok(None);
        }
        self.parse_csv(|parser| parser.parse_bitwise()).map(Some)
    }

    // py: parser.py::Parser._parse_offset
    pub fn parse_offset_base(&mut self, this: Option<NodeId>) -> Res {
        if !self.match_(TokenType::OFFSET) {
            return Ok(this);
        }
        let count = self.parse_term(true)?;
        self.match_texts(&["ROW", "ROWS"]);
        let limit_by = self.parse_limit_by()?;
        self.expression(
            Kind::Offset,
            [
                ("this", this.into()),
                ("expression", count.into()),
                ("expressions", limit_by.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._can_parse_limit_or_offset
    pub fn can_parse_limit_or_offset(&mut self) -> Res<bool> {
        if !self
            .flags
            .ambiguous_alias_tokens
            .contains(&self.curr_type())
        {
            return Ok(false);
        }
        let index = self.index;
        let mut result = self
            .try_parse(true, Option::is_some, |parser| {
                parser.parse_limit(None, false, false)
            })?
            .is_some();
        if !result {
            result = self
                .try_parse(true, Option::is_some, |parser| parser.parse_offset(None))?
                .is_some();
        }
        self.retreat(index);
        // MATCH_CONDITION (...) is a special construct that should not be consumed by limit/offset
        if self.next_type() == TokenType::MATCH_CONDITION {
            result = false;
        }
        Ok(result)
    }

    // py: parser.py::Parser._can_parse_named_window
    pub fn can_parse_named_window(&self) -> bool {
        self.curr_type() == TokenType::WINDOW
            && self
                .tokens
                .get(self.index as usize + 1)
                .is_some_and(|name| self.flags.id_var_tokens.contains(name.token_type))
            && self.token(self.index + 2).token_type == TokenType::ALIAS
            && self.token(self.index + 3).token_type == TokenType::L_PAREN
    }

    // py: parser.py::Parser._can_parse_insert
    pub fn can_parse_insert(&self) -> bool {
        self.curr_type() == TokenType::INSERT
            && matches!(self.next_type(), TokenType::INTO | TokenType::OVERWRITE)
    }

    // py: parser.py::Parser._parse_locks
    pub fn parse_locks(&mut self) -> Res<Vec<NodeId>> {
        let mut locks = Vec::new();
        loop {
            let (update, key) = if self.match_text_seq(&["FOR", "UPDATE"]) {
                (true, None)
            } else if self.match_text_seq(&["FOR", "SHARE"])
                || self.match_text_seq(&["LOCK", "IN", "SHARE", "MODE"])
            {
                (false, None)
            } else if self.match_text_seq(&["FOR", "KEY", "SHARE"]) {
                (false, Some(true))
            } else if self.match_text_seq(&["FOR", "NO", "KEY", "UPDATE"]) {
                (true, Some(true))
            } else {
                break;
            };

            let mut expressions = None;
            if self.match_text_seq(&["OF"]) {
                expressions = Some(self.parse_csv(|parser| {
                    parser.parse_table(TableArgs {
                        schema: true,
                        ..Default::default()
                    })
                })?);
            }

            let wait = if self.match_text_seq(&["NOWAIT"]) {
                Value::from(true)
            } else if self.match_text_seq(&["WAIT"]) {
                self.parse_primary()?.into()
            } else if self.match_text_seq(&["SKIP", "LOCKED"]) {
                Value::from(false)
            } else {
                Value::None
            };

            locks.push(self.expression(
                Kind::Lock,
                [
                    ("update", update.into()),
                    ("expressions", expressions.into()),
                    ("wait", wait),
                    ("key", key.into()),
                ],
            )?);
        }
        Ok(locks)
    }

    // py: parser.py::Parser._parse_window_clause
    pub fn parse_window_clause(&mut self) -> Res<Option<Vec<NodeId>>> {
        if !self.match_(TokenType::WINDOW) {
            return Ok(None);
        }
        self.parse_csv(|parser| parser.parse_named_window())
            .map(Some)
    }
}
