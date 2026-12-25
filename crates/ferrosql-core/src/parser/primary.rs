//! Operands: literals, identifiers, columns, brackets, and the list and wrapping helpers.

use super::statement::SelectArgs;
use super::{Parser, Res};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::{Entry, TokenSet};
use crate::expressions::Name;
use crate::expressions::PyScalar;
use crate::not_ported;
use crate::parsers::{Key, Table};
use crate::tokens::{Token, TokenType};

hooks! { primary;
    parse_wrapped_id_vars => parse_wrapped_id_vars_base(optional: bool) -> Res<Vec<NodeId>>;
    parse_bracket_key_value => parse_bracket_key_value_base(is_map: bool, is_subscript: bool) -> Res;
    parse_primary => parse_primary_base() -> Res;
    parse_paren => parse_paren_base() -> Res;
    parse_field => parse_field_base(any_token: bool, tokens: Option<TokenSet>, anonymous_func: bool) -> Res;
    parse_column => parse_column_base() -> Res;
    parse_column_ops => parse_column_ops_base(this: Option<NodeId>) -> Res;
    parse_id_var => parse_id_var_base(any_token: bool, tokens: Option<TokenSet>) -> Res;
    parse_var => parse_var_base(any_token: bool, tokens: Option<TokenSet>, upper: bool) -> Res;
    parse_string => parse_string_base() -> Res;
    parse_star_ops => parse_star_ops_base() -> Res;
    parse_placeholder => parse_placeholder_base() -> Res;
    parse_function_parameter => parse_function_parameter_base() -> Res;
    parse_hex_string => parse_hex_string_base(token: &Token) -> Res<NodeId>;
    parse_bracket => parse_bracket_base(this: Option<NodeId>) -> Res;
    parse_dcolon => parse_dcolon_base() -> Res;
    parse_column_def => parse_column_def_base(this: Option<NodeId>, computed_column: bool) -> Res;
    parse_parameter => parse_parameter_base() -> Res;
    parse_field_def => parse_field_def_base() -> Res;
    parse_column_constraint => parse_column_constraint_base() -> Res;
}

/// One entry of an `OPTIONS_TYPE` table: the keywords which may follow an option.
pub trait Keywords {
    fn words(&self) -> &[&str];
}

impl Keywords for &str {
    fn words(&self) -> &[&str] {
        std::slice::from_ref(self)
    }
}

impl Keywords for &[&str] {
    fn words(&self) -> &[&str] {
        self
    }
}

impl Parser {
    // py: parser.py::Parser._parse_csv
    pub fn parse_csv(&mut self, parse: impl FnMut(&mut Self) -> Res) -> Res<Vec<NodeId>> {
        self.parse_csv_by(TokenType::COMMA, parse)
    }

    /// `_parse_csv(parse, sep=sep)`.
    pub fn parse_csv_by(
        &mut self,
        sep: TokenType,
        mut parse: impl FnMut(&mut Self) -> Res,
    ) -> Res<Vec<NodeId>> {
        let mut result = parse(self)?;
        let mut items: Vec<NodeId> = result.into_iter().collect();
        while self.match_(sep) {
            self.add_comments(result);
            result = parse(self)?;
            items.extend(result);
        }
        Ok(items)
    }

    // py: parser.py::Parser._parse_wrapped
    pub fn parse_wrapped<T>(
        &mut self,
        optional: bool,
        parse: impl FnOnce(&mut Self) -> Res<T>,
    ) -> Res<T> {
        let wrapped = self.match_(TokenType::L_PAREN);
        if !wrapped && !optional {
            self.raise_error("Expecting (")?;
        }
        let result = parse(self)?;
        if wrapped {
            self.match_r_paren(None)?;
        }
        Ok(result)
    }

    // py: parser.py::Parser._parse_wrapped_csv
    pub fn parse_wrapped_csv(
        &mut self,
        optional: bool,
        parse: impl FnMut(&mut Self) -> Res,
    ) -> Res<Vec<NodeId>> {
        self.parse_wrapped(optional, |parser| parser.parse_csv(parse))
    }

    // py: parser.py::Parser._parse_wrapped_id_vars
    pub fn parse_wrapped_id_vars_base(&mut self, optional: bool) -> Res<Vec<NodeId>> {
        self.reach("_parse_wrapped_id_vars");
        self.parse_wrapped_csv(optional, |parser| parser.parse_id_var_default())
    }

    // py: parser.py::Parser._match_l_paren
    pub fn match_l_paren(&mut self, expression: Option<NodeId>) -> Res<()> {
        if !self.match_expr(TokenType::L_PAREN, expression) {
            self.raise_error("Expecting (")?;
        }
        Ok(())
    }

    // py: parser.py::Parser._match_r_paren
    pub fn match_r_paren(&mut self, expression: Option<NodeId>) -> Res<()> {
        if !self.match_expr(TokenType::R_PAREN, expression) {
            self.raise_error("Expecting )")?;
        }
        Ok(())
    }

    // py: parser.py::Parser._is_table_query
    pub fn is_table_query(&self) -> bool {
        self.flags.supports_table_query
            && self.curr_type() == TokenType::TABLE
            && (self.flags.id_var_tokens.contains(self.next_type())
                || self.next_type() == TokenType::ONLY)
    }

    // py: parser.py::Parser._is_values_identifier
    pub fn is_values_identifier(&self) -> bool {
        self.flags.values_followed_by_paren
            && self.curr_type() == TokenType::VALUES
            && !self
                .flags
                .values_clause_start_tokens
                .contains(self.next_type())
    }

