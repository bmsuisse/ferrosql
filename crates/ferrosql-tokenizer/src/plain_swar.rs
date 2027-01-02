//! Portable safe `u64` SWAR byte scanners and flat open-addressed keyword lookup for `plain.rs`.

use crate::tokens::TokenType;

const HIGH: u64 = 0x8080_8080_8080_8080;
const SPACE_WORD: u64 = 0x2020_2020_2020_2020;

#[inline]
const fn splat(b: u8) -> u64 {
    u64::from_le_bytes([b; 8])
}

#[inline]
fn has_zero_byte(x: u64) -> u64 {
    x.wrapping_sub(splat(1)) & !x & HIGH
}

#[inline]
fn in_ascii_range(w: u64, lo: u8, hi: u8) -> u64 {
    let ge_lo = (w | HIGH).wrapping_sub(splat(lo)) & HIGH;
    let le_hi = !w.wrapping_add(splat(127 - hi)) & HIGH;
    ge_lo & le_hi
}

#[inline]
fn eq_ascii_byte(w: u64, c: u8) -> u64 {
    let d = (w & !HIGH) ^ splat(c);
    !(d | HIGH).wrapping_sub(splat(1)) & HIGH
}

/// Index of the first byte other than ASCII space (`b' '`), or `bytes.len()`.
#[inline]
pub(crate) fn find_non_space_swar(bytes: &[u8]) -> usize {
    let (chunks, rem) = bytes.as_chunks::<8>();
    for (i, &chunk) in chunks.iter().enumerate() {
        let diff = u64::from_le_bytes(chunk) ^ SPACE_WORD;
        if diff != 0 {
            return i * 8 + (diff.trailing_zeros() / 8) as usize;
        }
    }
    chunks.len() * 8 + rem.iter().position(|&b| b != b' ').unwrap_or(rem.len())
}

