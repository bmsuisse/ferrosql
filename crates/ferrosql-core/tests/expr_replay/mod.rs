//! Runs one case of `tools/gen_expr_cases.py` against the Rust port; the script documents the
//! format. Used by `tests/expressions.rs`.

use std::borrow::Cow;
use std::iter::Peekable;
use std::str::Split;

use ferrosql_core::ast::{Ast, DType, Kind, NodeId, Value};
use ferrosql_core::expressions::{Convert, ExprError, JoinOptions, Name, PyScalar};

/// A decoded argument. Strings are owned so that [`Convert`] and [`Name`] can borrow them.
#[derive(Clone, Debug)]
enum In {
    Value(Value),
    Number(String),
    Bytes(Vec<u8>),
    DateTime(String, Option<String>),
    Date(String),
    Time(String),
    Tuple(Vec<In>),
    List(Vec<In>),
    Dict(Vec<In>),
    Struct(Vec<In>),
}

type Tokens<'a> = Peekable<Split<'a, char>>;

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let hex: String = chars.by_ref().take_while(|c| *c != ';').collect();
        let code = u32::from_str_radix(&hex, 16).expect("hex escape");
        out.push(char::from_u32(code).expect("scalar value"));
    }
    out
}

fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_graphic() && !"%()[]=,".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{:x};", u32::from(c)));
        }
    }
    out
}

fn take<'a>(tokens: &mut Tokens<'a>) -> &'a str {
    tokens.next().expect("token")
}

fn items(ast: &mut Ast, tokens: &mut Tokens, end: &str) -> Vec<In> {
    let mut items = Vec::new();
    while tokens.peek() != Some(&end) {
        items.push(decode(ast, tokens));
    }
    tokens.next();
    items
}

fn decode(ast: &mut Ast, tokens: &mut Tokens) -> In {
    let token = take(tokens);
    let rest = token.get(1..).unwrap_or("");
    In::Value(match token.chars().next().expect("non-empty token") {
        '~' => Value::None,
        'T' => Value::Bool(true),
        'F' => Value::Bool(false),
        'i' => rest
            .parse()
            .map_or_else(|_| Value::BigInt(rest.to_owned()), Value::Int),
        's' => Value::from(unescape(rest)),
        'd' => Value::DType(DType::from_value(&unescape(rest)).expect("dtype")),
        'n' => return In::Number(unescape(rest)),
        'b' => {
            let bytes = (0..rest.len()).step_by(2);
            let bytes = bytes.map(|i| u8::from_str_radix(&rest[i..i + 2], 16).expect("byte"));
            return In::Bytes(bytes.collect());
        }
        'D' => {
            let iso = unescape(rest);
            let zone = match decode(ast, tokens) {
                In::Value(Value::Str(zone)) => Some(zone.to_string()),
                _ => None,
            };
            return In::DateTime(iso, zone);
        }
        'y' => return In::Date(unescape(rest)),
        'm' => return In::Time(unescape(rest)),
        '[' => {
            let items = items(ast, tokens, "]");
            if items.iter().all(|item| matches!(item, In::Value(_))) {
                let values = items.into_iter().map(|item| match item {
                    In::Value(value) => value,
                    _ => Value::None,
                });
                Value::List(values.collect())
            } else {
                return In::List(items);
            }
        }
        '<' => return In::Tuple(items(ast, tokens, ">")),
        '{' => return In::Dict(items(ast, tokens, "}")),
        '&' => return In::Struct(items(ast, tokens, ";")),
        // `@ n tree`: the n-th node of the tree in breadth-first order
        '@' => {
            let at: usize = rest.parse().expect("index");
            let root = id(&decode(ast, tokens));
            let found = ast.bfs(root).nth(at);
            Value::Node(found.expect("node in range"))
        }
        '(' => {
            let kind = Kind::from_name(rest).expect("kind");
            let mut args = Vec::new();
            let (mut dtype, mut comments) = (None, Vec::new());
            while tokens.peek() != Some(&")") {
                let key = take(tokens);
                if key == "_type" {
                    dtype = Some(id(&decode(ast, tokens)));
                    continue;
                }
                if key == "_comments" {
                    comments = sequence(&decode(ast, tokens)).iter().map(text).collect();
                    continue;
                }
                let key = kind
                    .info()
                    .arg_types
                    .iter()
                    .map(|(key, _)| *key)
                    .find(|k| *k == key)
                    .map_or_else(|| key.to_owned().into(), Cow::Borrowed);
                let value = match decode(ast, tokens) {
                    In::Value(value) => value,
                    other => panic!("not a value: {other:?}"),
                };
                args.push((key, value));
            }
            tokens.next();
            let node = ast.push(kind);
            ast.init(node, args);
            ast[node].dtype = dtype;
            ast[node].comments = comments;
            Value::Node(node)
        }
        other => panic!("unknown token {other}"),
    })
}

