//! The operator precedence chain: from assignment down to unary, predicates and intervals.

use super::statement::SelectArgs;
use super::{Parser, Res, token_get};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::{Entry, IsPredicatePrecedence};
use crate::expressions::Name;
use crate::not_ported;
use crate::parsers::{Key, Table};
use crate::tokens::TokenType;

hooks! { expr;
    negate_range => negate_range_base(this: Option<NodeId>) -> Res;
    parse_expression => parse_expression_base() -> Res;
    parse_alias => parse_alias_base(this: Option<NodeId>, explicit: bool) -> Res;
    parse_assignment => parse_assignment_base() -> Res;
    parse_disjunction => parse_disjunction_base() -> Res;
    parse_conjunction => parse_conjunction_base() -> Res;
    parse_equality => parse_equality_base(parse_is: bool) -> Res;
    parse_comparison => parse_comparison_base(this: Option<NodeId>) -> Res;
    parse_range => parse_range_base(this: Option<NodeId>, parse_is: bool) -> Res;
    parse_range_rhs => parse_range_rhs_base() -> Res;
    parse_in => parse_in_base(this: Option<NodeId>, alias: bool) -> Res;
    parse_bitwise => parse_bitwise_base() -> Res;
    parse_term => parse_term_base(parse_mod: bool) -> Res;
    parse_factor => parse_factor_base(parse_mod: bool) -> Res;
    parse_exponent => parse_exponent_base() -> Res;
    parse_unary => parse_unary_base() -> Res;
    parse_type => parse_type_base(parse_interval: bool, fallback_to_identifier: bool) -> Res;
    parse_interval => parse_interval_base(require_interval: bool, parse_function_unit: bool) -> Res;
    parse_interval_span => parse_interval_span_base(this: NodeId, parse_function_unit: bool) -> Res;
    parse_is => parse_is_base(this: Option<NodeId>) -> Res;
    parse_is_rhs => parse_is_rhs_base(distinct: bool) -> Res;
    parse_factor_operand => parse_factor_operand_base() -> Res;
    parse_operator_entry => parse_operator_entry_base(this: Option<NodeId>) -> Res;
    parse_type_literal => parse_type_literal_base(dtype: DType, this: Option<NodeId>, data_type: NodeId) -> Res;
}

/// `INTERVAL_STRING_RE.search`: the match and its sign, value and unit.
// py: expressions/builders.py::INTERVAL_STRING_RE
struct IntervalString<'a> {
    whole: &'a str,
    sign: Option<char>,
    value: &'a str,
    unit: &'a str,
}

fn interval_string(text: &str) -> Option<IntervalString<'_>> {
    let digits = |s: &str| s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    // The leftmost start at which the pattern matches
    text.char_indices().find_map(|(start, _)| {
        let mut rest = text[start..].trim_start();
        if let Some(after) = rest.strip_prefix('@') {
            rest = after.trim_start();
        }
        let sign = rest.chars().next().filter(|c| matches!(c, '+' | '-'));
        if sign.is_some() {
            rest = rest[1..].trim_start();
        }
        let mut length = digits(rest);
        if length == 0 {
            return None;
        }
        if let Some(fraction) = rest[length..].strip_prefix('.')
            && digits(fraction) > 0
        {
            length += 1 + digits(fraction);
        }
        let (value, rest) = rest.split_at(length);
        let rest = rest.trim_start();
        let letters = rest.len()
            - rest
                .trim_start_matches(|c: char| c.is_ascii_alphabetic())
                .len();
        if letters == 0 {
            return None;
        }
        let (unit, rest) = rest.split_at(letters);
        let end = text.len() - rest.trim_start().len();
        Some(IntervalString {
            whole: &text[start..end],
            sign,
            value,
            unit,
        })
    })
}

/// `INTERVAL_DAY_TIME_RE.match`: `\s*-?\s*\d+(?:\.\d+)?\s+` followed by a time.
// py: expressions/builders.py::INTERVAL_DAY_TIME_RE
fn is_day_time_interval(text: &str) -> bool {
    let digits = |s: &str| s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let rest = text.trim_start();
    let rest = rest.strip_prefix('-').unwrap_or(rest).trim_start();
    let mut length = digits(rest);
    if length == 0 {
        return false;
    }
    if let Some(fraction) = rest[length..].strip_prefix('.')
        && digits(fraction) > 0
    {
        length += 1 + digits(fraction);
    }
    let rest = &rest[length..];
    let time = rest.trim_start();
    if time.len() == rest.len() {
        return false;
    }
    // `(?:-?(?:\d+:)?\d+:\d+(?:\.\d+)?|-?(?:\d+:){1,2}|:)`
    let unsigned = time.strip_prefix('-').unwrap_or(time);
    let first = digits(unsigned);
    (first > 0 && unsigned[first..].starts_with(':')) || time.starts_with(':')
}

