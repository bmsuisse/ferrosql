//! Replays the tree edits recorded from Python sqlglot by `tools/gen_ast_cases.py`.
//!
//! Lines are tab separated. `case` starts a new arena; nodes are numbered in creation order.
//! Values: `~` None, `T`/`F`, `i<int>`, `s<text>`, `d<DType value>`, `n<number>` (`n?` for a node
//! made inside an operation), `[ ... ]` list. `obs` and `eq` lines end with what Python returned.

use std::collections::{BTreeSet, HashMap};

use ferrosql_core::ast::{Ast, DType, FUNCTION_BY_NAME, KIND_INFO, Kind, NodeId, Value, Walk};

const OPS: [&str; 15] = [
    "append",
    "comments",
    "copy",
    "copy_pos",
    "eq",
    "func",
    "meta",
    "new",
    "obs",
    "pos",
    "replace",
    "set",
    "set_at",
    "transform",
    "type",
];

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next().unwrap() {
                't' => '\t',
                'n' => '\n',
                'r' => '\r',
                other => other,
            },
            c => c,
        });
    }
    out
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

/// The generated tables hold every arg key of the recorded cases, except `unabbreviate`.
fn arg_key(key: &str) -> &'static str {
    let mut keys = KIND_INFO.iter().flat_map(|info| info.arg_types);
    let found = keys.find(|(k, _)| *k == key).map(|(k, _)| *k);
    found.unwrap_or_else(|| {
        assert_eq!(key, "unabbreviate");
        "unabbreviate"
    })
}

#[derive(Default)]
struct Replay {
    ast: Ast,
    nodes: Vec<NodeId>,
    numbers: HashMap<NodeId, usize>,
}

impl Replay {
    fn register(&mut self, id: NodeId) {
        self.numbers.insert(id, self.nodes.len());
        self.nodes.push(id);
    }

    fn node(&self, token: &str) -> NodeId {
        self.nodes[token.parse::<usize>().unwrap()]
    }

