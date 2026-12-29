//! Function calls and the constructs written like them.

use crate::expressions::Name;
use crate::time::format_time;
use std::sync::Arc;

use super::query::TableArgs;
use super::{Parser, Res, token_get, upper_buf, upper_is, upper_text, with_upper};
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::{Entry, TokenSet};
use crate::overrides::Overrides;
use crate::parsers::{FunctionFn, Key, Table, ported};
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

// py: expressions/core.py::SQLGLOT_ANONYMOUS
const SQLGLOT_ANONYMOUS: &str = "sqlglot.anonymous";

/// A `FUNCTIONS` entry ready to be called.
enum Builder {
    FromArgList(Kind),
    Ported(FunctionFn),
    User(Arc<dyn Overrides>, String),
}

/// Builds a function node from positional `NodeId` arguments without allocating a `Vec<Value>`.
// py: expressions/core.py::Func.from_arg_list
pub(crate) fn create_from_arg_list(ast: &mut Ast, kind: Kind, args: Vec<NodeId>) -> NodeId {
    let sig = kind.signature();
    let Some(var_len) = sig.var_len_arg_key else {
        let id = ast.push(kind);
        ast.init(
            id,
            sig.arg_types
                .iter()
                .zip(args)
                .map(|((key, _), node)| (*key, Value::Node(node))),
        );
        return id;
    };
    let fixed_count = sig
        .arg_types
        .iter()
        .take_while(|(key, _)| *key != var_len)
        .count();
    let mut iter = args.into_iter();
    let id = ast.push(kind);
    match fixed_count {
        0 => {
            let rest: Vec<Value> = iter.map(Value::Node).collect();
            ast.init(id, [(var_len, Value::List(rest))]);
        }
        1 => {
            let first = iter.next().map(Value::Node);
            let rest: Vec<Value> = iter.map(Value::Node).collect();
            match first {
                Some(first) => {
                    let key0 = sig.arg_types[0].0;
                    ast.init(id, [(key0, first), (var_len, Value::List(rest))]);
                }
                None => ast.init(id, [(var_len, Value::List(rest))]),
            }
        }
        _ => {
            let mut own = Vec::with_capacity(fixed_count + 1);
            for (key, _) in &sig.arg_types[..fixed_count] {
                let Some(node) = iter.next() else { break };
                own.push((*key, Value::Node(node)));
            }
            let rest: Vec<Value> = iter.map(Value::Node).collect();
            own.push((var_len, Value::List(rest)));
            ast.init(id, own);
        }
    }
    id
}

impl Parser {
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
        // Also parses the ODBC {fn <function>} syntax.
        let mut fn_syntax = false;
        if self.peek(TokenType::L_BRACE)
            && self.has_next()
            && upper_is(&self.next_token().text, "FN")
        {
            self.advance_by(2);
            fn_syntax = true;
        }

        let func = self
            .nested(|parser| parser.parse_function_call(anonymous, optional_parens, any_token))?;