fn value(input: In) -> Value {
    match input {
        In::Value(value) => value,
        other => panic!("not a value: {other:?}"),
    }
}

fn convert(input: &In) -> Convert<'_> {
    match input {
        In::Value(value) => plain_convert(value),
        In::Number(text) => Convert::Number(text),
        In::Bytes(bytes) => Convert::Bytes(bytes),
        In::DateTime(iso, zone) => Convert::DateTime {
            iso,
            zone: zone.as_deref(),
        },
        In::Date(text) => Convert::Date(text),
        In::Time(text) => Convert::Time(text),
        In::Tuple(items) => Convert::Tuple(items.iter().map(convert).collect()),
        In::List(items) => Convert::List(items.iter().map(convert).collect()),
        In::Dict(items) => Convert::Dict(
            items
                .chunks(2)
                .map(|pair| (convert(&pair[0]), convert(&pair[1])))
                .collect(),
        ),
        In::Struct(items) => Convert::Struct(
            items
                .chunks(2)
                .map(|pair| match &pair[0] {
                    In::Value(Value::Str(key)) => (key.as_str(), convert(&pair[1])),
                    other => panic!("not a key: {other:?}"),
                })
                .collect(),
        ),
    }
}

/// [`convert`] for an item of a list that decoded as plain values.
fn plain_convert(value: &Value) -> Convert<'_> {
    match value {
        Value::None => Convert::Null,
        Value::Bool(value) => Convert::Bool(*value),
        Value::Str(text) => Convert::Str(text),
        Value::Node(id) => Convert::Node(*id),
        Value::List(values) => Convert::List(values.iter().map(plain_convert).collect()),
        other => panic!("not convertible: {other:?}"),
    }
}

/// A sequence argument, whether or not all its items decoded as plain values.
fn sequence(input: &In) -> Vec<In> {
    match input {
        In::Value(Value::List(values)) => values.iter().cloned().map(In::Value).collect(),
        In::List(items) | In::Tuple(items) => items.clone(),
        other => panic!("not a list: {other:?}"),
    }
}

fn name(input: &In) -> Option<Name<'_>> {
    match input {
        In::Value(Value::None) => None,
        In::Value(Value::Str(text)) => Some(Name::Str(text)),
        In::Value(Value::Node(id)) => Some(Name::Node(*id)),
        other => panic!("not a name: {other:?}"),
    }
}

fn flag(input: &In) -> bool {
    matches!(input, In::Value(Value::Bool(true)))
}

fn tristate(input: &In) -> Option<bool> {
    match input {
        In::Value(Value::Bool(value)) => Some(*value),
        _ => None,
    }
}

fn optional(input: &In) -> Option<NodeId> {
    match input {
        In::Value(value) => value.as_node(),
        other => panic!("not a node: {other:?}"),
    }
}

fn id(input: &In) -> NodeId {
    optional(input).expect("node")
}

fn ids(input: &In) -> Vec<NodeId> {
    sequence(input).iter().map(id).collect()
}

fn text(input: &In) -> String {
    match input {
        In::Value(Value::Str(text)) => text.to_string(),
        other => panic!("not a string: {other:?}"),
    }
}

