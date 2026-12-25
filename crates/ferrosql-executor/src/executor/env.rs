//! `sqlglot/executor/env.py`: the values of a running query and the functions on them.
//!
//! Python compiles SQL to Python code, so a value behaves like the Python object it was there:
//! comparisons, arithmetic, `str()` and the errors are Python's.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use crate::ast::DType;
use crate::helper::iso_datetime;
pub use crate::optimizer::py_values::{Clock, Temporal};

const DAY: i128 = 86_400_000_000;

/// A Python value.
#[derive(Debug, Clone, Default)]
pub enum Value {
    #[default]
    None,
    Bool(bool),
    Int(i128),
    Float(f64),
    /// `complex`, as a negative number to a fractional power is.
    Complex(f64, f64),
    Str(Rc<str>),
    /// `date`, or `datetime` when it has a clock.
    Temporal(Temporal),
    /// `datetime.time`.
    Time(Clock),
    /// `timedelta` in microseconds.
    Delta(i128),
    List(Rc<[Value]>),
    Tuple(Rc<[Value]>),
    /// A `set`, in the order CPython iterates it.
    Set(Rc<[Value]>),
    Dict(Rc<[(Value, Value)]>),
    /// `reverse_key(value)`, which inverts the order of a sort key.
    Reverse(Rc<Value>),
    DType(DType),
}

/// The Python exception that a query raised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyError {
    pub kind: PyErrorKind,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PyErrorKind {
    Attribute,
    Execute,
    Index,
    Key,
    Name,
    NotImplemented,
    Overflow,
    Syntax,
    Type,
    Value,
    ZeroDivision,
}

pub type Result<T = Value, E = PyError> = std::result::Result<T, E>;

impl fmt::Display for PyError {
    #[recursive::recursive]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PyError {}

pub(crate) fn error(kind: PyErrorKind, message: impl Into<String>) -> PyError {
    PyError {
        kind,
        message: message.into(),
    }
}

fn type_error(message: impl Into<String>) -> PyError {
    error(PyErrorKind::Type, message)
}

fn value_error(message: impl Into<String>) -> PyError {
    error(PyErrorKind::Value, message)
}

fn overflow() -> PyError {
    error(PyErrorKind::Overflow, "integer overflow")
}

/// A `timedelta`, which holds no more than 999999999 days either way.
fn delta(micros: i128) -> Result {
    match micros.div_euclid(DAY).unsigned_abs() {
        0..=999_999_999 => Ok(Value::Delta(micros)),
        _ => Err(error(PyErrorKind::Overflow, "timedelta out of range")),
    }
}

fn zero_division() -> PyError {
    error(PyErrorKind::ZeroDivision, "division by zero")
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Value::Bool(value)
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Value::Int(value.into())
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Value::Float(value)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Value::Str(value.into())
    }
}

impl From<String> for Value {
    fn from(value: String) -> Self {
        Value::Str(value.into())
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(value: Option<T>) -> Self {
        value.map_or(Value::None, Into::into)
    }
}

/// `a == b`.
impl PartialEq for Value {
    #[recursive::recursive]
    fn eq(&self, other: &Self) -> bool {
        use Value::*;
        match (self, other) {
            (None, None) => true,
            (Bool(_) | Int(_), Bool(_) | Int(_)) => self.int() == other.int(),
            (Bool(_) | Int(_) | Float(_), Bool(_) | Int(_) | Float(_)) => {
                self.float() == other.float()
            }
            (Complex(a, b), Complex(c, d)) => (a, b) == (c, d),
            (Complex(re, im), x) | (x, Complex(re, im)) => *im == 0.0 && x.float() == Some(*re),
            (Str(a), Str(b)) => a == b,
            (Temporal(a), Temporal(b)) => {
                a.is_datetime() == b.is_datetime() && a.is_aware() == b.is_aware() && a == b
            }
            (Time(a), Time(b)) => (a.micros, a.offset) == (b.micros, b.offset),
            (Delta(a), Delta(b)) => a == b,
            (List(a), List(b)) | (Tuple(a), Tuple(b)) => a == b,
            (Set(a), Set(b)) => a.len() == b.len() && a.iter().all(|item| b.contains(item)),
            (Dict(a), Dict(b)) => a.len() == b.len() && a.iter().all(|entry| b.contains(entry)),
            (Reverse(a), Reverse(b)) => a == b,
            (DType(a), DType(b)) => a == b,
            _ => false,
        }
    }
}

impl Value {
    /// The value as an `int`, for `bool` and `int`.
    pub(crate) fn int(&self) -> Option<i128> {
        match self {
            Value::Bool(value) => Some(i128::from(*value)),
            Value::Int(value) => Some(*value),
            _ => None,
        }
    }

    /// The value as a number.
    pub(crate) fn float(&self) -> Option<f64> {
        match self {
            Value::Float(value) => Some(*value),
            _ => self.int().map(|value| value as f64),
        }
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Value::None)
    }

    /// `bool(value)`.
    pub fn truthy(&self) -> bool {
        match self {
            Value::None => false,
            Value::Bool(value) => *value,
            Value::Int(value) => *value != 0,
            Value::Float(value) => *value != 0.0,
            Value::Complex(re, im) => *re != 0.0 || *im != 0.0,
            Value::Str(value) => !value.is_empty(),
            Value::Delta(value) => *value != 0,
            Value::List(items) | Value::Tuple(items) | Value::Set(items) => !items.is_empty(),
            Value::Dict(items) => !items.is_empty(),
            Value::Temporal(_) | Value::Time(_) | Value::Reverse(_) | Value::DType(_) => true,
        }
    }

    /// `type(value).__name__`.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::None => "NoneType",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Complex(..) => "complex",
            Value::Str(_) => "str",
            Value::Temporal(t) if t.is_datetime() => "datetime",
            Value::Temporal(_) => "date",
            Value::Time(_) => "time",
            Value::Delta(_) => "timedelta",
            Value::List(_) => "list",
            Value::Tuple(_) => "tuple",
            Value::Set(_) => "set",
            Value::Dict(_) => "dict",
            Value::Reverse(_) => "reverse_key",
            Value::DType(_) => "DType",
        }
    }

    /// The items of an iterable.
    pub(crate) fn items(&self) -> Result<Vec<Value>> {
        Ok(match self {
            Value::List(items) | Value::Tuple(items) | Value::Set(items) => items.to_vec(),
            Value::Str(text) => text.chars().map(|c| Value::from(c.to_string())).collect(),
            Value::Dict(items) => items.iter().map(|(key, _)| key.clone()).collect(),
            other => {
                return Err(type_error(format!(
                    "'{}' object is not iterable",
                    other.type_name()
                )));
            }
        })
    }

    /// `a < b`.
    pub(crate) fn lt(&self, other: &Self) -> Result<bool> {
        Ok(self.compare("<", other)? == Some(Ordering::Less))
    }

    /// How two values are ordered; `None` for NaN.
    #[recursive::recursive]
    pub(crate) fn compare(&self, op: &str, other: &Self) -> Result<Option<Ordering>> {
        use Value::*;
        Ok(match (self, other) {
            (Bool(_) | Int(_), Bool(_) | Int(_)) => Some(self.int().cmp(&other.int())),
            (Bool(_) | Int(_) | Float(_), Bool(_) | Int(_) | Float(_)) => {
                self.float().partial_cmp(&other.float())
            }
            (Str(a), Str(b)) => Some(a.cmp(b)),
            (Temporal(a), Temporal(b)) if a.is_datetime() == b.is_datetime() => {
                if a.is_aware() != b.is_aware() {
                    return Err(type_error(
                        "can't compare offset-naive and offset-aware datetimes",
                    ));
                }
                Some(a.cmp(b))
            }
            (Time(a), Time(b)) => {
                Some((a.micros - a.offset.unwrap_or(0)).cmp(&(b.micros - b.offset.unwrap_or(0))))
            }
            (Delta(a), Delta(b)) => Some(a.cmp(b)),
            (Set(a), Set(b)) => {
                let (low, high) = if a.len() <= b.len() { (a, b) } else { (b, a) };
                let inside = low.iter().all(|item| high.contains(item));
                inside.then(|| a.len().cmp(&b.len()))
            }
            (List(a), List(b)) | (Tuple(a), Tuple(b)) => {
                match a.iter().zip(b.iter()).find(|(x, y)| x != y) {
                    Some((x, y)) => x.compare(op, y)?,
                    Option::None => Some(a.len().cmp(&b.len())),
                }
            }
            (Reverse(a), Reverse(b)) => b.compare(op, a)?,
            _ => {
                return Err(type_error(format!(
                    "'{op}' not supported between instances of '{}' and '{}'",
                    self.type_name(),
                    other.type_name()
                )));
            }
        })
    }

    /// `repr(value)`.
    pub fn repr(&self) -> String {
        match self {
            Value::Str(text) => {
                let quote = match text.contains('\'') && !text.contains('"') {
                    true => '"',
                    false => '\'',
                };
                let mut out = String::from(quote);
                for c in text.chars() {
                    match c {
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '\t' => out.push_str("\\t"),
                        c if c == quote => {
                            out.push('\\');
                            out.push(c);
                        }
                        c => out.push(c),
                    }
                }
                out.push(quote);
                out
            }
            Value::Temporal(t) => {
                let (year, month, day) = t.civil();
                match t.clock {
                    None => format!("datetime.date({year}, {month}, {day})"),
                    Some(clock) => format!(
                        "datetime.datetime({year}, {month}, {day}, {})",
                        clock_repr(clock)
                    ),
                }
            }
            Value::Time(clock) => format!("datetime.time({})", clock_repr(*clock)),
            Value::Delta(micros) => delta_repr(*micros),
            Value::DType(dtype) => format!("<DType.{}: '{}'>", dtype.name(), dtype.value()),
            other => other.to_string(),
        }
    }
}

/// `repr(float)`.
fn float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf" } else { "-inf" }.to_owned();
    }
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if !(-4..16).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exponent.abs());
    }
    let text = value.to_string();
    match text.contains('.') {
        true => text,
        false => text + ".0",
    }
}

