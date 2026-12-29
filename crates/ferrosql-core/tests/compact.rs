//! Where `compact` answers, it answers what the normal way does.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use ferrosql_core::batch::parallel;
use ferrosql_core::compact;
use ferrosql_core::dialects::Dialect;
use ferrosql_core::generator::GeneratorOptions;
use ferrosql_core::log;

const PAIRS: [(&str, &str); 4] = [
    ("duckdb", "databricks"),
    ("databricks", "duckdb"),
    ("duckdb", "duckdb"),
    ("databricks", "databricks"),
];
/// Joined with spaces at random after `SELECT`.
const PIECES: &[&str] = &[
    "a",
    "b",
    "t.c",
    "x.y.z",
    "\"q\"",
    "`q`",
    "1",
    "2.5",
    "1.0D",
    "1D",
    "1.0d",
    "1D2",
    "-1.0D",
    "'s'",
    "''",
    "'it''s'",
    "'\\'",
    "*",
    "t.*",
    ",",
    ",",
    ",",
    "(",
    ")",
    "(",
    ")",
    "+",
    "-",
    "*",
    "/",
    "=",
    "<>",
    "!=",
    "<",
    ">=",
    "AND",
    "OR",
    "NOT",
    "IS NULL",
    "IS NOT NULL",
    "LIKE 'x%'",
    "NOT LIKE",
    "IN (1, 2)",
    "NOT IN (SELECT a FROM t)",
    "BETWEEN 1 AND 2",
    "NOT BETWEEN",
    "AS",
    "AS x",
    "x",
    "date",
    "DATE '2020-01-01'",
    "year",
    "INTERVAL '1' DAY",
    "INTERVAL 'a' MONTH",
    "INTERVAL '1 day 2' day",
    "INTERVAL '1'",
    "INTERVAL 1 day",
    "'1 month'",
    "month",
    "count(*)",
    "avg(a)",
    "avg(t.a)",
    "AVG(DISTINCT a)",
    "sum(a + 1)",
    "min(a, b)",
    "coalesce(a, b)",
    "substring(a from 1 for 2)",
    "abs(-1)",
    "sum",
    "extract(year from a)",
    "CAST(a AS INT)",
    "CAST('x' AS DATE)",
    "cast(a as decimal(10, 2))",
    "CASE WHEN a THEN b END",
    "CASE a WHEN 1 THEN 2 ELSE 3 END",
    "EXISTS (SELECT 1 FROM t)",
    "(SELECT a FROM t)",
    "FROM t",
    "FROM t AS u",
    "FROM a.b u, c",
    "JOIN u ON a = b",
    "CROSS JOIN v",
    "LEFT JOIN u ON",
    "left outer join u on a",
    "WHERE",
    "WHERE a = 1",
    "GROUP BY a",
    "GROUP BY 1, b",
    "HAVING",
    "UNION SELECT 1",
    "UNION ALL SELECT a FROM t",
    "UNION",
    "::int",
    "escape",
    "current_date",
    "ORDER BY a",
    "ORDER BY 1 DESC, b ASC",
    "ORDER BY a NULLS FIRST, b DESC NULLS LAST",
    "nulls",
    "last",
    "LIMIT 1",
    "LIMIT 5 OFFSET 2",
    "DISTINCT",
    "name",
    "value",
    "filter",
    "first",
    "format",
    "left",
    "null",
    "true",
    "all",
    "any",
    "row",
    "-- c\n",
];

/// What the normal way writes, if without an error or a warning.
fn normal(read: &Dialect, write: &Dialect, sql: &str) -> Option<Vec<String>> {
    log::take();
    let (mut ast, roots) = read.parse(sql, Default::default()).ok()?;
    let found = write.generate_all(&mut ast, &roots, &Default::default());
    log::take().is_empty().then_some(found.ok()?)
}