/// Index of the first byte not in `[A-Za-z0-9_]`, or `bytes.len()`.
#[inline]
pub(crate) fn find_word_end_swar(bytes: &[u8]) -> usize {
    let (chunks, rem) = bytes.as_chunks::<8>();
    for (i, &chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(chunk);
        let ascii = !w & HIGH;
        let lo7 = w & !HIGH;
        let alpha = in_ascii_range(lo7 | splat(0x20), b'a', b'z');
        let digit = in_ascii_range(lo7, b'0', b'9');
        let under = eq_ascii_byte(w, b'_');
        let non_word = !(ascii & (alpha | digit | under)) & HIGH;
        if non_word != 0 {
            return i * 8 + (non_word.trailing_zeros() / 8) as usize;
        }
    }
    chunks.len() * 8
        + rem
            .iter()
            .position(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
            .unwrap_or(rem.len())
}

/// Index of the first `end`, `\\`, `\n`, or non-ASCII byte.
#[inline]
pub(crate) fn find_quote_stop_swar(bytes: &[u8], end: u8) -> Option<usize> {
    let (chunks, rem) = bytes.as_chunks::<8>();
    let end_v = splat(end);
    let slash_v = splat(b'\\');
    let nl_v = splat(b'\n');
    for (i, &chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(chunk);
        let hit = (w & HIGH)
            | has_zero_byte(w ^ end_v)
            | has_zero_byte(w ^ slash_v)
            | has_zero_byte(w ^ nl_v);
        if hit != 0 {
            return Some(i * 8 + (hit.trailing_zeros() / 8) as usize);
        }
    }
    rem.iter()
        .position(|&b| b == end || b == b'\\' || b == b'\n' || b >= 128)
        .map(|off| chunks.len() * 8 + off)
}

/// Index of the first `\n`, optional `\r`, or non-ASCII byte.
#[inline]
pub(crate) fn find_comment_stop_swar(bytes: &[u8], nl_only: bool) -> Option<usize> {
    let (chunks, rem) = bytes.as_chunks::<8>();
    let nl_v = splat(b'\n');
    let cr_v = splat(b'\r');
    for (i, &chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(chunk);
        let cr = if nl_only { 0 } else { has_zero_byte(w ^ cr_v) };
        let hit = (w & HIGH) | has_zero_byte(w ^ nl_v) | cr;
        if hit != 0 {
            return Some(i * 8 + (hit.trailing_zeros() / 8) as usize);
        }
    }
    rem.iter()
        .position(|&b| b == b'\n' || (!nl_only && b == b'\r') || b >= 128)
        .map(|off| chunks.len() * 8 + off)
}

/// Index of the first `*`, `/`, `\n`, `\r`, or non-ASCII byte (single-line ASCII block comment).
#[inline]
pub(crate) fn find_block_comment_stop_swar(bytes: &[u8]) -> Option<usize> {
    let (chunks, rem) = bytes.as_chunks::<8>();
    let star_v = splat(b'*');
    let slash_v = splat(b'/');
    let nl_v = splat(b'\n');
    let cr_v = splat(b'\r');
    for (i, &chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(chunk);
        let hit = (w & HIGH)
            | has_zero_byte(w ^ star_v)
            | has_zero_byte(w ^ slash_v)
            | has_zero_byte(w ^ nl_v)
            | has_zero_byte(w ^ cr_v);
        if hit != 0 {
            return Some(i * 8 + (hit.trailing_zeros() / 8) as usize);
        }
    }
    rem.iter()
        .position(|&b| matches!(b, b'*' | b'/' | b'\n' | b'\r') || b >= 128)
        .map(|off| chunks.len() * 8 + off)
}

/// A word of up to 16 ASCII letters, digits and underscores, case-folded via `& 0xDF`.
#[inline]
pub(crate) fn pack(word: &[u8]) -> u128 {
    let mut bytes = [0u8; 16];
    bytes[..word.len()].copy_from_slice(word);
    u128::from_le_bytes(bytes) & u128::from_le_bytes([0xDF; 16])
}

/// What a word is, and the characters after it that make it part of something longer.
#[derive(Clone, Copy)]
pub(crate) struct Word {
    pub(crate) token_type: TokenType,
    pub(crate) special: bool,
    pub(crate) follow: u128,
}

/// Power-of-2 open-addressed table for packed ASCII keywords (≤ 16 bytes), matching `compact.rs`.
#[derive(Clone, Default)]
pub(crate) struct Words {
    slots: Vec<u16>,
    entries: Vec<(u128, Word)>,
    mask: usize,
}

impl Words {
    pub(crate) fn from_entries(entries: Vec<(u128, Word)>) -> Self {
        if entries.is_empty() {
            return Self::default();
        }
        let size = (entries.len() * 2).next_power_of_two().max(16);
        let mask = size - 1;
        let mut slots = vec![u16::MAX; size];
        let mut stored = Vec::with_capacity(entries.len());
        for (key, word) in entries {
            let idx = stored.len() as u16;
            stored.push((key, word));
            let mut slot = hash_u128(key) & mask;
            while slots[slot] != u16::MAX {
                slot = (slot + 1) & mask;
            }
            slots[slot] = idx;
        }
        Self {
            slots,
            entries: stored,
            mask,
        }
    }

    #[inline]
    pub(crate) fn get(&self, key: u128) -> Option<&Word> {
        if self.slots.is_empty() {
            return None;
        }
        let mut slot = hash_u128(key) & self.mask;
        loop {
            let idx = self.slots[slot];
            if idx == u16::MAX {
                return None;
            }
            let entry = &self.entries[usize::from(idx)];
            if entry.0 == key {
                return Some(&entry.1);
            }
            slot = (slot + 1) & self.mask;
        }
    }
}

#[inline]
fn hash_u128(key: u128) -> usize {
    let lo = key as u64;
    let hi = (key >> 64) as u64;
    ((lo ^ hi).wrapping_mul(0x517c_c1b7_2722_0a95) >> 32) as usize
}