        if fn_syntax {
            self.match_(TokenType::R_BRACE);
        }
        if let Some(call) = func {
            self.note_call(call);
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

        let prev_type = self.prev_type();
        let token_type = self.curr_type();
        let flags = self.flags;
        let tables = self.tables;

        let after_dot = prev_type == TokenType::DOT;
        if optional_parens && !after_dot && !flags.invalid_func_name_tokens.contains(token_type) {
            if self.prior_is_function && self.curr().text.eq_ignore_ascii_case("PRIOR") {
                self.advance();
                let this = self.parse_bitwise()?;
                let prior = node!(self, Kind::Prior, this)?;
                return self.parse_window(Some(prior), false);
            }
            let no_paren = tables.no_paren_function_parsers.get_ci(&self.curr().text);
            if no_paren.is_some_and(|entry| entry != Entry::Null) {
                let mut buf = [0u8; 64];
                let owned;
                let upper = match upper_buf(&self.curr().text, &mut buf) {
                    Some(upper) => upper,
                    None => {
                        owned = self.curr().text.to_uppercase();
                        &owned
                    }
                };
                let key = Key::Str(upper);
                if let Some(parse) = self.parser_entry(no_paren, Table::NoParenFunction, key)? {
                    self.advance();
                    let this = parse(self)?;
                    return self.parse_window(this, false);
                }
            }
        }

        if self.next_type() != TokenType::L_PAREN {
            if optional_parens
                && !after_dot
                && let Some(kind) = tables.no_paren_functions.get(token_type)
            {
                self.advance();
                return node!(self, kind).map(Some);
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

        let curr = self.curr();
        let (line, col, start, end) = (curr.line, curr.col, curr.start, curr.end);
        let text = curr.text.clone();
        let comments = curr.comments.clone();
        let mut upper_buf_arr = [0u8; 64];
        let upper_owned;
        let upper = match upper_buf(&text, &mut upper_buf_arr) {
            Some(upper) => upper,
            None => {
                upper_owned = text.to_uppercase();
                &upper_owned
            }
        };

        self.advance_by(2);

        let parser_entry = tables
            .function_parsers
            .get_upper(upper)
            .filter(|entry| *entry != Entry::Null);
        let result = if parser_entry.is_some() && !anonymous {
            let key = Key::Str(upper);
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
                    self.advance_by(-1);
                    expr = self.parse_bitwise()?;
                }

                if let Some(expr) = expr {
                    let id = make!(self.ast, predicate, this = expr);
                    return self.finish(id, comments).map(Some);
                }
            }

            let builder = self.function_builder(upper)?;
            let mut known = builder.filter(|_| !anonymous);
            let alias = known.is_none() || flags.functions_with_aliased_args.contains(&upper);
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
                let count = crate::parsers::tsql::builder_arg_count(self, upper, &args);
                let func = match builder {
                    Builder::FromArgList(kind) => create_from_arg_list(&mut self.ast, kind, args),
                    Builder::Ported(build) => build(self, args)?,
                    Builder::User(user, name) => user.function(self, &name, &args)?,
                };
                let func = self.validate_expression(func, Some(count))?;
                if let Some(key) = self.dialect.original_name_meta_key {
                    self.ast[func].meta.insert(key.into(), text.as_str());
                }
                func
            } else {
                let this = if token_type == TokenType::IDENTIFIER {
                    let identifier = make!(
                        self.ast,
                        Kind::Identifier,
                        this = text.as_str(),
                        quoted = true
                    );
                    self.update_positions_raw(identifier, line, col, start, end);
                    Value::from(identifier)
                } else {
                    Value::from(text.as_str())
                };
                node!(self, Kind::Anonymous, this, expressions = args)?
            };
            self.update_positions_raw(node, line, col, start, end);
            Some(node)
        };

        if let Some(node) = result {
            self.ast.add_comments(node, &comments, false);
            // Calls written in Spark keep what sqlglot drops on the way to Spark (docs/fixes.md)
            const KEPT: [Kind; 5] = [
                Kind::ParseJSON,
                Kind::Collate,
                Kind::ArgMax,
                Kind::ArgMin,
                Kind::ToChar,
            ];
            if self.ast.is_any(node, &KEPT) {
                self.note_spark(node);
            }
        }