/// How many of `sqls` the compact way answers; and those it answers differently.
fn check(read: &str, write: &str, sqls: &[String]) -> (usize, Vec<String>) {
    let (read, write) = (
        Dialect::get_or_raise(read).unwrap(),
        Dialect::get_or_raise(write).unwrap(),
    );
    let found = parallel(sqls, 0, |sql| {
        let short =
            compact::transpile(sql, &read, &write, &Default::default(), &Default::default())?;
        let normal = normal(&read, &write, sql);
        let same = normal.as_ref().is_some_and(|normal| *normal == short);
        Some(if same {
            None
        } else {
            Some(format!("{sql}\n  {normal:?}\n  {short:?}"))
        })
    });
    let answered = found.iter().flatten().count();
    let wrong: Vec<_> = found.into_iter().flatten().flatten().collect();
    (answered, wrong)
}

/// The value of an argument can matter, not only their number: `ROUND(a, 2, 'HALF_TO_EVEN')`.
#[test]
fn functions_with_any_arguments_are_written_as_the_normal_way_does() {
    const NAMES: &str = "COUNT SUM MIN MAX AVG COALESCE ABS UPPER LOWER SUBSTRING NULLIF ROUND LENGTH TRIM FLOOR CEIL SQRT EXTRACT STDDEV_SAMP STDDEV_POP STDDEV VARIANCE VAR_SAMP VAR_POP CEILING EXP LN POWER POW SIGN MOD GREATEST LEAST IFNULL NVL CONCAT";
    const VALUES: [&str; 10] = [
        "a",
        "0",
        "1",
        "-1",
        "2.5",
        "'x'",
        "'HALF_TO_EVEN'",
        "NULL",
        "a + 1",
        "'HALF_AWAY_FROM_ZERO'",
    ];
    let mut args = vec![String::new()];
    let mut lists = args.clone();
    for _ in 0..3 {
        args = args
            .iter()
            .flat_map(|list| VALUES.map(|value| format!("{list}, {value}")))
            .collect();
        lists.extend(args.iter().cloned());
    }
    let sqls: Vec<String> = NAMES
        .split(' ')
        .flat_map(|name| {
            let call = move |list: &String| {
                format!("SELECT {name}({}) FROM t", list.trim_start_matches(", "))
            };
            lists.iter().map(call)
        })
        .collect();
    for (read, write) in PAIRS {
        let (answered, wrong) = check(read, write, &sqls);
        assert!(
            wrong.is_empty(),
            "{read} {write} {} {:#?}",
            wrong.len(),
            &wrong[..wrong.len().min(20)]
        );
        assert!(answered > 1_000, "{read} {write} {answered}");
    }
}

#[test]
fn random_queries_are_written_as_the_normal_way_does() {
    let mut seed = 7_u64;
    let mut pick = |count: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as usize % count
    };
    let sqls: Vec<String> = (0..300_000)
        .map(|_| {
            let count = 1 + pick(8);
            let mut pieces =
                || -> Vec<&str> { (0..count).map(|_| PIECES[pick(PIECES.len())]).collect() };
            let (before, after) = (pieces().join(" "), pieces().join(" "));
            format!("SELECT a, {before} FROM t {after}")
        })
        .chain(
            (0..100).map(|n| format!("SELECT a FROM t WHERE {}a{}", "(".repeat(n), ")".repeat(n))),
        )
        .chain((1..2_100).step_by(150).flat_map(|n| {
            [" + a", " AND a", " OR (a)"].map(|more| format!("SELECT a{} FROM t", more.repeat(n)))
        }))
        .chain((1..300).map(|n| format!("SELECT {}a FROM t", "NOT ".repeat(n))))
        .chain((1..150).map(|n| format!("SELECT 1{}", " UNION ALL SELECT 2".repeat(n))))
        .collect();
    for (read, write) in PAIRS {
        let (answered, wrong) = check(read, write, &sqls);
        assert!(
            wrong.is_empty(),
            "{} {:#?}",
            wrong.len(),
            &wrong[..wrong.len().min(20)]
        );
        assert!(answered > 100, "{read} {write} {answered}");
    }
}

