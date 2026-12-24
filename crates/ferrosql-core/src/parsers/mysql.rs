//! Port of `sqlglot/parsers/mysql.py`.

use super::{FunctionFn, Key, ParseFn, ParserPort, RangeFn, Table, singlestore};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::{Dialect, Entry, ParserClass, TokenSet, helpers, is_safe_identifier};
use crate::expressions::Name;
use crate::parser::ddl::PropertyArgs;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_alter_drop_action",
        "_parse_alter_table_rename",
        "_parse_bitwise",
        "_parse_charset_name",
        "_parse_column_constraint",
        "_parse_conjunction",
        "_parse_foreign_key",
        "_parse_generated_as_identity",
        "_parse_primary_key",
        "_parse_primary_key_part",
        "_parse_range",
        "_parse_type",
        "_parse_unique",
    ],
    hooks,
    parser,
    function,
    range,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.ddl.parse_alter_drop_action = parse_alter_drop_action;
    hooks.ddl.parse_alter_table_rename = parse_alter_table_rename;
    hooks.ddl.parse_foreign_key = parse_foreign_key;
    hooks.ddl.parse_generated_as_identity = parse_generated_as_identity;
    hooks.ddl.parse_primary_key = parse_primary_key;
    hooks.ddl.parse_primary_key_part = parse_primary_key_part;
    hooks.ddl.parse_unique = parse_unique;
    hooks.expr.parse_bitwise = parse_bitwise;
    hooks.expr.parse_conjunction = parse_conjunction;
    hooks.expr.parse_range = parse_range;
    hooks.expr.parse_type = parse_type;
    hooks.functions.parse_charset_name = parse_charset_name;
    hooks.primary.parse_column_constraint = parse_column_constraint;
}

// py: parsers/mysql.py::MySQLParser.UNARY_PARSERS
// py: parsers/mysql.py::MySQLParser.STATEMENT_PARSERS
// py: parsers/mysql.py::MySQLParser.FUNCTION_PARSERS
// py: parsers/mysql.py::MySQLParser.PROPERTY_PARSERS
// py: parsers/mysql.py::MySQLParser.CONSTRAINT_PARSERS
// py: parsers/mysql.py::MySQLParser.ALTER_PARSERS
// py: parsers/mysql.py::MySQLParser.ALTER_ALTER_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Unary, Key::Token(TokenType::NOT)) => parse_not,
        (Table::Statement, Key::Token(TokenType::SHOW)) => parse_show,
        (Table::FunctionParser, Key::Str(name)) => function_parser(name)?,
        (Table::Property, Key::Str("LOCK")) => |p| {
            p.parse_property_assignment(Kind::LockProperty, &PropertyArgs::default())
                .map(Some)
        },
        (Table::Constraint, Key::Str(name)) => constraint_parser(name)?,
        (Table::Alter, Key::Str("CHANGE")) => |p| parse_alter_table_modify(p, true),
        (Table::Alter, Key::Str("MODIFY")) => |p| {
            match p.class.lineage().contains(&ParserClass::Doris) {
                true => super::doris::parse_alter_table_modify(p),
                false => parse_alter_table_modify(p, false),
            }
        },
        (Table::Alter, Key::Str("FORCE")) => {
            |p| p.expression(Kind::ForceProperty, []).map(Some)
        }
        (Table::AlterAlter, Key::Str("INDEX")) => parse_alter_table_alter_index,
        _ => return None,
    })
}

fn function_parser(name: &str) -> Option<ParseFn> {
    Some(match name {
        "GROUP_CONCAT" => |p| p.parse_group_concat(),
        "VALUES" => |p| {
            let id: Vec<NodeId> = p.parse_id_var_default()?.into_iter().collect();
            p.expression(
                Kind::Anonymous,
                [("this", "VALUES".into()), ("expressions", id.into())],
            )
            .map(Some)
        },
        "JSON_VALUE" => |p| p.parse_json_value(true),
        "MID" | "SUBSTR" => |p| p.parse_substring(),
        _ => return None,
    })
}

fn constraint_parser(name: &str) -> Option<ParseFn> {
    fn charset(p: &mut Parser, name: &str) -> Res {
        let this = p.ast.var(Name::Str(name))?;
        p.expression(Kind::CharacterSetColumnConstraint, [("this", this.into())])
            .map(Some)
    }
    Some(match name {
        "BINARY" => |p| p.expression(Kind::BinaryColumnConstraint, []).map(Some),
        "FULLTEXT" => |p| parse_index_constraint(p, Some("FULLTEXT")),
        "INDEX" | "KEY" => |p| parse_index_constraint(p, None),
        "SPATIAL" => |p| parse_index_constraint(p, Some("SPATIAL")),
        "ZEROFILL" => |p| p.expression(Kind::ZeroFillColumnConstraint, []).map(Some),
        "INVISIBLE" => |p| p.expression(Kind::InvisibleColumnConstraint, []).map(Some),
        // MySQL defines ASCII as latin1, not the ascii character set, and UNICODE as ucs2
        "ASCII" => |p| charset(p, "latin1"),
        "UNICODE" => |p| charset(p, "ucs2"),
        _ => return None,
    })
}

