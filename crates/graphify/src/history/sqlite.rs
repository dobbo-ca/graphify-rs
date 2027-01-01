//! A write-only SQLite 3 file writer for `history export-sqlite`, as upstream
//! `bitemporal.export_sqlite`: the tables `commits` and `versions` with their four indexes.
//! No SQLite library: the file format is <https://www.sqlite.org/fileformat2.html>. The whole
//! database is built in memory from sorted rows, then written once. Page size 4096, UTF-8.

use std::path::Path;

use gostd::json::Value;

use super::{History, Obj, SEP, attrs, int, normalize, text};
use crate::fsutil::write_file_atomic;

const PAGE: usize = 4096;
/// The page that holds the byte at 1 GiB is SQLite's lock page and holds no data.
const LOCK_PAGE: usize = (1 << 30) / PAGE + 1;

const INDEX_LEAF: u8 = 0x0a;
const INDEX_INTERIOR: u8 = 0x02;
const TABLE_LEAF: u8 = 0x0d;
const TABLE_INTERIOR: u8 = 0x05;

/// A column value. The derived order is SQLite's: NULL, then integers, then text by bytes.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Sql {
    Null,
    Int(i64),
    Text(String),
}

const COMMITS_SQL: &str = "CREATE TABLE commits (
    seq INTEGER PRIMARY KEY, sha TEXT, short TEXT,
    valid_time TEXT, tx_time TEXT
)";
const VERSIONS_SQL: &str = "CREATE TABLE versions (
    kind TEXT, entity TEXT,
    src TEXT, tgt TEXT,
    valid_from TEXT, valid_to TEXT,
    tx_from TEXT, tx_to TEXT,
    commit_from INTEGER, commit_to INTEGER,
    attrs TEXT,
    loc TEXT
)";
/// Name, statement and the indexed columns of `versions`.
const INDEXES: [(&str, &str, &[usize]); 4] = [
    (
        "ix_commit",
        "CREATE INDEX ix_commit ON versions (kind, commit_from, commit_to)",
        &[0, 8, 9],
    ),
    (
        "ix_valid",
        "CREATE INDEX ix_valid ON versions (kind, valid_from, valid_to, tx_from, tx_to)",
        &[0, 4, 5, 6, 7],
    ),
    ("ix_src", "CREATE INDEX ix_src ON versions (src)", &[2]),
    ("ix_tgt", "CREATE INDEX ix_tgt ON versions (tgt)", &[3]),
];

/// SQLite's big-endian varint: 7 bits a byte, and all 8 bits of a ninth byte.
fn varint(out: &mut Vec<u8>, v: u64) {
    if v >> 56 != 0 {
        for i in (0..8).rev() {
            out.push(0x80 | (v >> (8 + 7 * i)) as u8);
        }
        out.push(v as u8);
        return;
    }
    let n = (1..8).find(|n| v >> (7 * n) == 0).unwrap_or(8);
    for i in (1..n).rev() {
        out.push(0x80 | (v >> (7 * i)) as u8);
    }
    out.push((v & 0x7f) as u8);
}

/// A row in the record format: a header of serial types, then the values.
fn record(values: &[Sql]) -> Vec<u8> {
    let (mut types, mut body) = (Vec::new(), Vec::new());
    for v in values {
        match v {
            Sql::Null => varint(&mut types, 0),
            Sql::Int(0) => varint(&mut types, 8),
            Sql::Int(1) => varint(&mut types, 9),
            Sql::Int(n) => {
                let (serial, len) = [(1, 1), (2, 2), (3, 3), (4, 4), (5, 6)]
                    .into_iter()
                    .find(|&(_, len)| {
                        let half = 1i64 << (8 * len - 1);
                        (-half..half).contains(n)
                    })
                    .unwrap_or((6, 8));
                varint(&mut types, serial);
                body.extend_from_slice(&n.to_be_bytes()[8 - len..]);
            }
            Sql::Text(s) => {
                varint(&mut types, 13 + 2 * s.len() as u64);
                body.extend_from_slice(s.as_bytes());
            }
        }
    }
    // The header length counts its own varint.
    let mut len = types.len() + 1;
    loop {
        let mut head = Vec::new();
        varint(&mut head, len as u64);
        if head.len() + types.len() == len {
            head.extend(types);
            head.extend(body);
            return head;
        }
        len = head.len() + types.len();
    }
}