        if parser_entry.is_some() {
            self.match_expr(TokenType::R_PAREN, result);
        } else {
            self.match_r_paren(result)?;
        }
        self.parse_window(result, false)
    }

    fn function_builder(&self, name: &str) -> Res<Option<Builder>> {
        if let Some(user) = &self.user
            && user.has_function(name)
        {
            return Ok(Some(Builder::User(user.clone(), name.to_owned())));
        }
        let entry = self.tables.functions.get_upper(name);
        Ok(match entry {
            None | Some(Entry::Null) => None,
            Some(Entry::FromArgList(kind)) => Some(Builder::FromArgList(kind)),
            Some(_) => {
                let key = Key::Str(name);
                Some(Builder::Ported(ported(
                    entry,
                    Table::Function,
                    key,
                    |port| (port.function)(name),
                )?))
            }
        })
    }

    // py: parser.py::Parser._parse_function_args
    pub fn parse_function_args_base(&mut self, alias: bool) -> Res<Vec<NodeId>> {
        self.parse_csv(|parser| parser.parse_lambda(alias))
    }

    // py: parser.py::Parser._kv_to_prop_eq
    pub fn kv_to_prop_eq(
        &mut self,
        mut expressions: Vec<NodeId>,
        parse_map: bool,
    ) -> Res<Vec<NodeId>> {
        let flags = self.flags;
        for (index, slot) in expressions.iter_mut().enumerate() {
            let mut e = *slot;
            if self.ast.is_any(e, flags.key_value_definitions) {
                if self.ast.is(e, Kind::Alias) {
                    let this = self.ast.get(e, "alias").clone();
                    let expression = self.ast.get(e, "this").clone();
                    e = node!(self, Kind::PropertyEQ, this, expression)?;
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
                    e = node!(self, Kind::PropertyEQ, this, expression)?;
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

            *slot = e;
        }
        Ok(expressions)
    }

    // py: parser.py::Parser._to_prop_eq
    pub fn to_prop_eq_base(&mut self, expression: NodeId, _index: usize) -> Res<NodeId> {
        self.reach("_to_prop_eq");
        Ok(expression)
    }

    fn is_lambda_arrow(&self, token_type: TokenType) -> bool {
        self.tables.lambdas.contains(token_type)
    }

    /// Whether a token that `wanted` accepts comes before the argument starting here ends.
    pub(crate) fn ahead_in_argument(&self, wanted: impl Fn(TokenType) -> bool) -> bool {
        let mut depth = 0usize;
        // The commas of `map<int, int>` do not end the argument. Taking a `<` for a type's where
        // it is none only means looking further.
        let mut angles = 0usize;
        for at in self.index.. {
            let token_type = self.token(at).token_type;
            match token_type {
                TokenType::L_PAREN | TokenType::L_BRACKET | TokenType::L_BRACE => depth += 1,
                TokenType::R_PAREN | TokenType::R_BRACKET | TokenType::R_BRACE => {
                    let Some(outer) = depth.checked_sub(1) else {
                        break;
                    };
                    depth = outer;
                }
                TokenType::LT
                    if self
                        .flags
                        .nested_type_tokens
                        .contains(self.token(at - 1).token_type) =>
                {
                    angles += 1;
                }
                TokenType::GT => angles = angles.saturating_sub(1),
                TokenType::COMMA if depth == 0 && angles == 0 => break,
                TokenType::SENTINEL => break,
                _ if depth == 0 && wanted(token_type) => return true,
                _ => {}
            }
        }
        false
    }

    fn parse_lambda_body(&mut self, token_type: TokenType, expressions: Vec<NodeId>) -> Res {
        let entry = self.tables.lambdas.get(token_type);
        let key = Key::Token(token_type);
        let parse = ported(entry, Table::Lambda, key, |port| (port.lambda)(token_type))?;
        parse(self, expressions)
    }

    // py: parser.py::Parser._parse_atom
    pub fn parse_atom_base(&mut self) -> Res {
        self.reach("_parse_atom");
        if self.flags.identifier_tokens.contains(self.curr_type())
            && let Some(column) = self.parse_column()?
        {
            return Ok(Some(column));
        }

        let token_type = self.curr_type();
        if !self.tables.primary_parsers.contains(token_type) {
            return Ok(None);
        }

        let next = self.next_type();
        if self.tables.column_operators.contains(next)
            || self.flags.column_postfix_tokens.contains(next)
            || (matches!(token_type, TokenType::STRING | TokenType::RAW_STRING)
                && matches!(next, TokenType::STRING | TokenType::RAW_STRING))
        {
            return Ok(None);
        }

        if token_type == TokenType::NUMBER && self.tables.base_number_primary {
            self.advance();
            let prev = self.prev();
            let (line, col, start, end) = (prev.line, prev.col, prev.start, prev.end);
            let text = prev.text.clone();
            let node = make!(self.ast, Kind::Literal, this = text, is_string = false);
            self.update_positions_raw(node, line, col, start, end);
            return self.finish(node, Vec::new()).map(Some);
        }
        if token_type == TokenType::STRING && self.tables.base_string_primary {
            self.advance();
            let prev = self.prev();
            let (line, col, start, end) = (prev.line, prev.col, prev.start, prev.end);
            let text = prev.text.clone();
            let node = make!(self.ast, Kind::Literal, this = text, is_string = true);
            self.update_positions_raw(node, line, col, start, end);
            let node = self.finish(node, Vec::new()).map(Some)?;
            self.join_continued_strings(node);
            return Ok(node);
        }

        let token = self.curr().clone();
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

        // Without an arrow after the argument, parsing it here only means parsing it twice, and
        // doubles the work at every level where an argument can be any field (Materialize).
        let arrow_ahead = self.ahead_in_argument(|token_type| self.is_lambda_arrow(token_type));

        if arrow_ahead && self.match_(TokenType::L_PAREN) {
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
        } else if arrow_ahead && (self.flags.typed_lambda_args || self.is_lambda_arrow(next)) {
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
            Some(node!(self, Kind::Distinct, expressions)?)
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
            return node!(self, Kind::Per, this, expressions = keys).map(Some);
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
        node!(self, Kind::Ordered, this, nulls_first = false, with_fill).map(Some)
    }

    // py: parser.py::Parser._parse_respect_or_ignore_nulls
    pub fn parse_respect_or_ignore_nulls(&mut self, this: Option<NodeId>) -> Res {
        if self.curr_type() == TokenType::VAR {
            if self.match_text_seq(&["IGNORE", "NULLS"]) {
                return node!(self, Kind::IgnoreNulls, this).map(Some);
            }
            if self.match_text_seq(&["RESPECT", "NULLS"]) {
                return node!(self, Kind::RespectNulls, this).map(Some);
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
        let max = !upper_is(&self.prev().text, "MIN");
        let column = self.parse_column()?;
        node!(self, Kind::HavingMax, this, expression = column, max).map(Some)
    }

    // py: parser.py::Parser._parse_case
    pub fn parse_case_base(&mut self) -> Res {
        if self.peek(TokenType::DOT) {
            // case.* is valid in some dialects, e.g. Spark and Snowflake.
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
            ifs.push(node!(self, Kind::If, this, true = then)?);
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

        let id = make!(self.ast, Kind::Case, this = expression, ifs, default);
        self.finish(id, comments).map(Some)
    }

    // py: parser.py::Parser._parse_if
    pub fn parse_if_base(&mut self) -> Res {
        self.reach("_parse_if");
        // Check the name, not TokenType.L_PAREN, so that IF(cond, then, else) works.
        if self.match_(TokenType::L_PAREN) {
            let args = self.parse_csv(|parser| {
                let this = parser.parse_assignment()?;
                parser.parse_alias(this, true)
            })?;
            let count = args.len();
            let this = create_from_arg_list(&mut self.ast, Kind::If, args);
            let this = self.validate_expression(this, Some(count))?;
            self.match_r_paren(None)?;
            return Ok(Some(this));
        }

        let index = self.index - 1;
        if self.flags.no_paren_if_commands && index == 0 {
            let start = self.prev().clone();
            return self.parse_as_command(&start).map(Some);
        }
        // `IF[..]` without a THEN ahead: the condition is bound to be dropped, then parsed again.
        if self.peek(TokenType::L_BRACKET) && !self.then_ahead() {
            self.retreat(index);
            return Ok(None);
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
        node!(
            self,
            Kind::If,
            this = condition,
            true = true_,
            false = false_
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_cast
    /// `CAST(x AS <temporal> FORMAT ...)`: a string to date or time conversion.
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
        // A missing format prints as the string "None".
        let format = format_time(text, &mapping, None).unwrap_or_else(|| "None".to_owned());
        let format = self.ast.string(&format);
        let is_date = self.ast.this(to).as_dtype() == Some(DType::DATE);
        let kind = match is_date {
            true => Kind::StrToDate,
            false => Kind::StrToTime,
        };
        let this = node!(self, kind, this, format, safe)?;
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
                return node!(self, Kind::CastToStrType, this, to).map(Some);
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
            let mut buf = [0u8; 64];
            let owned;
            let raw = self.ast.name(part);
            let name = match upper_buf(raw, &mut buf) {
                Some(upper) => upper,
                None => {
                    owned = raw.to_uppercase();
                    &owned
                }
            };
            // Presto numbers Sunday as 7, unlike the other dialects.
            if matches!(
                self.dialect.data.name,
                "presto" | "trino" | "athena" | "dune"
            ) && self.ast.is(part, Kind::Var)
                && matches!(name, "DOW" | "DAY_OF_WEEK")
            {
                return node!(self, Kind::DayOfWeekIso, this = expression).map(Some);
            }
            if let Some(entry) = self.class.entry(|flags| flags.extract_functions, name) {
                let key = Key::Str(name);
                let build = ported(Some(entry), Table::Function, key, |port| {
                    (port.function)(name)
                })?;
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
        node!(self, Kind::Extract, this = part, expression = value)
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
                node!(self, kind, this)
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
            this = Some(node!(self, Kind::WithinGroup, this, expression = order)?);
        }

        // SQL spec defines an optional [ { IGNORE | RESPECT } NULLS ] OVER
        if self.match_pair(TokenType::FILTER, TokenType::L_PAREN) {
            self.match_(TokenType::WHERE);
            let where_ = self.parse_where(true)?;
            this = Some(node!(self, Kind::Filter, this, expression = where_)?);
            self.match_r_paren(None)?;
        }

        if let Some(aggregate) = this
            && self.ast.is(aggregate, Kind::AggFunc)
        {
            this = Some(self.hoist_nulls(aggregate)?);
        }

        this = self.parse_respect_or_ignore_nulls(this)?;

        // BigQuery named window: `x AS (PARTITION BY ...)`.
        let mut over = None;
        if alias {
            self.match_(TokenType::ALIAS);
        } else if !self.match_window_start() {
            return Ok(this);
        } else {
            over = Some(upper_text(&self.prev().text));
        }

        if comments.as_ref().is_some_and(|c| !c.is_empty())
            && let Some(func) = func
        {
            self.ast.pop_comments(func);
        }
        let comments = comments.unwrap_or_default();

        if !self.match_(TokenType::L_PAREN) {
            let name = self.parse_id_var(false, None)?;
            let id = make!(self.ast, Kind::Window, this, alias = name, over);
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
        .then(|| self.prev().text.clone());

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

            Some(node!(
                self,
                Kind::WindowSpec,
                kind,
                start,
                start_side,
                end,
                end_side,
                exclude
            )?)
        } else {
            None
        };

        self.match_r_paren(None)?;

        let id = make!(
            self.ast,
            Kind::Window,
            this,
            partition_by = partition,
            order,
            spec,
            alias = window_alias,
            over,
            first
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
            let excluding = node!(self, Kind::PartitionByExcluding, expressions)?;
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

    // py: parser.py::Parser._parse_window_spec
    fn parse_window_spec(&mut self) -> Res<(Value, Option<crate::tokens::Text>)> {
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
            .then(|| self.prev().text.clone());
        Ok((value, side))
    }
}

impl Parser {
    // py: parser.py::parse_distinct_arg_functions
    pub(crate) fn parse_distinct_arg_function(&mut self) -> Res {
        let name = self.token(self.index - 2).text.clone();
        let args = self.parse_distinct_args(0)?;
        with_upper(&name, |upper| self.build_function(upper, args))
    }

    pub(crate) fn has_function(&self, name: &str) -> Res<bool> {
        Ok(self.function_builder(name)?.is_some())
    }

    pub(crate) fn build_function(&mut self, name: &str, args: Vec<NodeId>) -> Res<Option<NodeId>> {
        Ok(match self.function_builder(name)? {
            Some(Builder::FromArgList(kind)) => {
                Some(create_from_arg_list(&mut self.ast, kind, args))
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
            args[distinct_index] = node!(self, Kind::Distinct, expressions = vec![target])?;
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
        node!(self, Kind::Chr, expressions, charset).map(Some)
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
            return node!(self, Kind::Anonymous, this = name, expressions = args).map(Some);
        };
        let to = match self.match_(TokenType::ALIAS) {
            true => Value::from(self.parse_types(false, false, true, false)?),
            false => false.into(),
        };
        node!(self, Kind::WeightString, this, to).map(Some)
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
            return node!(
                self,
                Kind::Decode,
                this = args.first().copied(),
                charset = args.get(1).copied()
            )
            .map(Some);
        }
        node!(self, Kind::DecodeCase, expressions = args).map(Some)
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
        let node = make!(self.ast, Kind::TableArgument, this = table);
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
        let node = create_from_arg_list(&mut self.ast, Kind::Initcap, args);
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
        node!(self, Kind::Normalize, this, form).map(Some)
    }

    // py: parser.py::Parser._parse_overlay
    pub(super) fn parse_overlay(&mut self) -> Res {
        let this = self.parse_bitwise()?;
        let expression = self.parse_overlay_arg("PLACING")?;
        let from = self.parse_overlay_arg("FROM")?;
        let for_ = self.parse_overlay_arg("FOR")?;
        node!(self, Kind::Overlay, this, expression, from_ = from, for_).map(Some)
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
            return node!(self, Kind::StrPosition, this, substr = arg(0)).map(Some);
        }
        let (haystack, needle) = if haystack_first { (0, 1) } else { (1, 0) };
        node!(
            self,
            Kind::StrPosition,
            this = arg(haystack),
            substr = arg(needle),
            position = arg(2)
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_string_agg
    pub(crate) fn parse_string_agg_base(&mut self) -> Res {
        self.reach("_parse_string_agg");
        let mut args = if self.match_(TokenType::DISTINCT) {
            let first = self.parse_disjunction()?;
            let first: Vec<NodeId> = first.into_iter().collect();
            let distinct = node!(self, Kind::Distinct, expressions = first)?;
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
                on_overflow = Some(node!(
                    self,
                    Kind::OverflowTruncateBehavior,
                    this,
                    with_count
                )?);
            }
        }

        let arg = |args: &[NodeId], i: usize| Value::from(args.get(i).copied());
        let index = self.index;
        if !self.match_(TokenType::R_PAREN) && !args.is_empty() {
            let order = self.parse_order(Some(args[0]), false, true)?;
            let limit = self.parse_limit(order, false, false)?;
            return node!(
                self,
                Kind::GroupConcat,
                this = limit,
                separator = arg(&args, 1)
            )
            .map(Some);
        }

        let comments = self.prev_comments.clone();
        if !self.match_text_seq(&["WITHIN", "GROUP"]) {
            self.retreat(index);
            let count = args.len();
            let node = create_from_arg_list(&mut self.ast, Kind::GroupConcat, args);
            return self.validate_expression(node, Some(count)).map(Some);
        }

        // The caller consumes the matching R_PAREN.
        self.match_l_paren(None)?;
        let order = self.parse_order(args.first().copied(), false, true)?;
        let node = make!(
            self.ast,
            Kind::GroupConcat,
            this = order,
            separator = arg(&args, 1),
            on_overflow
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
        node!(self, Kind::XMLElement, this, expressions, evalname).map(Some)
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
        node!(
            self,
            Kind::XMLTable,
            this,
            namespaces,
            passing,
            columns,
            by_ref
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
            namespaces.push(node!(self, Kind::XMLNamespace, this = uri)?);
            if !self.match_(TokenType::COMMA) {
                return Ok(namespaces);
            }
        }
    }

    /// `KEY` starts `KEY k VALUE v`, but is the column in `(key, v)` and `(key VALUE v)`.
    fn key_is_a_column(&mut self) -> bool {
        if matches!(
            self.next_type(),
            TokenType::COMMA | TokenType::COLON | TokenType::R_PAREN
        ) {
            return true;
        }
        let word = |p: &Self, ahead| {
            let token = p.token(p.index + ahead);
            token.token_type == TokenType::VAR && token.text.eq_ignore_ascii_case("VALUE")
        };
        // `KEY value VALUE v`: the column after KEY is the one named `value`
        let operand_after_both = word(self, 2)
            && matches!(
                self.token(self.index + 3).token_type,
                TokenType::VAR
                    | TokenType::IDENTIFIER
                    | TokenType::STRING
                    | TokenType::NUMBER
                    | TokenType::L_PAREN
            );
        word(self, 1) && !operand_after_both
    }

    // py: parser.py::Parser._parse_json_key_value
    pub fn parse_json_key_value(&mut self) -> Res {
        self.reach("_parse_json_key_value");
        if !self.key_is_a_column() {
            self.match_text_seq(&["KEY"]);
        }
        let key = self.parse_column()?;
        let separators = self.flags.json_key_value_separator_tokens;
        // `value` after a separator is a column
        if !self.match_set(&separators) {
            self.match_text_seq(&["VALUE"]);
        }
        let value = self.parse_bitwise()?;
        if key.is_none() && value.is_none() {
            return Ok(None);
        }
        node!(self, Kind::JSONKeyValue, this = key, expression = value).map(Some)
    }

    // py: parser.py::Parser._parse_format_json
    pub fn parse_format_json(&mut self, this: Option<NodeId>) -> Res {
        if this.is_none() || !self.match_text_seq(&["FORMAT", "JSON"]) {
            return Ok(this);
        }
        node!(self, Kind::FormatJson, this).map(Some)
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
        node!(self, Kind::OnCondition, empty, error, null).map(Some)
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
        node!(
            self,
            kind,
            expressions,
            null_handling,
            unique_keys,
            return_type,
            encoding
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
        node!(
            self,
            Kind::JSONColumnDef,
            this,
            kind,
            path,
            nested_schema,
            ordinality,
            format_json
        )
        .map(Some)
    }

    // py: parser.py::Parser._parse_json_schema
    #[recursive::recursive]
    pub fn parse_json_schema(&mut self) -> Res<NodeId> {
        self.match_text_seq(&["COLUMNS"]);
        let columns = self.parse_wrapped_csv(true, Self::parse_json_column_def)?;
        node!(self, Kind::JSONSchema, expressions = columns)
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
        Ok(Some(make!(
            self.ast,
            Kind::JSONTable,
            this,
            schema,
            path,
            error_handling,
            empty_handling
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
        node!(self, Kind::MatchAgainst, this, expressions, modifier).map(Some)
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
                    node!(parser, Kind::OpenJSONColumnDef, this, kind, path, as_json).map(Some)
                })?
                .into();
        }
        node!(self, Kind::OpenJSON, this, path, expressions).map(Some)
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
        node!(self, Kind::JSONValue, this, path, returning, on_condition).map(Some)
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
        node!(self, Kind::GroupConcat, this, separator).map(Some)
    }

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
        let concat = node!(
            self,
            Kind::Concat,
            expressions = parts,
            safe = true,
            coalesce
        )?;
        if merge {
            self.ast.set(node, "expressions", vec![concat]);
            return Ok(node);
        }
        Ok(concat)
    }

    // py: dialects/dialect.py::Dialect.to_json_path
    pub fn to_json_path(&mut self, path: Option<NodeId>) -> Res {
        self.dialect.to_json_path(&mut self.ast, path)
    }
}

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

fn is_safe_name(text: &str) -> bool {
    !text.ends_with('\n') && crate::dialects::is_safe_identifier(text)
}
