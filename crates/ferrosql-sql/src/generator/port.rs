use super::{Expressions, Generator, Sql, SqlFn};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::generators::GeneratorPort;

pub const PORT: GeneratorPort = GeneratorPort {
    method,
    transform,
    ..GeneratorPort::NONE
};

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

const CONSTANT: &[(Kind, &str)] = &[
    (Kind::CurrentCatalog, "CURRENT_CATALOG"),
    (Kind::EndStatement, "END"),
    (Kind::SessionUser, "SESSION_USER"),
];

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
    let this = generator.sql_key(id, "this")?;
    // `~~` is LIKE and `~-` one operator to DuckDB and Postgres
    let sep = if prefix == "~" && this.starts_with(['~', '-']) {
        " "
    } else {
        ""
    };
    let mut out = String::with_capacity(prefix.len() + sep.len() + this.len());
    out.push_str(prefix);
    out.push_str(sep);
    out.push_str(&this);
    Ok(out)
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
        Kind::JSONPathFilter
        | Kind::JSONPathKey
        | Kind::JSONPathRecursive
        | Kind::JSONPathRoot
        | Kind::JSONPathScript
        | Kind::JSONPathSelector
        | Kind::JSONPathSlice
        | Kind::JSONPathSubscript
        | Kind::JSONPathUnion
        | Kind::JSONPathWildcard => Generator::json_path_dispatch,
        Kind::ConvertToCharset => convert_to_charset,
        Kind::Int64 => int64,
        Kind::UtcDate | Kind::UtcTime | Kind::UtcTimestamp => utc,
        Kind::ToMap => to_map,
        Kind::WithOperator => with_operator,
        Kind::JSONObject | Kind::JSONObjectAgg => Generator::jsonobject_sql,
        Kind::VarMap => var_map,
        Kind::AnalyzeColumns => Generator::this_sql,
        Kind::AnalyzeWith => Generator::analyzewith_entry,
        Kind::UsingData => Generator::usingdata_entry,
        Kind::Get | Kind::Put => crate::generators::snowflake::get_put_sql,
        _ => {
            return super::ddl::transform(kind)
                .or_else(|| super::properties::transform(kind))
                .or_else(|| from_table(kind));
        }
    })
}

fn convert_to_charset(generator: &mut Generator, id: NodeId) -> Sql {
    let args = ["this", "dest", "source"].map(|key| generator.ast.get(id, key).clone());
    generator.func("CONVERT", &args)
}

fn int64(generator: &mut Generator, id: NodeId) -> Sql {
    let this = generator.required(generator.ast.child(id, "this"))?;
    let cast = generator.cast_node(this, DType::BIGINT, false)?;
    generator.sql(cast)
}

fn utc(generator: &mut Generator, id: NodeId) -> Sql {
    let kind = match generator.ast[id].kind {
        Kind::UtcDate => Kind::CurrentDate,
        Kind::UtcTime => Kind::CurrentTime,
        _ => Kind::CurrentTimestamp,
    };
    let zone = generator.ast.literal_string("UTC");
    let node = make!(generator.ast, kind, this = zone);
    generator.sql(node)
}

fn to_map(generator: &mut Generator, id: NodeId) -> Sql {
    Ok(format!("MAP {}", generator.sql_key(id, "this")?))
}

