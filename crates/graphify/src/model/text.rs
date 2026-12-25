//! The string of a [`Node`](super::Node) or [`Edge`](super::Edge) field.

use std::borrow::Borrow;
use std::cell::Cell;
use std::collections::HashSet;
use std::fmt;
use std::hash::{BuildHasher, Hash, Hasher, RandomState};
use std::ops::Deref;
use std::sync::{LazyLock, Mutex, PoisonError};

use gostd::json::{DecodeState, EncodeState, Error as JsonError, Marshal, Unmarshal};

/// A string that the process holds once (#764): ids, labels and paths repeat over nodes and
/// edges, and a Go string copy shares its bytes. A copy is two words and allocates nothing.
// ponytail: a text is never freed, as a [`File`](super::File) code is not. A long `serve` or
// `watch` grows by its new strings only: 1.2 MB for each new project of 14k nodes (a loaded graph
// of it is about 40 MB), nothing for one it loads again, under 1 KB for an edit that renames ten
// functions. If that is ever too much, count the references and drop the unused at a flush.
#[derive(Clone, Copy, Default, Eq, PartialOrd, Ord)]
pub struct Text(&'static str);

/// One part of the table; a thread locks only the part its string hashes to.
#[derive(Default)]
struct Shard {
    known: HashSet<&'static str>,
    /// What is left of the last block, so that a short string needs no allocation of its own.
    free: &'static mut [u8],
}

const SHARDS: usize = 64;
const BLOCK: usize = 16 << 10;

static TABLE: LazyLock<(RandomState, Vec<Mutex<Shard>>)> = LazyLock::new(|| {
    let shards = (0..SHARDS).map(|_| Mutex::default()).collect();
    (RandomState::new(), shards)
});

/// The last texts of one thread by hash. Many threads ask for the same few strings (a file path,
/// "code") at once, and would wait for each other's lock.
const RECENT: usize = 1024;
thread_local! {
    static LAST: [Cell<&'static str>; RECENT] = const { [const { Cell::new("") }; RECENT] };
}

impl Shard {
    /// The one copy of `s`.
    fn own(&mut self, s: &str) -> &'static str {
        if let Some(&own) = self.known.get(s) {
            return own;
        }
        let own = self.add(s);
        self.known.insert(own);
        own
    }

    fn add(&mut self, s: &str) -> &'static str {
        if s.len() > self.free.len() {
            if s.len() > BLOCK / 8 {
                return Box::leak(s.into());
            }
            self.free = Box::leak(vec![0; BLOCK].into_boxed_slice());
        }
        let (own, rest) = std::mem::take(&mut self.free).split_at_mut(s.len());
        self.free = rest;
        own.copy_from_slice(s.as_bytes());
        std::str::from_utf8(own).expect("a copy of a str")
    }
}

impl Text {
    pub const EMPTY: Text = Text("");

    pub fn as_str(self) -> &'static str {
        self.0
    }
}

impl From<&str> for Text {
    fn from(s: &str) -> Text {
        if s.is_empty() {
            return Text("");
        }
        let (hasher, shards) = &*TABLE;
        let hash = hasher.hash_one(s) as usize;
        LAST.with(|last| {
            let last = &last[hash / SHARDS % RECENT];
            if last.get() != s {
                last.set(
                    shards[hash % SHARDS]
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .own(s),
                );
            }
            Text(last.get())
        })
    }
}

impl From<String> for Text {
    fn from(s: String) -> Text {
        s.as_str().into()
    }
}

impl From<&String> for Text {
    fn from(s: &String) -> Text {
        s.as_str().into()
    }
}

impl From<Text> for String {
    fn from(s: Text) -> String {
        s.0.to_owned()
    }
}

impl Deref for Text {
    type Target = str;
    fn deref(&self) -> &str {
        self.0
    }
}

impl AsRef<str> for Text {
    fn as_ref(&self) -> &str {
        self.0
    }
}

impl Borrow<str> for Text {
    fn borrow(&self) -> &str {
        self.0
    }
}

/// As `str`, for the lookup by `&str` in a map with `Text` keys.
impl Hash for Text {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

/// One text is at one place, so the bytes need no look.
impl PartialEq for Text {
    fn eq(&self, other: &Text) -> bool {
        self.0.len() == other.0.len() && (self.0.is_empty() || std::ptr::eq(self.0, other.0))
    }
}

macro_rules! eq_str {
    ($($t:ty),*) => {$(
        impl PartialEq<$t> for Text {
            fn eq(&self, other: &$t) -> bool {
                *self.0 == **other
            }
        }
        impl PartialEq<Text> for $t {
            fn eq(&self, other: &Text) -> bool {
                **self == *other.0
            }
        }
    )*};
}
eq_str!(&str, String);

impl PartialEq<str> for Text {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.0, f)
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.0, f)
    }
}

impl Marshal for Text {
    fn marshal_json(&self, e: &mut EncodeState) -> Result<(), JsonError> {
        e.write_string(self.0.as_bytes());
        Ok(())
    }

    fn is_empty_value(&self) -> bool {
        self.0.is_empty()
    }
}

impl Unmarshal for Text {
    const GO_TYPE: &'static str = "string";

    fn unmarshal_json(&mut self, d: &mut DecodeState<'_>) -> Result<(), JsonError> {
        if let Some(s) = d.read_string()? {
            *self = s.as_str().into();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #764: one text has one address, also from other threads and over the block edges.
    #[test]
    fn equal_texts_share_their_bytes() {
        let texts = |salt: usize| -> Vec<Text> {
            (0..5000)
                .map(|i| format!("text_{}", (i + salt) % 5000))
                .chain(["x".repeat(BLOCK), String::new()])
                .map(Text::from)
                .collect()
        };
        let all: Vec<Vec<Text>> = std::thread::scope(|s| {
            let run: Vec<_> = (0..4).map(|n| s.spawn(move || texts(n * 1000))).collect();
            run.into_iter().map(|t| t.join().unwrap()).collect()
        });
        for list in &all {
            for t in list {
                let again = Text::from(t.as_str());
                assert!(*t == again && std::ptr::eq(t.as_str(), again.as_str()) || t.is_empty());
            }
        }
        assert_eq!(all[1][0], "text_1000");
        assert_eq!(all[0][1000], all[1][0]);
        assert_ne!(all[0][0], all[1][0]);
        let known: HashSet<Text> = all[0].iter().copied().collect();
        assert!(known.contains("text_4999") && !known.contains("text_5000"));
        assert_eq!(known.len(), 5002);
    }
}
