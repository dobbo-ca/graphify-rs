//! `HashMap` and `HashSet` with a seeded multiply-fold hasher, for the indexes of the extractors,
//! of the resolver and of the graph: SipHash was a third of the instructions of a C++ resolve (#371).
//!
//! The keys come from the corpus, so the hasher stays keyed: a seed from the OS, and another one
//! for each map, so that one map filled in the order of another does not degrade. It is not a
//! proven defence against chosen keys, as SipHash is.

use std::cell::Cell;
use std::hash::{BuildHasher, Hasher, RandomState};

pub(crate) type HashMap<K, V> = std::collections::HashMap<K, V, Seeded>;
pub(crate) type HashSet<T> = std::collections::HashSet<T, Seeded>;

/// The seeds of one map.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seeded(u64, u64);

impl Default for Seeded {
    fn default() -> Seeded {
        // Per thread, as `RandomState`: one shared counter is slow when each worker makes maps.
        thread_local! {
            static KEYS: Cell<(u64, u64)> = {
                let os = RandomState::new();
                Cell::new((os.hash_one(0u8), os.hash_one(1u8)))
            };
        }
        let (a, b) = KEYS.get();
        KEYS.set((a.wrapping_add(0x9E37_79B9_7F4A_7C15), b));
        // The multiplier is odd, so it is never zero.
        Seeded(a, b | 1)
    }
}

impl BuildHasher for Seeded {
    type Hasher = Fold;
    fn build_hasher(&self) -> Fold {
        Fold(self.0, self.1)
    }
}

pub(crate) struct Fold(u64, u64);

/// The 128-bit product of `a` and `b`, folded to 64 bits.
fn fold(a: u64, b: u64) -> u64 {
    let r = u128::from(a) * u128::from(b);
    (r as u64) ^ ((r >> 64) as u64)
}

impl Hasher for Fold {
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.0 = fold(self.0 ^ u64::from_le_bytes(*w), self.1);
        }
        if !rest.is_empty() {
            let mut w = [0; 8];
            w[..rest.len()].copy_from_slice(rest);
            self.0 = fold(self.0 ^ u64::from_le_bytes(w), self.1);
        }
        // A zero byte at the end is not the padding.
        self.0 ^= bytes.len() as u64;
    }

    fn write_u8(&mut self, n: u8) {
        self.write_u64(n.into());
    }

    fn write_u32(&mut self, n: u32) {
        self.write_u64(n.into());
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = fold(self.0 ^ n, self.1);
    }

    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }

    fn finish(&self) -> u64 {
        fold(self.0, self.1 ^ 0xA076_1D64_78BD_642F)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_that_differ_in_length_or_split_hash_apart() {
        let s = Seeded::default();
        let keys = ["", "\0", "a", "a\0", "abcdefgh", "abcdefgh\0", "abcdefghi"];
        let hashes: HashSet<u64> = keys.iter().map(|k| s.hash_one(k)).collect();
        assert_eq!(hashes.len(), keys.len());
        assert_ne!(s.hash_one(("ab", "c")), s.hash_one(("a", "bc")));
        assert_ne!(s.hash_one("a"), Seeded::default().hash_one("a"));
    }
}