// py: parsers/mysql.py::MySQLParser.RANGE_PARSERS
fn range(token: TokenType) -> Option<RangeFn> {
    if token != TokenType::MEMBER_OF {
        return None;
    }
    Some(|p, this| {
        let expression = p.parse_wrapped(false, |p| p.parse_expression())?;
        p.expression(
            Kind::JSONArrayContains,
            [("this", this.into()), ("expression", expression.into())],
        )
        .map(Some)
    })
}

/// `seq_get(args, index)`.
fn arg(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

/// `exp_class(this=this)`.
fn node(p: &mut Parser, kind: Kind, this: impl Into<Value>) -> NodeId {
    p.ast.create(kind, [("this", this.into())])
}

/// `exp_class(this=exp.TsOrDsToDate(this=seq_get(args, 0)))`.
fn of_date(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    let date = node(p, Kind::TsOrDsToDate, arg(args, 0));
    node(p, kind, date)
}

/// `Dialect["mysql"].format_time(format)`.
pub(super) fn mysql_format_time(p: &mut Parser, format: Option<NodeId>) -> Res<Value> {
    let dialect = Dialect::get_or_raise("mysql")?;
    Ok(format
        .map(|format| helpers::target_format_time(&mut p.ast, format, &dialect))
        .into())
}

// py: parsers/mysql.py::_has_time_specifier
fn has_time_specifier(date_format: &str) -> bool {
    let mut chars = date_format.chars();
    while let Some(c) = chars.next() {
        if c == '%' && chars.next().is_some_and(|c| "fHhIiklprSsT".contains(c)) {
            return true;
        }
    }
    false
}

// py: parsers/mysql.py::_str_to_date
fn str_to_date(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let format = args.get(1).copied();
    let date_format = mysql_format_time(p, format)?;
    let kind = match format.is_some_and(|format| has_time_specifier(p.ast.name(format))) {
        true => Kind::StrToTime,
        false => Kind::StrToDate,
    };
    Ok(p.ast
        .create(kind, [("this", arg(&args, 0)), ("format", date_format)]))
}

// py: parsers/mysql.py::_build_timestampadd
fn build_timestampadd(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let kind = Kind::TimestampAdd;
    let node = helpers::build_date_delta(&mut p.ast, &args, kind, &[], Some("DAY"), false);
    let unit = match p.ast.child(node, "unit") {
        Some(unit) => p.ast.name(unit).to_uppercase(),
        None => "DAY".to_owned(),
    };
    let unit = unit.strip_prefix("SQL_TSI_").unwrap_or(&unit);
    let unit = p.ast.var(Name::Str(unit))?;
    p.ast.set(node, "unit", unit);
    Ok(node)
}

// py: parsers/mysql.py::MySQLParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "CONVERT_TZ" => |p, args| {
            Ok(p.ast.create(
                Kind::ConvertTimezone,
                [
                    ("source_tz", arg(&args, 1)),
                    ("target_tz", arg(&args, 2)),
                    ("timestamp", arg(&args, 0)),
                ],
            ))
        },
        "DATE" => |p, args| Ok(node(p, Kind::TsOrDsToDate, arg(&args, 0))),
        "DATEDIFF" => |p, args| {
            Ok(p.ast.create(
                Kind::DateDiff,
                [
                    ("this", arg(&args, 0)),
                    ("expression", arg(&args, 1)),
                    ("date_part_boundary", true.into()),
                ],
            ))
        },
        "DATE_ADD" => |p, args| {
            helpers::build_date_delta_with_interval(&mut p.ast, &args, Kind::DateAdd, None)
        },
        "DATE_FORMAT" => |p, args| {
            let this = node(p, Kind::TsOrDsToTimestamp, arg(&args, 0));
            let format = mysql_format_time(p, args.get(1).copied())?;
            let pair = [("this", this.into()), ("format", format)];
            Ok(p.ast.create(Kind::TimeToStr, pair))
        },
        "DATE_SUB" => |p, args| {
            helpers::build_date_delta_with_interval(&mut p.ast, &args, Kind::DateSub, None)
        },
        "DAY" => |p, args| Ok(of_date(p, Kind::Day, &args)),
        "DAYOFMONTH" => |p, args| Ok(of_date(p, Kind::DayOfMonth, &args)),
        "DAYOFWEEK" => |p, args| Ok(of_date(p, Kind::DayOfWeek, &args)),
        "DAYOFYEAR" => |p, args| Ok(of_date(p, Kind::DayOfYear, &args)),
        "FROM_UNIXTIME" => |p, args| {
            let kind = Kind::UnixToTime;
            let dialect = &p.dialect;
            Ok(helpers::build_formatted_time(
                &mut p.ast, &args, kind, dialect, None,
            ))
        },
        "ISNULL" => |p, args| Ok(helpers::isnull_to_is_null(&mut p.ast, &args, false)),
        "LEFT" => |p, args| Ok(substring_side(p, Kind::Left, &args)),
        "LENGTH" => |p, args| {
            let pair = [("this", arg(&args, 0)), ("binary", true.into())];
            Ok(p.ast.create(Kind::Length, pair))
        },
        "MONTH" => |p, args| Ok(of_date(p, Kind::Month, &args)),
        "MONTHNAME" => |p, args| {
            let this = node(p, Kind::TsOrDsToDate, arg(&args, 0));
            let format = p.ast.string("%B");
            let pair = [("this", this.into()), ("format", format.into())];
            Ok(p.ast.create(Kind::TimeToStr, pair))
        },
        "RIGHT" => |p, args| Ok(substring_side(p, Kind::Right, &args)),
        "STR_TO_DATE" => str_to_date,
        "TIMESTAMPADD" => build_timestampadd,
        "TIMESTAMPDIFF" => |p, args| {
            let kind = Kind::TimestampDiff;
            let unit = Some("DAY");
            Ok(helpers::build_date_delta(
                &mut p.ast,
                &args,
                kind,
                &[],
                unit,
                false,
            ))
        },
        "TO_DAYS" => |p, args| {
            let this = node(p, Kind::TsOrDsToDate, arg(&args, 0));
            let epoch = p.ast.string("0000-01-01");
            let expression = node(p, Kind::TsOrDsToDate, epoch);
            let unit = p.ast.var(Name::Str("DAY"))?;
            let diff = p.ast.create(
                Kind::DateDiff,
                [
                    ("this", this.into()),
                    ("expression", expression.into()),
                    ("unit", unit.into()),
                ],
            );
            let one = p.ast.number("1");
            let pair = [("this", diff.into()), ("expression", one.into())];
            let sum = p.ast.create(Kind::Add, pair);
            Ok(node(p, Kind::Paren, sum))
        },
        "WEEK" => |p, args| {
            let this = node(p, Kind::TsOrDsToDate, arg(&args, 0));
            let pair = [("this", this.into()), ("mode", arg(&args, 1))];
            Ok(p.ast.create(Kind::Week, pair))
        },
        "WEEKOFYEAR" => |p, args| Ok(of_date(p, Kind::WeekOfYear, &args)),
        "YEAR" => |p, args| Ok(of_date(p, Kind::Year, &args)),
        _ => return None,
    })
}

