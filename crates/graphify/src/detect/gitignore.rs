//! Port of `gitignore.go`: the `.gitignore`, `.graphifyignore`, `$GIT_DIR/info/exclude` and
//! global excludes rules of a tree, and the ignore files above the scan root up to the VCS root.
//! Git's rules never drop a tracked file (D-337).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use gostd::regexp::{Regexp, quote_meta};
use gostd::strings::bytes_trim_space;
use gostd::xtext::norm::compose_nfc;

use super::detect::{
    Env, bytes, clean, dir_of, go_lossy, join, path_of, resolve_root, stat_is_file,
};

/// Go `ignorer`: whether a path is excluded by the ignore files of the tree under `root` and of
/// the directories above it up to the VCS root. Each directory's rules are read once.
pub(super) struct Ignorer {
    root: PathBuf,
    /// `env.io(root)`: where the root's files are read.
    io_root: PathBuf,
    env: Env,
    /// Go `cache` (a `sync.Map`): dir (slash-relative to root, `""` = root) to its parsed rules
    /// (`None`: no ignore file).
    cache: Mutex<HashMap<String, Option<Arc<IgnoreFile>>>>,
    /// Go `ancOnce`, `anc` and `ceilingRoot`.
    anc: OnceLock<Ancestors>,
    /// `--exclude`: rules at the root that come after those of every ignore file.
    excludes: Vec<IgnoreRule>,
    /// Read the first time a git rule drops something.
    tracked: OnceLock<Tracked>,
}

/// The files of git's index under the root, and the directories that hold them
/// (slash-relative, NFC).
#[derive(Default)]
struct Tracked {
    files: HashSet<String>,
    dirs: HashSet<String>,
}

/// The ignore files above the root, outermost first, and whether the root is its own VCS
/// ceiling.
struct Ancestors {
    files: Vec<IgnoreFile>,
    ceiling_root: bool,
}

/// Go `newIgnorer`, with the process state (`$HOME`, the cwd) in `env`.
pub(super) fn new_ignorer(root: &Path, env: &Env) -> Ignorer {
    let env = env.physical();
    Ignorer {
        root: root.to_path_buf(),
        io_root: env.io(root),
        excludes: (env.scope.excludes.iter())
            .flat_map(|p| parse_ignore("", p).rules)
            .collect(),
        env,
        cache: Mutex::new(HashMap::new()),
        anc: OnceLock::new(),
        tracked: OnceLock::new(),
    }
}

/// Go `ignoreFile`: the rules of one directory's ignore files.
pub(super) struct IgnoreFile {
    /// The directory holding the file, slash-relative to the root (`""` for the root); for an
    /// ancestor, the root relative to that directory.
    pub base: String,
    pub rules: Vec<IgnoreRule>,
    /// `rules[graphify_from..]` are from `.graphifyignore`: they hold for tracked files too.
    pub graphify_from: usize,
}

/// Go `ignoreRule`: one pattern line.
pub(super) struct IgnoreRule {
    /// Unanchored: matched against the basename (`None` for an anchored rule).
    pub re: Option<Regexp>,
    /// Anchored: matched segment-wise against the sub-path.
    pub segs: Vec<Seg>,
    /// `segs` contains `**`.
    pub globstar: bool,
    pub negate: bool,
    pub dir_only: bool,
    /// Matches the whole sub-path (the pattern has a slash), not just the basename.
    pub anchored: bool,
    /// Literal bytes every match starts with and, for a basename pattern, ends with.
    pub prefix: String,
    pub suffix: String,
}

/// Go `seg`: one `/`-separated piece of an anchored pattern.
pub(super) struct Seg {
    pub globstar: bool,
    /// Used when `re` is `None`.
    pub lit: String,
    /// `None` for a piece with no wildcard.
    pub re: Option<Regexp>,
}

impl Seg {
    /// Go `seg.match`.
    fn matches(&self, name: &str) -> bool {
        match &self.re {
            None => name == self.lit,
            Some(re) => re.match_string(name),
        }
    }
}