/// `str(literal.to_py())` of a numeric literal, for the forms Python writes back unchanged
/// apart from leading zeros.
fn number_text(text: &str, negative: bool) -> Option<String> {
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (text, None),
    };
    let is_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if !is_digits(whole) || !fraction.is_none_or(is_digits) || text == "." || text.is_empty() {
        return None;
    }
    let whole = whole.trim_start_matches('0');
    let whole = if whole.is_empty() { "0" } else { whole };
    let mut result = whole.to_owned();
    if let Some(fraction) = fraction.filter(|fraction| !fraction.is_empty()) {
        // Below 1e-6 `Decimal` switches to exponent notation
        if whole == "0" && fraction.bytes().take_while(|&b| b == b'0').count() >= 6 {
            return None;
        }
        result = format!("{result}.{fraction}");
    }
    let is_zero = result.bytes().all(|b| matches!(b, b'0' | b'.'));
    if negative && !(is_zero && fraction.is_none()) {
        result.insert(0, '-');
    }
    Some(result)
}

impl Parser {
    // py: parser.py::Parser._parse_expression
    pub fn parse_expression_base(&mut self) -> Res {
        self.reach("_parse_expression");
        let this = self.parse_assignment()?;
        self.parse_alias(this, false)
    }

    // py: parser.py::Parser._parse_expressions
    pub fn parse_expressions(&mut self) -> Res<Vec<NodeId>> {
        self.parse_csv(|parser| parser.parse_expression())
    }

    // py: parser.py::Parser._parse_alias
    pub fn parse_alias_base(&mut self, this: Option<NodeId>, explicit: bool) -> Res {
        self.reach("_parse_alias");
        // In some dialects, LIMIT and OFFSET can act as both identifiers and keywords (clauses)
        if self.can_parse_limit_or_offset()? {
            return Ok(this);
        }
        // WINDOW is in ID_VAR_TOKENS, so it needs to be excluded from alias parsing
        if self.can_parse_named_window() || self.can_parse_insert() {
            return Ok(this);
        }

        let any_token = self.match_(TokenType::ALIAS);
        let mut comments = self.prev_comments.clone();

        if explicit && !any_token {
            return Ok(this);
        }

        if self.match_(TokenType::L_PAREN) {
            let expressions = self.parse_csv(|parser| parser.parse_id_var(any_token, None))?;
            let id = self.ast.create(
                Kind::Aliases,
                [("this", this.into()), ("expressions", expressions.into())],
            );
            let aliases = self.finish(id, comments)?;
            self.match_r_paren(Some(aliases))?;
            return Ok(Some(aliases));
        }

        let tokens = self.flags.alias_tokens;
        let mut alias = self.parse_id_var(any_token, Some(tokens))?;
        if alias.is_none() && self.flags.string_aliases {
            alias = self.parse_string_as_identifier();
        }

        let Some(alias) = alias else {
            return Ok(this);
        };
        comments.extend(self.ast.pop_comments(alias));
        let id = self.ast.create(
            Kind::Alias,
            [("this", this.into()), ("alias", alias.into())],
        );
        let aliased = self.finish(id, comments)?;

        // Moves the comment next to the alias in `expr /* comment */ AS alias`
        if self.ast[aliased].comments.is_empty()
            && let Some(column) = self.ast.child(aliased, "this")
            && !self.ast[column].comments.is_empty()
        {
            self.ast[aliased].comments = self.ast.pop_comments(column);
        }
        Ok(Some(aliased))
    }

    /// `klass(this=this, expression=parse())` for one left associative operator.
    fn binary(
        &mut self,
        kind: Kind,
        this: Option<NodeId>,
        expression: Option<NodeId>,
        comments: Vec<String>,
    ) -> Res {
        let id = self.ast.create(
            kind,
            [("this", this.into()), ("expression", expression.into())],
        );
        self.finish(id, comments).map(Some)
    }