/// `LEFT` and `RIGHT`.
fn substring_side(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    p.ast.create(
        kind,
        [
            ("this", arg(args, 0)),
            ("expression", arg(args, 1)),
            ("negative_length_returns_empty", true.into()),
        ],
    )
}

fn binary(
    p: &mut Parser,
    kind: Kind,
    this: Option<NodeId>,
    expression: Option<NodeId>,
    comments: Vec<String>,
) -> Res {
    let pair = [("this", this.into()), ("expression", expression.into())];
    let id = p.ast.create(kind, pair);
    p.finish(id, comments).map(Some)
}

// py: parsers/mysql.py::MySQLParser._parse_conjunction
fn parse_conjunction(p: &mut Parser) -> Res {
    let mut this = p.parse_conjunction_base()?;
    while p.match_(TokenType::XOR) {
        let comments = p.prev_comments.clone();
        let expression = p.parse_conjunction_base()?;
        this = binary(p, Kind::Xor, this, expression, comments)?;
    }
    Ok(this)
}

// py: parsers/mysql.py::MySQLParser._parse_not
fn parse_not(p: &mut Parser) -> Res {
    if p.prev().text == "!" {
        // ! binds more tightly than NOT, so preserve its grouping when generating NOT.
        let this = p.parse_unary()?;
        let not = p.expression(Kind::Not, [("this", this.into())])?;
        return p.expression(Kind::Paren, [("this", not.into())]).map(Some);
    }
    let this = p.parse_equality(true)?;
    p.expression(Kind::Not, [("this", this.into())]).map(Some)
}

// py: parsers/mysql.py::MySQLParser._parse_bitwise
fn parse_bitwise(p: &mut Parser) -> Res {
    let mut this = parse_bitwise_and(p)?;
    while p.match_(TokenType::PIPE) {
        let comments = p.prev_comments.clone();
        let expression = parse_bitwise_and(p)?;
        this = binary(p, Kind::BitwiseOr, this, expression, comments)?;
    }
    Ok(this)
}

// py: parsers/mysql.py::MySQLParser._parse_bitwise_and
fn parse_bitwise_and(p: &mut Parser) -> Res {
    let mut this = parse_bitwise_shift(p)?;
    while p.match_(TokenType::AMP) {
        let comments = p.prev_comments.clone();
        let expression = parse_bitwise_shift(p)?;
        this = binary(p, Kind::BitwiseAnd, this, expression, comments)?;
    }
    Ok(this)
}

// py: parsers/mysql.py::MySQLParser._parse_bitwise_shift
fn parse_bitwise_shift(p: &mut Parser) -> Res {
    let mut this = p.parse_term(true)?;
    loop {
        let kind = if p.match_pair(TokenType::LT, TokenType::LT) {
            Kind::BitwiseLeftShift
        } else if p.match_pair(TokenType::GT, TokenType::GT) {
            Kind::BitwiseRightShift
        } else {
            return Ok(this);
        };
        let comments = p.prev_comments.clone();
        let expression = p.parse_term(true)?;
        this = binary(p, kind, this, expression, comments)?;
    }
}

// py: parsers/mysql.py::MySQLParser._parse_column_constraint
fn parse_column_constraint(p: &mut Parser) -> Res {
    // SIGNED is the default for numeric types, so MySQL ignores it
    p.match_text_seq(&["SIGNED"]);
    if p.match_(TokenType::KEY) {
        let kind = p.parse_primary_key(false, false, false)?;
        return p
            .expression(Kind::ColumnConstraint, [("kind", kind.into())])
            .map(Some);
    }
    p.parse_column_constraint_base()
}