/// Go `readRegular`: the bytes of `path` only when `os.Stat` says it is a regular file, so a FIFO
/// or device named `.gitignore` is never opened.
pub(super) fn read_regular(path: &Path) -> Option<Vec<u8>> {
    if !fs::metadata(path).is_ok_and(|st| st.file_type().is_file()) {
        return None;
    }
    fs::read(path).ok()
}

impl Ignorer {
    /// Go `ignorer.load`: the parsed rules of `dir` (slash-relative to the root), read and cached
    /// on first use (`dir_rules`).
    fn load(&self, dir: &str) -> Option<Arc<IgnoreFile>> {
        if let Some(f) = self
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(dir)
        {
            return f.clone();
        }
        let vcs_root = dir.is_empty() && self.ceiling_is_root();
        let io = join(&[bytes(&self.io_root), dir.as_bytes()]);
        let f = dir_rules(&io, dir, vcs_root, &self.env);
        let f = (!f.rules.is_empty()).then_some(f);
        let f = f.map(Arc::new);
        // Two walkers may both read it; same result.
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(dir.to_string(), f.clone());
        f
    }

    /// Go `ceilingIsRoot`.
    fn ceiling_is_root(&self) -> bool {
        self.ancestors().ceiling_root
    }

    /// Go `ancOnce.Do(initAncestors)`.
    fn ancestors(&self) -> &Ancestors {
        self.anc
            .get_or_init(|| init_ancestors(&self.root, &self.env))
    }

    /// Go `ignorer.ignored`: whether `rel` (slash-relative to the root) is excluded, given whether
    /// it is a directory. Its ancestors are not tested: the walk prunes them first. D-337: a
    /// tracked file, or a directory holding one, is excluded only by `.graphifyignore`.
    pub(super) fn ignored(&self, rel: &str, is_dir: bool) -> bool {
        // A directory kept for its tracked files still excludes the untracked ones in it. Such a
        // directory was tested before its entries, so `tracked` is read by now.
        let parent_ignored = self.tracked.get().is_some_and(|t| {
            ancestor_dirs(rel)
                .into_iter()
                .skip(1)
                .any(|a| t.dirs.contains(&*compose_nfc(a)) && self.matched(a, true, false))
        });
        if !(parent_ignored || self.matched(rel, is_dir, false)) {
            return false;
        }
        if self.matched(rel, is_dir, true) {
            return true;
        }
        let t = self.tracked.get_or_init(|| self.read_tracked());
        let set = if is_dir { &t.dirs } else { &t.files };
        !set.contains(&*compose_nfc(rel))
    }

    /// The last-match-wins verdict of every rule for `rel`, or of the `.graphifyignore` rules
    /// alone.
    fn matched(&self, rel: &str, is_dir: bool, graphify_only: bool) -> bool {
        let rules = |f: &IgnoreFile| if graphify_only { f.graphify_from } else { 0 };
        let mut decision = false;
        for f in &self.ancestors().files {
            let sub = format!("{}/{rel}", f.base);
            decision = apply_rules(&f.rules[rules(f)..], &sub, is_dir, decision);
        }
        for dir in ancestor_dirs(rel) {
            let Some(f) = self.load(dir) else {
                continue;
            };
            // Path of rel relative to this ignore file's directory.
            let sub = if dir.is_empty() {
                rel
            } else {
                rel.strip_prefix(dir)
                    .and_then(|r| r.strip_prefix('/'))
                    .unwrap_or(rel)
            };
            decision = apply_rules(&f.rules[rules(&f)..], sub, is_dir, decision);
        }
        apply_rules(&self.excludes, rel, is_dir, decision)
    }

    /// Upstream `_git_tracked_path_keys`: empty without a git repo or a `git` that works, and
    /// with a git older than 2.45 (D-337).
    fn read_tracked(&self) -> Tracked {
        let mut t = Tracked::default();
        let in_git = find_vcs_root(&resolve_root(&self.root, &self.env), &self.env)
            .is_some_and(|r| self.env.io(&r).join(".git").exists());
        if !in_git || !git_stops_lazy_fetch(&self.env) {
            return t;
        }
        // Run at the root, so the paths are relative to it and only under it.
        let args = ["ls-files", "-z", "--cached"];
        let Some(out) = git(&self.env, &self.io_root, &args, LS_FILES_TIMEOUT) else {
            return t;
        };
        for raw in out.split(|&c| c == 0).filter(|r| !r.is_empty()) {
            // Not a deleted entry, nor a submodule.
            if !stat_is_file(&join(&[bytes(&self.io_root), raw])) {
                continue;
            }
            let rel = go_lossy(raw);
            let rel = compose_nfc(&rel);
            t.dirs
                .extend(ancestor_dirs(&rel).into_iter().skip(1).map(String::from));
            t.files.insert(rel.into_owned());
        }
        t
    }
}

