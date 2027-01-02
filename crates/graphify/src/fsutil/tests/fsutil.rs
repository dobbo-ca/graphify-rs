//! Port of graphify-go `internal/fsutil/fsutil_test.go`.

use std::os::unix::fs::PermissionsExt;

use crate::fsutil::{
    abandon_temps, remove_stale_temps, rewrite_file, write_atomic, write_file_atomic,
};
use crate::testutil::TempDir;

#[test]
fn test_write_file_atomic_replaces_and_cleans_up() {
    let dir = TempDir::new();
    let path = dir.write("graph.json", b"old");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    write_file_atomic(&path, b"new", 0o644).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
    let perm = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(perm, 0o644, "perm = {perm:o}, want 644");
    assert_eq!(names(&dir), ["graph.json"], "temp file left behind");
}

/// A concurrent reader must see either the whole old file or the whole new one.
#[test]
fn test_write_file_atomic_reader_sees_no_partial_file() {
    let dir = TempDir::new();
    let old = vec![b'a'; 1 << 20];
    let fresh = vec![b'b'; 1 << 20];
    let path = dir.write("graph.json", &old);
    std::thread::scope(|s| {
        let writer = s.spawn(|| write_file_atomic(&path, &fresh, 0o644));
        for _ in 0..200 {
            let got = std::fs::read(&path).unwrap();
            assert!(
                got == old || got == fresh,
                "partial read of {} bytes",
                got.len()
            );
        }
        writer.join().unwrap().unwrap();
    });
}

/// The directory's entry names, sorted (Go `os.ReadDir`).
#[allow(clippy::disallowed_methods)] // a test listing, sorted below
pub(super) fn names(dir: &TempDir) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for e in std::fs::read_dir(dir.path()).unwrap() {
        v.push(e.unwrap().file_name().into_string().unwrap());
    }
    v.sort();
    v
}

/// D-1250: only the temp file of a writer that is gone is removed.
#[test]
fn stale_temps_are_removed_and_live_ones_stay() {
    let dir = TempDir::new();
    dir.write(".gfy-123", b"left");
    dir.write(".gfy-notes", b"user");
    write_atomic(&dir.path().join("graph.json"), 0o644, |w| {
        remove_stale_temps(dir.path());
        w.write_all(b"new")
    })
    .unwrap();
    assert_eq!(names(&dir), [".gfy-notes", "graph.json"]);
}

/// D-1250: a process that exits in a write leaves no temp file. A child process, as
/// `abandon_temps` takes the temp files of every thread.
#[test]
fn an_exit_in_a_write_leaves_no_temp() {
    if let Some(path) = std::env::var_os("GFY_TEST_ABANDON") {
        let _ = write_atomic(path.as_ref(), 0o644, |_| {
            let _held = abandon_temps();
            std::process::exit(7)
        });
    }
    let dir = TempDir::new();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["an_exit_in_a_write_leaves_no_temp", "--test-threads=1"])
        .env("GFY_TEST_ABANDON", dir.path().join("graph.json"))
        .output()
        .unwrap()
        .status;
    assert_eq!(status.code(), Some(7));
    assert_eq!(names(&dir), Vec::<String>::new());
}

/// D-1355: a FIFO gets the data and stays a FIFO; a rename would put a file in its place.
#[test]
fn a_fifo_is_written_not_replaced() {
    use std::io::Read;
    use std::os::unix::fs::FileTypeExt;
    let dir = TempDir::new();
    let path = dir.join("out");
    let made = std::process::Command::new("mkfifo").arg(&path).status();
    assert!(made.expect("mkfifo").success());
    // Both ends, so that no open waits.
    let mut reader = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    type Write = fn(&std::path::Path) -> std::io::Result<()>;
    let writes: [Write; 3] = [
        |p| write_file_atomic(p, b"data", 0o644),
        |p| write_atomic(p, 0o644, |w| w.write_all(b"data")),
        |p| rewrite_file(p, b"data", 0o644),
    ];
    for write in writes {
        write(&path).unwrap();
        let kind = std::fs::symlink_metadata(&path).unwrap().file_type();
        assert!(kind.is_fifo(), "{kind:?}");
        let mut got = [0; 4];
        reader.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"data");
    }
    assert_eq!(names(&dir), ["out"]);
}
