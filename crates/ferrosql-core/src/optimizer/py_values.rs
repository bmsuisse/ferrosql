//! The `int`, `Decimal`, `date`, `datetime` and `relativedelta` behaviour that `simplify.py`
//! takes from Python and dateutil.

use std::cmp::Ordering;
use std::fmt;

use crate::helper::{days_from_civil, is_leap, iso_datetime, weekday};

const DAY: i128 = 86_400_000_000;
/// The precision of Python's default decimal context.
const PRECISION: u32 = 28;

/// An `int`, or a finite `Decimal` as `coefficient * 10 ^ exponent`; the flag is the sign of a
/// negative zero.
#[derive(Debug, Clone)]
pub(crate) enum Number {
    Int(i128),
    /// An `int` beyond 128 bits.
    Big(BigInt),
    Decimal(i128, i64, bool),
}

impl Number {
    /// From `str(int)`.
    pub fn int(text: &str) -> Option<Number> {
        match text.parse() {
            Ok(value) => Some(Number::Int(value)),
            Err(_) => BigInt::parse(text).map(Number::Big),
        }
    }

    /// From `str(Decimal)`. `None` for a special value or one beyond 128 bits.
    pub fn decimal(text: &str) -> Option<Number> {
        let (mantissa, exponent) = match text.split_once('E') {
            Some((mantissa, exponent)) => (mantissa, exponent.parse().ok()?),
            None => (text, 0i64),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let coefficient = format!("{whole}{fraction}").parse().ok()?;
        let places = i64::try_from(fraction.len()).ok()?;
        let negative_zero = coefficient == 0 && text.starts_with('-');
        let exponent = exponent.checked_sub(places)?;
        Some(Number::Decimal(coefficient, exponent, negative_zero))
    }

    fn is_negative(&self) -> bool {
        match self {
            Number::Int(value) => *value < 0,
            Number::Big(value) => value.negative,
            Number::Decimal(coefficient, _, negative_zero) => *coefficient < 0 || *negative_zero,
        }
    }

    /// Coefficient and exponent. `None` for an `int` beyond 128 bits: no `Decimal` work with one.
    fn parts(&self) -> Option<(i128, i64)> {
        match self {
            Number::Int(value) => Some((*value, 0)),
            Number::Big(_) => None,
            Number::Decimal(coefficient, exponent, _) => Some((*coefficient, *exponent)),
        }
    }

    pub fn is_int(&self) -> bool {
        matches!(self, Number::Int(_) | Number::Big(_))
    }

    pub fn is_zero(&self) -> bool {
        matches!(self.parts(), Some((0, _)))
    }

    fn big(&self) -> Option<BigInt> {
        match self {
            Number::Int(value) => BigInt::parse(&value.to_string()),
            Number::Big(value) => Some(value.clone()),
            Number::Decimal(..) => None,
        }
    }

    /// `a + b`, or `a - b` with `subtract`. `None` when 128 bits do not hold a `Decimal`.
    pub fn add(&self, other: &Number, subtract: bool) -> Option<Number> {
        if self.is_int() && other.is_int() {
            if let (Number::Int(a), Number::Int(b)) = (self, other) {
                let sum = if subtract {
                    a.checked_sub(*b)
                } else {
                    a.checked_add(*b)
                };
                if let Some(sum) = sum {
                    return Some(Number::Int(sum));
                }
            }
            let mut b = other.big()?;
            b.negative ^= subtract;
            return Number::int(&self.big()?.add(&b).to_string());
        }
        let ((a, a_exp), (b, b_exp)) = (self.parts()?, other.parts()?);
        let b = if subtract { b.checked_neg()? } else { b };
        let exponent = a_exp.min(b_exp);
        let scale = |c: i128, e: i64| {
            let shift = u32::try_from(e.checked_sub(exponent)?).ok()?;
            c.checked_mul(10i128.checked_pow(shift)?)
        };
        let sum = scale(a, a_exp)?.checked_add(scale(b, b_exp)?)?;
        // A zero sum is negative only if both terms are
        let negative = self.is_negative() && other.is_negative() != subtract;
        Some(round(sum, exponent, negative))
    }

    pub fn mul(&self, other: &Number) -> Option<Number> {
        if self.is_int() && other.is_int() {
            if let (Number::Int(a), Number::Int(b)) = (self, other)
                && let Some(product) = a.checked_mul(*b)
            {
                return Some(Number::Int(product));
            }
            return Number::int(&self.big()?.mul(&other.big()?).to_string());
        }
        let ((a, a_exp), (b, b_exp)) = (self.parts()?, other.parts()?);
        let product = a.checked_mul(b)?;
        let negative = self.is_negative() != other.is_negative();
        Some(round(product, a_exp.checked_add(b_exp)?, negative))
    }

    /// `Decimal.__truediv__`; the caller has ruled out a zero divisor and two ints.
    pub fn div(&self, other: &Number) -> Option<Number> {
        let ((a, a_exp), (b, b_exp)) = (self.parts()?, other.parts()?);
        let ideal = a_exp.checked_sub(b_exp)?;
        let negative = self.is_negative() != other.is_negative();
        if a == 0 {
            return Some(Number::Decimal(0, ideal, negative));
        }
        let (a, b) = (a.unsigned_abs(), b.unsigned_abs());
        let shift = i64::from(digits(b)) - i64::from(digits(a)) + i64::from(PRECISION) + 1;
        let mut exponent = ideal.checked_sub(shift)?;
        let (mut quotient, mut rest) = if shift >= 0 {
            (a / b, a % b)
        } else {
            let divisor = b.checked_mul(10u128.checked_pow(u32::try_from(-shift).ok()?)?)?;
            (a / divisor, a % divisor)
        };
        for _ in 0..shift.max(0) {
            rest = rest.checked_mul(10)?;
            quotient = quotient.checked_mul(10)?.checked_add(rest / b)?;
            rest %= b;
        }
        if rest != 0 {
            if quotient % 5 == 0 {
                quotient += 1;
            }
        } else {
            while exponent < ideal && quotient % 10 == 0 {
                quotient /= 10;
                exponent += 1;
            }
        }
        let quotient = i128::try_from(quotient).ok()?;
        let quotient = if negative { -quotient } else { quotient };
        Some(round(quotient, exponent, negative))
    }
}

/// The little Python `int` needs beyond 128 bits: `+`, `-`, `*`, `str`.
#[derive(Debug, Clone)]
pub(crate) struct BigInt {
    negative: bool,
    /// Decimal digits, least significant first, without leading zeros.
    digits: Vec<u8>,
}

impl BigInt {
    fn parse(text: &str) -> Option<BigInt> {
        let (negative, digits) = match text.strip_prefix('-') {
            Some(digits) => (true, digits),
            None => (false, text),
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let digits = digits.bytes().rev().map(|b| u32::from(b - b'0'));
        Some(BigInt::carried(negative, digits.collect()))
    }

    /// From columns that may exceed 9.
    fn carried(negative: bool, columns: Vec<u32>) -> BigInt {
        let mut digits = Vec::with_capacity(columns.len() + 1);
        let mut carry = 0;
        for column in columns {
            let value = column + carry;
            digits.push((value % 10) as u8);
            carry = value / 10;
        }
        while carry > 0 {
            digits.push((carry % 10) as u8);
            carry /= 10;
        }
        while digits.last() == Some(&0) {
            digits.pop();
        }
        let negative = negative && !digits.is_empty();
        BigInt { negative, digits }
    }

    fn add(&self, other: &BigInt) -> BigInt {
        let magnitude = |n: &BigInt| (n.digits.len(), n.digits.iter().rev().copied().collect());
        let (a, b): ((usize, Vec<u8>), (usize, Vec<u8>)) = (magnitude(self), magnitude(other));
        let (large, small) = if a >= b { (self, other) } else { (other, self) };
        let subtract = large.negative != small.negative;
        let mut borrow = 0;
        let columns = large.digits.iter().enumerate().map(|(i, &digit)| {
            let digit = u32::from(digit);
            let other = u32::from(small.digits.get(i).copied().unwrap_or(0));
            if !subtract {
                return digit + other;
            }
            let value = digit + 10 - other - borrow;
            borrow = u32::from(value < 10);
            value % 10
        });
        BigInt::carried(large.negative, columns.collect())
    }

    fn mul(&self, other: &BigInt) -> BigInt {
        let mut columns = vec![0; self.digits.len() + other.digits.len()];
        for (i, &a) in self.digits.iter().enumerate() {
            for (j, &b) in other.digits.iter().enumerate() {
                columns[i + j] += u32::from(a) * u32::from(b);
            }
        }
        BigInt::carried(self.negative != other.negative, columns)
    }
}

impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.negative {
            f.write_str("-")?;
        }
        let digits = self.digits.iter().rev();
        let text: String = digits.map(|&d| char::from(b'0' + d)).collect();
        f.write_str(if text.is_empty() { "0" } else { &text })
    }
}