fn kind(input: &In) -> Kind {
    Kind::from_name(&text(input)).expect("kind")
}

/// The whole subtree: every arg, and whether each child names its container as parent.
fn dump(ast: &Ast, value: &Value, container: Option<NodeId>) -> String {
    match value {
        Value::None => "~".to_owned(),
        Value::Bool(true) => "T".to_owned(),
        Value::Bool(false) => "F".to_owned(),
        Value::Int(value) => format!("i{value}"),
        Value::BigInt(value) => format!("i{value}"),
        Value::Str(value) => format!("s{}", escape(value)),
        // Only the Python bindings make these
        Value::Host(host) => format!("h{}", escape(&host.text)),
        Value::DType(value) => format!("d{}", escape(value.value())),
        Value::List(values) | Value::Tuple(values) => {
            let values: Vec<_> = values.iter().map(|v| dump(ast, v, container)).collect();
            format!("[{}]", values.join(","))
        }
        Value::Node(id) => {
            let node = &ast[*id];
            let mut out = format!("({}", node.kind.info().name);
            if let Some(container) = container {
                let linked = if node.parent == Some(container) {
                    "^"
                } else {
                    "x"
                };
                let index = node.index.map_or(String::new(), |i| i.to_string());
                out.push_str(&format!(
                    "{linked}{}:{index}",
                    node.arg_key.as_deref().unwrap_or("")
                ));
            }
            for (key, value) in node.args.iter() {
                out.push_str(&format!(" {key}={}", dump(ast, value, Some(*id))));
            }
            if let Some(dtype) = node.dtype {
                out.push_str(&format!(" _type={}", dump(ast, &dtype.into(), None)));
            }
            if !node.comments.is_empty() {
                let comments: Vec<_> = node.comments.iter().map(|c| escape(c)).collect();
                out.push_str(&format!(" _comments={}", comments.join(",")));
            }
            out + ")"
        }
    }
}

fn strings<S: AsRef<str>>(items: impl IntoIterator<Item = S>) -> String {
    let items: Vec<_> = items.into_iter().map(|s| escape(s.as_ref())).collect();
    format!("L[{}]", items.join(","))
}

enum Out {
    Value(Value),
    Text(String),
}

impl From<NodeId> for Out {
    fn from(id: NodeId) -> Self {
        Out::Value(id.into())
    }
}

fn nodes(ids: &[NodeId]) -> Out {
    Out::Value(Value::from(ids.to_vec()))
}

fn plain(value: impl Into<Value>) -> Out {
    Out::Value(value.into())
}

fn string(value: &str) -> Out {
    Out::Text(format!("s{}", escape(value)))
}