#[test]
fn other_dialects_and_settings_take_the_normal_way() {
    let get = |name| Dialect::get_or_raise(name).unwrap();
    let (sql, duckdb) = ("SELECT a FROM t", get("duckdb"));
    let found = |read: &Dialect, write: &Dialect, pretty: bool| {
        let mut options = GeneratorOptions::default();
        options.pretty = pretty;
        compact::transpile(sql, read, write, &Default::default(), &options)
    };
    assert_eq!(found(&duckdb, &duckdb, false), Some(vec![sql.to_owned()]));
    assert_eq!(found(&duckdb, &duckdb, true), None);
    for name in [
        "bigquery",
        "",
        "duckdb, version=1.0",
        "databricks, normalization_strategy=uppercase",
    ] {
        assert_eq!(found(&get(name), &duckdb, false), None, "{name}");
        assert_eq!(found(&duckdb, &get(name), false), None, "{name}");
    }
}

/// A word at `@` wherever this grammar has names, with or without the `AS` at `~`. The orders are
/// those both dialects write alike.
const PROBE: &str = "WITH @ AS (SELECT @ FROM @) SELECT @, @.@, a.@.b, a ~@, -@ ~@, COUNT(@) ~@, \
    CASE WHEN @ THEN @ ELSE @ END ~@, CASE @ WHEN @ THEN @ END, (@) ~@, 'a' ~@, 1 ~@, a + @ ~@, \
    a LIKE 'b' ~@, a LIKE @ ~@, @ IN (@, @) ~@, a BETWEEN @ AND @ ~@, @ IS NULL ~@, NOT @ ~@, \
    CAST(@ AS DATE) ~@, EXISTS(SELECT @ FROM @) ~@, NULL ~@, TRUE ~@, @ = @ ~@, a AND @ ~@, \
    MIN(DISTINCT @), a / @ ~@, (SELECT @ FROM @) ~@ FROM @ ~@ JOIN a.@ ON @ = @ CROSS JOIN a.b ~@ \
    LEFT JOIN (SELECT @ FROM b) ~@ ON @ LIKE @ WHERE @ > @ AND @ LIKE @ AND @ IN (@, @) OR @ \
    BETWEEN @ AND @ AND @ IS NULL GROUP BY @, @ HAVING @ < 1 ORDER BY @ DESC, @.@ DESC LIMIT 1";
/// The literals in capitals of the sources in `folder`.
fn literals(folder: &std::path::Path, words: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            literals(&path, words);
            continue;
        }
        for text in std::fs::read_to_string(path).unwrap().split('"') {
            let capitals = |c| matches!(c, 'A'..='Z' | '0'..='9' | '_' | ' ');
            if text.starts_with(|c: char| c.is_ascii_uppercase()) && text.chars().all(capitals) {
                let found = text.split_whitespace().map(str::to_owned);
                words.extend(found.filter(|word| !word.starts_with(|c: char| c.is_ascii_digit())));
            }
        }
    }
}

const SOURCES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../ferrosql-sql/src");
static WORDS: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
    let mut words = BTreeSet::new();
    literals(SOURCES.as_ref(), &mut words);
    words
});

