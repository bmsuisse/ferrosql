use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hash, Hasher};

/// A map with a multiplicative hash, for small trusted keys, as in the tokenizer's tables:
/// SipHash dominates their lookups.
pub type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;
pub type FastSet<T> = HashSet<T, BuildHasherDefault<FastHasher>>;

/// The `FxHash` of rustc.
#[derive(Default)]
pub struct FastHasher(u64);

impl Hasher for FastHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    #[inline]
    fn write_u64(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_u128(&mut self, word: u128) {
        self.write_u64(word as u64);
        self.write_u64((word >> 64) as u64);
    }

    #[inline]
    fn write_u32(&mut self, word: u32) {
        self.write_u64(word.into());
    }

    #[inline]
    fn write_u16(&mut self, word: u16) {
        self.write_u64(word.into());
    }

    #[inline]
    fn write_u8(&mut self, byte: u8) {
        self.write_u64(byte.into());
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrieResult {
    Failed,
    Prefix,
    Exists,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Trie<K: Eq + Hash = char> {
    pub terminal: bool,
    pub children: FastMap<K, Trie<K>>,
}

impl<K: Eq + Hash> Default for Trie<K> {
    fn default() -> Self {
        Self {
            terminal: false,
            children: FastMap::default(),
        }
    }
}

pub fn new_trie<I, S>(keywords: I) -> Trie<char>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut trie = Trie::default();
    for keyword in keywords {
        insert(&mut trie, keyword.as_ref().chars());
    }
    trie
}

pub fn insert<K, I>(trie: &mut Trie<K>, keyword: I)
where
    K: Eq + Hash,
    I: IntoIterator<Item = K>,
{
    let mut node = trie;
    for token in keyword {
        node = node.children.entry(token).or_default();
    }
    node.terminal = true;
}

pub fn new_trie_from_sequences<K, I, S>(keywords: I, existing: Option<Trie<K>>) -> Trie<K>
where
    K: Eq + Hash,
    I: IntoIterator<Item = S>,
    S: IntoIterator<Item = K>,
{
    let mut trie = existing.unwrap_or_default();
    for keyword in keywords {
        insert(&mut trie, keyword);
    }
    trie
}

pub fn in_trie<'a>(trie: &'a Trie<char>, key: &str) -> (TrieResult, &'a Trie<char>) {
    if key.is_empty() {
        return (TrieResult::Failed, trie);
    }
    let mut node = trie;
    for ch in key.chars() {
        match node.children.get(&ch) {
            Some(next) => node = next,
            None => return (TrieResult::Failed, node),
        }
    }
    if node.terminal {
        (TrieResult::Exists, node)
    } else {
        (TrieResult::Prefix, node)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn doctest_examples() {
        let trie = new_trie(["bla", "foo", "blab"]);
        assert!(trie.children[&'b'].children[&'l'].children[&'a'].terminal);
        let cat = new_trie(["cat"]);
        assert_eq!(in_trie(&cat, "bob").0, TrieResult::Failed);
        assert_eq!(in_trie(&cat, "ca").0, TrieResult::Prefix);
        assert_eq!(in_trie(&cat, "cat").0, TrieResult::Exists);
    }
    #[test]
    fn generic_sequences_and_existing_trie() {
        let existing = new_trie_from_sequences([vec!["a", "b"]], None);
        let trie = new_trie_from_sequences([vec!["a", "c"]], Some(existing));
        assert!(trie.children["a"].children["b"].terminal);
        assert!(trie.children["a"].children["c"].terminal);
    }
}