// py: parsers/mysql.py::MySQLParser._parse_range
fn parse_range(p: &mut Parser, this: Option<NodeId>, parse_is: bool) -> Res {
    let mut this = match this {
        Some(this) => Some(this),
        None => p.parse_bitwise()?,
    };
    if p.match_text_seq(&["SOUNDS", "LIKE"]) {
        let left = p.expression(Kind::Soundex, [("this", this.into())])?;
        let right = p.parse_bitwise()?;
        let right = p.expression(Kind::Soundex, [("this", right.into())])?;
        let equal = p.expression(
            Kind::EQ,
            [("this", left.into()), ("expression", right.into())],
        )?;
        // MySQL evaluates = and IS left to right because they have the same precedence.
        this = Some(match p.peek(TokenType::IS) {
            true => p.expression(Kind::Paren, [("this", equal.into())])?,
            false => equal,
        });
    }
    p.parse_range_base(this, parse_is)
}

// py: parsers/mysql.py::MySQLParser._parse_alter_table_rename
fn parse_alter_table_rename(p: &mut Parser) -> Res {
    if p.match_texts(&["INDEX", "KEY"]) {
        let old = p.parse_id_var_default()?;
        p.match_text_seq(&["TO"]);
        let new = p.parse_id_var_default()?;
        return p
            .expression(Kind::RenameIndex, [("this", old.into()), ("to", new.into())])
            .map(Some);
    }
    p.parse_alter_table_rename_base()
}

// py: parsers/mysql.py::MySQLParser._parse_alter_drop_action
fn parse_alter_drop_action(p: &mut Parser) -> Res {
    if p.match_pair(TokenType::DROP, TokenType::PRIMARY_KEY) {
        return p.expression(Kind::DropPrimaryKey, []).map(Some);
    }
    if p.match_pair(TokenType::DROP, TokenType::KEY) {
        return p.parse_drop(false, Some("INDEX".to_owned()));
    }
    if p.match_text_seq(&["DROP", "CHECK"]) {
        return p.parse_drop(false, Some("CHECK".to_owned()));
    }
    p.parse_alter_drop_action_base()
}

// py: parsers/mysql.py::MySQLParser._parse_alter_table_modify
pub(super) fn parse_alter_table_modify(p: &mut Parser, rename: bool) -> Res {
    p.match_(TokenType::COLUMN);
    let Some(mut column) = p.parse_field(true, None, false)? else {
        return Ok(None);
    };
    let mut rename_from = None;
    if rename {
        rename_from = Some(column);
        let Some(new) = p.parse_field(true, None, false)? else {
            return Ok(None);
        };
        column = new;
    }
    let Some(column_def) = p.parse_column_def(Some(column), false)? else {
        return Ok(None);
    };
    if !p.ast.is(column_def, Kind::ColumnDef) {
        return Ok(None);
    }
    p.expression(
        Kind::ModifyColumn,
        [("this", column_def.into()), ("rename_from", rename_from.into())],
    )
    .map(Some)
}

// py: parsers/mysql.py::MySQLParser._parse_generated_as_identity
fn parse_generated_as_identity(p: &mut Parser) -> Res<NodeId> {
    let mut this = p.parse_generated_as_identity_base()?;
    if p.match_texts(&["STORED", "VIRTUAL"]) {
        let persisted = p.prev_upper() == "STORED";
        if p.ast.is(this, Kind::ComputedColumnConstraint) {
            p.ast.set(this, "persisted", persisted);
        } else if p.ast.is(this, Kind::GeneratedAsIdentityColumnConstraint) {
            let expression = p.ast.child(this, "expression");
            this = p.expression(
                Kind::ComputedColumnConstraint,
                [("this", expression.into()), ("persisted", persisted.into())],
            )?;
        }
    }
    Ok(this)
}

// py: parsers/mysql.py::MySQLParser._parse_primary_key_part
fn parse_primary_key_part(p: &mut Parser) -> Res {
    let this = p.parse_id_var_default()?;
    if !p.match_(TokenType::L_PAREN) {
        return Ok(this);
    }
    let expression = p.parse_number()?;
    p.match_r_paren(None)?;
    p.expression(
        Kind::ColumnPrefix,
        [("this", this.into()), ("expression", expression.into())],
    )
    .map(Some)
}

// py: parsers/mysql.py::MySQLParser._parse_index_constraint_part
fn parse_index_constraint_part(p: &mut Parser) -> Res {
    if !p.peek(TokenType::L_PAREN) && p.has_next() && p.next_type() == TokenType::L_PAREN {
        return p.parse_primary_key_part();
    }
    p.parse_disjunction()
}

// py: parsers/mysql.py::MySQLParser._parse_index_key_part
fn parse_index_key_part(p: &mut Parser) -> Res {
    // Only keep the Ordered wrapper for an explicit ASC/DESC, otherwise the implicit
    // nulls_first leaks into other dialects as NULLS FIRST
    let this = parse_index_constraint_part(p)?;
    let ordered = p.parse_ordered_with(this)?;
    Ok(match ordered {
        Some(ordered) if *p.ast.get(ordered, "desc") == Value::None => p.ast.child(ordered, "this"),
        ordered => ordered,
    })
}