/// A word new to a dialect or the parser is no plain name until `compact_words.txt` has it.
#[test]
fn words_that_are_more_than_names_are_listed() {
    let listed = std::fs::read_to_string(format!("{SOURCES}/compact_words.txt")).unwrap();
    let (mut words, mut missing) = (WORDS.clone(), BTreeSet::new());
    let dialects = ["duckdb", "databricks"].map(|name| Dialect::get_or_raise(name).unwrap());
    for dialect in &dialects {
        for phrase in dialect.tokenizer_config().unwrap().keywords.keys() {
            let end = phrase.find(|c: char| !c.is_ascii_alphanumeric() && c != '_');
            let word = phrase[..end.unwrap_or(phrase.len())].to_owned();
            // With its next words it is more than a name
            if end.is_some() {
                &mut missing
            } else {
                &mut words
            }
            .insert(word);
        }
        let reserved = dialect.data.generator.flags().reserved_keywords;
        words.extend(reserved.iter().map(|word| word.to_uppercase()));
    }
    let words: Vec<_> = words.into_iter().collect();
    let more = parallel(&words, 0, |word| {
        // Its case shows whether it is taken for more than a name
        let word = word[..1].to_lowercase() + &word[1..];
        dialects.iter().any(|read| {
            dialects.iter().any(|write| {
                let named = |sql: &str, named: &str| sql.replace('~', named).replace('@', &word);
                let same = |sql: &str, expected: &str| {
                    let found = normal(read, write, &named(sql, ""));
                    found.is_some_and(|found| found == [named(expected, "AS ")])
                };
                let shorts = [
                    "SELECT @",
                    "SELECT 1 ~@",
                    "SELECT @ FROM @",
                    "SELECT 1, a.@",
                    "SELECT a FROM t ~@ LIMIT 1",
                    "SELECT a FROM @ ~explain LIMIT 1",
                    "SELECT a FROM t ~@ OFFSET 1",
                    "SELECT a FROM t WHERE @ LIMIT 1",
                    "SELECT a FROM t GROUP BY @ OFFSET 1",
                ];
                let written = PROBE.replace('~', "AS ");
                !same(PROBE, PROBE)
                    || !same(&written, PROBE)
                    || !shorts.iter().all(|sql| same(sql, sql))
            })
        })
    });
    missing.extend(
        words
            .into_iter()
            .zip(more)
            .filter(|(_, more)| *more)
            .map(|(word, _)| word),
    );
    missing.retain(|word| !word.is_empty() && !listed.lines().any(|listed| listed == word));
    assert!(
        missing.is_empty(),
        "missing in compact_words.txt:\n{}",
        Vec::from_iter(missing).join("\n")
    );
}

/// Queries of the grammar of `compact` and a little more: every operator beside every other, and
/// every function with every kind of argument.
struct Grammar(u64);

