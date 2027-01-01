//! Databricks/Spark to DuckDB temporal rewrites and Java format translation (docs/fixes.md).

use crate::ast::{DType, Kind, NodeId};
use crate::errors::SqlglotError;

use super::{Generator, Sql};

/// Valid Spark/Databricks `NEXT_DAY` weekday strings (2+ letters; Spark rejects 1-char or junk).
const SPARK_WEEKDAYS: &[&str] = &[
    "SU",
    "SUN",
    "SUNDAY",
    "MO",
    "MON",
    "MONDAY",
    "TU",
    "TUE",
    "TUES",
    "TUESDAY",
    "WE",
    "WED",
    "WEDNESDAY",
    "TH",
    "THU",
    "THUR",
    "THURS",
    "THURSDAY",
    "FR",
    "FRI",
    "FRIDAY",
    "SA",
    "SAT",
    "SATURDAY",
];

/// Longest-first Java `DateTimeFormatter` → DuckDB `STRFTIME`/`STRPTIME` tokens.
const JAVA_TO_DUCKDB: &[(&str, &str)] = &[
    ("SSSSSS", "%f"),
    ("SSS", "%g"),
    ("MMMM", "%B"),
    ("EEEE", "%A"),
    ("yyyy", "%Y"),
    ("YYYY", "%G"),
    ("uuuu", "%Y"),
    ("MMM", "%b"),
    ("EEE", "%a"),
    ("DDD", "%j"),
    ("yy", "%y"),
    ("YY", "%G"),
    ("MM", "%m"),
    ("DD", "%j"),
    ("dd", "%d"),
    ("HH", "%H"),
    ("hh", "%I"),
    ("mm", "%M"),
    ("ss", "%S"),
    ("ww", "%V"),
    ("y", "%Y"),
    ("Y", "%G"),
    ("u", "%u"),
    ("M", "%-m"),
    ("D", "%-j"),
    ("d", "%-d"),
    ("H", "%-H"),
    ("h", "%-I"),
    ("m", "%-M"),
    ("s", "%-S"),
    ("w", "%-V"),
    ("E", "%a"),
    ("a", "%p"),
    ("Z", "%z"),
    ("z", "%Z"),
];

impl Generator {
    /// Handles Databricks/Spark temporal rewrites on DuckDB; returns `Ok(None)` to fall through.
    #[inline(never)]
    pub(super) fn duckdb_spark_time_sql(
        &mut self,
        id: NodeId,
    ) -> Result<Option<String>, SqlglotError> {
        match self.ast[id].kind {
            Kind::AtTimeZone => self.spark_from_utc_timestamp(id),
            Kind::FromTimeZone => self.spark_to_utc_timestamp(id),
            Kind::ConvertTimezone => self.spark_convert_timezone(id),
            Kind::TimeToStr | Kind::UnixToStr => {
                self.spark_postpass_time_format(id);
                Ok(None)
            }
            Kind::DateFromUnixDate => {
                let Some(n) = self.ast.child(id, "this") else {
                    return Ok(None);
                };
                Ok(Some(format!(
                    "CAST('1970-01-01' AS DATE) + CAST({} AS INT)",
                    self.sql(n)?
                )))
            }
            Kind::TimestampFromParts => self.spark_make_timestamp(id),
            Kind::CurrentTimezone => Ok(Some("CURRENT_SETTING('TimeZone')".to_owned())),
            Kind::Dayname => self.spark_abbrev_name(id, "%a"),
            Kind::Monthname => self.spark_abbrev_name(id, "%b"),
            Kind::UnixSeconds => {
                let Some(this) = self.ast.child(id, "this") else {
                    return Ok(None);
                };
                Ok(Some(format!(
                    "CAST(FLOOR(EPOCH({})) AS BIGINT)",
                    self.sql(this)?
                )))
            }
            Kind::DateDiff => self.spark_datediff_3arg(id),
            Kind::TimestampDiff | Kind::TimestampAdd => {
                self.strip_sql_tsi_unit(id);
                Ok(None)
            }
            Kind::AddMonths => {
                self.ast.set(id, "preserve_end_of_month", true);
                let sql = crate::generators::duckdb::spark_add_months(self, id)?;
                Ok(Some(format!("CAST({sql} AS DATE)")))
            }
            Kind::DateBin => self.spark_date_bin(id),
            Kind::NextDay => self.spark_next_day(id),
            Kind::TimeTrunc => {
                let (Some(unit), Some(t)) =
                    (self.ast.child(id, "this"), self.ast.child(id, "unit"))
                else {
                    return Ok(None);
                };
                Ok(Some(format!(
                    "CAST(DATE_TRUNC({}, CAST('1970-01-01' AS DATE) + {}) AS TIME)",
                    self.sql(unit)?,
                    self.sql(t)?
                )))
            }
            _ => Ok(None),
        }
    }