// py: parsers/mysql.py::MySQLParser._parse_index_constraint
fn parse_index_constraint(p: &mut Parser, kind: Option<&str>) -> Res {
    if kind.is_some() {
        p.match_texts(&["INDEX", "KEY"]);
    }
    let this = p.parse_id_var(false, None)?;
    let index_type: Value = match p.match_(TokenType::USING) {
        true => p.advance_any(false).then(|| p.prev_text()).into(),
        false => false.into(),
    };
    let expressions = p.parse_wrapped_csv(false, parse_index_key_part)?;
    let options = parse_index_constraint_options(p)?;
    p.expression(
        Kind::IndexColumnConstraint,
        [
            ("this", this.into()),
            ("expressions", expressions.into()),
            ("kind", kind.into()),
            ("index_type", index_type),
            ("options", options.into()),
        ],
    )
    .map(Some)
}

// py: parsers/mysql.py::MySQLParser._parse_index_constraint_options
fn parse_index_constraint_options(p: &mut Parser) -> Res<Vec<NodeId>> {
    let mut options = Vec::new();
    loop {
        let (name, value): (&'static str, Value) = if p.match_text_seq(&["KEY_BLOCK_SIZE"]) {
            p.match_(TokenType::EQ);
            ("key_block_size", p.parse_number()?.into())
        } else if p.match_(TokenType::USING) {
            ("using", p.advance_any(false).then(|| p.prev_text()).into())
        } else if p.match_text_seq(&["WITH", "PARSER"]) {
            ("parser", p.parse_var(true, None, false)?.into())
        } else if p.match_(TokenType::COMMENT) {
            ("comment", p.parse_string()?.into())
        } else if p.match_text_seq(&["VISIBLE"]) {
            ("visible", true.into())
        } else if p.match_text_seq(&["INVISIBLE"]) {
            ("visible", false.into())
        } else if p.match_text_seq(&["ENGINE_ATTRIBUTE"]) {
            p.match_(TokenType::EQ);
            ("engine_attr", p.parse_string()?.into())
        } else if p.match_text_seq(&["SECONDARY_ENGINE_ATTRIBUTE"]) {
            p.match_(TokenType::EQ);
            ("secondary_engine_attr", p.parse_string()?.into())
        } else {
            return Ok(options);
        };
        options.push(p.expression(Kind::IndexConstraintOption, [(name, value)])?);
    }
}

// py: parsers/mysql.py::MySQLParser._parse_unique
fn parse_unique(p: &mut Parser) -> Res<NodeId> {
    p.match_texts(&["KEY", "INDEX"]);
    let this = p.parse_unique_key()?;
    let index_type = parse_index_type(p);
    // UNIQUE [INDEX | KEY] [index_name] [index_type] (key_part,...) [index_option] ...
    if !p.peek(TokenType::L_PAREN) {
        return p.expression(
            Kind::UniqueColumnConstraint,
            [("this", this.into()), ("index_type", index_type.into())],
        );
    }
    let expressions = p.parse_wrapped_csv(false, parse_index_key_part)?;
    let schema = p.expression(
        Kind::Schema,
        [("this", this.into()), ("expressions", expressions.into())],
    )?;
    let index_type = index_type.or_else(|| parse_index_type(p));
    let options = parse_index_constraint_options(p)?;
    p.expression(
        Kind::UniqueColumnConstraint,
        [
            ("this", schema.into()),
            ("index_type", index_type.into()),
            ("options", options.into()),
        ],
    )
}

// py: parsers/mysql.py::MySQLParser._parse_index_type
fn parse_index_type(p: &mut Parser) -> Option<String> {
    (p.match_(TokenType::USING) && p.advance_any(false)).then(|| p.prev_text())
}

/// `_show_parser` arguments: `this`, `target` (empty is `True`), `full` and `global_`.
pub(super) type ShowArgs = (&'static str, Option<&'static str>, bool, bool);

pub(super) const fn show(this: &'static str) -> ShowArgs {
    (this, None, false, false)
}

pub(super) const fn show_of(this: &'static str, target: &'static str) -> ShowArgs {
    (this, Some(target), false, false)
}