impl Grammar {
    fn pick(&mut self, count: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 33) as usize % count
    }

    fn of<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.pick(items.len())]
    }

    fn list(&mut self, most: usize, item: impl Fn(&mut Self) -> String) -> String {
        let count = 1 + self.pick(most);
        (0..count)
            .map(|_| item(self))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Any that the parser may take for more than a name
    fn word(&mut self) -> &'static str {
        static ALL: LazyLock<Vec<&str>> =
            LazyLock::new(|| WORDS.iter().map(String::as_str).collect());
        self.of(&ALL)
    }

    fn unit(&mut self) -> &'static str {
        let dialect = Dialect::get_or_raise(["duckdb", "databricks"][self.pick(2)]).unwrap();
        self.of(dialect.valid_interval_units)
    }

    fn name(&mut self) -> &'static str {
        if self.pick(4) == 0 {
            return self.word();
        }
        self.of(&[
            "a", "b", "t", "Total", "year", "date", "first", "nulls", "count", "\"q r\"", "`q`",
            "sum", "name",
        ])
    }

    fn value(&mut self, depth: usize) -> String {
        const FUNCTIONS: [&str; 18] = [
            "COUNT",
            "sum",
            "MIN",
            "MAX",
            "AVG",
            "COALESCE",
            "ABS",
            "UPPER",
            "LOWER",
            "SUBSTRING",
            "NULLIF",
            "ROUND",
            "LENGTH",
            "TRIM",
            "FLOOR",
            "CEIL",
            "SQRT",
            "EXTRACT",
        ];
        const TYPES: [&str; 14] = [
            "DATE",
            "INT",
            "INTEGER",
            "BIGINT",
            "SMALLINT",
            "DOUBLE",
            "FLOAT",
            "VARCHAR",
            "TEXT",
            "STRING",
            "BOOLEAN",
            "TIMESTAMP",
            "DECIMAL",
            "DECIMAL(10, 2)",
        ];
        const LEAVES: [&str; 14] = [
            "1",
            "0",
            "2.50",
            "'x'",
            "'%é_'",
            "'2020-01-01'",
            "NULL",
            "true",
            "FALSE",
            "*",
            "t.*",
            "DATE '2020-01-01'",
            "INTERVAL '3' MONTH",
            "interval '1' day",
        ];
        if self.pick(12) == 0 {
            // More of the same interval may follow
            let more = self.of(&["", "", " +", " -", " *"]);
            let count = self.of(&["", " 2", " '2'", " 2.5", " a"]);
            return format!("INTERVAL '1' {}{more}{count}", self.unit());
        }
        if depth == 0 || self.pick(4) == 0 {
            return match self.pick(3) {
                0 => self.of(&LEAVES).to_owned(),
                1 => self.name().to_owned(),
                _ => format!("{}.{}", self.name(), self.name()),
            };
        }
        let deep = depth - 1;
        let (a, b, c) = (self.value(deep), self.value(deep), self.value(deep));
        let not = self.of(&["", "", "NOT "]);
        match self.pick(20) {
            0..7 => {
                let operators = [
                    "+", "-", "*", "/", "=", "<>", "!=", "<", "<=", ">", ">=", "AND", "OR",
                ];
                format!("{a} {} {b}", self.of(&operators))
            }
            7 => format!("{a} {not}LIKE {b}"),
            8 => format!("{a} IS {not}NULL"),
            9 => format!("{a} {not}BETWEEN {b} AND {c}"),
            10 => format!("{a} {not}IN ({b}, {c})"),
            11 => format!("NOT {a}"),
            12 => format!("-{a}"),
            13 => format!("({a})"),
            14 => format!("CAST({a} AS {})", self.of(&TYPES)),
            15 => format!("CASE WHEN {a} THEN {b} ELSE {c} END"),
            16 => match self.pick(4) {
                0 => format!(
                    "EXTRACT({} FROM {a})",
                    self.of(&["YEAR", "month", "DAY", "HOUR"])
                ),
                1 => format!("SUBSTRING({a} FROM {b} FOR {c})"),
                2 => format!("{not}EXISTS({})", self.query(deep)),
                _ => format!("({})", self.query(deep)),
            },
            _ => {
                let distinct = self.of(&["", "", "", "DISTINCT "]);
                format!(
                    "{}({distinct}{})",
                    self.of(&FUNCTIONS),
                    self.list(3, |g| g.value(deep))
                )
            }
        }
    }

    fn query(&mut self, depth: usize) -> String {
        let deep = depth.saturating_sub(1);
        let mut sql = self
            .of(&["SELECT ", "SELECT ", "SELECT DISTINCT "])
            .to_owned();
        sql += &self.list(3, |g| {
            let (value, name) = (g.value(depth), g.name());
            match g.pick(4) {
                0 => format!("{value} AS {name}"),
                1 => format!("{value} {name}"),
                _ => value,
            }
        });
        for clause in 0..10 {
            if self.pick(3) > 0 && clause != 0 {
                continue;
            }
            let (value, name) = (self.value(deep), self.name());
            sql += &match clause {
                0 => format!(" FROM {name}"),
                1 => format!(" {}", self.name()),
                2 => format!(
                    " {} {name} ON {value}",
                    self.of(&[
                        "JOIN",
                        "INNER JOIN",
                        "LEFT JOIN",
                        "RIGHT OUTER JOIN",
                        "FULL JOIN",
                        "CROSS JOIN"
                    ])
                ),
                3 => format!(", ({}) AS {name}", self.query(deep)),
                4 => format!(" WHERE {value}"),
                5 => format!(" GROUP BY {}", self.list(2, |g| g.value(deep))),
                6 => format!(" HAVING {value}"),
                7 if self.pick(3) == 0 => format!(" UNION ALL {}", self.query(deep)),
                8 => {
                    let way = self.of(&["", " ASC", " DESC", " NULLS LAST", " DESC NULLS FIRST"]);
                    format!(" ORDER BY {value}{way}, {name}")
                }
                9 => self
                    .of(&[" LIMIT 3", " OFFSET 2", " LIMIT 3 OFFSET 2"])
                    .to_owned(),
                _ => String::new(),
            };
        }
        sql
    }
}