    // py: parser.py::Parser._advance_any
    pub fn advance_any(&mut self, ignore_reserved: bool) -> bool {
        let matched = self.has_curr()
            && (ignore_reserved || !self.flags.reserved_tokens.contains(self.curr_type()));
        if matched {
            self.advance();
        }
        matched
    }

    // py: parser.py::Parser._parse_var_from_options
    pub fn parse_var_from_options<K: Keywords>(
        &mut self,
        options: &[(&str, &[K])],
        raise_unmatched: bool,
    ) -> Res {
        if !self.has_curr() {
            return Ok(None);
        }
        let mut option = self.curr_upper();
        let continuations = if self
            .flags
            .text_match_excluded_tokens
            .contains(self.curr_type())
        {
            None
        } else {
            options
                .iter()
                .find(|(key, _)| *key == option)
                .map(|(_, continuations)| *continuations)
        };

        let index = self.index;
        self.advance();
        let mut matched = false;
        for keywords in continuations.unwrap_or(&[]) {
            let words = keywords.words();
            if self.match_text_seq(words) {
                option = format!("{option} {}", words.join(" "));
                matched = true;
                break;
            }
        }
        if !matched && continuations.is_none_or(|c| !c.is_empty()) {
            if raise_unmatched {
                self.raise_error(&format!("Unknown option {option}"))?;
            }
            self.retreat(index);
            return Ok(None);
        }
        Ok(Some(self.ast.var(Name::Str(&option))?))
    }

    /// `TABLE[token_type](self, token)` for the parsers which take the token.
    fn parse_token_entry(&mut self, table: Table, token_type: TokenType) -> Res<Option<NodeId>> {
        let entry = match table {
            Table::Primary => self.class.entry(|flags| flags.primary_parsers, &token_type),
            Table::String => self.class.entry(|flags| flags.string_parsers, &token_type),
            _ => self.class.entry(|flags| flags.numeric_parsers, &token_type),
        };
        let found = match entry {
            Some(Entry::Ported(class)) => (crate::parsers::port(class).token)(table, token_type),
            _ => None,
        };
        let Some(parse) = found else {
            return Err(crate::parsers::not_ported(
                table,
                Key::Token(token_type),
                entry,
            ));
        };
        let token = self.prev().clone();
        parse(self, &token)
    }

    /// `PRIMARY_PARSERS[token.token_type](self, token)`.
    pub(crate) fn parse_primary_token(&mut self, token: &crate::tokens::Token) -> Res {
        let token_type = token.token_type;
        let entry = self.class.entry(|flags| flags.primary_parsers, &token_type);
        let found = match entry {
            Some(Entry::Ported(class)) => {
                (crate::parsers::port(class).token)(Table::Primary, token_type)
            }
            _ => None,
        };
        match found {
            Some(parse) => parse(self, token),
            None => Err(crate::parsers::not_ported(
                Table::Primary,
                Key::Token(token_type),
                entry,
            )),
        }
    }

    fn is_primary(&self, token_type: TokenType) -> bool {
        self.class
            .entry(|flags| flags.primary_parsers, &token_type)
            .is_some()
    }

    // py: parser.py::Parser._parse_primary
    pub fn parse_primary_base(&mut self) -> Res {
        self.reach("_parse_primary");
        let token_type = self.curr_type();
        if self.is_primary(token_type) {
            self.advance();
            let primary = self.parse_token_entry(Table::Primary, token_type)?;

            if token_type == TokenType::STRING {
                let mut expressions: Vec<NodeId> = primary.into_iter().collect();
                while self.peek(TokenType::STRING) {
                    if self.is_connected() && self.flags.adjacent_strings_cannot_be_connected {
                        self.raise_error(
                            "Adjacent string literals need to be separated by whitespace or \
                             comments",
                        )?;
                    }
                    self.advance();
                    let text = self.prev_text();
                    expressions.push(self.ast.string(&text));
                }
                if expressions.len() > 1 {
                    let coalesce = self.dialect.concat_coalesce;
                    return self
                        .expression(
                            Kind::Concat,
                            [
                                ("expressions", expressions.into()),
                                ("coalesce", coalesce.into()),
                            ],
                        )
                        .map(Some);
                }
            }
            return Ok(primary);
        }

        if self.match_pair(TokenType::DOT, TokenType::NUMBER) {
            let text = format!("0.{}", self.prev_text());
            return Ok(Some(self.ast.number(&text)));
        }

        self.parse_paren()
    }