// py: parsers/mysql.py::MySQLParser.SHOW_PARSERS
fn show_args(name: &str) -> Option<ShowArgs> {
    Some(match name {
        "BINARY LOGS" | "MASTER LOGS" => show("BINARY LOGS"),
        "BINLOG EVENTS" => show("BINLOG EVENTS"),
        "CHARACTER SET" | "CHARSET" => show("CHARACTER SET"),
        "COLLATION" => show("COLLATION"),
        "FULL COLUMNS" => ("COLUMNS", Some("FROM"), true, false),
        "COLUMNS" => show_of("COLUMNS", "FROM"),
        "CREATE DATABASE" => show_of("CREATE DATABASE", ""),
        "CREATE EVENT" => show_of("CREATE EVENT", ""),
        "CREATE FUNCTION" => show_of("CREATE FUNCTION", ""),
        "CREATE PROCEDURE" => show_of("CREATE PROCEDURE", ""),
        "CREATE TABLE" => show_of("CREATE TABLE", ""),
        "CREATE TRIGGER" => show_of("CREATE TRIGGER", ""),
        "CREATE VIEW" => show_of("CREATE VIEW", ""),
        "DATABASES" | "SCHEMAS" => show("DATABASES"),
        "ENGINE" => show_of("ENGINE", ""),
        "STORAGE ENGINES" | "ENGINES" => show("ENGINES"),
        "ERRORS" => show("ERRORS"),
        "EVENTS" => show("EVENTS"),
        "FUNCTION CODE" => show_of("FUNCTION CODE", ""),
        "FUNCTION STATUS" => show("FUNCTION STATUS"),
        "GRANTS" => show_of("GRANTS", "FOR"),
        "INDEX" => show_of("INDEX", "FROM"),
        "MASTER STATUS" => show("MASTER STATUS"),
        "OPEN TABLES" => show("OPEN TABLES"),
        "PLUGINS" => show("PLUGINS"),
        "PROCEDURE CODE" => show_of("PROCEDURE CODE", ""),
        "PROCEDURE STATUS" => show("PROCEDURE STATUS"),
        "PRIVILEGES" => show("PRIVILEGES"),
        "FULL PROCESSLIST" => ("PROCESSLIST", None, true, false),
        "PROCESSLIST" => show("PROCESSLIST"),
        "PROFILE" => show("PROFILE"),
        "PROFILES" => show("PROFILES"),
        "RELAYLOG EVENTS" => show("RELAYLOG EVENTS"),
        "REPLICAS" | "SLAVE HOSTS" => show("REPLICAS"),
        "REPLICA STATUS" | "SLAVE STATUS" => show("REPLICA STATUS"),
        "GLOBAL STATUS" => ("STATUS", None, false, true),
        "SESSION STATUS" | "STATUS" => show("STATUS"),
        "TABLE STATUS" => show("TABLE STATUS"),
        "FULL TABLES" => ("TABLES", None, true, false),
        "TABLES" => show("TABLES"),
        "TRIGGERS" => show("TRIGGERS"),
        "GLOBAL VARIABLES" => ("VARIABLES", None, false, true),
        "SESSION VARIABLES" | "VARIABLES" => show("VARIABLES"),
        "WARNINGS" => show("WARNINGS"),
        _ => return None,
    })
}

// py: parser.py::Parser._parse_show
fn parse_show(p: &mut Parser) -> Res {
    if let Some((name, _)) = p.find_parser(|flags| flags.show_parsers) {
        let args = match p.class.lineage().contains(&ParserClass::SingleStore) {
            true => singlestore::show_args(name).or_else(|| show_args(name)),
            false => show_args(name),
        };
        return match args {
            Some(args) => parse_show_mysql(p, args).map(Some),
            None => Err(crate::not_ported("parser.py::Parser.SHOW_PARSERS")),
        };
    }
    let start = p.prev().clone();
    p.parse_as_command(&start).map(Some)
}

const PROFILE_TYPES: &[(&str, &[&[&str]])] = &[
    ("ALL", &[]),
    ("CPU", &[]),
    ("IPC", &[]),
    ("MEMORY", &[]),
    ("SOURCE", &[]),
    ("SWAPS", &[]),
    ("BLOCK", &[&["IO"]]),
    ("CONTEXT", &[&["SWITCHES"]]),
    ("PAGE", &[&["FAULTS"]]),
];

// py: parsers/mysql.py::MySQLParser._parse_show_mysql
fn parse_show_mysql(p: &mut Parser, (this, target, full, global): ShowArgs) -> Res<NodeId> {
    let json = p.match_text_seq(&["JSON"]);
    let mut target_id = None;
    if let Some(target) = target {
        if !target.is_empty() {
            let words: Vec<&str> = target.split(' ').collect();
            p.match_text_seq(&words);
        }
        target_id = p.parse_id_var_default()?;
    }

    let index = p.index;
    let mut log = None;
    if p.match_text_seq(&["IN"]) {
        log = p.parse_string()?;
        if log.is_none() {
            p.retreat(index);
        }
    }

    let (mut position, mut db) = (None, None);
    if matches!(this, "BINLOG EVENTS" | "RELAYLOG EVENTS") {
        if p.match_text_seq(&["FROM"]) {
            position = p.parse_number()?;
        }
    } else if p.match_(TokenType::FROM) || p.match_text_seq(&["IN"]) {
        db = p.parse_id_var_default()?;
    } else if p.match_(TokenType::DOT) {
        db = target_id;
        target_id = p.parse_id_var_default()?;
    }

    let channel = match p.match_text_seq(&["FOR", "CHANNEL"]) {
        true => p.parse_id_var_default()?,
        false => None,
    };
    let like = match p.match_text_seq(&["LIKE"]) {
        true => p.parse_string()?,
        false => None,
    };
    let where_ = p.parse_where(false)?;

    let number_after = |p: &mut Parser, words: &[&str]| match p.match_text_seq(words) {
        true => p.parse_number(),
        false => Ok(None),
    };
    let (mut types, mut query) = (Value::None, None);
    let (offset, limit);
    if this == "PROFILE" {
        let found = p.parse_csv(|p| p.parse_var_from_options(PROFILE_TYPES, true))?;
        types = found.into();
        query = number_after(p, &["FOR", "QUERY"])?;
        offset = number_after(p, &["OFFSET"])?;
        limit = number_after(p, &["LIMIT"])?;
    } else {
        (offset, limit) = parse_oldstyle_limit(p)?;
    }

    let mutex = p.match_text_seq(&["MUTEX"]).then_some(true);
    let mutex = match p.match_text_seq(&["STATUS"]) {
        true => Some(false),
        false => mutex,
    };

    let for_table = match p.match_text_seq(&["FOR", "TABLE"]) {
        true => p.parse_id_var_default()?,
        false => None,
    };
    let string_after = |p: &mut Parser, words: &[&str]| match p.match_text_seq(words) {
        true => p.parse_string(),
        false => Ok(None),
    };
    let for_group = string_after(p, &["FOR", "GROUP"])?;
    let for_user = string_after(p, &["FOR", "USER"])?;
    let for_role = string_after(p, &["FOR", "ROLE"])?;
    let into_outfile = string_after(p, &["INTO", "OUTFILE"])?;

    p.expression(
        Kind::Show,
        [
            ("this", this.into()),
            ("target", target_id.into()),
            ("full", full.then_some(true).into()),
            ("log", log.into()),
            ("position", position.into()),
            ("db", db.into()),
            ("channel", channel.into()),
            ("like", like.into()),
            ("where", where_.into()),
            ("types", types),
            ("query", query.into()),
            ("offset", offset.into()),
            ("limit", limit.into()),
            ("mutex", mutex.into()),
            ("for_table", for_table.into()),
            ("for_group", for_group.into()),
            ("for_user", for_user.into()),
            ("for_role", for_role.into()),
            ("into_outfile", into_outfile.into()),
            ("json", json.into()),
            ("global_", global.then_some(true).into()),
        ],
    )
}

