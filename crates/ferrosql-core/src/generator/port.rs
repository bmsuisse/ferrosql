//! The method and `TRANSFORMS` tables of `generator.py::Generator` itself.

use super::{Expressions, Generator, Sql, SqlFn};
use crate::ast::{Kind, NodeId};
use crate::generators::GeneratorPort;

pub const PORT: GeneratorPort = GeneratorPort {
    method,
    transform,
    ..GeneratorPort::NONE
};

/// Methods and transforms that are `self.binary(e, op)`.
const BINARY: &[(Kind, &str)] = &[
    (Kind::Add, "+"),
    (Kind::Adjacent, "-|-"),
    (Kind::ArrayContainedBy, "<@"),
    (Kind::ArrayContainsAll, "@>"),
    (Kind::ArrayOverlaps, "&&"),
    (Kind::BitwiseAnd, "&"),
    (Kind::BitwiseLeftShift, "<<"),
    (Kind::BitwiseOr, "|"),
    (Kind::BitwiseRightShift, ">>"),
    (Kind::BitwiseXor, "^"),
    (Kind::Distance, "<->"),
    (Kind::DistanceNd, "<<->>"),
    (Kind::EQ, "="),
    (Kind::ExtendsLeft, "&<"),
    (Kind::ExtendsRight, "&>"),
    (Kind::GT, ">"),
    (Kind::GTE, ">="),
    (Kind::Glob, "GLOB"),
    (Kind::JSONBContainsAllTopKeys, "?&"),
    (Kind::JSONBContainsAnyTopKeys, "?|"),
    (Kind::JSONBContainsTopKey, "?"),
    (Kind::JSONBDeleteAtPath, "#-"),
    (Kind::JSONBPathExists, "@?"),
    (Kind::Kwarg, "=>"),
    (Kind::LT, "<"),
    (Kind::LTE, "<="),
    (Kind::Mul, "*"),
    (Kind::NEQ, "<>"),
    (Kind::NullSafeEQ, "IS NOT DISTINCT FROM"),
    (Kind::NullSafeNEQ, "IS DISTINCT FROM"),
    // the operator is produced in `binary`
    (Kind::Operator, ""),
    (Kind::Overlaps, "OVERLAPS"),
    (Kind::PropertyEQ, ":="),
    (Kind::SimilarTo, "SIMILAR TO"),
    (Kind::Sub, "-"),
];

/// Methods and transforms that are a keyword before `this`.
const PREFIXED: &[(Kind, &str)] = &[
    (Kind::BitwiseNot, "~"),
    (Kind::ConnectByRoot, "CONNECT_BY_ROOT "),
    (Kind::NetFunc, "NET."),
    (Kind::Not, "NOT "),
    (Kind::PivotAny, "ANY"),
    (Kind::PositionalColumn, "#"),
    (Kind::Prior, "PRIOR "),
    (Kind::SafeFunc, "SAFE."),
    (Kind::Stream, "STREAM "),
    (Kind::Variadic, "VARIADIC "),
];

/// Transforms that are fixed text.
const CONSTANT: &[(Kind, &str)] = &[
    (Kind::CurrentCatalog, "CURRENT_CATALOG"),
    (Kind::EndStatement, "END"),
    (Kind::SessionUser, "SESSION_USER"),
];

/// The handler of the kinds listed in one of the tables above.
fn from_table(kind: Kind) -> Option<SqlFn> {
    let listed = |table: &[(Kind, &str)]| table.iter().any(|(entry, _)| *entry == kind);
    if listed(BINARY) {
        Some(binary_entry)
    } else if listed(PREFIXED) {
        Some(prefixed_entry)
    } else if listed(CONSTANT) {
        Some(constant_entry)
    } else {
        None
    }
}

fn text(table: &'static [(Kind, &str)], kind: Kind) -> &'static str {
    let found = table.iter().find(|(entry, _)| *entry == kind);
    found.map_or("", |(_, text)| text)
}

fn binary_entry(generator: &mut Generator, id: NodeId) -> Sql {
    generator.binary(id, text(BINARY, generator.ast[id].kind))
}

fn prefixed_entry(generator: &mut Generator, id: NodeId) -> Sql {
    let prefix = text(PREFIXED, generator.ast[id].kind);
    Ok(format!("{prefix}{}", generator.sql_key(id, "this")?))
}

fn constant_entry(generator: &mut Generator, id: NodeId) -> Sql {
    Ok(text(CONSTANT, generator.ast[id].kind).to_owned())
}

// py: generator.py::Generator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Ceil | Kind::Floor => Generator::ceil_floor,
        Kind::Except | Kind::Intersect | Kind::Union => Generator::set_operations,
        Kind::IntervalSpan => interval_span,
        Kind::TableColumn => Generator::this_sql,
        Kind::VarMap => var_map,
        _ => {
            return super::ddl::transform(kind)
                .or_else(|| super::properties::transform(kind))
                .or_else(|| from_table(kind));
        }
    })
}

fn interval_span(generator: &mut Generator, id: NodeId) -> Sql {
    let this = generator.sql_key(id, "this")?;
    Ok(format!(
        "{this} TO {}",
        generator.sql_key(id, "expression")?
    ))
}

fn var_map(generator: &mut Generator, id: NodeId) -> Sql {
    let args = ["keys", "values"].map(|key| generator.ast.get(id, key).clone());
    generator.func("MAP", &args)
}

fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Alias => Generator::alias_sql,
        Kind::Aliases => Generator::aliases_sql,
        Kind::And | Kind::Or | Kind::Xor => Generator::connector_sql,
        Kind::Anonymous => Generator::anonymous_sql,
        Kind::Any => Generator::any_sql,
        Kind::AtTimeZone => Generator::attimezone_sql,
        Kind::Between => Generator::between_sql,
        Kind::BitString => Generator::bitstring_sql,
        Kind::Boolean => Generator::boolean_sql,
        Kind::Bracket => Generator::bracket_sql,
        Kind::CTE => Generator::cte_sql,
        Kind::Case => Generator::case_entry,
        Kind::Cast => Generator::cast_entry,
        Kind::Cluster => Generator::cluster_sql,
        Kind::Collate => Generator::collate_sql,
        Kind::Column => Generator::column_sql,
        Kind::ColumnDef => Generator::columndef_sql,
        Kind::Command => Generator::command_sql,
        Kind::Concat => Generator::concat_sql,
        Kind::Cube => Generator::cube_sql,
        Kind::CurrentDate => Generator::currentdate_sql,
        Kind::DPipe => Generator::dpipe_sql,
        Kind::DataType => Generator::datatype_sql,
        Kind::DataTypeParam => Generator::datatypeparam_sql,
        Kind::Distinct => Generator::distinct_sql,
        Kind::Distribute => Generator::distribute_sql,
        Kind::Div => Generator::div_sql,
        Kind::Dot => Generator::dot_sql,
        Kind::Escape => Generator::escape_sql,
        Kind::Exists => Generator::exists_sql,
        Kind::Extract => Generator::extract_sql,
        Kind::Fetch => Generator::fetch_sql,
        Kind::Filter => Generator::filter_sql,
        Kind::From => Generator::from_sql,
        Kind::Group => Generator::group_sql,
        Kind::GroupingSets => Generator::groupingsets_sql,
        Kind::Having => Generator::having_sql,
        Kind::HexString => Generator::hexstring_sql,
        Kind::ILike | Kind::Like => Generator::like_sql,
        Kind::Identifier => Generator::identifier_sql,
        Kind::If => Generator::if_sql,
        Kind::In => Generator::in_sql,
        Kind::IntDiv => Generator::intdiv_sql,
        Kind::Interval => Generator::interval_sql,
        Kind::Is => Generator::is_sql,
        Kind::Join => Generator::join_entry,
        Kind::Lambda => Generator::lambda_sql,
        Kind::Lateral => Generator::lateral_sql,
        Kind::Limit => Generator::limit_entry,
        Kind::LimitOptions => Generator::limitoptions_sql,
        Kind::Literal => Generator::literal_sql,
        Kind::Lock => Generator::lock_sql,
        Kind::Mod => Generator::mod_sql,
        Kind::National => Generator::national_sql,
        Kind::Neg => Generator::neg_sql,
        Kind::Null => Generator::null_sql,
        Kind::ObjectIdentifier | Kind::PseudoType => Generator::name_sql,
        Kind::Offset => Generator::offset_sql,
        Kind::Order => Generator::order_entry,
        Kind::Ordered => Generator::ordered_sql,
        Kind::Paren => Generator::paren_sql,
        Kind::Parameter => Generator::parameter_sql,
        Kind::Placeholder => Generator::placeholder_sql,
        Kind::Qualify => Generator::qualify_sql,
        Kind::RawString => Generator::rawstring_sql,
        Kind::Rollup => Generator::rollup_sql,
        Kind::Select => Generator::select_sql,
        Kind::Slice => Generator::slice_sql,
        Kind::Sort => Generator::sort_sql,
        Kind::Star => Generator::star_sql,
        Kind::Subquery => Generator::subquery_sql,
        Kind::Table => Generator::table_sql,
        Kind::TableAlias => Generator::tablealias_sql,
        Kind::Trim => Generator::trim_sql,
        Kind::TryCast => Generator::trycast_sql,
        Kind::Tuple => Generator::tuple_sql,
        Kind::Unnest => Generator::unnest_sql,
        Kind::Values => Generator::values_sql,
        Kind::Var => Generator::this_sql,
        Kind::Where => Generator::where_sql,
        Kind::Window => Generator::window_sql,
        Kind::WindowSpec => Generator::windowspec_sql,
        Kind::With => Generator::with_sql,
        Kind::WithinGroup => Generator::withingroup_sql,
        Kind::JSONCast => Generator::cast_entry,
        Kind::JoinHint => join_hint,
        Kind::Semicolon => semicolon,
        _ => {
            return super::ddl::method(kind)
                .or_else(|| super::dml::method(kind))
                .or_else(|| super::properties::method(kind))
                .or_else(|| from_table(kind));
        }
    })
}

// py: generator.py::Generator.joinhint_sql
fn join_hint(generator: &mut Generator, id: NodeId) -> Sql {
    let this = generator.sql_key(id, "this")?;
    let list = generator.expressions(id, Expressions::flat("expressions"))?;
    Ok(format!("{this}({list})"))
}

// py: generator.py::Generator.semicolon_sql
fn semicolon(_: &mut Generator, _: NodeId) -> Sql {
    Ok(String::new())
}