    // py: parser.py::Parser._parse_paren
    pub fn parse_paren_base(&mut self) -> Res {
        if !self.match_(TokenType::L_PAREN) {
            return Ok(None);
        }
        let comments = self.prev_comments.clone();
        let expressions = match self.parse_select(SelectArgs::default())? {
            Some(query) => vec![query],
            None => self.parse_expressions()?,
        };

        let first = expressions.first().copied();
        let this = if first.is_none() && self.peek(TokenType::R_PAREN) {
            Some(self.expression(Kind::Tuple, [])?)
        } else if expressions.len() > 1 || self.prev_type() == TokenType::COMMA {
            Some(self.expression(Kind::Tuple, [("expressions", expressions.into())])?)
        } else if let Some(query) = first
            && self.ast.is_any(query, &[Kind::Select, Kind::SetOperation])
        {
            self.parse_subquery(Some(query), false)?
        } else if let Some(query) = first
            && self.ast.is_any(query, &[Kind::Subquery, Kind::Values])
        {
            let query = self.parse_set_operations(Some(query))?;
            let query = self.parse_query_modifiers(query)?;
            self.parse_subquery(query, false)?
        } else {
            Some(self.expression(Kind::Paren, [("this", first.into())])?)
        };

        if let Some(this) = this {
            self.ast.add_comments(this, &comments, false);
        }
        self.match_r_paren(this)?;

        if let Some(paren) = this
            && self.ast.is(paren, Kind::Paren)
            && self
                .ast
                .child(paren, "this")
                .is_some_and(|inner| self.ast.is(inner, Kind::AggFunc))
        {
            return self.parse_window(this, false);
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_field
    pub fn parse_field_base(
        &mut self,
        any_token: bool,
        tokens: Option<TokenSet>,
        anonymous_func: bool,
    ) -> Res {
        let after_dot =
            self.flags.supports_digit_prefixed_field_names && self.prev_type() == TokenType::DOT;

        let mut field = if anonymous_func {
            match self.parse_function(anonymous_func, true, any_token)? {
                Some(function) => Some(function),
                None => self.parse_primary()?,
            }
        } else {
            match self.parse_primary()? {
                Some(primary) => Some(primary),
                None => self.parse_function(anonymous_func, true, any_token)?,
            }
        };
        if field.is_none() {
            field = self.parse_id_var(any_token, tokens)?;
        }

        // A number token after a dot is an identifier if digit prefixed names are allowed
        if after_dot
            && let Some(literal) = field
            && self.ast.is(literal, Kind::Literal)
            && self.ast.is_number(literal)
        {
            let mut name = self.ast.name(literal).to_owned();
            if self.is_connected() && self.parse_var(true, None, false)?.is_some() {
                name.push_str(&self.prev().text);
            }
            let identifier = self.ast.create(
                Kind::Identifier,
                [("this", name.into()), ("quoted", true.into())],
            );
            self.ast.copy_positions(identifier, literal);
            field = Some(identifier);
        }
        Ok(field)
    }

    // py: parser.py::Parser._build_json_extract
    fn build_json_extract(&mut self, this: Res, path: &mut Vec<NodeId>) -> Res {
        self.reach("_build_json_extract");
        let this = this?;
        if path.len() <= 1 {
            return Ok(this);
        }
        let json_path = self.expression(
            Kind::JSONPath,
            [("expressions", std::mem::take(path).into())],
        )?;
        let requires_json = self.flags.json_extract_requires_json_expression;
        let extract = self.expression(
            Kind::JSONExtract,
            [
                ("this", this.into()),
                ("expression", json_path.into()),
                ("variant_extract", true.into()),
                ("requires_json", requires_json.into()),
            ],
        )?;
        path.push(self.ast.create(Kind::JSONPathRoot, []));
        Ok(Some(extract))
    }

    /// A key of a `:` path: `_parse_id_var(any_token=True, tokens=(SELECT,))`.
    fn parse_variant_key(&mut self) -> Res {
        let tokens = TokenSet::new(&[TokenType::SELECT]);
        let Some(key) = self.parse_id_var(true, Some(tokens))? else {
            return Ok(None);
        };
        let quoted = self.ast.is(key, Kind::Identifier) && self.ast.get(key, "quoted").truthy();
        let name = self.ast.name(key).to_owned();
        Ok(Some(self.ast.create(
            Kind::JSONPathKey,
            [("this", name.into()), ("quoted", quoted.into())],
        )))
    }

    // py: parser.py::Parser._parse_colon_as_variant_extract
    pub fn parse_colon_as_variant_extract(&mut self, this: Option<NodeId>) -> Res {
        self.reach("_parse_colon_as_variant_extract");
        let mut this = this;
        let mut path = vec![self.ast.create(Kind::JSONPathRoot, [])];

        while self.match_(TokenType::COLON) {
            if !self.flags.colon_chain_is_single_extract {
                this = self.build_json_extract(Ok(this), &mut path)?;
            }
            path.extend(self.parse_variant_key()?);

            loop {
                if self.match_(TokenType::DOT) {
                    path.extend(self.parse_variant_key()?);
                } else if self.match_(TokenType::L_BRACKET) {
                    let bracket = self.parse_bracket_key_value(false, false)?;
                    if !self.match_(TokenType::R_BRACKET) {
                        self.raise_error("Expected ]")?;
                    }
                    let Some(bracket) = bracket else { continue };
                    if self.ast.is_string(bracket) {
                        let name = self.ast.name(bracket).to_owned();
                        path.push(self.ast.create(
                            Kind::JSONPathKey,
                            [("this", name.into()), ("quoted", true.into())],
                        ));
                    } else if self.ast.is_star(bracket) {
                        let wildcard = self.ast.create(Kind::JSONPathWildcard, []);
                        path.push(
                            self.ast
                                .create(Kind::JSONPathSubscript, [("this", wildcard.into())]),
                        );
                    } else if self.ast.is_number(bracket) {
                        // sqlglot keeps a `Decimal` here and crashes when it writes it
                        let index = match self.ast.to_py(bracket)? {
                            PyScalar::Int(digits) => {
                                let Ok(index) = digits.parse() else {
                                    return Err(not_ported(
                                        "parser.py::Parser._parse_colon_as_variant_extract (to_py)",
                                    ));
                                };
                                Value::Int(index)
                            }
                            // sqlglot keeps a `Decimal` and crashes when it writes it
                            _ => Value::Str(self.ast.name(bracket).to_owned()),
                        };
                        path.push(self.ast.create(Kind::JSONPathSubscript, [("this", index)]));
                    } else {
                        this = self.build_json_extract(Ok(this), &mut path)?;
                        let access = self.expression(
                            Kind::Bracket,
                            [
                                ("this", this.into()),
                                ("expressions", vec![bracket].into()),
                                ("json_access", true.into()),
                            ],
                        )?;
                        this = Some(access);
                    }
                } else if self.match_(TokenType::DCOLON) {
                    this = self.build_json_extract(Ok(this), &mut path)?;
                    match self.parse_types(false, false, true, false)? {
                        Some(to) => {
                            let cast = self.expression(
                                Kind::Cast,
                                [("this", this.into()), ("to", to.into())],
                            )?;
                            this = Some(cast);
                        }
                        None => self.raise_error("Expected type after '::'")?,
                    }
                } else {
                    break;
                }
            }
        }

        self.build_json_extract(Ok(this), &mut path)
    }

    // py: parser.py::Parser._parse_column
    pub fn parse_column_base(&mut self) -> Res {
        self.reach("_parse_column");
        let mut column = self.parse_column_parts_fast()?;
        if column.is_none() {
            let mut this = self.parse_column_reference()?;
            if this.is_none() {
                this = self.parse_bracket(None)?;
            }
            column = match this {
                Some(this) => self.parse_column_ops(Some(this))?,
                None => None,
            };
        }

        if let Some(node) = column {
            if self.dialect.supports_column_join_marks && self.match_(TokenType::JOIN_MARKER) {
                self.ast.set(node, "join_mark", true);
            }
            if self.flags.colon_is_variant_extract && self.peek(TokenType::COLON) {
                column = self.parse_colon_as_variant_extract(column)?;
            }
        }
        Ok(column)
    }

    // py: parser.py::Parser._parse_column_parts_fast
    fn parse_column_parts_fast(&mut self) -> Res {
        let index = self.index;
        let flags = self.flags;
        let mut parts = Vec::new();
        let mut all_comments = Vec::new();

        while self.match_set(&flags.identifier_tokens) {
            let token = self.prev().clone();
            let mut comments = self.prev_comments.clone();

            let upper = token.text.to_uppercase();
            // `_parse_connect_with_prior` adds `PRIOR` to `NO_PAREN_FUNCTION_PARSERS`
            if parts.is_empty()
                && (self.prior_is_function && upper == "PRIOR"
                    || self
                        .class
                        .entry(|flags| flags.no_paren_function_parsers, upper.as_str())
                        .is_some())
            {
                self.retreat(index);
                return Ok(None);
            }

            let has_dot = self.match_(TokenType::DOT);
            let next = self.curr_type();
            if !has_dot {
                if self.is_column_operator(next) || flags.column_postfix_tokens.contains(next) {
                    self.retreat(index);
                    return Ok(None);
                }
            } else if !flags.identifier_tokens.contains(next) {
                self.retreat(index);
                return Ok(None);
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

        let names: &[&str] = match parts.len() {
            0 => return Ok(None),
            1 => &["this"],
            2 => &["this", "table"],
            3 => &["this", "table", "db"],
            _ => &["this", "table", "db", "catalog"],
        };
        // The last parts name the column; anything beyond four becomes a Dot chain
        let named = names.len();
        let args: Vec<(&'static str, Value)> = ["this", "table", "db", "catalog"]
            .into_iter()
            .take(named)
            .enumerate()
            .map(|(i, key)| (key, parts[named - 1 - i].into()))
            .collect();
        let mut column = self.ast.create(Kind::Column, args);
        for &part in &parts[named..] {
            column = self.ast.create(
                Kind::Dot,
                [("this", column.into()), ("expression", part.into())],
            );
        }

        if !all_comments.is_empty() {
            self.ast.add_comments(column, &all_comments, false);
        }
        Ok(Some(column))
    }

    // py: parser.py::Parser._parse_column_reference
    pub fn parse_column_reference(&mut self) -> Res {
        let mut this = self.parse_field(false, None, false)?;
        if this.is_none() && self.is_values_identifier() {
            this = self.parse_id_var_default()?;
        }
        if let Some(identifier) = this
            && self.ast.is(identifier, Kind::Identifier)
        {
            let comments = self.ast.pop_comments(identifier);
            let id = self.ast.create(Kind::Column, [("this", identifier.into())]);
            this = Some(self.finish(id, comments)?);
        }
        Ok(this)
    }

    fn is_column_operator(&self, token_type: TokenType) -> bool {
        self.class
            .entry(|flags| flags.column_operators, &token_type)
            .is_some()
    }

    // py: parser.py::Parser._parse_column_ops
    pub fn parse_column_ops_base(&mut self, this: Option<NodeId>) -> Res {
        self.reach("_parse_column_ops");
        let mut this = this;
        let flags = self.flags;
        while flags.brackets.contains(self.curr_type()) {
            this = self.parse_bracket(this)?;
        }

        while self.has_curr() {
            let op_token = self.curr_type();
            let Some(op) = self.class.entry(|flags| flags.column_operators, &op_token) else {
                break;
            };
            let has_op = op != Entry::Null;
            self.advance();

            let mut field;
            if flags.cast_column_operators.contains(op_token) {
                field = self.parse_dcolon()?;
                if field.is_none() {
                    self.raise_error("Expected type")?;
                }
            } else if has_op && self.has_curr() {
                field = self.parse_column_reference()?;
                if field.is_none() {
                    field = self.parse_bitwise()?;
                }
                if let Some(column) = field
                    && self.ast.is(column, Kind::Column)
                    && self.peek(TokenType::DOT)
                {
                    field = self.nested(|parser| parser.parse_column_ops(field))?;
                }
            } else {
                let dot = self.is_connected() && self.prev_type() == TokenType::DOT;
                field = self.parse_field(true, None, true)?;

                if dot
                    && let Some(node) = field
                    && self.ast.is_any(node, &[Kind::Null, Kind::Boolean])
                {
                    let name = self.prev_text();
                    let comments = self.ast[node].comments.clone();
                    let id = self.ast.create(Kind::Identifier, [("this", name.into())]);
                    field = Some(self.finish(id, comments)?);
                }
            }

            // Function calls can be qualified, e.g., x.y.FOO()
            if let (Some(node), Some(target)) = (field, this)
                && self.ast.is_any(node, &[Kind::Func, Kind::Window])
            {
                let copy = self.ast.copy(target);
                let mut failed = None;
                this = self
                    .ast
                    .transform(copy, |ast, node| {
                        if ast.is(node, Kind::Column) {
                            match ast.to_dot(node, false) {
                                Ok(dot) => return dot.into(),
                                Err(error) => failed = Some(error),
                            }
                        }
                        node.into()
                    })
                    .as_node();
                if let Some(error) = failed {
                    return Err(error.into());
                }
            }

            if has_op {
                this = self.parse_column_operator(op, op_token, this, field)?;
            } else if let Some(column) = this
                && self.ast.is(column, Kind::Column)
                && !self.ast.get(column, "catalog").truthy()
            {
                let table = self.ast.get(column, "this").clone();
                let db = self.ast.get(column, "table").clone();
                let catalog = self.ast.get(column, "db").clone();
                let comments = self.ast[column].comments.clone();
                let id = self.ast.create(
                    Kind::Column,
                    [
                        ("this", field.into()),
                        ("table", table),
                        ("db", db),
                        ("catalog", catalog),
                    ],
                );
                this = Some(self.finish(id, comments)?);
            } else if let Some(window) = field
                && self.ast.is(window, Kind::Window)
            {
                // Move the exp.Dot's to the window's function
                let function = self.ast.get(window, "this").clone();
                let dot =
                    self.expression(Kind::Dot, [("this", this.into()), ("expression", function)])?;
                self.ast.set(window, "this", dot);
                this = Some(window);
            } else {
                this = Some(self.expression(
                    Kind::Dot,
                    [("this", this.into()), ("expression", field.into())],
                )?);
            }

            if let (Some(node), Some(target)) = (field, this)
                && !self.ast[node].comments.is_empty()
            {
                let comments = self.ast.pop_comments(node);
                self.ast.add_comments(target, &comments, false);
            }

            this = self.parse_bracket(this)?;
        }
        Ok(this)
    }

    /// `COLUMN_OPERATORS[op_token](self, this, field)`.
    pub(crate) fn parse_column_operator(
        &mut self,
        op: Entry<crate::dialects::ParserClass>,
        op_token: TokenType,
        this: Option<NodeId>,
        field: Option<NodeId>,
    ) -> Res {
        let found = match op {
            Entry::Ported(class) => (crate::parsers::port(class).column_operator)(op_token),
            _ => None,
        };
        match found {
            Some(parse) => parse(self, this, field),
            None => Err(crate::parsers::not_ported(
                Table::ColumnOperator,
                Key::Token(op_token),
                Some(op),
            )),
        }
    }

    /// `_parse_id_var()`.
    pub fn parse_id_var_default(&mut self) -> Res {
        self.parse_id_var(true, None)
    }

    // py: parser.py::Parser._parse_id_var
    pub fn parse_id_var_base(&mut self, any_token: bool, tokens: Option<TokenSet>) -> Res {
        self.reach("_parse_id_var");
        let mut expression = self.parse_identifier()?;
        let tokens = tokens.unwrap_or(self.flags.id_var_tokens);
        if expression.is_none()
            && ((any_token && self.advance_any(false)) || self.match_set(&tokens))
        {
            let quoted = self.prev_type() == TokenType::STRING;
            expression = Some(self.identifier_expression(Some(quoted))?);
        }
        Ok(expression)
    }

    // py: parser.py::Parser._identifier_expression
    pub fn identifier_expression(&mut self, quoted: Option<bool>) -> Res<NodeId> {
        let token = self.prev().clone();
        let id = self.ast.create(
            Kind::Identifier,
            [
                ("this", token.text.as_str().into()),
                ("quoted", quoted.into()),
            ],
        );
        self.finish_at(id, &token, Vec::new())
    }

    // py: parser.py::Parser._parse_identifier
    pub fn parse_identifier(&mut self) -> Res {
        if self.match_(TokenType::IDENTIFIER) {
            return self.identifier_expression(Some(true)).map(Some);
        }
        self.parse_placeholder()
    }

    // py: parser.py::Parser._parse_var
    pub fn parse_var_base(
        &mut self,
        any_token: bool,
        tokens: Option<TokenSet>,
        upper: bool,
    ) -> Res {
        if (any_token && self.advance_any(false))
            || self.match_(TokenType::VAR)
            || tokens.is_some_and(|tokens| self.match_set(&tokens))
        {
            let name = if upper {
                self.prev_upper()
            } else {
                self.prev_text()
            };
            return self
                .expression(Kind::Var, [("this", name.into())])
                .map(Some);
        }
        self.parse_placeholder()
    }

    // py: parser.py::Parser._parse_string
    pub fn parse_string_base(&mut self) -> Res {
        self.reach("_parse_string");
        let token_type = self.curr_type();
        if self
            .class
            .entry(|flags| flags.string_parsers, &token_type)
            .is_some()
        {
            self.advance();
            return self.parse_token_entry(Table::String, token_type);
        }
        self.parse_placeholder()
    }

    // py: parser.py::Parser._parse_number
    pub fn parse_number(&mut self) -> Res {
        let token_type = self.curr_type();
        if self
            .class
            .entry(|flags| flags.numeric_parsers, &token_type)
            .is_some()
        {
            self.advance();
            return self.parse_token_entry(Table::Numeric, token_type);
        }
        self.parse_placeholder()
    }

    // py: parser.py::Parser._parse_string_as_identifier
    pub fn parse_string_as_identifier(&mut self) -> Option<NodeId> {
        if !self.match_(TokenType::STRING) {
            return None;
        }
        let token = self.prev().clone();
        let output = self.ast.identifier(&token.text, Some(true));
        self.update_positions(output, &token);
        Some(output)
    }

    // py: parser.py::Parser._parse_var_or_string
    pub fn parse_var_or_string(&mut self, upper: bool) -> Res {
        match self.parse_string()? {
            Some(string) => Ok(Some(string)),
            None => self.parse_var(true, None, upper),
        }
    }

    // py: parser.py::Parser._parse_primary_or_var
    pub fn parse_primary_or_var(&mut self) -> Res {
        match self.parse_primary()? {
            Some(primary) => Ok(Some(primary)),
            None => self.parse_var(true, None, false),
        }
    }

    /// `PRIMARY_PARSERS[key](self, self._prev)` once `key` has matched.
    fn matched_primary(&mut self, token_type: TokenType) -> Res {
        self.parse_token_entry(Table::Primary, token_type)
    }

    // py: parser.py::Parser._parse_null
    pub fn parse_null(&mut self) -> Res {
        if self.match_any(&[TokenType::NULL, TokenType::UNKNOWN]) {
            return self.matched_primary(TokenType::NULL);
        }
        self.parse_placeholder()
    }

    // py: parser.py::Parser._parse_boolean
    pub fn parse_boolean(&mut self) -> Res {
        for token_type in [TokenType::TRUE, TokenType::FALSE] {
            if self.match_(token_type) {
                return self.matched_primary(token_type);
            }
        }
        self.parse_placeholder()
    }

    // py: parser.py::Parser._parse_star
    pub fn parse_star(&mut self) -> Res {
        if self.match_(TokenType::STAR) {
            return self.matched_primary(TokenType::STAR);
        }
        self.parse_placeholder()
    }

    // py: parser.py::Parser._parse_star_ops
    pub fn parse_star_ops_base(&mut self) -> Res {
        let star_token = self.prev().clone();

        if self.peek_text_seq(&["COLUMNS", "("]) {
            let this = self.parse_function_default()?;
            if let Some(columns) = this
                && self.ast.is(columns, Kind::Columns)
            {
                self.ast.set(columns, "unpack", true);
            }
            return Ok(this);
        }

        let index = self.index;
        let ilike = if self.match_(TokenType::ILIKE) {
            self.parse_string()?
        } else {
            None
        };
        if ilike.is_none() {
            self.retreat(index);
        }

        let except = self.parse_star_op(&["EXCEPT", "EXCLUDE"])?;
        let replace = self.parse_star_op(&["REPLACE"])?;
        let rename = self.parse_star_op(&["RENAME"])?;
        let star = self.expression(
            Kind::Star,
            [
                ("ilike", ilike.into()),
                ("except_", except.into()),
                ("replace", replace.into()),
                ("rename", rename.into()),
            ],
        )?;
        self.update_positions(star, &star_token);
        Ok(Some(star))
    }

    // py: parser.py::Parser._parse_star_op
    fn parse_star_op(&mut self, keywords: &[&str]) -> Res<Option<Vec<NodeId>>> {
        if !self.match_texts(keywords) {
            return Ok(None);
        }
        if self.peek(TokenType::L_PAREN) {
            return self
                .parse_wrapped_csv(false, |parser| parser.parse_expression())
                .map(Some);
        }
        let this = self.parse_disjunction()?;
        let expression = self.parse_alias(this, true)?;
        Ok(expression.map(|expression| vec![expression]))
    }

    // py: parser.py::Parser._parse_placeholder
    pub fn parse_placeholder_base(&mut self) -> Res {
        let token_type = self.curr_type();
        let entry = self
            .class
            .entry(|flags| flags.placeholder_parsers, &token_type);
        if let Some(parse) = self.parser_entry(entry, Table::Placeholder, Key::Token(token_type))? {
            self.advance();
            if let Some(placeholder) = parse(self)? {
                return Ok(Some(placeholder));
            }
            self.retreat(self.index - 1);
        }
        Ok(None)
    }

    // py: parser.py::Parser._parse_parameter
    pub fn parse_parameter_base(&mut self) -> Res {
        self.reach("_parse_parameter");
        let mut this = self.parse_identifier()?;
        if this.is_none() {
            this = self.parse_primary_or_var()?;
        }
        self.expression(Kind::Parameter, [("this", this.into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_bracket
    pub fn parse_bracket_base(&mut self, this: Option<NodeId>) -> Res {
        self.reach("_parse_bracket");
        let flags = self.flags;
        if !self.match_set(&flags.brackets) {
            return Ok(this);
        }

        let parse_map = flags.map_keys_are_arbitrary_expressions && {
            // `seq_get` also takes negative indexes
            let at = self.index - 2;
            let at = if at < 0 {
                at + self.tokens.len() as isize
            } else {
                at
            };
            self.token(at).text.to_uppercase() == "MAP"
        };

        let bracket_kind = self.prev_type();

        if bracket_kind == TokenType::L_BRACE && self.curr_type() == TokenType::VAR {
            let name = self.curr().text.to_lowercase();
            if flags.odbc_datetime_literals.iter().any(|(k, _)| *k == name) {
                return self.parse_odbc_datetime_literal();
            }
        }

        let constructor = this.and_then(|this| {
            let name = self.ast.name(this).to_uppercase();
            let found = flags.array_constructors.iter().find(|(k, _)| *k == name);
            found.map(|(_, kind)| *kind)
        });
        let is_map = bracket_kind == TokenType::L_BRACE;
        let is_subscript =
            bracket_kind == TokenType::L_BRACKET && this.is_some() && constructor.is_none();
        let expressions =
            self.parse_csv(|parser| parser.parse_bracket_key_value(is_map, is_subscript))?;

        if bracket_kind == TokenType::L_BRACKET && !self.match_(TokenType::R_BRACKET) {
            self.raise_error("Expected ]")?;
        } else if bracket_kind == TokenType::L_BRACE && !self.match_(TokenType::R_BRACE) {
            self.raise_error("Expected }")?;
        }

        let result = if bracket_kind == TokenType::L_BRACE {
            let pairs = self.kv_to_prop_eq(expressions, parse_map)?;
            self.expression(Kind::Struct, [("expressions", pairs.into())])?
        } else if let Some(this) = this {
            if let Some(kind) = constructor {
                return Ok(Some(self.build_array_constructor(
                    kind,
                    expressions,
                    bracket_kind,
                )));
            }
            let bracket = self.ast.create(
                Kind::Bracket,
                [("this", this.into()), ("expressions", expressions.into())],
            );
            if self.dialect.index_offset != 0 {
                let offset = self.dialect.index_offset;
                self.ast.set(bracket, "source_offset", offset);
            }
            let comments = self.ast.pop_comments(this);
            self.finish(bracket, comments)?
        } else {
            self.build_array_constructor(Kind::Array, expressions, bracket_kind)
        };

        self.add_comments(Some(result));
        self.nested(|parser| parser.parse_bracket(Some(result)))
    }

    // py: parser.py::build_array_constructor
    pub fn build_array_constructor(
        &mut self,
        kind: Kind,
        args: Vec<NodeId>,
        bracket_kind: TokenType,
    ) -> NodeId {
        let single_query = args.len() == 1 && self.ast.is(args[0], Kind::Query);
        let array = self.ast.create(kind, [("expressions", args.into())]);
        if kind == Kind::Array {
            self.ast.set(array, "value_constructor", single_query);
            if self.dialect.has_distinct_array_constructors {
                let notation = bracket_kind == TokenType::L_BRACKET;
                self.ast.set(array, "bracket_notation", notation);
            }
        }
        array
    }

    // py: parser.py::Parser._parse_bracket_key_value
    pub fn parse_bracket_key_value_base(&mut self, _is_map: bool, _is_subscript: bool) -> Res {
        self.reach("_parse_bracket_key_value");
        let this = self.parse_disjunction()?;
        let this = self.parse_alias(this, true)?;
        self.parse_slice(this)
    }

    // py: parser.py::Parser._parse_slice
    pub fn parse_slice(&mut self, this: Option<NodeId>) -> Res {
        if !self.match_(TokenType::COLON) {
            return Ok(this);
        }
        let end = if self.peek_pair(TokenType::DASH, TokenType::COLON) {
            self.advance();
            None
        } else {
            self.parse_assignment()?
        };
        let step = if self.match_(TokenType::COLON) {
            self.parse_unary()?
        } else {
            None
        };
        self.expression(
            Kind::Slice,
            [
                ("this", this.into()),
                ("expression", end.into()),
                ("step", step.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_odbc_datetime_literal
    fn parse_odbc_datetime_literal(&mut self) -> Res {
        self.match_(TokenType::VAR);
        let name = self.prev().text.to_lowercase();
        let Some((_, kind)) = self
            .flags
            .odbc_datetime_literals
            .iter()
            .find(|(key, _)| *key == name)
        else {
            return Err(crate::errors::SqlglotError::Value(format!(
                "KeyError: '{name}'"
            )));
        };
        let this = self.parse_string()?;
        let expression = self.expression(*kind, [("this", this.into())])?;
        if !self.match_(TokenType::R_BRACE) {
            self.raise_error("Expected }")?;
        }
        Ok(Some(expression))
    }

    // py: parser.py::Parser._parse_dcolon
    pub fn parse_dcolon_base(&mut self) -> Res {
        self.reach("_parse_dcolon");
        self.parse_types(false, false, true, false)
    }

    // py: parser.py::Parser._parse_field_def
    pub fn parse_field_def_base(&mut self) -> Res {
        self.reach("_parse_field_def");
        let field = self.parse_field(true, None, false)?;
        self.parse_column_def(field, true)
    }

    // py: parser.py::Parser._parse_hex_string
    pub fn parse_hex_string_base(&mut self, token: &Token) -> Res<NodeId> {
        self.reach("_parse_hex_string");
        let is_integer = self.dialect.hex_string_is_integer_type.then_some(true);
        let node = self.ast.create(
            Kind::HexString,
            [
                ("this", token.text.as_str().into()),
                ("is_integer", is_integer.into()),
            ],
        );
        self.finish_at(node, token, Vec::new())
    }

    // py: parser.py::Parser._parse_function_parameter
    pub fn parse_function_parameter_base(&mut self) -> Res {
        self.reach("_parse_function_parameter");
        let id = self.parse_id_var_default()?;
        self.parse_column_def(id, false)
    }

    // py: parser.py::Parser._parse_schema
    pub fn parse_schema(&mut self, this: Option<NodeId>) -> Res {
        let index = self.index;
        if !self.match_(TokenType::L_PAREN) {
            return Ok(this);
        }
        // Disambiguate between schema and query/CTE
        let flags = self.flags;
        if self.match_set(&flags.select_start_tokens) || self.is_table_query() {
            self.retreat(index);
            return Ok(this);
        }
        let args = self.parse_csv(|parser| match parser.parse_constraint()? {
            Some(constraint) => Ok(Some(constraint)),
            None => parser.parse_field_def(),
        })?;
        self.match_r_paren(None)?;
        self.expression(
            Kind::Schema,
            [("this", this.into()), ("expressions", args.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_column_def
    pub fn parse_column_def_base(&mut self, this: Option<NodeId>, computed_column: bool) -> Res {
        self.reach("_parse_column_def");
        // column defs are expressed as identifiers, not columns
        let this = match this {
            Some(column) if self.ast.is(column, Kind::Column) => self.ast.child(column, "this"),
            this => this,
        };

        if !computed_column {
            self.match_(TokenType::ALIAS);
        }

        let mut kind = self.parse_types(false, true, true, false)?;

        if self.match_text_seq(&["FOR", "ORDINALITY"]) {
            return self
                .expression(
                    Kind::ColumnDef,
                    [("this", this.into()), ("ordinality", true.into())],
                )
                .map(Some);
        }

        let mut constraints = Vec::new();

        if (kind.is_none() && self.match_(TokenType::ALIAS))
            || self.match_texts(&["ALIAS", "MATERIALIZED"])
        {
            let mut persisted = self.prev_upper() == "MATERIALIZED";
            let expression = self.parse_disjunction()?;
            if !persisted {
                if self.match_text_seq(&["PERSISTED"]) {
                    persisted = true;
                } else if self.match_texts(&["STORED", "VIRTUAL"]) {
                    persisted = self.prev_upper() == "STORED";
                }
            }
            let data_type = match self.match_text_seq(&["AUTO"]) {
                true => Some(self.ast.create(Kind::Var, [("this", "AUTO".into())])),
                false => self.parse_types(false, false, true, false)?,
            };
            let not_null = self.match_pair(TokenType::NOT, TokenType::NULL);
            let computed = self.ast.create(
                Kind::ComputedColumnConstraint,
                [
                    ("this", expression.into()),
                    ("persisted", persisted.into()),
                    ("data_type", data_type.into()),
                    ("not_null", not_null.into()),
                ],
            );
            let args = [("kind", computed.into())];
            constraints.push(self.expression(Kind::ColumnConstraint, args)?);
        } else if kind.is_none() && (self.peek(TokenType::IN) || self.peek(TokenType::OUT)) {
            let input = self.match_(TokenType::IN);
            let output = self.match_(TokenType::OUT);
            let in_out = self.expression(
                Kind::InOutColumnConstraint,
                [("input_", input.into()), ("output", output.into())],
            )?;
            constraints.push(in_out);
            kind = self.parse_types(false, false, true, false)?;
        } else if kind.is_some()
            && self.peek(TokenType::ALIAS)
            && (!self.flags.wrapped_transform_column_constraint
                || self.next_type() == TokenType::L_PAREN)
        {
            self.advance();
            let this = self.parse_disjunction()?;
            let persisted =
                self.match_texts(&["STORED", "VIRTUAL"]) && self.prev_upper() == "STORED";
            let computed = self.ast.create(
                Kind::ComputedColumnConstraint,
                [("this", this.into()), ("persisted", persisted.into())],
            );
            let args = [("kind", computed.into())];
            constraints.push(self.expression(Kind::ColumnConstraint, args)?);
        }

        while let Some(constraint) = self.parse_column_constraint()? {
            constraints.push(constraint);
        }

        if kind.is_none() && constraints.is_empty() {
            return Ok(this);
        }

        let mut position = None;
        if self.match_texts(&["FIRST", "AFTER"]) {
            let pos = self.prev_text();
            let column = self.parse_column()?;
            position = Some(self.expression(
                Kind::ColumnPosition,
                [("this", column.into()), ("position", pos.into())],
            )?);
        }

        self.expression(
            Kind::ColumnDef,
            [
                ("this", this.into()),
                ("kind", kind.into()),
                ("constraints", constraints.into()),
                ("position", position.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_column_constraint
    pub fn parse_column_constraint_base(&mut self) -> Res {
        self.reach("_parse_column_constraint");
        let flags = self.flags;
        let this = if self.match_(TokenType::CONSTRAINT)
            && !self.peek_texts(flags.reserved_constraint_kinds)
        {
            self.parse_id_var_default()?
        } else {
            None
        };

        let next = self.next_token().text.to_uppercase();
        let procedure_option_follows = self.peek(TokenType::WITH)
            && self.has_next()
            && flags.procedure_options.iter().any(|(k, _)| *k == next);

        if !procedure_option_follows
            && self.curr_type_matches_text()
            && self
                .class
                .entry(|flags| flags.constraint_parsers, self.curr_upper().as_str())
                .is_some()
        {
            let index = self.index;
            self.advance();
            let name = self.prev_upper();
            let Some(kind) = self.run_constraint(&name)? else {
                self.retreat(index);
                return Ok(None);
            };
            return self
                .expression(
                    Kind::ColumnConstraint,
                    [("this", this.into()), ("kind", kind.into())],
                )
                .map(Some);
        }

        if self.match_(TokenType::CHARACTER_SET) || self.match_pair(TokenType::CHAR, TokenType::SET)
        {
            let value = self.parse_var_or_string(false)?;
            let kind =
                self.expression(Kind::CharacterSetColumnConstraint, [("this", value.into())])?;
            return self
                .expression(
                    Kind::ColumnConstraint,
                    [("this", this.into()), ("kind", kind.into())],
                )
                .map(Some);
        }

        Ok(this)
    }

    fn curr_type_matches_text(&self) -> bool {
        !self
            .flags
            .text_match_excluded_tokens
            .contains(self.curr_type())
    }

    // py: parser.py::Parser._parse_select_or_expression
    pub fn parse_select_or_expression(&mut self, alias: bool) -> Res {
        if self.is_table_query() {
            return self.parse_select(SelectArgs::default());
        }
        let mut expression = self.parse_assignment()?;
        if alias {
            expression = self.parse_alias(expression, true)?;
        }
        match self.parse_set_operations(expression)? {
            Some(expression) => Ok(Some(expression)),
            None => self.parse_select(SelectArgs::default()),
        }
    }
}