/// Upstream's limits for its two git calls.
const CONFIG_TIMEOUT: Duration = Duration::from_secs(10);
const LS_FILES_TIMEOUT: Duration = Duration::from_secs(30);

/// `git -C dir`, for a repository whose own config is untrusted: no `core.fsmonitor` command, no
/// pager, no lazy fetch of a missing object (which runs `ext::`, `uploadpack`, `sshCommand`, a
/// credential helper or an alias). Only `GIT_NO_LAZY_FETCH` shuts that last one, so a command
/// that reads objects also asks [`git_may_fetch`]; an empty `GIT_ALLOW_PROTOCOL` still lets the
/// empty helper name (`::x`) through. Run it with [`output_within`].
pub(crate) fn hardened_git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(["--no-pager", "-c", "core.fsmonitor=false"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "");
    cmd
}

/// `cmd.output()` with a null stdin, stopped after `limit` (a config `include.path` can name a
/// FIFO).
pub(crate) fn output_within(cmd: &mut Command, limit: Duration) -> io::Result<Output> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Read beside the wait, so a full pipe cannot stall git.
    let (tx, rx) = mpsc::channel();
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|p| Box::new(p) as _),
        child.stderr.take().map(|p| Box::new(p) as _),
    ];
    for (i, pipe) in pipes.into_iter().enumerate() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let read = pipe.map(|mut p| p.read_to_end(&mut out));
            let _ = tx.send((i, matches!(read, Some(Ok(_))).then_some(out)));
        });
    }
    let end = Instant::now() + limit;
    let mut got = [Vec::new(), Vec::new()];
    for _ in 0..2 {
        match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok((i, Some(out))) => got[i] = out,
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(ErrorKind::TimedOut, "git did not end"));
            }
        }
    }
    let [stdout, stderr] = got;
    Ok(Output {
        status: child.wait()?,
        stdout,
        stderr,
    })
}

/// The output of `git -C dir args`, or `None` if it fails or runs longer than `limit`. The
/// repository is the one `dir` is in, whatever `GIT_DIR` says. Hooks are off too.
pub(super) fn git(env: &Env, dir: &Path, args: &[&str], limit: Duration) -> Option<Vec<u8>> {
    let mut cmd = hardened_git(dir);
    cmd.args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .envs(env.git_env.iter().map(|(k, v)| (k, v)));
    for k in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
    ] {
        cmd.env_remove(k);
    }
    let out = output_within(&mut cmd, limit).ok()?;
    out.status.success().then_some(out.stdout)
}

/// Whether a command that reads objects of the repository at `dir` could start a fetch, and with
/// it a program its config names: a partial clone, under a git that ignores `GIT_NO_LAZY_FETCH`.
pub(crate) fn git_may_fetch(dir: &Path) -> bool {
    !git_stops_lazy_fetch(&Env::process()) && has_promisor(dir)
}

/// Whether the config of the repository at `dir` names a promisor remote; `true` if git does not
/// answer.
pub(super) fn has_promisor(dir: &Path) -> bool {
    let mut cmd = hardened_git(dir);
    cmd.args(["config", "--get-regexp"])
        .arg(r"^(extensions\.partialclone|remote\..*\.(promisor|partialclonefilter))$");
    // `config --get-regexp` exits 1 for no match.
    output_within(&mut cmd, CONFIG_TIMEOUT).map_or(true, |o| o.status.code() != Some(1))
}

/// Whether the `git` on `PATH` honors `GIT_NO_LAZY_FETCH` (2.45), asked once per process.
pub(super) fn git_stops_lazy_fetch(env: &Env) -> bool {
    static STOPS: OnceLock<bool> = OnceLock::new();
    *STOPS.get_or_init(|| {
        git(env, Path::new("/"), &["--version"], CONFIG_TIMEOUT).is_some_and(|v| is_git_2_45(&v))
    })
}

