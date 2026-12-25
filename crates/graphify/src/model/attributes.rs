//! The attributes of a [`Node`](super::Node).

use std::collections::BTreeMap;

use gostd::json::{EncodeState, Error as JsonError, Marshal};

use super::Text;

/// A small map in the order of its keys (#764). Most nodes have no attribute and a field or a
/// constant has one, for which a `BTreeMap` of strings takes about 600 bytes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Attributes(Vec<(Text, Text)>);

impl Attributes {
    pub const fn new() -> Attributes {
        Attributes(Vec::new())
    }

    fn find(&self, key: &str) -> Result<usize, usize> {
        self.0.binary_search_by(|(k, _)| k.as_str().cmp(key))
    }

    pub fn get(&self, key: &str) -> Option<&'static str> {
        self.find(key).ok().map(|i| self.0[i].1.as_str())
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.find(key).is_ok()
    }

    /// The last value of a key wins.
    pub fn insert(&mut self, key: impl Into<Text>, value: impl Into<Text>) {
        let (key, value) = (key.into(), value.into());
        match self.find(&key) {
            Ok(i) => self.0[i].1 = value,
            Err(i) => {
                self.0.reserve_exact(1);
                self.0.insert(i, (key, value));
            }
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<K: Into<Text>, V: Into<Text>> FromIterator<(K, V)> for Attributes {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(pairs: I) -> Attributes {
        let mut all = Attributes::new();
        for (k, v) in pairs {
            all.insert(k, v);
        }
        all
    }
}

/// As a `BTreeMap<String, String>`.
impl Marshal for Attributes {
    fn marshal_json(&self, e: &mut EncodeState) -> Result<(), JsonError> {
        let map: BTreeMap<String, Text> = self.0.iter().map(|&(k, v)| (k.into(), v)).collect();
        map.marshal_json(e)
    }

    fn is_empty_value(&self) -> bool {
        self.is_empty()
    }

    fn is_empty_container(&self) -> bool {
        self.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #764: the JSON and the order are those of a `BTreeMap<String, String>`.
    #[test]
    fn attributes_are_a_small_map() {
        let pairs = [("b", "1"), ("a", "<x>"), ("-", "dash"), ("b", "2")];
        let map: BTreeMap<String, String> = pairs.map(|(k, v)| (k.into(), v.into())).into();
        let all: Attributes = pairs.into_iter().collect();
        let list: Vec<_> = all.iter().collect();
        let want: Vec<_> = map.iter().map(|(k, v)| (&**k, &**v)).collect();
        assert_eq!(list, want);
        assert_eq!(
            (all.get("b"), all.get("c"), all.len()),
            (Some("2"), None, 3)
        );
        let json = gostd::json::marshal(&map).unwrap();
        assert_eq!(gostd::json::marshal(&all).unwrap(), json);
        assert_eq!(size_of::<super::super::Node>(), 72);
        assert_eq!(size_of::<super::super::Edge>(), 72);
    }
}