    fn value<'a>(&self, tokens: &mut impl Iterator<Item = &'a str>) -> Option<Value> {
        let token = tokens.next()?;
        let (tag, rest) = token.split_at(1);
        Some(match tag {
            "~" => Value::None,
            "T" => true.into(),
            "F" => false.into(),
            "i" => rest.parse::<i64>().unwrap().into(),
            "s" => unescape(rest).into(),
            "d" => DType::from_value(rest).unwrap().into(),
            "n" => self.node(rest).into(),
            "[" => Value::List(std::iter::from_fn(|| self.value(tokens)).collect()),
            "]" => return None,
            tag => panic!("unknown tag {tag}"),
        })
    }

    fn tokens(&self, value: &Value) -> String {
        match value {
            Value::None => "~".to_owned(),
            Value::Bool(value) => if *value { "T" } else { "F" }.to_owned(),
            Value::Int(value) => format!("i{value}"),
            Value::BigInt(value) => format!("i{value}"),
            Value::Str(value) => format!("s{}", escape(value)),
            // Only the Python bindings make these
            Value::Host(host) => format!("h{}", escape(&host.text)),
            Value::DType(value) => format!("d{}", value.value()),
            Value::Node(id) => match self.numbers.get(id) {
                Some(number) => format!("n{number}"),
                None => "n?".to_owned(),
            },
            Value::List(values) | Value::Tuple(values) => {
                let items = values.iter().map(|value| self.tokens(value) + "\t");
                format!("[\t{}]", items.collect::<String>())
            }
        }
    }

    fn observe(&self, id: NodeId, field: &str) -> Value {
        let ast = &self.ast;
        match field {
            "repr" => ast.repr(id).into(),
            "name" => ast.name(id).into(),
            "output_name" => ast.output_name(id).into(),
            "alias" => ast.alias(id).into(),
            "alias_or_name" => ast.alias_or_name(id).into(),
            "columns" => ast.alias_column_names(id).into(),
            "is_star" => ast.is_star(id).into(),
            "is_string" => ast.is_string(id).into(),
            "is_number" => ast.is_number(id).into(),
            "is_int" => ast.is_int(id).into(),
            "is_leaf" => ast.is_leaf(id).into(),
            "is_type" => ast.is_type(id, &[DType::INT, DType::USERDEFINED]).into(),
            "depth" => (ast.depth(id) as i64).into(),
            "root" => ast.root(id).into(),
            "same_parent" => ast.same_parent(id).into(),
            "parent_select" => ast.parent_select(id).into(),
            "links" => Value::List(vec![
                ast[id].parent.into(),
                ast[id].arg_key.as_deref().into(),
                ast[id].index.map(|index| index as i64).into(),
            ]),
            "bfs" => ast.bfs(id).collect::<Vec<_>>().into(),
            "dfs" => ast.dfs(id).collect::<Vec<_>>().into(),
            "find_all" => ast
                .find_all(id, &[Kind::Condition, Kind::Identifier], true)
                .collect::<Vec<_>>()
                .into(),
            "flatten" => ast.flatten(id, true).collect::<Vec<_>>().into(),
            "flatten_raw" => ast.flatten(id, false).collect::<Vec<_>>().into(),
            "unnest" => ast.unnest(id).into(),
            "unalias" => ast.unalias(id).into(),
            "operands" => ast.unnest_operands(id).into(),
            "errors" | "errors9" => {
                let mut errors = ast.error_messages(id, (field == "errors9").then_some(9));
                errors.sort();
                errors.into()
            }
            "meta" => Value::List(
                ast[id]
                    .meta
                    .iter()
                    .flat_map(|(key, value)| [key.into(), value.clone()])
                    .collect(),
            ),
            field => panic!("unknown field {field}"),
        }
    }

    /// Runs one line; returns `(expected, actual)` for lines that check something.
    fn run(&mut self, line: &str) -> Option<(String, String)> {
        let (op, rest) = line.split_once('\t').unwrap();
        assert!(OPS.contains(&op), "unknown op {op}");
        let mut tokens = rest.split('\t');
        let first = tokens.next().unwrap();
        match op {
            "new" => {
                let mut args = Vec::new();
                while let Some(key) = tokens.next() {
                    args.push((arg_key(key), self.value(&mut tokens).unwrap()));
                }
                let id = self.ast.create(Kind::from_name(first).unwrap(), args);
                self.register(id);
                return None;
            }
            "func" => {
                let args = self.value(&mut tokens).unwrap().items().to_vec();
                let kind = Kind::from_name(first).unwrap();
                let id = self.ast.from_arg_list(kind, args);
                self.register(id);
                return None;
            }
            _ => {}
        }
        let id = self.node(first);
        match op {
            "set" | "append" => {
                let key = arg_key(tokens.next().unwrap());
                let value = self.value(&mut tokens).unwrap();
                if op == "set" {
                    self.ast.set(id, key, value);
                } else {
                    self.ast.append(id, key, value);
                }
            }
            "set_at" => {
                let key = arg_key(tokens.next().unwrap());
                let index = tokens.next().unwrap().parse().unwrap();
                let overwrite = tokens.next() == Some("T");
                let value = self.value(&mut tokens).unwrap();
                self.ast.set_at(id, key, value, index, overwrite);
            }
            "replace" => {
                let value = self.value(&mut tokens).unwrap();
                self.ast.replace(id, value);
            }
            "copy" => {
                let copy = self.ast.copy(id);
                for id in self.ast.dfs(copy).collect::<Vec<_>>() {
                    self.register(id);
                }
            }
            "comments" => {
                let prepend = tokens.next() == Some("T");
                let comments = self.value(&mut tokens).unwrap();
                let comments: Vec<_> = comments
                    .items()
                    .iter()
                    .map(|comment| comment.as_str().unwrap().to_owned())
                    .collect();
                self.ast.add_comments(id, &comments, prepend);
            }
            "pos" => {
                let positions = self.value(&mut tokens).unwrap();
                let positions = std::array::from_fn(|i| positions.items()[i].as_int());
                self.ast.update_positions(id, positions);
            }
            "copy_pos" => {
                let other = self.node(tokens.next().unwrap());
                self.ast.copy_positions(id, other);
            }
            "type" => self.ast[id].dtype = self.value(&mut tokens).unwrap().as_node(),
            "transform" => {
                let mode = tokens.next().unwrap();
                self.ast
                    .transform(id, |ast, node| transform(ast, node, mode));
            }
            "eq" => {
                let other = self.node(tokens.next().unwrap());
                let equal = self.ast.eq(id, other);
                let expected = tokens.next().unwrap().to_owned();
                return Some((expected, self.tokens(&equal.into())));
            }
            _ => {
                let field = tokens.next().unwrap();
                let expected = tokens.collect::<Vec<_>>().join("\t");
                return Some((expected, self.tokens(&self.observe(id, field))));
            }
        }
        None
    }
}

/// The recorder's `TRANSFORMS`.
fn transform(ast: &mut Ast, node: NodeId, mode: &str) -> Value {
    let is_column = ast.is(node, Kind::Column);
    match mode {
        "0" if is_column => {
            let args = [("this", "1".into()), ("is_string", false.into())];
            ast.create(Kind::Literal, args).into()
        }
        "1" if ast.is(node, Kind::Literal) => Value::None,
        "2" if is_column => ast.create(Kind::Paren, [("this", node.into())]).into(),
        "3" if ast.is(node, Kind::Identifier) => {
            ast.set(node, "this", "z");
            node.into()
        }
        "4" if is_column => {
            let vars = ["u", "v"].map(|name| ast.create(Kind::Var, [("this", name.into())]));
            vars.to_vec().into()
        }
        _ => node.into(),
    }
}