/// The arguments `repr` gives a `time`, or a `datetime` after its date.
fn clock_repr(clock: Clock) -> String {
    let (seconds, micro) = (clock.micros / 1_000_000, clock.micros % 1_000_000);
    let mut text = format!("{}, {}", seconds / 3600, seconds / 60 % 60);
    if seconds % 60 != 0 || micro != 0 {
        text += &format!(", {}", seconds % 60);
    }
    if micro != 0 {
        text += &format!(", {micro}");
    }
    match clock.offset {
        None => {}
        Some(0) => text += ", tzinfo=datetime.timezone.utc",
        Some(offset) => {
            let delta = delta_repr(offset.into());
            text += &format!(", tzinfo=datetime.timezone({delta})");
        }
    }
    text
}

fn delta_repr(micros: i128) -> String {
    let rest = micros.rem_euclid(DAY);
    let parts: Vec<String> = [
        ("days", micros.div_euclid(DAY)),
        ("seconds", rest / 1_000_000),
        ("microseconds", rest % 1_000_000),
    ]
    .into_iter()
    .filter(|&(_, value)| value != 0)
    .map(|(name, value)| format!("{name}={value}"))
    .collect();
    match parts.is_empty() {
        true => "datetime.timedelta(0)".to_owned(),
        false => format!("datetime.timedelta({})", parts.join(", ")),
    }
}

/// `repr(complex)`.
fn complex_repr(re: f64, im: f64) -> String {
    let part = |value: f64| {
        let text = float_repr(value);
        text.strip_suffix(".0").map_or(text.clone(), str::to_owned)
    };
    let (real, imaginary) = (part(re), part(im));
    if re == 0.0 && re.is_sign_positive() {
        return format!("{imaginary}j");
    }
    let plus = if imaginary.starts_with('-') { "" } else { "+" };
    format!("({real}{plus}{imaginary}j)")
}

fn clock_text(micros: i64) -> String {
    let (seconds, micro) = (micros / 1_000_000, micros % 1_000_000);
    let mut text = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    if micro != 0 {
        text += &format!(".{micro:06}");
    }
    text
}

fn joined(f: &mut fmt::Formatter<'_>, items: &[Value]) -> fmt::Result {
    for (i, item) in items.iter().enumerate() {
        let separator = if i == 0 { "" } else { ", " };
        write!(f, "{separator}{}", item.repr())?;
    }
    Ok(())
}

/// `str(value)`.
impl fmt::Display for Value {
    #[recursive::recursive]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::None => f.write_str("None"),
            Value::Bool(true) => f.write_str("True"),
            Value::Bool(false) => f.write_str("False"),
            Value::Int(value) => write!(f, "{value}"),
            Value::Float(value) => f.write_str(&float_repr(*value)),
            Value::Complex(re, im) => f.write_str(&complex_repr(*re, *im)),
            Value::Str(text) => f.write_str(text),
            Value::Temporal(value) => write!(f, "{value}"),
            Value::Time(clock) => f.write_str(&clock_text(clock.micros)),
            Value::Delta(micros) => {
                let days = micros.div_euclid(DAY);
                if days != 0 {
                    let plural = if days.abs() == 1 { "" } else { "s" };
                    write!(f, "{days} day{plural}, ")?;
                }
                let rest = clock_text(micros.rem_euclid(DAY) as i64);
                f.write_str(rest.strip_prefix('0').unwrap_or(&rest))
            }
            Value::List(items) => {
                f.write_str("[")?;
                joined(f, items)?;
                f.write_str("]")
            }
            Value::Tuple(items) => {
                f.write_str("(")?;
                joined(f, items)?;
                f.write_str(if items.len() == 1 { ",)" } else { ")" })
            }
            Value::Set(items) if items.is_empty() => f.write_str("set()"),
            Value::Set(items) => {
                f.write_str("{")?;
                joined(f, items)?;
                f.write_str("}")
            }
            Value::Dict(items) => {
                f.write_str("{")?;
                for (i, (key, value)) in items.iter().enumerate() {
                    let separator = if i == 0 { "" } else { ", " };
                    write!(f, "{separator}{}: {}", key.repr(), value.repr())?;
                }
                f.write_str("}")
            }
            Value::Reverse(value) => write!(f, "{value}"),
            Value::DType(dtype) => write!(f, "DType.{}", dtype.name()),
        }
    }
}

// Arithmetic

fn unsupported(op: &str, a: &Value, b: &Value) -> PyError {
    type_error(format!(
        "unsupported operand type(s) for {op}: '{}' and '{}'",
        a.type_name(),
        b.type_name()
    ))
}

/// `a op b` where one side is complex and the other a number.
fn complex(op: &str, a: &Value, b: &Value) -> Result {
    let parts = |value: &Value| match value {
        Value::Complex(re, im) => Some((*re, *im)),
        other => other.float().map(|re| (re, 0.0)),
    };
    let either = matches!(a, Value::Complex(..)) || matches!(b, Value::Complex(..));
    let (true, Some((a_re, a_im)), Some((b_re, b_im))) = (either, parts(a), parts(b)) else {
        return Err(unsupported(op, a, b));
    };
    Ok(match op {
        "+" => Value::Complex(a_re + b_re, a_im + b_im),
        "-" => Value::Complex(a_re - b_re, a_im - b_im),
        "*" => Value::Complex(a_re * b_re - a_im * b_im, a_re * b_im + a_im * b_re),
        // CPython's `_Py_c_quot`
        _ if b_re == 0.0 && b_im == 0.0 => return Err(zero_division()),
        _ if b_re.abs() >= b_im.abs() => {
            let ratio = b_im / b_re;
            let denom = b_re + b_im * ratio;
            Value::Complex((a_re + a_im * ratio) / denom, (a_im - a_re * ratio) / denom)
        }
        _ => {
            let ratio = b_re / b_im;
            let denom = b_re * ratio + b_im;
            Value::Complex((a_re * ratio + a_im) / denom, (a_im * ratio - a_re) / denom)
        }
    })
}

fn shift(value: Temporal, micros: i128) -> Result {
    // A date only moves by whole days
    let micros = match value.is_datetime() {
        true => micros,
        false => micros.div_euclid(DAY) * DAY,
    };
    let clock = i128::from(value.clock.map_or(0, |clock| clock.micros)) + micros;
    let days = i128::from(value.days) + clock.div_euclid(DAY);
    // 0001-01-01 and 9999-12-31
    if !(-719_162..=2_932_896).contains(&days) {
        return Err(error(PyErrorKind::Overflow, "date value out of range"));
    }
    Ok(Value::Temporal(Temporal {
        days: days as i64,
        clock: value.clock.map(|old| Clock {
            micros: clock.rem_euclid(DAY) as i64,
            ..old
        }),
    }))
}

pub(crate) fn add(a: &Value, b: &Value) -> Result {
    use Value::*;
    Ok(match (a, b) {
        (Bool(_) | Int(_), Bool(_) | Int(_)) => Int(a
            .int()
            .zip(b.int())
            .and_then(|(x, y)| x.checked_add(y))
            .ok_or_else(overflow)?),
        (Bool(_) | Int(_) | Float(_), Bool(_) | Int(_) | Float(_)) => {
            Float(a.float().unwrap_or(0.0) + b.float().unwrap_or(0.0))
        }
        (Str(x), Str(y)) => Str(format!("{x}{y}").into()),
        (List(x), List(y)) => List(x.iter().chain(y.iter()).cloned().collect()),
        (Tuple(x), Tuple(y)) => Tuple(x.iter().chain(y.iter()).cloned().collect()),
        (Temporal(t), Delta(d)) | (Delta(d), Temporal(t)) => shift(*t, *d)?,
        (Delta(x), Delta(y)) => delta(x.checked_add(*y).ok_or_else(overflow)?)?,
        _ => return complex("+", a, b),
    })
}

pub(crate) fn sub(a: &Value, b: &Value) -> Result {
    use Value::*;
    Ok(match (a, b) {
        (Bool(_) | Int(_), Bool(_) | Int(_)) => Int(a
            .int()
            .zip(b.int())
            .and_then(|(x, y)| x.checked_sub(y))
            .ok_or_else(overflow)?),
        (Bool(_) | Int(_) | Float(_), Bool(_) | Int(_) | Float(_)) => {
            Float(a.float().unwrap_or(0.0) - b.float().unwrap_or(0.0))
        }
        (Temporal(t), Delta(d)) if t.is_datetime() => shift(*t, -d)?,
        (Temporal(t), Delta(d)) => shift(*t, -(d.div_euclid(DAY) * DAY))?,
        (Temporal(x), Temporal(y))
            if x.is_datetime() == y.is_datetime() && x.is_aware() == y.is_aware() =>
        {
            let instant = |t: &crate::optimizer::py_values::Temporal| {
                i128::from(t.days) * DAY
                    + t.clock.map_or(0, |c| {
                        i128::from(c.micros) - i128::from(c.offset.unwrap_or(0))
                    })
            };
            Delta(instant(x) - instant(y))
        }
        (Delta(x), Delta(y)) => delta(x.checked_sub(*y).ok_or_else(overflow)?)?,
        (Set(x), Set(y)) => Set(x.iter().filter(|i| !y.contains(i)).cloned().collect()),
        _ => return complex("-", a, b),
    })
}

fn repeat<T: Clone>(items: &[T], times: i128) -> Result<Vec<T>> {
    let times = times.max(0) as u128;
    if times.saturating_mul(items.len() as u128) > 1 << 24 {
        return Err(overflow());
    }
    Ok((0..times).flat_map(|_| items.iter().cloned()).collect())
}