fn digits(value: u128) -> u32 {
    value.checked_ilog10().map_or(1, |log| log + 1)
}

/// Rounds a decimal to the context precision, half to even. `negative` signs a zero.
fn round(coefficient: i128, exponent: i64, negative: bool) -> Number {
    let magnitude = coefficient.unsigned_abs();
    let excess = digits(magnitude).saturating_sub(PRECISION);
    if excess == 0 {
        return Number::Decimal(coefficient, exponent, negative && coefficient == 0);
    }
    let unit = 10u128.pow(excess);
    let (mut kept, rest) = (magnitude / unit, magnitude % unit);
    let mut exponent = exponent + i64::from(excess);
    if rest > unit / 2 || (rest == unit / 2 && kept % 2 == 1) {
        kept += 1;
        if digits(kept) > PRECISION {
            kept /= 10;
            exponent += 1;
        }
    }
    let kept = kept as i128;
    Number::Decimal(if coefficient < 0 { -kept } else { kept }, exponent, false)
}

impl PartialEq for Number {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Number {}

impl PartialOrd for Number {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Number {
    fn cmp(&self, other: &Self) -> Ordering {
        // Sign, position of the leading digit, then the digits without trailing zeros
        let key = |n: &Number| {
            let (mut text, exponent) = match n {
                Number::Int(value) => (value.unsigned_abs().to_string(), 0),
                Number::Big(value) => (value.to_string().trim_start_matches('-').to_string(), 0),
                Number::Decimal(c, exponent, _) => (c.unsigned_abs().to_string(), *exponent),
            };
            let sign = match text.as_str() {
                "0" => 0,
                _ if n.is_negative() => -1,
                _ => 1,
            };
            let lead = exponent.saturating_add(text.len() as i64);
            text.truncate(text.trim_end_matches('0').len());
            (sign, lead, text)
        };
        let ((sign, lead, text), (other_sign, other_lead, other_text)) = (key(self), key(other));
        sign.cmp(&other_sign).then_with(|| {
            let magnitude = lead.cmp(&other_lead).then_with(|| text.cmp(&other_text));
            match sign {
                -1 => magnitude.reverse(),
                0 => Ordering::Equal,
                _ => magnitude,
            }
        })
    }
}

/// `str(value)`.
impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (coefficient, exponent) = match self {
            Number::Int(value) => return write!(f, "{value}"),
            Number::Big(value) => return write!(f, "{value}"),
            Number::Decimal(coefficient, exponent, _) => (*coefficient, *exponent),
        };
        let text = coefficient.unsigned_abs().to_string();
        let length = text.len() as i64;
        let left = exponent.saturating_add(length);
        let point = if exponent <= 0 && left > -6 { left } else { 1 };
        if self.is_negative() {
            f.write_str("-")?;
        }
        if point <= 0 {
            write!(f, "0.{}{text}", "0".repeat(point.unsigned_abs() as usize))?;
        } else if point >= length {
            write!(f, "{text}{}", "0".repeat((point - length) as usize))?;
        } else {
            let (whole, fraction) = text.split_at(point as usize);
            write!(f, "{whole}.{fraction}")?;
        }
        if left != point {
            write!(f, "E{:+}", left - point)?;
        }
        Ok(())
    }
}

