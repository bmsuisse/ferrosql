use std::collections::HashMap;
use std::hash::Hash;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrieResult {
    Failed,
    Prefix,
    Exists,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Trie<K: Eq + Hash = char> {
    pub(crate) terminal: bool,
    pub(crate) children: HashMap<K, Trie<K>>,
}

impl<K: Eq + Hash> Default for Trie<K> {
    fn default() -> Self {
        Self {
            terminal: false,
            children: HashMap::new(),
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
