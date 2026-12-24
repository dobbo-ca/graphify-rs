//! Port of upstream `_minhash.py` (0.9.126): datasketch-style MinHash and band LSH. SHA-1 and
//! numpy's `RandomState(1)` are written out so the candidate pairs are upstream's.

pub(super) const NUM_PERM: usize = 128;

/// Upstream `_optimal_lsh_params(0.7, 128)`.
pub(super) const BANDS: usize = 14;
pub(super) const ROWS: usize = 9;

/// The Mersenne prime of the hash family.
const MP: u64 = (1 << 61) - 1;

/// The first four bytes (little endian) of the SHA-1 of `m`, for an `m` of one block: a
/// shingle is at most three chars.
pub(super) fn sha1_32(m: &[u8]) -> u32 {
    assert!(m.len() < 56, "one SHA-1 block");
    let mut block = [0u8; 64];
    block[..m.len()].copy_from_slice(m);
    block[m.len()] = 0x80;
    block[56..].copy_from_slice(&(m.len() as u64 * 8).to_be_bytes());
    let mut w = [0u32; 80];
    for (i, c) in block.as_chunks::<4>().0.iter().enumerate() {
        w[i] = u32::from_be_bytes(*c);
    }
    for i in 16..80 {
        w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
    }
    let h0 = 0x6745_2301u32;
    let [mut a, mut b, mut c, mut d, mut e] =
        [h0, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    for (i, &wi) in w.iter().enumerate() {
        let (f, k) = match i {
            0..20 => ((b & c) | (!b & d), 0x5A82_7999),
            20..40 => (b ^ c ^ d, 0x6ED9_EBA1),
            40..60 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
            _ => (b ^ c ^ d, 0xCA62_C1D6),
        };
        let t = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(wi);
        (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
    }
    h0.wrapping_add(a).swap_bytes()
}

/// MT19937 seeded with 1, as 64-bit draws (high word first) under numpy's 61-bit mask. The
/// rejection of a draw above the range is left out: its odds are 2^-60.
fn draws() -> impl Iterator<Item = u64> {
    let mut s = [0u32; 624];
    s[0] = 1;
    for i in 1..624 {
        s[i] = 1_812_433_253u32
            .wrapping_mul(s[i - 1] ^ (s[i - 1] >> 30))
            .wrapping_add(i as u32);
    }
    // One twist: the 512 words read here are fewer than the state holds.
    for i in 0..624 {
        let y = (s[i] & 0x8000_0000) | (s[(i + 1) % 624] & 0x7fff_ffff);
        s[i] = s[(i + 397) % 624] ^ (y >> 1) ^ ((y & 1) * 0x9908_b0df);
    }
    let temper = |mut y: u32| {
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        u64::from(y ^ (y >> 18))
    };
    (0..312).map(move |i| ((temper(s[2 * i]) << 32) | temper(s[2 * i + 1])) & MP)
}

/// The permutations' `(a, b)` coefficients.
pub(super) struct Hasher(Vec<(u64, u64)>);

impl Hasher {
    pub(super) fn new() -> Hasher {
        let d: Vec<u64> = draws().take(2 * NUM_PERM).collect();
        let (a, b) = d.split_at(NUM_PERM);
        Hasher(a.iter().zip(b).map(|(&a, &b)| (a + 1, b)).collect())
    }

    /// The signature of `shingles`.
    pub(super) fn signature<'a>(&self, shingles: impl Iterator<Item = &'a [u8]>) -> Vec<u64> {
        let mut sig = vec![u64::from(u32::MAX); NUM_PERM];
        for s in shingles {
            let hv = u64::from(sha1_32(s));
            for (min, &(a, b)) in sig.iter_mut().zip(&self.0) {
                let h = a.wrapping_mul(hv).wrapping_add(b) % MP;
                *min = (*min).min(h & u64::from(u32::MAX));
            }
        }
        sig
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Values of upstream `_minhash.py` under numpy.
    #[test]
    fn test_minhash_matches_upstream() {
        let d: Vec<u64> = draws().take(131).collect();
        assert_eq!(d[0] + 1, 775_169_054_918_279_404);
        assert_eq!(d[128], 2_290_593_402_415_132_572);
        assert_eq!(d[130], 1_581_979_269_522_776_948);
        assert_eq!(
            Hasher::new().signature([b"abc".as_slice()].into_iter())[..4],
            [2_134_366_058, 1_768_375_134, 291_926_927, 1_428_977_732]
        );
    }
}