/// Whether `git --version` output names 2.45 or newer; `false` if it cannot be read.
pub(super) fn is_git_2_45(version: &[u8]) -> bool {
    let Some(v) = version.strip_prefix(b"git version ") else {
        return false;
    };
    let mut parts = v.split(|&c| c == b'.').map(|p| {
        std::str::from_utf8(p)
            .ok()
            .and_then(|p| p.parse::<u32>().ok())
    });
    matches!(
        (parts.next(), parts.next()),
        (Some(Some(major)), Some(Some(minor))) if (major, minor) >= (2, 45)
    )
}

/// Upstream `_git_global_excludes` (D-336): `core.excludesFile`, or git's default
/// `<config home>/git/ignore`, for the repo at `dir`.
fn global_excludes_of(dir: &Path, env: &Env) -> Option<PathBuf> {
    if !dir.join(".git").exists() {
        return None;
    }
    // `--path` expands `~`.
    let args = ["config", "--path", "--get", "core.excludesFile"];
    let set = git(env, dir, &args, CONFIG_TIMEOUT);
    match set.as_deref().map(bytes_trim_space) {
        Some(p) if !p.is_empty() => Some(dir.join(path_of(p))),
        _ => Some(env.config_home.as_ref()?.join("git/ignore")),
    }
}

/// The rules of the ignore files in the directory `io`, lowest precedence first: at the VCS root
/// the global excludes and `$GIT_DIR/info/exclude`, then `.gitignore`, then `.graphifyignore`.
fn dir_rules(io: &Path, base: &str, vcs_root: bool, env: &Env) -> IgnoreFile {
    let mut f = IgnoreFile {
        base: base.to_string(),
        rules: Vec::new(),
        graphify_from: 0,
    };
    let add = |f: &mut IgnoreFile, path: PathBuf| {
        if let Some(data) = read_regular(&path) {
            f.rules.extend(parse_ignore("", &decode(&path, data)).rules);
        }
    };
    let git = !env.scope.no_gitignore;
    if vcs_root && git {
        for path in [global_excludes_of(io, env), info_exclude_of(io)]
            .into_iter()
            .flatten()
        {
            add(&mut f, path);
        }
    }
    if git {
        add(&mut f, join(&[bytes(io), b".gitignore"]));
    }
    f.graphify_from = f.rules.len();
    add(&mut f, join(&[bytes(io), b".graphifyignore"]));
    f
}

/// Upstream `_read_ignore_text` (D-335): UTF-8 without its BOM, or UTF-16 by its BOM, or latin-1
/// with a warning, so no rule loses a letter.
fn decode(path: &Path, data: Vec<u8>) -> String {
    let data = match String::from_utf8(data) {
        Ok(s) => return s.strip_prefix('\u{feff}').map(String::from).unwrap_or(s),
        Err(e) => e.into_bytes(),
    };
    let utf16 = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let (units, odd) = rest.as_chunks::<2>();
        odd.is_empty()
            .then(|| String::from_utf16(&units.iter().map(|&u| unit(u)).collect::<Vec<_>>()).ok())
            .flatten()
    };
    let text = match data.as_slice() {
        [0xff, 0xfe, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => None,
    };
    text.unwrap_or_else(|| {
        eprintln!(
            "[graphify] WARNING: {} is not valid UTF-8; read it as latin-1 instead. Re-save it \
             as UTF-8: patterns with non-ASCII characters may not match as written.",
            path.display()
        );
        data.iter().map(|&b| char::from(b)).collect()
    })
}

