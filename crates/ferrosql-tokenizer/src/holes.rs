//! Literals whose text may vary between queries that share one plan of parsing and writing.
//!
//! A [`Text::hole`](crate::tokens::Text::hole) keeps its text, but every read of it is recorded
//! here. A literal nobody read cannot have changed what the parser or the generator did, so the
//! result holds for any other text in its place. The generator writes such a literal as a
//! [`mark`] in place of its text, and only inside [`writing`].

use std::cell::Cell;

/// Hole numbers are bits of the set of holes read.
pub const MAX: usize = u64::BITS as usize;

/// Private use characters, which input with holes must not contain: see [`LEAD_BYTE`].
const FIRST_MARK: u32 = 0xF_0000;
const FILLER: char = '\u{F_F000}';
/// The first UTF-8 byte of every mark.
pub const LEAD_BYTE: u8 = 0xF3;

/// A literal of the SQL: the bytes of its text, without quotes, and its hole.
#[derive(Clone, Copy, Debug)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub hole: u8,
    pub quoted: bool,
}

thread_local! {
    static READ: Cell<u64> = const { Cell::new(0) };
    static WRITING: Cell<bool> = const { Cell::new(false) };
}

pub fn read(hole: u8) {
    READ.set(READ.get() | 1 << hole);
}

/// The holes read on this thread since the last call.
pub fn take_read() -> u64 {
    READ.take()
}

/// Runs `fun`, in which unread holes are written as marks.
pub fn writing<T>(fun: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            WRITING.set(false);
        }
    }
    WRITING.set(true);
    let _reset = Reset;
    fun()
}

/// As many characters as the text has, so that line breaking by width stays the same.
pub(crate) fn mark(hole: u8, len: usize) -> Option<String> {
    let mark = char::from_u32(FIRST_MARK + u32::from(hole)).filter(|_| WRITING.get())?;
    let filler = std::iter::repeat_n(FILLER, len.saturating_sub(1));
    Some(std::iter::once(mark).chain(filler).collect())
}

/// `sql` cut at its marks: the text before each with its hole, then the text after the last.
pub fn split(sql: &str) -> (Vec<(String, u8)>, String) {
    let (mut found, mut text) = (Vec::new(), String::new());
    for c in sql.chars() {
        match (c as u32).checked_sub(FIRST_MARK) {
            Some(hole) if hole < MAX as u32 => found.push((std::mem::take(&mut text), hole as u8)),
            _ if c == FILLER => {}
            _ => text.push(c),
        }
    }
    (found, text)
}
