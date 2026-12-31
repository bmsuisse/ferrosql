//! Operands: literals, identifiers, columns, brackets, and the list and wrapping helpers.

use super::statement::SelectArgs;
use super::{Parser, Res, upper_is, upper_text, with_upper};
use crate::ast::{FROM_DUCKDB, Kind, NodeId, Value};
use crate::dialects::{Entry, TokenSet};
use crate::expressions::Name;
use crate::expressions::PyScalar;
use crate::not_ported;
use crate::parsers::{Key, Table, ported};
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

/// One entry of an `OPTIONS_TYPE` table: the keywords that may follow an option.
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

    pub fn parse_csv_by(
        &mut self,
        sep: TokenType,
        mut parse: impl FnMut(&mut Self) -> Res,
    ) -> Res<Vec<NodeId>> {
        let mut result = parse(self)?;
        let mut items = match result {
            Some(first) => {
                if !self.match_(sep) {
                    return Ok(vec![first]);
                }
                self.add_comments(result);
                let mut items = Vec::with_capacity(4);
                items.push(first);
                result = parse(self)?;
                items.extend(result);
                items
            }
            None => Vec::new(),
        };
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
        (self.flags.supports_table_query || self.is_spark_table_query())
            && self.curr_type() == TokenType::TABLE
            && (self.flags.id_var_tokens.contains(self.next_type())
                || self.next_type() == TokenType::ONLY)
    }

    /// Spark and Databricks read `TABLE t` too (docs/fixes.md). There `table` can name a column,
    /// so only a whole statement, a set-operation operand, or a parenthesized query counts.
    fn is_spark_table_query(&self) -> bool {
        if !matches!(self.dialect.data.name, "spark" | "databricks")
            || self.curr_type() != TokenType::TABLE
        {
            return false;
        }
        let kind = |index: isize| {
            let token = usize::try_from(index).ok().and_then(|i| self.tokens.get(i));
            token.map(|token| token.token_type)
        };
        let text = |index: isize| {
            let token = usize::try_from(index).ok().and_then(|i| self.tokens.get(i));
            token.map(|token| token.text.as_str())
        };
        let is_set_op_kw = |index: isize| {
            matches!(
                kind(index),
                Some(TokenType::UNION | TokenType::INTERSECT | TokenType::EXCEPT)
            )
        };
        let is_set_op_before = |index: isize| {
            is_set_op_kw(index)
                || (matches!(kind(index), Some(TokenType::ALL | TokenType::DISTINCT))
                    && is_set_op_kw(index - 1))
                || (text(index).is_some_and(|s| s.eq_ignore_ascii_case("NAME"))
                    && text(index - 1).is_some_and(|s| s.eq_ignore_ascii_case("BY"))
                    && (is_set_op_kw(index - 2)
                        || (matches!(kind(index - 2), Some(TokenType::ALL | TokenType::DISTINCT))
                            && is_set_op_kw(index - 3))))
        };
        // A query's `(` follows these; a column list's follows a name or `BY`.
        let opens = |index: isize| {
            index == 0
                || matches!(
                    kind(index - 1),
                    Some(
                        TokenType::FROM
                            | TokenType::JOIN
                            | TokenType::L_PAREN
                            | TokenType::ALIAS
                            | TokenType::SEMICOLON
                    )
                )
                || is_set_op_before(index - 1)
        };
        if !(self.index == 0
            || self.prev_type() == TokenType::SEMICOLON
            || is_set_op_before(self.index - 1)
            || (self.prev_type() == TokenType::L_PAREN && opens(self.index - 1)))
        {
            return false;
        }
        // `USING 'cmd' AS (table STRING)` is a column list.
        if kind(self.index - 2) == Some(TokenType::ALIAS)
            && kind(self.index - 4) == Some(TokenType::USING)
        {
            return false;
        }
        let mut end = self.index + 2;
        while kind(end) == Some(TokenType::DOT) {
            end += 2;
        }
        matches!(
            kind(end),
            None | Some(
                TokenType::SEMICOLON
                    | TokenType::R_PAREN
                    | TokenType::ORDER_BY
                    | TokenType::LIMIT
                    | TokenType::OFFSET
                    | TokenType::PIPE_GT
                    | TokenType::UNION
                    | TokenType::INTERSECT
                    | TokenType::EXCEPT
            )
        ) || self.dialect.data.name == "databricks"
            && usize::try_from(end).is_ok_and(|end| self.opens_bar_operator(end))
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

    fn dispatch_token_entry(&mut self, table: Table, token_type: TokenType, token: &Token) -> Res {
        let found = match table {
            Table::Primary => self.tables.primary_parsers.get(token_type),
            Table::String => self.tables.string_parsers.get(token_type),
            _ => self.tables.numeric_parsers.get(token_type),
        };
        match found {
            Some((_, Some(parse))) => parse(self, token),
            _ => Err(crate::parsers::not_ported(
                table,
                Key::Token(token_type),
                found.map(|(e, _)| e),
            )),
        }
    }

    fn parse_token_entry(&mut self, table: Table, token_type: TokenType) -> Res {
        let token = self.prev().clone();
        self.dispatch_token_entry(table, token_type, &token)
    }

    /// PostgreSQL: a literal goes on in a next one after a newline (docs/fixes.md).
    pub(crate) fn join_continued_strings(&mut self, node: Option<NodeId>) {
        let Some(node) = node.filter(|_| matches!(self.dialect.data.name, "postgres" | "redshift"))
        else {
            return;
        };
        while self.curr_type() == TokenType::STRING
            && self
                .sql_between(self.prev().end + 1, self.curr().start)
                .contains('\n')
        {
            self.advance();
            let mut part = self.prev_text();
            // Every part of an `E'..'` reads its escapes.
            if self.ast[node].kind == Kind::ByteString {
                let written = self.sql_between(self.prev().start, self.prev().end + 1);
                if let Ok(tokens) = self.dialect.tokenize(&format!("E{written}"))
                    && let [token] = &tokens[..]
                {
                    part = token.text.to_string();
                }
            }
            let text = [self.ast.text(node, "this"), &part].concat();
            self.ast.set(node, "this", text);
        }
    }

    pub(crate) fn parse_primary_token(&mut self, token: &Token) -> Res {
        self.dispatch_token_entry(Table::Primary, token.token_type, token)
    }

    fn is_primary(&self, token_type: TokenType) -> bool {
        self.tables.primary_parsers.contains(token_type)
    }

    // py: parser.py::Parser._parse_primary
    pub fn parse_primary_base(&mut self) -> Res {
        self.reach("_parse_primary");
        let token_type = self.curr_type();
        if self.is_primary(token_type) {
            self.advance();
            let primary = self.parse_token_entry(Table::Primary, token_type)?;

            // `'a' r'b'` is one more adjacent literal (docs/fixes.md).
            let string = |t| matches!(t, TokenType::STRING | TokenType::RAW_STRING);
            if string(token_type) {
                let mut expressions: Vec<NodeId> = primary.into_iter().collect();
                while string(self.curr_type()) {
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
                    return node!(self, Kind::Concat, expressions, coalesce).map(Some);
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
        let is_simplified_pivot = matches!(self.curr_type(), TokenType::PIVOT | TokenType::UNPIVOT)
            && matches!(
                self.next_type(),
                TokenType::VAR
                    | TokenType::IDENTIFIER
                    | TokenType::L_PAREN
                    | TokenType::SELECT
                    | TokenType::FROM
                    | TokenType::VALUES
            );
        let expressions = if is_simplified_pivot {
            let unpivot = self.curr_type() == TokenType::UNPIVOT;
            self.advance();
            self.parse_simplified_pivot(unpivot.then_some(true))?
                .into_iter()
                .collect()
        } else {
            match self.parse_select(SelectArgs::default())? {
                Some(query) => vec![query],
                None => self.parse_expressions()?,
            }
        };

        let first = expressions.first().copied();
        let this = if first.is_none() && self.peek(TokenType::R_PAREN) {
            Some(node!(self, Kind::Tuple)?)
        } else if expressions.len() > 1 || self.prev_type() == TokenType::COMMA {
            Some(node!(self, Kind::Tuple, expressions)?)
        } else if let Some(query) = first
            && self
                .ast
                .is_any(query, &[Kind::Select, Kind::SetOperation, Kind::Pivot])
        {
            self.parse_subquery(Some(query), false)?
        } else if let Some(query) = first
            && self.ast.is_any(query, &[Kind::Subquery, Kind::Values])
        {
            let query = self.parse_set_operations(Some(query))?;
            let query = self.parse_query_modifiers(query)?;
            self.parse_subquery(query, false)?
        } else {
            Some(node!(self, Kind::Paren, this = first)?)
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

        // A number after a dot is an identifier if digit-prefixed names are allowed.
        if after_dot
            && let Some(literal) = field
            && self.ast.is(literal, Kind::Literal)
            && self.ast.is_number(literal)
        {
            let mut name = self.ast.name(literal).to_owned();
            if self.is_connected() && self.parse_var(true, None, false)?.is_some() {
                name.push_str(&self.prev().text);
            }
            let identifier = make!(self.ast, Kind::Identifier, this = name, quoted = true);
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
        let json_path = node!(self, Kind::JSONPath, expressions = std::mem::take(path))?;
        let requires_json = self.flags.json_extract_requires_json_expression;
        let extract = node!(
            self,
            Kind::JSONExtract,
            this,
            expression = json_path,
            variant_extract = true,
            requires_json
        )?;
        self.note_spark(extract);
        path.push(make!(self.ast, Kind::JSONPathRoot));
        Ok(Some(extract))
    }

    /// A key of a `:` path.
    fn parse_variant_key(&mut self) -> Res {
        let tokens = TokenSet::new(&[TokenType::SELECT]);
        let Some(key) = self.parse_id_var(true, Some(tokens))? else {
            return Ok(None);
        };
        let quoted = self.ast.is(key, Kind::Identifier) && self.ast.get(key, "quoted").truthy();
        let name = self.ast.name(key).to_owned();
        Ok(Some(make!(
            self.ast,
            Kind::JSONPathKey,
            this = name,
            quoted
        )))
    }

    // py: parser.py::Parser._parse_colon_as_variant_extract
    pub fn parse_colon_as_variant_extract(&mut self, this: Option<NodeId>) -> Res {
        self.reach("_parse_colon_as_variant_extract");
        let mut this = this;
        let mut path = vec![make!(self.ast, Kind::JSONPathRoot)];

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
                        path.push(make!(
                            self.ast,
                            Kind::JSONPathKey,
                            this = name,
                            quoted = true
                        ));
                    } else if self.ast.is_star(bracket) {
                        let wildcard = make!(self.ast, Kind::JSONPathWildcard);
                        path.push(make!(self.ast, Kind::JSONPathSubscript, this = wildcard));
                    } else if self.ast.is_number(bracket) {
                        let index = match self.ast.to_py(bracket)? {
                            PyScalar::Int(digits) => digits
                                .parse()
                                .map_or_else(|_| Value::BigInt(digits), Value::Int),
                            _ => {
                                return Err(not_ported(
                                    "parser.py::Parser._parse_colon_as_variant_extract (Decimal)",
                                ));
                            }
                        };
                        path.push(make!(self.ast, Kind::JSONPathSubscript, this = index));
                    } else {
                        this = self.build_json_extract(Ok(this), &mut path)?;
                        let access = node!(
                            self,
                            Kind::Bracket,
                            this,
                            expressions = vec![bracket],
                            json_access = true
                        )?;
                        this = Some(access);
                    }
                } else if self.match_(TokenType::DCOLON) {
                    this = self.build_json_extract(Ok(this), &mut path)?;
                    match self.parse_types(false, false, true, false)? {
                        Some(to) => {
                            let cast = node!(self, Kind::Cast, this, to)?;
                            self.note_cast(cast);
                            this = Some(cast);
                        }
                        None => self.raise_error("Expected type after '::'")?,
                    }
                } else {
                    break;
                }
            }
        }

        this = self.build_json_extract(Ok(this), &mut path)?;
        // Databricks' `v:a?::INT`
        if self.curr_type() == TokenType::QDCOLON {
            this = self.parse_column_ops(this)?;
        }
        Ok(this)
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
        let tables = self.tables;
        let mut head = [None; 4];
        let mut head_len = 0usize;
        let mut tail: Vec<NodeId> = Vec::new();
        let mut all_comments: Vec<String> = Vec::new();

        while self.match_set(&flags.identifier_tokens) {
            let prev = self.prev();
            // CONNECT BY adds PRIOR to the no-paren functions.
            if head_len == 0
                && (self.prior_is_function && prev.text.eq_ignore_ascii_case("PRIOR")
                    || tables
                        .no_paren_function_parsers
                        .get_ci(&prev.text)
                        .is_some())
            {
                self.retreat(index);
                return Ok(None);
            }

            let (line, col, start, end) = (prev.line, prev.col, prev.start, prev.end);
            let quoted = prev.token_type == TokenType::IDENTIFIER;
            let text = prev.text.clone();
            let had_comments = !self.prev_comments.is_empty();
            let mut comments = if had_comments {
                std::mem::take(&mut self.prev_comments)
            } else {
                Vec::new()
            };

            let has_dot = self.match_(TokenType::DOT);
            let next = self.curr_type();
            if !has_dot {
                if tables.column_operators.contains(next)
                    || flags.column_postfix_tokens.contains(next)
                {
                    self.retreat(index);
                    return Ok(None);
                }
            } else if !flags.identifier_tokens.contains(next) {
                self.retreat(index);
                return Ok(None);
            }

            if has_dot && !self.prev_comments.is_empty() {
                comments.extend(self.prev_comments.iter().cloned());
            }
            if !comments.is_empty() {
                all_comments.append(&mut comments);
                self.prev_comments.clear();
            }

            let part = make!(self.ast, Kind::Identifier, this = text, quoted);
            self.update_positions_raw(part, line, col, start, end);
            let part = self.finish(part, Vec::new())?;
            if head_len < 4 {
                head[head_len] = Some(part);
                head_len += 1;
            } else {
                tail.push(part);
            }

            if !has_dot {
                break;
            }
        }

        // The last parts name the column; more than four parts make a Dot chain.
        let mut column = match head {
            [None, ..] => return Ok(None),
            [Some(p0), None, ..] => self.ast.create(Kind::Column, [("this", p0.into())]),
            [Some(p0), Some(p1), None, ..] => self
                .ast
                .create(Kind::Column, [("this", p1.into()), ("table", p0.into())]),
            [Some(p0), Some(p1), Some(p2), None] => self.ast.create(
                Kind::Column,
                [("this", p2.into()), ("table", p1.into()), ("db", p0.into())],
            ),
            [Some(p0), Some(p1), Some(p2), Some(p3)] => self.ast.create(
                Kind::Column,
                [
                    ("this", p3.into()),
                    ("table", p2.into()),
                    ("db", p1.into()),
                    ("catalog", p0.into()),
                ],
            ),
        };
        for part in tail {
            column = make!(self.ast, Kind::Dot, this = column, expression = part);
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
            let id = make!(self.ast, Kind::Column, this = identifier);
            this = Some(self.finish(id, comments)?);
        }
        Ok(this)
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
            let Some(op) = self.tables.column_operators.get(op_token) else {
                break;
            };
            let has_op = op != Entry::Null;
            self.advance();
            let op_comments = std::mem::take(&mut self.prev_comments);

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
                    let id = make!(self.ast, Kind::Identifier, this = name);
                    field = Some(self.finish(id, comments)?);
                }
            }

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
                let id = make!(self.ast, Kind::Column, this = field, table, db, catalog);
                this = Some(self.finish(id, comments)?);
            } else if let Some(window) = field
                && self.ast.is(window, Kind::Window)
            {
                let function = self.ast.get(window, "this").clone();
                let dot = node!(self, Kind::Dot, this, expression = function)?;
                self.ast.set(window, "this", dot);
                this = Some(window);
            } else {
                this = Some(node!(self, Kind::Dot, this, expression = field)?);
            }

            if let (Some(node), Some(target)) = (field, this)
                && !self.ast[node].comments.is_empty()
            {
                let comments = self.ast.pop_comments(node);
                self.ast.add_comments(target, &comments, false);
            }
            if let Some(target) = this
                && !op_comments.is_empty()
            {
                self.ast.add_comments(target, &op_comments, false);
            }

            this = self.parse_bracket(this)?;
        }
        Ok(this)
    }

    pub(crate) fn parse_column_operator(
        &mut self,
        op: Entry<crate::dialects::ParserClass>,
        op_token: TokenType,
        this: Option<NodeId>,
        field: Option<NodeId>,
    ) -> Res {
        let key = Key::Token(op_token);
        let parse = ported(Some(op), Table::ColumnOperator, key, |port| {
            (port.column_operator)(op_token)
        })?;
        parse(self, this, field)
    }

    pub fn parse_id_var_default(&mut self) -> Res {
        self.parse_id_var(true, None)
    }

    // py: parser.py::Parser._parse_id_var
    pub fn parse_id_var_base(&mut self, any_token: bool, tokens: Option<TokenSet>) -> Res {
        self.reach("_parse_id_var");
        let mut expression = self.parse_identifier()?;
        let tokens = tokens.unwrap_or(self.flags.id_var_tokens);
        if expression.is_none()
            && !self.reserved()
            && ((any_token && self.advance_any(false)) || self.match_set(&tokens))
        {
            let quoted = self.prev_type() == TokenType::STRING;
            expression = Some(self.identifier_expression(Some(quoted))?);
        }
        Ok(expression)
    }

    // py: parser.py::Parser._identifier_expression
    pub fn identifier_expression(&mut self, quoted: Option<bool>) -> Res<NodeId> {
        let prev = self.prev();
        let (line, col, start, end) = (prev.line, prev.col, prev.start, prev.end);
        let text = prev.text.clone();
        let id = make!(self.ast, Kind::Identifier, this = text, quoted);
        self.update_positions_raw(id, line, col, start, end);
        self.finish(id, Vec::new())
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
                upper_text(&self.prev().text)
            } else {
                self.prev().text.clone()
            };
            return node!(self, Kind::Var, this = name).map(Some);
        }
        self.parse_placeholder()
    }

    // py: parser.py::Parser._parse_string
    pub fn parse_string_base(&mut self) -> Res {
        self.reach("_parse_string");
        let token_type = self.curr_type();
        if self.tables.string_parsers.contains(token_type) {
            self.advance();
            return self.parse_token_entry(Table::String, token_type);
        }
        self.parse_placeholder()
    }

    // py: parser.py::Parser._parse_number
    pub fn parse_number(&mut self) -> Res {
        let token_type = self.curr_type();
        if self.tables.numeric_parsers.contains(token_type) {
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
        let star = node!(self, Kind::Star, ilike, except_ = except, replace, rename)?;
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
        if let Some((entry, fun)) = self.tables.placeholder_parsers.get(token_type) {
            let parse = match (entry, fun) {
                (Entry::Null, _) => None,
                (_, Some(parse)) => Some(parse),
                (entry, None) => {
                    return Err(crate::parsers::not_ported(
                        Table::Placeholder,
                        Key::Token(token_type),
                        Some(entry),
                    ));
                }
            };
            if let Some(parse) = parse {
                self.advance();
                if let Some(placeholder) = self.nested(parse)? {
                    return Ok(Some(placeholder));
                }
                self.retreat(self.index - 1);
            }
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
        node!(self, Kind::Parameter, this).map(Some)
    }

    // py: parser.py::Parser._parse_bracket
    pub fn parse_bracket_base(&mut self, this: Option<NodeId>) -> Res {
        self.reach("_parse_bracket");
        let flags = self.flags;
        if !self.match_set(&flags.brackets) {
            return Ok(this);
        }

        let parse_map = flags.map_keys_are_arbitrary_expressions && {
            let at = self.index - 2;
            let at = if at < 0 {
                at + self.tokens.len() as isize
            } else {
                at
            };
            upper_is(&self.token(at).text, "MAP")
        };

        let bracket_kind = self.prev_type();

        if bracket_kind == TokenType::L_BRACE && self.curr_type() == TokenType::VAR {
            let name = self.curr().text.to_lowercase();
            if flags.odbc_datetime_literals.iter().any(|(k, _)| *k == name) {
                return self.parse_odbc_datetime_literal();
            }
        }

        // `a.array[1]` subscripts a column; only the bare word starts a constructor.
        let bare = this
            .filter(|&this| !self.ast.is(this, Kind::Dot) && !self.ast.get(this, "table").truthy());
        let constructor = bare.and_then(|this| {
            let name = self.ast.name(this);
            with_upper(name, |upper| {
                flags
                    .array_constructors
                    .iter()
                    .find(|(k, _)| *k == upper)
                    .map(|(_, kind)| *kind)
            })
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
            // the comment on `}` is the literal's: its last pair would drop it
            let comments = std::mem::take(&mut self.prev_comments);
            let pairs = self.kv_to_prop_eq(expressions, parse_map)?;
            self.prev_comments = comments;
            node!(self, Kind::Struct, expressions = pairs)?
        } else if let Some(this) = this {
            if let Some(kind) = constructor {
                let array = self.build_array_constructor(kind, expressions, bracket_kind);
                // those of the word `ARRAY` and of `]`, which no other node would keep
                let comments = self.ast.pop_comments(this);
                self.ast.add_comments(array, &comments, false);
                self.add_comments(Some(array));
                return Ok(Some(array));
            }
            let bracket = make!(self.ast, Kind::Bracket, this, expressions);
            if self.dialect.index_offset != 0 {
                let offset = self.dialect.index_offset;
                self.ast.set(bracket, "source_offset", offset);
                // DuckDB counts a negative index from the end
                if self.dialect.data.name == "duckdb"
                    && let &[Value::Node(index)] = self.ast.expressions(bracket)
                    && self.ast.is_any(index, &[Kind::Neg, Kind::Paren])
                {
                    self.ast[bracket].meta.insert(FROM_DUCKDB.into(), true);
                }
            } else {
                // the generator guesses the type of an unknown `x[0]` from these, not from BigQuery
                self.note_spark(bracket);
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
        let array = make!(self.ast, kind, expressions = args);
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
        node!(self, Kind::Slice, this, expression = end, step).map(Some)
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
        let expression = node!(self, *kind, this)?;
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
        let node = make!(
            self.ast,
            Kind::HexString,
            this = token.text.as_str(),
            is_integer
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
        node!(self, Kind::Schema, this, expressions = args).map(Some)
    }

    // py: parser.py::Parser._parse_column_def
    pub fn parse_column_def_base(&mut self, this: Option<NodeId>, computed_column: bool) -> Res {
        self.reach("_parse_column_def");
        // Column defs are identifiers, not columns.
        let this = match this {
            Some(column) if self.ast.is(column, Kind::Column) => self.ast.child(column, "this"),
            this => this,
        };

        if !computed_column {
            self.match_(TokenType::ALIAS);
        }

        let mut kind = self.parse_types(false, true, true, false)?;

        if self.match_text_seq(&["FOR", "ORDINALITY"]) {
            return node!(self, Kind::ColumnDef, this, ordinality = true).map(Some);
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
                true => Some(make!(self.ast, Kind::Var, this = "AUTO")),
                false => self.parse_types(false, false, true, false)?,
            };
            let not_null = self.match_pair(TokenType::NOT, TokenType::NULL);
            let computed = make!(
                self.ast,
                Kind::ComputedColumnConstraint,
                this = expression,
                persisted,
                data_type,
                not_null
            );
            constraints.push(node!(self, Kind::ColumnConstraint, kind = computed)?);
        } else if kind.is_none() && (self.peek(TokenType::IN) || self.peek(TokenType::OUT)) {
            let input = self.match_(TokenType::IN);
            let output = self.match_(TokenType::OUT);
            let in_out = node!(self, Kind::InOutColumnConstraint, input_ = input, output)?;
            constraints.push(in_out);
            kind = self.parse_types(false, false, true, false)?;
        } else if kind.is_some()
            && self.peek(TokenType::ALIAS)
            && (!self.flags.wrapped_transform_column_constraint
                || self.next_type() == TokenType::L_PAREN)
        {
            self.advance();
            let mut this = self.parse_disjunction()?;
            // `AS (x) NOT NULL` ends in a column constraint, not in a negated `x IS NULL`
            if self.index >= 3
                && self.token(self.index - 3).token_type == TokenType::R_PAREN
                && self.token(self.index - 2).token_type == TokenType::NOT
                && self.token(self.index - 1).token_type == TokenType::NULL
                && let Some(negated) = this.filter(|&node| self.ast.is(node, Kind::Not))
                && let Some(is) = self.ast.child(negated, "this")
            {
                this = self.ast.child(is, "this");
                self.retreat(self.index - 2);
            }
            let persisted =
                self.match_texts(&["STORED", "VIRTUAL"]) && self.prev_upper() == "STORED";
            let computed = make!(self.ast, Kind::ComputedColumnConstraint, this, persisted);
            constraints.push(node!(self, Kind::ColumnConstraint, kind = computed)?);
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
            position = Some(node!(
                self,
                Kind::ColumnPosition,
                this = column,
                position = pos
            )?);
        }

        node!(self, Kind::ColumnDef, this, kind, constraints, position).map(Some)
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
            && self.curr_matches_text()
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
            return node!(self, Kind::ColumnConstraint, this, kind).map(Some);
        }

        if self.match_(TokenType::CHARACTER_SET) || self.match_pair(TokenType::CHAR, TokenType::SET)
        {
            let value = self.parse_var_or_string(false)?;
            let kind = node!(self, Kind::CharacterSetColumnConstraint, this = value)?;
            return node!(self, Kind::ColumnConstraint, this, kind).map(Some);
        }

        Ok(this)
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