pub(crate) fn mul(a: &Value, b: &Value) -> Result {
    use Value::*;
    Ok(match (a, b) {
        (Bool(_) | Int(_), Bool(_) | Int(_)) => Int(a
            .int()
            .zip(b.int())
            .and_then(|(x, y)| x.checked_mul(y))
            .ok_or_else(overflow)?),
        (Bool(_) | Int(_) | Float(_), Bool(_) | Int(_) | Float(_)) => {
            Float(a.float().unwrap_or(0.0) * b.float().unwrap_or(0.0))
        }
        (Delta(d), Bool(_) | Int(_)) | (Bool(_) | Int(_), Delta(d)) => {
            let times = a.int().or_else(|| b.int()).unwrap_or(0);
            delta(d.checked_mul(times).ok_or_else(overflow)?)?
        }
        (Delta(d), Float(f)) | (Float(f), Delta(d)) => {
            delta((*d as f64 * f).round_ties_even() as i128)?
        }
        (Str(s), Bool(_) | Int(_)) | (Bool(_) | Int(_), Str(s)) => {
            let times = a.int().or_else(|| b.int()).unwrap_or(0);
            let chars: Vec<char> = s.chars().collect();
            Str(repeat(&chars, times)?
                .into_iter()
                .collect::<String>()
                .into())
        }
        (List(items), Bool(_) | Int(_)) | (Bool(_) | Int(_), List(items)) => {
            let times = a.int().or_else(|| b.int()).unwrap_or(0);
            List(repeat(items, times)?.into())
        }
        _ => return complex("*", a, b),
    })
}

/// `a / b`.
pub(crate) fn div(a: &Value, b: &Value) -> Result {
    if let Value::Delta(d) = a {
        return match b {
            Value::Delta(0) => Err(zero_division()),
            Value::Delta(other) => Ok(Value::Float(*d as f64 / *other as f64)),
            _ => match b.float() {
                Some(0.0) => Err(zero_division()),
                Some(f) => delta((*d as f64 / f).round_ties_even() as i128),
                None => Err(unsupported("/", a, b)),
            },
        };
    }
    match (a.float(), b.float()) {
        (Some(_), Some(0.0)) => Err(zero_division()),
        (Some(x), Some(y)) => Ok(Value::Float(x / y)),
        _ => complex("/", a, b),
    }
}

/// `a % b`, whose sign is the divisor's.
pub(crate) fn modulo(a: &Value, b: &Value) -> Result {
    if let (Some(x), Some(y)) = (a.int(), b.int()) {
        if y == 0 {
            return Err(zero_division());
        }
        let rest = x.checked_rem(y).unwrap_or(0);
        let rest = match rest != 0 && (rest < 0) != (y < 0) {
            true => rest + y,
            false => rest,
        };
        return Ok(Value::Int(rest));
    }
    match a {
        Value::Str(text) => return format_percent(text, b),
        Value::Delta(x) => {
            let Value::Delta(y) = b else {
                return Err(unsupported("%", a, b));
            };
            let rest = x.checked_rem(*y).ok_or_else(zero_division)?;
            let flip = rest != 0 && (rest < 0) != (*y < 0);
            return Ok(Value::Delta(if flip { rest + y } else { rest }));
        }
        _ => {}
    }
    match (a.float(), b.float()) {
        (Some(_), Some(0.0)) => Err(zero_division()),
        (Some(x), Some(y)) => {
            let rest = x % y;
            Ok(Value::Float(if rest == 0.0 {
                0.0_f64.copysign(y)
            } else if (rest < 0.0) != (y < 0.0) {
                rest + y
            } else {
                rest
            }))
        }
        _ => Err(unsupported("%", a, b)),
    }
}

/// `text % args`.
// ponytail: only `%%`, `%s`, `%r` and `%d`, without flags or widths; port more of CPython's formatter if asked
fn format_percent(text: &str, args: &Value) -> Result {
    let values = match args {
        Value::Tuple(items) => items.to_vec(),
        other => vec![other.clone()],
    };
    // A list or dict is a mapping, of which nothing need be used
    let mapping = matches!(args, Value::List(_) | Value::Dict(_));
    let mut values = values.iter();
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let Some(directive) = chars.next() else {
            return Err(value_error("incomplete format"));
        };
        if directive == '%' {
            out.push('%');
            continue;
        }
        if !matches!(directive, 's' | 'r' | 'd') {
            return Err(value_error("unsupported format character"));
        }
        let value = values
            .next()
            .ok_or_else(|| type_error("not enough arguments for format string"))?;
        out += &match directive {
            's' => value.to_string(),
            'r' => value.repr(),
            _ if value.float().is_some() => to_int(value)?.to_string(),
            _ => return Err(type_error("%d format: a real number is required")),
        };
    }
    if !mapping && values.next().is_some() {
        return Err(type_error(
            "not all arguments converted during string formatting",
        ));
    }
    Ok(Value::from(out))
}

fn pow(a: &Value, b: &Value) -> Result {
    if let (Some(x), Some(y)) = (a.int(), b.int())
        && y >= 0
    {
        let y = u32::try_from(y).map_err(|_| overflow())?;
        return x.checked_pow(y).map(Value::Int).ok_or_else(overflow);
    }
    match (a.float(), b.float()) {
        (Some(x), Some(y)) if x == 0.0 && y < 0.0 => Err(zero_division()),
        // CPython's `_Py_c_pow`
        (Some(x), Some(y)) if x < 0.0 && x.is_finite() && y.is_finite() && y.fract() != 0.0 => {
            let (length, phase) = ((-x).powf(y), std::f64::consts::PI * y);
            match length.is_infinite() {
                true => Err(overflow()),
                false => Ok(Value::Complex(length * phase.cos(), length * phase.sin())),
            }
        }
        (Some(x), Some(y)) => {
            let result = x.powf(y);
            match result.is_infinite() && x.is_finite() {
                true => Err(overflow()),
                false => Ok(Value::Float(result)),
            }
        }
        _ => Err(unsupported("** or pow()", a, b)),
    }
}

pub(crate) fn neg(a: &Value) -> Result {
    match a {
        Value::Bool(_) | Value::Int(_) => a
            .int()
            .and_then(i128::checked_neg)
            .map(Value::Int)
            .ok_or_else(overflow),
        Value::Float(f) => Ok(Value::Float(-f)),
        Value::Complex(re, im) => Ok(Value::Complex(-re, -im)),
        Value::Delta(d) => delta(-d),
        other => Err(type_error(format!(
            "bad operand type for unary -: '{}'",
            other.type_name()
        ))),
    }
}

pub(crate) fn invert(a: &Value) -> Result {
    match a.int() {
        Some(value) => Ok(Value::Int(!value)),
        None => Err(type_error(format!(
            "bad operand type for unary ~: '{}'",
            a.type_name()
        ))),
    }
}

fn bits(op: &str, a: &Value, b: &Value) -> Result {
    match (a, b) {
        (Value::Set(x), Value::Set(y)) if matches!(op, "&" | "|" | "^") => {
            let only = |from: &[Value], other: &[Value], shared: bool| -> Vec<Value> {
                let found = from.iter().filter(|item| other.contains(item) == shared);
                found.cloned().collect()
            };
            let items = match op {
                "&" => only(x, y, true),
                "|" => x.iter().chain(y.iter()).cloned().collect(),
                _ => [only(x, y, false), only(y, x, false)].concat(),
            };
            return Ok(Value::Set(py_set(items)?.into()));
        }
        (Value::Dict(x), Value::Dict(y)) if op == "|" => {
            let mut entries = x.to_vec();
            for (key, value) in y.iter() {
                match entries.iter_mut().find(|(k, _)| k == key) {
                    Some(entry) => entry.1 = value.clone(),
                    None => entries.push((key.clone(), value.clone())),
                }
            }
            return Ok(Value::Dict(entries.into()));
        }
        _ => {}
    }
    let (Some(x), Some(y)) = (a.int(), b.int()) else {
        return Err(unsupported(op, a, b));
    };
    if let (Value::Bool(x), Value::Bool(y)) = (a, b) {
        match op {
            "&" => return Ok(Value::Bool(*x & *y)),
            "|" => return Ok(Value::Bool(*x | *y)),
            "^" => return Ok(Value::Bool(*x ^ *y)),
            _ => {}
        }
    }
    Ok(Value::Int(match op {
        "&" => x & y,
        "|" => x | y,
        "^" => x ^ y,
        _ if y < 0 => return Err(value_error("negative shift count")),
        ">>" => x >> y.min(127),
        _ if x == 0 => 0,
        _ => u32::try_from(y)
            .ok()
            .filter(|&y| y < 127)
            .and_then(|y| x.checked_mul(1 << y))
            .ok_or_else(overflow)?,
    }))
}

/// `a[key]`.
pub(crate) fn index(a: &Value, key: &Value) -> Result {
    let items: Vec<Value> = match a {
        Value::Dict(entries) => {
            hashable(key)?;
            return entries
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
                .ok_or_else(|| error(PyErrorKind::Key, key.repr()));
        }
        Value::List(_) | Value::Tuple(_) | Value::Str(_) => a.items()?,
        other => {
            return Err(type_error(format!(
                "'{}' object is not subscriptable",
                other.type_name()
            )));
        }
    };
    let Some(position) = key.int() else {
        return Err(type_error(format!(
            "{} indices must be integers or slices, not {}",
            a.type_name(),
            key.type_name()
        )));
    };
    let length = items.len() as i128;
    let position = if position < 0 {
        position + length
    } else {
        position
    };
    usize::try_from(position)
        .ok()
        .and_then(|i| items.get(i))
        .cloned()
        .ok_or_else(|| {
            error(
                PyErrorKind::Index,
                format!("{} index out of range", a.type_name()),
            )
        })
}

/// `items[start:end:step]`.
pub(crate) fn slice_items<T: Clone>(
    items: &[T],
    start: Option<i128>,
    end: Option<i128>,
    step: Option<i128>,
) -> Result<Vec<T>> {
    let step = step.unwrap_or(1);
    if step == 0 {
        return Err(value_error("slice step cannot be zero"));
    }
    let length = items.len() as i128;
    let (low, high) = if step < 0 {
        (-1, length - 1)
    } else {
        (0, length)
    };
    let bound = |value: Option<i128>, default: i128| match value {
        None => default,
        Some(v) if v < 0 => v.saturating_add(length).max(low),
        Some(v) => v.min(high),
    };
    let mut at = bound(start, if step < 0 { high } else { low });
    let end = bound(end, if step < 0 { low } else { high });
    let mut out = Vec::new();
    while (step > 0 && at < end) || (step < 0 && at > end) {
        out.push(items[at as usize].clone());
        at = at.saturating_add(step);
    }
    Ok(out)
}

