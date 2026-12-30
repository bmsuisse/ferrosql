use super::{ErrorLevel, Parser, ParserOptions, Res, token_get, upper_text, with_upper};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::{Entry, TokenSet};
use crate::errors::ParseError;
use crate::expressions::Name;
use crate::parsers::listed;
use crate::tokens::TokenType;

hooks! { types;
    parse_types => parse_types_base(check_func: bool, schema: bool, allow_identifiers: bool, with_collation: bool) -> Res;
    parse_struct_types => parse_struct_types_base(type_required: bool) -> Res;
    parse_user_defined_type => parse_user_defined_type_base(identifier: NodeId) -> Res<NodeId>;
    parse_vector_expressions => parse_vector_expressions_base(expressions: Vec<NodeId>) -> Res<Vec<NodeId>>;
}

impl Parser {
    // py: parser.py::Parser._parse_vector_expressions
    pub fn parse_vector_expressions_base(
        &mut self,
        mut expressions: Vec<NodeId>,
    ) -> Res<Vec<NodeId>> {
        self.reach("_parse_vector_expressions");
        if let Some(first) = expressions.first().copied() {
            let name = self.ast.name(first).to_owned();
            expressions[0] = self.data_type_from_str(&name, false)?;
        }
        Ok(expressions)
    }

    // py: parser.py::Parser._parse_type_size
    pub fn parse_type_size(&mut self) -> Res {
        // Databricks' `GEOMETRY(ANY)`: any SRID, not the aggregate
        if self.curr_type() == TokenType::ANY && self.next_type() == TokenType::R_PAREN {
            self.advance_by(1);
            let this = self.ast.var(Name::Str("ANY"))?;
            return node!(self, Kind::DataTypeParam, this).map(Some);
        }
        let Some(mut this) = self.parse_type(true, false)? else {
            return Ok(None);
        };
        if self.ast.is(this, Kind::Column) && self.ast.text(this, "table").is_empty() {
            let name = upper_text(self.ast.name(this));
            this = self.ast.var(Name::Str(&name))?;
        }
        let expression = self.parse_var(true, None, false)?;
        node!(self, Kind::DataTypeParam, this, expression).map(Some)
    }

