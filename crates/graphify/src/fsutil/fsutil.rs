//! Port of `fsutil.go`: atomic file writes. Every error's `Display` is Go's text for its step
//! (`goerr`): `open <tmp>: ...` (CreateTemp), `write <tmp>: ...`, `chmod <tmp>: ...`,
//! `rename <tmp> <path>: ...`; an error from the caller's writer passes through unchanged.

use std::fs::{self, File, OpenOptions, Permissions};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::goerr::{link_error, path_error};

/// Go `fsutil.WriteFileAtomic`: writes `data` to a `.gfy-*` temp file in the same directory,
/// sets mode `perm`, and renames it over `path`, so a concurrent reader sees either the old file
/// or the complete new one.
pub fn write_file_atomic(path: &Path, data: &[u8], perm: u32) -> io::Result<()> {
    write_temp(path, 0o600, Some(perm), |f| f.write_all(data))
}

/// Go `os.WriteFile(path, data, perm)`, but through a rename, so a write that stops partway leaves
/// the old file. An existing file keeps its mode, and one that cannot be opened for writing stays
/// an error; a new one gets `perm` less the umask.
pub fn rewrite_file(path: &Path, data: &[u8], perm: u32) -> io::Result<()> {
    let old = fs::metadata(path).ok().filter(fs::Metadata::is_file);
    let (create, perm) = match old {
        Some(m) => {
            OpenOptions::new()
                .write(true)
                .open(path)
                .map_err(|e| path_error("open", path, &e))?;
            (0o600, Some(m.permissions().mode()))
        }
        None => (perm, None),
    };
    write_temp(path, create, perm, |f| f.write_all(data))
}

/// Go `fsutil.WriteAtomic`: [`write_file_atomic`] for content made piece by piece; `write`
/// gets a 1 MiB buffered writer over the temp file.
pub fn write_atomic(
    path: &Path,
    perm: u32,
    write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    write_atomic_then(path, perm, write, |_| {})
}

/// [`write_atomic`] that gives the complete temp file to `before` ahead of the rename, while
/// `path` still holds the old content.
pub fn write_atomic_then(
    path: &Path,
    perm: u32,
    write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    before: impl FnOnce(&Path),
) -> io::Result<()> {
    write_temp(path, 0o600, Some(perm), |f| {
        let mut bw = BufWriter::with_capacity(1 << 20, &mut *f);
        write(&mut bw)?;
        bw.flush()?;
        drop(bw);
        before(&f.name);
        Ok(())
    })
}

/// The temp file, whose write errors read as Go's `*os.File.Write` errors.
struct TempFile {
    f: File,
    name: PathBuf,
}

impl Write for TempFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.f
            .write(buf)
            .map_err(|e| path_error("write", &self.name, &e))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The temp files of this process that are not renamed or removed yet.
static IN_FLIGHT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn in_flight() -> MutexGuard<'static, Vec<PathBuf>> {
    IN_FLIGHT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// D-1250: removes the temp files of the writes in progress, for a process that is about to
/// exit. No temp file is made while the caller holds the result.
pub fn abandon_temps() -> impl Drop {
    let temps = in_flight();
    for tmp in temps.iter() {
        let _ = fs::remove_file(tmp);
    }
    temps
}

/// D-1250: removes the `.gfy-<n>` files in `dir` that a killed process left. A live writer
/// holds a lock on its temp file, so that one stays; so does every file on a file system
/// with no locks.
#[allow(clippy::disallowed_methods)] // the order of the removals is not observable
pub fn remove_stale_temps(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let number = name.to_str().and_then(|n| n.strip_prefix(".gfy-"));
        if number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            // not a link, and not a FIFO that would block the open
            && e.file_type().is_ok_and(|t| t.is_file())
            && let Ok(f) = File::open(e.path())
            && f.try_lock().is_ok()
        {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// Whether `path` is a device or a FIFO, or a link the system keeps for one (`/dev/stdout`,
/// `/dev/fd/63`): a rename would put a file in its place, for root also at `/dev/null`. A link
/// anywhere else is not followed (D-450).
fn is_special(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| {
        let t = m.file_type();
        let system = || {
            path.parent()
                .is_some_and(|p| p == Path::new("/dev") || p == Path::new("/dev/fd"))
        };
        t.is_fifo() || t.is_char_device() || t.is_block_device() || (t.is_symlink() && system())
    })
}

/// Go `writeAtomic`. The temp file is made with mode `create`, and then gets `perm` when that is
/// given. It is removed on every path but a successful rename (Go's deferred `os.Remove`). A
/// special file is written in place (D-1355).
fn write_temp(
    path: &Path,
    create: u32,
    perm: Option<u32>,
    write: impl FnOnce(&mut TempFile) -> io::Result<()>,
) -> io::Result<()> {
    if is_special(path) {
        // No `create`: what was there a moment ago is what is written to.
        let f = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)
            .map_err(|e| path_error("open", path, &e))?;
        let name = path.to_path_buf();
        return write(&mut TempFile { f, name });
    }
    let mut f = create_temp(dir_of(path), create)?;
    let tmp = f.name.clone();
    let result = fill_and_rename(&mut f, path, perm, write);
    drop(f);
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    in_flight().retain(|t| *t != tmp);
    result
}

/// The body of Go `writeAtomic` after `CreateTemp`: write, `Chmod(perm)` when it is given, `Rename`.
fn fill_and_rename(
    f: &mut TempFile,
    path: &Path,
    perm: Option<u32>,
    write: impl FnOnce(&mut TempFile) -> io::Result<()>,
) -> io::Result<()> {
    write(f)?;
    if let Some(perm) = perm {
        f.f.set_permissions(Permissions::from_mode(perm & 0o7777))
            .map_err(|e| path_error("chmod", &f.name, &e))?;
    }
    fs::rename(&f.name, path).map_err(|e| link_error("rename", &f.name, path, &e))
}

/// Go `filepath.Dir(path)` for the temp file: the parent, `.` when there is none.
fn dir_of(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// Go `os.CreateTemp(dir, ".gfy-*")`: `.gfy-` and a random decimal number, created with
/// `O_EXCL` and `mode` (Go: 0600); a name that exists is tried again, at most 10,000 times. An open
/// error is Go's `open <name>: ...`; running out of names is `createtemp <dir>/.gfy-*: file
/// already exists`.
fn create_temp(dir: &Path, mode: u32) -> io::Result<TempFile> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seed = RandomState::new();
    for _ in 0..10_000 {
        let n = seed.hash_one(NEXT.fetch_add(1, Ordering::Relaxed)) as u32;
        let name = dir.join(format!(".gfy-{n}"));
        // one step for `abandon_temps`: no file without its entry
        let mut temps = in_flight();
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&name)
        {
            Ok(f) => {
                temps.push(name.clone());
                drop(temps);
                // For `remove_stale_temps`, which can take the file before the lock does.
                let _ = f.lock();
                if f.metadata().is_ok_and(|m| m.nlink() == 0) {
                    in_flight().retain(|t| *t != name);
                    continue;
                }
                return Ok(TempFile { f, name });
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(path_error("open", &name, &e)),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "createtemp {}: file already exists",
            dir.join(".gfy-*").display()
        ),
    ))
}
