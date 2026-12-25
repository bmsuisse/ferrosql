//! The `execute` op: runs recorded query cases and compares their rows.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;

use ferrosql_core::errors::SqlglotError;
use ferrosql_core::executor::{
    Data, ExecuteError, ExecuteOptions, PyErrorKind, Table, Temporal, Value, execute,
};
use ferrosql_core::optimizer::schema::Mapping;
use serde_json::{Value as Json, json};

use crate::{Case, Outcome};

pub fn run(case: &Case) -> Outcome {
    let Some(sql) = case.input.as_str() else {
        return Outcome::NotImplemented;
    };
    let Some(options) = options(case) else {
        return Outcome::NotImplemented;
    };
    let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| execute(sql, options)));
    match got {
        Ok(Ok(table)) => check(case, sql, &table),
        Ok(Err(ExecuteError::Sqlglot(SqlglotError::NotPorted(place)))) => Outcome::NotPorted(place),
        Ok(Err(error)) => {
            let (name, cause) = error_names(&error);
            let same = case.expect["error"] == name
                && (case.expect["cause"].is_null() || case.expect["cause"] == cause);
            match same {
                true => Outcome::Pass,
                false => Outcome::Fail(format!("{name}({cause}): {error}")),
            }
        }
        Err(_) => Outcome::Fail("panic".to_owned()),
    }
}

fn error_names(error: &ExecuteError) -> (&'static str, &'static str) {
    match error {
        ExecuteError::Step(step) => (
            "ExecuteError",
            match step.cause.kind {
                PyErrorKind::Attribute => "AttributeError",
                PyErrorKind::Execute => "ExecuteError",
                PyErrorKind::Index => "IndexError",
                PyErrorKind::Key => "KeyError",
                PyErrorKind::Name => "NameError",
                PyErrorKind::NotImplemented => "NotImplementedError",
                PyErrorKind::Overflow => "OverflowError",
                PyErrorKind::Syntax => "SyntaxError",
                PyErrorKind::Type => "TypeError",
                PyErrorKind::Value => "ValueError",
                PyErrorKind::ZeroDivision => "ZeroDivisionError",
            },
        ),
        ExecuteError::Sqlglot(error) => (
            match error {
                SqlglotError::Optimize(_) => "OptimizeError",
                SqlglotError::Parse(_) => "ParseError",
                SqlglotError::Token(_) => "TokenError",
                SqlglotError::Schema(_) => "SchemaError",
                SqlglotError::Execute(_) => "ExecuteError",
                _ => "ValueError",
            },
            "",
        ),
        _ => ("ExecuteError", ""),
    }
}

fn check(case: &Case, sql: &str, table: &Table) -> Outcome {
    let rows: Vec<Json> = table
        .rows()
        .iter()
        .map(|row| row.iter().map(encode).collect())
        .collect();
    let columns = json!(table.columns());
    let Some(want) = case.expect["rows"].as_array() else {
        return Outcome::Fail(format!("{columns} {}", Json::Array(rows)));
    };
    let mut matches = same_rows(&rows, want);
    // Set iteration order varies per process, so UNION rows may come back reordered.
    if !matches && sql.contains("UNION") && !sql.contains("ORDER") {
        let sorted = |rows: &[Json]| {
            let mut rows = rows.to_vec();
            rows.sort_by_key(Json::to_string);
            rows
        };
        matches = same_rows(&sorted(&rows), &sorted(want));
    }
    match matches && columns == case.expect["columns"] {
        true => Outcome::Pass,
        false => {
            let mut got = format!("{columns} {}", Json::Array(rows));
            got.truncate(400);
            Outcome::Fail(got)
        }
    }
}

fn same_rows(got: &[Json], want: &[Json]) -> bool {
    got.len() == want.len() && got.iter().zip(want).all(|(a, b)| same(a, b))
}

/// Equal JSON, but for the last digits of a float.
fn same(got: &Json, want: &Json) -> bool {
    match (got, want) {
        (Json::Number(a), Json::Number(b)) if a.is_f64() && b.is_f64() => {
            let (a, b) = (a.as_f64().unwrap_or(0.0), b.as_f64().unwrap_or(0.0));
            a == b || (a - b).abs() <= 1e-15 * a.abs().max(b.abs())
        }
        (Json::Array(a), Json::Array(b)) => same_rows(a, b),
        (Json::Object(a), Json::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same(v, w)))
        }
        _ => got == want,
    }
}

fn encode(value: &Value) -> Json {
    match value {
        Value::None => Json::Null,
        Value::Bool(b) => json!(b),
        Value::Int(i) => match i64::try_from(*i) {
            Ok(i) => json!(i),
            // as serde reads the recorded digits
            Err(_) => json!(*i as f64),
        },
        Value::Float(f) if f.is_finite() => json!(f),
        Value::Float(_) => json!({"$float": value.to_string()}),
        Value::Str(s) => json!(&**s),
        Value::Temporal(t) if t.is_datetime() => json!({"$datetime": value.to_string()}),
        Value::Temporal(_) => json!({"$date": value.to_string()}),
        Value::Time(_) => json!({"$time": value.to_string()}),
        Value::Delta(micros) => json!({"$delta": i64::try_from(*micros).unwrap_or(i64::MAX)}),
        Value::List(items) => items.iter().map(encode).collect(),
        Value::Tuple(items) => json!({"$tuple": items.iter().map(encode).collect::<Vec<_>>()}),
        Value::Dict(entries) => {
            let entries: Vec<_> = entries
                .iter()
                .map(|(k, v)| json!([encode(k), encode(v)]))
                .collect();
            json!({"$dict": entries})
        }
        other => json!({"$other": other.to_string()}),
    }
}