/// Scripts whose statements are taken one by one, some the compact way and some the normal one.
#[test]
fn scripts_are_written_as_the_normal_way_does() {
    let mut grammar = Grammar(11);
    let sqls: Vec<_> = (0..30_000)
        .map(|n| {
            let mut script = grammar.query(n % 3);
            for _ in 0..grammar.pick(4) {
                script += grammar.of(&[
                    "; ",
                    ";",
                    " ;\n",
                    ";\r\n\r\n",
                    ";",
                    ";",
                    ";;",
                    " ",
                    "; -- c\n",
                ]);
                script += &match grammar.pick(4) {
                    // Unknown to `compact`
                    0 => grammar
                        .of(&[
                            "SELECT SUM(a) OVER (PARTITION BY b) FROM t",
                            "SELECT [1, 2], {'a': 1}",
                            "SELECT a::INT, IFNULL(b, ';') FROM t",
                            "select strftime(a, '%Y') from t qualify row_number() over () = 1",
                            "WITH RECURSIVE c AS (SELECT 1) SELECT * FROM c",
                            "SELECT EPOCH_MS(a), ARRAY_AGG(b ORDER BY c) FROM t",
                            "SELECT APPROX_QUANTILE(a, 0.5) FROM t",
                            "SELECT é FROM \"t;u\"",
                        ])
                        .to_owned(),
                    _ => grammar.query(n % 2),
                };
            }
            script + grammar.of(&["", "", ";", " ; ", ";;", "; /* c */"])
        })
        .collect();
    let mut with_warnings = 0;
    for (read, write) in PAIRS {
        let (read, write) = (
            Dialect::get_or_raise(read).unwrap(),
            Dialect::get_or_raise(write).unwrap(),
        );
        // Output and warnings, in their order
        let found = parallel(&sqls, 0, |sql| {
            log::take();
            let options = Default::default();
            let short = compact::transpile(sql, &read, &write, &Default::default(), &options)?;
            let warned = log::take();
            let (mut ast, roots) = read.parse(sql, Default::default()).unwrap();
            let normal = write.generate_all(&mut ast, &roots, &options).unwrap();
            assert_eq!((short, &warned), (normal, &log::take()), "{sql}");
            Some(!warned.is_empty())
        });
        let answered = found.iter().flatten().count();
        with_warnings += found.iter().flatten().filter(|warned| **warned).count();
        assert!(answered > 500, "{answered}");
    }
    assert!(with_warnings > 0);
}

#[test]
fn queries_of_the_grammar_are_written_as_the_normal_way_does() {
    let rounds = std::env::var("FERROSQL_FUZZ").map_or(2, |rounds| rounds.parse().unwrap());
    let mut answers = 0;
    for round in 0..rounds {
        let mut grammar = Grammar(round * 977 + 5);
        let sqls: Vec<_> = (0..100_000).map(|n| grammar.query(n % 4)).collect();
        for (read, write) in PAIRS {
            let (answered, wrong) = check(read, write, &sqls);
            assert!(
                wrong.is_empty(),
                "{} {:#?}",
                wrong.len(),
                &wrong[..wrong.len().min(20)]
            );
            answers += answered;
        }
    }
    println!("{answers} answers of {}", rounds * 400_000);
    assert!(answers > 40_000);
}

/// The least stack that musl and some thread pools give.
#[test]
fn deep_queries_need_little_stack() {
    let nested = |start: &str, end: &str| {
        let (starts, ends) = (start.repeat(49), end.repeat(49));
        format!("SELECT {starts}a{ends}{} FROM t", " + a".repeat(1_900))
    };
    let sqls = [
        nested("(", ")"),
        nested("NOT ", ""),
        nested("ABS(", ")"),
        nested("CASE WHEN ", " THEN a END"),
        nested("(SELECT ", " FROM t)"),
        format!("SELECT 1{}", " UNION ALL SELECT 2".repeat(98)),
    ];
    let work = move || {
        let dialect = Dialect::get_or_raise("duckdb").unwrap();
        sqls.map(|sql| {
            let options = Default::default();
            compact::transpile(&sql, &dialect, &dialect, &Default::default(), &options).is_some()
        })
    };
    let thread = std::thread::Builder::new().stack_size(48 << 10);
    assert_eq!(thread.spawn(work).unwrap().join().unwrap(), [true; 6]);
}

