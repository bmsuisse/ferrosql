//! Reuses the answer for one query for every query that differs only in literals that did not
//! matter.
//!
//! Queries are keyed by their text with simple literals cut out. When a second query of the same
//! shape arrives it runs with those literals as [`holes`]: the ones the parser or generator read
//! join the key, so `LIMIT 10` or a date format is never confused with another, and the rest are
//! filled into the answer. Text built from marks is not tracked, so before an answer is reused it
//! must also equal a plain run for this query and for [`PROBES`] variants of it.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, BuildHasherDefault, Hasher};
use std::sync::{Arc, PoisonError, RwLock};

use crate::batch::Outcome;
use crate::holes::{self, LEAD_BYTE, Span};

type Answer = Outcome<Vec<String>>;

/// Runs queries, with the literals at the given places as holes.
pub type Run<'a> = &'a dyn Fn(&str, &[Span]) -> Answer;

const PROBES: usize = 2;
const SHARDS: usize = 64;
/// A shape whose literals keep mattering stops being stored: each new answer costs extra runs.
const ANSWERS_PER_SHAPE: usize = 64;
const LONGEST: usize = 255;

/// A query with its simple literals cut out.
#[derive(Default)]
struct Shape {
    /// Everything but the literals. A literal is a byte UTF-8 never has, its hole and its length
    /// if that matters.
    key: Vec<u8>,
    spans: Vec<Span>,
    /// The first span of each hole. Equal literals share a hole, because rules compare them.
    first: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Class {
    Other,
    Word,
    Digit,
    Quote,
    Dash,
    Slash,
}

const CLASS: [Class; 256] = {
    let mut table = [Class::Other; 256];
    let mut byte = 0;
    while byte < 256 {
        table[byte] = match byte as u8 {
            b'0'..=b'9' => Class::Digit,
            b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$' | b'@' | b'#' | b'.' | 0x80.. => Class::Word,
            b'\'' => Class::Quote,
            b'-' => Class::Dash,
            b'/' => Class::Slash,
            _ => Class::Other,
        };
        byte += 1;
    }
    table
};

/// The characters of a string no dialect escapes, ends a string at or breaks a line at.
const PLAIN: [bool; 256] = {
    let mut table = [false; 256];
    let mut byte = 0;
    while byte < 256 {
        table[byte] = matches!(byte as u8,
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b' ' | b'_' | b'-' | b'.' | b':' | b',' | b'/' | b'@' | b'%');
        byte += 1;
    }
    table
};

impl Shape {
    fn read(&mut self, sql: &str, lengths: bool) {
        self.key.clear();
        self.spans.clear();
        self.first.clear();
        let bytes = sql.as_bytes();
        let class = |at: usize| {
            bytes
                .get(at)
                .map_or(Class::Other, |&byte| CLASS[byte as usize])
        };
        let run = |from: usize, of: fn(u8) -> bool| {
            let rest = bytes[from..].iter();
            from + rest.take_while(|&&byte| of(byte)).count()
        };
        let digit = |byte: u8| byte.is_ascii_digit();
        let word = |byte: u8| matches!(CLASS[byte as usize], Class::Word | Class::Digit);
        // Marks could not be told from the input's own characters
        let marks = bytes.contains(&LEAD_BYTE);
        let (mut at, mut copied) = (0, 0);
        while at < bytes.len() && !marks {
            let start = at;
            let (from, to, kind) = match CLASS[bytes[at] as usize] {
                Class::Other => {
                    at += 1;
                    continue;
                }
                Class::Word => {
                    at = run(at + 1, word);
                    continue;
                }
                Class::Dash if class(at + 1) == Class::Dash => {
                    at = run(at, |byte| byte != b'\n');
                    continue;
                }
                Class::Slash if bytes.get(at + 1) == Some(&b'*') => {
                    at = sql[at + 2..]
                        .find("*/")
                        .map_or(bytes.len(), |end| at + end + 4);
                    continue;
                }
                Class::Dash | Class::Slash => {
                    at += 1;
                    continue;
                }
                Class::Quote => {
                    let end = run(at + 1, |byte| PLAIN[byte as usize]);
                    if bytes.get(end) != Some(&b'\'') {
                        at = run(end, |byte| byte != b'\'') + 1;
                        continue;
                    }
                    at = end + 1;
                    (start + 1, end, 0xFF)
                }
                Class::Digit => {
                    let mut end = run(at + 1, digit);
                    let whole = end;
                    if bytes.get(end) == Some(&b'.') && class(end + 1) == Class::Digit {
                        end = run(end + 1, digit);
                    }
                    at = run(end, word);
                    let text = &bytes[start..end];
                    // Rules single out 0 and 1, also in text already written
                    if at > end || end - start > 18 || text[0] == b'0' || text == b"1" {
                        continue;
                    }
                    (start, end, if end == whole { 0xFE } else { 0xFD })
                }
            };
            if from == to || to - from > LONGEST {
                continue;
            }
            let text = &bytes[from..to];
            let quoted = kind == 0xFF;
            let same = |&at: &usize| {
                let other = &self.spans[at];
                other.quoted == quoted && &bytes[other.start..other.end] == text
            };
            let hole = self.first.iter().position(same).unwrap_or(self.first.len());
            if hole == holes::MAX {
                continue;
            }
            if hole == self.first.len() {
                self.first.push(self.spans.len());
            }
            let hole = hole as u8;
            self.spans.push(Span {
                start: from,
                end: to,
                hole,
                quoted,
            });
            self.key.extend_from_slice(&bytes[copied..start]);
            self.key.extend([kind, hole]);
            if lengths {
                self.key.push((to - from) as u8);
            }
            copied = at;
        }
        self.key
            .extend_from_slice(&bytes[copied.min(bytes.len())..]);
    }