// py: parsers/mysql.py::MySQLParser._parse_oldstyle_limit
fn parse_oldstyle_limit(p: &mut Parser) -> Res<(Option<NodeId>, Option<NodeId>)> {
    if !p.match_text_seq(&["LIMIT"]) {
        return Ok((None, None));
    }
    let parts = p.parse_csv(|p| p.parse_number())?;
    Ok(match parts[..] {
        [limit] => (None, Some(limit)),
        [offset, limit] => (Some(offset), Some(limit)),
        _ => (None, None),
    })
}

/// `self._parse_string() or self._parse_unquoted_field()`.
fn string_or_field(p: &mut Parser) -> Res {
    match p.parse_string()? {
        Some(string) => Ok(Some(string)),
        None => p.parse_unquoted_field(),
    }
}

// py: parsers/mysql.py::MySQLParser._parse_set_item_charset
pub(crate) fn parse_set_item_charset(p: &mut Parser) -> Res {
    let this = string_or_field(p)?;
    p.expression(
        Kind::SetItem,
        [("this", this.into()), ("kind", "CHARACTER SET".into())],
    )
    .map(Some)
}

// py: parsers/mysql.py::MySQLParser._parse_set_item_names
pub(crate) fn parse_set_item_names(p: &mut Parser) -> Res {
    let charset = string_or_field(p)?;
    let collate = match p.match_text_seq(&["COLLATE"]) {
        true => string_or_field(p)?,
        false => None,
    };
    p.expression(
        Kind::SetItem,
        [
            ("this", charset.into()),
            ("collate", collate.into()),
            ("kind", "NAMES".into()),
        ],
    )
    .map(Some)
}

// py: parsers/mysql.py::MySQLParser._parse_type
fn parse_type(p: &mut Parser, parse_interval: bool, fallback_to_identifier: bool) -> Res {
    // mysql binary is special and can work anywhere, even in order by operations
    // it operates like a no paren func
    if p.peek(TokenType::BINARY)
        && let Some(data_type) = p.parse_types(true, false, false, false)?
        && p.ast.is(data_type, Kind::DataType)
    {
        let column = p.parse_column()?;
        return p
            .expression(
                Kind::Cast,
                [("this", column.into()), ("to", data_type.into())],
            )
            .map(Some);
    }
    p.parse_type_base(parse_interval, fallback_to_identifier)
}

// py: parsers/mysql.py::MySQLParser._parse_alter_table_alter_index
fn parse_alter_table_alter_index(p: &mut Parser) -> Res {
    let index = p.parse_field(true, None, false)?;
    let visible = if p.match_text_seq(&["VISIBLE"]) {
        Some(true)
    } else if p.match_text_seq(&["INVISIBLE"]) {
        Some(false)
    } else {
        None
    };
    p.expression(
        Kind::AlterIndex,
        [("this", index.into()), ("visible", visible.into())],
    )
    .map(Some)
}

/// The `PROPERTY_PARSERS` of the MySQL family which may return a list.
pub(crate) fn list_property(
    p: &mut Parser,
    name: &str,
    entry: Option<Entry<ParserClass>>,
) -> Res<Option<Vec<NodeId>>> {
    use ParserClass::{Doris, MySQL, StarRocks};
    let Some(Entry::Ported(MySQL | Doris | StarRocks)) = entry else {
        return Ok(None);
    };
    match name {
        "PROPERTIES" => p.parse_wrapped_properties().map(Some),
        "PARTITION BY" => parse_partition_property(p).map(Some),
        _ => Ok(None),
    }
}