#[derive(Default)]
struct Pages(Vec<Vec<u8>>);

impl Pages {
    /// A new zeroed page; returns its 1-based number.
    fn add(&mut self) -> u32 {
        if self.0.len() + 1 == LOCK_PAGE {
            self.0.push(vec![0; PAGE]);
        }
        self.0.push(vec![0; PAGE]);
        u32::try_from(self.0.len()).expect("under 2^32 pages")
    }

    /// `payload` as a cell holds it: its start, and the number of the first overflow page for
    /// the rest. `max` is the largest payload the page type keeps whole.
    fn spill(&mut self, cell: &mut Vec<u8>, payload: &[u8], max: usize) {
        if payload.len() <= max {
            cell.extend_from_slice(payload);
            return;
        }
        let min = (PAGE - 12) * 32 / 255 - 23;
        let k = min + (payload.len() - min) % (PAGE - 4);
        let local = if k <= max { k } else { min };
        cell.extend_from_slice(&payload[..local]);
        let chunks: Vec<&[u8]> = payload[local..].chunks(PAGE - 4).collect();
        let numbers: Vec<u32> = chunks.iter().map(|_| self.add()).collect();
        cell.extend(numbers[0].to_be_bytes());
        for (i, chunk) in chunks.iter().enumerate() {
            let page = &mut self.0[numbers[i] as usize - 1];
            let next = numbers.get(i + 1).copied().unwrap_or(0);
            page[..4].copy_from_slice(&next.to_be_bytes());
            page[4..4 + chunk.len()].copy_from_slice(chunk);
        }
    }

    /// Writes the b-tree page `number`. `start` is 100 on page 1 (the file header), else 0.
    fn put(&mut self, number: u32, start: usize, kind: u8, cells: &[Vec<u8>], right: Option<u32>) {
        let page = &mut self.0[number as usize - 1];
        let head = if right.is_some() { 12 } else { 8 };
        let mut content = PAGE;
        for (i, cell) in cells.iter().enumerate() {
            content -= cell.len();
            page[content..content + cell.len()].copy_from_slice(cell);
            let at = start + head + 2 * i;
            page[at..at + 2].copy_from_slice(&(content as u16).to_be_bytes());
        }
        page[start] = kind;
        page[start + 3..start + 5].copy_from_slice(&(cells.len() as u16).to_be_bytes());
        page[start + 5..start + 7].copy_from_slice(&(content as u16).to_be_bytes());
        if let Some(r) = right {
            page[start + 8..start + 12].copy_from_slice(&r.to_be_bytes());
        }
    }

    /// The levels above the leaves; returns the root. `dividers[i]` is the key between
    /// `children[i]` and `children[i + 1]`, as it follows the child number in a cell. The
    /// divider between two interior pages moves up.
    fn interior(&mut self, kind: u8, mut children: Vec<u32>, mut dividers: Vec<Vec<u8>>) -> u32 {
        while children.len() > 1 {
            let (mut up, mut up_dividers) = (Vec::new(), Vec::new());
            let mut first = 0;
            loop {
                let mut used = 12;
                let mut last = first;
                while last < dividers.len() && used + 6 + dividers[last].len() <= PAGE {
                    used += 6 + dividers[last].len();
                    last += 1;
                }
                // The next page needs a cell too, so two children.
                if last < dividers.len() && children.len() - last - 1 < 2 {
                    last -= 1;
                }
                let cells: Vec<Vec<u8>> = (first..last)
                    .map(|i| {
                        let mut c = children[i].to_be_bytes().to_vec();
                        c.extend_from_slice(&dividers[i]);
                        c
                    })
                    .collect();
                let page = self.add();
                self.put(page, 0, kind, &cells, Some(children[last]));
                up.push(page);
                if last == dividers.len() {
                    break;
                }
                up_dividers.push(std::mem::take(&mut dividers[last]));
                first = last + 1;
            }
            (children, dividers) = (up, up_dividers);
        }
        children[0]
    }