/// Go `infoExcludeOf`: the repo's `$GIT_DIR/info/exclude` for the repo rooted at `dir`, or
/// `None` when `dir` is not a git repo or has no exclude file. A `.git` file (linked worktree or
/// submodule) is followed through `gitdir:` and then the worktree's `commondir`.
fn info_exclude_of(dir: &Path) -> Option<PathBuf> {
    let git_path = join(&[bytes(dir), b".git"]);
    let info = fs::metadata(&git_path).ok()?;
    let mut git_dir = git_path.clone();
    let is_file = !info.is_dir();
    if is_file {
        let data = read_regular(&git_path)?;
        let line = bytes_trim_space(&data);
        let gd = bytes_trim_space(line.strip_prefix(b"gitdir:")?);
        if is_network_path(gd) {
            return None;
        }
        git_dir = if gd.first() == Some(&b'/') {
            path_of(gd)
        } else {
            join(&[bytes(dir), gd])
        };
    }
    // A linked worktree's gitdir carries a `commondir` pointing at the shared git dir, which is
    // where info/exclude lives. Upstream skips commondir for a .git dir.
    let mut common_dir = git_dir.clone();
    let data = if is_file {
        read_regular(&join(&[bytes(&git_dir), b"commondir"]))
    } else {
        None
    };
    if let Some(data) = data {
        let cd = bytes_trim_space(&data);
        if is_network_path(cd) {
            return None;
        }
        if !cd.is_empty() {
            let cd = if cd.first() == Some(&b'/') {
                path_of(cd)
            } else {
                join(&[bytes(&git_dir), cd])
            };
            common_dir = clean(&cd);
        }
    }
    let excl = join(&[bytes(&common_dir), b"info", b"exclude"]);
    if !fs::metadata(&excl).is_ok_and(|st| st.file_type().is_file()) {
        return None;
    }
    Some(excl)
}

/// Upstream `_linked_worktree_main_root` (#4683): the main checkout of the linked worktree at
/// `dir`, or `None`. A submodule's gitdir has no `commondir`, and a bare repo's common dir is
/// not named `.git`.
pub(super) fn linked_worktree_main_root(dir: &Path) -> Option<PathBuf> {
    let git_file = join(&[bytes(dir), b".git"]);
    let data = read_regular(&git_file)?;
    let gd = bytes_trim_space(bytes_trim_space(&data).strip_prefix(b"gitdir:")?);
    if is_network_path(gd) {
        return None;
    }
    let git_dir = if gd.first() == Some(&b'/') {
        path_of(gd)
    } else {
        join(&[bytes(dir), gd])
    };
    let data = read_regular(&join(&[bytes(&git_dir), b"commondir"]))?;
    let cd = bytes_trim_space(&data);
    if cd.is_empty() || is_network_path(cd) {
        return None;
    }
    let common = clean(&if cd.first() == Some(&b'/') {
        path_of(cd)
    } else {
        join(&[bytes(&git_dir), cd])
    });
    if common.file_name() != Some(".git".as_ref()) || !common.is_dir() {
        return None;
    }
    Some(dir_of(&common))
}

/// D-107 (GHSA-g6c9-j4vm-mwq4): a `gitdir:` or `commondir` value that names a UNC or
/// backslash-rooted share (`\\host\x`, `//host/x`) or a drive path is never stat-ed: a hostile
/// `.git` file must not make the scan reach a remote host.
fn is_network_path(p: &[u8]) -> bool {
    p.starts_with(b"\\")
        || p.starts_with(b"//")
        || (p.len() >= 3 && p[1] == b':' && matches!(p[2], b'/' | b'\\'))
}

/// Go `isValidGitMarker`: a `.git` dir needs `HEAD`, `objects/` and `refs/`; a `.git` file must
/// start with `gitdir:`.
fn is_valid_git_marker(dot_git: &Path) -> bool {
    let Ok(st) = fs::metadata(dot_git) else {
        return false;
    };
    let d = bytes(dot_git);
    if st.is_dir() {
        if !fs::metadata(join(&[d, b"HEAD"])).is_ok_and(|h| h.file_type().is_file()) {
            return false;
        }
        return ["objects", "refs"]
            .iter()
            .all(|sub| fs::metadata(join(&[d, sub.as_bytes()])).is_ok_and(|s| s.is_dir()));
    }
    if !st.file_type().is_file() {
        return false;
    }
    let Ok(mut f) = fs::File::open(dot_git) else {
        return false;
    };
    let mut buf = [0u8; 7];
    let n = f.read(&mut buf).unwrap_or(0);
    &buf[..n] == b"gitdir:"
}