    fn new_data_type<const N: usize>(&mut self, args: [(&'static str, Value); N]) -> NodeId {
        self.ast.create(Kind::DataType, args)
    }

    // py: parser.py::Parser._parse_types
    pub fn parse_types_base(
        &mut self,
        check_func: bool,
        schema: bool,
        allow_identifiers: bool,
        with_collation: bool,
    ) -> Res {
        self.reach("_parse_types");
        let found = self.nested(|parser| {
            parser.parse_data_type(check_func, schema, allow_identifiers, with_collation)
        })?;
        // Spark has a TIME type of its own, which sqlglot writes as TIMESTAMP.
        if let Some(time) =
            found.filter(|&node| self.ast.get(node, "this").as_dtype() == Some(DType::TIME))
        {
            self.note_spark(time);
        }
        Ok(found)
    }

    fn parse_data_type(
        &mut self,
        check_func: bool,
        schema: bool,
        allow_identifiers: bool,
        with_collation: bool,
    ) -> Res {
        let index = self.index;
        let mut this = None;
        let flags = self.flags;

        let mut type_token = if self.match_set(&flags.type_tokens) {
            self.prev_type()
        } else {
            let identifier = match allow_identifiers {
                true => self.parse_id_var(false, Some(TokenSet::new(&[TokenType::VAR])))?,
                false => None,
            };
            let Some(identifier) = identifier else {
                return Ok(None);
            };
            if !self.ast.is(identifier, Kind::Identifier) {
                return Ok(None);
            }
            let name = self.ast.name(identifier).to_owned();
            if self.ast.get(identifier, "quoted").truthy()
                && flags.quoted_types_to_preserve.contains(&name.as_str())
            {
                this = Some(self.new_data_type([
                    ("this", DType::USERDEFINED.into()),
                    ("kind", identifier.into()),
                ]));
                TokenType::VAR
            } else {
                let tokens = self.dialect.tokenize(&name).ok();
                let first = tokens.as_ref().and_then(|tokens| tokens.first());
                match first.map(|token| token.token_type) {
                    Some(token) if flags.type_tokens.contains(token) => {
                        if tokens.is_some_and(|tokens| tokens.len() > 1) {
                            return self.data_type_from_str(&name, false).map(Some);
                        }
                        token
                    }
                    _ if self.dialect.supports_user_defined_types => {
                        this = Some(self.parse_user_defined_type(identifier)?);
                        // No type token: `VAR` is in none of the type token sets
                        TokenType::VAR
                    }
                    _ => {
                        self.retreat(self.index - 1);
                        return Ok(None);
                    }
                }
            }
        };

        if type_token == TokenType::PSEUDO_TYPE || type_token == TokenType::OBJECT_IDENTIFIER {
            let kind = match type_token {
                TokenType::PSEUDO_TYPE => Kind::PseudoType,
                _ => Kind::ObjectIdentifier,
            };
            let name = upper_text(&self.prev().text);
            return node!(self, kind, this = name).map(Some);
        }

        // https://materialize.com/docs/sql/types/map/
        if type_token == TokenType::MAP && self.match_(TokenType::L_BRACKET) {
            let key_type = self.parse_types(check_func, schema, allow_identifiers, false)?;
            if !self.match_(TokenType::FARROW) {
                self.retreat(index);
                return Ok(None);
            }
            let value_type = self.parse_types(check_func, schema, allow_identifiers, false)?;
            if !self.match_(TokenType::R_BRACKET) {
                self.retreat(index);
                return Ok(None);
            }
            let expressions: Vec<Value> = vec![key_type.into(), value_type.into()];
            return Ok(Some(self.new_data_type([
                ("this", DType::MAP.into()),
                ("expressions", expressions.into()),
                ("nested", true.into()),
            ])));
        }

        let nested = flags.nested_type_tokens.contains(type_token);
        let is_struct = flags.struct_type_tokens.contains(type_token);
        let is_aggregate = flags.aggregate_type_tokens.contains(type_token);
        let mut expressions: Option<Vec<NodeId>> = None;
        let mut maybe_func = false;

        if self.match_(TokenType::L_PAREN) {
            // An empty aggregate type leaves the cursor where it is, so it takes the long way.
            let empty_aggregate = is_aggregate && self.peek(TokenType::R_PAREN);
            if check_func && !empty_aggregate && self.parens_are_a_call(type_token, nested)? {
                self.retreat(index);
                return Ok(None);
            }
            expressions = Some(if is_struct {
                self.parse_csv(|parser| parser.parse_struct_types(true))?
            } else if nested {
                let parsed = self.parse_csv(|parser| {
                    parser.parse_types(check_func, schema, allow_identifiers, false)
                })?;
                if type_token == TokenType::NULLABLE && parsed.len() == 1 {
                    let inner = parsed[0];
                    self.ast.set(inner, "nullable", true);
                    self.match_r_paren(None)?;
                    return Ok(Some(inner));
                }
                parsed
            } else if flags.enum_type_tokens.contains(type_token) {
                self.parse_csv(|parser| parser.parse_equality(true))?
            } else if type_token == TokenType::REF {
                let target = self.try_parse(false, Option::is_some, |parser| {
                    parser.parse_table_parts(true, false, false)
                })?;
                let Some(target) = target else {
                    self.retreat(index);
                    return Ok(None);
                };
                vec![target]
            } else if type_token == TokenType::JSON {
                self.parse_csv(|parser| parser.parse_json_type_arg())?
            } else if is_aggregate {
                let mut first = self.parse_function(true, true, false)?;
                if first.is_none() {
                    let tokens = TokenSet::new(&[TokenType::VAR, TokenType::ANY]);
                    first = self.parse_id_var(false, Some(tokens))?;
                }
                let Some(first) = first else {
                    return Ok(None);
                };
                let mut parsed = vec![first];
                if self.match_(TokenType::COMMA) {
                    parsed.extend(self.parse_csv(|parser| {
                        parser.parse_types(check_func, schema, allow_identifiers, false)
                    })?);
                }
                parsed
            } else {
                let mut parsed = self.parse_csv(|parser| parser.parse_type_size())?;
                if type_token == TokenType::VECTOR && parsed.len() == 2 {
                    parsed = self.parse_vector_expressions(parsed)?;
                }
                parsed
            });

            if !self.match_(TokenType::R_PAREN) {
                self.retreat(index);
                return Ok(None);
            }

            maybe_func = true;
        }

        let mut values: Option<Vec<NodeId>> = None;

        if nested && self.match_(TokenType::LT) {
            expressions = Some(if is_struct {
                self.parse_csv(|parser| parser.parse_struct_types(true))?
            } else {
                self.parse_csv(|parser| {
                    parser.parse_types(check_func, schema, allow_identifiers, true)
                })?
            });

            if !self.match_(TokenType::GT) {
                self.raise_error("Expecting >")?;
            }

            if self.match_any(&[TokenType::L_BRACKET, TokenType::L_PAREN]) {
                let parsed = self.parse_csv(|parser| parser.parse_disjunction())?;
                if parsed.is_empty() && is_struct {
                    self.retreat(self.index - 1);
                } else {
                    values = Some(parsed);
                    self.match_any(&[TokenType::R_BRACKET, TokenType::R_PAREN]);
                }
            }
        }

        if flags.timestamps.contains(type_token) {
            let zoned = if self.match_text_seq(&["WITH", "TIME", "ZONE"]) {
                Some(match flags.times.contains(type_token) {
                    true => DType::TIMETZ,
                    false => DType::TIMESTAMPTZ,
                })
            } else if self.match_text_seq(&["WITH", "LOCAL", "TIME", "ZONE"]) {
                Some(DType::TIMESTAMPLTZ)
            } else {
                if self.match_text_seq(&["WITHOUT", "TIME", "ZONE"]) {
                    maybe_func = false;
                    if type_token == TokenType::TIMESTAMPTZ {
                        type_token = TokenType::TIMESTAMPNTZ;
                    }
                }
                None
            };
            if let Some(zoned) = zoned {
                maybe_func = false;
                this = Some(self.new_data_type([
                    ("this", zoned.into()),
                    ("expressions", expressions.clone().into()),
                ]));
            }
        } else if type_token == TokenType::INTERVAL {
            if with_upper(&self.curr().text, |upper| {
                self.dialect.valid_interval_units.contains(&upper)
            }) {
                let mut unit = self.parse_var(false, None, true)?;
                if self.match_text_seq(&["TO"]) {
                    let end = self.parse_var(false, None, true)?;
                    unit = Some(make!(
                        self.ast,
                        Kind::IntervalSpan,
                        this = unit,
                        expression = end
                    ));
                }
                let interval = node!(self, Kind::Interval, unit)?;
                this = Some(node!(self, Kind::DataType, this = interval)?);
            } else {
                this = Some(node!(self, Kind::DataType, this = DType::INTERVAL)?);
            }
        } else if type_token == TokenType::VOID {
            this = Some(self.new_data_type([("this", DType::NULL.into())]));
        }

        if maybe_func && check_func {
            let index2 = self.index;
            if self.parse_string()?.is_none() {
                self.retreat(index);
                return Ok(None);
            }
            self.retreat(index2);
        }

        let mut this = match this {
            None => {
                if self.match_text_seq(&["UNSIGNED"]) {
                    let unsigned = token_get(flags.signed_to_unsigned_type_token, type_token);
                    if unsigned.is_none() {
                        let name = format!("{type_token:?}");
                        self.raise_error(&format!("Cannot convert {name} to unsigned."))?;
                    }
                    type_token = unsigned.unwrap_or(type_token);
                }

                // NULLABLE without parentheses can be a column (Presto/Trino)
                if type_token == TokenType::NULLABLE
                    && expressions.as_ref().is_none_or(Vec::is_empty)
                {
                    self.retreat(index);
                    return Ok(None);
                }

                struct BufWriter<'a> {
                    buf: &'a mut [u8; 64],
                    len: usize,
                }
                impl std::fmt::Write for BufWriter<'_> {
                    fn write_str(&mut self, s: &str) -> std::fmt::Result {
                        let end = self.len + s.len();
                        let dst = self.buf.get_mut(self.len..end).ok_or(std::fmt::Error)?;
                        dst.copy_from_slice(s.as_bytes());
                        self.len = end;
                        Ok(())
                    }
                }
                let mut buf = [0u8; 64];
                let mut writer = BufWriter {
                    buf: &mut buf,
                    len: 0,
                };
                let ok =
                    std::fmt::Write::write_fmt(&mut writer, format_args!("{type_token:?}")).is_ok();
                let written = writer.len;
                let dtype = if ok && let Ok(name) = std::str::from_utf8(&buf[..written]) {
                    DType::from_name(name)
                } else {
                    None
                };
                let Some(dtype) = dtype else {
                    return Err(crate::errors::SqlglotError::Value(format!(
                        "KeyError: '{type_token:?}'"
                    )));
                };
                let mut this = self.new_data_type([
                    ("this", dtype.into()),
                    ("expressions", expressions.into()),
                    ("nested", nested.into()),
                ]);

                if let Some(values) = values {
                    let kind = if is_struct { Kind::Struct } else { Kind::Array };
                    let constructor = make!(self.ast, kind, expressions = values);
                    let cast = make!(self.ast, Kind::Cast, this = constructor, to = this);
                    let dtype = self.ast.copy(this);
                    self.ast[cast].dtype = Some(dtype);
                    this = cast;
                }
                this
            }
            Some(this) => {
                if expressions.as_ref().is_some_and(|e| !e.is_empty()) {
                    self.ast.set(this, "expressions", expressions);
                }
                this
            }
        };

        // https://materialize.com/docs/sql/types/list/#type-name
        while self.match_(TokenType::LIST) {
            this = self.new_data_type([
                ("this", DType::LIST.into()),
                ("expressions", vec![this].into()),
                ("nested", true.into()),
            ]);
        }

        let index = self.index;

        // Postgres supports the INT ARRAY[3] syntax as a synonym for INT[3]
        let mut matched_array = self.match_(TokenType::ARRAY);

        // `matched_array` alone: `x::INT ARRAY` may end the input.
        while matched_array || self.has_curr() {
            let datatype_token = self.prev_type();
            let matched_l_bracket = self.match_(TokenType::L_BRACKET);

            if (!matched_l_bracket && !matched_array)
                || (datatype_token == TokenType::ARRAY && self.match_(TokenType::R_BRACKET))
            {
                // Postgres allows casting empty arrays such as ARRAY[]::INT[],
                // which should not be confused with the fixed-size array parsing
                break;
            }

            // As below, but before parsing values which are dropped and parsed again: where no
            // array can have a size, or a slice or an alias shows that this is none.
            let sized =
                self.dialect.supports_fixed_size_arrays && datatype_token != TokenType::ARRAY;
            if matched_l_bracket
                && !schema
                && !self.peek(TokenType::R_BRACKET)
                && (!sized || self.is_slice_or_alias())
            {
                self.retreat(index);
                break;
            }

            matched_array = false;
            let parsed = self.parse_csv(|parser| parser.parse_disjunction())?;
            let values = (!parsed.is_empty()).then_some(parsed);
            if values.is_some()
                && !schema
                && (!self.dialect.supports_fixed_size_arrays
                    || datatype_token == TokenType::ARRAY
                    || !self.peek(TokenType::R_BRACKET))
            {
                // Retreating here means that we should not parse the following values as part of
                // the data type, e.g. ARRAY[1][2] is a subscript of an array literal
                self.retreat(index);
                break;
            }

            this = self.new_data_type([
                ("this", DType::ARRAY.into()),
                ("expressions", vec![this].into()),
                ("values", values.into()),
                ("nested", true.into()),
            ]);
            self.match_(TokenType::R_BRACKET);
        }

        if let Some(dtype) = self.ast.this(this).as_dtype()
            && let Some(entry) = self.class.entry(|flags| flags.type_converters, &dtype)
            && entry != Entry::Null
        {
            this = match entry {
                Entry::Ported(crate::dialects::ParserClass::DuckDB) => {
                    crate::parsers::duckdb::convert_type(&mut self.ast, dtype, this)
                }
                // DuckDB and Snowflake are the two classes with converters
                _ => {
                    let known = entry == Entry::Ported(crate::dialects::ParserClass::Snowflake);
                    listed("TYPE_CONVERTERS", dtype.value(), known)?;
                    crate::parsers::snowflake::convert_type(&mut self.ast, dtype, this)
                }
            };
        }

        if with_collation && self.ast.is(this, Kind::DataType) && self.match_(TokenType::COLLATE) {
            let mut collation = self.parse_identifier()?;
            if collation.is_none() {
                collation = self.parse_column()?;
            }
            self.ast.set(this, "collate", collation);
        }

        Ok(Some(this))
    }

