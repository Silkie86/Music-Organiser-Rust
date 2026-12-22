//! Finding a file in a long list by its path without keeping every path a second time: a plan can hold 200,000 files,
//! and a map keyed by their paths takes as much memory as the plan itself. Twelve bytes and a bit a file instead.

use std::hash::{DefaultHasher, Hash, Hasher};

/// Where each path of a list is, by a number worked out from its key.
#[derive(Clone, Debug, Default)]
pub struct Index(Vec<(u64, u32)>);

fn number(key: &str) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

impl Index {
    /// From each path's key (`mo_formats::case::key`, say), in the list's order.
    pub fn new(keys: impl Iterator<Item = String>) -> Index {
        let mut all: Vec<(u64, u32)> = keys.zip(0u32..).map(|(k, i)| (number(&k), i)).collect();
        all.sort_unstable();
        Index(all)
    }

    /// The place in the list of the path with this key, asking `is` whether the one found really is it (two paths can
    /// share a number). The first in the list, should it have several.
    pub fn find(&self, key: &str, is: impl Fn(usize) -> bool) -> Option<usize> {
        let n = number(key);
        let from = self.0.partition_point(|&(h, _)| h < n);
        self.0[from..].iter().take_while(|&&(h, _)| h == n).map(|&(_, i)| i as usize).find(|&i| is(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_found_by_its_key() {
        let list = ["b", "a", "c", "a"];
        let index = Index::new(list.iter().map(|s| (*s).to_owned()));
        assert_eq!(index.find("a", |i| list[i] == "a"), Some(1));
        assert_eq!(index.find("c", |i| list[i] == "c"), Some(2));
        assert_eq!(index.find("d", |i| list[i] == "d"), None);
        // Another path with the same number isn't taken for it.
        assert_eq!(index.find("a", |_| false), None);
    }
}