/// Each character there is, in a string and in a quoted name.
#[test]
fn every_character_is_written_as_the_normal_way_does() {
    let sqls: Vec<_> = ('\0'..='\u{ffff}')
        .flat_map(|c| ['\'', '"', '`'].map(|quote| format!("SELECT {quote}a{c}b{quote} FROM t")))
        .collect();
    for (read, write) in PAIRS {
        let (answered, wrong) = check(read, write, &sqls);
        assert!(
            wrong.is_empty(),
            "{} {:?}",
            wrong.len(),
            &wrong[..wrong.len().min(9)]
        );
        assert!(answered > 100_000);
    }
}

#[test]
fn double_literals_match_normal() {
    let duckdb = Dialect::get_or_raise("duckdb").unwrap();
    let databricks = Dialect::get_or_raise("databricks").unwrap();
    let opts = Default::default();
    let gen_opts = Default::default();

    let supported = [
        "SELECT 1.0D",
        "SELECT 1D",
        "SELECT 1.0d",
        "SELECT -1.0D",
        "SELECT 1.0D + 2 AS x FROM t",
        "SELECT SUM(a) total FROM t",
        "SELECT a b FROM t",
    ];
    let edge_cases = [
        "SELECT 1D2",
        "SELECT a FROM t LIMIT 1D",
        "SELECT CAST(a AS DECIMAL(10D, 2))",
    ];
    for (read, write) in [(&databricks, &duckdb), (&databricks, &databricks)] {
        for sql in supported {
            let short = compact::transpile(sql, read, write, &opts, &gen_opts)
                .unwrap_or_else(|| panic!("expected compact answer for {sql}"));
            let expected = normal(read, write, sql);
            assert_eq!(expected, Some(short), "{sql}");
        }
        for sql in edge_cases {
            if let Some(short) = compact::transpile(sql, read, write, &opts, &gen_opts) {
                let expected = normal(read, write, sql);
                assert_eq!(expected, Some(short), "{sql}");
            }
        }
    }
    if let Some(short) = compact::transpile("SELECT 1.0D", &duckdb, &databricks, &opts, &gen_opts) {
        let expected = normal(&duckdb, &databricks, "SELECT 1.0D");
        assert_eq!(expected, Some(short));
    }
}