    /// Whether a `:` or `AS` follows the first expression in these brackets.
    fn is_slice_or_alias(&self) -> bool {
        let found = |token| matches!(token, TokenType::COLON | TokenType::ALIAS);
        !found(self.curr_type()) && self.ahead_in_argument(found)
    }

    /// Whether the `check_func` test below is bound to fail for the `(` just matched. Parsing
    /// the inside first, then again as a call, doubles the work with every level of nesting.
    fn parens_are_a_call(&mut self, type_token: TokenType, nested: bool) -> Res<bool> {
        // These may go on after the `)` and still be a type.
        if matches!(type_token, TokenType::INTERVAL | TokenType::NULLABLE) {
            return Ok(false);
        }
        let Some(close) = self.closing(self.index - 1) else {
            return Ok(true);
        };
        let inside = self.index;
        self.retreat(close + 1);
        let goes_on = nested && self.peek(TokenType::LT)
            || self.flags.timestamps.contains(type_token) && self.peek_texts(&["WITH", "WITHOUT"]);
        let is_call = !goes_on && self.parse_string()?.is_none();
        self.retreat(inside);
        Ok(is_call)
    }

    /// The position of the `)` closing the `(` at `open`.
    pub(crate) fn closing(&self, open: isize) -> Option<isize> {
        let mut depth = 0usize;
        let mut at = open;
        loop {
            match self.token(at).token_type {
                TokenType::L_PAREN => depth += 1,
                TokenType::R_PAREN => depth = depth.checked_sub(1)?,
                TokenType::SENTINEL => return None,
                _ => {}
            }
            if depth == 0 {
                return Some(at);
            }
            at += 1;
        }
    }