fn run(ast: &mut Ast, op: &str, a: &[In]) -> Result<Out, ExprError> {
    Ok(match op {
        "selects" => nodes(&ast.selects(id(&a[0]))?),
        "named_selects" => Out::Text(strings(ast.named_selects(id(&a[0]))?)),
        "ctes" => plain(ast.ctes(id(&a[0])).to_vec()),
        "kind_name" => ast
            .kind_name(id(&a[0]))
            .map_or(plain(Value::None), |kind| string(&kind)),
        "join_method" => string(&ast.join_method(id(&a[0]))),
        "side" => string(&ast.side(id(&a[0]))),
        "join_hint" => string(&ast.join_hint(id(&a[0]))),
        "is_semi_or_anti_join" => plain(ast.is_semi_or_anti_join(id(&a[0]))),
        "recursive" => plain(ast.recursive(id(&a[0]))),
        "literal_type" => plain(ast.literal_type(id(&a[0]))),
        "is_limit_all" => plain(ast.is_limit_all(id(&a[0]))),
        "unpivot" => plain(ast.unpivot(id(&a[0]))),
        "output_columns" => {
            let columns: Vec<_> = sequence(&a[1]).iter().map(text).collect();
            let columns: Vec<_> = columns.iter().map(String::as_str).collect();
            let mapping = ast.output_columns(id(&a[0]), &columns);
            Out::Text(strings(mapping.into_iter().flat_map(|(k, v)| [k, v])))
        }
        "unwrap_subquery" => ast.unwrap_subquery(id(&a[0])).into(),
        "is_wrapper" => plain(ast.is_wrapper(id(&a[0]))),
        "table_to_column" => ast.table_to_column(id(&a[0]), flag(&a[1]))?.into(),
        "subquery" => ast.subquery(id(&a[0]), name(&a[1]), flag(&a[2]))?.into(),
        "query_select" => ast
            .query_select(id(&a[0]), &ids(&a[1]), flag(&a[2]), flag(&a[3]))?
            .into(),
        "limit" => ast.limit(id(&a[0]), id(&a[1]), flag(&a[2])).into(),
        "offset" => ast.offset(id(&a[0]), id(&a[1]), flag(&a[2])).into(),
        "order_by" => ast
            .order_by(id(&a[0]), &ids(&a[1]), flag(&a[2]), flag(&a[3]))?
            .into(),
        "where" => ast
            .where_(id(&a[0]), &ids(&a[1]), flag(&a[2]), flag(&a[3]))?
            .into(),
        "with" => {
            let flags = [tristate(&a[3]), tristate(&a[4]), tristate(&a[5])];
            let (append, copy) = (flag(&a[6]), flag(&a[7]));
            ast.with_(id(&a[0]), id(&a[1]), id(&a[2]), flags, append, copy)?
                .into()
        }
        "set_operation" => ast
            .set_operation(kind(&a[0]), &ids(&a[1]), flag(&a[2]), flag(&a[3]))?
            .into(),
        "from" => ast.from_(id(&a[0]), id(&a[1]), flag(&a[2])).into(),
        "group_by" => ast
            .group_by(
                id(&a[0]),
                kind(&a[1]),
                &ids(&a[2]),
                flag(&a[3]),
                flag(&a[4]),
            )?
            .into(),
        "lateral" => ast
            .lateral(id(&a[0]), &ids(&a[1]), flag(&a[2]), flag(&a[3]))
            .into(),
        "window" => ast
            .window(id(&a[0]), &ids(&a[1]), flag(&a[2]), flag(&a[3]))
            .into(),
        "having" => ast
            .having(id(&a[0]), &ids(&a[1]), flag(&a[2]), flag(&a[3]))?
            .into(),
        "qualify" => ast
            .qualify(id(&a[0]), &ids(&a[1]), flag(&a[2]), flag(&a[3]))?
            .into(),
        "join" => {
            let (on, using) = (ids(&a[2]), ids(&a[3]));
            let options = JoinOptions {
                on: &on,
                using: &using,
                join_type: optional(&a[4]),
                join_alias: name(&a[5]),
            };
            ast.join(id(&a[0]), id(&a[1]), options, flag(&a[6]), flag(&a[7]))?
                .into()
        }
        "on" => ast
            .on(id(&a[0]), &ids(&a[1]), flag(&a[2]), flag(&a[3]))?
            .into(),
        "using" => ast
            .using(id(&a[0]), &ids(&a[1]), flag(&a[2]), flag(&a[3]))
            .into(),
        "distinct" => ast
            .distinct(id(&a[0]), &ids(&a[1]), flag(&a[2]), flag(&a[3]))
            .into(),
        "ctas" => ast
            .ctas(id(&a[0]), id(&a[1]), optional(&a[2]), flag(&a[3]))
            .into(),
        "lock" => ast.lock(id(&a[0]), flag(&a[1]), flag(&a[2])).into(),
        "hint" => ast.hint(id(&a[0]), &ids(&a[1]), flag(&a[2])).into(),
        "select" => ast.select(&ids(&a[0]), flag(&a[1]))?.into(),
        "select_from" => ast.select_from(id(&a[0]), flag(&a[1])).into(),
        "update" => {
            let pairs = sequence(&a[1]);
            let properties: Vec<_> = pairs
                .chunks(2)
                .map(|pair| (id(&pair[0]), convert(&pair[1])))
                .collect();
            let ctes = sequence(&a[4]);
            let ctes: Vec<_> = ctes
                .chunks(2)
                .map(|pair| (name(&pair[0]).expect("name"), id(&pair[1])))
                .collect();
            let (where_, from) = (optional(&a[2]), optional(&a[3]));
            ast.update(id(&a[0]), &properties, where_, from, &ctes, flag(&a[5]))?
                .into()
        }
        "delete" => ast
            .delete(id(&a[0]), optional(&a[1]), optional(&a[2]))?
            .into(),
        "insert" => {
            let columns = sequence(&a[2]);
            let columns: Vec<_> = columns.iter().filter_map(name).collect();
            let (overwrite, returning) = (tristate(&a[3]), optional(&a[4]));
            ast.insert(
                id(&a[0]),
                id(&a[1]),
                &columns,
                overwrite,
                returning,
                flag(&a[5]),
            )?
            .into()
        }
        "merge" => {
            let (returning, copy) = (optional(&a[4]), flag(&a[5]));
            ast.merge(
                &ids(&a[0]),
                id(&a[1]),
                id(&a[2]),
                id(&a[3]),
                returning,
                copy,
            )?
            .into()
        }
        "parse_identifier" => ast.parse_identifier(&text(&a[0]))?.into(),
        "to_table" => ast.to_table(id(&a[0]), flag(&a[1])).into(),
        "to_column" => ast.to_column(id(&a[0]), flag(&a[1])).into(),
        "select_from_subquery" => ast
            .select_from_subquery(id(&a[0]), name(&a[1]), flag(&a[2]))?
            .into(),
        "cast" => {
            let mapping = sequence(&a[2]);
            let mapping: Vec<_> = mapping
                .chunks(2)
                .map(|pair| {
                    (
                        value(pair[0].clone()).as_dtype().expect("dtype"),
                        text(&pair[1]),
                    )
                })
                .collect();
            let mapping: Vec<_> = mapping.iter().map(|(k, v)| (*k, v.as_str())).collect();
            ast.cast(id(&a[0]), &value(a[1].clone()), &mapping, flag(&a[3]))?
                .into()
        }
        "table_" => {
            let quoted = tristate(&a[3]);
            ast.table_(name(&a[0]), name(&a[1]), name(&a[2]), quoted, name(&a[4]))?
                .into()
        }
        "values" => {
            let values = sequence(&a[0]);
            let values: Vec<_> = values.iter().map(convert).collect();
            let columns = sequence(&a[2]);
            let columns: Vec<_> = columns.iter().filter_map(name).collect();
            ast.values(&values, name(&a[1]), &columns)?.into()
        }
        "var" => ast.var(name(&a[0]).expect("name"))?.into(),
        "rename_table" => ast.rename_table(id(&a[0]), id(&a[1])).into(),
        "rename_column" => ast
            .rename_column(id(&a[0]), id(&a[1]), id(&a[2]), tristate(&a[3]))
            .into(),
        "replace_children" => {
            let root = id(&a[0]);
            // Columns become two copies, identifiers vanish, literals become `a[1]`
            let new = id(&a[1]);
            ast.replace_children(root, |ast, child| match ast[child].kind {
                Kind::Column => {
                    let copies = [ast.copy(child), ast.copy(child)];
                    Value::from(copies.to_vec())
                }
                Kind::Identifier => Value::None,
                Kind::Literal => new.into(),
                _ => child.into(),
            });
            root.into()
        }
        "replace_tree" => {
            let new = id(&a[1]);
            let result = ast.replace_tree(
                id(&a[0]),
                |ast, node| match ast[node].kind {
                    Kind::Column => ast.copy(new).into(),
                    _ => node.into(),
                },
                |_| false,
            );
            Out::Value(result)
        }
        "column_table_names" => {
            let mut names = ast.column_table_names(id(&a[0]), &text(&a[1]));
            names.sort_unstable();
            Out::Text(strings(names))
        }
        "table_name" => string(&ast.table_name(id(&a[0]), flag(&a[1]), |ast, part| {
            format!("<{}>", ast.name(part))
        })?),
        "replace_placeholders" => {
            let args = sequence(&a[1]);
            let args: Vec<_> = args.iter().map(convert).collect();
            let pairs = sequence(&a[2]);
            let keys: Vec<_> = pairs.iter().step_by(2).map(text).collect();
            let kwargs: Vec<_> = keys
                .iter()
                .zip(pairs.iter().skip(1).step_by(2))
                .map(|(key, value)| (key.as_str(), convert(value)))
                .collect();
            Out::Value(ast.replace_placeholders(id(&a[0]), &args, &kwargs))
        }
        "case" => ast.case(optional(&a[0]), flag(&a[1])).into(),
        "array" => ast.array(kind(&a[0]), &ids(&a[1]), flag(&a[2])).into(),
        "unwrap_text_casts" => ast.unwrap_text_casts(id(&a[0])).into(),
        "convert" => ast.convert(&convert(&a[0]), flag(&a[1])).into(),
        "literal_number" => ast.literal_number(&text(&a[0])).into(),
        "to_py" => match ast.to_py(id(&a[0]))? {
            PyScalar::None => plain(Value::None),
            PyScalar::Bool(value) => plain(value),
            PyScalar::Int(value) => Out::Text(format!("i{value}")),
            PyScalar::Decimal(value) => Out::Text(format!("n{}", escape(&value))),
            PyScalar::Str(value) => string(&value),
        },
        "to_identifier" => {
            let quoted = tristate(&a[1]);
            match name(&a[0]) {
                Some(name) => ast.to_identifier(name, quoted, flag(&a[2]))?.into(),
                None => plain(Value::None),
            }
        }
        "and" => ast.and_(&ids(&a[0]), flag(&a[1]), flag(&a[2]))?.into(),
        "or" => ast.or_(&ids(&a[0]), flag(&a[1]), flag(&a[2]))?.into(),
        "xor" => ast.xor(&ids(&a[0]), flag(&a[1]), flag(&a[2]))?.into(),
        "not" => ast.not_(id(&a[0]), flag(&a[1])).into(),
        "paren" => ast.paren(id(&a[0]), flag(&a[1])).into(),
        "alias" => {
            let table = match &a[2] {
                In::Value(Value::Bool(false)) => None,
                In::Value(Value::Bool(true)) => Some(Vec::new()),
                columns => Some(sequence(columns)).filter(|c| !c.is_empty()),
            };
            let table: Option<Vec<_>> = table.as_ref().map(|t| t.iter().filter_map(name).collect());
            let (quoted, copy) = (tristate(&a[3]), flag(&a[4]));
            ast.alias_(id(&a[0]), name(&a[1]), table.as_deref(), quoted, copy)?
                .into()
        }
        "column" => {
            let qualifiers = [name(&a[1]), name(&a[2]), name(&a[3])];
            let fields = sequence(&a[4]);
            let fields: Vec<_> = fields.iter().filter_map(name).collect();
            let col = name(&a[0]).expect("name");
            ast.column(col, qualifiers, &fields, tristate(&a[5]), flag(&a[6]))?
                .into()
        }
        "dot_build" => ast.dot_build(&ids(&a[0]))?.into(),
        "parts" => nodes(&ast.parts(id(&a[0]))?),
        "to_dot" => ast.to_dot(id(&a[0]), flag(&a[1]))?.into(),
        "index_offset" => Out::Value(ast.index_offset(id(&a[0]))),
        "binop" => ast
            .binop(id(&a[0]), kind(&a[1]), &convert(&a[2]), flag(&a[3]))
            .into(),
        "is" => ast.is_(id(&a[0]), &convert(&a[1])).into(),
        "div" => ast
            .div(id(&a[0]), &convert(&a[1]), flag(&a[2]), flag(&a[3]))
            .into(),
        "asc" => ast.asc(id(&a[0]), flag(&a[1])).into(),
        "desc" => ast.desc(id(&a[0]), flag(&a[1])).into(),
        "neg" => ast.neg(id(&a[0])).into(),
        "getitem" => {
            let others = sequence(&a[1]);
            let others: Vec<_> = others.iter().map(convert).collect();
            ast.getitem(id(&a[0]), &others).into()
        }
        "isin" => {
            let expressions = sequence(&a[1]);
            let expressions: Vec<_> = expressions.iter().map(convert).collect();
            let (query, copy) = (optional(&a[2]), flag(&a[4]));
            ast.isin(id(&a[0]), &expressions, query, &ids(&a[3]), copy)?
                .into()
        }
        "between" => ast
            .between(
                id(&a[0]),
                &convert(&a[1]),
                &convert(&a[2]),
                flag(&a[3]),
                tristate(&a[4]),
            )
            .into(),
        "returning" => ast.returning(id(&a[0]), id(&a[1]), flag(&a[2])).into(),
        "update_table" => ast.update_table(id(&a[0]), id(&a[1]), flag(&a[2])).into(),
        "set" => ast
            .set_(id(&a[0]), &ids(&a[1]), flag(&a[2]), flag(&a[3]))
            .into(),
        "when" => ast
            .when(id(&a[0]), id(&a[1]), id(&a[2]), flag(&a[3]))
            .into(),
        "else" => ast.else_(id(&a[0]), id(&a[1]), flag(&a[2])).into(),
        "cast_is_type" => {
            let dtypes: Vec<_> = sequence(&a[1]).into_iter().map(value).collect();
            plain(ast.cast_is_type(id(&a[0]), &dtypes)?)
        }
        "data_type_is_type" => {
            let dtypes: Vec<_> = sequence(&a[1]).into_iter().map(value).collect();
            plain(ast.data_type_is_type(id(&a[0]), &dtypes, false)?)
        }
        "build_data_type" => ast
            .build_data_type(&value(a[0].clone()), flag(&a[1]), flag(&a[2]))?
            .into(),
        "map_items" => {
            let key = if text(&a[1]) == "keys" {
                "keys"
            } else {
                "values"
            };
            plain(ast.map_items(id(&a[0]), key)?.to_vec())
        }
        "interval" => ast.interval(id(&a[0])).into(),
        "return_type" => ast.return_type(id(&a[0]))?.into(),
        "properties_from_dict" => {
            let pairs = sequence(&a[0]);
            let keys: Vec<_> = pairs.iter().step_by(2).map(text).collect();
            let properties: Vec<_> = keys
                .iter()
                .zip(pairs.iter().skip(1).step_by(2))
                .map(|(key, value)| (key.as_str(), convert(value)))
                .collect();
            ast.properties_from_dict(&properties).into()
        }
        "constraint_kind" => plain(ast.constraint_kind(id(&a[0]))),
        "actions" => plain(ast.actions(id(&a[0])).to_vec()),
        "unit" => plain(ast.unit(id(&a[0]))),
        "to" => plain(ast.to(id(&a[0]))),
        other => panic!("unknown op {other}"),
    })
}

/// `op \t arg \t ...` to `result | arg after the op | ...`, or `ERR` where Python raises.
pub fn replay(line: &str) -> String {
    let mut ast = Ast::new();
    let mut fields = line.split('\t');
    let op = fields.next().unwrap_or("");
    let args: Vec<In> = fields
        .map(|field| decode(&mut ast, &mut field.split(' ').peekable()))
        .collect();
    let result = match run(&mut ast, op, &args) {
        Ok(Out::Value(value)) => dump(&ast, &value, None),
        Ok(Out::Text(text)) => text,
        Err(_) => return "ERR".to_owned(),
    };
    let after = args.iter().filter_map(|arg| match arg {
        In::Value(value @ Value::Node(_)) => Some(dump(&ast, value, None)),
        _ => None,
    });
    std::iter::once(result)
        .chain(after)
        .collect::<Vec<_>>()
        .join("|")
}