/// `value[start:end:step]`.
pub(crate) fn slice(
    value: &Value,
    start: Option<i128>,
    end: Option<i128>,
    step: Option<i128>,
) -> Result {
    Ok(match value {
        Value::Str(text) => {
            let chars: Vec<char> = text.chars().collect();
            let cut = slice_items(&chars, start, end, step)?;
            Value::from(cut.into_iter().collect::<String>())
        }
        Value::List(items) => Value::List(slice_items(items, start, end, step)?.into()),
        Value::Tuple(items) => Value::Tuple(slice_items(items, start, end, step)?.into()),
        Value::Dict(_) => return Err(error(PyErrorKind::Key, "slice(None, None, None)")),
        other => {
            return Err(type_error(format!(
                "'{}' object is not subscriptable",
                other.type_name()
            )));
        }
    })
}

// Hashing

/// `hash(value)` where CPython's is the same in every process.
#[recursive::recursive]
fn py_hash(value: &Value) -> Option<u64> {
    const MODULUS: i128 = (1 << 61) - 1;
    let int = |v: i128| {
        let hash = (v.unsigned_abs() % MODULUS as u128) as i64;
        let hash = if v < 0 { -hash } else { hash };
        (if hash == -1 { -2 } else { hash }) as u64
    };
    Some(match value {
        Value::None => 0xfca8_6420,
        Value::Bool(_) | Value::Int(_) => int(value.int()?),
        Value::Float(f) if !f.is_nan() => float_hash(*f),
        Value::Tuple(items) => {
            const P1: u64 = 11_400_714_785_074_694_791;
            const P2: u64 = 14_029_467_366_897_019_727;
            const P5: u64 = 2_870_177_450_012_600_261;
            let mut acc = P5;
            for item in items.iter() {
                acc = acc.wrapping_add(py_hash(item)?.wrapping_mul(P2));
                acc = acc.rotate_left(31).wrapping_mul(P1);
            }
            acc = acc.wrapping_add(items.len() as u64 ^ (P5 ^ 3_527_539));
            if acc == u64::MAX { 1_546_275_796 } else { acc }
        }
        _ => return None,
    })
}

/// CPython's `_Py_HashDouble`; a NaN hashes by identity.
fn float_hash(value: f64) -> u64 {
    const BITS: u32 = 61;
    const MODULUS: u64 = (1 << BITS) - 1;
    if value.is_infinite() {
        return if value > 0.0 {
            314_159
        } else {
            -314_159_i64 as u64
        };
    }
    // `frexp`: `value = m * 2**e` with `0.5 <= |m| < 1`
    let (mut m, mut e) = (value.abs(), 0_i64);
    while m >= 1.0 {
        (m, e) = (m / 2.0, e + 1);
    }
    while m > 0.0 && m < 0.5 {
        (m, e) = (m * 2.0, e - 1);
    }
    let rotate = |x: u64, by: u32| ((x << by) & MODULUS) | (x >> (BITS - by));
    let mut x = 0_u64;
    while m != 0.0 {
        x = rotate(x, 28);
        m *= 268_435_456.0;
        e -= 28;
        let whole = m as u64;
        m -= whole as f64;
        // 53 bits are two rounds, so the sum stays below `MODULUS`
        x += whole;
    }
    x = rotate(x, e.rem_euclid(i64::from(BITS)) as u32);
    let hash = if value < 0.0 { -(x as i64) } else { x as i64 };
    (if hash == -1 { -2 } else { hash }) as u64
}

/// Fails where Python cannot put `value` in a set or use it as a key.
#[recursive::recursive]
pub(crate) fn hashable(value: &Value) -> Result<()> {
    match value {
        Value::List(_) | Value::Set(_) | Value::Dict(_) => Err(type_error(format!(
            "unhashable type: '{}'",
            value.type_name()
        ))),
        Value::Tuple(items) => items.iter().try_for_each(hashable),
        _ => Ok(()),
    }
}

/// A hash which equal values share, to narrow a search by `==` without changing what it finds.
pub(crate) fn eq_hash<'a>(values: impl IntoIterator<Item = &'a Value>) -> u64 {
    let mut state = DefaultHasher::new();
    for value in values {
        hash_eq(value, &mut state);
    }
    state.finish()
}

#[recursive::recursive]
fn hash_eq(value: &Value, state: &mut DefaultHasher) {
    match value {
        // `1 == 1.0 == True`; `-0.0 + 0.0` is `0.0`
        Value::Bool(_) | Value::Int(_) | Value::Float(_) => {
            (1u8, value.float().map(|number| (number + 0.0).to_bits())).hash(state)
        }
        // `1 + 0j == 1`
        Value::Complex(re, im) if *im == 0.0 => (1u8, Some((re + 0.0).to_bits())).hash(state),
        Value::Complex(re, im) => (9u8, (re + 0.0).to_bits(), im.to_bits()).hash(state),
        Value::Str(text) => (2u8, text).hash(state),
        Value::Temporal(t) => (3u8, t.is_datetime(), t.is_aware(), t.instant()).hash(state),
        Value::Time(clock) => (4u8, clock.micros, clock.offset).hash(state),
        Value::Delta(micros) => (5u8, micros).hash(state),
        Value::List(items) | Value::Tuple(items) => {
            (6u8, items.len()).hash(state);
            items.iter().for_each(|item| hash_eq(item, state));
        }
        // Equal in any order, and unhashable in Python: only the size narrows these
        Value::Set(items) => (7u8, items.len()).hash(state),
        Value::Dict(entries) => (8u8, entries.len()).hash(state),
        Value::Reverse(value) => hash_eq(value, state),
        Value::None | Value::DType(_) => std::mem::discriminant(value).hash(state),
    }
}

/// The open addressing of CPython's `setobject.c`, which decides the order a set iterates in.
struct SetTable {
    slots: Vec<Option<(u64, Value)>>,
    used: usize,
}

impl SetTable {
    fn new(entries: impl IntoIterator<Item = (u64, Value)>) -> Self {
        let mut table = Self {
            slots: vec![None; 8],
            used: 0,
        };
        entries.into_iter().for_each(|entry| table.add(entry));
        table
    }

    fn add(&mut self, (hash, value): (u64, Value)) {
        let mask = self.slots.len() - 1;
        let mut i = hash as usize & mask;
        let mut perturb = hash;
        'probe: loop {
            let probes = if i + 9 <= mask { 9 } else { 0 };
            for slot in &mut self.slots[i..=i + probes] {
                match slot {
                    None => {
                        *slot = Some((hash, value));
                        break 'probe;
                    }
                    Some((other, found)) if *other == hash && *found == value => return,
                    Some(_) => {}
                }
            }
            perturb >>= 5;
            i = (i.wrapping_mul(5))
                .wrapping_add(1)
                .wrapping_add(perturb as usize)
                & mask;
        }
        self.used += 1;
        if self.used * 5 >= mask * 3 {
            let factor = if self.used > 50_000 { 2 } else { 4 };
            self.resize(self.used * factor);
        }
    }

    fn resize(&mut self, wanted: usize) {
        let size = (wanted + 1).next_power_of_two().max(8);
        let old = std::mem::replace(&mut self.slots, vec![None; size]);
        // Room for them all, so none of these resizes again
        self.used = 0;
        old.into_iter().flatten().for_each(|entry| self.add(entry));
    }

    // `set_merge`
    fn merge(&mut self, other: &Self) {
        if (self.used + other.used) * 5 >= (self.slots.len() - 1) * 3 {
            self.resize((self.used + other.used) * 2);
        }
        if self.used == 0 && self.slots.len() == other.slots.len() {
            self.slots.clone_from(&other.slots);
            self.used = other.used;
            return;
        }
        other
            .slots
            .iter()
            .flatten()
            .for_each(|entry| self.add(entry.clone()));
    }

    fn items(self) -> Vec<Value> {
        self.slots.into_iter().flatten().map(|(_, v)| v).collect()
    }
}

/// The items with their hashes, unless one differs from process to process.
fn hashes(items: &[Value]) -> Result<Option<Vec<(u64, Value)>>> {
    items.iter().try_for_each(hashable)?;
    Ok(items
        .iter()
        .map(|item| Some((py_hash(item)?, item.clone())))
        .collect())
}

/// `set(items)`, iterated in CPython's order. Strings hash differently in every process, so
/// with one among them the order of insertion is kept.
pub(crate) fn py_set(items: impl IntoIterator<Item = Value>) -> Result<Vec<Value>> {
    let items: Vec<Value> = items.into_iter().collect();
    if let Some(entries) = hashes(&items)? {
        return Ok(SetTable::new(entries).items());
    }
    let mut distinct: Vec<Value> = Vec::new();
    // Where in `distinct` the values of one `eq_hash` are, not to compare each with all
    let mut buckets: HashMap<u64, Vec<usize>> = HashMap::new();
    for item in items {
        let bucket = buckets.entry(eq_hash([&item])).or_default();
        if !bucket.iter().any(|&at| distinct[at] == item) {
            bucket.push(distinct.len());
            distinct.push(item);
        }
    }
    Ok(distinct)
}

/// `set(left).union(set(right))`, which copies the first set and merges the second into it.
pub(crate) fn py_union(left: Vec<Value>, right: Vec<Value>) -> Result<Vec<Value>> {
    let (Some(first), Some(second)) = (hashes(&left)?, hashes(&right)?) else {
        return py_set(left.into_iter().chain(right));
    };
    let mut union = SetTable::new([]);
    union.merge(&SetTable::new(first));
    union.merge(&SetTable::new(second));
    Ok(union.items())
}

// Functions

pub(crate) const FIRST: i128 = 0;
pub(crate) const LAST: i128 = 1;