// py: parsers/mysql.py::MySQLParser._parse_partition_property
fn parse_partition_property(p: &mut Parser) -> Res<Vec<NodeId>> {
    let lineage = p.class.lineage();
    if lineage.contains(&ParserClass::Doris) {
        super::doris::parse_partition_property(p)
    } else if lineage.contains(&ParserClass::StarRocks) {
        super::starrocks::parse_partition_property(p)
    } else {
        Ok(match partition_property(p, parse_partition_range_value)? {
            Partitioned::Nothing => Vec::new(),
            Partitioned::Expressions(expressions) => expressions,
            Partitioned::Property(property) => vec![property],
        })
    }
}

/// What `MySQLParser._parse_partition_property` returns: nothing, a list, or a property.
pub(super) enum Partitioned {
    Nothing,
    Expressions(Vec<NodeId>),
    Property(NodeId),
}

pub(super) fn partition_property(p: &mut Parser, range_value: ParseFn) -> Res<Partitioned> {
    let (kind, value): (Kind, ParseFn) = if p.match_text_seq(&["RANGE"]) {
        (Kind::PartitionByRangeProperty, range_value)
    } else if p.match_text_seq(&["LIST"]) {
        (Kind::PartitionByListProperty, parse_partition_list_value)
    } else {
        return Ok(Partitioned::Nothing);
    };

    let partition_expressions = p.parse_wrapped_csv(false, |p| p.parse_assignment())?;

    // For Doris and Starrocks
    if !p.peek_text_seq(&["(", "PARTITION"]) {
        return Ok(Partitioned::Expressions(partition_expressions));
    }

    let create_expressions = p.parse_wrapped_csv(false, value)?;
    p.expression(
        kind,
        [
            ("partition_expressions", partition_expressions.into()),
            ("create_expressions", create_expressions.into()),
        ],
    )
    .map(Partitioned::Property)
}

// py: parsers/mysql.py::MySQLParser._parse_partition_range_value
pub(super) fn parse_partition_range_value(p: &mut Parser) -> Res {
    p.match_text_seq(&["PARTITION"]);
    let name = p.parse_id_var_default()?;
    if !p.match_text_seq(&["VALUES", "LESS", "THAN"]) {
        return Ok(name);
    }
    let mut values = p.parse_wrapped_csv(false, |p| p.parse_expression())?;
    if let [only] = values[..]
        && p.ast.is(only, Kind::Column)
        && p.ast.name(only).to_uppercase() == "MAXVALUE"
    {
        values = vec![p.ast.var(Name::Str("MAXVALUE"))?];
    }
    partition(p, Kind::PartitionRange, name, values)
}

/// `exp.Partition(expressions=[kind(this=name, expressions=values)])`.
pub(super) fn partition(
    p: &mut Parser,
    kind: Kind,
    name: Option<NodeId>,
    values: Vec<NodeId>,
) -> Res {
    let part = p.expression(kind, [("this", name.into()), ("expressions", values.into())])?;
    p.expression(Kind::Partition, [("expressions", vec![part].into())])
        .map(Some)
}

// py: parsers/mysql.py::MySQLParser._parse_partition_list_value
fn parse_partition_list_value(p: &mut Parser) -> Res {
    p.match_text_seq(&["PARTITION"]);
    let name = p.parse_id_var_default()?;
    p.match_text_seq(&["VALUES", "IN"]);
    let values = p.parse_wrapped_csv(false, |p| p.parse_expression())?;
    partition(p, Kind::PartitionList, name, values)
}

// py: parsers/mysql.py::MySQLParser._parse_foreign_key
fn parse_foreign_key(p: &mut Parser) -> Res<NodeId> {
    // MySQL only uses this name when CONSTRAINT has none and no existing index fits
    let this = match p.has_next() && p.next_type() == TokenType::L_PAREN {
        true => p.parse_id_var_default()?,
        false => None,
    };
    let foreign_key = p.parse_foreign_key_base()?;
    p.ast.set(foreign_key, "this", this);
    Ok(foreign_key)
}

// py: parsers/mysql.py::MySQLParser._parse_primary_key
fn parse_primary_key(
    p: &mut Parser,
    wrapped_optional: bool,
    in_props: bool,
    _named_primary_key: bool,
) -> Res<NodeId> {
    let this = p.parse_primary_key_base(wrapped_optional, in_props, true)?;
    if p.ast.is(this, Kind::PrimaryKey) {
        // KEY_BLOCK_SIZE, COMMENT etc. after the key parts belong to the key, not the table
        let mut options = p.ast.get(this, "options").items().to_vec();
        options.extend(parse_index_constraint_options(p)?.into_iter().map(Value::from));
        p.ast.set(this, "options", Value::List(options));
    }
    Ok(this)
}

// py: parsers/mysql.py::MySQLParser._parse_charset_name
fn parse_charset_name(p: &mut Parser) -> Res {
    if let Some(identifier) = p.parse_identifier()? {
        let name = p.ast.name(identifier).to_owned();
        if !is_safe_identifier(&name) {
            return Ok(Some(identifier));
        }
        return p.expression(Kind::Var, [("this", name.into())]).map(Some);
    }
    let tokens = TokenSet::new(&[TokenType::BINARY]);
    p.parse_var(false, Some(tokens), false)
}