    /// Handles Databricks/Spark temporal anonymous functions on DuckDB.
    pub(super) fn spark_anonymous_time_sql(
        &mut self,
        name: &str,
        args: &[NodeId],
    ) -> Result<Option<String>, SqlglotError> {
        match (name, args) {
            ("TIMESTAMP_MILLIS", &[n]) => Ok(Some(format!(
                "(EPOCH_MS(CAST({} AS BIGINT)) AT TIME ZONE 'UTC')",
                self.sql(n)?
            ))),
            ("TIMESTAMP_MICROS", &[n]) => Ok(Some(format!(
                "(MAKE_TIMESTAMP(CAST({} AS BIGINT)) AT TIME ZONE 'UTC')",
                self.sql(n)?
            ))),
            ("TIMESTAMP_SECONDS", &[n]) => Ok(Some(format!("TO_TIMESTAMP({})", self.sql(n)?))),
            ("TRY_TO_DATE", &[s]) => Ok(Some(format!("TRY_CAST({} AS DATE)", self.sql(s)?))),
            ("TRY_TO_DATE", &[s, fmt]) => {
                self.spark_parse_time(s, fmt, "TRY_STRPTIME", ParseCast::Date)
            }
            ("TRY_TO_TIMESTAMP", &[s]) => {
                Ok(Some(format!("TRY_CAST({} AS TIMESTAMP)", self.sql(s)?)))
            }
            ("TRY_TO_TIMESTAMP", &[s, fmt]) => {
                self.spark_parse_time(s, fmt, "TRY_STRPTIME", ParseCast::None)
            }
            ("TO_TIMESTAMP_NTZ", &[s]) => Ok(Some(format!("CAST({} AS TIMESTAMP)", self.sql(s)?))),
            ("TO_TIMESTAMP_NTZ", &[s, fmt]) => {
                self.spark_parse_time(s, fmt, "STRPTIME", ParseCast::None)
            }
            ("TO_TIMESTAMP_LTZ", &[s]) => {
                Ok(Some(format!("CAST({} AS TIMESTAMPTZ)", self.sql(s)?)))
            }
            ("TO_TIMESTAMP_LTZ", &[s, fmt]) => {
                self.spark_parse_time(s, fmt, "STRPTIME", ParseCast::TimestampTz)
            }
            ("MAKE_TIMESTAMP_NTZ", &[y, m, d, h, min, s]) => Ok(Some(format!(
                "MAKE_TIMESTAMP({}, {}, {}, {}, {}, {})",
                self.sql(y)?,
                self.sql(m)?,
                self.sql(d)?,
                self.sql(h)?,
                self.sql(min)?,
                self.sql(s)?
            ))),
            ("MAKE_TIMESTAMP_LTZ", &[y, m, d, h, min, s]) => Ok(Some(format!(
                "CAST(MAKE_TIMESTAMP({}, {}, {}, {}, {}, {}) AS TIMESTAMPTZ)",
                self.sql(y)?,
                self.sql(m)?,
                self.sql(d)?,
                self.sql(h)?,
                self.sql(min)?,
                self.sql(s)?
            ))),
            ("MAKE_TIMESTAMP_LTZ", &[y, m, d, h, min, s, tz]) => {
                let tz_sql = self.spark_tz_sql(tz)?;
                Ok(Some(format!(
                    "(MAKE_TIMESTAMP({}, {}, {}, {}, {}, {}) AT TIME ZONE {tz_sql})",
                    self.sql(y)?,
                    self.sql(m)?,
                    self.sql(d)?,
                    self.sql(h)?,
                    self.sql(min)?,
                    self.sql(s)?
                )))
            }
            ("MAKE_DT_INTERVAL", items) if items.len() <= 4 => self.spark_make_dt_interval(items),
            ("MAKE_YM_INTERVAL", items) if items.len() <= 2 => self.spark_make_ym_interval(items),
            ("TIME_TRUNC", &[unit, t]) => {
                let unit_sql = self.sql(unit)?;
                let t_sql = self.sql(t)?;
                Ok(Some(format!(
                    "CAST(DATE_TRUNC({unit_sql}, CAST('1970-01-01' AS DATE) + {t_sql}) AS TIME)"
                )))
            }
            ("TIMEDIFF", &[unit, start, end]) => {
                let cleaned = clean_sql_tsi(self.ast.name(unit));
                let (s_sql, e_sql) = (
                    self.spark_datediff_arg(start, &cleaned)?,
                    self.spark_datediff_arg(end, &cleaned)?,
                );
                Ok(Some(format!("DATE_SUB('{cleaned}', {s_sql}, {e_sql})")))
            }
            ("TIME_BUCKET", &[stride, ts]) => self.spark_time_bucket(stride, ts).map(Some),
            _ => Ok(None),
        }
    }

