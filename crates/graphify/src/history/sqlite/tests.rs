//! Reads back what the writer wrote, with a reader of its own.

use super::*;

fn varint_at(b: &[u8], at: &mut usize) -> u64 {
    let mut v = 0u64;
    for i in 0..9 {
        let byte = b[*at];
        *at += 1;
        if i == 8 {
            return (v << 8) | u64::from(byte);
        }
        v = (v << 7) | u64::from(byte & 0x7f);
        if byte < 0x80 {
            break;
        }
    }
    v
}

fn be(b: &[u8]) -> u64 {
    b.iter().fold(0, |a, &c| (a << 8) | u64::from(c))
}

struct Db<'a> {
    bytes: &'a [u8],
    interior: usize,
    overflow: usize,
}

impl Db<'_> {
    fn page(&self, n: u64) -> &[u8] {
        let at = (n as usize - 1) * PAGE;
        &self.bytes[at..at + PAGE]
    }

    fn payload(&mut self, page: u64, at: &mut usize, len: usize, max: usize) -> Vec<u8> {
        let min = (PAGE - 12) * 32 / 255 - 23;
        let k = min + len.saturating_sub(min) % (PAGE - 4);
        let local = if len <= max {
            len
        } else if k <= max {
            k
        } else {
            min
        };
        let mut out = self.page(page)[*at..*at + local].to_vec();
        *at += local;
        if local < len {
            let mut next = be(&self.page(page)[*at..*at + 4]);
            while next != 0 {
                self.overflow += 1;
                let p = self.page(next);
                let take = (len - out.len()).min(PAGE - 4);
                out.extend_from_slice(&p[4..4 + take]);
                next = be(&p[..4]);
            }
        }
        assert_eq!(out.len(), len);
        out
    }

    /// In order: `(rowid, record)` of a table, `(0, record)` of an index.
    fn walk(&mut self, n: u64, out: &mut Vec<(u64, Vec<Sql>)>) {
        let start = if n == 1 { 100 } else { 0 };
        let p = self.page(n);
        let kind = p[start];
        let cells = be(&p[start + 3..start + 5]) as usize;
        let interior = kind == TABLE_INTERIOR || kind == INDEX_INTERIOR;
        let head = if interior { 12 } else { 8 };
        let right = be(&p[start + 8..start + 12]);
        let offsets: Vec<usize> = (0..cells)
            .map(|i| be(&p[start + head + 2 * i..start + head + 2 * i + 2]) as usize)
            .collect();
        if interior {
            self.interior += 1;
            assert!(cells > 0, "an interior page needs a cell");
        }
        for mut at in offsets {
            if interior {
                let child = be(&self.page(n)[at..at + 4]);
                at += 4;
                let before = out.len();
                self.walk(child, out);
                if kind == TABLE_INTERIOR {
                    let key = varint_at(self.page(n), &mut at);
                    assert!(out.len() > before);
                    assert_eq!(out.last().unwrap().0, key);
                    continue;
                }
            }
            let len = varint_at(self.page(n), &mut at) as usize;
            let (rowid, max) = if kind == TABLE_LEAF {
                (varint_at(self.page(n), &mut at), PAGE - 35)
            } else {
                (0, (PAGE - 12) * 64 / 255 - 23)
            };
            let payload = self.payload(n, &mut at, len, max);
            out.push((rowid, decode(&payload)));
        }
        if interior {
            self.walk(right, out);
        }
    }
}

fn decode(b: &[u8]) -> Vec<Sql> {
    let mut at = 0;
    let header = varint_at(b, &mut at) as usize;
    let mut types = Vec::new();
    while at < header {
        types.push(varint_at(b, &mut at));
    }
    types
        .into_iter()
        .map(|t| match t {
            0 => Sql::Null,
            8 => Sql::Int(0),
            9 => Sql::Int(1),
            1..=6 => {
                let len = [1, 2, 3, 4, 6, 8][t as usize - 1];
                let shift = 64 - 8 * len;
                let v = (be(&b[at..at + len]) << shift) as i64 >> shift;
                at += len;
                Sql::Int(v)
            }
            _ => {
                assert_eq!(t % 2, 1, "only text is written");
                let len = (t as usize - 13) / 2;
                let s = String::from_utf8(b[at..at + len].to_vec()).unwrap();
                at += len;
                Sql::Text(s)
            }
        })
        .collect()
}

#[test]
fn sqlite_varints() {
    for v in [
        0,
        1,
        127,
        128,
        16_383,
        16_384,
        1 << 32,
        (1 << 56) - 1,
        1 << 56,
        u64::MAX,
    ] {
        let mut b = Vec::new();
        varint(&mut b, v);
        let mut at = 0;
        assert_eq!((varint_at(&b, &mut at), at), (v, b.len()), "{v}");
    }
}

