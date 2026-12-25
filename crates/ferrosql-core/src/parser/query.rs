//! FROM, joins, tables and the query modifiers.

use super::statement::SelectArgs;
use super::{Parser, ParserOptions, Res};
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::NormalizationStrategy;
use crate::dialects::helpers;
use crate::dialects::{Dialect, Entry, ParserClass, TokenSet};
use crate::errors::{ParseError, SqlglotError};
use crate::expressions::{JoinOptions, Name, PyScalar};
use crate::generator::{Generator, GeneratorOptions};
use crate::helper::is_int;
use crate::not_ported;
use crate::optimizer::py_values::Number;
use crate::parsers::{Key, Table, listed, ported};
use crate::tokens::TokenType;

hooks! { query;
    parse_hint_function_call => parse_hint_function_call_base() -> Res;
    parse_connect_with_prior => parse_connect_with_prior_base() -> Res;
    match_recognize_binds_to_join => match_recognize_binds_to_join_base(join: NodeId) -> bool;
    parse_value => parse_value_base(values: bool) -> Res;
    parse_pivot_aggregation => parse_pivot_aggregation_base() -> Res;
    parse_pivot => parse_pivot_base() -> Res;
    parse_lateral => parse_lateral_base() -> Res;
    parse_partition => parse_partition_base() -> Res;
    parse_into_clause => parse_into_clause_base() -> Res;
    parse_from => parse_from_base(joins: bool, skip_from_token: bool, consume_pipe: bool) -> Res;
    parse_join_parts => parse_join_parts_base() -> (Option<crate::tokens::Token>, Option<crate::tokens::Token>, Option<crate::tokens::Token>);
    parse_join => parse_join_base(skip_join_token: bool, parse_bracket: bool, alias_tokens: Option<TokenSet>) -> Res;
    parse_table_part => parse_table_part_base(schema: bool) -> Res;
    parse_table_parts_fast => parse_table_parts_fast_base(allow_keywords: bool) -> Res;
    parse_table_parts => parse_table_parts_base(schema: bool, is_db_reference: bool, wildcard: bool) -> Res;
    pivot_column_value_name => pivot_column_value_name_base(field: NodeId, has_prefix: bool) -> Res<String>;
    parse_table => parse_table_base(args: TableArgs) -> Res;
    parse_table_sample => parse_table_sample_base(as_modifier: bool) -> Res;
    pivot_column_names => pivot_column_names_base(aggregations: &[NodeId]) -> Res<Vec<String>>;
    parse_table_hints => parse_table_hints_base() -> Res<Option<Vec<NodeId>>>;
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
            && self.ast.child(node, "from_").is_some()
        {
            self.implicit_unnests_to_explicit(node)?;
        }
        Ok(this)
    }

    // py: parser.py::Parser._implicit_unnests_to_explicit
    fn implicit_unnests_to_explicit(&mut self, this: NodeId) -> Res<()> {
        self.reach("_implicit_unnests_to_explicit");
        let joins: Vec<NodeId> = self
            .ast
            .get(this, "joins")
            .items()
            .iter()
            .filter_map(Value::as_node)
            .collect();
        let implicit = |p: &Self, join: NodeId| {
            p.ast
                .child(join, "this")
                .filter(|&table| p.ast.is(table, Kind::Table) && !p.ast.get(join, "on").truthy())
        };
        let mut candidates = false;
        for &join in &joins {
            if let Some(table) = implicit(self, join) {
                candidates |= self.ast.parts(table)?.len() > 1;
            }
        }
        if !candidates {
            return Ok(());
        }

        let source = self
            .ast
            .child(this, "from_")
            .and_then(|from| self.ast.child(from, "this"));
        let Some(source) = source else {
            return Ok(());
        };
        let mut refs = vec![self.normalized_ref(source, source, false)];
        for join in joins {
            let Some(table) = self.ast.child(join, "this") else {
                continue;
            };
            let reference = self.normalized_ref(table, table, true);
            if implicit(self, join).is_some() {
                let parts = self.ast.parts(table)?;
                if let [first, _, ..] = parts[..]
                    && refs.contains(&self.normalized_name(first, table, true))
                {
                    let column = self.ast.table_to_column(table, true)?;
                    let unnest = self
                        .ast
                        .create(Kind::Unnest, [("expressions", vec![column].into())]);
                    // `to_column` wraps an aliased column: its alias moves to the `Unnest`
                    if let Some(alias) = self.ast.child(table, "alias")
                        && self.ast.is(alias, Kind::TableAlias)
                        && let Some(inner) = self.ast.child(column, "this")
                    {
                        self.ast.replace(column, inner);
                        let name = self.ast.child(alias, "this").map(Name::Node);
                        self.ast
                            .alias_(unnest, None, name.as_slice().into(), None, false)?;
                    }
                    self.ast.replace(table, unnest);
                }
            }
            refs.push(reference);
        }
        Ok(())
    }

    /// `_norm(table.copy()).alias_or_name`, where `parent` is the table itself.
    fn normalized_ref(&self, node: NodeId, parent: NodeId, maybe_column: bool) -> String {
        let alias = self.ast.child(node, "alias");
        let identifier = match alias {
            Some(alias) => self.ast.child(alias, "this"),
            None => self.ast.child(node, "this"),
        };
        match identifier {
            // An alias sits below `TableAlias`, which is not a table
            Some(identifier) if alias.is_some() => {
                self.normalized_name(identifier, identifier, maybe_column)
            }
            Some(identifier) => self.normalized_name(identifier, parent, maybe_column),
            None => self.ast.alias_or_name(node).to_owned(),
        }
    }

    /// The name `normalize_identifiers` would give an identifier under `parent`.
    // py: dialects/dialect.py::Dialect.normalize_identifier
    fn normalized_name(&self, identifier: NodeId, parent: NodeId, maybe_column: bool) -> String {
        let name = self.ast.name(identifier);
        if !self.ast.is(identifier, Kind::Identifier) {
            return name.to_owned();
        }
        let strategy = self.dialect.normalization_strategy;
        let unchanged = match strategy {
            NormalizationStrategy::CaseSensitive => true,
            NormalizationStrategy::CaseInsensitiveExceptTables => {
                let meta = |id: NodeId, key: &str| self.ast[id].meta.get(key).truthy();
                (self.ast.is(parent, Kind::Table)
                    && self.ast.get(parent, "db").truthy()
                    && (meta(parent, "quoted_table") || !maybe_column))
                    || meta(identifier, "is_table")
            }
            NormalizationStrategy::CaseInsensitive
            | NormalizationStrategy::CaseInsensitiveUppercase => false,
            _ => self.ast.get(identifier, "quoted").truthy(),
        };
        let ascii = self.dialect.ascii_only_normalization;
        match (unchanged, strategy, ascii) {
            (true, ..) => name.to_owned(),
            (
                false,
                NormalizationStrategy::Uppercase | NormalizationStrategy::CaseInsensitiveUppercase,
                true,
            ) => name.to_ascii_uppercase(),
            (
                false,
                NormalizationStrategy::Uppercase | NormalizationStrategy::CaseInsensitiveUppercase,
                false,
            ) => name.to_uppercase(),
            (false, _, true) => name.to_ascii_lowercase(),
            (false, _, false) => name.to_lowercase(),
        }
    }

    /// `QUERY_MODIFIER_PARSERS[token_type](self)`: the argument name and its value.
    fn parse_query_modifier(&mut self, token_type: TokenType) -> Res<(&'static str, Value)> {
        let key = Key::Token(token_type);
        let entry = self
            .class
            .entry(|flags| flags.query_modifier_parsers, &token_type);
        let parse = ported(entry, Table::QueryModifier, key, |port| {
            (port.modifier)(token_type)
        })?;
        parse(self)
    }

    // py: parser.py::Parser._parse_hint
    pub fn parse_hint(&mut self) -> Res {
        self.reach("_parse_hint");
        if !self.match_(TokenType::HINT) || self.prev_comments.is_empty() {
            return Ok(None);
        }
        let comment = self.prev_comments[0].clone();
        let tokens = self.dialect.tokenize(&comment)?;
        let parser = Parser::new(self.dialect.clone(), ParserOptions::default())?;
        let (ast, parsed) = parser.parse_into(Kind::Hint, tokens, &comment)?;
        match parsed.first().copied().flatten() {
            Some(hint) => Ok(Some(self.ast.copy_from(&ast, hint))),
            None => Err(SqlglotError::Parse(ParseError {
                message: format!("No expression was parsed from '{comment}'"),
                errors: Vec::new(),
            })),
        }
    }

    // py: parser.py::Parser._parse_hint_body
    pub fn parse_hint_body(&mut self) -> Res {
        self.reach("_parse_hint_body");
        let start = self.index;
        let mut hints = Vec::new();
        let mut fallback = false;
        loop {
            let parsed = self.parse_csv(|parser| match parser.parse_hint_function_call()? {
                Some(hint) => Ok(Some(hint)),
                None => parser.parse_var(false, None, true),
            });
            match parsed {
                Ok(parsed) if parsed.is_empty() => break,
                Ok(parsed) => hints.extend(parsed),
                Err(SqlglotError::Parse(_)) => {
                    fallback = true;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        if fallback || self.has_curr() {
            self.retreat(start);
            return self.parse_hint_fallback_to_string();
        }
        self.expression(Kind::Hint, [("expressions", hints.into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_hint_function_call
    pub(crate) fn parse_hint_function_call_base(&mut self) -> Res {
        self.reach("_parse_hint_function_call");
        self.parse_function_default()
    }

    // py: parser.py::Parser._parse_hint_fallback_to_string
    fn parse_hint_fallback_to_string(&mut self) -> Res {
        let start = self.curr().clone();
        while self.has_curr() {
            self.advance();
        }
        let end = self.token(self.index - 1).clone();
        let text = self.find_sql(&start, &end);
        let text = Value::from(vec![Value::from(text)]);
        Ok(Some(self.ast.create(Kind::Hint, [("expressions", text)])))
    }

    // py: parser.py::Parser._parse_into
    pub fn parse_into_clause_base(&mut self) -> Res {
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
            if self.flags.match_recognize_applies_to_joins {
                this = self.match_recognize_joins(this, join)?;
            }
        }
        Ok(this)
    }

    // py: parser.py::Parser._match_recognize_binds_to_join
    pub(crate) fn match_recognize_binds_to_join_base(&mut self, join: NodeId) -> bool {
        self.reach("_match_recognize_binds_to_join");
        JOIN_QUALIFIERS
            .iter()
            .any(|key| self.ast.get(join, key).truthy())
    }

    // py: parser.py::Parser._match_recognize_joins
    fn match_recognize_joins(&mut self, this: NodeId, join: NodeId) -> Res<NodeId> {
        let mut matched = None;
        if let Some(inner) = self.ast.child(join, "this")
            && self.ast.is(inner, Kind::MatchRecognize)
            && self.match_recognize_binds_to_join(join)
        {
            matched = Some(inner);
            let relation = self.ast.get(inner, "this").clone();
            self.ast.set(join, "this", relation);
        } else if self.curr_type() != TokenType::MATCH_RECOGNIZE {
            return Ok(this);
        }

        let joins = helpers::nodes(&self.ast, this, "joins");
        let mut start = joins.len();
        while start > 0
            && JOIN_QUALIFIERS
                .iter()
                .any(|key| self.ast.get(joins[start - 1], key).truthy())
        {
            start -= 1;
        }

        let parent = match start {
            0 => self.ast.child(this, "from_"),
            _ => Some(joins[start - 1]),
        };
        let mut relation = this;
        if let Some(parent) = parent
            && let Some(inner) = self.ast.child(parent, "this")
        {
            relation = inner;
            let kept = match start {
                0 => Value::None,
                _ => Value::from(joins[..start].to_vec()),
            };
            self.ast.set(this, "joins", kept);
            for &joined in &joins[start..] {
                relation = self.append_table_join(relation, joined);
            }
        }

        let matched = match matched {
            Some(matched) => {
                self.ast.set(matched, "this", relation);
                matched
            }
            None => self.parse_match_recognize(relation)?,
        };
        match parent {
            Some(parent) => {
                self.ast.set(parent, "this", matched);
                Ok(this)
            }
            None => Ok(matched),
        }
    }

    // py: parser.py::Parser._parse_match_recognize
    pub fn parse_match_recognize(&mut self, this: NodeId) -> Res<NodeId> {
        self.reach("_parse_match_recognize");
        if !self.match_(TokenType::MATCH_RECOGNIZE) {
            return Ok(this);
        }
        self.match_l_paren(None)?;
        let partition = self.parse_partition_by()?;
        let order = self.parse_order(None, false, true)?;

        let measures = match self.match_text_seq(&["MEASURES"]) {
            true => Some(self.parse_csv(Self::parse_match_recognize_measure)?),
            false => None,
        };

        let rows = if self.match_text_seq(&["ONE", "ROW", "PER", "MATCH"]) {
            Some("ONE ROW PER MATCH".to_owned())
        } else if self.match_text_seq(&["ALL", "ROWS", "PER", "MATCH"]) {
            let suffix = if self.match_text_seq(&["SHOW", "EMPTY", "MATCHES"]) {
                " SHOW EMPTY MATCHES"
            } else if self.match_text_seq(&["OMIT", "EMPTY", "MATCHES"]) {
                " OMIT EMPTY MATCHES"
            } else if self.match_text_seq(&["WITH", "UNMATCHED", "ROWS"]) {
                " WITH UNMATCHED ROWS"
            } else {
                ""
            };
            Some(format!("ALL ROWS PER MATCH{suffix}"))
        } else {
            None
        };
        let rows = self.optional_var(rows)?;

        let after = match self.match_text_seq(&["AFTER", "MATCH", "SKIP"]) {
            true => Some(self.parse_match_recognize_after()?),
            false => None,
        };
        let after = self.optional_var(after)?;

        let pattern = match self.match_text_seq(&["PATTERN"]) {
            true => Some(self.parse_match_recognize_pattern()?),
            false => None,
        };
        let pattern = self.optional_var(pattern)?;

        let subset = match self.match_text_seq(&["SUBSET"]) {
            true => Some(self.parse_csv(Self::parse_match_recognize_subset)?),
            false => None,
        };
        let define = match self.match_text_seq(&["DEFINE"]) {
            true => Some(self.parse_csv(Self::parse_name_as_expression)?),
            false => None,
        };
        self.match_r_paren(None)?;

        let alias = self.parse_table_alias(None)?;
        let sample = self.parse_table_sample(false)?;
        self.expression(
            Kind::MatchRecognize,
            [
                ("this", this.into()),
                ("partition_by", partition.into()),
                ("order", order.into()),
                ("measures", measures.into()),
                ("rows", rows.into()),
                ("after", after.into()),
                ("pattern", pattern.into()),
                ("subset", subset.into()),
                ("define", define.into()),
                ("alias", alias.into()),
                ("sample", sample.into()),
            ],
        )
    }

    fn optional_var(&mut self, text: Option<String>) -> Res {
        Ok(match text {
            Some(text) => Some(self.ast.var(Name::Str(&text))?),
            None => None,
        })
    }

    fn parse_match_recognize_after(&mut self) -> Res<String> {
        let text = "AFTER MATCH SKIP";
        if self.match_text_seq(&["PAST", "LAST", "ROW"]) {
            return Ok(format!("{text} PAST LAST ROW"));
        }
        if self.match_text_seq(&["TO", "NEXT", "ROW"]) {
            return Ok(format!("{text} TO NEXT ROW"));
        }
        if !self.match_text_seq(&["TO", "FIRST"]) && !self.match_text_seq(&["TO", "LAST"]) {
            return Ok(text.to_owned());
        }
        let direction = self.prev_upper();
        let variable = self.advance_any(false).then(|| self.prev_text());
        if variable.is_none() {
            self.raise_error(&format!(
                "Expecting pattern variable after AFTER MATCH SKIP TO {direction}"
            ))?;
        }
        let variable = variable.unwrap_or_default();
        Ok(format!("{text} TO {direction} {variable}"))
    }

    /// The text between the parentheses of `PATTERN (...)`.
    fn parse_match_recognize_pattern(&mut self) -> Res<String> {
        self.match_l_paren(None)?;
        if !self.has_curr() {
            self.raise_error("Expecting )")?;
        }
        let mut paren = 1;
        let start = self.curr().clone();
        let mut end = self.prev().clone();
        while self.has_curr() && paren > 0 {
            match self.curr_type() {
                TokenType::L_PAREN => paren += 1,
                TokenType::R_PAREN => paren -= 1,
                _ => {}
            }
            end = self.prev().clone();
            self.advance();
        }
        if paren > 0 {
            self.raise_error("Expecting )")?;
        }
        Ok(self.find_sql(&start, &end))
    }

    // py: parser.py::Parser._parse_match_recognize_measure
    fn parse_match_recognize_measure(&mut self) -> Res {
        let frame = match self.match_texts(&["FINAL", "RUNNING"]) {
            true => Value::from(self.prev_upper()),
            false => false.into(),
        };
        let this = self.parse_expression()?;
        self.expression(
            Kind::MatchRecognizeMeasure,
            [("window_frame", frame), ("this", this.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_match_recognize_subset
    fn parse_match_recognize_subset(&mut self) -> Res {
        let this = self.parse_id_var_default()?;
        self.match_(TokenType::EQ);
        let columns = self.parse_wrapped_id_vars(false)?;
        let tuple = self.expression(Kind::Tuple, [("expressions", columns.into())])?;
        self.expression(
            Kind::EQ,
            [("this", this.into()), ("expression", tuple.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_name_as_expression
    pub fn parse_name_as_expression(&mut self) -> Res {
        self.reach("_parse_name_as_expression");
        let this = self.parse_id_var(true, None)?;
        if !self.match_(TokenType::ALIAS) {
            return Ok(this);
        }
        let value = self.parse_disjunction()?;
        self.expression(
            Kind::Alias,
            [("alias", this.into()), ("this", value.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_table_hints
    pub fn parse_table_hints_base(&mut self) -> Res<Option<Vec<NodeId>>> {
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
    pub fn parse_table_parts_fast_base(&mut self, allow_keywords: bool) -> Res {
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
            let column = self.ast.table_to_column(this, false)?;
            let index = self.parse_id_var_default()?;
            return self
                .expression(
                    Kind::AtIndex,
                    [("this", column.into()), ("expression", index.into())],
                )
                .map(Some);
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
        let information = self.parse_var(true, None, false)?;
        self.match_r_paren(None)?;
        let at_before = self.parse_historical_data()?;
        let end = self.parse_historical_data()?;
        let args = [
            ("information", information.into()),
            ("at_before", at_before.into()),
            ("end", end.into()),
        ];
        self.expression(Kind::Changes, args).map(Some)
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
    pub fn parse_partition_base(&mut self) -> Res {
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
    pub fn parse_value_base(&mut self, _values: bool) -> Res {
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
    pub fn parse_table_sample_base(&mut self, as_modifier: bool) -> Res {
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
        let mut pivots = Vec::new();
        while matches!(self.curr_type(), TokenType::PIVOT | TokenType::UNPIVOT) {
            let Some(pivot) = self.parse_pivot()? else {
                break;
            };
            pivots.push(pivot);
        }
        Ok((!pivots.is_empty()).then_some(pivots))
    }

    // py: parser.py::Parser._parse_pivot_in
    fn parse_pivot_in(&mut self) -> Res {
        self.reach("_parse_pivot_in");
        let value = self.parse_column()?;
        if !self.match_(TokenType::IN) {
            self.raise_error("Expecting IN")?;
        }
        if !self.match_(TokenType::L_PAREN) {
            let field = self.parse_id_var_default()?;
            return self
                .expression(Kind::In, [("this", value.into()), ("field", field.into())])
                .map(Some);
        }
        let expressions = if self.match_(TokenType::ANY) {
            let order = self.parse_order(None, false, true)?;
            let any = self.expression(Kind::PivotAny, [("this", order.into())])?;
            vec![any]
        } else {
            self.parse_csv(Self::parse_pivot_value)?
        };
        self.match_r_paren(None)?;
        self.expression(
            Kind::In,
            [("this", value.into()), ("expressions", expressions.into())],
        )
        .map(Some)
    }

    /// `_parse_aliased_expression` of `_parse_pivot_in`.
    fn parse_pivot_value(&mut self) -> Res {
        let this = self.parse_select_or_expression(false)?;
        self.match_(TokenType::ALIAS);
        let Some(mut alias) = self.parse_bitwise()? else {
            return Ok(this);
        };
        if self.ast.is(alias, Kind::Column)
            && self.ast.text(alias, "db").is_empty()
            && let Some(name) = self.ast.child(alias, "this")
        {
            alias = name;
        }
        self.expression(
            Kind::PivotAlias,
            [("this", this.into()), ("alias", alias.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_pivot_aggregation
    pub fn parse_pivot_aggregation_base(&mut self) -> Res {
        self.reach("_parse_pivot_aggregation");
        let Some(function) = self.parse_function_default()? else {
            if self.prev_type() == TokenType::COMMA {
                return Ok(None);
            }
            self.raise_error("Expecting an aggregation function in PIVOT")?;
            return self.parse_alias(None, false);
        };
        self.parse_alias(Some(function), false)
    }

    // py: parser.py::Parser._parse_pivot
    pub fn parse_pivot_base(&mut self) -> Res {
        self.reach("_parse_pivot");
        let index = self.index;
        let mut include_nulls = None;
        let unpivot = if self.match_(TokenType::PIVOT) {
            false
        } else if self.match_(TokenType::UNPIVOT) {
            if self.match_text_seq(&["INCLUDE", "NULLS"]) {
                include_nulls = Some(true);
            } else if self.match_text_seq(&["EXCLUDE", "NULLS"]) {
                include_nulls = Some(false);
            }
            true
        } else {
            return Ok(None);
        };

        if !self.match_(TokenType::L_PAREN) {
            self.retreat(index);
            return Ok(None);
        }
        let expressions = if unpivot {
            self.parse_csv(Self::parse_column)?
        } else {
            self.parse_csv(Self::parse_pivot_aggregation)?
        };
        if expressions.is_empty() {
            self.raise_error("Failed to parse PIVOT's aggregation list")?;
        }
        if !self.match_(TokenType::FOR) {
            self.raise_error("Expecting FOR")?;
        }

        let mut fields = Vec::new();
        while let Some(field) = self.try_parse(false, Option::is_some, Self::parse_pivot_in)? {
            fields.push(field);
        }

        let default_on_null = match self.match_text_seq(&["DEFAULT", "ON", "NULL"]) {
            true => Value::from(self.parse_wrapped(false, Self::parse_bitwise)?),
            false => false.into(),
        };
        let group = self.parse_group()?;
        self.match_r_paren(None)?;

        let pivot = self.expression(
            Kind::Pivot,
            [
                ("expressions", expressions.clone().into()),
                ("fields", fields.clone().into()),
                ("unpivot", unpivot.into()),
                ("include_nulls", include_nulls.into()),
                ("default_on_null", default_on_null),
                ("group", group.into()),
            ],
        )?;

        if unpivot {
            let targets: Vec<NodeId> = expressions
                .iter()
                .map(|&e| self.unpivot_target(e))
                .collect();
            self.ast.set(pivot, "expressions", targets);
            for &field in &fields {
                if self.ast.is(field, Kind::In)
                    && let Some(this) = self.ast.child(field, "this")
                {
                    let target = self.unpivot_target(this);
                    self.ast.set(field, "this", target);
                }
            }
            let first = self.flags.unpivot_value_columns_first;
            self.ast.set(pivot, "value_columns_first", first);
        }

        if !matches!(self.curr_type(), TokenType::PIVOT | TokenType::UNPIVOT) {
            let alias = self.parse_table_alias(None)?;
            self.ast.set(pivot, "alias", alias);
        }

        if !unpivot {
            self.set_pivot_columns(pivot, &expressions, &fields)?;
        }
        Ok(Some(pivot))
    }

    // py: parser.py::Parser._pivot_column_names
    pub fn pivot_column_names_base(&mut self, aggregations: &[NodeId]) -> Res<Vec<String>> {
        self.reach("_pivot_column_names");
        Ok(aggregations
            .iter()
            .map(|&agg| self.ast.alias(agg).to_owned())
            .filter(|alias| !alias.is_empty())
            .collect())
    }

    /// The output column names of a `PIVOT`: every combination of the `IN` values and aliases.
    fn set_pivot_columns(
        &mut self,
        pivot: NodeId,
        aggregations: &[NodeId],
        fields: &[NodeId],
    ) -> Res<()> {
        let names = self.pivot_column_names(aggregations)?;
        let prefixed = !names.is_empty() && self.flags.prefixed_pivot_columns;

        let mut all_fields = Vec::new();
        for &field in fields {
            let values: Vec<NodeId> = self
                .ast
                .expressions(field)
                .iter()
                .filter_map(Value::as_node)
                .collect();
            if values
                .first()
                .is_some_and(|&value| self.ast.is(value, Kind::PivotAny))
            {
                continue;
            }
            let mut column = Vec::with_capacity(values.len());
            for value in values {
                column.push(self.pivot_column_value_name(value, prefixed)?);
            }
            all_fields.push(column);
        }

        let mut columns = Vec::new();
        if !all_fields.is_empty() {
            if !names.is_empty() {
                all_fields.push(names);
            }
            let mut product: Vec<Vec<String>> = vec![Vec::new()];
            for field in &all_fields {
                product = product
                    .iter()
                    .flat_map(|prefix| {
                        field.iter().map(move |value| {
                            let mut parts = prefix.clone();
                            parts.push(value.clone());
                            parts
                        })
                    })
                    .collect();
            }
            for mut parts in product {
                if prefixed {
                    parts.rotate_right(1);
                }
                columns.push(self.ast.identifier(&parts.join("_"), None));
            }
        }
        self.ast.set(pivot, "columns", columns);
        let flags = self.flags;
        self.ast.set(
            pivot,
            "identify_pivot_strings",
            flags.identify_pivot_strings,
        );
        self.ast.set(
            pivot,
            "prefixed_pivot_columns",
            flags.prefixed_pivot_columns,
        );
        self.ast
            .set(pivot, "pivot_column_naming", flags.pivot_column_naming);
        Ok(())
    }

    // py: parser.py::Parser._pivot_column_value_name
    pub fn pivot_column_value_name_base(&mut self, field: NodeId, _: bool) -> Res<String> {
        self.reach("_pivot_column_value_name");
        if !self.flags.identify_pivot_strings || self.ast.is(field, Kind::PivotAlias) {
            return Ok(self.ast.alias_or_name(field).to_owned());
        }
        let mut ast = Ast::new();
        let root = ast.copy_from(&self.ast, field);
        let dialect = Dialect::get_or_raise("")?;
        Generator::new(dialect, GeneratorOptions::default(), ast)?.generate(root)
    }

    // py: parser.py::_unpivot_target
    fn unpivot_target(&mut self, node: NodeId) -> NodeId {
        if self.ast.is(node, Kind::Column) && self.ast.text(node, "table").is_empty() {
            return self.ast.child(node, "this").unwrap_or(node);
        }
        if self.ast.is(node, Kind::Tuple) {
            let items: Vec<NodeId> = self
                .ast
                .expressions(node)
                .iter()
                .filter_map(Value::as_node)
                .collect();
            let targets: Vec<NodeId> = items.into_iter().map(|e| self.unpivot_target(e)).collect();
            self.ast.set(node, "expressions", targets);
        }
        node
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
            if self.flags.query_modifier_tokens.contains(self.curr_type()) {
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

    // py: parser.py::Parser._parse_connect_with_prior
    pub(crate) fn parse_connect_with_prior_base(&mut self) -> Res {
        self.reach("_parse_connect_with_prior");
        let previous = std::mem::replace(&mut self.prior_is_function, true);
        let connect = self.parse_disjunction();
        self.prior_is_function = previous;
        connect
    }

    // py: parser.py::Parser._parse_connect
    pub fn parse_connect(&mut self, skip_start_token: bool) -> Res {
        self.reach("_parse_connect");
        let mut start = None;
        if !skip_start_token {
            if !self.match_text_seq(&["START", "WITH"]) {
                return Ok(None);
            }
            start = self.parse_disjunction()?;
        }
        self.match_(TokenType::CONNECT_BY);
        let nocycle = self.match_text_seq(&["NOCYCLE"]);
        let connect = self.parse_connect_with_prior()?;
        if start.is_none() && self.match_text_seq(&["START", "WITH"]) {
            start = self.parse_disjunction()?;
        }
        self.expression(
            Kind::Connect,
            [
                ("start", start.into()),
                ("connect", connect.into()),
                ("nocycle", nocycle.into()),
            ],
        )
        .map(Some)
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

    // py: parser.py::Parser._parse_cluster
    pub fn parse_cluster(&mut self) -> Res {
        self.match_(TokenType::CLUSTER_BY);
        let expressions = self.parse_csv(|parser| parser.parse_column())?;
        self.expression(Kind::Cluster, [("expressions", expressions.into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_comprehension
    pub fn parse_comprehension(&mut self, this: Option<NodeId>) -> Res {
        let index = self.index;
        let expression = self.parse_id_var_default()?;
        let position = match self.match_(TokenType::COMMA) {
            true => self.parse_id_var_default()?,
            false => None,
        };
        if !self.match_(TokenType::IN) {
            self.retreat(index - 1);
            return Ok(None);
        }
        let iterator = self.parse_column()?;
        let condition = match self.match_text_seq(&["IF"]) {
            true => self.parse_disjunction()?,
            false => None,
        };
        self.expression(
            Kind::Comprehension,
            [
                ("this", this.into()),
                ("expression", expression.into()),
                ("position", position.into()),
                ("iterator", iterator.into()),
                ("condition", condition.into()),
            ],
        )
        .map(Some)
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
        let this = self.parse_disjunction()?;
        self.parse_ordered_with(this)
    }

    /// `_parse_ordered(parse_method)` once `parse_method` has run.
    pub(crate) fn parse_ordered_with(&mut self, this: Option<NodeId>) -> Res {
        let Some(this) = this else {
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
        self.reach("_parse_with_fill");
        if !self.match_text_seq(&["WITH", "FILL"]) {
            return Ok(None);
        }
        let from = match self.match_(TokenType::FROM) {
            true => Value::from(self.parse_bitwise()?),
            false => false.into(),
        };
        let to = match self.match_text_seq(&["TO"]) {
            true => Value::from(self.parse_bitwise()?),
            false => false.into(),
        };
        let step = match self.match_text_seq(&["STEP"]) {
            true => Value::from(self.parse_bitwise()?),
            false => false.into(),
        };
        let interpolate = match self.match_text_seq(&["INTERPOLATE"]) {
            true => Some(self.parse_wrapped_csv(false, Self::parse_name_as_expression)?),
            false => None,
        };
        self.expression(
            Kind::WithFill,
            [
                ("from_", from),
                ("to", to),
                ("step", step),
                ("interpolate", interpolate.into()),
            ],
        )
        .map(Some)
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

/// The pipe syntax operators.
impl Parser {
    // py: parser.py::Parser._build_pipe_cte
    fn build_pipe_cte(
        &mut self,
        query: NodeId,
        expressions: &[NodeId],
        alias_cte: Option<NodeId>,
    ) -> Res<NodeId> {
        self.reach("_build_pipe_cte");
        // A name becomes a `Table` in `FROM`; a given `TableAlias` is used as it is
        let (alias, source) = match alias_cte {
            Some(alias) => (alias, self.ast.copy(alias)),
            None => {
                self.pipe_cte_counter += 1;
                let name = format!("__tmp{}", self.pipe_cte_counter);
                let this = self.ast.identifier(&name, None);
                let alias = self.ast.create(Kind::TableAlias, [("this", this.into())]);
                let this = self.ast.identifier(&name, None);
                (alias, self.ast.create(Kind::Table, [("this", this.into())]))
            }
        };
        let ctes = self.ast.child(query, "with_");
        if let Some(ctes) = ctes {
            self.ast.pop(ctes);
        }
        let select = self.ast.select(expressions, false)?;
        let select = self.ast.from_(select, source, false);
        if let Some(ctes) = ctes {
            self.ast.set(select, "with_", ctes);
        }
        Ok(self
            .ast
            .with_(select, alias, query, [None; 3], true, false)?)
    }

    fn pipe_cte_of_all(&mut self, query: NodeId) -> Res<NodeId> {
        let star = self.ast.create(Kind::Star, []);
        self.build_pipe_cte(query, &[star], None)
    }

    // py: parser.py::Parser._parse_pipe_syntax_select
    fn parse_pipe_syntax_select(&mut self, query: NodeId) -> Res<NodeId> {
        let select = self.parse_select(SelectArgs {
            consume_pipe: false,
            ..Default::default()
        })?;
        let Some(select) = select else {
            return Ok(query);
        };
        let projections = self.projections(select);
        let query = self.ast.query_select(query, &projections, false, true)?;
        self.pipe_cte_of_all(query)
    }

    fn projections(&self, id: NodeId) -> Vec<NodeId> {
        self.ast
            .expressions(id)
            .iter()
            .filter_map(Value::as_node)
            .collect()
    }

    /// `str(limit.expression.to_py())` of a numeric count.
    fn count_of(&self, clause: NodeId) -> Res<String> {
        let count = self.ast.child(clause, "expression");
        // A column, as in `LIMIT after`, raises in `to_py`; `str()` of a bare one is its name
        if let Some(column) = count
            && self.ast.is(column, Kind::Column)
            && self.ast.child(column, "table").is_none()
        {
            return Err(SqlglotError::Value(format!(
                "{} cannot be converted to a Python object.",
                self.ast.name(column)
            )));
        }
        match count.map(|count| self.ast.to_py(count)) {
            Some(Ok(PyScalar::Int(text) | PyScalar::Decimal(text))) => Ok(text),
            Some(Ok(PyScalar::Bool(value))) => Ok(u8::from(value).to_string()),
            _ => Err(not_ported(
                "parser.py::Parser._parse_pipe_syntax_limit (to_py)",
            )),
        }
    }

    // py: parser.py::Parser._parse_pipe_syntax_limit
    fn parse_pipe_syntax_limit(&mut self, query: NodeId) -> Res<NodeId> {
        let limit = self.parse_limit(None, false, false)?;
        let offset = self.parse_offset(None)?;
        if let Some(limit) = limit
            && self.ast.is(limit, Kind::Limit)
        {
            let current = self.ast.child(query, "limit").unwrap_or(limit);
            let current_all = self.ast.is(current, Kind::Limit) && self.ast.is_limit_all(current);
            let replace = if self.ast.is_limit_all(limit) {
                current_all
            } else {
                current_all || at_least(&self.count_of(current)?, &self.count_of(limit)?)?
            };
            if replace {
                self.ast.limit(query, limit, false);
            }
        }
        if let Some(offset) = offset {
            let current = match self.ast.child(query, "offset") {
                Some(current) => self.count_of(current)?,
                None => "0".to_owned(),
            };
            let total = count_sum(&current, &self.count_of(offset)?, false)?;
            let total = self.ast.number(&total);
            self.ast.offset(query, total, false);
        }
        Ok(query)
    }

    // py: parser.py::Parser._parse_pipe_syntax_aggregate_fields
    fn parse_pipe_syntax_aggregate_fields(&mut self) -> Res {
        let this = self.parse_disjunction()?;
        if self.peek_text_seq(&["GROUP", "AND"]) {
            return Ok(this);
        }
        let this = self.parse_alias(this, false)?;
        if matches!(self.curr_type(), TokenType::ASC | TokenType::DESC) {
            return self.parse_ordered_with(this);
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_pipe_syntax_aggregate_group_order_by
    fn parse_pipe_syntax_group_order_by(
        &mut self,
        query: NodeId,
        group_by_exists: bool,
    ) -> Res<NodeId> {
        let elements = self.parse_csv(Self::parse_pipe_syntax_aggregate_fields)?;
        let (mut fields, mut orders) = (Vec::new(), Vec::new());
        for element in elements {
            let mut this = element;
            if self.ast.is(element, Kind::Ordered) {
                this = self.ast.child(element, "this").unwrap_or(element);
                if self.ast.is(this, Kind::Alias)
                    && let Some(alias) = self.ast.child(this, "alias")
                {
                    self.ast.set(element, "this", alias);
                }
                orders.push(element);
            }
            fields.push(this);
        }
        if group_by_exists {
            let mut projections = fields.clone();
            projections.extend(self.projections(query));
            let query = self.ast.query_select(query, &projections, false, false)?;
            let keys: Vec<NodeId> = fields
                .iter()
                .map(|&field| self.ast.child(field, "alias").unwrap_or(field))
                .collect();
            self.ast.group_by(query, Kind::Group, &keys, true, false)?;
        } else {
            self.ast.query_select(query, &fields, false, false)?;
        }
        if orders.is_empty() {
            return Ok(query);
        }
        Ok(self.ast.order_by(query, &orders, false, false)?)
    }

    // py: parser.py::Parser._parse_pipe_syntax_aggregate
    fn parse_pipe_syntax_aggregate(&mut self, query: NodeId) -> Res<NodeId> {
        self.match_text_seq(&["AGGREGATE"]);
        let mut query = self.parse_pipe_syntax_group_order_by(query, false)?;
        if self.match_(TokenType::GROUP_BY)
            || (self.match_text_seq(&["GROUP", "AND"]) && self.match_(TokenType::ORDER_BY))
        {
            query = self.parse_pipe_syntax_group_order_by(query, true)?;
        }
        self.pipe_cte_of_all(query)
    }

    // py: parser.py::Parser._parse_pipe_syntax_set_operator
    fn parse_pipe_syntax_set_operator(&mut self, query: NodeId) -> Res {
        let Some(first) = self.parse_set_operation(Some(query), false, false)? else {
            return Ok(None);
        };
        if let Some(this) = self.ast.child(first, "this") {
            self.ast.pop(this);
        }
        let expression = self.ast.child(first, "expression");
        if let Some(expression) = expression {
            self.ast.pop(expression);
        }
        let mut operands = vec![self.unwrapped_subquery(expression)?];
        operands.extend(self.parse_csv(|parser| {
            let paren = parser.parse_paren()?;
            match paren {
                Some(paren) => parser.unwrapped_subquery(Some(paren)).map(Some),
                None => Ok(None),
            }
        })?);

        let query = self.pipe_cte_of_all(query)?;
        let ctes = self.ast.child(query, "with_");
        if let Some(ctes) = ctes {
            self.ast.pop(ctes);
        }

        let kind = self.ast[first].kind;
        let rest: Vec<(String, Value)> = self.ast[first]
            .args
            .iter()
            .map(|(key, value)| (key.to_owned(), value.clone()))
            .filter(|(key, _)| key != "this" && key != "expression")
            .collect();
        let count = operands.len();
        operands.insert(0, query);
        let distinct = self.ast.get(first, "distinct").truthy();
        let result = self.ast.set_operation(kind, &operands, distinct, false)?;
        let mut node = Some(result);
        for _ in 0..count {
            let Some(current) = node else {
                break;
            };
            for (key, value) in &rest {
                let key = kind.info().arg_types.iter().find(|(name, _)| name == key);
                if let Some(&(key, _)) = key {
                    self.ast.set(current, key, value.clone());
                }
            }
            node = self.ast.child(current, "this");
        }
        if let Some(ctes) = ctes {
            self.ast.set(result, "with_", ctes);
        }
        self.pipe_cte_of_all(result).map(Some)
    }

    /// `expr.assert_is(exp.Subquery).unnest()`.
    fn unwrapped_subquery(&mut self, node: Option<NodeId>) -> Res<NodeId> {
        let node = node.ok_or_else(|| SqlglotError::Value("missing query".to_owned()))?;
        let subquery = self.ast.assert_is(node, Kind::Subquery)?;
        Ok(self.ast.unnest(subquery))
    }

    // py: parser.py::Parser._parse_pipe_syntax_join
    fn parse_pipe_syntax_join(&mut self, query: NodeId) -> Res {
        let Some(join) = self.parse_join(false, false, None)? else {
            return Ok(None);
        };
        if self.ast.is(query, Kind::Select) {
            let options = JoinOptions::default();
            return Ok(Some(self.ast.join(query, join, options, true, false)?));
        }
        Ok(Some(query))
    }

    // py: parser.py::Parser._parse_pipe_syntax_pivot
    fn parse_pipe_syntax_pivot(&mut self, query: NodeId) -> Res<NodeId> {
        let Some(pivots) = self.parse_pivots()? else {
            return Ok(query);
        };
        if let Some(from) = self.ast.child(query, "from_")
            && let Some(table) = self.ast.child(from, "this")
        {
            self.ast.set(table, "pivots", pivots);
        }
        self.pipe_cte_of_all(query)
    }

    // py: parser.py::Parser._parse_pipe_syntax_extend
    fn parse_pipe_syntax_extend(&mut self, query: NodeId) -> Res<NodeId> {
        self.match_text_seq(&["EXTEND"]);
        let mut projections = vec![self.ast.create(Kind::Star, [])];
        projections.extend(self.parse_expressions()?);
        self.ast.query_select(query, &projections, false, false)?;
        self.pipe_cte_of_all(query)
    }

    // py: parser.py::Parser._parse_pipe_syntax_tablesample
    fn parse_pipe_syntax_tablesample(&mut self, query: NodeId) -> Res<NodeId> {
        let sample = self.parse_table_sample(false)?;
        let last_cte = self
            .ast
            .child(query, "with_")
            .and_then(|with| self.ast.expressions(with).last().and_then(Value::as_node));
        match last_cte.and_then(|cte| self.ast.child(cte, "this")) {
            Some(this) => self.ast.set(this, "sample", sample),
            None => self.ast.set(query, "sample", sample),
        }
        Ok(query)
    }

    /// `PIPE_SYNTAX_TRANSFORM_PARSERS[name](self, query)`; `None` when there is no entry.
    // py: parser.py::Parser.PIPE_SYNTAX_TRANSFORM_PARSERS
    fn parse_pipe_syntax_transform(&mut self, name: &str, query: NodeId) -> Res {
        let entry = self
            .class
            .entry(|flags| flags.pipe_syntax_transform_parsers, name);
        match entry {
            None | Some(Entry::Null) => return Ok(None),
            // Only the base class writes entries for this table
            Some(owner) => {
                let base = owner == Entry::Ported(ParserClass::Root);
                listed("PIPE_SYNTAX_TRANSFORM_PARSERS", name, base)?;
            }
        }
        Ok(Some(match name {
            "AGGREGATE" => self.parse_pipe_syntax_aggregate(query)?,
            "AS" => {
                let alias = self.parse_table_alias(None)?;
                let star = self.ast.create(Kind::Star, []);
                self.build_pipe_cte(query, &[star], alias)?
            }
            "DISTINCT" => {
                self.advance();
                self.ast.distinct(query, &[], true, false)
            }
            "EXTEND" => self.parse_pipe_syntax_extend(query)?,
            "LIMIT" => self.parse_pipe_syntax_limit(query)?,
            "ORDER BY" => {
                let order: Vec<NodeId> = self.parse_order(None, false, true)?.into_iter().collect();
                self.ast.order_by(query, &order, false, false)?
            }
            "PIVOT" | "UNPIVOT" => self.parse_pipe_syntax_pivot(query)?,
            "SELECT" => self.parse_pipe_syntax_select(query)?,
            "TABLESAMPLE" => self.parse_pipe_syntax_tablesample(query)?,
            "WHERE" => {
                let condition = self.parse_where(false)?;
                // py: `Query.where` unwraps the `Where` and drops one that has no condition
                let condition = condition.filter(|id| self.ast.child(*id, "this").is_some());
                let condition: Vec<NodeId> = condition.into_iter().collect();
                self.ast.where_(query, &condition, true, false)?
            }
            _ => return Ok(None),
        }))
    }

    // py: parser.py::Parser._parse_pipe_syntax_query
    pub fn parse_pipe_syntax_query(&mut self, query: NodeId) -> Res<NodeId> {
        self.reach("_parse_pipe_syntax_query");
        let mut query = query;
        if self.ast.is(query, Kind::Subquery) {
            query = self.select_star_from(query);
        }
        if !self.ast.get(query, "from_").truthy() {
            let subquery = self.ast.subquery(query, None, false)?;
            query = self.select_star_from(subquery);
        }
        while self.match_(TokenType::PIPE_GT) {
            let start = self.index;
            let name = self.curr_upper();
            if let Some(next) = self.parse_pipe_syntax_transform(&name, query)? {
                query = next;
                continue;
            }
            // Set operators and joins share leading keywords: try one, then the other
            let mut next = self.parse_pipe_syntax_set_operator(query)?;
            if next.is_none() {
                next = self.parse_pipe_syntax_join(query)?;
            }
            let Some(next) = next else {
                self.retreat(start);
                self.raise_error(&format!("Unsupported pipe syntax operator: '{name}'."))?;
                break;
            };
            query = next;
        }
        Ok(query)
    }

    /// `exp.select("*").from_(source, copy=False)`.
    fn select_star_from(&mut self, source: NodeId) -> NodeId {
        let star = self.ast.create(Kind::Star, []);
        let select = self
            .ast
            .create(Kind::Select, [("expressions", vec![star].into())]);
        self.ast.from_(select, source, false)
    }
}

fn unsupported_number() -> SqlglotError {
    not_ported("a Decimal beyond 128 bits")
}

/// An `int` or `Decimal` within 128 bits.
fn py_number(text: &str) -> Res<Number> {
    let number = match is_int(text) {
        true => Number::int(text),
        false => Number::decimal(text),
    };
    number.ok_or_else(unsupported_number)
}

/// `a >= b` of Python numbers written out.
fn at_least(a: &str, b: &str) -> Res<bool> {
    if is_int(a) && is_int(b) {
        return Ok(!count_sum(a, b, true)?.starts_with('-'));
    }
    Ok(py_number(a)? >= py_number(b)?)
}

/// `str(a + b)`, or `str(a - b)` with `subtract`, of Python numbers written out.
pub(crate) fn count_sum(a: &str, b: &str, subtract: bool) -> Res<String> {
    if is_int(a) && is_int(b) {
        let negated = || {
            b.strip_prefix('-')
                .map_or_else(|| format!("-{b}"), str::to_owned)
        };
        let b = if subtract { negated() } else { b.to_owned() };
        return Ok(int_sum(a, &b));
    }
    let sum = py_number(a)?.add(py_number(b)?, subtract);
    Ok(sum.ok_or_else(unsupported_number)?.to_string())
}

/// `int(a) + int(b)` of any size, by ten's complement over the digits.
fn int_sum(a: &str, b: &str) -> String {
    let width = a.len().max(b.len()) + 1;
    let complement = |digits: &mut Vec<u8>| {
        let mut carry = 1;
        for d in digits {
            let value = 9 - *d + carry;
            (*d, carry) = (value % 10, value / 10);
        }
    };
    let digits = |text: &str| {
        let mut digits: Vec<u8> = text.bytes().rev().filter(u8::is_ascii_digit).collect();
        digits.iter_mut().for_each(|d| *d -= b'0');
        digits.resize(width, 0);
        if text.starts_with('-') {
            complement(&mut digits);
        }
        digits
    };
    let mut carry = 0;
    let mut sum = digits(a);
    for (d, other) in sum.iter_mut().zip(digits(b)) {
        let value = *d + other + carry;
        (*d, carry) = (value % 10, value / 10);
    }
    let negative = sum.last() == Some(&9);
    if negative {
        complement(&mut sum);
    }
    let text: String = sum.iter().rev().map(|d| char::from(b'0' + d)).collect();
    let text = text.trim_start_matches('0');
    match (text.is_empty(), negative) {
        (true, _) => "0".to_owned(),
        (false, true) => format!("-{text}"),
        (false, false) => text.to_owned(),
    }
}