    fn spark_tz_sql(&mut self, zone: NodeId) -> Sql {
        if self.ast.is_string(zone) {
            let name = self.ast.name(zone);
            if name.eq_ignore_ascii_case("Z") {
                return Ok("'UTC'".to_owned());
            }
            let rest = name.strip_prefix("UTC").unwrap_or(name);
            if rest.starts_with(['+', '-']) {
                let normalized = format!("GMT{rest}");
                let node = self.ast.string(&normalized);
                return self.sql(node);
            }
            return self.sql(zone);
        }
        let z = self.sql(zone)?;
        Ok(format!(
            "CASE WHEN UPPER({z}) = 'Z' THEN 'UTC' ELSE REGEXP_REPLACE({z}, '^(?:UTC)?([+-])', 'GMT\\1') END"
        ))
    }

    fn naive_timestamp_sql(&mut self, this: NodeId) -> Sql {
        let inner = self.unparen_node(this);
        if self.ast.is_any(inner, &[Kind::Cast, Kind::TryCast])
            && let Some(to) = self.ast.child(inner, "to")
        {
            let ts_types = [
                DType::TIMESTAMPTZ,
                DType::TIMESTAMPLTZ,
                DType::TIMESTAMP,
                DType::TIMESTAMPNTZ,
            ];
            if self.ast.is_type(to, &ts_types)
                && let Some(val) = self.ast.child(inner, "this")
            {
                if self.ast.is_string(val) {
                    return Ok(format!("CAST({} AS TIMESTAMP)", self.sql(val)?));
                }
                if self
                    .ast
                    .is_type(to, &[DType::TIMESTAMP, DType::TIMESTAMPNTZ])
                {
                    return self.sql(this);
                }
            }
        }
        Ok(format!("CAST({} AS TIMESTAMP)", self.sql(this)?))
    }