    /// A table b-tree of `rows` in rowid order; returns its root page.
    fn table(&mut self, rows: impl Iterator<Item = (i64, Vec<u8>)>) -> u32 {
        let (mut leaves, mut dividers) = (Vec::new(), Vec::new());
        let (mut cells, mut used, mut last): (Vec<Vec<u8>>, usize, i64) = (Vec::new(), 8, 0);
        for (rowid, payload) in rows {
            let mut cell = Vec::new();
            varint(&mut cell, payload.len() as u64);
            varint(&mut cell, rowid as u64);
            self.spill(&mut cell, &payload, PAGE - 35);
            if used + cell.len() + 2 > PAGE {
                let page = self.add();
                self.put(page, 0, TABLE_LEAF, &cells, None);
                leaves.push(page);
                let mut key = Vec::new();
                varint(&mut key, last as u64);
                dividers.push(key);
                cells.clear();
                used = 8;
            }
            used += cell.len() + 2;
            cells.push(cell);
            last = rowid;
        }
        let page = self.add();
        self.put(page, 0, TABLE_LEAF, &cells, None);
        leaves.push(page);
        self.interior(TABLE_INTERIOR, leaves, dividers)
    }

    /// An index b-tree of `keys` in index order (each ends with its rowid); returns its root.
    /// Unlike a table, an entry between two leaves lives in the parent only.
    fn index(&mut self, keys: &[Vec<Sql>]) -> u32 {
        let max = (PAGE - 12) * 64 / 255 - 23;
        let (mut leaves, mut dividers) = (Vec::new(), Vec::new());
        let (mut cells, mut used): (Vec<Vec<u8>>, usize) = (Vec::new(), 8);
        for (i, k) in keys.iter().enumerate() {
            let payload = record(k);
            let mut cell = Vec::new();
            varint(&mut cell, payload.len() as u64);
            self.spill(&mut cell, &payload, max);
            if used + cell.len() + 2 > PAGE {
                // The last entry cannot move up: no leaf would follow it. The one before does.
                let (divider, next) = if i + 1 == keys.len() {
                    (cells.pop().expect("a full page has cells"), Some(cell))
                } else {
                    (cell, None)
                };
                let page = self.add();
                self.put(page, 0, INDEX_LEAF, &cells, None);
                leaves.push(page);
                dividers.push(divider);
                cells.clear();
                used = 8;
                let Some(next) = next else { continue };
                cell = next;
            }
            used += cell.len() + 2;
            cells.push(cell);
        }
        let page = self.add();
        self.put(page, 0, INDEX_LEAF, &cells, None);
        leaves.push(page);
        self.interior(INDEX_INTERIOR, leaves, dividers)
    }
}

/// The database file: `commits` as `(rowid, columns)` in rowid order (the first column, the
/// rowid's alias, is NULL), and `versions` with rowids from 1.
pub(super) fn database(commits: &[(i64, Vec<Sql>)], versions: &[Vec<Sql>]) -> Vec<u8> {
    let mut pages = Pages::default();
    pages.add(); // page 1: the header and the schema
    let mut schema = Vec::new();
    let mut entry = |kind: &str, name: &str, table: &str, root: u32, sql: &str| {
        let t = |s: &str| Sql::Text(s.to_string());
        let row = [t(kind), t(name), t(table), Sql::Int(root.into()), t(sql)];
        let payload = record(&row);
        let mut cell = Vec::new();
        varint(&mut cell, payload.len() as u64);
        varint(&mut cell, schema.len() as u64 + 1);
        cell.extend(payload);
        schema.push(cell);
    };
    let root = pages.table(commits.iter().map(|(id, row)| (*id, record(row))));
    entry("table", "commits", "commits", root, COMMITS_SQL);
    let root = pages.table((1..).zip(versions.iter().map(|row| record(row))));
    entry("table", "versions", "versions", root, VERSIONS_SQL);
    for (name, sql, columns) in INDEXES {
        let mut keys: Vec<Vec<Sql>> = (1..)
            .zip(versions)
            .map(|(rowid, row)| {
                let mut k: Vec<Sql> = columns.iter().map(|&c| row[c].clone()).collect();
                k.push(Sql::Int(rowid));
                k
            })
            .collect();
        keys.sort_unstable();
        let root = pages.index(&keys);
        entry("index", name, "versions", root, sql);
    }
    // Six short statements: one page holds them.
    pages.put(1, 100, TABLE_LEAF, &schema, None);

    let size = u32::try_from(pages.0.len()).expect("under 2^32 pages");
    let head = &mut pages.0[0];
    head[..16].copy_from_slice(b"SQLite format 3\0");
    head[16..18].copy_from_slice(&(PAGE as u16).to_be_bytes());
    // write and read version 1 (rollback journal), no reserved bytes, payload fractions
    head[18..24].copy_from_slice(&[1, 1, 0, 64, 32, 32]);
    for (at, value) in [
        (24, 1),         // change counter
        (28, size),      // pages in the file
        (40, 1),         // schema cookie
        (44, 4),         // schema format
        (56, 1),         // UTF-8
        (92, 1),         // the change counter the size is valid for
        (96, 3_045_000), // SQLite version number
    ] {
        head[at..at + 4].copy_from_slice(&u32::to_be_bytes(value));
    }
    pages.0.concat()
}