    // py: parser.py::Parser._parse_assignment
    pub fn parse_assignment_base(&mut self) -> Res {
        self.reach("_parse_assignment");
        let mut this = self.parse_disjunction()?;
        let flags = self.flags;
        if this.is_none() && token_get(flags.assignment, self.next_type()).is_some() {
            // This allows us to parse <non-identifier token> := <expr>
            let name = self.advance_any(true).then(|| self.prev_text());
            this = Some(self.ast.column(
                Name::Str(name.as_deref().unwrap_or("")),
                [None; 3],
                &[],
                None,
                true,
            )?);
        }

        while let Some(kind) = token_get(flags.assignment, self.curr_type()) {
            self.advance();
            if let Some(column) = this
                && self.ast.is(column, Kind::Column)
                && self.ast.parts(column)?.len() == 1
            {
                this = self.ast.child(column, "this");
            }
            let comments = self.prev_comments.clone();
            let value = self.nested(|parser| parser.parse_assignment())?;
            this = self.binary(kind, this, value, comments)?;
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_disjunction
    pub fn parse_disjunction_base(&mut self) -> Res {
        let mut this = self.parse_conjunction()?;
        let flags = self.flags;
        while let Some(kind) = token_get(flags.disjunction, self.curr_type()) {
            self.advance();
            let comments = self.prev_comments.clone();
            let expression = self.parse_conjunction()?;
            this = self.binary(kind, this, expression, comments)?;
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_conjunction
    pub fn parse_conjunction_base(&mut self) -> Res {
        self.reach("_parse_conjunction");
        let mut this = self.parse_equality(true)?;
        let flags = self.flags;
        while let Some(kind) = token_get(flags.conjunction, self.curr_type()) {
            self.advance();
            let comments = self.prev_comments.clone();
            let expression = self.parse_equality(true)?;
            this = self.binary(kind, this, expression, comments)?;
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_equality
    pub fn parse_equality_base(&mut self, parse_is: bool) -> Res {
        self.reach("_parse_equality");
        let mut this = self.parse_comparison(None)?;
        let flags = self.flags;
        loop {
            if let Some(kind) = token_get(flags.equality, self.curr_type()) {
                self.advance();
                let comments = self.prev_comments.clone();
                let expression = self.parse_comparison(None)?;
                this = Some(self.build_predicate(kind, this, expression, comments, false)?);
            } else if parse_is && self.is_predicate_ahead() {
                let index = self.index;
                let range = self.parse_range(this, true)?;
                this = self.parse_comparison(range)?;
                if self.index == index {
                    break;
                }
            } else {
                break;
            }
        }
        Ok(this)
    }

    // py: parser.py::Parser._build_predicate
    pub fn build_predicate(
        &mut self,
        kind: Kind,
        this: Option<NodeId>,
        expression: Option<NodeId>,
        comments: Vec<String>,
        negate: bool,
    ) -> Res<NodeId> {
        const IS_PREDICATES: [Kind; 3] = [Kind::Is, Kind::NullSafeEQ, Kind::NullSafeNEQ];
        let flags = self.flags;
        let mut this = this;
        let mut expression = expression;
        let paren = |parser: &mut Self, node: NodeId| {
            parser.ast.create(Kind::Paren, [("this", node.into())])
        };

        if IS_PREDICATES.contains(&kind) {
            if let Some(node) = this {
                let exact = self.ast[node].kind;
                if self
                    .ast
                    .is_any(node, &[Kind::Connector, Kind::Not, Kind::NullSafeNEQ])
                    || flags.equality.iter().any(|(_, kind)| *kind == exact)
                    || flags.comparison.iter().any(|(_, kind)| *kind == exact)
                    || (kind != Kind::Is && self.ast.is(node, Kind::Is))
                {
                    this = Some(paren(self, node));
                }
            }
            if let Some(node) = expression
                && self.ast.is_any(
                    node,
                    &[Kind::Predicate, Kind::Connector, Kind::Not, Kind::Escape],
                )
            {
                expression = Some(paren(self, node));
            }
        } else {
            let is_predicate = |parser: &Self, node: NodeId| {
                let inner = match parser.ast.is(node, Kind::Not) {
                    true => parser.ast.child(node, "this"),
                    false => Some(node),
                };
                inner.is_some_and(|inner| parser.ast.is_any(inner, &IS_PREDICATES))
            };
            if let Some(node) = this
                && is_predicate(self, node)
            {
                this = Some(paren(self, node));
            }
            if let Some(node) = expression
                && is_predicate(self, node)
            {
                expression = Some(paren(self, node));
            }
        }

        let predicate = self.ast.create(
            kind,
            [("this", this.into()), ("expression", expression.into())],
        );
        if negate {
            self.ast.set(predicate, "negate", true);
        }
        self.finish(predicate, comments)
    }

    // py: parser.py::Parser._is_predicate_ahead
    fn is_predicate_ahead(&self) -> bool {
        if self.flags.is_predicate_precedence == IsPredicatePrecedence::High
            || !self.flags.is_predicate_tokens.contains(self.curr_type())
        {
            return false;
        }
        // NOT only leads a predicate here in the postfix `x NOT NULL` form
        self.curr_type() != TokenType::NOT || self.next_type() == TokenType::NULL
    }

    // py: parser.py::Parser._parse_comparison
    pub fn parse_comparison_base(&mut self, this: Option<NodeId>) -> Res {
        let mut this = match this {
            Some(this) => Some(this),
            None => self.parse_range(None, false)?,
        };
        let flags = self.flags;
        while let Some(kind) = token_get(flags.comparison, self.curr_type()) {
            self.advance();
            let comments = self.prev_comments.clone();
            let expression = self.parse_range(None, false)?;
            this = Some(self.build_predicate(kind, this, expression, comments, false)?);
        }
        Ok(this)
    }

    /// `token_type in self.RANGE_PARSERS`.
    pub(crate) fn is_range_token(&self, token_type: TokenType) -> bool {
        self.class
            .entry(|flags| flags.range_parsers, &token_type)
            .is_some()
    }

    // py: parser.py::Parser._parse_range
    pub fn parse_range_base(&mut self, this: Option<NodeId>, parse_is: bool) -> Res {
        self.reach("_parse_range");
        let mut this = match this {
            Some(this) => Some(this),
            None => self.parse_bitwise()?,
        };
        loop {
            if !parse_is && self.is_predicate_ahead() {
                break;
            }
            let negate = self.match_(TokenType::NOT);

            let token_type = self.curr_type();
            if self.is_range_token(token_type) {
                self.advance();
                let entry = self.class.entry(|flags| flags.range_parsers, &token_type);
                let expression = self.parse_range_operator(entry, token_type, this)?;
                let Some(expression) = expression else {
                    return Ok(this);
                };
                this = Some(expression);
            } else if self.match_(TokenType::ISNULL) || (negate && self.match_(TokenType::NULL)) {
                let null = self.ast.create(Kind::Null, []);
                this = Some(self.build_predicate(Kind::Is, this, Some(null), Vec::new(), false)?);
            } else if self.match_(TokenType::NOTNULL) {
                // Postgres supports ISNULL and NOTNULL for conditions
                let null = self.ast.create(Kind::Null, []);
                if self.dialect.normalize_not_null {
                    let is = self.build_predicate(Kind::Is, this, Some(null), Vec::new(), false)?;
                    this = Some(self.expression(Kind::Not, [("this", is.into())])?);
                } else {
                    this =
                        Some(self.build_predicate(Kind::Is, this, Some(null), Vec::new(), true)?);
                }
            } else {
                if negate {
                    self.retreat(self.index - 1);
                }
                break;
            }

            if negate {
                this = self.negate_range(this)?;
            }

            // A predicate can continue after a negated one, e.g. x NOT IN (1) IN (TRUE)
            let is_not_is = this.is_some_and(|this| {
                self.ast.is(this, Kind::Not)
                    && self
                        .ast
                        .child(this, "this")
                        .is_some_and(|inner| self.ast.is(inner, Kind::Is))
            });
            if (negate || is_not_is)
                && (self.curr_type() == TokenType::NOT || self.is_range_token(self.curr_type()))
            {
                this = Some(self.expression(Kind::Paren, [("this", this.into())])?);
            }
        }
        Ok(this)
    }

    /// `RANGE_PARSERS[token_type](self, this)`.
    fn parse_range_operator(
        &mut self,
        entry: Option<Entry<crate::dialects::ParserClass>>,
        token_type: TokenType,
        this: Option<NodeId>,
    ) -> Res {
        match entry {
            Some(Entry::BinaryRange(kind, reverse_args)) => {
                self.binary_range(kind, reverse_args, this)
            }
            Some(Entry::Ported(class)) => match (crate::parsers::port(class).range)(token_type) {
                Some(parse) => parse(self, this),
                None => Err(crate::parsers::not_ported(
                    Table::Range,
                    Key::Token(token_type),
                    entry,
                )),
            },
            _ => Err(crate::parsers::not_ported(
                Table::Range,
                Key::Token(token_type),
                entry,
            )),
        }
    }

    // py: parser.py::Parser._parse_range_rhs
    pub fn parse_range_rhs_base(&mut self) -> Res {
        self.reach("_parse_range_rhs");
        self.parse_bitwise()
    }

    // py: parser.py::binary_range_parser
    pub fn binary_range(&mut self, kind: Kind, reverse_args: bool, this: Option<NodeId>) -> Res {
        let mut expression = self.parse_range_rhs()?;
        let mut this = this;
        if reverse_args {
            std::mem::swap(&mut this, &mut expression);
        }
        let range = self.binary(kind, this, expression, Vec::new())?;
        self.parse_escape(range)
    }

    // py: parser.py::Parser._negate_range
    pub fn negate_range_base(&mut self, this: Option<NodeId>) -> Res {
        self.reach("_negate_range");
        let Some(node) = this else {
            return Ok(this);
        };
        let expression = match self.ast.is(node, Kind::Escape) {
            true => self.ast.child(node, "this"),
            false => Some(node),
        };
        if let Some(like) = expression
            && self.ast.is_any(like, &[Kind::Like, Kind::ILike])
        {
            self.ast.set(like, "negate", true);
            return Ok(this);
        }
        self.expression(Kind::Not, [("this", this.into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_is
    pub fn parse_is_base(&mut self, this: Option<NodeId>) -> Res {
        self.reach("_parse_is");
        let index = self.index - 1;
        let negate = self.match_(TokenType::NOT);

        if self.match_text_seq(&["DISTINCT", "FROM"]) {
            let kind = if negate {
                Kind::NullSafeEQ
            } else {
                Kind::NullSafeNEQ
            };
            let rhs = self.parse_is_rhs(true)?;
            return self
                .build_predicate(kind, this, rhs, Vec::new(), false)
                .map(Some);
        }

        let expression = if self.match_(TokenType::JSON) {
            let flags = self.flags;
            let kind = match self.match_texts(flags.is_json_predicate_kind) {
                true => Value::from(self.prev_upper()),
                false => false.into(),
            };
            let with = if self.match_text_seq(&["WITH"]) {
                Some(true)
            } else {
                self.match_text_seq(&["WITHOUT"]).then_some(false)
            };
            let unique = self.match_(TokenType::UNIQUE);
            self.match_text_seq(&["KEYS"]);
            Some(self.expression(
                Kind::JSON,
                [
                    ("this", kind),
                    ("with_", with.into()),
                    ("unique", unique.into()),
                ],
            )?)
        } else {
            let Some(expression) = self.parse_is_rhs(false)? else {
                self.retreat(index);
                return Ok(None);
            };
            Some(expression)
        };

        let is_null = expression.is_some_and(|e| self.ast.is(e, Kind::Null));
        let result = if negate && is_null && !self.dialect.normalize_not_null {
            self.build_predicate(Kind::Is, this, expression, Vec::new(), true)?
        } else {
            let is = self.build_predicate(Kind::Is, this, expression, Vec::new(), false)?;
            match negate {
                true => self.expression(Kind::Not, [("this", is.into())])?,
                false => is,
            }
        };
        self.parse_column_ops(Some(result))
    }

    // py: parser.py::Parser._parse_is_rhs
    pub(crate) fn parse_is_rhs_base(&mut self, distinct: bool) -> Res {
        self.reach("_parse_is_rhs");
        if distinct {
            return match self.flags.is_predicate_precedence {
                IsPredicatePrecedence::Low => self.parse_equality(false),
                IsPredicatePrecedence::Equality => self.parse_comparison(None),
                IsPredicatePrecedence::Comparison => self.parse_range(None, false),
                IsPredicatePrecedence::High => self.parse_bitwise(),
            };
        }
        match self.parse_null()? {
            Some(null) => Ok(Some(null)),
            None => self.parse_bitwise(),
        }
    }

    // py: parser.py::Parser._parse_in
    pub fn parse_in_base(&mut self, this: Option<NodeId>, alias: bool) -> Res {
        self.reach("_parse_in");
        let result;
        if let Some(unnest) = self.parse_unnest(false)? {
            result =
                self.expression(Kind::In, [("this", this.into()), ("unnest", unnest.into())])?;
        } else if self.match_any(&[TokenType::L_PAREN, TokenType::L_BRACKET]) {
            let matched_l_paren = self.prev_type() == TokenType::L_PAREN;
            let each = move |parser: &mut Self| parser.parse_select_or_expression(alias);

            let expressions = if matched_l_paren && self.is_values_identifier() {
                // VALUES can be a column name or a subquery's VALUES clause
                let index = self.index;
                let expressions = self.try_parse(
                    false,
                    |e: &Vec<NodeId>| !e.is_empty(),
                    |parser| parser.parse_csv(each),
                )?;
                if expressions.is_empty()
                    || self.curr_type() != TokenType::R_PAREN
                    || expressions
                        .iter()
                        .any(|&e| self.ast.is(e, Kind::SetOperation))
                {
                    self.retreat(index);
                    self.parse_csv(|parser| parser.parse_select(SelectArgs::default()))?
                } else {
                    expressions
                }
            } else {
                self.parse_csv(each)?
            };

            result = match expressions[..] {
                [query] if self.ast.is(query, Kind::Query) => {
                    let query = self.parse_query_modifiers(Some(query))?;
                    let subquery = query
                        .map(|query| self.ast.subquery(query, None, false))
                        .transpose()?;
                    self.expression(
                        Kind::In,
                        [("this", this.into()), ("query", subquery.into())],
                    )?
                }
                _ => self.expression(
                    Kind::In,
                    [("this", this.into()), ("expressions", expressions.into())],
                )?,
            };

            if matched_l_paren {
                self.match_r_paren(Some(result))?;
            } else if !self.match_expr(TokenType::R_BRACKET, Some(result)) {
                self.raise_error("Expecting ]")?;
            }
        } else {
            let field = self.parse_column()?;
            result = self.expression(Kind::In, [("this", this.into()), ("field", field.into())])?;
        }
        Ok(Some(result))
    }

    // py: parser.py::Parser._parse_between
    pub fn parse_between(&mut self, this: Option<NodeId>) -> Res {
        let mut this = this;
        if let Some(node) = this
            && self
                .ast
                .is_any(node, &[Kind::Is, Kind::NullSafeEQ, Kind::NullSafeNEQ])
        {
            this = Some(self.ast.create(Kind::Paren, [("this", node.into())]));
        }

        let symmetric = if self.match_text_seq(&["SYMMETRIC"]) {
            Some(true)
        } else {
            self.match_text_seq(&["ASYMMETRIC"]).then_some(false)
        };

        let low = self.parse_range_rhs()?;
        self.match_(TokenType::AND);
        let high = self.parse_range_rhs()?;

        self.expression(
            Kind::Between,
            [
                ("this", this.into()),
                ("low", low.into()),
                ("high", high.into()),
                ("symmetric", symmetric.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_escape
    pub fn parse_escape(&mut self, this: Option<NodeId>) -> Res {
        if !self.match_(TokenType::ESCAPE) {
            return Ok(this);
        }
        let mut expression = self.parse_string()?;
        if expression.is_none() {
            expression = self.parse_null()?;
        }
        self.binary(Kind::Escape, this, expression, Vec::new())
    }

    // py: parser.py::Parser._parse_interval_span
    pub fn parse_interval_span_base(&mut self, this: NodeId, parse_function_unit: bool) -> Res {
        self.reach("_parse_interval_span");
        let mut this = this;
        let mut omitted = false;
        let mut fraction_in_string = false;

        if self.ast.is_string(this)
            && self.flags.supports_omitted_interval_span_unit
            && is_day_time_interval(self.ast.name(this))
        {
            let index = self.index;
            let first_unit = self.parse_var(true, None, true)?;
            let second_unit = match first_unit.is_some() && self.match_text_seq(&["TO"]) {
                true => self.parse_var(true, None, true)?,
                false => None,
            };
            omitted = !(first_unit.is_some() && second_unit.is_some());
            self.retreat(index);
        }

        let unit_index = self.index;
        let mut unit = None;
        if !omitted {
            let is_unit = self.curr_type() == TokenType::VAR
                || self
                    .dialect
                    .valid_interval_units
                    .contains(&self.curr_upper().as_str());
            if parse_function_unit && is_unit {
                unit = self.parse_function_default()?;
            }
            if unit.is_none() && is_unit {
                unit = self.parse_var(true, None, true)?;
            }
        }

        // Canonicalize to `INTERVAL '<number>' <unit>`
        if self.ast.is_number(this) {
            let negative = self.ast.is(this, Kind::Neg);
            let literal = match negative {
                true => self.ast.child(this, "this").unwrap_or(this),
                false => this,
            };
            match number_text(self.ast.name(literal), negative) {
                Some(text) => this = self.ast.string(&text),
                None => return Err(not_ported("parser.py::Parser._parse_interval_span (to_py)")),
            }
        } else if self.ast.is_string(this) {
            let name = self.ast.name(this).to_owned();
            if let Some(found) = interval_string(&name) {
                if unit.is_some() {
                    unit = None;
                    self.retreat(unit_index);
                }
                if found.whole == name {
                    let value = match found.sign {
                        Some('-') => format!("-{}", found.value),
                        _ => found.value.to_owned(),
                    };
                    this = self.ast.string(&value);
                    let unit_name = found.unit.to_uppercase();
                    unit = Some(self.expression(Kind::Var, [("this", unit_name.into())])?);
                    fraction_in_string = found.value.contains('.');
                }
            }
        }

        if self.flags.interval_spans && self.match_text_seq(&["TO"]) {
            let mut end = self.parse_function_default()?;
            if end.is_none() {
                end = self.parse_var(true, None, true)?;
            }
            unit = Some(self.expression(
                Kind::IntervalSpan,
                [("this", unit.into()), ("expression", end.into())],
            )?);
        }

        self.expression(
            Kind::Interval,
            [
                ("this", this.into()),
                ("unit", unit.into()),
                (
                    "fraction_in_string",
                    fraction_in_string.then_some(true).into(),
                ),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_interval
    pub fn parse_interval_base(
        &mut self,
        require_interval: bool,
        parse_function_unit: bool,
    ) -> Res {
        self.reach("_parse_interval");
        let index = self.index;

        if !self.match_(TokenType::INTERVAL) && require_interval {
            return Ok(None);
        }

        let this = if self.peek(TokenType::STRING) {
            self.parse_primary()?
        } else {
            self.parse_term(true)?
        };

        let this = this.filter(|&this| {
            let bare_column = self.ast.is(this, Kind::Column)
                && self.ast.text(this, "table").is_empty()
                && self
                    .ast
                    .child(this, "this")
                    .is_some_and(|name| !self.ast.get(name, "quoted").truthy());
            !(bare_column
                && self.has_curr()
                && !self
                    .dialect
                    .valid_interval_units
                    .contains(&self.curr_upper().as_str()))
        });
        let Some(this) = this else {
            self.retreat(index);
            return Ok(None);
        };

        let interval = self.parse_interval_span(this, parse_function_unit)?;
        let index = self.index;
        if self.flags.supports_multi_part_interval_add {
            self.match_(TokenType::PLUS);
        }

        // Convert INTERVAL 'val_1' unit_1 ... 'val_n' unit_n into a sum of intervals
        let next = self.next_token().text.to_uppercase();
        if matches!(self.curr_type(), TokenType::STRING | TokenType::NUMBER)
            && !self
                .flags
                .text_match_excluded_tokens
                .contains(self.next_type())
            && self.dialect.valid_interval_units.contains(&next.as_str())
        {
            let rest = self.nested(|parser| parser.parse_interval(false, parse_function_unit))?;
            return self.binary(Kind::Add, interval, rest, Vec::new());
        }

        self.retreat(index);
        Ok(interval)
    }

    // py: parser.py::Parser._parse_bitwise
    pub fn parse_bitwise_base(&mut self) -> Res {
        self.reach("_parse_bitwise");
        let mut this = self.parse_term(true)?;
        loop {
            let token_type = self.curr_type();
            let bitwise = self.class.entry(|flags| flags.bitwise, &token_type);
            if let Some(entry) = bitwise {
                self.advance();
                this = match entry {
                    Entry::Kind(kind) => {
                        let expression = self.parse_term(true)?;
                        self.binary(kind, this, expression, Vec::new())?
                    }
                    _ => self.parse_operator_entry(this)?,
                };
            } else if self.dialect.dpipe_is_string_concat && self.match_(TokenType::DPIPE) {
                let expression = self.parse_term(true)?;
                let safe = !self.dialect.strict_string_concat;
                this = Some(self.expression(
                    Kind::DPipe,
                    [
                        ("this", this.into()),
                        ("expression", expression.into()),
                        ("safe", safe.into()),
                    ],
                )?);
            } else if self.match_(TokenType::DQMARK) {
                let expressions: Vec<NodeId> = self.parse_term(true)?.into_iter().collect();
                this = Some(self.expression(
                    Kind::Coalesce,
                    [("this", this.into()), ("expressions", expressions.into())],
                )?);
            } else if self.match_pair(TokenType::LT, TokenType::LT) {
                let expression = self.parse_term(true)?;
                this = self.binary(Kind::BitwiseLeftShift, this, expression, Vec::new())?;
            } else if self.match_pair(TokenType::GT, TokenType::GT) {
                let expression = self.parse_term(true)?;
                this = self.binary(Kind::BitwiseRightShift, this, expression, Vec::new())?;
            } else if self
                .class
                .entry(|flags| flags.json_operators, &token_type)
                .is_some()
            {
                self.advance();
                this = self.parse_operator_entry(this)?;
            } else {
                break;
            }
        }
        Ok(this)
    }

    /// A `BITWISE` or `JSON_OPERATORS` entry that is a callable; the token is consumed.
    // py: parser.py::Parser._parse_bitwise
    pub fn parse_operator_entry_base(&mut self, _this: Option<NodeId>) -> Res {
        Err(not_ported("parser.py::Parser.JSON_OPERATORS"))
    }

    // py: parser.py::Parser._parse_term
    pub fn parse_term_base(&mut self, parse_mod: bool) -> Res {
        let mut this = self.parse_factor(parse_mod)?;
        let flags = self.flags;
        while let Some(kind) = token_get(flags.term, self.curr_type()) {
            self.advance();
            let comments = self.prev_comments.clone();
            let expression = self.parse_factor(parse_mod)?;
            this = self.binary(kind, this, expression, comments)?;
            if let Some(collate) = this
                && self.ast.is(collate, Kind::Collate)
            {
                self.normalize_collate(collate)?;
            }
        }
        Ok(this)
    }

    // py: parser.py::Parser._normalize_collate
    pub(crate) fn normalize_collate(&mut self, collate: NodeId) -> Res<()> {
        let Some(column) = self.ast.child(collate, "expression") else {
            return Ok(());
        };
        if self.ast.is(column, Kind::Column)
            && self.ast.parts(column)?.len() == 1
            && let Some(identifier) = self.ast.child(column, "this")
            && self.ast.is(identifier, Kind::Identifier)
        {
            let replacement = if self.ast.get(identifier, "quoted").truthy() {
                identifier
            } else {
                let name = self.ast.name(identifier).to_owned();
                self.ast.var(Name::Str(&name))?
            };
            self.ast.set(collate, "expression", replacement);
        }
        Ok(())
    }

    // py: parser.py::Parser._parse_factor_operand
    pub(crate) fn parse_factor_operand_base(&mut self) -> Res {
        self.reach("_parse_factor_operand");
        match self.flags.exponent.is_empty() {
            true => self.parse_unary(),
            false => self.parse_exponent(),
        }
    }

    // py: parser.py::Parser._parse_factor
    pub fn parse_factor_base(&mut self, parse_mod: bool) -> Res {
        let operand = self.parse_factor_operand()?;
        let mut this = self.parse_at_time_zone(operand)?;
        let flags = self.flags;
        while let Some(kind) = token_get(flags.factor, self.curr_type()) {
            if !parse_mod && self.curr_type() == TokenType::MOD {
                break;
            }
            self.advance();
            let comments = self.prev_comments.clone();
            let expression = self.parse_factor_operand()?;
            if expression.is_none()
                && kind == Kind::IntDiv
                && !self.prev().text.is_empty()
                && self.prev().text.chars().all(char::is_alphabetic)
            {
                self.retreat(self.index - 1);
                return Ok(this);
            }
            this = self.binary(kind, this, expression, comments)?;
            if let Some(node) = this {
                if self.ast.is(node, Kind::Div) {
                    let (typed, safe) = (self.dialect.typed_division, self.dialect.safe_division);
                    self.ast.set(node, "typed", typed);
                    self.ast.set(node, "safe", safe);
                } else if self.ast.is(node, Kind::Mod) {
                    let safe = self.dialect.safe_division;
                    self.ast.set(node, "safe", safe);
                }
            }
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_exponent
    pub fn parse_exponent_base(&mut self) -> Res {
        let mut this = self.parse_unary()?;
        let flags = self.flags;
        while let Some(kind) = token_get(flags.exponent, self.curr_type()) {
            self.advance();
            let comments = self.prev_comments.clone();
            let expression = self.parse_unary()?;
            this = self.binary(kind, this, expression, comments)?;
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_unary
    pub fn parse_unary_base(&mut self) -> Res {
        // Every nested expression comes through here, so this bounds their depth.
        self.nested(Self::parse_unary_body)
    }

    fn parse_unary_body(&mut self) -> Res {
        let token_type = self.curr_type();
        let entry = self.class.entry(|flags| flags.unary_parsers, &token_type);
        if let Some(parse) = self.parser_entry(entry, Table::Unary, Key::Token(token_type))? {
            self.advance();
            return parse(self);
        }
        self.parse_type(true, false)
    }

    // py: parser.py::Parser._parse_at_time_zone
    #[recursive::recursive]
    pub fn parse_at_time_zone(&mut self, this: Option<NodeId>) -> Res {
        if !self.match_text_seq(&["AT", "TIME", "ZONE"]) {
            return Ok(this);
        }
        let zone = self.parse_unary()?;
        let node = self.expression(
            Kind::AtTimeZone,
            [("this", this.into()), ("zone", zone.into())],
        )?;
        if self.flags.at_time_zone_reads_session_zone {
            self.ast.set(node, "session_zone", true);
        }
        self.nested(|parser| parser.parse_at_time_zone(Some(node)))
    }

    /// An entry of `TYPE_LITERAL_PARSERS`: JSON, and Trino's temporal literals.
    // py: parser.py::Parser.TYPE_LITERAL_PARSERS
    pub(crate) fn parse_type_literal_base(
        &mut self,
        dtype: DType,
        this: Option<NodeId>,
        data_type: NodeId,
    ) -> Res {
        if let (
            Some(literal),
            DType::TIMESTAMP | DType::TIMESTAMPTZ | DType::TIME | DType::TIMETZ,
        ) = (this, dtype)
        {
            return crate::parsers::trino::parse_temporal_literal(self, literal, data_type);
        }
        if dtype != DType::JSON {
            return Err(not_ported("parser.py::Parser.TYPE_LITERAL_PARSERS"));
        }
        self.expression(
            Kind::ParseJSON,
            [("this", this.into()), ("is_literal", true.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_type
    pub fn parse_type_base(&mut self, parse_interval: bool, fallback_to_identifier: bool) -> Res {
        self.reach("_parse_type");
        if !fallback_to_identifier && let Some(atom) = self.parse_atom()? {
            return Ok(Some(atom));
        }

        if parse_interval && let Some(interval) = self.parse_interval(true, true)? {
            return self.parse_column_ops(Some(interval));
        }

        let index = self.index;
        let data_type = self.parse_types(true, false, false, false)?;

        // parse_types() returns a Cast for [...] literals with inline types
        if let Some(cast) = data_type
            && self.ast.is(cast, Kind::Cast)
        {
            return self.parse_column_ops(Some(cast));
        }

        if let Some(data_type) = data_type {
            let index2 = self.index;
            let this = self.parse_primary()?;

            if let Some(literal) = this
                && self.ast.is(literal, Kind::Literal)
            {
                let text = self.ast.name(literal).to_owned();
                let this = self.parse_column_ops(Some(literal))?;
                let mut data_type = data_type;

                if self.flags.zone_aware_timestamp_constructor && has_time_zone(&text) {
                    if self.ast.is_type(data_type, &[DType::TIMESTAMP]) {
                        data_type = self.ast.data_type(DType::TIMESTAMPTZ);
                    } else if self.ast.is_type(data_type, &[DType::TIME]) {
                        data_type = self.ast.data_type(DType::TIMETZ);
                    }
                }

                if let Some(dtype) = self.ast.this(data_type).as_dtype()
                    && self
                        .class
                        .entry(|flags| flags.type_literal_parsers, &dtype)
                        .is_some()
                {
                    return self.parse_type_literal(dtype, this, data_type);
                }

                return self
                    .expression(
                        Kind::Cast,
                        [("this", this.into()), ("to", data_type.into())],
                    )
                    .map(Some);
            }

            // A trailing `(...)` after a type makes it a type expression of its own
            if !self.ast.expressions(data_type).is_empty() && index2 - index > 1 {
                self.retreat(index2);
                return self.parse_column_ops(Some(data_type));
            }

            self.retreat(index);
        }

        if fallback_to_identifier {
            return self.parse_id_var_default();
        }
        self.parse_column()
    }
}

/// `TIME_ZONE_RE.search`: `:.*?[a-zA-Z\+\-]`.
// py: parser.py::TIME_ZONE_RE
fn has_time_zone(literal: &str) -> bool {
    literal.split('\n').any(|line| {
        line.split_once(':').is_some_and(|(_, rest)| {
            rest.chars()
                .any(|c| c.is_ascii_alphabetic() || c == '+' || c == '-')
        })
    })
}

impl Parser {
    // py: parser.py::Parser._parse_operator
    pub fn parse_operator(&mut self, this: Option<NodeId>) -> Res {
        self.reach("_parse_operator");
        if !self.match_(TokenType::L_PAREN) {
            self.retreat(self.index - 1);
            return Ok(None);
        }
        let mut operator = String::new();
        while self.has_curr() && !self.match_(TokenType::R_PAREN) {
            operator.push_str(&self.curr().text);
            self.advance();
        }
        let comments = self.prev_comments.clone();
        let expression = self.parse_bitwise()?;
        let node = self.ast.create(
            Kind::Operator,
            [
                ("this", this.into()),
                ("operator", operator.into()),
                ("expression", expression.into()),
            ],
        );
        self.finish(node, comments).map(Some)
    }
}