/// Go `hasVCSMarker`.
fn has_vcs_marker(dir: &Path) -> bool {
    let d = bytes(dir);
    if is_valid_git_marker(&join(&[d, b".git"])) {
        return true;
    }
    [".hg", ".svn", "_darcs", ".fossil"]
        .iter()
        .any(|m| fs::metadata(join(&[d, m.as_bytes()])).is_ok())
}

/// Go `findVCSRoot`: from `start` (already resolved) up to the first directory with a valid VCS
/// marker (a `.git` dir with `HEAD`, `objects/` and `refs/`, a `.git` file starting `gitdir:`,
/// or `.hg`, `.svn`, `_darcs`, `.fossil`); `None` at the filesystem root or at `env.home`
/// (cleaned).
pub(super) fn find_vcs_root(start: &Path, env: &Env) -> Option<PathBuf> {
    // os.UserHomeDir: "" when $HOME is unset, and Clean("") is ".".
    let home = clean(env.home.as_deref().unwrap_or(Path::new("")));
    let mut cur = start.to_path_buf();
    loop {
        if has_vcs_marker(&env.io(&cur)) {
            return Some(cur);
        }
        let parent = dir_of(&cur);
        if bytes(&parent) == bytes(&cur) || bytes(&cur) == bytes(&home) {
            return None;
        }
        cur = parent;
    }
}

/// Go `initAncestors`: the ignore files of every directory from the VCS root down to (not
/// including) the scan root, plus the VCS root's info/exclude.
fn init_ancestors(root: &Path, env: &Env) -> Ancestors {
    let mut anc = Ancestors {
        files: Vec::new(),
        ceiling_root: true,
    };
    let root = resolve_root(root, env);
    let Some(ceiling) = find_vcs_root(&root, env) else {
        return anc;
    };
    if bytes(&ceiling) == bytes(&root) {
        return anc;
    }
    anc.ceiling_root = false;
    let mut dirs = Vec::new(); // innermost first
    let mut d = dir_of(&root);
    loop {
        let parent = dir_of(&d);
        let last = bytes(&d) == bytes(&ceiling) || bytes(&parent) == bytes(&d);
        dirs.push(d);
        if last {
            break;
        }
        d = parent;
    }
    for d in dirs.iter().rev() {
        let Ok(rel) = gostd::filepath::rel(&go_lossy(bytes(d)), &go_lossy(bytes(&root))) else {
            continue;
        };
        let f = dir_rules(&env.io(d), &rel, bytes(d) == bytes(&ceiling), env);
        if !f.rules.is_empty() {
            anc.files.push(f);
        }
    }
    anc
}

/// Go `applyRules`: runs `rules` in order over `sub` and returns the last match's verdict, or
/// `decision` when none matches.
pub(super) fn apply_rules(rules: &[IgnoreRule], sub: &str, is_dir: bool, decision: bool) -> bool {
    let sub = &*compose_nfc(sub); // macOS names are often NFD; patterns are composed too
    let base = match sub.rfind('/') {
        Some(i) => &sub[i + 1..],
        None => sub,
    };
    let mut decision = decision;
    for r in rules {
        if r.dir_only && !is_dir {
            continue;
        }
        let target = if r.anchored { sub } else { base };
        if target.starts_with(&r.prefix) && target.ends_with(&r.suffix) && r.matches(target) {
            decision = !r.negate;
        }
    }
    decision
}

impl IgnoreRule {
    /// Go `ignoreRule.matches`: tests `target` (the basename, or the sub-path for an anchored
    /// rule) without the literal prefix and suffix check.
    pub(super) fn matches(&self, target: &str) -> bool {
        if !self.anchored {
            return self.re.as_ref().is_some_and(|re| re.match_string(target));
        }
        if !self.globstar {
            let mut rest = target;
            for (i, s) in self.segs.iter().enumerate() {
                let (part, tail, more) = match rest.split_once('/') {
                    Some((part, tail)) => (part, tail, true),
                    None => (rest, "", false),
                };
                if more != (i < self.segs.len() - 1) || !s.matches(part) {
                    return false;
                }
                rest = tail;
            }
            return true;
        }
        let path: Vec<&str> = target.split('/').collect();
        match_globstar(&path, &self.segs)
    }
}