/// The time part of a `datetime`: microseconds since midnight and the UTC offset.
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    pub micros: i64,
    pub offset: Option<i64>,
}

/// A `date` when `clock` is `None`, else a `datetime`.
#[derive(Debug, Clone, Copy)]
pub struct Temporal {
    pub days: i64,
    pub clock: Option<Clock>,
}

impl Temporal {
    /// `datetime.fromisoformat(text)`.
    pub fn parse(text: &str) -> Option<Temporal> {
        let (days, time) = iso_datetime(text)?;
        let clock = time.map_or(
            Clock {
                micros: 0,
                offset: None,
            },
            |time| {
                let seconds = (time.hour * 60 + time.minute) * 60 + time.second;
                Clock {
                    micros: i64::from(seconds) * 1_000_000 + i64::from(time.micro),
                    offset: time.offset,
                }
            },
        );
        Some(Temporal {
            days,
            clock: Some(clock),
        })
    }

    pub fn date(self) -> Temporal {
        Temporal {
            clock: None,
            ..self
        }
    }

    pub fn datetime(self) -> Temporal {
        let midnight = Clock {
            micros: 0,
            offset: None,
        };
        Temporal {
            clock: Some(self.clock.unwrap_or(midnight)),
            ..self
        }
    }

    pub fn is_datetime(self) -> bool {
        self.clock.is_some()
    }

