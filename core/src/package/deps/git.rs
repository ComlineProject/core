// Git dependencies in the shared cache (core#346).
//
// Every package and consumer on the machine fetches into one cache
// (`config::dependency::cache_root`):
//
// - `git/db/<hash(uri)>/` is a bare repository per repository, so a new pin
//   of a repository already in the cache is an incremental fetch.
// - `git/checkouts/<hash(uri#commit)>/` holds the files at a pinned commit,
//   with no `.git` of their own: nothing in a checkout is ever run or read
//   as git configuration. Beside the files, `.comline-checkout` records each
//   one's hash, which is what says whether the checkout is still the commit.
// - `git/db/<hash(uri)>.lock` is held while a repository is fetched or one
//   of its checkouts is made, since an editor and a terminal can resolve at
//   once.
//
// A pinned commit can't change, so a checkout is shared by everything that
// pins it. A git dependency's own git dependencies go to the same cache,
// so nothing is written inside a checkout.
//
// Deliberately not a `git2`/`libgit2` dependency: `libgit2`'s HTTPS
// transport links OpenSSL, a C library that isn't reliably available to
// build against everywhere this crate builds. Shelling out to `git` needs
// nothing but `git` itself on `PATH`, the same assumption the rest of this
// toolchain makes (`comline package new --git` runs `git init` the same way).

// Standard Uses
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

// Crate Uses
use super::FETCHING;
use crate::package::build::cas::storage::Hash;
use crate::package::config::dependency::{cache_root, git_checkout_dir, git_db_dir, CACHE_ENV};

// External Uses
use eyre::{bail, eyre, Result};

/// The file beside a checkout's files that records what they are.
pub const MANIFEST: &str = ".comline-checkout";

/// The checkout of `uri` at `commit` in the shared cache, fetched and checked
/// out first if it isn't there yet.
///
/// A checkout is reused only while its files are what was checked out: the
/// commit pins what the dependency is, but not what is on disk, and what gets
/// compiled is the files. One that was edited, or has files added to it, is
/// thrown away and checked out again, and the log says so.
///
/// A checkout is made next to its final place and renamed into it only once
/// it's complete, so a fetch that dies partway (remote unreachable, a commit
/// that doesn't exist) leaves nothing the next attempt mistakes for one.
///
/// Inside [`super::without_fetching`], only what's on disk is used, without
/// taking the lock, and nothing is written.
pub(super) fn resolve(uri: &str, commit: &str) -> Result<PathBuf> {
    if uri.starts_with('-') {
        bail!("git dependency '{uri}': a repository's address can't start with `-`");
    }
    let Some(root) = cache_root() else {
        bail!("there's no cache directory to fetch '{uri}' into: set {CACHE_ENV} to one");
    };
    let root = std::path::absolute(&root)
        .map_err(|e| eyre!("the cache directory '{}': {e}", root.display()))?;
    let checkout = git_checkout_dir(&root, uri, commit);

    if !FETCHING.get() {
        return match state(&checkout) {
            State::Clean => Ok(checkout),
            State::Missing => Err(eyre!("'{uri}' at {commit} isn't fetched yet — run `comline package check` to fetch it")),
            State::Incomplete => Err(eyre!(
                "'{uri}' at {commit} isn't fetched correctly — run `comline package check` to fetch it again"
            )),
            State::Changed => Err(eyre!(
                "'{uri}' at {commit} has been changed in the dependency cache — run `comline package check` to restore it"
            )),
        };
    }

    let _lock = lock(&root, uri)?;
    match state(&checkout) {
        State::Clean => return Ok(checkout),
        State::Changed => tracing::warn!(
            "the cached checkout of '{uri}' at {commit} had been changed; restoring it from the pinned commit"
        ),
        State::Missing | State::Incomplete => {}
    }
    remove_dir(&checkout)?;

    let db = git_db_dir(&root, uri);
    fetch(&db, uri, commit)?;
    check_out(&db, commit, &checkout)?;
    Ok(checkout)
}

/// What's on disk for a checkout.
enum State {
    /// Its files are what was checked out.
    Clean,
    /// Nothing.
    Missing,
    /// A directory without its manifest: a checkout from before core#346, or
    /// one made by hand.
    Incomplete,
    /// Files edited, deleted or added since it was checked out.
    Changed,
}

fn state(checkout: &Path) -> State {
    if !checkout.exists() {
        return State::Missing;
    }
    let Ok(recorded) = std::fs::read_to_string(checkout.join(MANIFEST)) else {
        return State::Incomplete;
    };
    match manifest(checkout) {
        Ok(current) if current == recorded => State::Clean,
        _ => State::Changed,
    }
}

/// One line per file under `dir`, sorted by path: its blake3 hash and its
/// path, `/`-separated. A symlink is recorded by its target, not followed.
/// The manifest itself isn't in it.
fn manifest(dir: &Path) -> Result<String> {
    let mut entries = BTreeMap::new();
    collect(dir, dir, &mut entries)?;
    Ok(entries
        .into_iter()
        .map(|(path, hash)| format!("{hash}  {path}\n"))
        .collect())
}