/// Go `matchGlobstar` (upstream `_match_globstar_parts`): `**` spans zero or more segments, but
/// one or more when it is the last segment. Each `**` takes as few segments as it can, and after
/// a mismatch the last one takes one more: no recursion, as the pattern's length is the scanned
/// tree's.
fn match_globstar(path: &[&str], pat: &[Seg]) -> bool {
    let (mut pi, mut qi) = (0, 0);
    // The last `**` passed: where the path goes on after it, and the pattern segment after it.
    let mut star: Option<(usize, usize)> = None;
    loop {
        match pat.get(qi) {
            None if pi == path.len() => return true,
            Some(s) if s.globstar => {
                qi += 1;
                if qi == pat.len() {
                    return pi < path.len();
                }
                star = Some((pi, qi));
                continue;
            }
            Some(s) if pi < path.len() && s.matches(path[pi]) => {
                pi += 1;
                qi += 1;
                continue;
            }
            _ => {}
        }
        match &mut star {
            Some((from, after)) if *from < path.len() => {
                *from += 1;
                (pi, qi) = (*from, *after);
            }
            _ => return false,
        }
    }
}

/// Go `ancestorDirs`: the directories to consult for `rel`, from the root (`""`) down to its
/// parent. For `a/b/c`: `["", "a", "a/b"]`.
fn ancestor_dirs(rel: &str) -> Vec<&str> {
    let mut dirs = vec![""];
    dirs.extend(rel.match_indices('/').map(|(i, _)| &rel[..i]));
    dirs
}

/// Upstream `_parse_gitignore_line` (D-335): the pattern on one line, `""` for none. Leading
/// space goes, as does a `#` comment after whitespace (`a#b` keeps it), then unescaped trailing
/// spaces; `\#` is `#`, and the result is NFC.
fn parse_line(raw: &str) -> String {
    static COMMENT: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"\s+#+[^\\].*$"));
    let mut line = raw.trim_start_matches(gostd::unicode::is_space);
    if line.starts_with('#') {
        return String::new();
    }
    if let Some((i, _)) = COMMENT.find_string_index(line) {
        line = &line[..i];
    }
    let mut line = line.replace("\\#", "#");
    let end = line.trim_end_matches(' ').len();
    if end < line.len() {
        let escaped = line[..end].ends_with('\\');
        line.truncate(end + usize::from(escaped));
    }
    compose_nfc(&line).into_owned()
}

/// Go `parseIgnore`: the rules of one ignore file's text, for the directory `base`. A pattern
/// whose regexp does not compile is dropped.
pub(super) fn parse_ignore(base: &str, data: &str) -> IgnoreFile {
    let mut f = IgnoreFile {
        base: base.to_string(),
        rules: Vec::new(),
        graphify_from: 0,
    };
    for raw in data.split(['\n', '\r']) {
        let line = parse_line(raw);
        if line.is_empty() {
            continue;
        }
        let mut r = IgnoreRule {
            re: None,
            segs: Vec::new(),
            globstar: false,
            negate: false,
            dir_only: false,
            anchored: false,
            prefix: String::new(),
            suffix: String::new(),
        };
        let mut line = line.as_str();
        if let Some(l) = line.strip_prefix('!') {
            r.negate = true;
            line = l;
        }
        line = line.strip_prefix('\\').unwrap_or(line); // escaped leading # or !
        if let Some(l) = line.strip_suffix('/') {
            r.dir_only = true;
            line = l;
        }
        if line.is_empty() {
            continue;
        }
        // A pattern is anchored if it has a leading or embedded slash; otherwise it matches the
        // basename at any depth.
        let leading_slash = line.starts_with('/');
        let trimmed = line.strip_prefix('/').unwrap_or(line);
        r.anchored = leading_slash || trimmed.contains('/');
        if r.anchored {
            let mut ok = true;
            for part in trimmed.split('/') {
                let mut s = Seg {
                    globstar: false,
                    lit: part.to_string(),
                    re: None,
                };
                if part == "**" {
                    // `**/**` is `**`.
                    if r.segs.last().is_some_and(|s| s.globstar) {
                        continue;
                    }
                    s.globstar = true;
                    r.globstar = true;
                } else if part.contains(['*', '?', '[']) {
                    match Regexp::compile(&fnmatch_regex(part)) {
                        Ok(re) => s.re = Some(re),
                        Err(_) => ok = false,
                    }
                }
                r.segs.push(s);
            }
            if !ok {
                continue;
            }
        } else {
            let Ok(re) = Regexp::compile(&fnmatch_regex(trimmed)) else {
                continue;
            };
            r.re = Some(re);
        }
        // Only *, ? and [ start a wildcard; a "[" with no closing "]" stays literal, so stopping
        // the literals there is merely conservative.
        r.prefix = trimmed.to_string();
        if let Some(i) = trimmed.find(['*', '?', '[']) {
            r.prefix = trimmed[..i].to_string();
            if !r.anchored && !trimmed.contains('[') {
                let j = trimmed.rfind(['*', '?']).map_or(0, |k| k + 1);
                r.suffix = trimmed[j..].to_string();
            }
        }
        f.rules.push(r);
    }
    f
}

