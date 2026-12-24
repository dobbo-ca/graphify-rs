//! Ported from slices/sort_test.go (GOSRC, Go 1.27.4, BSD-3-Clause). 13 Test funcs: 5 ported,
//! 8 not ported. `slices.Sort` and `slices.SortFunc` are driven through `gostd::sort::sort_func`
//! (`pdqsortCmpFunc`); `cmp.Compare` / `strings.Compare` become `Ord::cmp`.
//! - TestSortIntSlice, TestSortFuncIntSlice, TestSortStringSlice: ported through `sort_func`
//! - TestSortLarge_Random: ported; Go uses n = 1,000,000, or 10,000 under testing.Short(); this
//!   port uses the short size 10,000
//! - TestStability: ported against std `sort_by` (which graphify-rs uses for
//!   `slices.SortStableFunc`), Go's non-short n, m
//! - TestBinarySearch, TestBinarySearchFunc: not ported: graphify-rs does not call the function
//! - TestSortFloat64Slice: not ported: floats, graphify-go sorts no floats
//! - TestMinMax: not ported: slices.Min/Max/MinFunc/MaxFunc are not called by graphify-go
//! - TestMinMaxNaNs: not ported: slices.Min/Max with NaN floats, not called by graphify-go
//! - TestMinMaxPanics: not ported: slices.Min/Max panics on empty input, not called by graphify-go
//! - TestBinarySearchInts: not ported: graphify-rs does not call the function
//! - TestBinarySearchFloats: not ported: BinarySearch on floats with NaN, not called by graphify-go
//!
//! Random data uses a local splitmix64 generator (gostd has no third-party crates).

use gostd::sort;

const INTS: [i64; 13] = [
    74, 59, 238, -784, 9845, 959, 905, 0, 0, 42, 7586, -5467984, 7586,
];
const STRS: [&str; 8] = ["", "Hello", "foo", "bar", "foo", "f00", "%*&^*&^&", "***"];

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn int_n(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

// slices/sort_test.go:22
#[test]
fn test_sort_int_slice() {
    let mut data = INTS;
    sort::sort_func(&mut data, |a, b| a.cmp(b));
    assert!(data.is_sorted(), "sorted {INTS:?}\n   got {data:?}");
}

// slices/sort_test.go:31
#[test]
fn test_sort_func_int_slice() {
    let mut data = INTS;
    sort::sort_func(&mut data, |a, b| (a - b).cmp(&0));
    assert!(data.is_sorted(), "sorted {INTS:?}\n   got {data:?}");
}

// slices/sort_test.go:49
#[test]
fn test_sort_string_slice() {
    let mut data = STRS;
    sort::sort_func(&mut data, |a, b| a.cmp(b));
    assert!(data.is_sorted(), "sorted {STRS:?}\n   got {data:?}");
}

// slices/sort_test.go:58 (testing.Short() size)
#[test]
fn test_sort_large_random() {
    let n = 1_000_000 / 100;
    let mut rng = Rng(1);
    let mut data: Vec<i64> = (0..n).map(|_| rng.int_n(100) as i64).collect();
    assert!(!data.is_sorted(), "terrible rand.rand");
    sort::sort_func(&mut data, |a, b| a.cmp(b));
    assert!(data.is_sorted(), "sort didn't sort - 1M ints");
}

#[derive(Clone, Copy, Default)]
struct IntPair {
    a: usize,
    b: usize,
}

// Record initial order in B.
fn init_b(d: &mut [IntPair]) {
    for (i, p) in d.iter_mut().enumerate() {
        p.b = i;
    }
}

// InOrder checks if a-equal elements were not reordered.
fn in_order(d: &[IntPair]) -> bool {
    let (mut last_a, mut last_b) = (usize::MAX, 0);
    for p in d {
        if last_a != p.a {
            last_a = p.a;
            last_b = p.b;
            continue;
        }
        if p.b <= last_b {
            return false;
        }
        last_b = p.b;
    }
    true
}

// Pairs compare on a only.
fn pairs_sorted(d: &[IntPair]) -> bool {
    d.windows(2).all(|w| w[1].a >= w[0].a)
}

// slices/sort_test.go:118 (Go's non-short n, m), against std sort_by. Go's lastA starts at -1;
// usize::MAX is the same "no element yet" value.
#[test]
#[allow(clippy::unnecessary_sort_by)]
fn test_stability() {
    let (n, m) = (100000, 1000);
    let mut data = vec![IntPair::default(); n];
    let mut rng = Rng(4);
    let stable = |d: &mut [IntPair]| d.sort_by(|x, y| x.a.cmp(&y.a));

    // random distribution
    for p in data.iter_mut() {
        p.a = rng.int_n(m);
    }
    assert!(!pairs_sorted(&data), "terrible rand.rand");
    init_b(&mut data);
    stable(&mut data);
    assert!(pairs_sorted(&data), "Stable didn't sort {n} ints");
    assert!(in_order(&data), "Stable wasn't stable on {n} ints");

    // already sorted
    init_b(&mut data);
    stable(&mut data);
    assert!(
        pairs_sorted(&data),
        "Stable shuffled sorted {n} ints (order)"
    );
    assert!(
        in_order(&data),
        "Stable shuffled sorted {n} ints (stability)"
    );

    // sorted reversed
    let len = data.len();
    for (i, p) in data.iter_mut().enumerate() {
        p.a = len - i;
    }
    init_b(&mut data);
    stable(&mut data);
    assert!(pairs_sorted(&data), "Stable didn't sort {n} ints");
    assert!(in_order(&data), "Stable wasn't stable on {n} ints");
}