fn collect(root: &Path, dir: &Path, entries: &mut BTreeMap<String, String>) -> Result<()> {
    let read =
        std::fs::read_dir(dir).map_err(|e| eyre!("failed to read '{}': {e}", dir.display()))?;
    for entry in read {
        let entry = entry.map_err(|e| eyre!("failed to read '{}': {e}", dir.display()))?;
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if relative == MANIFEST {
            continue;
        }
        let kind = entry
            .file_type()
            .map_err(|e| eyre!("failed to read '{}': {e}", path.display()))?;
        let hash = if kind.is_symlink() {
            let target = std::fs::read_link(&path)
                .map_err(|e| eyre!("failed to read '{}': {e}", path.display()))?;
            format!(
                "link:{}",
                Hash::from_bytes(target.to_string_lossy().as_bytes()).to_hex()
            )
        } else if kind.is_dir() {
            collect(root, &path, entries)?;
            continue;
        } else {
            let bytes = std::fs::read(&path)
                .map_err(|e| eyre!("failed to read '{}': {e}", path.display()))?;
            Hash::from_bytes(&bytes).to_hex()
        };
        entries.insert(relative, hash);
    }
    Ok(())
}

/// Hold the lock for `uri`'s repository until the returned file is dropped.
fn lock(root: &Path, uri: &str) -> Result<std::fs::File> {
    let path = git_db_dir(root, uri).with_extension("lock");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| eyre!("failed to create '{}': {e}", parent.display()))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| eyre!("failed to open the cache lock '{}': {e}", path.display()))?;
    file.lock().map_err(|e| {
        eyre!(
            "failed to lock the cache for '{uri}' ('{}'): {e}",
            path.display()
        )
    })?;
    Ok(file)
}

/// Make sure the bare repository at `db` has `commit`, fetching it from `uri`
/// when it doesn't.
fn fetch(db: &Path, uri: &str, commit: &str) -> Result<()> {
    if !db.join("HEAD").exists() {
        remove_dir(db)?;
        std::fs::create_dir_all(db)
            .map_err(|e| eyre!("failed to create '{}': {e}", db.display()))?;
        run_git(db, &["init", "--bare", "--quiet"])?;
    }
    if has_commit(db, commit) {
        return Ok(());
    }
    // The pin is a commit by its SHA, kept under a ref of its own so that
    // `git gc` doesn't drop it. Servers that don't hand out a commit by SHA
    // get every branch and tag fetched instead.
    let pinned = format!("+{commit}:refs/pins/{commit}");
    if run_git(db, &["fetch", "--quiet", "--", uri, &pinned]).is_err() {
        run_git(
            db,
            &[
                "fetch",
                "--quiet",
                "--",
                uri,
                "+refs/heads/*:refs/heads/*",
                "+refs/tags/*:refs/tags/*",
            ],
        )?;
    }
    if !has_commit(db, commit) {
        bail!("`git fetch` found no commit {commit} in '{uri}'");
    }
    Ok(())
}

fn has_commit(db: &Path, commit: &str) -> bool {
    git_output(
        db,
        &[],
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{commit}^{{commit}}"),
        ],
    )
    .is_ok()
}

/// Write the files at `commit` from the bare repository at `db` to
/// `checkout`, with their manifest. Through an index file of its own, so the
/// repository's own index (it has none) and `HEAD` are left alone.
fn check_out(db: &Path, commit: &str, checkout: &Path) -> Result<()> {
    let sibling = |suffix: &str| {
        let mut name = checkout.file_name().unwrap_or_default().to_os_string();
        name.push(suffix);
        checkout.with_file_name(name)
    };
    let staging = sibling(".partial");
    let index = sibling(".index");

    // A staging dir left by an interrupted run starts over.
    remove_dir(&staging)?;
    let _ = std::fs::remove_file(&index);
    std::fs::create_dir_all(&staging)
        .map_err(|e| eyre!("failed to create '{}': {e}", staging.display()))?;

    let written = (|| {
        let env = [("GIT_INDEX_FILE", index.as_path())];
        let work_tree = format!("--work-tree={}", staging.display());
        git_output(
            db,
            &env,
            &[&work_tree, "read-tree", &format!("{commit}^{{tree}}")],
        )?;
        git_output(
            db,
            &env,
            &[&work_tree, "checkout-index", "--all", "--force"],
        )?;
        let manifest = manifest(&staging)?;
        std::fs::write(staging.join(MANIFEST), manifest).map_err(|e| {
            eyre!(
                "failed to write '{}': {e}",
                staging.join(MANIFEST).display()
            )
        })
    })();
    let _ = std::fs::remove_file(&index);
    if let Err(error) = written {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }

    std::fs::rename(&staging, checkout).map_err(|e| {
        eyre!(
            "failed to move dependency checkout '{}' into place at '{}': {e}",
            staging.display(),
            checkout.display()
        )
    })
}

/// Remove `dir` and everything in it; a directory that isn't there is fine.
pub(super) fn remove_dir(dir: &Path) -> Result<()> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(eyre!("failed to remove '{}': {e}", dir.display())),
    }
}

fn run_git(db: &Path, args: &[&str]) -> Result<()> {
    git_output(db, &[], args).map(|_| ())
}

/// Run `git` with `args` against the bare repository `db`, with `env` set:
/// its trimmed stdout, or an error naming the command and carrying its
/// stderr. `core.fsmonitor` is off on the command line, which wins over any
/// configuration, and `GIT_OPTIONAL_LOCKS=0` keeps reads from writing.
fn git_output(db: &Path, env: &[(&str, &Path)], args: &[&str]) -> Result<String> {
    let git_dir = format!("--git-dir={}", db.display());
    let output = std::process::Command::new("git")
        .args(["-c", "core.fsmonitor=false", &git_dir])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .envs(env.iter().copied())
        .current_dir(db)
        .output()
        .map_err(|e| {
            eyre!(
                "failed to run `git {}`: {e} (is git installed and on PATH?)",
                args.join(" ")
            )
        })?;

    if !output.status.success() {
        bail!(
            "`git {}` failed (in '{}'): {}",
            args.join(" "),
            db.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}