#[test]
fn wave3b_constructs_match_normal() {
    let opts = Default::default();
    let gen_opts = Default::default();
    let must_answer = [
        "SELECT a,\r\n  b\r\nFROM t\r\nWHERE a = 1",
        "SELECT a FROM t;",
        "SELECT a FROM t ; ",
        "SELECT a\r\nFROM t\r\n;\r\n",
        "SELECT 1 UNION ALL SELECT 2;",
        "SELECT a FROM t; SELECT 1",
        "SELECT a FROM t;\nSELECT b, c FROM u WHERE b = 'x;y';\n\nSELECT 'z';",
        "WITH c AS (SELECT 1) SELECT * FROM c; WITH d AS (SELECT 2) SELECT * FROM d",
        "SELECT a FROM t ORDER BY a; SELECT a FROM t LIMIT 1",
        "SELECT a % b FROM t",
        "SELECT a % 2, (a + 1) % b, a * b % c, a % b * c, a % b = 0 FROM t",
        "SELECT a % (b % c), a % -1 FROM t",
        "SELECT a IS TRUE, a IS FALSE, a IS NOT TRUE, a IS NOT FALSE FROM t",
        "SELECT a IS TRUE AND b IS NOT FALSE, NOT a IS TRUE, a + 1 IS FALSE FROM t",
        "SELECT -SUM(a), -COALESCE(a, b), -ABS(-1), -CAST(a AS INT), -CAST(a AS DECIMAL(10, 2)) FROM t",
        "SELECT -SUM(a) + 1 AS x, a + -SUM(b), -EXTRACT(YEAR FROM a) FROM t",
        "SELECT STDDEV_SAMP(a), STDDEV_POP(a), STDDEV(a), VARIANCE(a) FROM t",
        "SELECT EXP(a), LN(a), POWER(a, 2), SIGN(a) FROM t",
        "SELECT GREATEST(a, b), GREATEST(a, b, c), LEAST(a, b), LEAST(a, b, c) FROM t",
        "SELECT CONCAT(a, b), CONCAT(a, b, 'x') FROM t",
        "SELECT CAST(a AS TINYINT), CAST(a AS BOOL), CAST(a AS REAL), CAST(a AS NUMERIC) FROM t",
        "SELECT bool, real, numeric, tinyint, mod, sign FROM t",
    ];
    let maybe_answer = [
        "SELECT VAR_SAMP(a), VAR_POP(a), CEILING(a), POW(a, 2), MOD(a, 2), IFNULL(a, b), NVL(a, b) FROM t",
        "SELECT SUBSTRING(a, 1), SUBSTRING(a FROM 1), SUBSTRING(a, 1, 2) FROM t",
        "SELECT a %% b FROM t",
        "SELECT a%-1 FROM t",
        "SELECT a%b FROM t",
    ];
    let must_reject = [
        "SELECT a FROM t;;",
        ";SELECT a FROM t",
        "SELECT a FROM t; -- c",
        "SELECT a FROM t; SELECT 1 SELECT 2",
        "SELECT a FROM t; DROP TABLE t",
        "SELECT a FROM t; SELECT FROM WHERE (",
        "SELECT a FROM t; (SELECT 1)",
        "SELECT - -1 FROM t",
    ];
    for (read_name, write_name) in PAIRS {
        let read = Dialect::get_or_raise(read_name).unwrap();
        let write = Dialect::get_or_raise(write_name).unwrap();
        for sql in must_answer {
            let short = compact::transpile(sql, &read, &write, &opts, &gen_opts);
            let expected = normal(&read, &write, sql);
            if let Some(short) = short {
                assert_eq!(expected, Some(short), "{read_name}->{write_name}: {sql}");
            } else if read_name == write_name {
                panic!("expected compact answer for {read_name}->{write_name}: {sql}");
            }
        }
        for sql in maybe_answer {
            if let Some(short) = compact::transpile(sql, &read, &write, &opts, &gen_opts) {
                let expected = normal(&read, &write, sql);
                assert_eq!(expected, Some(short), "{read_name}->{write_name}: {sql}");
            }
        }
        for sql in must_reject {
            assert_eq!(
                compact::transpile(sql, &read, &write, &opts, &gen_opts),
                None,
                "{read_name}->{write_name}: {sql}"
            );
        }
    }
    let duckdb = Dialect::get_or_raise("duckdb").unwrap();
    let databricks = Dialect::get_or_raise("databricks").unwrap();
    for write in [&duckdb, &databricks] {
        let sql = "SELECT SUBSTRING(a, 1), SUBSTRING(a FROM 1), SUBSTRING(a, 1, 2) FROM t";
        let short = compact::transpile(sql, &duckdb, write, &opts, &gen_opts)
            .unwrap_or_else(|| panic!("expected compact answer for {sql}"));
        let expected = normal(&duckdb, write, sql);
        assert_eq!(expected, Some(short));
    }
}

#[test]
fn it_leaves_the_log_alone() {
    std::thread::spawn(|| {
        log::log(log::Source::ParserWarning, "earlier");
        let base = Dialect::get_or_raise("databricks").unwrap();
        let options = Default::default();
        base.transpile("SELECT a FROM t", &base, Default::default(), &options)
            .unwrap();
        assert_eq!(
            log::take(),
            [(log::Source::ParserWarning, "earlier".to_owned())]
        );
    })
    .join()
    .unwrap();
}

/// `$FERROSQL_CORPUS`: a directory of files of statements ended by NUL.
#[test]
#[ignore = "needs a corpus"]
fn a_corpus_is_written_as_the_normal_way_does() {
    let (mut wrong, mut total) = (Vec::new(), 0);
    for file in std::fs::read_dir(std::env::var("FERROSQL_CORPUS").unwrap()).unwrap() {
        let path = file.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let sqls: Vec<String> = text.split_terminator('\0').map(str::to_owned).collect();
        for (read, write) in PAIRS {
            let (answered, found) = check(read, write, &sqls);
            println!(
                "{path:?} {read}->{write}: {answered} of {}, {} wrong",
                sqls.len(),
                found.len()
            );
            wrong.extend(found);
            total += answered;
        }
    }
    assert!(total > 0);
    assert!(wrong.is_empty(), "{:#?}", &wrong[..wrong.len().min(40)]);
}