/// The functions of `ENV`, apart from `AND` and `OR`, which take their operands unevaluated,
/// and those which take a lambda or run a subquery.
const FUNCTIONS: &[&str] = &[
    "ABS",
    "ADD",
    "ARRAYAGG",
    "ARRAYANY",
    "ARRAYCONCAT",
    "ARRAYTOSTRING",
    "ARRAYUNIQUEAGG",
    "AVG",
    "BETWEEN",
    "BITWISEAND",
    "BITWISELEFTSHIFT",
    "BITWISEOR",
    "BITWISERIGHTSHIFT",
    "BITWISEXOR",
    "CAST",
    "COALESCE",
    "CONCAT",
    "CONCATWS",
    "COUNT",
    "CURRENTDATE",
    "CURRENTDATETIME",
    "CURRENTTIME",
    "CURRENTTIMESTAMP",
    "DATEDIFF",
    "DATESTRTODATE",
    "DAY",
    "DIV",
    "DOT",
    "EQ",
    "EXTRACT",
    "FIRST",
    "GT",
    "GTE",
    "IF",
    "ILIKE",
    "IN",
    "INT",
    "INTDIV",
    "INTERVAL",
    "JSONEXTRACT",
    "LEFT",
    "LENGTH",
    "LIKE",
    "LOWER",
    "LT",
    "LTE",
    "MAP",
    "MAX",
    "MIN",
    "MOD",
    "MONTH",
    "MUL",
    "NEQ",
    "NOT",
    "ORD",
    "ORDERED",
    "POW",
    "REVERSE",
    "RIGHT",
    "ROUND",
    "SAFECONCAT",
    "STRFTIME",
    "STRPOSITION",
    "STRTOTIME",
    "STRUCT",
    "SUB",
    "SUBSTRING",
    "SUM",
    "TIMESTRTOTIME",
    "TRIM",
    "UNIXTOTIME",
    "UPPER",
    "YEAR",
    "ZIPNOTNULL",
];

pub(crate) fn is_function(name: &str) -> bool {
    FUNCTIONS.contains(&name)
}

/// Those which `null_if_any` does not guard, or guards on some arguments only.
fn required(name: &str, args: &[Value]) -> usize {
    match name {
        "ARRAYAGG" | "ARRAYUNIQUEAGG" | "AVG" | "COALESCE" | "COUNT" | "FIRST" | "IF" | "IN"
        | "MAX" | "MIN" | "NOT" | "ORDERED" | "STRUCT" | "SUM" | "ZIPNOTNULL" => 0,
        "SUBSTRING" => 1,
        "STRPOSITION" | "ARRAYTOSTRING" | "JSONEXTRACT" => 2,
        _ => args.len(),
    }
}

/// The fewest and most arguments of each function, as its Python signature has them.
fn arity(name: &str) -> (usize, usize) {
    match name {
        "ARRAYCONCAT" | "COALESCE" | "CONCAT" | "SAFECONCAT" | "MAP" | "STRUCT" | "ZIPNOTNULL" => {
            (0, usize::MAX)
        }
        "CONCATWS" | "IN" => (1, usize::MAX),
        "DATEDIFF" => (2, usize::MAX),
        "CURRENTDATE" => (0, 0),
        "CURRENTDATETIME" | "CURRENTTIME" | "CURRENTTIMESTAMP" => (0, 1),
        "INT" => (0, 2),
        "SUBSTRING" | "ROUND" => (1, 3),
        "TRIM" => (1, 2),
        "STRPOSITION" | "ARRAYTOSTRING" => (2, 3),
        "BETWEEN" | "IF" | "ORDERED" => (3, 3),
        "ABS" | "ARRAYAGG" | "ARRAYUNIQUEAGG" | "AVG" | "COUNT" | "DATESTRTODATE" | "DAY"
        | "FIRST" | "LENGTH" | "LOWER" | "MAX" | "MIN" | "MONTH" | "NOT" | "ORD" | "REVERSE"
        | "SUM" | "TIMESTRTOTIME" | "UNIXTOTIME" | "UPPER" | "YEAR" => (1, 1),
        _ => (2, 2),
    }
}

/// The argument a `str` method is called on.
fn method_arg<'a>(name: &str, args: &'a [Value], i: usize) -> Result<&'a str> {
    str_arg(name, args, i).map_err(|error| PyError {
        kind: PyErrorKind::Attribute,
        ..error
    })
}

/// `call` checked the arity, so only an optional argument can be absent: `None`, its default.
fn arg(args: &[Value], i: usize) -> Result<&Value> {
    Ok(args.get(i).unwrap_or(&Value::None))
}

fn str_arg<'a>(name: &str, args: &'a [Value], i: usize) -> Result<&'a str> {
    match arg(args, i)? {
        Value::Str(text) => Ok(text),
        other => Err(type_error(format!(
            "{name}() expects a str, not {}",
            other.type_name()
        ))),
    }
}

fn int_arg(args: &[Value], i: usize) -> Result<i128> {
    let value = arg(args, i)?;
    value.int().ok_or_else(|| {
        type_error(format!(
            "'{}' object cannot be interpreted as an integer",
            value.type_name()
        ))
    })
}

/// `int(value)`.
fn to_int(value: &Value) -> Result {
    Ok(Value::Int(match value {
        Value::Bool(_) | Value::Int(_) => value.int().unwrap_or(0),
        Value::Float(f) if f.is_nan() => {
            return Err(value_error("cannot convert float NaN to integer"));
        }
        Value::Float(f) if f.abs() >= 1.7e38 => return Err(overflow()),
        Value::Float(f) => *f as i128,
        Value::Str(text) => text.trim().replace('_', "").parse().map_err(|_| {
            value_error(format!(
                "invalid literal for int() with base 10: {}",
                value.repr()
            ))
        })?,
        other => {
            return Err(type_error(format!(
                "int() argument must be a string or a number, not '{}'",
                other.type_name()
            )));
        }
    }))
}

/// `float(value)`.
fn to_float(value: &Value) -> Result<f64> {
    match value {
        Value::Str(text) => text.trim().replace('_', "").parse().map_err(|_| {
            value_error(format!(
                "could not convert string to float: {}",
                value.repr()
            ))
        }),
        _ => value.float().ok_or_else(|| {
            type_error(format!(
                "float() argument must be a string or a number, not '{}'",
                value.type_name()
            ))
        }),
    }
}

fn bad_iso(text: &str) -> PyError {
    value_error(format!("Invalid isoformat string: '{text}'"))
}

fn date_from_iso(text: &str) -> Result {
    match iso_datetime(text) {
        Some((days, None)) => Ok(Value::Temporal(Temporal { days, clock: None })),
        _ => Err(bad_iso(text)),
    }
}

fn datetime_from_iso(text: &str) -> Result {
    Temporal::parse(text)
        .map(Value::Temporal)
        .ok_or_else(|| bad_iso(text))
}

// py: executor/env.py::cast
fn cast(this: &Value, to: &Value) -> Result {
    use DType as T;
    let Value::DType(to) = to else {
        return Err(error(
            PyErrorKind::NotImplemented,
            format!("Casting {this} to '{to}' not implemented."),
        ));
    };
    let to = *to;
    match (to, this) {
        (T::DATE, Value::Temporal(t)) => return Ok(Value::Temporal(t.date())),
        (T::DATE, Value::Str(text)) => return date_from_iso(text),
        (T::TIME, Value::Temporal(t)) if t.is_datetime() => {
            return Ok(Value::Time(Clock {
                offset: None,
                ..t.datetime().clock.unwrap_or(Clock {
                    micros: 0,
                    offset: None,
                })
            }));
        }
        (T::TIME, Value::Time(_)) => return Ok(this.clone()),
        (T::TIME, Value::Str(text)) => {
            let time = Temporal::parse(&format!("1970-01-01T{text}"));
            return time
                .and_then(|t| t.clock)
                .map(Value::Time)
                .ok_or_else(|| bad_iso(text));
        }
        (T::DATETIME | T::TIMESTAMP, Value::Temporal(t)) => {
            return Ok(Value::Temporal(t.datetime()));
        }
        (T::DATETIME | T::TIMESTAMP, Value::Str(text)) => return datetime_from_iso(text),
        _ => {}
    }
    Ok(match to {
        T::BOOLEAN => Value::Bool(this.truthy()),
        T::CHAR
        | T::NCHAR
        | T::NVARCHAR
        | T::TEXT
        | T::TINYTEXT
        | T::MEDIUMTEXT
        | T::LONGTEXT
        | T::VARCHAR
        | T::NAME => Value::from(this.to_string()),
        T::FLOAT | T::DOUBLE => Value::Float(to_float(this)?),
        T::BIGINT
        | T::BIGNUM
        | T::INT
        | T::INT128
        | T::INT256
        | T::MEDIUMINT
        | T::SMALLINT
        | T::TINYINT
        | T::UBIGINT
        | T::UINT
        | T::UINT128
        | T::UINT256
        | T::UMEDIUMINT
        | T::USMALLINT
        | T::UTINYINT
        | T::BIT
        | T::BIGDECIMAL
        | T::DECIMAL
        | T::DECIMAL32
        | T::DECIMAL64
        | T::DECIMAL128
        | T::DECIMAL256
        | T::DECFLOAT
        | T::MONEY
        | T::SMALLMONEY
        | T::UDECIMAL
        | T::UDOUBLE => to_int(this)?,
        _ => {
            return Err(error(
                PyErrorKind::NotImplemented,
                format!("Casting {this} to 'DType.{}' not implemented.", to.name()),
            ));
        }
    })
}