#[test]
fn sqlite_reads_back_trees_with_interior_and_overflow_pages() {
    let t = |s: String| Sql::Text(s);
    // Enough rows for two index levels, long keys that spill, and a value of several pages.
    let mut versions: Vec<Vec<Sql>> = (0..20_000i64)
        .map(|i| {
            let long = "k".repeat(if i % 97 == 1 { 1500 } else { 20 });
            vec![
                t(if i % 2 == 0 { "node" } else { "edge" }.into()),
                t(format!("e{:05}{long}", (i * 7919) % 20_000)),
                if i % 2 == 0 {
                    Sql::Null
                } else {
                    // an indexed key past the 1002 bytes an index page keeps whole
                    t(format!("s{}{long}", i % 13))
                },
                Sql::Null,
                t("2024-01-01T00:00:00+00:00".into()),
                Sql::Null,
                t("2024-01-01T00:00:00+00:00".into()),
                Sql::Null,
                Sql::Int(i % 5 * 100_000),
                Sql::Null,
                t("{}".into()),
                Sql::Null,
            ]
        })
        .collect();
    versions[3][10] = t("x".repeat(3 * PAGE + 17));
    let commits: Vec<(i64, Vec<Sql>)> = (0..3)
        .map(|i| (i, vec![Sql::Null, t(format!("sha{i}"))]))
        .collect();

    let bytes = database(&commits, &versions);
    assert_eq!(&bytes[..16], b"SQLite format 3\0");
    assert_eq!(be(&bytes[28..32]) as usize * PAGE, bytes.len());
    let mut db = Db {
        bytes: &bytes,
        interior: 0,
        overflow: 0,
    };
    let mut schema = Vec::new();
    db.walk(1, &mut schema);
    let root = |name: &str| {
        let row = schema.iter().find(|(_, r)| r[1] == Sql::Text(name.into()));
        match row.unwrap().1[3] {
            Sql::Int(n) => n as u64,
            _ => panic!("no root"),
        }
    };

    let mut rows = Vec::new();
    db.walk(root("commits"), &mut rows);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2], (2, commits[2].1.clone()));

    let mut rows = Vec::new();
    db.walk(root("versions"), &mut rows);
    assert_eq!(rows.len(), versions.len());
    for (i, (rowid, row)) in rows.iter().enumerate() {
        assert_eq!(*rowid, i as u64 + 1);
        assert_eq!(row, &versions[i]);
    }

    for (name, _, columns) in INDEXES {
        let mut keys = Vec::new();
        db.walk(root(name), &mut keys);
        assert_eq!(keys.len(), versions.len(), "{name}");
        assert!(keys.windows(2).all(|w| w[0].1 < w[1].1), "{name} order");
        for (_, k) in &keys {
            let Some(Sql::Int(rowid)) = k.last() else {
                panic!("no rowid")
            };
            let row = &versions[*rowid as usize - 1];
            assert!(columns.iter().map(|&c| &row[c]).eq(&k[..k.len() - 1]));
        }
    }
    assert!(db.interior > 5, "{}", db.interior);
    // ix_src holds the long `src` of every 97th edge: each spills.
    assert!(db.overflow > 100, "{}", db.overflow);
}

#[test]
fn sqlite_splits_an_index_at_every_count_near_a_page_edge() {
    // The last entry of a full leaf must not move up and leave an empty leaf.
    for n in 1..700 {
        let keys: Vec<Vec<Sql>> = (0..n).map(|i| vec![Sql::Int(i)]).collect();
        let mut pages = Pages::default();
        pages.add();
        let root = pages.index(&keys);
        let bytes = pages.0.concat();
        let mut db = Db {
            bytes: &bytes,
            interior: 0,
            overflow: 0,
        };
        let mut out = Vec::new();
        db.walk(root.into(), &mut out);
        assert!(out.into_iter().map(|r| r.1).eq(keys), "{n}");
    }
}

#[test]
fn sqlite_export_removes_the_files_an_old_database_left() {
    let dir = crate::testutil::TempDir::new();
    let db = dir.path().join("h.db");
    let side = ["-wal", "-shm", "-journal"].map(|s| dir.path().join(format!("h.db{s}")));
    for f in &side {
        std::fs::write(f, "left over").unwrap();
    }
    export(&History::default(), &db).unwrap();
    assert!(side.iter().all(|f| !f.exists()));
    // Anything but a missing file is an error.
    std::fs::create_dir(&side[0]).unwrap();
    assert!(export(&History::default(), &db).is_err());
}