    fn spark_from_utc_timestamp(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(this), Some(zone)) = (self.ast.child(id, "this"), self.ast.child(id, "zone"))
        else {
            return Ok(None);
        };
        let naive = self.naive_timestamp_sql(this)?;
        let zone = self.spark_tz_sql(zone)?;
        Ok(Some(format!(
            "({naive} AT TIME ZONE 'UTC') AT TIME ZONE {zone}"
        )))
    }

    fn spark_to_utc_timestamp(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(this), Some(zone)) = (self.ast.child(id, "this"), self.ast.child(id, "zone"))
        else {
            return Ok(None);
        };
        let naive = self.naive_timestamp_sql(this)?;
        let zone = self.spark_tz_sql(zone)?;
        Ok(Some(format!(
            "{naive} AT TIME ZONE {zone} AT TIME ZONE 'UTC'"
        )))
    }

    fn spark_convert_timezone(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(target), Some(ts)) = (
            self.ast.child(id, "target_tz"),
            self.ast.child(id, "timestamp"),
        ) else {
            return Ok(None);
        };
        let target_sql = self.spark_tz_sql(target)?;
        if let Some(source) = self.ast.child(id, "source_tz") {
            let source_sql = self.spark_tz_sql(source)?;
            let naive = self.naive_timestamp_sql(ts)?;
            return Ok(Some(format!(
                "({naive} AT TIME ZONE {source_sql}) AT TIME ZONE {target_sql}"
            )));
        }
        let ts_sql = self.sql(ts)?;
        Ok(Some(format!(
            "(CAST({ts_sql} AS TIMESTAMPTZ) AT TIME ZONE {target_sql})"
        )))
    }

    fn spark_make_timestamp(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let zone = self.ast.child(id, "zone").or_else(|| {
            self.ast
                .child(id, "nano")
                .filter(|&n| self.ast.is_string(n))
        });
        let Some(zone) = zone else {
            return Ok(None);
        };
        let keys = ["year", "month", "day", "hour", "min", "sec"];
        let mut parts = Vec::with_capacity(keys.len());
        for key in keys {
            let Some(node) = self.ast.child(id, key) else {
                return Ok(None);
            };
            parts.push(self.sql(node)?);
        }
        let tz_sql = self.spark_tz_sql(zone)?;
        Ok(Some(format!(
            "(MAKE_TIMESTAMP({}) AT TIME ZONE {tz_sql})",
            parts.join(", ")
        )))
    }

    fn spark_make_dt_interval(&mut self, args: &[NodeId]) -> Result<Option<String>, SqlglotError> {
        if args.is_empty() {
            return Ok(Some("INTERVAL 0 SECOND".to_owned()));
        }
        let mut terms = Vec::with_capacity(args.len());
        for (idx, &arg) in args.iter().enumerate() {
            let sql = self.sql(arg)?;
            terms.push(match idx {
                0 => format!("TO_DAYS({sql})"),
                1 => format!("TO_HOURS({sql})"),
                2 => format!("TO_MINUTES({sql})"),
                _ => format!("TO_MICROSECONDS(CAST(ROUND(({sql}) * 1000000) AS BIGINT))"),
            });
        }
        Ok(Some(terms.join(" + ")))
    }

    fn spark_make_ym_interval(&mut self, args: &[NodeId]) -> Result<Option<String>, SqlglotError> {
        if args.is_empty() {
            return Ok(Some("INTERVAL 0 MONTH".to_owned()));
        }
        let mut terms = Vec::with_capacity(args.len());
        for (idx, &arg) in args.iter().enumerate() {
            let sql = self.sql(arg)?;
            terms.push(match idx {
                0 => format!("TO_YEARS({sql})"),
                _ => format!("TO_MONTHS({sql})"),
            });
        }
        Ok(Some(terms.join(" + ")))
    }

    fn spark_abbrev_name(
        &mut self,
        id: NodeId,
        spec: &str,
    ) -> Result<Option<String>, SqlglotError> {
        let Some(this) = self.ast.child(id, "this") else {
            return Ok(None);
        };
        Ok(Some(format!("STRFTIME({}, '{spec}')", self.sql(this)?)))
    }

    fn spark_datediff_3arg(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let Some(unit) = self.ast.child(id, "unit") else {
            return Ok(None);
        };
        let (Some(end), Some(start)) =
            (self.ast.child(id, "this"), self.ast.child(id, "expression"))
        else {
            return Ok(None);
        };
        let unit_name = clean_sql_tsi(self.ast.name(unit));
        let (start_sql, end_sql) = (
            self.spark_datediff_arg(start, &unit_name)?,
            self.spark_datediff_arg(end, &unit_name)?,
        );
        Ok(Some(format!(
            "DATE_SUB('{unit_name}', {start_sql}, {end_sql})"
        )))
    }

    fn spark_datediff_arg(&mut self, node: NodeId, unit_name: &str) -> Sql {
        let subday = matches!(
            unit_name,
            "HOUR" | "MINUTE" | "SECOND" | "MILLISECOND" | "MICROSECOND"
        );
        if self.ast[node].kind == Kind::TsOrDsToDate
            && let Some(inner) = self.ast.child(node, "this")
        {
            let is_ts_cast = self.ast.is_any(inner, &[Kind::Cast, Kind::TryCast])
                && self.ast.child(inner, "to").is_some_and(|to| {
                    self.ast.is_type(
                        to,
                        &[
                            DType::TIMESTAMP,
                            DType::TIMESTAMPTZ,
                            DType::TIMESTAMPLTZ,
                            DType::TIMESTAMPNTZ,
                        ],
                    )
                });
            if is_ts_cast {
                return self.sql(inner);
            }
            if subday {
                if self.ast.is_string(inner) {
                    return Ok(format!("CAST({} AS TIMESTAMP)", self.sql(inner)?));
                }
                return self.sql(inner);
            }
            return self.sql(node);
        }
        if self.ast.is_string(node) {
            let ty = if subday { "TIMESTAMP" } else { "DATE" };
            return Ok(format!("CAST({} AS {ty})", self.sql(node)?));
        }
        self.sql(node)
    }

    fn strip_sql_tsi_unit(&mut self, id: NodeId) {
        let Some(unit) = self.ast.child(id, "unit") else {
            return;
        };
        let cleaned = clean_sql_tsi(self.ast.name(unit));
        if cleaned != self.ast.name(unit) {
            self.ast.set(unit, "this", cleaned);
        }
    }

    fn spark_date_bin(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        if self.ast.child(id, "origin").is_some() {
            return Ok(None);
        }
        let (Some(stride), Some(ts)) =
            (self.ast.child(id, "this"), self.ast.child(id, "expression"))
        else {
            return Ok(None);
        };
        self.spark_time_bucket(stride, ts).map(Some)
    }

    fn spark_time_bucket(&mut self, stride: NodeId, ts: NodeId) -> Sql {
        let is_tz = self.ast.is_any(ts, &[Kind::Cast, Kind::TryCast])
            && self.ast.child(ts, "to").is_some_and(|to| {
                self.ast
                    .is_type(to, &[DType::TIMESTAMPTZ, DType::TIMESTAMPLTZ])
            });
        let origin = if is_tz {
            "CAST('1970-01-01 00:00:00+00' AS TIMESTAMPTZ)"
        } else {
            "CAST('1970-01-01 00:00:00' AS TIMESTAMP)"
        };
        Ok(format!(
            "TIME_BUCKET({}, {}, {origin})",
            self.sql(stride)?,
            self.sql(ts)?
        ))
    }

    fn spark_next_day(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let Some(day) = self.ast.child(id, "expression") else {
            return Ok(None);
        };
        if self.ast.is_string(day)
            && !SPARK_WEEKDAYS.contains(&self.ast.name(day).to_ascii_uppercase().as_str())
        {
            return Ok(Some("CAST(NULL AS DATE)".to_owned()));
        }
        Ok(None)
    }

    fn spark_postpass_time_format(&mut self, id: NodeId) {
        let Some(fmt_node) = self.ast.child(id, "format") else {
            return;
        };
        if !self.ast.is_string(fmt_node) {
            return;
        }
        let updated = postpass_spark_format(self.ast.name(fmt_node));
        if updated != self.ast.name(fmt_node) {
            self.ast.set(fmt_node, "this", updated);
        }
    }

    fn spark_parse_time(
        &mut self,
        s: NodeId,
        fmt: NodeId,
        func: &str,
        cast: ParseCast,
    ) -> Result<Option<String>, SqlglotError> {
        let s_sql = self.sql(s)?;
        let fmt_sql = if self.ast.is_string(fmt) {
            let converted = translate_spark_java_format(self.ast.name(fmt));
            let node = self.ast.string(&converted);
            self.sql(node)?
        } else {
            self.sql(fmt)?
        };
        let parsed = format!("{func}({s_sql}, {fmt_sql})");
        Ok(Some(match cast {
            ParseCast::None => parsed,
            ParseCast::Date => format!("CAST({parsed} AS DATE)"),
            ParseCast::TimestampTz => format!("CAST({parsed} AS TIMESTAMPTZ)"),
        }))
    }
}

