use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrieResult { Failed, Prefix, Exists }

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Trie { pub(crate) terminal: bool, pub(crate) children: HashMap<char, Trie> }

pub fn new_trie<I, S>(keywords: I) -> Trie where I: IntoIterator<Item=S>, S: AsRef<str> {
    let mut trie = Trie::default();
    for keyword in keywords {
        let mut node = &mut trie;
        for ch in keyword.as_ref().chars() { node = node.children.entry(ch).or_default(); }
        node.terminal = true;
    }
    trie
}

pub fn in_trie<'a>(trie: &'a Trie, key: &str) -> (TrieResult, &'a Trie) {
    if key.is_empty() { return (TrieResult::Failed, trie); }
    let mut node = trie;
    for ch in key.chars() {
        match node.children.get(&ch) { Some(next) => node = next, None => return (TrieResult::Failed, node) }
    }
    if node.terminal { (TrieResult::Exists, node) } else { (TrieResult::Prefix, node) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn doctest_examples() {
        let trie = new_trie(["bla", "foo", "blab"]);
        assert!(trie.children[&'b'].children[&'l'].children[&'a'].terminal);
        let cat = new_trie(["cat"]);
        assert_eq!(in_trie(&cat, "bob").0, TrieResult::Failed);
        assert_eq!(in_trie(&cat, "ca").0, TrieResult::Prefix);
        assert_eq!(in_trie(&cat, "cat").0, TrieResult::Exists);
    }
}