    // py: parser.py::Parser._parse_json_type_arg
    fn parse_json_type_arg(&mut self) -> Res {
        if self.match_text_seq(&["SKIP"]) {
            let regexp = self.match_(TokenType::RLIKE);
            let mut argument = self.parse_column()?;
            if let Some(column) = argument
                && self.ast.is(column, Kind::Column)
            {
                argument = Some(self.ast.to_dot(column, true)?);
            }
            return node!(self, Kind::SkipJSONColumn, regexp, expression = argument).map(Some);
        }

        let Some(column) = self.parse_column()? else {
            return Ok(None);
        };
        if !self.ast.is(column, Kind::Column) {
            return Ok(None);
        }

        if self.ast.parts(column)?.len() == 1 && self.match_(TokenType::EQ) {
            let param = self.ast.name(column).to_owned();
            let value = self.parse_primary()?;
            let param = self.ast.var(Name::Str(&param))?;
            return node!(self, Kind::EQ, this = param, expression = value).map(Some);
        }

        let column = self.ast.to_dot(column, true)?;
        let kind = self.parse_types(false, false, false, false)?;
        node!(self, Kind::ColumnDef, this = column, kind).map(Some)
    }

    // py: parser.py::Parser._parse_struct_types
    pub fn parse_struct_types_base(&mut self, type_required: bool) -> Res {
        self.reach("_parse_struct_types");
        let index = self.index;

        let this = if self.has_curr()
            && self.has_next()
            && self.flags.type_tokens.contains(self.curr_type())
            && self.flags.type_tokens.contains(self.next_type())
        {
            // A field can be named like a type, as in STRUCT<list ARRAY<...>>.
            self.parse_id_var_default()?
        } else {
            match self.parse_type(false, true)? {
                Some(this) => Some(this),
                None => self.parse_id_var_default()?,
            }
        };

        self.match_(TokenType::COLON);

        if type_required
            && !this.is_some_and(|this| self.ast.is(this, Kind::DataType))
            && !self.flags.type_tokens.contains(self.curr_type())
        {
            self.retreat(index);
            return self.parse_types(false, false, true, false);
        }

        self.parse_column_def(this, true)
    }
}