enum ParseCast {
    None,
    Date,
    TimestampTz,
}

fn clean_sql_tsi(raw: &str) -> String {
    let upper = raw.to_ascii_uppercase();
    if let Some(rest) = upper.strip_prefix("SQL_TSI_") {
        return match rest {
            "FRAC_SECOND" => "MICROSECOND".to_owned(),
            other => other.to_owned(),
        };
    }
    upper
}

/// Translates a Spark/Java `DateTimeFormatter` pattern directly into DuckDB strftime/strptime.
pub(super) fn translate_spark_java_format(fmt: &str) -> String {
    let mut out = String::with_capacity(fmt.len() + 4);
    let mut i = 0;
    while i < fmt.len() {
        let rest = &fmt[i..];
        if let Some(after_quote) = rest.strip_prefix('\'') {
            if after_quote.starts_with('\'') {
                out.push('\'');
                i += 2;
                continue;
            }
            i += 1;
            while i < fmt.len() {
                let bytes = fmt.as_bytes();
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        out.push('\'');
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    let ch = fmt[i..].chars().next().unwrap_or('\0');
                    if ch == '%' {
                        out.push_str("%%");
                    } else {
                        out.push(ch);
                    }
                    i += ch.len_utf8();
                }
            }
            continue;
        }
        if rest.starts_with('%') {
            out.push_str("%%");
            i += 1;
            continue;
        }
        if let Some(&(java, duckdb)) = JAVA_TO_DUCKDB
            .iter()
            .find(|(java, _)| rest.starts_with(java))
        {
            out.push_str(duckdb);
            i += java.len();
            continue;
        }
        let ch = rest.chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Cleans already-converted Spark format strings on `DATE_FORMAT` / `FROM_UNIXTIME`:
/// unwraps `'...'` quoted literals, fixes `%j%-j` (`DDD`) → `%j`, and maps `u`/`w`/`ww`.
fn postpass_spark_format(fmt: &str) -> String {
    let mut out = String::with_capacity(fmt.len() + 2);
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                out.push('\'');
                i += 2;
                continue;
            }
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        out.push('\'');
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    if chars[i] == '%' {
                        out.push_str("%%");
                    } else {
                        out.push(chars[i]);
                    }
                    i += 1;
                }
            }
            continue;
        }
        if ch == '%' {
            if chars[i..].starts_with(&['%', 'j', '%', '-', 'j']) {
                out.push_str("%j");
                i += 5;
                continue;
            }
            out.push('%');
            i += 1;
            if i < chars.len() {
                out.push(chars[i]);
                if chars[i] == '-' && i + 1 < chars.len() {
                    i += 1;
                    out.push(chars[i]);
                }
                i += 1;
            }
            continue;
        }
        let prev_alpha = i > 0 && chars[i - 1].is_ascii_alphabetic();
        let next_alpha = chars.get(i + 1).is_some_and(char::is_ascii_alphabetic);
        if ch == 'u' && !prev_alpha && !next_alpha {
            out.push_str("%u");
            i += 1;
        } else if ch == 'w' && chars.get(i + 1) == Some(&'w') && !prev_alpha {
            let after_alpha = chars.get(i + 2).is_some_and(char::is_ascii_alphabetic);
            if !after_alpha {
                out.push_str("%V");
                i += 2;
            } else {
                out.push(ch);
                i += 1;
            }
        } else if ch == 'w' && !prev_alpha && !next_alpha {
            out.push_str("%-V");
            i += 1;
        } else {
            out.push(ch);
            i += 1;
        }
    }
    out
}