    fn text<'a>(&self, sql: &'a str, hole: usize) -> &'a str {
        let span = &self.spans[self.first[hole]];
        &sql[span.start..span.end]
    }

    /// The literals in `mask`, each after its length.
    fn values(&self, sql: &str, mask: u64, into: &mut Vec<u8>) {
        into.clear();
        for hole in (0..self.first.len()).filter(|hole| mask >> hole & 1 == 1) {
            let text = self.text(sql, hole);
            into.push(text.len() as u8);
            into.extend_from_slice(text.as_bytes());
        }
    }

    fn all(&self) -> u64 {
        match self.first.len() {
            holes::MAX => u64::MAX,
            count => (1 << count) - 1,
        }
    }

    /// `sql` with other text in the holes outside `fixed`.
    fn probe(&self, sql: &str, fixed: u64, round: usize, lengths: bool) -> String {
        const LETTERS: &[u8] = b"zQ7a-Bk_3 xM:/.w%C,5@Rf9";
        let mut out = String::with_capacity(sql.len() + 64);
        let mut copied = 0;
        for span in &self.spans {
            out.push_str(&sql[copied..span.start]);
            copied = span.end;
            let text = &sql[span.start..span.end];
            if fixed >> span.hole & 1 == 1 {
                out.push_str(text);
                continue;
            }
            let shift = usize::from(span.hole) * 5 + round * 7 + 3;
            let longer = if lengths {
                0
            } else {
                usize::from(span.hole) / 4 + round
            };
            for (i, byte) in text
                .bytes()
                .chain(std::iter::repeat_n(b'5', longer))
                .enumerate()
            {
                out.push(char::from(match span.quoted {
                    true => LETTERS[(shift + i * (round + 1)) % LETTERS.len()],
                    false if byte == b'.' => byte,
                    false => b'2' + (usize::from(byte) + shift + i) as u8 % 8,
                }));
            }
        }
        out.push_str(&sql[copied..]);
        out
    }
}

enum Stored {
    Whole(Arc<Answer>),
    /// The statements, cut at their holes.
    Parts(Vec<(Vec<(String, u8)>, String)>),
}

impl Stored {
    fn fill(&self, shape: &Shape, sql: &str) -> Arc<Answer> {
        let statements = match self {
            Self::Whole(answer) => return Arc::clone(answer),
            Self::Parts(statements) => statements,
        };
        let filled = statements.iter().map(|(parts, tail)| {
            let size = parts
                .iter()
                .map(|(text, hole)| text.len() + shape.text(sql, usize::from(*hole)).len());
            let mut out = String::with_capacity(size.sum::<usize>() + tail.len());
            for (text, hole) in parts {
                out.push_str(text);
                out.push_str(shape.text(sql, usize::from(*hole)));
            }
            out.push_str(tail);
            out
        });
        Arc::new(Outcome::plain(filled.collect()))
    }
}

struct Entry {
    key: Box<[u8]>,
    count: usize,
    /// By the holes that matter, then by their text.
    answers: Vec<(u64, HashMap<Box<[u8]>, Stored>)>,
}

/// Keys are hashes already.
#[derive(Default)]
struct Identity(u64);

