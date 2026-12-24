//! Function calls and the constructs written like them: lambdas, CASE, IF, CAST, EXTRACT, windows.

use crate::expressions::Name;
use crate::time::format_time;
use std::rc::Rc;

use super::query::TableArgs;
use super::{Parser, Res, token_get};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::{Entry, TokenSet};
use crate::not_ported;
use crate::overrides::Overrides;
use crate::parsers::{FunctionFn, Key, Table};
use crate::tokens::TokenType;

hooks! { functions;
    parse_position => parse_position_base(haystack_first: bool) -> Res;
    parse_extract => parse_extract_base() -> Res;
    parse_charset_name => parse_charset_name_base() -> Res;
    build_cast => build_cast_base(strict: bool, args: Vec<(&'static str, Value)>) -> Res<NodeId>;
    build_extract => build_extract_base(part: Option<NodeId>, value: Option<NodeId>) -> Res<NodeId>;
    parse_convert => parse_convert_base(strict: bool, safe: Option<bool>) -> Res;
    parse_substring => parse_substring_base() -> Res;
    parse_json_object => parse_json_object_base(agg: bool) -> Res;
    parse_function => parse_function_base(anonymous: bool, optional_parens: bool, any_token: bool) -> Res;
    parse_function_call => parse_function_call_base(anonymous: bool, optional_parens: bool, any_token: bool) -> Res;
    parse_function_args => parse_function_args_base(alias: bool) -> Res<Vec<NodeId>>;
    parse_lambda => parse_lambda_base(alias: bool) -> Res;
    parse_lambda_arg => parse_lambda_arg_base() -> Res;
    parse_string_agg => parse_string_agg_base() -> Res;
    parse_atom => parse_atom_base() -> Res;
    parse_case => parse_case_base() -> Res;
    parse_if => parse_if_base() -> Res;
    parse_cast => parse_cast_base(strict: bool, safe: Option<bool>) -> Res;
    parse_window => parse_window_base(this: Option<NodeId>, alias: bool) -> Res;
    to_prop_eq => to_prop_eq_base(expression: NodeId, index: usize) -> Res<NodeId>;
    parse_partition_and_order => parse_partition_and_order_base() -> Res<(Vec<NodeId>, Option<NodeId>)>;
}

/// `SQLGLOT_ANONYMOUS`.
// py: expressions/core.py::SQLGLOT_ANONYMOUS
const SQLGLOT_ANONYMOUS: &str = "sqlglot.anonymous";

/// A `FUNCTIONS` entry ready to be called.
enum Builder {
    FromArgList(Kind),
    Ported(FunctionFn),
    User(Rc<dyn Overrides>, String),
}

impl Parser {
    /// `_parse_function()`.
    pub fn parse_function_default(&mut self) -> Res {
        self.parse_function(false, true, false)
    }

    // py: parser.py::Parser._parse_function
    pub fn parse_function_base(
        &mut self,
        anonymous: bool,
        optional_parens: bool,
        any_token: bool,
    ) -> Res {
        self.reach("_parse_function");
        // This allows us to also parse {fn <function>} syntax (Snowflake, MySQL support this)
        let mut fn_syntax = false;
        if self.peek(TokenType::L_BRACE)
            && self.has_next()
            && self.next_token().text.to_uppercase() == "FN"
        {
            self.advance_by(2);
            fn_syntax = true;
        }

        let func = self
            .nested(|parser| parser.parse_function_call(anonymous, optional_parens, any_token))?;

        if fn_syntax {
            self.match_(TokenType::R_BRACE);
        }
        Ok(func)
    }

    // py: parser.py::Parser._parse_function_call
    pub fn parse_function_call_base(
        &mut self,
        anonymous: bool,
        optional_parens: bool,
        any_token: bool,
    ) -> Res {
        self.reach("_parse_function_call");
        if !self.has_curr() {
            return Ok(None);
        }

        let comments = self.curr().comments.clone();
        let prev_type = self.prev_type();
        let token = self.curr().clone();
        let token_type = token.token_type;
        let upper = token.text.to_uppercase();
        let flags = self.flags;

        let after_dot = prev_type == TokenType::DOT;
        if self.prior_is_function
            && optional_parens
            && upper == "PRIOR"
            && !flags.invalid_func_name_tokens.contains(token_type)
            && !after_dot
        {
            self.advance();
            let this = self.parse_bitwise()?;
            let prior = self.expression(Kind::Prior, [("this", this.into())])?;
            return self.parse_window(Some(prior), false);
        }
        let no_paren = self
            .class
            .entry(|flags| flags.no_paren_function_parsers, upper.as_str());
        if optional_parens
            && no_paren.is_some_and(|entry| entry != Entry::Null)
            && !flags.invalid_func_name_tokens.contains(token_type)
            && !after_dot
        {
            let key = Key::Str(&upper);
            if let Some(parse) = self.parser_entry(no_paren, Table::NoParenFunction, key)? {
                self.advance();
                let this = parse(self)?;
                return self.parse_window(this, false);
            }
        }

        if self.next_type() != TokenType::L_PAREN {
            if optional_parens
                && !after_dot
                && let Some(kind) = token_get(flags.no_paren_functions, token_type)
            {
                self.advance();
                return self.expression(kind, []).map(Some);
            }
            return Ok(None);
        }

        if any_token {
            if flags.reserved_tokens.contains(token_type) {
                return Ok(None);
            }
        } else if !flags.func_tokens.contains(token_type) {
            return Ok(None);
        }

        self.advance_by(2);

        let parser_entry = self
            .class
            .entry(|flags| flags.function_parsers, upper.as_str())
            .filter(|entry| *entry != Entry::Null);
        let result = if parser_entry.is_some() && !anonymous {
            let key = Key::Str(&upper);
            let parse = self.parser_entry(parser_entry, Table::FunctionParser, key)?;
            match parse {
                Some(parse) => parse(self)?,
                None => None,
            }
        } else {
            let predicate = token_get(flags.subquery_predicates, token_type);

            if let Some(predicate) = predicate {
                let mut expr = None;
                if flags.subquery_tokens.contains(self.curr_type()) {
                    expr = self.parse_select(Default::default())?;
                    self.match_r_paren(None)?;
                } else if matches!(prev_type, TokenType::LIKE | TokenType::ILIKE) {
                    // Backtrack one token since we've consumed the L_PAREN here
                    self.advance_by(-1);
                    expr = self.parse_bitwise()?;
                }

                if let Some(expr) = expr {
                    let id = self.ast.create(predicate, [("this", expr.into())]);
                    return self.finish(id, comments).map(Some);
                }
            }

            let builder = self.function_builder(&upper)?;
            let mut known = builder.filter(|_| !anonymous);
            let alias =
                known.is_none() || flags.functions_with_aliased_args.contains(&upper.as_str());
            let mut args = self.parse_function_args(alias)?;

            let annotated = self
                .curr()
                .comments
                .iter()
                .any(|comment| comment.trim_start().starts_with(SQLGLOT_ANONYMOUS));
            if known.is_some() && self.has_curr() && annotated {
                known = None;
            }

            if alias && known.is_some() {
                args = self.kv_to_prop_eq(args, false)?;
            }

            let node = if let Some(builder) = known {
                let count = crate::parsers::tsql::builder_arg_count(self, &upper, &args);
                let func = match builder {
                    Builder::FromArgList(kind) => {
                        let args = args.into_iter().map(Value::Node).collect();
                        self.ast.from_arg_list(kind, args)
                    }
                    Builder::Ported(build) => build(self, args)?,
                    Builder::User(user, name) => user.function(self, &name, &args)?,
                };
                let func = self.validate_expression(func, Some(count))?;
                if let Some(key) = self.dialect.original_name_meta_key {
                    self.ast[func].meta.insert(key.into(), token.text.as_str());
                }
                func
            } else {
                let this = if token_type == TokenType::IDENTIFIER {
                    let identifier = self.ast.create(
                        Kind::Identifier,
                        [
                            ("this", token.text.as_str().into()),
                            ("quoted", true.into()),
                        ],
                    );
                    self.update_positions(identifier, &token);
                    Value::from(identifier)
                } else {
                    Value::from(token.text.as_str())
                };
                self.expression(
                    Kind::Anonymous,
                    [("this", this), ("expressions", args.into())],
                )?
            };
            self.update_positions(node, &token);
            Some(node)
        };

        if let Some(node) = result {
            self.ast.add_comments(node, &comments, false);
        }

        if parser_entry.is_some() {
            self.match_expr(TokenType::R_PAREN, result);
        } else {
            self.match_r_paren(result)?;
        }
        self.parse_window(result, false)
    }

    /// `functions.get(upper)`.
    fn function_builder(&self, name: &str) -> Res<Option<Builder>> {
        if let Some(user) = &self.user
            && user.has_function(name)
        {
            return Ok(Some(Builder::User(user.clone(), name.to_owned())));
        }
        let entry = self.class.entry(|flags| flags.functions, name);
        Ok(match entry {
            None | Some(Entry::Null) => None,
            Some(Entry::FromArgList(kind)) => Some(Builder::FromArgList(kind)),
            Some(Entry::Ported(class)) => {
                let Some(build) = (crate::parsers::port(class).function)(name) else {
                    return Err(crate::parsers::not_ported(
                        Table::Function,
                        Key::Str(name),
                        entry,
                    ));
                };
                Some(Builder::Ported(build))
            }
            Some(_) => {
                return Err(crate::parsers::not_ported(
                    Table::Function,
                    Key::Str(name),
                    entry,
                ));
            }
        })
    }

    // py: parser.py::Parser._parse_function_args
    pub fn parse_function_args_base(&mut self, alias: bool) -> Res<Vec<NodeId>> {
        self.parse_csv(|parser| parser.parse_lambda(alias))
    }

    // py: parser.py::Parser._kv_to_prop_eq
    pub fn kv_to_prop_eq(&mut self, expressions: Vec<NodeId>, parse_map: bool) -> Res<Vec<NodeId>> {
        let flags = self.flags;
        let mut transformed = Vec::with_capacity(expressions.len());
        for (index, mut e) in expressions.into_iter().enumerate() {
            if self.ast.is_any(e, flags.key_value_definitions) {
                if self.ast.is(e, Kind::Alias) {
                    let this = self.ast.get(e, "alias").clone();
                    let expression = self.ast.get(e, "this").clone();
                    e = self.expression(
                        Kind::PropertyEQ,
                        [("this", this), ("expression", expression)],
                    )?;
                }

                if !self.ast.is(e, Kind::PropertyEQ) {
                    let this = match parse_map {
                        true => self.ast.get(e, "this").clone(),
                        false => {
                            let key = self.ast.child(e, "this");
                            let name = key.map_or("", |key| self.ast.name(key)).to_owned();
                            self.ast.identifier(&name, None).into()
                        }
                    };
                    let expression = self.ast.get(e, "expression").clone();
                    e = self.expression(
                        Kind::PropertyEQ,
                        [("this", this), ("expression", expression)],
                    )?;
                }

                if !parse_map
                    && let Some(column) = self.ast.child(e, "this")
                    && self.ast.is(column, Kind::Column)
                {
                    let inner = self.ast.get(column, "this").clone();
                    self.ast.replace(column, inner);
                }
            } else {
                e = self.to_prop_eq(e, index)?;
            }

            transformed.push(e);
        }
        Ok(transformed)
    }

    // py: parser.py::Parser._to_prop_eq
    pub fn to_prop_eq_base(&mut self, expression: NodeId, _index: usize) -> Res<NodeId> {
        self.reach("_to_prop_eq");
        Ok(expression)
    }

    /// `token_type in self.LAMBDAS`.
    fn is_lambda_arrow(&self, token_type: TokenType) -> bool {
        self.class
            .entry(|flags| flags.lambdas, &token_type)
            .is_some()
    }

    /// `self.LAMBDAS[token_type](self, expressions)` once the arrow has matched.
    fn parse_lambda_body(&mut self, token_type: TokenType, expressions: Vec<NodeId>) -> Res {
        let entry = self.class.entry(|flags| flags.lambdas, &token_type);
        let found = match entry {
            Some(Entry::Ported(class)) => (crate::parsers::port(class).lambda)(token_type),
            _ => None,
        };
        match found {
            Some(parse) => parse(self, expressions),
            None => Err(crate::parsers::not_ported(
                Table::Lambda,
                Key::Token(token_type),
                entry,
            )),
        }
    }

    // py: parser.py::Parser._parse_atom
    pub fn parse_atom_base(&mut self) -> Res {
        self.reach("_parse_atom");
        if self.flags.identifier_tokens.contains(self.curr_type())
            && let Some(column) = self.parse_column()?
        {
            return Ok(Some(column));
        }

        let token = self.curr().clone();
        let token_type = token.token_type;

        if self
            .class
            .entry(|flags| flags.primary_parsers, &token_type)
            .is_none()
        {
            return Ok(None);
        }

        let next = self.next_type();
        if self
            .class
            .entry(|flags| flags.column_operators, &next)
            .is_some()
            || self.flags.column_postfix_tokens.contains(next)
            || (token_type == TokenType::STRING && next == TokenType::STRING)
        {
            return Ok(None);
        }

        self.advance();
        self.parse_primary_token(&token)
    }

    // py: parser.py::Parser._parse_lambda
    pub fn parse_lambda_base(&mut self, alias: bool) -> Res {
        self.reach("_parse_lambda");
        // Fast path: a simple atom followed by `,` or `)` can't be a lambda
        let next = self.next_type();
        if self.flags.lambda_arg_terminators.contains(next)
            && let Some(atom) = self.parse_atom()?
        {
            return Ok(Some(atom));
        }

        let index = self.index;

        if self.match_(TokenType::L_PAREN) {
            let expressions = self.parse_csv(|parser| parser.parse_lambda_arg())?;

            if !self.match_(TokenType::R_PAREN) {
                self.retreat(index);
            } else if self.is_lambda_arrow(self.curr_type()) {
                let arrow = self.curr_type();
                self.advance();
                return self.parse_lambda_body(arrow, expressions);
            } else {
                self.retreat(index);
            }
        } else if self.flags.typed_lambda_args || self.is_lambda_arrow(next) {
            let expressions: Vec<NodeId> = self.parse_lambda_arg()?.into_iter().collect();

            if self.is_lambda_arrow(self.curr_type()) {
                let arrow = self.curr_type();
                self.advance();
                return self.parse_lambda_body(arrow, expressions);
            }

            self.retreat(index);
        }

        let this = if self.match_(TokenType::DISTINCT) {
            let expressions = self.parse_csv(|parser| {
                let this = parser.parse_disjunction()?;
                parser.parse_per(this)
            })?;
            Some(self.expression(Kind::Distinct, [("expressions", expressions.into())])?)
        } else {
            self.match_(TokenType::ALL);
            let this = self.parse_select_or_expression(alias)?;
            self.parse_per(this)?
        };

        let this = self.parse_respect_or_ignore_nulls(this)?;
        let this = self.parse_having_max(this)?;
        let this = self.parse_order(this, false, true)?;
        let this = self.parse_respect_or_ignore_nulls(this)?;
        self.parse_limit(this, false, false)
    }

    // py: parser.py::Parser._parse_lambda_arg
    pub fn parse_lambda_arg_base(&mut self) -> Res {
        self.reach("_parse_lambda_arg");
        self.parse_id_var_default()
    }

    // py: parser.py::Parser._parse_per
    pub fn parse_per(&mut self, this: Option<NodeId>) -> Res {
        if self.next_type() == TokenType::L_PAREN && self.match_text_seq(&["PER"]) {
            let keys = self.parse_wrapped_csv(false, Self::parse_per_key)?;
            return self
                .expression(
                    Kind::Per,
                    [("this", this.into()), ("expressions", keys.into())],
                )
                .map(Some);
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_per_key
    fn parse_per_key(&mut self) -> Res {
        let this = self.parse_disjunction()?;
        let with_fill = match this {
            Some(_) => self.parse_with_fill()?,
            None => None,
        };
        let Some(with_fill) = with_fill else {
            return Ok(this);
        };
        self.expression(
            Kind::Ordered,
            [
                ("this", this.into()),
                ("nulls_first", false.into()),
                ("with_fill", with_fill.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_respect_or_ignore_nulls
    pub fn parse_respect_or_ignore_nulls(&mut self, this: Option<NodeId>) -> Res {
        if self.curr_type() == TokenType::VAR {
            if self.match_text_seq(&["IGNORE", "NULLS"]) {
                return self
                    .expression(Kind::IgnoreNulls, [("this", this.into())])
                    .map(Some);
            }
            if self.match_text_seq(&["RESPECT", "NULLS"]) {
                return self
                    .expression(Kind::RespectNulls, [("this", this.into())])
                    .map(Some);
            }
        }
        Ok(this)
    }

    // py: parser.py::Parser._parse_having_max
    pub fn parse_having_max(&mut self, this: Option<NodeId>) -> Res {
        if !self.match_(TokenType::HAVING) {
            return Ok(this);
        }
        self.match_texts(&["MAX", "MIN"]);
        let max = self.prev_upper() != "MIN";
        let column = self.parse_column()?;
        self.expression(
            Kind::HavingMax,
            [
                ("this", this.into()),
                ("expression", column.into()),
                ("max", max.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_case
    pub fn parse_case_base(&mut self) -> Res {
        if self.peek(TokenType::DOT) {
            // Avoid raising on valid expressions like case.*, supported by, e.g., spark & snowflake
            self.retreat(self.index - 1);
            return Ok(None);
        }

        let mut ifs = Vec::new();
        let mut default = None;
        let comments = self.prev_comments.clone();
        let expression = self.parse_disjunction()?;

        while self.match_(TokenType::WHEN) {
            let this = self.parse_disjunction()?;
            self.match_(TokenType::THEN);
            let then = self.parse_disjunction()?;
            ifs.push(self.expression(Kind::If, [("this", this.into()), ("true", then.into())])?);
        }

        if self.match_(TokenType::ELSE) {
            default = self.parse_disjunction()?;
        }

        if !self.match_(TokenType::END) {
            let interval_end = default.is_some_and(|default| {
                self.ast.is(default, Kind::Interval)
                    && self
                        .ast
                        .child(default, "this")
                        .is_some_and(|this| self.ast.name(this).eq_ignore_ascii_case("END"))
            });
            if interval_end {
                default =
                    Some(
                        self.ast
                            .column(Name::Str("interval"), [None; 3], &[], None, true)?,
                    );
            } else {
                let prev = self.prev().clone();
                self.raise_at("Expected END after CASE", Some(&prev))?;
            }
        }

        let id = self.ast.create(
            Kind::Case,
            [
                ("this", expression.into()),
                ("ifs", ifs.into()),
                ("default", default.into()),
            ],
        );
        self.finish(id, comments).map(Some)
    }

    // py: parser.py::Parser._parse_if
    pub fn parse_if_base(&mut self) -> Res {
        self.reach("_parse_if");
        // Use a naming check instead of TokenType.L_PAREN to allow IF(cond, then, else)
        if self.match_(TokenType::L_PAREN) {
            let args = self.parse_csv(|parser| {
                let this = parser.parse_assignment()?;
                parser.parse_alias(this, true)
            })?;
            let count = args.len();
            let args = args.into_iter().map(Value::Node).collect();
            let this = self.ast.from_arg_list(Kind::If, args);
            let this = self.validate_expression(this, Some(count))?;
            self.match_r_paren(None)?;
            return Ok(Some(this));
        }

        let index = self.index - 1;
        if self.flags.no_paren_if_commands && index == 0 {
            let start = self.prev().clone();
            return self.parse_as_command(&start).map(Some);
        }
        let condition = self.parse_disjunction()?;

        if condition.is_none() || !self.match_(TokenType::THEN) {
            self.retreat(index);
            return Ok(None);
        }

        let true_ = self.parse_disjunction()?;
        let false_ = if self.match_(TokenType::ELSE) {
            self.parse_disjunction()?
        } else {
            None
        };
        self.match_(TokenType::END);
        self.expression(
            Kind::If,
            [
                ("this", condition.into()),
                ("true", true_.into()),
                ("false", false_.into()),
            ],
        )
        .map(Some)
    }

    /// `_parse_cast` of a temporal type with `FORMAT`: a string to date or time conversion.
    // py: parser.py::Parser._parse_cast
    fn cast_with_format(
        &mut self,
        this: Option<NodeId>,
        to: NodeId,
        default: Option<NodeId>,
        fmt_string: Option<NodeId>,
        fmt: Option<NodeId>,
        safe: Option<bool>,
    ) -> Res {
        let hex_default = default.is_some_and(|default| {
            self.ast
                .find_all(default, &[Kind::HexString], true)
                .any(|hex| matches!(self.ast.get(hex, "is_character"), Value::Bool(true)))
        });
        if hex_default {
            self.raise_error("Hexadecimal character defaults are not supported with FORMAT")?;
        }
        let mapping = match self.dialect.format_mapping {
            [] => self.dialect.time_mapping,
            mapping => mapping,
        };
        let mapping = mapping
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let text = fmt_string.map_or("", |fmt| self.ast.name(fmt));
        // `exp.Literal.string(None)` is the string "None"
        let format = format_time(text, &mapping, None).unwrap_or_else(|| "None".to_owned());
        let format = self.ast.string(&format);
        let is_date = self.ast.this(to).as_dtype() == Some(DType::DATE);
        let kind = match is_date {
            true => Kind::StrToDate,
            false => Kind::StrToTime,
        };
        let this = self.expression(
            kind,
            [
                ("this", this.into()),
                ("format", format.into()),
                ("safe", safe.into()),
            ],
        )?;
        if let Some(zoned) = fmt
            && !is_date
            && self.ast.is(zoned, Kind::AtTimeZone)
        {
            let zone = self.ast.get(zoned, "zone").clone();
            self.ast.set(this, "zone", zone);
        }
        Ok(Some(this))
    }

    // py: parser.py::Parser._parse_cast
    pub fn parse_cast_base(&mut self, strict: bool, safe: Option<bool>) -> Res {
        let this = self.parse_assignment()?;

        if !self.match_(TokenType::ALIAS) {
            if self.match_(TokenType::COMMA) {
                let to = self.parse_string()?;
                return self
                    .expression(
                        Kind::CastToStrType,
                        [("this", this.into()), ("to", to.into())],
                    )
                    .map(Some);
            }
            self.raise_error("Expected AS after CAST")?;
        }

        let mut fmt = None;
        let mut to = self.parse_types(false, false, true, true)?;

        let mut default = None;
        if self.match_(TokenType::DEFAULT) {
            default = self.parse_bitwise()?;
            self.match_text_seq(&["ON", "CONVERSION", "ERROR"]);
        }

        if self.match_any(&[TokenType::FORMAT, TokenType::COMMA]) {
            let fmt_string = self.parse_wrapped(true, |parser| parser.parse_string())?;
            fmt = self.parse_at_time_zone(fmt_string)?;

            let data_type = match to {
                Some(to) => to,
                None => self.ast.data_type(DType::UNKNOWN),
            };
            to = Some(data_type);
            if self.ast.is_type(data_type, TEMPORAL_TYPES) {
                return self.cast_with_format(this, data_type, default, fmt_string, fmt, safe);
            }
        } else if to.is_none() {
            self.raise_error("Expected TYPE after CAST")?;
        } else if let Some(identifier) = to
            && self.ast.is(identifier, Kind::Identifier)
        {
            let name = self.ast.name(identifier).to_owned();
            to = Some(self.data_type_from_str(&name, true)?);
        } else {
            to = self.parse_char_charset(to)?;
        }

        let actions = self.flags.cast_actions;
        let action = self.parse_var_from_options(actions, false)?;
        self.build_cast(
            strict,
            vec![
                ("this", this.into()),
                ("to", to.into()),
                ("format", fmt.into()),
                ("safe", safe.into()),
                ("action", action.into()),
                ("default", default.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser.build_cast
    pub fn build_cast_base(
        &mut self,
        strict: bool,
        mut args: Vec<(&'static str, Value)>,
    ) -> Res<NodeId> {
        self.reach("build_cast");
        let kind = if strict { Kind::Cast } else { Kind::TryCast };
        if kind == Kind::TryCast {
            args.push((
                "requires_string",
                self.dialect.try_cast_requires_string.into(),
            ));
        }
        let id = self.ast.create(kind, args);
        self.finish(id, Vec::new())
    }

    // py: parser.py::Parser._parse_char_charset
    pub fn parse_char_charset(&mut self, to: Option<NodeId>) -> Res {
        if let Some(node) = to
            && self.ast.is(node, Kind::DataType)
            && self.ast.this(node).as_dtype() == Some(DType::CHAR)
            && (self.match_(TokenType::CHARACTER_SET) || self.match_text_seq(&["CHARACTER", "SET"]))
        {
            self.ast.set(node, "this", DType::CHARACTERSET);
            let kind = self.parse_var_or_string(false)?;
            self.ast.set(node, "kind", kind);
        }
        Ok(to)
    }

    // py: parser.py::Parser._parse_extract
    pub fn parse_extract_base(&mut self) -> Res {
        self.reach("_parse_extract");
        let quoted = matches!(
            self.curr_type(),
            TokenType::IDENTIFIER | TokenType::BYTE_STRING
        ) && !is_safe_name(&self.curr().text);
        let this = if quoted {
            match self.parse_identifier()? {
                Some(identifier) => Some(identifier),
                None => self.parse_primary()?,
            }
        } else {
            match self.parse_function_default()? {
                Some(function) => Some(function),
                None => self.parse_var_or_string(true)?,
            }
        };

        if !self.match_any(&[TokenType::FROM, TokenType::COMMA]) {
            let prev = self.prev().clone();
            self.raise_at("Expected FROM or comma after EXTRACT", Some(&prev))?;
        }

        let expression = self.parse_bitwise()?;

        if expression.is_some()
            && let Some(part) = this
            && self.ast.is_any(part, &[Kind::Var, Kind::Literal])
        {
            let name = self.ast.name(part).to_uppercase();
            if let Some(entry) = self
                .class
                .entry(|flags| flags.extract_functions, name.as_str())
            {
                let Entry::Ported(class) = entry else {
                    return Err(not_ported("parser.py::Parser.EXTRACT_FUNCTIONS"));
                };
                let Some(build) = (crate::parsers::port(class).function)(&name) else {
                    return Err(not_ported("parser.py::Parser.EXTRACT_FUNCTIONS"));
                };
                let value = build(self, expression.into_iter().collect())?;
                let comments = self.ast.pop_comments(part);
                return self.finish(value, comments).map(Some);
            }
        }

        self.build_extract(this, expression).map(Some)
    }

    // py: parser.py::Parser._build_extract
    pub fn build_extract_base(
        &mut self,
        part: Option<NodeId>,
        value: Option<NodeId>,
    ) -> Res<NodeId> {
        self.reach("_build_extract");
        self.expression(
            Kind::Extract,
            [("this", part.into()), ("expression", value.into())],
        )
    }

    // py: parser.py::Parser._parse_named_window
    pub fn parse_named_window(&mut self) -> Res {
        let name = self.parse_id_var_default()?;
        self.parse_window(name, true)
    }

    /// The `IGNORE NULLS` or `RESPECT NULLS` inside an aggregate, which wraps the aggregate.
    fn hoist_nulls(&mut self, this: NodeId) -> Res<NodeId> {
        let stops = |parser: &Self, node: NodeId| {
            node != this
                && parser
                    .ast
                    .is_any(node, &[Kind::AggFunc, Kind::Window, Kind::Query])
        };
        let found = self
            .ast
            .walk_pruned(this, true, |node| stops(self, node))
            .find(|&node| {
                self.ast
                    .is_any(node, &[Kind::IgnoreNulls, Kind::RespectNulls])
            });
        match found {
            Some(wrapper) if wrapper != this => {
                let kind = self.ast[wrapper].kind;
                let inner = self.ast.get(wrapper, "this").clone();
                self.ast.replace(wrapper, inner);
                self.expression(kind, [("this", this.into())])
            }
            _ => Ok(this),
        }
    }

    // py: parser.py::Parser._parse_window
    pub fn parse_window_base(&mut self, this: Option<NodeId>, alias: bool) -> Res {
        self.reach("_parse_window");
        let func = this;
        let comments = func.map(|func| self.ast[func].comments.clone());
        let mut this = this;

        if self.flags.supports_nth_value_from_modifier
            && let Some(nth) = this
            && self.ast.is(nth, Kind::NthValue)
        {
            if self.match_text_seq(&["FROM", "FIRST"]) {
                self.ast.set(nth, "from_first", true);
            } else if self.match_text_seq(&["FROM", "LAST"]) {
                self.ast.set(nth, "from_first", false);
            }
        }

        // T-SQL allows the OVER (...) syntax after any function
        if self.match_text_seq(&["WITHIN", "GROUP"]) {
            let order =
                self.parse_wrapped(false, |parser| parser.parse_order(None, false, true))?;
            this = Some(self.expression(
                Kind::WithinGroup,
                [("this", this.into()), ("expression", order.into())],
            )?);
        }

        // SQL spec defines an optional [ { IGNORE | RESPECT } NULLS ] OVER
        if self.match_pair(TokenType::FILTER, TokenType::L_PAREN) {
            self.match_(TokenType::WHERE);
            let where_ = self.parse_where(true)?;
            this = Some(self.expression(
                Kind::Filter,
                [("this", this.into()), ("expression", where_.into())],
            )?);
            self.match_r_paren(None)?;
        }

        if let Some(aggregate) = this
            && self.ast.is(aggregate, Kind::AggFunc)
        {
            this = Some(self.hoist_nulls(aggregate)?);
        }

        this = self.parse_respect_or_ignore_nulls(this)?;

        // bigquery select from window x AS (partition by ...)
        let mut over = None;
        if alias {
            self.match_(TokenType::ALIAS);
        } else if !self.match_window_start() {
            return Ok(this);
        } else {
            over = Some(self.prev_upper());
        }

        if comments.as_ref().is_some_and(|c| !c.is_empty())
            && let Some(func) = func
        {
            self.ast.pop_comments(func);
        }
        let comments = comments.unwrap_or_default();

        if !self.match_(TokenType::L_PAREN) {
            let name = self.parse_id_var(false, None)?;
            let id = self.ast.create(
                Kind::Window,
                [
                    ("this", this.into()),
                    ("alias", name.into()),
                    ("over", over.into()),
                ],
            );
            return self.finish(id, comments).map(Some);
        }

        let tokens: TokenSet = self.flags.window_alias_tokens;
        let window_alias = self.parse_id_var(false, Some(tokens))?;

        let mut first = self.match_(TokenType::FIRST).then_some(true);
        if self.match_text_seq(&["LAST"]) {
            first = Some(false);
        }

        let (partition, order) = self.parse_partition_and_order()?;

        let kind = (self.match_any(&[TokenType::ROWS, TokenType::RANGE])
            || self.match_text_seq(&["GROUPS"]))
        .then(|| self.prev_text());

        let spec = if let Some(kind) = kind {
            self.match_(TokenType::BETWEEN);
            let (start, start_side) = self.parse_window_spec()?;
            let (end, end_side) = if self.match_(TokenType::AND) {
                self.parse_window_spec()?
            } else {
                (Value::None, None)
            };

            let exclude = if self.match_text_seq(&["EXCLUDE"]) {
                let options = self.flags.window_exclude_options;
                self.parse_var_from_options(options, true)?
            } else {
                None
            };

            Some(self.expression(
                Kind::WindowSpec,
                [
                    ("kind", kind.into()),
                    ("start", start),
                    ("start_side", start_side.into()),
                    ("end", end),
                    ("end_side", end_side.into()),
                    ("exclude", exclude.into()),
                ],
            )?)
        } else {
            None
        };

        self.match_r_paren(None)?;

        let id = self.ast.create(
            Kind::Window,
            [
                ("this", this.into()),
                ("partition_by", partition.into()),
                ("order", order.into()),
                ("spec", spec.into()),
                ("alias", window_alias.into()),
                ("over", over.into()),
                ("first", first.into()),
            ],
        );
        let window = self.finish(id, comments)?;

        // This covers Oracle's FIRST/LAST syntax: aggregate KEEP (...) OVER (...)
        if self
            .flags
            .window_before_paren_tokens
            .contains(self.curr_type())
        {
            return self.nested(|parser| parser.parse_window(Some(window), alias));
        }
        Ok(Some(window))
    }

    fn match_window_start(&mut self) -> bool {
        let tokens = self.flags.window_before_paren_tokens;
        self.match_set(&tokens)
    }

    // py: parser.py::Parser._parse_partition_and_order
    pub fn parse_partition_and_order_base(&mut self) -> Res<(Vec<NodeId>, Option<NodeId>)> {
        self.reach("_parse_partition_and_order");
        let partition = self.parse_partition_by()?;
        Ok((partition, self.parse_order(None, false, false)?))
    }

    // py: parser.py::Parser._parse_partition_by
    pub fn parse_partition_by(&mut self) -> Res<Vec<NodeId>> {
        if !self.match_(TokenType::PARTITION_BY) {
            return Ok(Vec::new());
        }
        let comments = self.prev_comments.clone();
        if self.flags.id_var_tokens.contains(self.next_type())
            && self.match_text_seq(&["EXCLUDING"])
        {
            let expressions = self.parse_csv(|parser| parser.parse_disjunction())?;
            let excluding = self.expression(
                Kind::PartitionByExcluding,
                [("expressions", expressions.into())],
            )?;
            return Ok(vec![excluding]);
        }
        let expressions = self.parse_csv(|parser| parser.parse_disjunction())?;
        if let Some(&first) = expressions.first()
            && !comments.is_empty()
        {
            self.ast.add_comments(first, &comments, true);
        }
        Ok(expressions)
    }

    /// The `value` and `side` of one window frame bound.
    // py: parser.py::Parser._parse_window_spec
    fn parse_window_spec(&mut self) -> Res<(Value, Option<String>)> {
        self.match_(TokenType::BETWEEN);
        let value = if self.match_text_seq(&["UNBOUNDED"]) {
            Value::from("UNBOUNDED")
        } else if self.match_text_seq(&["CURRENT", "ROW"]) {
            Value::from("CURRENT ROW")
        } else {
            self.parse_bitwise()?.into()
        };
        let flags = self.flags;
        let side = self
            .match_texts(flags.window_sides)
            .then(|| self.prev_text());
        Ok((value, side))
    }
}

/// The parsers behind `FUNCTION_PARSERS`.
impl Parser {
    /// `self.FUNCTIONS[name](self._parse_distinct_args())`.
    // py: parser.py::parse_distinct_arg_functions
    pub(crate) fn parse_distinct_arg_function(&mut self) -> Res {
        let name = self.token(self.index - 2).text.to_uppercase();
        let args = self.parse_distinct_args(0)?;
        self.build_function(&name, args)
    }

    pub(crate) fn has_function(&self, name: &str) -> Res<bool> {
        Ok(self.function_builder(name)?.is_some())
    }

    /// `self.FUNCTIONS.get(name)` called with `args`.
    pub(crate) fn build_function(&mut self, name: &str, args: Vec<NodeId>) -> Res<Option<NodeId>> {
        Ok(match self.function_builder(name)? {
            Some(Builder::FromArgList(kind)) => {
                let args = args.into_iter().map(Value::Node).collect();
                Some(self.ast.from_arg_list(kind, args))
            }
            Some(Builder::Ported(build)) => Some(build(self, args)?),
            Some(Builder::User(user, name)) => Some(user.function(self, &name, &args)?),
            None => None,
        })
    }

    // py: parser.py::Parser._parse_distinct_args
    pub fn parse_distinct_args(&mut self, distinct_index: usize) -> Res<Vec<NodeId>> {
        let is_distinct = self.match_(TokenType::DISTINCT);
        if !is_distinct {
            self.match_(TokenType::ALL);
        }
        let mut args: Vec<NodeId> = self.parse_lambda(false)?.into_iter().collect();
        if self.match_(TokenType::COMMA) {
            args.extend(self.parse_function_args(false)?);
        }
        if is_distinct && let Some(&target) = args.get(distinct_index) {
            args[distinct_index] =
                self.expression(Kind::Distinct, [("expressions", vec![target].into())])?;
        }
        Ok(args)
    }

    // py: parser.py::Parser._parse_char
    pub(super) fn parse_char(&mut self) -> Res {
        self.reach("_parse_char");
        let expressions = self.parse_csv(Self::parse_assignment)?;
        let charset = match self.match_(TokenType::USING) {
            true => Value::from(self.parse_charset_name()?),
            false => false.into(),
        };
        self.expression(
            Kind::Chr,
            [("expressions", expressions.into()), ("charset", charset)],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_charset_name
    pub fn parse_charset_name_base(&mut self) -> Res {
        self.reach("_parse_charset_name");
        let tokens = TokenSet::new(&[TokenType::BINARY, TokenType::IDENTIFIER]);
        self.parse_var(false, Some(tokens), false)
    }

    // py: parser.py::Parser._parse_weight_string
    pub(super) fn parse_weight_string(&mut self) -> Res {
        let name = self.token(self.index - 2).text.clone();
        let args = self.parse_csv(Self::parse_assignment)?;
        let &[this] = args.as_slice() else {
            return self
                .expression(
                    Kind::Anonymous,
                    [("this", name.into()), ("expressions", args.into())],
                )
                .map(Some);
        };
        let to = match self.match_(TokenType::ALIAS) {
            true => Value::from(self.parse_types(false, false, true, false)?),
            false => false.into(),
        };
        self.expression(Kind::WeightString, [("this", this.into()), ("to", to)])
            .map(Some)
    }

    // py: parser.py::Parser._parse_convert
    pub fn parse_convert_base(&mut self, strict: bool, safe: Option<bool>) -> Res {
        self.reach("_parse_convert");
        let this = self.parse_bitwise()?;
        let to = if self.match_(TokenType::USING) {
            let kind = self.parse_charset_name()?;
            let to = self.ast.data_type(DType::CHARACTERSET);
            self.ast.set(to, "kind", kind);
            Some(to)
        } else if self.match_(TokenType::COMMA) {
            let types = self.parse_types(false, false, true, false)?;
            self.parse_char_charset(types)?
        } else {
            None
        };
        self.build_cast(
            strict,
            vec![
                ("this", this.into()),
                ("to", to.into()),
                ("safe", safe.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_decode
    pub(super) fn parse_decode(&mut self) -> Res {
        self.reach("_parse_decode");
        let args = self.parse_csv(Self::parse_disjunction)?;
        if args.len() < 3 {
            return self
                .expression(
                    Kind::Decode,
                    [
                        ("this", args.first().copied().into()),
                        ("charset", args.get(1).copied().into()),
                    ],
                )
                .map(Some);
        }
        self.expression(Kind::DecodeCase, [("expressions", args.into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_gap_fill
    pub(super) fn parse_gap_fill(&mut self) -> Res {
        let this = self.parse_table_argument()?;
        self.match_(TokenType::COMMA);
        let mut args: Vec<Value> = vec![this.into()];
        let rest = self.parse_csv(|parser| parser.parse_lambda(false))?;
        args.extend(rest.into_iter().map(Value::Node));
        let count = args.len();
        let node = self.ast.from_arg_list(Kind::GapFill, args);
        self.validate_expression(node, Some(count)).map(Some)
    }

    // py: parser.py::Parser._parse_table_argument
    pub(crate) fn parse_table_argument(&mut self) -> Res {
        self.reach("_parse_table_argument");
        let token = self.match_(TokenType::TABLE).then(|| self.prev().clone());
        let relation = match token {
            Some(_) => self.parse_wrapped(true, Self::parse_table_parts_default)?,
            None => self.parse_table(TableArgs::default())?,
        };
        let Some(table) = relation.filter(|&node| self.ast.is(node, Kind::Table)) else {
            return Ok(relation);
        };
        let node = self
            .ast
            .create(Kind::TableArgument, [("this", table.into())]);
        let comments = token.as_ref().map_or_else(Vec::new, |t| t.comments.clone());
        match token {
            Some(token) => self.finish_at(node, &token, comments),
            None => self.finish(node, comments),
        }
        .map(Some)
    }

    // py: parser.py::Parser._parse_initcap
    pub(super) fn parse_initcap(&mut self) -> Res {
        self.reach("_parse_initcap");
        let args = self.parse_function_args(false)?;
        let args = args.into_iter().map(Value::Node).collect();
        let node = self.ast.from_arg_list(Kind::Initcap, args);
        if self.ast.get(node, "expression").is_none() {
            let chars = self.dialect.initcap_default_delimiter_chars;
            let chars = self.ast.string(chars);
            self.ast.set(node, "expression", chars);
        }
        Ok(Some(node))
    }

    // py: parser.py::Parser._parse_normalize
    pub(super) fn parse_normalize(&mut self) -> Res {
        let this = self.parse_bitwise()?;
        let form = match self.match_(TokenType::COMMA) {
            true => Value::from(self.parse_var(false, None, false)?),
            false => false.into(),
        };
        self.expression(Kind::Normalize, [("this", this.into()), ("form", form)])
            .map(Some)
    }

    // py: parser.py::Parser._parse_overlay
    pub(super) fn parse_overlay(&mut self) -> Res {
        let this = self.parse_bitwise()?;
        let expression = self.parse_overlay_arg("PLACING")?;
        let from = self.parse_overlay_arg("FROM")?;
        let for_ = self.parse_overlay_arg("FOR")?;
        self.expression(
            Kind::Overlay,
            [
                ("this", this.into()),
                ("expression", expression.into()),
                ("from_", from.into()),
                ("for_", for_.into()),
            ],
        )
        .map(Some)
    }

    fn parse_overlay_arg(&mut self, text: &str) -> Res {
        if self.match_(TokenType::COMMA) || self.match_text_seq(&[text]) {
            return self.parse_bitwise();
        }
        Ok(None)
    }

    // py: parser.py::Parser._parse_position
    pub fn parse_position_base(&mut self, haystack_first: bool) -> Res {
        self.reach("_parse_position");
        let args = self.parse_csv(Self::parse_bitwise)?;
        let arg = |i: usize| Value::from(args.get(i).copied());
        if self.match_(TokenType::IN) {
            let this = self.parse_bitwise()?;
            return self
                .expression(
                    Kind::StrPosition,
                    [("this", this.into()), ("substr", arg(0))],
                )
                .map(Some);
        }
        let (haystack, needle) = if haystack_first { (0, 1) } else { (1, 0) };
        self.expression(
            Kind::StrPosition,
            [
                ("this", arg(haystack)),
                ("substr", arg(needle)),
                ("position", arg(2)),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_string_agg
    pub(crate) fn parse_string_agg_base(&mut self) -> Res {
        self.reach("_parse_string_agg");
        let mut args = if self.match_(TokenType::DISTINCT) {
            let first = self.parse_disjunction()?;
            let first: Vec<NodeId> = first.into_iter().collect();
            let distinct = self.expression(Kind::Distinct, [("expressions", first.into())])?;
            let mut args = vec![distinct];
            if self.match_(TokenType::COMMA) {
                args.extend(self.parse_csv(Self::parse_disjunction)?);
            }
            args
        } else {
            self.match_(TokenType::ALL);
            self.parse_csv(Self::parse_disjunction)?
        };

        if args.len() == 1
            && let Some(separator) = self.flags.string_agg_default_separator
        {
            args.push(self.ast.string(separator));
        }

        let mut on_overflow = None;
        if self.match_text_seq(&["ON", "OVERFLOW"]) {
            if self.match_text_seq(&["ERROR"]) {
                on_overflow = Some(self.ast.var(Name::Str("ERROR"))?);
            } else {
                self.match_text_seq(&["TRUNCATE"]);
                let this = self.parse_string()?;
                let with_count = self.match_text_seq(&["WITH", "COUNT"])
                    || !self.match_text_seq(&["WITHOUT", "COUNT"]);
                on_overflow = Some(self.expression(
                    Kind::OverflowTruncateBehavior,
                    [("this", this.into()), ("with_count", with_count.into())],
                )?);
            }
        }

        let arg = |args: &[NodeId], i: usize| Value::from(args.get(i).copied());
        let index = self.index;
        if !self.match_(TokenType::R_PAREN) && !args.is_empty() {
            let order = self.parse_order(Some(args[0]), false, true)?;
            let limit = self.parse_limit(order, false, false)?;
            return self
                .expression(
                    Kind::GroupConcat,
                    [("this", limit.into()), ("separator", arg(&args, 1))],
                )
                .map(Some);
        }

        let comments = self.prev_comments.clone();
        if !self.match_text_seq(&["WITHIN", "GROUP"]) {
            self.retreat(index);
            let count = args.len();
            let args = args.into_iter().map(Value::Node).collect();
            let node = self.ast.from_arg_list(Kind::GroupConcat, args);
            return self.validate_expression(node, Some(count)).map(Some);
        }

        // The caller matches the corresponding R_PAREN
        self.match_l_paren(None)?;
        let order = self.parse_order(args.first().copied(), false, true)?;
        let node = self.ast.create(
            Kind::GroupConcat,
            [
                ("this", order.into()),
                ("separator", arg(&args, 1)),
                ("on_overflow", on_overflow.into()),
            ],
        );
        self.finish(node, comments).map(Some)
    }

    // py: parser.py::Parser._parse_xml_element
    pub(super) fn parse_xml_element(&mut self) -> Res {
        let (evalname, this) = if self.match_text_seq(&["EVALNAME"]) {
            (Some(true), self.parse_bitwise()?)
        } else {
            self.match_text_seq(&["NAME"]);
            (None, self.parse_id_var_default()?)
        };
        let expressions = match self.match_(TokenType::COMMA) {
            true => Value::from(self.parse_csv(Self::parse_bitwise)?),
            false => false.into(),
        };
        self.expression(
            Kind::XMLElement,
            [
                ("this", this.into()),
                ("expressions", expressions),
                ("evalname", evalname.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_xml_table
    pub(super) fn parse_xml_table(&mut self) -> Res {
        let mut namespaces = Value::None;
        let mut passing = Value::None;
        let mut columns = Value::None;
        if self.match_text_seq(&["XMLNAMESPACES", "("]) {
            namespaces = self.parse_xml_namespace()?.into();
            self.match_text_seq(&[")", ","]);
        }
        let this = self.parse_string()?;
        if self.match_text_seq(&["PASSING"]) {
            self.match_text_seq(&["BY", "VALUE"]);
            passing = self.parse_csv(Self::parse_column)?.into();
        }
        let by_ref = self.match_text_seq(&["RETURNING", "SEQUENCE", "BY", "REF"]);
        if self.match_text_seq(&["COLUMNS"]) {
            columns = self.parse_csv(Self::parse_field_def)?.into();
        }
        self.expression(
            Kind::XMLTable,
            [
                ("this", this.into()),
                ("namespaces", namespaces),
                ("passing", passing),
                ("columns", columns),
                ("by_ref", by_ref.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_xml_namespace
    fn parse_xml_namespace(&mut self) -> Res<Vec<NodeId>> {
        let mut namespaces = Vec::new();
        loop {
            let uri = if self.match_(TokenType::DEFAULT) {
                self.parse_string()?
            } else {
                let string = self.parse_string()?;
                self.parse_alias(string, false)?
            };
            namespaces.push(self.expression(Kind::XMLNamespace, [("this", uri.into())])?);
            if !self.match_(TokenType::COMMA) {
                return Ok(namespaces);
            }
        }
    }

    // py: parser.py::Parser._parse_json_key_value
    pub fn parse_json_key_value(&mut self) -> Res {
        self.reach("_parse_json_key_value");
        self.match_text_seq(&["KEY"]);
        let key = self.parse_column()?;
        let separators = self.flags.json_key_value_separator_tokens;
        self.match_set(&separators);
        self.match_text_seq(&["VALUE"]);
        let value = self.parse_bitwise()?;
        if key.is_none() && value.is_none() {
            return Ok(None);
        }
        self.expression(
            Kind::JSONKeyValue,
            [("this", key.into()), ("expression", value.into())],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_format_json
    pub fn parse_format_json(&mut self, this: Option<NodeId>) -> Res {
        if this.is_none() || !self.match_text_seq(&["FORMAT", "JSON"]) {
            return Ok(this);
        }
        self.expression(Kind::FormatJson, [("this", this.into())])
            .map(Some)
    }

    // py: parser.py::Parser._parse_on_condition
    pub fn parse_on_condition(&mut self) -> Res {
        self.reach("_parse_on_condition");
        let values = self.flags.on_condition_tokens;
        let (empty, error) = if self.dialect.on_condition_empty_before_error {
            let empty = self.parse_on_handling("EMPTY", values)?;
            (empty, self.parse_on_handling("ERROR", values)?)
        } else {
            let error = self.parse_on_handling("ERROR", values)?;
            (self.parse_on_handling("EMPTY", values)?, error)
        };
        let null = self.parse_on_handling("NULL", values)?;
        if empty.is_none() && error.is_none() && null.is_none() {
            return Ok(None);
        }
        self.expression(
            Kind::OnCondition,
            [("empty", empty), ("error", error), ("null", null)],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_on_handling
    pub fn parse_on_handling(&mut self, on: &str, values: &[&str]) -> Res<Value> {
        for value in values {
            if self.match_text_seq(&[value, "ON", on]) {
                return Ok(format!("{value} ON {on}").into());
            }
        }
        let index = self.index;
        if self.match_(TokenType::DEFAULT) {
            let default = self.parse_bitwise()?;
            if self.match_text_seq(&["ON", on]) {
                return Ok(default.into());
            }
            self.retreat(index);
        }
        Ok(Value::None)
    }

    // py: parser.py::Parser._parse_json_object
    pub fn parse_json_object_base(&mut self, agg: bool) -> Res {
        self.reach("_parse_json_object");
        let expressions = match self.parse_star()? {
            Some(star) => vec![star],
            None => self.parse_csv(|parser| {
                let pair = parser.parse_json_key_value()?;
                parser.parse_format_json(pair)
            })?,
        };
        let null_handling = self.parse_on_handling("NULL", &["NULL", "ABSENT"])?;

        let unique_keys = if self.match_text_seq(&["WITH", "UNIQUE"]) {
            Some(true)
        } else if self.match_text_seq(&["WITHOUT", "UNIQUE"]) {
            Some(false)
        } else {
            None
        };
        self.match_text_seq(&["KEYS"]);

        let return_type = match self.match_text_seq(&["RETURNING"]) {
            true => {
                let typ = self.parse_type(true, false)?;
                Value::from(self.parse_format_json(typ)?)
            }
            false => false.into(),
        };
        let encoding = match self.match_text_seq(&["ENCODING"]) {
            true => Value::from(self.parse_var(false, None, false)?),
            false => false.into(),
        };
        let kind = if agg {
            Kind::JSONObjectAgg
        } else {
            Kind::JSONObject
        };
        self.expression(
            kind,
            [
                ("expressions", expressions.into()),
                ("null_handling", null_handling),
                ("unique_keys", unique_keys.into()),
                ("return_type", return_type),
                ("encoding", encoding),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_json_column_def
    fn parse_json_column_def(&mut self) -> Res {
        let (mut this, mut ordinality, mut kind, mut nested) =
            (None, Value::None, None, Value::None);
        if !self.match_text_seq(&["NESTED"]) {
            this = self.parse_id_var_default()?;
            ordinality = self
                .match_pair(TokenType::FOR, TokenType::ORDINALITY)
                .into();
            kind = self.parse_types(false, false, false, false)?;
        } else {
            nested = true.into();
        }
        let format_json = self.match_text_seq(&["FORMAT", "JSON"]);
        let path = match self.match_text_seq(&["PATH"]) {
            true => Value::from(self.parse_string()?),
            false => false.into(),
        };
        let nested_schema = match nested.truthy() {
            true => Value::from(self.parse_json_schema()?),
            false => Value::None,
        };
        self.expression(
            Kind::JSONColumnDef,
            [
                ("this", this.into()),
                ("kind", kind.into()),
                ("path", path),
                ("nested_schema", nested_schema),
                ("ordinality", ordinality),
                ("format_json", format_json.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_json_schema
    pub fn parse_json_schema(&mut self) -> Res<NodeId> {
        self.match_text_seq(&["COLUMNS"]);
        let columns = self.parse_wrapped_csv(true, Self::parse_json_column_def)?;
        self.expression(Kind::JSONSchema, [("expressions", columns.into())])
    }

    // py: parser.py::Parser._parse_json_table
    pub(super) fn parse_json_table(&mut self) -> Res {
        let this = self.parse_bitwise()?;
        let this = self.parse_format_json(this)?;
        let path = match self.match_(TokenType::COMMA) {
            true => Value::from(self.parse_string()?),
            false => false.into(),
        };
        let error_handling = self.parse_on_handling("ERROR", &["ERROR", "NULL"])?;
        let empty_handling = self.parse_on_handling("EMPTY", &["ERROR", "NULL"])?;
        let schema = self.parse_json_schema()?;
        Ok(Some(self.ast.create(
            Kind::JSONTable,
            [
                ("this", this.into()),
                ("schema", schema.into()),
                ("path", path),
                ("error_handling", error_handling),
                ("empty_handling", empty_handling),
            ],
        )))
    }

    // py: parser.py::Parser._parse_match_against
    pub(super) fn parse_match_against(&mut self) -> Res {
        self.reach("_parse_match_against");
        let expressions = if self.match_text_seq(&["TABLE"]) {
            self.parse_table(TableArgs::default())?
                .into_iter()
                .collect()
        } else {
            self.parse_csv(Self::parse_column)?
        };
        self.match_text_seq(&[")", "AGAINST", "("]);
        let this = self.parse_string()?;

        let modifier = if self.match_text_seq(&["IN", "NATURAL", "LANGUAGE", "MODE"]) {
            match self.match_text_seq(&["WITH", "QUERY", "EXPANSION"]) {
                true => Some("IN NATURAL LANGUAGE MODE WITH QUERY EXPANSION"),
                false => Some("IN NATURAL LANGUAGE MODE"),
            }
        } else if self.match_text_seq(&["IN", "BOOLEAN", "MODE"]) {
            Some("IN BOOLEAN MODE")
        } else if self.match_text_seq(&["WITH", "QUERY", "EXPANSION"]) {
            Some("WITH QUERY EXPANSION")
        } else {
            None
        };
        self.expression(
            Kind::MatchAgainst,
            [
                ("this", this.into()),
                ("expressions", expressions.into()),
                ("modifier", modifier.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_open_json
    pub(super) fn parse_open_json(&mut self) -> Res {
        let this = self.parse_bitwise()?;
        let path = match self.match_(TokenType::COMMA) {
            true => Value::from(self.parse_string()?),
            false => false.into(),
        };
        let mut expressions = Value::None;
        if self.match_pair(TokenType::R_PAREN, TokenType::WITH) {
            self.match_l_paren(None)?;
            expressions = self
                .parse_csv(|parser| {
                    let this = parser.parse_field(true, None, false)?;
                    let kind = parser.parse_types(false, false, true, false)?;
                    let path = parser.parse_string()?;
                    let as_json = parser.match_pair(TokenType::ALIAS, TokenType::JSON);
                    parser
                        .expression(
                            Kind::OpenJSONColumnDef,
                            [
                                ("this", this.into()),
                                ("kind", kind.into()),
                                ("path", path.into()),
                                ("as_json", as_json.into()),
                            ],
                        )
                        .map(Some)
                })?
                .into();
        }
        self.expression(
            Kind::OpenJSON,
            [
                ("this", this.into()),
                ("path", path),
                ("expressions", expressions),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_json_value
    pub fn parse_json_value(&mut self, json_path: bool) -> Res {
        let this = self.parse_bitwise()?;
        self.match_(TokenType::COMMA);
        let mut path = self.parse_bitwise()?;
        let returning = match self.match_(TokenType::RETURNING) {
            true => Value::from(self.parse_types(false, false, true, false)?),
            false => false.into(),
        };
        if json_path {
            path = self.to_json_path(path)?;
        }
        let on_condition = self.parse_on_condition()?;
        self.expression(
            Kind::JSONValue,
            [
                ("this", this.into()),
                ("path", path.into()),
                ("returning", returning),
                ("on_condition", on_condition.into()),
            ],
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_group_concat
    pub fn parse_group_concat(&mut self) -> Res {
        self.reach("_parse_group_concat");
        let mut args = self.parse_csv(|parser| parser.parse_lambda(false))?;
        let mut this = None;
        if let Some(&last) = args.last() {
            // ORDER BY is the last (or only) expression and has consumed the one before it
            if self.ast.is(last, Kind::Order) {
                let inner = self.ast.child(last, "this");
                args.pop();
                args.extend(inner);
                let joined = match inner {
                    Some(inner) => Some(self.concat_group_args(inner, &args)?),
                    None => None,
                };
                self.ast.set(last, "this", joined);
                this = Some(last);
            } else {
                this = Some(self.concat_group_args(args[0], &args)?);
            }
        }
        let separator = match self.match_(TokenType::SEPARATOR) {
            true => self.parse_field(false, None, false)?,
            false => None,
        };
        self.expression(
            Kind::GroupConcat,
            [("this", this.into()), ("separator", separator.into())],
        )
        .map(Some)
    }

    /// `concat_exprs` of `_parse_group_concat`.
    fn concat_group_args(&mut self, node: NodeId, args: &[NodeId]) -> Res<NodeId> {
        let distinct: Vec<NodeId> = match self.ast.is(node, Kind::Distinct) {
            true => self
                .ast
                .expressions(node)
                .iter()
                .filter_map(Value::as_node)
                .collect(),
            false => Vec::new(),
        };
        if distinct.len() <= 1
            && let &[only] = args
        {
            return Ok(only);
        }
        let merge = distinct.len() > 1;
        let parts = if merge { distinct } else { args.to_vec() };
        let coalesce = self.dialect.concat_coalesce;
        let concat = self.expression(
            Kind::Concat,
            [
                ("expressions", parts.into()),
                ("safe", true.into()),
                ("coalesce", coalesce.into()),
            ],
        )?;
        if merge {
            self.ast.set(node, "expressions", vec![concat]);
            return Ok(node);
        }
        Ok(concat)
    }

    // py: dialects/dialect.py::Dialect.to_json_path
    pub fn to_json_path(&mut self, path: Option<NodeId>) -> Res {
        let Some(node) = path.filter(|&node| self.ast.is(node, Kind::Literal)) else {
            return Ok(path);
        };
        let name = self.dialect.data.name;
        if name == "duckdb"
            && let Some(path) = crate::parsers::duckdb::to_json_path(self, node)?
        {
            return Ok(Some(path));
        }
        let mut text = self.ast.name(node).to_owned();
        if self.ast.is_number(node) {
            text = format!("[{text}]");
        }
        Ok(match crate::jsonpath::parse(&text, name) {
            Ok((ast, root)) => Some(self.ast.copy_from(&ast, root)),
            Err(error) => {
                let start = text.trim_start();
                if self.dialect.strict_json_path_syntax
                    && !start.starts_with("lax")
                    && !start.starts_with("strict")
                {
                    let message = format!("Invalid JSON path syntax. {error}");
                    crate::log::log(crate::log::Source::ParserWarning, message);
                }
                path
            }
        })
    }
}

/// `DataType.TEMPORAL_TYPES`.
// py: expressions/datatypes.py::DataType.TEMPORAL_TYPES
pub(crate) const TEMPORAL_TYPES: &[DType] = &[
    DType::DATE,
    DType::DATE32,
    DType::DATETIME,
    DType::DATETIME2,
    DType::DATETIME64,
    DType::SMALLDATETIME,
    DType::TIME,
    DType::TIMESTAMP,
    DType::TIMESTAMPNTZ,
    DType::TIMESTAMPLTZ,
    DType::TIMESTAMPTZ,
    DType::TIMESTAMPMS,
    DType::TIMESTAMPNS,
    DType::TIMESTAMPS,
    DType::TIMETZ,
];

/// `exp.SAFE_IDENTIFIER_RE.fullmatch`.
fn is_safe_name(text: &str) -> bool {
    !text.ends_with('\n') && crate::dialects::is_safe_identifier(text)
}