fn decode(value: &Json) -> Option<Value> {
    Some(match value {
        Json::Null => Value::None,
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i.into()),
            None => Value::Float(n.as_f64()?),
        },
        Json::String(s) => Value::from(s.as_str()),
        Json::Array(items) => Value::List(decode_all(items)?),
        Json::Object(object) => {
            let (tag, inner) = object.iter().next()?;
            match tag.as_str() {
                "$float" => Value::Float(inner.as_str()?.parse().ok()?),
                "$tuple" => Value::Tuple(decode_all(inner.as_array()?)?),
                "$date" => Value::Temporal(Temporal::parse(inner.as_str()?)?.date()),
                "$datetime" => Value::Temporal(Temporal::parse(inner.as_str()?)?),
                "$dict" => {
                    let entries = inner.as_array()?.iter();
                    let entries: Option<Vec<_>> = entries
                        .map(|e| Some((decode(&e[0])?, decode(&e[1])?)))
                        .collect();
                    Value::Dict(entries?.into())
                }
                _ => return None,
            }
        }
    })
}

fn decode_all(items: &[Json]) -> Option<Rc<[Value]>> {
    items
        .iter()
        .map(decode)
        .collect::<Option<Vec<_>>>()
        .map(Into::into)
}

fn tables(encoded: &Json) -> Option<Vec<(String, Data)>> {
    let entries = encoded.as_array()?.iter();
    entries
        .map(|entry| {
            let name = entry[0].as_str()?.to_owned();
            let data = &entry[1];
            let data = if let Some(inner) = data.get("$map") {
                Data::Nested(tables(inner)?)
            } else if let Some(table) = data.get("$table") {
                let columns = table["columns"].as_array()?.iter();
                let columns: Option<Vec<_>> = columns.map(Json::as_str).collect();
                let rows = table["rows"].as_array()?.iter();
                let rows: Option<Vec<_>> = rows
                    .map(|row| {
                        row.as_array()?
                            .iter()
                            .map(decode)
                            .collect::<Option<Vec<_>>>()
                    })
                    .collect();
                Data::Table(Table::with_rows(columns?, rows?).ok()?)
            } else {
                let records = data["$records"].as_array()?.iter();
                let records: Option<Vec<_>> = records
                    .map(|row| {
                        let cells = row.as_array()?.iter();
                        cells
                            .map(|c| Some((c[0].as_str()?.to_owned(), decode(&c[1])?)))
                            .collect::<Option<Vec<_>>>()
                    })
                    .collect();
                Data::Records(records?)
            };
            Some((name, data))
        })
        .collect()
}

fn schema(encoded: &Json) -> Option<Vec<(String, Mapping)>> {
    let entries = encoded.as_array()?.iter();
    entries
        .map(|entry| {
            let name = entry[0].as_str()?.to_owned();
            let value = match entry[1].as_str() {
                Some(dtype) => Mapping::from(dtype),
                None => Mapping::Dict(schema(&entry[1])?),
            };
            Some((name, value))
        })
        .collect()
}

/// The TPC tables, which many cases share. Read once per thread's process.
fn shared(kind: &str) -> Option<&'static HashMap<String, Json>> {
    static SHARED: [OnceLock<HashMap<String, Json>>; 2] = [OnceLock::new(), OnceLock::new()];
    let slot = &SHARED[usize::from(kind == "tpcds")];
    let path = format!(
        "{}/../../tests/conformance/executor_{kind}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    Some(slot.get_or_init(|| {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let entries: Vec<(String, Json)> = serde_json::from_str(&text).unwrap_or_default();
        entries.into_iter().collect()
    }))
}

fn options(case: &Case) -> Option<ExecuteOptions> {
    let opts = &case.opts;
    let mut options = ExecuteOptions::default();
    options.dialect = case.read.clone().unwrap_or_default();
    if let Some(encoded) = opts.get("schema") {
        options.schema = schema(encoded)?;
    }
    if let Some(encoded) = opts.get("tables") {
        options.tables = tables(encoded)?;
    }
    if let Some(kind) = opts["shared"].as_str() {
        let all = shared(kind)?;
        let used = opts["used"].as_array()?.iter();
        let used: Option<Vec<_>> = used
            .map(|name| {
                let name = name.as_str()?;
                Some(json!([name, all.get(name)?]))
            })
            .collect();
        options.tables = tables(&Json::Array(used?))?;
    }
    if let Some(now) = opts["now"].as_str() {
        let now = Temporal::parse(now)?;
        for name in [
            "CURRENTDATETIME",
            "CURRENTTIMESTAMP",
            "CURRENTTIME",
            "CURRENTDATE",
        ] {
            let value = Value::Temporal(if name == "CURRENTDATE" {
                now.date()
            } else {
                now
            });
            options.functions.push((
                name.to_owned(),
                Rc::new(move |_: &[Value]| Ok(value.clone())),
            ));
        }
    }
    Some(options)
}