/// User-defined and string-typed data types.
impl Parser {
    // py: parser.py::Parser._parse_user_defined_type
    pub fn parse_user_defined_type_base(&mut self, identifier: NodeId) -> Res<NodeId> {
        self.reach("_parse_user_defined_type");
        let mut name = self.ast.name(identifier).to_owned();
        while self.match_(TokenType::DOT) {
            let part = match self.advance_any(false) {
                true => self.prev_text(),
                false => "None".to_owned(),
            };
            name = format!("{name}.{part}");
        }
        self.data_type_from_str(&name, true)
    }

    // py: expressions/datatypes.py::DataType.from_str
    pub(crate) fn data_type_from_str(&mut self, dtype: &str, udt: bool) -> Res<NodeId> {
        if dtype.to_uppercase() == "UNKNOWN" {
            return Ok(self.ast.data_type(DType::UNKNOWN));
        }
        let options = ParserOptions {
            error_level: ErrorLevel::Ignore,
            ..Default::default()
        };
        let (ast, statements) = self.dialect.parse_into(Kind::DataType, dtype, options)?;
        // py: `parse_one` rejects any empty statement and wraps several in a `Block`
        // An empty statement is an error; several are wrapped in a Block.
        let found: Vec<NodeId> = statements.iter().copied().flatten().collect();
        if found.is_empty() || found.len() < statements.len() {
            if udt {
                return Ok(self.new_data_type([
                    ("this", DType::USERDEFINED.into()),
                    ("kind", dtype.to_owned().into()),
                ]));
            }
            let message = format!("No expression was parsed from '{dtype}'");
            return Err(ParseError::with_errors(&message, Vec::new()).into());
        }
        let copies: Vec<Value> = found
            .iter()
            .map(|&id| Value::Node(self.ast.copy_from(&ast, id)))
            .collect();
        match copies.as_slice() {
            [Value::Node(only)] => Ok(*only),
            _ => node!(self, Kind::Block, expressions = Value::List(copies)),
        }
    }
}