/// `re.fullmatch` of the pattern `LIKE` builds: `%` is any run, `_` any character.
// py: executor/env.py::_like
fn like(text: &str, pattern: &str, ignore_case: bool) -> bool {
    let chars = |s: &str| -> Vec<char> {
        s.chars()
            .map(|c| match ignore_case {
                true => c.to_lowercase().next().unwrap_or(c),
                false => c,
            })
            .collect()
    };
    let (text, pattern) = (chars(text), chars(pattern));
    let (mut t, mut p) = (0, 0);
    let mut retry = None;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == '%' {
            p += 1;
            retry = Some((p, t));
        } else if p < pattern.len() && (pattern[p] == '_' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if let Some((after, from)) = retry {
            p = after;
            t = from + 1;
            retry = Some((after, from + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '%')
}

// py: executor/env.py::interval
fn interval(this: &Value, unit: &str) -> Result {
    let plural = format!("{unit}S");
    let singulars = [
        "MICROSECONDS",
        "SECONDS",
        "MINUTES",
        "HOURS",
        "DAYS",
        "WEEKS",
        "MONTHS",
        "QUARTERS",
        "YEARS",
    ];
    let unit = match singulars.contains(&plural.as_str()) {
        true => plural.to_lowercase(),
        false => unit.to_lowercase(),
    };
    let count = to_float(this)?;
    let scale: i128 = match unit.as_str() {
        "weeks" => 7 * DAY,
        "days" => DAY,
        "hours" => 3_600_000_000,
        "minutes" => 60_000_000,
        "seconds" => 1_000_000,
        "milliseconds" => 1000,
        "microseconds" => 1,
        _ => {
            return Err(type_error(format!(
                "'{unit}' is an invalid keyword argument for __new__()"
            )));
        }
    };
    // a whole count is exact, which the product as a float is not for large ones
    delta(match count.fract() == 0.0 {
        true => (count as i128).saturating_mul(scale),
        false => (count * scale as f64).round_ties_even() as i128,
    })
}

/// `datetime.strftime`.
fn strftime(value: Temporal, format: &str) -> String {
    let (year, month, day) = value.civil();
    let micros = value.clock.map_or(0, |clock| clock.micros);
    let (seconds, micro) = (micros / 1_000_000, micros % 1_000_000);
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let january = Temporal {
        days: crate::helper::days_from_civil(year, 1, 1),
        clock: None,
    };
    let weekday = value.weekday().rem_euclid(7) as usize;
    let month_name = MONTHS[(month - 1) as usize];
    let mut out = String::new();
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let text = match chars.next() {
            Some('Y') => format!("{year}"),
            Some('y') => format!("{:02}", year % 100),
            Some('m') => format!("{month:02}"),
            Some('d') => format!("{day:02}"),
            Some('H') => format!("{hour:02}"),
            Some('I') => format!("{:02}", (hour + 11) % 12 + 1),
            Some('p') => if hour < 12 { "AM" } else { "PM" }.to_owned(),
            Some('M') => format!("{minute:02}"),
            Some('S') => format!("{second:02}"),
            Some('f') => format!("{micro:06}"),
            Some('j') => format!("{:03}", value.days - january.days + 1),
            Some('B') => month_name.to_owned(),
            Some('b') => month_name[..3].to_owned(),
            Some('A') => WEEKDAYS[weekday].to_owned(),
            Some('a') => WEEKDAYS[weekday][..3].to_owned(),
            Some('%') => "%".to_owned(),
            Some(other) => format!("%{other}"),
            None => "%".to_owned(),
        };
        out.push_str(&text);
    }
    out
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
/// From Monday, as `date.weekday()` counts.
const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// `datetime.strptime`, for the directives which are numbers or English names.
fn strptime(text: &str, format: &str) -> Result {
    let mismatch = || {
        value_error(format!(
            "time data '{text}' does not match format '{format}'"
        ))
    };
    let chars: Vec<char> = text.chars().collect();
    let mut at = 0;
    let (mut year, mut month, mut day) = (1900, 1, 1);
    let (mut hour, mut minute, mut second, mut micro) = (0, 0, 0, 0);
    let mut afternoon = None;
    let mut format_chars = format.chars();
    let number = |at: &mut usize, width: usize| -> Option<i64> {
        let digits: String = chars[*at..]
            .iter()
            .take(width)
            .take_while(|c| c.is_ascii_digit())
            .collect();
        *at += digits.len();
        digits.parse().ok()
    };
    while let Some(c) = format_chars.next() {
        if c != '%' {
            if chars.get(at).map(|c| c.to_ascii_lowercase()) != Some(c.to_ascii_lowercase()) {
                return Err(mismatch());
            }
            at += 1;
            continue;
        }
        let directive = format_chars.next().ok_or_else(mismatch)?;
        match directive {
            'Y' => year = number(&mut at, 4).ok_or_else(mismatch)?,
            'y' => {
                let short = number(&mut at, 2).ok_or_else(mismatch)?;
                year = short + if short < 69 { 2000 } else { 1900 };
            }
            'm' => month = number(&mut at, 2).ok_or_else(mismatch)?,
            'd' => day = number(&mut at, 2).ok_or_else(mismatch)?,
            'H' | 'I' => hour = number(&mut at, 2).ok_or_else(mismatch)?,
            'M' => minute = number(&mut at, 2).ok_or_else(mismatch)?,
            'S' => second = number(&mut at, 2).ok_or_else(mismatch)?,
            'f' => {
                let from = at;
                let value = number(&mut at, 6).ok_or_else(mismatch)?;
                micro = value * 10i64.pow(6 - (at - from) as u32);
            }
            'b' | 'B' | 'a' | 'A' | 'p' => {
                let rest: String = chars[at..].iter().collect::<String>().to_lowercase();
                let names: &[&str] = match directive {
                    'b' | 'B' => &MONTHS,
                    'a' | 'A' => &WEEKDAYS,
                    _ => &["am", "pm"],
                };
                let short = matches!(directive, 'b' | 'a');
                let found = names.iter().enumerate().find_map(|(i, name)| {
                    let name = name.to_lowercase();
                    let name = if short { &name[..3] } else { &name };
                    rest.starts_with(name).then_some((i, name.len()))
                });
                let (i, length) = found.ok_or_else(mismatch)?;
                at += length;
                match directive {
                    'b' | 'B' => month = i as i64 + 1,
                    'p' => afternoon = Some(i == 1),
                    _ => {}
                }
            }
            '%' if chars.get(at) == Some(&'%') => at += 1,
            _ => return Err(mismatch()),
        }
    }
    if at != chars.len() {
        return Err(value_error(format!(
            "unconverted data remains: {}",
            chars[at..].iter().collect::<String>()
        )));
    }
    if let Some(afternoon) = afternoon {
        hour = hour % 12 + if afternoon { 12 } else { 0 };
    }
    if year == 0 {
        return Err(value_error("year 0 is out of range"));
    }
    let days = crate::helper::days_from_civil(year, month, day);
    let check = Temporal { days, clock: None };
    if check.civil() != (year, month, day) || hour > 23 || minute > 59 || second > 59 {
        return Err(mismatch());
    }
    Ok(Value::Temporal(Temporal {
        days,
        clock: Some(Clock {
            micros: ((hour * 60 + minute) * 60 + second) * 1_000_000 + micro,
            offset: None,
        }),
    }))
}

/// `datetime.fromtimestamp(value, timezone.utc)`.
fn from_timestamp(seconds: f64) -> Result {
    // past `time_t`
    if seconds.abs() >= 9.3e18 {
        return Err(error(PyErrorKind::Overflow, "timestamp out of range"));
    }
    let micros = (seconds * 1e6).round_ties_even();
    if micros.is_nan() || micros.abs() > 2.6e17 {
        return Err(value_error("year is out of range"));
    }
    let epoch = Temporal {
        days: 0,
        clock: Some(Clock {
            micros: 0,
            offset: Some(0),
        }),
    };
    shift(epoch, micros as i128)
}

/// `datetime.now()`, in UTC: Rust's standard library does not know the local time zone.
fn now() -> Temporal {
    let micros = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_micros() as i128);
    Temporal {
        days: (micros / DAY) as i64,
        clock: Some(Clock {
            micros: (micros % DAY) as i64,
            offset: None,
        }),
    }
}

/// `filter_nulls`: the values which are not `None`, or `None` when there is none.
fn not_null(values: &Value) -> Result<Vec<Value>> {
    let mut values = values.items()?;
    values.retain(|value| !value.is_none());
    Ok(values)
}

/// `sum(values)`, compensated for floats as CPython 3.12 does.
fn sum(values: &[Value]) -> Result {
    let mut total = Value::Int(0);
    let mut values = values.iter();
    for value in values.by_ref() {
        total = add(&total, value)?;
        if matches!(total, Value::Float(_)) {
            break;
        }
    }
    let Value::Float(mut high) = total else {
        return Ok(total);
    };
    let mut low = 0.0;
    for value in values {
        match value {
            Value::Float(x) => {
                let next = high + x;
                low += match high.abs() >= x.abs() {
                    true => (high - next) + x,
                    false => (x - next) + high,
                };
                high = next;
            }
            other => match other.int() {
                Some(x) => high += x as f64,
                None => return Err(unsupported("+", &Value::Float(high), other)),
            },
        }
    }
    Ok(Value::Float(if low != 0.0 && low.is_finite() {
        high + low
    } else {
        high
    }))
}

/// `statistics.fmean`: the exactly rounded sum over the count.
fn fmean(values: &[Value]) -> Result {
    let mut partials: Vec<f64> = Vec::new();
    // `math.fsum` sums what is not finite apart
    let (mut special, mut infinite) = (0.0, 0.0);
    for value in values {
        let mut x = value
            .float()
            .ok_or_else(|| type_error(format!("must be real number, not {}", value.type_name())))?;
        if !x.is_finite() {
            special += x;
            if x.is_infinite() {
                infinite += x;
            }
            continue;
        }
        let mut kept = 0;
        for i in 0..partials.len() {
            let mut y = partials[i];
            if x.abs() < y.abs() {
                std::mem::swap(&mut x, &mut y);
            }
            let high = x + y;
            let low = y - (high - x);
            if low != 0.0 {
                partials[kept] = low;
                kept += 1;
            }
            x = high;
        }
        partials.truncate(kept);
        partials.push(x);
    }
    // `math.fsum`'s final rounding, ties to even
    let mut total = partials.pop().unwrap_or(0.0);
    let mut low = 0.0;
    while let Some(y) = partials.pop() {
        let x = total;
        total = x + y;
        low = y - (total - x);
        if low != 0.0 {
            break;
        }
    }
    if let Some(&next) = partials.last()
        && ((low < 0.0 && next < 0.0) || (low > 0.0 && next > 0.0))
    {
        let twice = low * 2.0;
        let rounded = total + twice;
        if twice == rounded - total {
            total = rounded;
        }
    }
    if special != 0.0 {
        if f64::is_nan(infinite) {
            return Err(value_error("-inf + inf in fsum"));
        }
        total = special;
    }
    Ok(Value::Float(total / values.len() as f64))
}

/// `round(value, ndigits=digits)`.
fn round(value: &Value, digits: &Value) -> Result {
    let digits = match digits {
        Value::None => None,
        other => Some(int_arg(std::slice::from_ref(other), 0)?),
    };
    match value {
        Value::Bool(_) | Value::Int(_) => {
            let value = value.int().unwrap_or(0);
            let Some(places) = digits.filter(|&d| d < 0) else {
                return Ok(Value::Int(value));
            };
            let Some(scale) = u32::try_from(-places)
                .ok()
                .and_then(|p| 10i128.checked_pow(p))
            else {
                return Ok(Value::Int(0));
            };
            let (whole, rest) = (value.div_euclid(scale), value.rem_euclid(scale));
            let up = rest > scale - rest || (rest == scale - rest && whole % 2 != 0);
            Ok(Value::Int((whole + i128::from(up)) * scale))
        }
        Value::Float(f) => match digits {
            None => to_int(&Value::Float(f.round_ties_even())),
            Some(_) if !f.is_finite() => Ok(value.clone()),
            Some(places) if places >= 0 => {
                let places = places.min(400) as usize;
                let text = format!("{f:.places$}");
                Ok(Value::Float(text.parse().unwrap_or(*f)))
            }
            Some(places) => {
                let scale = 10f64.powi((-places).min(400) as i32);
                let scaled = (f / scale).round_ties_even() * scale;
                Ok(Value::Float(if scaled.is_nan() { 0.0 } else { scaled }))
            }
        },
        other => Err(type_error(format!(
            "type {} doesn't define __round__ method",
            other.type_name()
        ))),
    }
}

/// Calls a function of [`FUNCTIONS`].
// py: executor/env.py::ENV
pub(crate) fn call(name: &str, args: &[Value]) -> Result {
    // The guards which name their arguments index them, so a missing one is an `IndexError`
    let named = matches!(
        name,
        "STRPOSITION" | "ARRAYTOSTRING" | "JSONEXTRACT" | "SUBSTRING"
    );
    for i in 0..required(name, args) {
        match args.get(i) {
            Some(Value::None) => return Ok(Value::None),
            None if named => {
                return Err(error(PyErrorKind::Index, "tuple index out of range"));
            }
            _ => {}
        }
    }
    let (least, most) = arity(name);
    if !(least..=most).contains(&args.len()) {
        return Err(type_error(format!(
            "{name}() takes a different number of arguments"
        )));
    }
    let at = |i| arg(args, i);
    let text = |i| str_arg(name, args, i);
    let null = Value::None;
    let optional = |i: usize| args.get(i).unwrap_or(&null);
    let date_part = |value: &Value, part: &str| -> Result {
        let missing = || {
            error(
                PyErrorKind::Attribute,
                format!("'{}' object has no attribute '{part}'", value.type_name()),
            )
        };
        let (t, clock) = match value {
            Value::Temporal(t) => (Some(*t), t.clock),
            Value::Time(clock) => (None, Some(*clock)),
            _ => return Err(missing()),
        };
        let micros = clock.map(|clock| clock.micros);
        let found = match part {
            "year" => t.map(|t| t.civil().0),
            "month" => t.map(|t| t.civil().1),
            "day" => t.map(|t| t.civil().2),
            "hour" => micros.map(|m| m / 3_600_000_000),
            "minute" => micros.map(|m| m / 60_000_000 % 60),
            "second" => micros.map(|m| m / 1_000_000 % 60),
            "microsecond" => micros.map(|m| m % 1_000_000),
            _ => None,
        };
        found.map(Value::from).ok_or_else(missing)
    };
    let ordering = |op: &str, wanted: &[Ordering]| -> Result {
        let order = at(0)?.compare(op, at(1)?)?;
        Ok(Value::Bool(order.is_some_and(|o| wanted.contains(&o))))
    };
    Ok(match name {
        "ARRAYAGG" => Value::List(at(0)?.items()?.into()),
        // without a lambda, whatever is called is not a function
        "ARRAYANY" => match at(0)?.items()?.is_empty() {
            true => Value::Bool(false),
            false => return Err(type_error("object is not callable")),
        },
        "ARRAYUNIQUEAGG" => match not_null(at(0)?)? {
            values if values.is_empty() => Value::None,
            values => Value::List(py_set(values)?.into()),
        },
        "AVG" => match not_null(at(0)?)? {
            values if values.is_empty() => Value::None,
            values => fmean(&values)?,
        },
        "COUNT" => Value::Int(not_null(at(0)?)?.len() as i128),
        "FIRST" => at(0)?.items()?.into_iter().next().unwrap_or_default(),
        "MAX" | "MIN" => {
            let mut values = not_null(at(0)?)?.into_iter();
            let Some(mut best) = values.next() else {
                return Ok(Value::None);
            };
            for value in values {
                let better = match name {
                    "MAX" => best.compare(">", &value)? == Some(Ordering::Less),
                    _ => value.lt(&best)?,
                };
                if better {
                    best = value;
                }
            }
            best
        }
        "SUM" => match not_null(at(0)?)? {
            values if values.is_empty() => Value::None,
            values => sum(&values)?,
        },
        "ABS" => match at(0)? {
            value @ (Value::Bool(_) | Value::Int(_)) => Value::Int(
                value
                    .int()
                    .and_then(i128::checked_abs)
                    .ok_or_else(overflow)?,
            ),
            Value::Float(f) => Value::Float(f.abs()),
            Value::Complex(re, im) => Value::Float(re.hypot(*im)),
            Value::Delta(d) => Value::Delta(d.abs()),
            other => {
                return Err(type_error(format!(
                    "bad operand type for abs(): '{}'",
                    other.type_name()
                )));
            }
        },
        // `lambda e, this: e + this`
        "ADD" => add(at(0)?, at(1)?)?,
        "ARRAYCONCAT" => {
            let mut out = Vec::new();
            for value in args {
                match value {
                    Value::List(items) => out.extend(items.iter().cloned()),
                    other => out.push(other.clone()),
                }
            }
            Value::List(out.into())
        }
        "ARRAYTOSTRING" => {
            let separator = method_arg(name, args, 1)?;
            let mut parts = Vec::new();
            for item in at(0)?.items()? {
                match if item.is_none() {
                    optional(2).clone()
                } else {
                    item
                } {
                    Value::None => {}
                    Value::Str(part) => parts.push(part),
                    other => {
                        return Err(type_error(format!(
                            "sequence item: expected str instance, {} found",
                            other.type_name()
                        )));
                    }
                }
            }
            Value::from(parts.join(separator))
        }
        "BETWEEN" => {
            let low = at(1)?.compare("<=", at(0)?)?;
            if !low.is_some_and(|o| o != Ordering::Greater) {
                Value::Bool(false)
            } else {
                let high = at(0)?.compare("<=", at(2)?)?;
                Value::Bool(high.is_some_and(|o| o != Ordering::Greater))
            }
        }
        "BITWISEAND" => bits("&", at(0)?, at(1)?)?,
        "BITWISELEFTSHIFT" => bits("<<", at(0)?, at(1)?)?,
        "BITWISEOR" => bits("|", at(0)?, at(1)?)?,
        "BITWISERIGHTSHIFT" => bits(">>", at(0)?, at(1)?)?,
        "BITWISEXOR" => bits("^", at(0)?, at(1)?)?,
        "CAST" => cast(at(0)?, at(1)?)?,
        "COALESCE" => args
            .iter()
            .find(|value| !value.is_none())
            .cloned()
            .unwrap_or_default(),
        "CONCAT" | "CONCATWS" => {
            let (separator, parts) = match name {
                "CONCAT" => ("", args),
                _ => (method_arg(name, args, 0)?, &args[1..]),
            };
            let mut strings = Vec::new();
            for (i, part) in parts.iter().enumerate() {
                match part {
                    Value::Str(part) => strings.push(&**part),
                    other => {
                        return Err(type_error(format!(
                            "sequence item {i}: expected str instance, {} found",
                            other.type_name()
                        )));
                    }
                }
            }
            Value::from(strings.join(separator))
        }
        "SAFECONCAT" => Value::from(args.iter().map(Value::to_string).collect::<String>()),
        "DATEDIFF" => match sub(at(0)?, at(1)?)? {
            Value::Delta(d) => Value::Int(d.div_euclid(DAY)),
            other => {
                return Err(error(
                    PyErrorKind::Attribute,
                    format!("'{}' object has no attribute 'days'", other.type_name()),
                ));
            }
        },
        "DATESTRTODATE" => date_from_iso(text(0)?)?,
        "TIMESTRTOTIME" => datetime_from_iso(text(0)?)?,
        // `lambda e, this: e / this`
        "DIV" => div(at(0)?, at(1)?)?,
        "DOT" => index(at(0)?, at(1)?)?,
        "EQ" => Value::Bool(at(0)? == at(1)?),
        "NEQ" => Value::Bool(at(0)? != at(1)?),
        "EXTRACT" => date_part(at(1)?, text(0)?)?,
        "YEAR" => date_part(at(0)?, "year")?,
        "MONTH" => date_part(at(0)?, "month")?,
        "DAY" => date_part(at(0)?, "day")?,
        "GT" => ordering(">", &[Ordering::Greater])?,
        "GTE" => ordering(">=", &[Ordering::Greater, Ordering::Equal])?,
        "LT" => ordering("<", &[Ordering::Less])?,
        "LTE" => ordering("<=", &[Ordering::Less, Ordering::Equal])?,
        "IF" => {
            if args[0].truthy() {
                args[1].clone()
            } else {
                args[2].clone()
            }
        }
        // py: executor/env.py::sql_in
        "IN" => {
            let value = at(0)?;
            if value.is_none() {
                Value::None
            } else if args[1..].iter().any(|c| !c.is_none() && value == c) {
                Value::Bool(true)
            } else if args[1..].iter().any(Value::is_none) {
                Value::None
            } else {
                Value::Bool(false)
            }
        }
        "INT" => match args {
            [] => Value::Int(0),
            [value] => to_int(value)?,
            _ => {
                let base = int_arg(args, 1)?;
                let base = u32::try_from(base)
                    .ok()
                    .filter(|base| (2..=36).contains(base))
                    .ok_or_else(|| value_error("int() base must be >= 2 and <= 36"))?;
                let Value::Str(text) = at(0)? else {
                    return Err(type_error(
                        "int() can't convert non-string with explicit base",
                    ));
                };
                i128::from_str_radix(text.trim(), base)
                    .ok()
                    .map(Value::Int)
                    .ok_or_else(|| value_error("invalid literal for int()"))?
            }
        },
        // py: executor/env.py::intdiv
        "INTDIV" => {
            let (this, e) = (at(0)?, at(1)?);
            match (this.int(), e.int()) {
                (Some(_), Some(0)) => return Err(zero_division()),
                (Some(a), Some(b)) => Value::Int(a.checked_div(b).ok_or_else(overflow)?),
                _ => to_int(&div(this, e)?)?,
            }
        }
        "INTERVAL" => interval(at(0)?, text(1)?)?,
        // py: executor/env.py::jsonextract
        "JSONEXTRACT" => {
            let mut this = at(0)?.clone();
            for segment in at(1)?.items()? {
                this = match &this {
                    Value::Dict(entries) => entries
                        .iter()
                        .find(|(key, _)| *key == segment)
                        .map(|(_, value)| value.clone())
                        .unwrap_or_default(),
                    Value::List(items) if to_int(&segment).is_ok() => to_int(&segment)?
                        .int()
                        .and_then(|i| {
                            let i = if i < 0 { i + items.len() as i128 } else { i };
                            usize::try_from(i).ok()
                        })
                        .and_then(|i| items.get(i))
                        .cloned()
                        .unwrap_or_default(),
                    other => {
                        return Err(error(
                            PyErrorKind::NotImplemented,
                            format!("Unable to extract value for {other} at {segment}."),
                        ));
                    }
                };
                if this.is_none() {
                    break;
                }
            }
            this
        }
        "LEFT" | "RIGHT" => {
            // `this[:e]` and `this[-e:]`; a dict refuses the slice whatever `e` is
            if matches!(at(0)?, Value::Dict(_)) && name == "LEFT" {
                hashable(at(1)?)?;
                return slice(at(0)?, None, None, None);
            }
            let e = int_arg(args, 1)?;
            let (start, end) = match name {
                "LEFT" => (None, Some(e)),
                _ => (Some(-e), None),
            };
            slice(at(0)?, start, end, None)?
        }
        "LENGTH" => match at(0)? {
            Value::Str(s) => Value::Int(s.chars().count() as i128),
            Value::List(v) | Value::Tuple(v) | Value::Set(v) => Value::Int(v.len() as i128),
            Value::Dict(v) => Value::Int(v.len() as i128),
            other => {
                return Err(type_error(format!(
                    "object of type '{}' has no len()",
                    other.type_name()
                )));
            }
        },
        "LIKE" => Value::Bool(like(text(0)?, text(1)?, false)),
        "ILIKE" => Value::Bool(like(text(0)?, text(1)?, true)),
        "LOWER" => Value::from(method_arg(name, args, 0)?.to_lowercase()),
        "UPPER" => Value::from(method_arg(name, args, 0)?.to_uppercase()),
        "MAP" => {
            let columns = args.iter().map(Value::items).collect::<Result<Vec<_>>>()?;
            let length = columns.iter().map(Vec::len).min().unwrap_or(0);
            if length != 0 && columns.len() != 2 {
                return Err(value_error(
                    "dictionary update sequence element has the wrong length",
                ));
            }
            let mut entries: Vec<(Value, Value)> = Vec::new();
            if let [keys, values] = &columns[..] {
                for (key, value) in keys.iter().zip(values) {
                    hashable(key)?;
                    match entries.iter_mut().find(|(k, _)| k == key) {
                        Some(entry) => entry.1 = value.clone(),
                        None => entries.push((key.clone(), value.clone())),
                    }
                }
            }
            Value::Dict(entries.into())
        }
        // `lambda e, this: e % this`
        "MOD" => modulo(at(0)?, at(1)?)?,
        "MUL" => mul(at(0)?, at(1)?)?,
        "SUB" => sub(at(0)?, at(1)?)?,
        "ORD" => {
            let mut chars = text(0)?.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Value::Int(u32::from(c).into()),
                _ => return Err(type_error("ord() expected a character")),
            }
        }
        // py: executor/env.py::sql_not
        "NOT" => match at(0)? {
            Value::None => Value::None,
            value => Value::Bool(!value.truthy()),
        },
        // py: executor/env.py::ordered
        "ORDERED" => {
            let (this, desc, nulls_first) = (at(0)?, at(1)?.truthy(), at(2)?.truthy());
            let (flag, key) = match this {
                Value::None => (if nulls_first { FIRST } else { LAST }, Value::Int(0)),
                _ => (
                    if nulls_first { LAST } else { FIRST },
                    if desc {
                        Value::Reverse(Rc::new(this.clone()))
                    } else {
                        this.clone()
                    },
                ),
            };
            Value::Tuple([Value::Int(flag), key].into())
        }
        "POW" => pow(at(0)?, at(1)?)?,
        "REVERSE" => match at(0)? {
            Value::Str(s) => Value::from(s.chars().rev().collect::<String>()),
            Value::List(v) => Value::List(v.iter().rev().cloned().collect()),
            value @ Value::Dict(_) => slice(value, None, None, None)?,
            other => {
                return Err(type_error(format!(
                    "'{}' object is not subscriptable",
                    other.type_name()
                )));
            }
        },
        "ROUND" => round(at(0)?, optional(1))?,
        // py: executor/env.py::str_position
        "STRPOSITION" => {
            let mut start = match optional(2) {
                Value::None => 0,
                _ => int_arg(args, 2)? - 1,
            };
            let haystack: Vec<char> = method_arg(name, args, 0)?.chars().collect();
            let needle: Vec<char> = text(1)?.chars().collect();
            let length = haystack.len() as i128;
            if start < 0 {
                start = (start + length).max(0);
            }
            let found = (start..=length - needle.len() as i128)
                .find(|&i| haystack[i as usize..].starts_with(&needle));
            Value::Int(found.map_or(0, |i| i + 1))
        }
        // py: executor/env.py::substring
        "SUBSTRING" => {
            let this = at(0)?;
            if optional(1).is_none() {
                return Ok(this.clone());
            }
            let mut start = int_arg(args, 1)?;
            if start == 0 {
                return Ok(Value::from(""));
            }
            start = match start < 0 {
                true => match this {
                    Value::Str(s) => s.chars().count() as i128 + start,
                    Value::List(v) | Value::Tuple(v) => v.len() as i128 + start,
                    Value::Dict(v) => v.len() as i128 + start,
                    other => {
                        return Err(type_error(format!(
                            "object of type '{}' has no len()",
                            other.type_name()
                        )));
                    }
                },
                false => start - 1,
            };
            let end = match optional(2) {
                Value::None => None,
                _ => Some(start + int_arg(args, 2)?),
            };
            slice(this, Some(start), end, None)?
        }
        "STRFTIME" => {
            let value = text(1)?;
            let time = Temporal::parse(value).ok_or_else(|| bad_iso(value))?;
            Value::from(strftime(time, text(0)?))
        }
        "STRTOTIME" => strptime(text(0)?, text(1)?)?,
        "TRIM" => {
            let this = method_arg(name, args, 0)?;
            Value::from(match optional(1) {
                Value::None => this.trim_matches(|c: char| c.is_whitespace()),
                _ => {
                    let cut = text(1)?;
                    this.trim_matches(|c| cut.contains(c))
                }
            })
        }
        "STRUCT" => {
            let mut entries: Vec<(Value, Value)> = Vec::new();
            for i in (0..args.len()).step_by(2) {
                let key = &args[i];
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| error(PyErrorKind::Index, "tuple index out of range"))?;
                if !key.is_none() && !value.is_none() {
                    hashable(key)?;
                    match entries.iter_mut().find(|(k, _)| k == key) {
                        Some(entry) => entry.1 = value.clone(),
                        None => entries.push((key.clone(), value.clone())),
                    }
                }
            }
            Value::Dict(entries.into())
        }
        "UNIXTOTIME" => {
            let seconds = at(0)?;
            from_timestamp(seconds.float().ok_or_else(|| {
                type_error(format!(
                    "'{}' object cannot be interpreted as a timestamp",
                    seconds.type_name()
                ))
            })?)?
        }
        "CURRENTDATETIME" | "CURRENTTIMESTAMP" | "CURRENTTIME" => Value::Temporal(now()),
        "CURRENTDATE" => Value::Temporal(now().date()),
        // py: executor/env.py::zip_not_null
        "ZIPNOTNULL" => {
            let columns = args.iter().map(Value::items).collect::<Result<Vec<_>>>()?;
            let length = columns.iter().map(Vec::len).min().unwrap_or(0);
            let rows = (0..length)
                .filter(|&i| columns.iter().all(|column| !column[i].is_none()))
                .map(|i| Value::Tuple(columns.iter().map(|column| column[i].clone()).collect()));
            Value::List(rows.collect())
        }
        _ => {
            return Err(error(
                PyErrorKind::Name,
                format!("name '{name}' is not defined"),
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{Clock, Temporal, Value, py_set};

    #[test]
    fn set_finds_values_that_are_equal_but_written_differently() {
        let at = |micros, offset| {
            let clock = Some(Clock { micros, offset });
            Value::Temporal(Temporal { days: 1, clock })
        };
        let set = py_set([
            Value::Int(1),
            Value::Float(1.0),
            Value::Bool(true),
            Value::Float(0.0),
            Value::Float(-0.0),
            at(3_600_000_000, Some(3_600_000_000)),
            at(0, Some(0)),
        ]);
        assert_eq!(set.map(|set| set.len()).ok(), Some(3));
    }
}