impl Hasher for Identity {
    fn write(&mut self, _: &[u8]) {}
    fn write_u64(&mut self, hash: u64) {
        self.0 = hash;
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

type Shard = HashMap<u64, Vec<Entry>, BuildHasherDefault<Identity>>;

/// Answers by query shape; see the module.
pub struct Reuse {
    shards: Vec<RwLock<Shard>>,
    /// Shapes per shard. A full shard is emptied.
    // ponytail: no LRU, whose bookkeeping would cost as much as a hit; add one if shapes churn
    capacity: usize,
    lengths: bool,
    seed: u64,
}

impl Reuse {
    /// Keeps about `capacity` shapes. `lengths`: the answer depends on how long literals are, as
    /// line breaking does.
    pub fn new(capacity: usize, lengths: bool) -> Self {
        Self {
            shards: (0..SHARDS).map(|_| RwLock::default()).collect(),
            capacity: capacity.div_ceil(SHARDS),
            lengths,
            seed: RandomState::new().hash_one(0) | 1,
        }
    }

    fn hash(&self, key: &[u8]) -> u64 {
        let fold = |a: u64, b: u64| {
            let product = u128::from(a) * u128::from(b);
            product as u64 ^ (product >> 64) as u64
        };
        let word = |bytes: &[u8]| {
            let mut word = [0; 8];
            word[..bytes.len()].copy_from_slice(bytes);
            u64::from_le_bytes(word)
        };
        let start = self.seed ^ key.len() as u64;
        let chunks = key.chunks_exact(16);
        let (low, high) = chunks.remainder().split_at(chunks.remainder().len().min(8));
        let last = fold(word(low) ^ self.seed, word(high) ^ 0x9E37_79B9_7F4A_7C15);
        let state = chunks.fold(start, |state, chunk| {
            fold(word(&chunk[..8]) ^ state, word(&chunk[8..]) ^ self.seed)
        });
        fold(state ^ last, 0xE703_7ED1_A0B4_28DB)
    }

    /// What `run` answers for `sql`, by way of an earlier answer if one holds.
    pub fn get(&self, sql: &str, run: Run<'_>) -> Arc<Answer> {
        thread_local! {
            static SCRATCH: std::cell::Cell<(Shape, Vec<u8>)> = std::cell::Cell::default();
        }
        // Taken, not borrowed: `run` may end up here again
        let (mut shape, mut values) = SCRATCH.take();
        shape.read(sql, self.lengths);
        let found = self.look_up(sql, &shape, &mut values, run);
        SCRATCH.set((shape, values));
        found
    }

    fn look_up(&self, sql: &str, shape: &Shape, values: &mut Vec<u8>, run: Run<'_>) -> Arc<Answer> {
        let hash = self.hash(&shape.key);
        let shard = &self.shards[hash as usize % SHARDS];
        let mut count = 0;
        {
            let shard = shard.read().unwrap_or_else(PoisonError::into_inner);
            let entries = shard.get(&hash);
            if let Some(entry) = entries.and_then(|e| e.iter().find(|e| *e.key == *shape.key)) {
                for (mask, answers) in &entry.answers {
                    shape.values(sql, *mask, values);
                    if let Some(stored) = answers.get(values.as_slice()) {
                        return stored.fill(shape, sql);
                    }
                }
                count = entry.count;
            }
        }
        let answer = Arc::new(run(sql, &[]));
        if count >= ANSWERS_PER_SHAPE {
            return answer;
        }
        // Most shapes never come back, so the first query of one costs no extra runs
        let (mask, stored) = match count {
            0 => None,
            _ => self.generalize(sql, shape, &answer, run),
        }
        .unwrap_or_else(|| (shape.all(), Stored::Whole(Arc::clone(&answer))));
        shape.values(sql, mask, values);
        let mut shard = shard.write().unwrap_or_else(PoisonError::into_inner);
        if shard.len() >= self.capacity && !shard.contains_key(&hash) {
            shard.clear();
        }
        let entries = shard.entry(hash).or_default();
        let at = entries
            .iter()
            .position(|e| *e.key == *shape.key)
            .unwrap_or_else(|| {
                entries.push(Entry {
                    key: shape.key.as_slice().into(),
                    count: 0,
                    answers: Vec::new(),
                });
                entries.len() - 1
            });
        let entry = &mut entries[at];
        entry.count += 1;
        let group = entry
            .answers
            .iter()
            .position(|(of, _)| *of == mask)
            .unwrap_or_else(|| {
                entry.answers.push((mask, HashMap::new()));
                entry.answers.len() - 1
            });
        entry.answers[group]
            .1
            .insert(values.as_slice().into(), stored);
        answer
    }

    /// The holes that mattered and the answer for any text in the others, if there is one.
    fn generalize(
        &self,
        sql: &str,
        shape: &Shape,
        answer: &Answer,
        run: Run<'_>,
    ) -> Option<(u64, Stored)> {
        if shape.spans.is_empty() || !answer.is_plain() {
            return None;
        }
        holes::take_read();
        let marked = run(sql, &shape.spans);
        let mask = holes::take_read();
        if mask == shape.all() || !marked.is_plain() {
            return None;
        }
        let statements = marked.into_result().ok()?;
        let stored = Stored::Parts(statements.iter().map(|sql| holes::split(sql)).collect());
        let holds = |shape: &Shape, sql: &str, answer: &Answer| {
            answer.is_plain() && stored.fill(shape, sql).replay() == answer.replay()
        };
        let probed = (0..PROBES).all(|round| {
            let sql = shape.probe(sql, mask, round, self.lengths);
            let mut other = Shape::default();
            other.read(&sql, self.lengths);
            other.key == shape.key && holds(&other, &sql, &run(&sql, &[]))
        });
        (holds(shape, sql, answer) && probed).then_some((mask, stored))
    }
}