fn with_operator(generator: &mut Generator, id: NodeId) -> Sql {
    let this = generator.sql_key(id, "this")?;
    Ok(format!("{this} WITH {}", generator.sql_key(id, "op")?))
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
        Kind::FunctionSpecification | Kind::ModelAttribute => Generator::unsupported_empty_sql,
        Kind::Check => Generator::check_sql,
        Kind::CharacterSet => Generator::characterset_sql,
        Kind::PartitionByRangeProperty => Generator::partitionbyrangeproperty_sql,
        Kind::Any => Generator::any_sql,
        Kind::AtTimeZone => Generator::attimezone_sql,
        Kind::ArrayInsert
        | Kind::MultitableInserts
        | Kind::Optimize
        | Kind::QueryTransform
        | Kind::UnixSeconds => return super::hive_base::method(kind),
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
        Kind::Set => Generator::set_sql,
        Kind::Refresh => Generator::refresh_sql,
        Kind::SetItem => Generator::setitem_sql,
        Kind::DataType => Generator::datatype_sql,
        Kind::DateAdd => Generator::dateadd_sql,
        Kind::OnCluster => Generator::oncluster_sql,
        Kind::PreWhere => Generator::prewhere_sql,
        Kind::StrToDate => Generator::strtodate_sql,
        Kind::UuidProperty => Generator::uuidproperty_sql,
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
        Kind::Introducer => Generator::introducer_sql,
        Kind::ExecuteImmediate => Generator::executeimmediate_sql,
        Kind::JSONExtractQuote => Generator::jsonextractquote_sql,
        Kind::SessionParameter => Generator::sessionparameter_sql,
        Kind::RenameIndex => Generator::renameindex_sql,
        Kind::IndexTableHint => Generator::indextablehint_sql,
        Kind::IndexConstraintOption => Generator::indexconstraintoption_sql,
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
        Kind::ListStage => crate::generators::snowflake::liststage_sql,
        Kind::JSONCast => Generator::cast_entry,
        Kind::Booland | Kind::Boolor => Generator::boolean_function_sql,
        Kind::All => Generator::all_sql,
        Kind::Pos => Generator::pos_sql,
        Kind::PivotAlias => Generator::pivotalias_sql,
        Kind::AtIndex => Generator::atindex_sql,
        Kind::FromTimeZone => Generator::fromtimezone_sql,
        Kind::FromISO8601Date
        | Kind::FromISO8601Timestamp
        | Kind::FromISO8601TimestampNanos
        | Kind::ToChar => Generator::fixed_cast_sql,
        Kind::HavingMax => Generator::havingmax_sql,
        Kind::IgnoreNulls | Kind::RespectNulls => Generator::nulls_sql,
        Kind::SafeDivide => Generator::safedivide_sql,
        Kind::NestedJSONSelect => Generator::nestedjsonselect_sql,
        Kind::NextValueFor => Generator::nextvaluefor_sql,
        Kind::ConcatWs => Generator::concatws_sql,
        Kind::MatchAgainst => Generator::matchagainst_sql,
        Kind::JSONKeyValue => Generator::jsonkeyvalue_sql,
        Kind::Format => Generator::format_sql,
        Kind::Changes => Generator::changes_sql,
        Kind::IncludeProperty => Generator::includeproperty_sql,
        Kind::DynamicIdentifier => Generator::dynamicidentifier_sql,
        Kind::GetExtract => Generator::getextract_sql,
        Kind::FormatJson => Generator::formatjson_sql,
        Kind::FormatPhrase => Generator::formatphrase_sql,
        Kind::TeradataConversion => Generator::teradataconversion_sql,
        Kind::TeradataTitle | Kind::TeradataNamed => Generator::teradata_heading_sql,
        Kind::JSONArray => Generator::jsonarray_sql,
        Kind::JSONArrayAgg => Generator::jsonarrayagg_sql,
        Kind::JSONColumnDef => Generator::jsoncolumndef_sql,
        Kind::JSONSchema => Generator::jsonschema_sql,
        Kind::JSONTable => Generator::jsontable_sql,
        Kind::OpenJSONColumnDef => Generator::openjsoncolumndef_sql,
        Kind::OpenJSON => Generator::openjson_sql,
        Kind::Try => Generator::try_sql,
        Kind::Log => Generator::log_sql,
        Kind::Greatest | Kind::Least => Generator::extremum_sql,
        Kind::MonthsBetween => Generator::monthsbetween_sql,
        Kind::ToNumber => Generator::tonumber_sql,
        Kind::AnyValue => Generator::anyvalue_sql,
        Kind::Nvl2 => Generator::nvl2_sql,
        Kind::NthValue => Generator::nthvalue_sql,
        Kind::Comprehension => Generator::comprehension_sql,
        Kind::ColumnPrefix => Generator::columnprefix_sql,
        Kind::TsOrDsToTimestamp | Kind::TsOrDsToDatetime => Generator::tsords_cast_sql,
        Kind::TsOrDsToTime | Kind::TsOrDsToDate => Generator::tsords_format_sql,
        Kind::LastDay => Generator::lastday_sql,
        Kind::ArrayAny => Generator::arrayany_sql,
        Kind::Struct => Generator::struct_sql,
        Kind::ScopeResolution => Generator::scoperesolution_sql,
        Kind::ExplodingGenerateSeries => Generator::explodinggenerateseries_sql,
        Kind::ParseJSON => Generator::parsejson_sql,
        Kind::Rand => Generator::rand_sql,
        Kind::Pad => Generator::pad_sql,
        Kind::Convert => Generator::convert_sql,
        Kind::ConvertTimezone => Generator::converttimezone_sql,
        Kind::JSON => Generator::json_sql,
        Kind::JSONValue => Generator::jsonvalue_sql,
        Kind::JSONExists => Generator::jsonexists_sql,
        Kind::Min | Kind::Max => Generator::min_max_sql,
        Kind::ArrayAgg => Generator::arrayagg_sql,
        Kind::Columns => Generator::columns_sql,
        Kind::Overlay => Generator::overlay_sql,
        Kind::ToDouble => Generator::todouble_sql,
        Kind::Median => Generator::median_sql,
        Kind::OverflowTruncateBehavior => Generator::overflowtruncatebehavior_sql,
        Kind::ArraySort => Generator::arraysort_sql,
        Kind::Variance => Generator::variance_sql,
        Kind::ByteString => Generator::bytestring_sql,
        Kind::Into => Generator::into_sql,
        Kind::WeekStart => Generator::weekstart_sql,
        Kind::DayOfWeek => Generator::dayofweek_sql,
        Kind::OnCondition => Generator::oncondition_sql,
        Kind::XMLElement => Generator::xmlelement_sql,
        Kind::XMLNamespace => Generator::xmlnamespace_sql,
        Kind::XMLTable => Generator::xmltable_sql,
        Kind::RecursiveWithSearch => Generator::recursivewithsearch_sql,
        Kind::ArraySize => Generator::arraysize_sql,
        Kind::TranslateCharacters => Generator::translatecharacters_sql,
        Kind::DecodeCase => Generator::decodecase_sql,
        Kind::SemanticView => Generator::semanticview_sql,
        Kind::StrToTime => Generator::strtotime_sql,
        Kind::ParseDatetime => Generator::parsedatetime_sql,
        Kind::DirectoryStage => Generator::directorystage_sql,
        Kind::ToArray => Generator::toarray_sql,
        Kind::String => Generator::string_sql,
        Kind::UnixDate => Generator::unixdate_sql,
        Kind::MaskingPolicyColumnConstraint => Generator::maskingpolicycolumnconstraint_sql,
        Kind::Summarize => Generator::summarize_sql,
        Kind::AlterSession => Generator::altersession_sql,
        Kind::PartitionRange => Generator::partitionrange_sql,
        Kind::WatermarkColumnConstraint => Generator::watermarkcolumnconstraint_sql,
        Kind::EncodeProperty => Generator::encodeproperty_sql,
        Kind::TimeseriesKey => Generator::timeserieskey_sql,
        Kind::Disconnect => Generator::disconnect_sql,
        Kind::UnpivotColumns => Generator::unpivotcolumns_sql,
        Kind::WhileBlock | Kind::LoopBlock | Kind::RepeatBlock | Kind::Leave | Kind::Iterate => {
            Generator::block_statement_sql
        }
        Kind::DateFromUnixDate => Generator::datefromunixdate_sql,
        Kind::Space => Generator::space_sql,
        Kind::Uuid => Generator::uuid_sql,
        Kind::Initcap => Generator::initcap_sql,
        Kind::Localtime | Kind::Localtimestamp => Generator::localtime_sql,
        Kind::DateTrunc => Generator::datetrunc_sql,
        Kind::Chr => Generator::chr_sql,
        Kind::WeightString => Generator::weightstring_sql,
        Kind::Per => Generator::per_sql,
        Kind::Hex => Generator::hex_sql,
        Kind::LowerHex => Generator::lowerhex_sql,
        Kind::UnicodeString => Generator::unicodestring_sql,
        Kind::Hint => Generator::hint_sql,
        Kind::HistoricalData => Generator::historicaldata_sql,
        Kind::TableArgument => Generator::tableargument_sql,
        Kind::TableFromRows => Generator::tablefromrows_sql,
        Kind::TableSample => Generator::tablesample_sql,
        Kind::Pivot => Generator::pivot_sql,
        Kind::Version => Generator::version_sql,
        Kind::ConnectTo => Generator::connectto_sql,
        Kind::Connect => Generator::connect_sql,
        Kind::Nearest => Generator::nearest_sql,
        Kind::WithFill => Generator::withfill_sql,
        Kind::MatchRecognizeMeasure => Generator::matchrecognizemeasure_sql,
        Kind::MatchRecognize => Generator::matchrecognize_sql,
        Kind::ForClause => Generator::forclause_sql,
        Kind::QueryOption => Generator::queryoption_sql,
        Kind::PartitionByExcluding => Generator::partitionbyexcluding_sql,
        Kind::JSONPath => Generator::jsonpath_entry,
        Kind::JoinHint => join_hint,
        Kind::WithTableHint => with_table_hint,
        Kind::XMLKeyValueOption => xml_key_value_option,
        Kind::Block => block,
        Kind::Detach => detach,
        Kind::AttachOption => attach_option,
        Kind::Tag => tag,
        Kind::ParameterizedAgg | Kind::CombinedParameterizedAgg => parameterized_agg,
        Kind::AnonymousAggFunc | Kind::CombinedAggFunc => anonymous_agg,
        Kind::AlterModifySqlSecurity => alter_modify_sql_security,
        Kind::Apply => apply,
        Kind::SkipJSONColumn => skip_json_column,
        Kind::Semicolon => semicolon,
        _ => {
            return super::ddl::method(kind)
                .or_else(|| super::dml::method(kind))
                .or_else(|| super::commands::method(kind))
                .or_else(|| super::properties::method(kind))
                .or_else(|| super::ml::method(kind))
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

// py: generator.py::Generator.withtablehint_sql
fn with_table_hint(generator: &mut Generator, id: NodeId) -> Sql {
    let list = generator.expressions(id, Expressions::flat("expressions"))?;
    Ok(format!("WITH ({list})"))
}

// py: generator.py::Generator.xmlkeyvalueoption_sql
fn xml_key_value_option(generator: &mut Generator, id: NodeId) -> Sql {
    let this = generator.sql_key(id, "this")?;
    let expression = generator.sql_key(id, "expression")?;
    Ok(match expression.is_empty() {
        true => this,
        false => format!("{this}({expression})"),
    })
}

// py: generator.py::Generator.block_sql
fn block(generator: &mut Generator, id: NodeId) -> Sql {
    // `BEGIN TRY` and `BEGIN CATCH`, between which no `;` may stand.
    let name = |id| match generator.ast.get(id, "begin") {
        Value::Str(name) => Some(name.to_string()),
        _ => None,
    };
    let part = name(id);
    let first = match generator.ast.expressions(id).first() {
        Some(&Value::Node(first)) => name(first),
        _ => None,
    };
    let options = Expressions {
        sep: match first.is_some() {
            true => " ",
            false => "; ",
        },
        ..Expressions::flat("expressions")
    };
    let expressions = generator.expressions(id, options)?;
    if let Some(part) = part {
        return Ok(format!("BEGIN {part} {expressions}; END {part}"));
    }
    let begin = generator.flag(id, "begin") && !expressions.is_empty();
    Ok(match begin {
        true => format!("BEGIN {expressions}"),
        false => expressions,
    })
}

// py: generator.py::Generator.tag_sql
fn tag(generator: &mut Generator, id: NodeId) -> Sql {
    let this = generator.sql_key(id, "this")?;
    let mut affix = |key: &str| match generator.ast.get(id, key).is_none() {
        true => Ok("None".to_owned()),
        false => generator.str_of(id, key),
    };
    let (prefix, postfix) = (affix("prefix")?, affix("postfix")?);
    Ok(format!("{prefix}{this}{postfix}"))
}

// py: generator.py::Generator.attachoption_sql
fn attach_option(generator: &mut Generator, id: NodeId) -> Sql {
    let this = generator.sql_key(id, "this")?;
    let mut value = generator.sql_key(id, "expression")?;
    if !value.is_empty() {
        value.insert(0, ' ');
    }
    Ok(format!("{this}{value}"))
}

// py: generator.py::Generator.detach_sql
fn detach(generator: &mut Generator, id: NodeId) -> Sql {
    let mut kind = generator.sql_key(id, "kind")?;
    if !kind.is_empty() {
        kind.insert(0, ' ');
    }
    // the DATABASE keyword is required if IF EXISTS is set for DuckDB
    let exists = match generator.flag(id, "exists") {
        true => " IF EXISTS",
        false => "",
    };
    if !exists.is_empty() && kind.is_empty() {
        kind = " DATABASE".to_owned();
    }
    let mut parts = String::new();
    for key in ["this", "cluster"] {
        let part = generator.sql_key(id, key)?;
        if !part.is_empty() {
            parts.push(' ');
            parts.push_str(&part);
        }
    }
    for (key, keyword) in [("permanent", " PERMANENTLY"), ("sync", " SYNC")] {
        if generator.flag(id, key) {
            parts.push_str(keyword);
        }
    }
    Ok(format!("DETACH{kind}{exists}{parts}"))
}

// py: generator.py::Generator.parameterizedagg_sql
// py: generator.py::Generator.combinedparameterizedagg_sql
fn parameterized_agg(generator: &mut Generator, id: NodeId) -> Sql {
    let params = generator.expressions(id, Expressions::flat("params"))?;
    Ok(format!("{}({params})", anonymous_agg(generator, id)?))
}

// py: generator.py::Generator.anonymousaggfunc_sql
// py: generator.py::Generator.combinedaggfunc_sql
fn anonymous_agg(generator: &mut Generator, id: NodeId) -> Sql {
    let name = generator.ast.name(id).to_owned();
    let args = generator.ast.expressions(id).to_vec();
    generator.func(&name, &args)
}

// py: generator.py::Generator.altermodifysqlsecurity_sql
fn alter_modify_sql_security(generator: &mut Generator, id: NodeId) -> Sql {
    let options = Expressions {
        sep: " ",
        ..Expressions::key("expressions")
    };
    Ok(format!("MODIFY {}", generator.expressions(id, options)?))
}

// py: generator.py::Generator.apply_sql
fn apply(generator: &mut Generator, id: NodeId) -> Sql {
    let this = generator.sql_key(id, "this")?;
    let expression = generator.sql_key(id, "expression")?;
    Ok(format!("{this} APPLY({expression})"))
}

// py: generator.py::Generator.skipjsoncolumn_sql
fn skip_json_column(generator: &mut Generator, id: NodeId) -> Sql {
    let regexp = match generator.flag(id, "regexp") {
        true => " REGEXP",
        false => "",
    };
    Ok(format!(
        "SKIP{regexp} {}",
        generator.sql_key(id, "expression")?
    ))
}