    pub fn is_aware(self) -> bool {
        self.clock.is_some_and(|clock| clock.offset.is_some())
    }

    /// `(year, month, day)`.
    pub fn civil(self) -> (i64, i64, i64) {
        let z = self.days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        (yoe + era * 400 + i64::from(month <= 2), month, day)
    }

    /// `d.replace(month=..., day=...)`, which keeps the clock.
    pub fn with_date(self, year: i64, month: i64, day: i64) -> Temporal {
        Temporal {
            days: days_from_civil(year, month, day),
            ..self
        }
    }

    pub fn weekday(self) -> i64 {
        weekday(self.days)
    }

    /// `d + delta`; the error is the message of Python's `ValueError` or `OverflowError`.
    pub(crate) fn add(self, delta: Delta) -> Result<Temporal, &'static str> {
        const OUT_OF_RANGE: &str = "date value out of range";
        // A delta with a time of day turns a date into a datetime
        let start = if delta.micros != 0 {
            self.datetime()
        } else {
            self
        };
        let (year, month, day) = start.civil();
        let months = (i128::from(year) * 12 + i128::from(month - 1))
            .checked_add(delta.months)
            .ok_or(OUT_OF_RANGE)?;
        let year = i64::try_from(months.div_euclid(12)).map_err(|_| OUT_OF_RANGE)?;
        if !(1..=9999).contains(&year) {
            return Err("year is out of range");
        }
        let month = months.rem_euclid(12) as i64 + 1;
        let last = match month {
            2 => 28 + i64::from(is_leap(year as u32)),
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        let moved = start.with_date(year, month, day.min(last));
        let micros = i128::from(moved.clock.map_or(0, |clock| clock.micros)) + delta.micros;
        let days = i128::from(moved.days)
            .checked_add(delta.days)
            .and_then(|days| days.checked_add(micros.div_euclid(DAY)))
            .and_then(|days| i64::try_from(days).ok())
            .filter(|days| {
                (days_from_civil(1, 1, 1)..=days_from_civil(9999, 12, 31)).contains(days)
            })
            .ok_or(OUT_OF_RANGE)?;
        let clock = moved.clock.map(|clock| Clock {
            micros: micros.rem_euclid(DAY) as i64,
            ..clock
        });
        Ok(Temporal { days, clock })
    }

    /// Microseconds since 1970 in UTC.
    pub(crate) fn instant(self) -> i128 {
        let clock = self.clock.map_or(0, |clock| {
            i128::from(clock.micros) - i128::from(clock.offset.unwrap_or(0))
        });
        i128::from(self.days) * DAY + clock
    }
}

impl PartialEq for Temporal {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Temporal {}

impl PartialOrd for Temporal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Temporal {
    fn cmp(&self, other: &Self) -> Ordering {
        self.instant().cmp(&other.instant())
    }
}

/// `str(value)`.
impl fmt::Display for Temporal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day) = self.civil();
        write!(f, "{year:04}-{month:02}-{day:02}")?;
        let Some(clock) = self.clock else {
            return Ok(());
        };
        let write_time = |f: &mut fmt::Formatter<'_>, micros: i64, seconds_always: bool| {
            let (seconds, micro) = (micros / 1_000_000, micros % 1_000_000);
            write!(f, "{:02}:{:02}", seconds / 3600, seconds / 60 % 60)?;
            if seconds_always || seconds % 60 != 0 || micro != 0 {
                write!(f, ":{:02}", seconds % 60)?;
            }
            if micro != 0 {
                write!(f, ".{micro:06}")?;
            }
            Ok(())
        };
        f.write_str(" ")?;
        write_time(f, clock.micros, true)?;
        if let Some(offset) = clock.offset {
            f.write_str(if offset < 0 { "-" } else { "+" })?;
            write_time(f, offset.abs(), false)?;
        }
        Ok(())
    }
}

/// A `relativedelta`: calendar months, then days and microseconds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Delta {
    pub months: i128,
    pub days: i128,
    pub micros: i128,
}

impl Delta {
    /// `relativedelta(months=..., days=..., microseconds=...)`, with whole days carried out of
    /// the microseconds.
    pub fn new(months: i128, days: i128, micros: i128) -> Delta {
        Delta {
            months,
            days: days.saturating_add(micros / DAY),
            micros: micros % DAY,
        }
    }

    pub fn negated(self) -> Delta {
        Delta {
            months: self.months.saturating_neg(),
            days: self.days.saturating_neg(),
            micros: -self.micros,
        }
    }
}