/// Go `fnmatchRegex`: Python `fnmatch.translate` as an anchored RE2 expression.
fn fnmatch_regex(pat: &str) -> String {
    let p: Vec<char> = pat.chars().collect();
    let n = p.len();
    let mut b = String::from("^(?s:");
    let mut i = 0;
    while i < n {
        let c = p[i];
        i += 1;
        match c {
            '*' => {
                b.push_str(".*");
                while i < n && p[i] == '*' {
                    i += 1;
                }
            }
            '?' => b.push('.'),
            '[' => {
                let mut j = i;
                if j < n && p[j] == '!' {
                    j += 1;
                }
                if j < n && p[j] == ']' {
                    j += 1;
                }
                while j < n && p[j] != ']' {
                    j += 1;
                }
                if j >= n {
                    b.push_str(r"\[");
                    continue;
                }
                let mut chunks = class_chunks(&p, i, j);
                i = j + 1;
                let stuff = chunks.join("-");
                if stuff.is_empty() {
                    b.push_str(r"[^\x00-\x{10FFFF}]"); // never matches
                } else if stuff == "!" {
                    b.push('.');
                } else {
                    b.push('[');
                    if stuff.starts_with('!') {
                        b.push('^');
                        chunks[0].remove(0);
                    }
                    for (ci, ch) in chunks.iter().enumerate() {
                        if ci > 0 {
                            b.push('-');
                        }
                        for r in ch.chars() {
                            if r"\]^[-".contains(r) {
                                b.push('\\');
                            }
                            b.push(r);
                        }
                    }
                    b.push(']');
                }
            }
            _ => b.push_str(&quote_meta(c.encode_utf8(&mut [0; 4]))),
        }
    }
    b.push_str(")$");
    b
}

/// Go `classChunks`: splits the class body `p[i..j]` at range hyphens and drops reversed ranges,
/// exactly as `fnmatch.translate` does.
fn class_chunks(p: &[char], i: usize, j: usize) -> Vec<String> {
    let hyphen = |from: usize| (from..j).find(|&k| p[k] == '-');
    if hyphen(i).is_none() {
        return vec![p[i..j].iter().collect()];
    }
    let mut i = i;
    let mut chunks: Vec<Vec<char>> = Vec::new();
    let mut k = if p[i] == '!' { i + 2 } else { i + 1 };
    while let Some(h) = hyphen(k) {
        k = h;
        chunks.push(p[i..k].to_vec());
        i = k + 1;
        k += 3;
    }
    if i < j {
        chunks.push(p[i..j].to_vec());
    } else if let Some(last) = chunks.last_mut() {
        last.push('-');
    }
    for k in (1..chunks.len()).rev() {
        let (a, c) = (&chunks[k - 1], &chunks[k]);
        if let (Some(&al), Some(&c0)) = (a.last(), c.first())
            && al > c0
        {
            let merged: Vec<char> = a[..a.len() - 1].iter().chain(&c[1..]).copied().collect();
            chunks[k - 1] = merged;
            chunks.remove(k);
        }
    }
    chunks
        .into_iter()
        .map(|c| c.into_iter().collect())
        .collect()
}