fn column(o: &Obj, k: &str) -> Sql {
    text(o, k).map_or(Sql::Null, |s| Sql::Text(s.to_string()))
}

/// A timestamp column, in UTC so that a string range query is a time range query.
fn time(o: &Obj, k: &str) -> Sql {
    text(o, k).map_or(Sql::Null, |s| {
        Sql::Text(normalize(s).unwrap_or_else(|| s.to_string()))
    })
}

fn integer(o: &Obj, k: &str) -> Sql {
    int(o, k).map_or(Sql::Null, Sql::Int)
}

fn json(v: &Value) -> Result<Sql, String> {
    let b = gostd::json::marshal(v).map_err(|e| e.to_string())?;
    String::from_utf8(b)
        .map(Sql::Text)
        .map_err(|e| e.to_string())
}

/// Writes `history` as a new database at `path`, over any file there. Returns the row count of
/// `versions`.
pub(crate) fn export(history: &History, path: &Path) -> Result<usize, String> {
    let mut commits = Vec::new();
    for c in history.commits() {
        let seq = int(c, "seq").ok_or("a commit in the history has no integer `seq`")?;
        let row = vec![
            Sql::Null,
            column(c, "sha"),
            column(c, "short"),
            time(c, "valid_time"),
            time(c, "tx_time"),
        ];
        commits.push((seq, row));
    }
    commits.sort_by_key(|c| c.0);
    if commits.windows(2).any(|w| w[0].0 == w[1].0) {
        return Err("two commits in the history have the same `seq`".to_string());
    }
    let mut versions = Vec::new();
    for (kind, bucket) in [("node", &history.nodes), ("edge", &history.edges)] {
        for (entity, list) in bucket {
            let mut ends = entity.split(SEP);
            let mut end = || match ends.next() {
                Some(s) if kind == "edge" => Sql::Text(s.to_string()),
                _ => Sql::Null,
            };
            let (src, tgt) = (end(), end());
            for v in list {
                let a = Value::Object(attrs(v).cloned().unwrap_or_default());
                let loc = match v.get("loc") {
                    Some(l @ Value::Array(a)) if !a.is_empty() => json(l)?,
                    _ => Sql::Null,
                };
                versions.push(vec![
                    Sql::Text(kind.to_string()),
                    Sql::Text(entity.clone()),
                    src.clone(),
                    tgt.clone(),
                    time(v, "valid_from"),
                    time(v, "valid_to"),
                    time(v, "tx_from"),
                    time(v, "tx_to"),
                    integer(v, "commit_from"),
                    integer(v, "commit_to"),
                    json(&a)?,
                    loc,
                ]);
            }
        }
    }
    let bytes = database(&commits, &versions);
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // SQLite would apply what an earlier database left behind to the new file.
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut side = path.as_os_str().to_owned();
        side.push(suffix);
        if let Err(e) = std::fs::remove_file(&side)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!("{}: {e}", Path::new(&side).display()));
        }
    }
    write_file_atomic(path, &bytes, 0o644).map_err(|e| e.to_string())?;
    Ok(versions.len())
}

#[cfg(test)]
mod tests;