#[test]
fn matches_python() {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/ast_cases.tsv");
    let path = std::env::var("FERROSQL_AST_CASES").unwrap_or_else(|_| default.to_owned());
    let text = std::fs::read_to_string(path).unwrap();
    let mut replay = Replay::default();
    let mut checks = 0;
    let mut failures = Vec::new();
    for (number, line) in text.split_terminator('\n').enumerate() {
        if line == "case" {
            replay = Replay::default();
        } else if let Some((expected, actual)) = replay.run(line) {
            checks += 1;
            if expected != actual {
                failures.push(format!("line {}: {line}\n  actual: {actual}", number + 1));
            }
        }
    }
    assert!(checks > 0);
    let shown = failures.iter().take(10).cloned().collect::<Vec<_>>();
    assert!(
        failures.is_empty(),
        "{} of {checks} checks differ\n{}",
        failures.len(),
        shown.join("\n")
    );
}

/// Fails when a regenerated table brings an override that `name`, `output_name`, `alias_or_name`
/// or `is_star` does not dispatch on yet.
#[test]
fn property_overrides_are_known() {
    let owners = |owner: fn(&ferrosql_core::ast::KindInfo) -> Kind| {
        let owners: BTreeSet<_> = KIND_INFO
            .iter()
            .map(|info| owner(info).info().name)
            .collect();
        owners.into_iter().collect::<Vec<_>>().join(" ")
    };
    assert_eq!(
        owners(|info| info.name_owner),
        "Anonymous Cast DataTypeParam Dot DynamicIdentifier Execute Expr Expression FormatPhrase \
         From Null Ordered Placeholder Star Table TeradataConversion TeradataTitle"
    );
    assert_eq!(
        owners(|info| info.output_name_owner),
        "Agg Alias Bracket Cast Column Dot Expr Expression FormatPhrase Identifier JSONExtract \
         JSONExtractScalar JSONPath Literal Paren Star Subquery TableColumn TeradataConversion \
         TeradataTitle"
    );
    assert_eq!(
        owners(|info| info.alias_or_name_owner),
        "Expr Expression From Join"
    );
    assert_eq!(
        owners(|info| info.is_star_owner),
        "Dot Expr Expression Select SetOperation Subquery"
    );
}

#[test]
fn kind_tables() {
    for (index, info) in KIND_INFO.iter().enumerate() {
        assert_eq!(info.kind as usize, index);
        assert_eq!(Kind::from_name(info.name), Some(info.kind));
    }
    for (name, kind) in FUNCTION_BY_NAME {
        assert_eq!(Kind::from_function_name(name), Some(kind));
        assert!(kind.info().sql_names.contains(&name));
    }
    assert_eq!(Kind::from_name("Nope"), None);
    assert!(Kind::And.is_subclass(Kind::Func) && !Kind::Func.is_subclass(Kind::And));
    assert_eq!(DType::from_value("USER-DEFINED"), Some(DType::USERDEFINED));
    assert_eq!(DType::TIMESTAMPS.name(), "TIMESTAMP_S");
}

/// A loop may edit the tree between steps, as sqlglot does inside `for node in x.find_all(...)`.
#[test]
fn walk_sees_edits() {
    let mut ast = Ast::new();
    let inner = ast.create(Kind::Var, [("this", "a".into())]);
    let root = ast.create(Kind::Paren, [("this", inner.into())]);
    let mut walk = Walk::new(root, true);
    assert_eq!(walk.next(&ast), Some(root));
    let other = ast.create(Kind::Var, [("this", "b".into())]);
    ast.replace(inner, other);
    assert_eq!(walk.next(&ast), Some(other));
    assert_eq!(walk.next(&ast), None);
    assert_eq!((ast[inner].parent, ast[other].parent), (None, Some(root)));
}

/// Tree depth must not be bounded by the thread's stack (`test_hash_large_ast` in sqlglot).
#[test]
fn deep_trees() {
    let mut ast = Ast::new();
    let leaf = ast.create(Kind::Var, [("this", "a".into())]);
    let mut root = leaf;
    for _ in 0..200_000 {
        root = ast.create(Kind::Paren, [("this", root.into())]);
    }
    let copy = ast.copy(root);
    assert!(ast.eq(root, copy));
    assert_eq!(ast.dfs(copy).count(), 200_001);
    assert_eq!((ast.unnest(root), ast.root(leaf)), (leaf, root));
}

/// Keys read from data are freed with their tree; only declared names are borrowed for ever.
#[test]
fn undeclared_arg_keys_are_owned() {
    use std::borrow::Cow;
    assert!(matches!(
        ferrosql_core::ast::arg_key("this"),
        Cow::Borrowed("this")
    ));
    assert!(matches!(ferrosql_core::ast::arg_key("nope"), Cow::Owned(_)));
}
