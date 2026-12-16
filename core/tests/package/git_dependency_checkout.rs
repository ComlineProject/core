//! A git dependency's cached checkout is reused only while it is what its
//! pinned commit has (core#254): nothing edited, deleted, added or
//! ignored-and-planted since it was checked out. Anything else is restored
//! from the pin, and the log says so. Checkouts live in the shared cache
//! (core#346), one per pin, whoever asks for them.

use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use comline_core::package::config::dependency::{
    git_checkout_dir, git_db_dir, with_cache_root, DependencyConfig, DependencySource,
};
use comline_core::package::deps::{git_checkout, resolve, ResolvedDependency};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

const SCHEMA: &str = "struct Thing {\n    id: u64\n}\n";

/// The log lines of everything run under [`Log::capture`].
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl Subscriber for Log {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut message = Message(String::new());
        event.record(&mut message);
        self.0.lock().unwrap().push(message.0);
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

impl Log {
    /// Run `f`, returning what it returned and every line it logged.
    fn capture<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
        let log = Log::default();
        let result = tracing::subscriber::with_default(log.clone(), f);
        let lines = log.0.lock().unwrap().clone();
        (result, lines)
    }
}

fn restores(lines: &[String]) -> Vec<&String> {
    lines
        .iter()
        .filter(|line| line.contains("restoring"))
        .collect()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git must be on PATH to run this test");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A git repository at `dir` with `files` committed in it; its commit.
fn commit_repo(dir: &Path, files: &[(&str, &str)]) -> String {
    for (path, content) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    git(dir, &["init", "--quiet"]);
    git(dir, &["config", "user.email", "test@example.test"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "--quiet", "-m", "initial"]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A package's `config.idp` text. `uri` is the one thing a path-like
/// string has to be written for: a Windows path's backslashes are escapes.
fn config(extra: &str) -> String {
    format!("congregation shared_types\nspecification_version = 1\n{extra}")
}

/// A local repository holding a minimal package, and a `.gitignore` that
/// ignores a file the dependency's author has no use for, as a dependency
/// is free to.
fn fixture() -> (tempfile::TempDir, String) {
    let tmp = tempfile::tempdir().unwrap();
    let sha = commit_repo(
        tmp.path(),
        &[
            ("config.idp", &config("")),
            ("src/api.ids", SCHEMA),
            (".gitignore", "src/planted.ids\n"),
        ],
    );
    (tmp, sha)
}

fn dependency(repo: &Path, sha: &str, hash: Option<&str>) -> DependencyConfig {
    DependencyConfig {
        name: "shared_types".to_string(),
        accept_unverified: Default::default(),
        source: DependencySource::Git {
            version: "1.0.0".to_string(),
            uri: repo.to_string_lossy().to_string(),
            commit: sha.to_string(),
            hash: hash.map(str::to_string),
        },
    }
}

/// What the consumer in `root` makes of `dep`, with `root/cache` as the
/// shared cache, and what it logged.
fn resolve_in(
    root: &Path,
    dep: &DependencyConfig,
) -> (eyre::Result<ResolvedDependency>, Vec<String>) {
    resolve_with_cache(root, &root.join("cache"), dep)
}

fn resolve_with_cache(
    root: &Path,
    cache: &Path,
    dep: &DependencyConfig,
) -> (eyre::Result<ResolvedDependency>, Vec<String>) {
    Log::capture(|| with_cache_root(cache, || resolve(dep, root)))
}

fn checkout_of(root: &Path, repo: &Path, sha: &str) -> PathBuf {
    git_checkout_dir(&root.join("cache"), &repo.to_string_lossy(), sha)
}

/// A dependency fetched once and pinned to what it was then, so that a
/// later resolve compiling anything else is a hash mismatch.
struct Fetched {
    repo: tempfile::TempDir,
    sha: String,
    consumer: tempfile::TempDir,
    checkout: PathBuf,
    pin: String,
}

impl Fetched {
    fn new() -> Self {
        let (repo, sha) = fixture();
        let consumer = tempfile::tempdir().unwrap();
        let (first, lines) = resolve_in(consumer.path(), &dependency(repo.path(), &sha, None));
        let first = first.expect("the first resolve fetches the pinned commit");
        assert!(
            restores(&lines).is_empty(),
            "nothing to restore the first time: {lines:?}"
        );
        let checkout = checkout_of(consumer.path(), repo.path(), &sha);
        assert_eq!(first.resolved_path, checkout);
        let pin = format!("blake3:{}", first.content_hash.to_hex());
        Fetched {
            repo,
            sha,
            consumer,
            checkout,
            pin,
        }
    }

    /// Resolve again, under the pin the first resolve produced.
    fn resolve_again(&self) -> (ResolvedDependency, Vec<String>) {
        let dep = dependency(self.repo.path(), &self.sha, Some(&self.pin));
        let (resolved, lines) = resolve_in(self.consumer.path(), &dep);
        (resolved.expect("resolves to the pinned content"), lines)
    }
}

#[test]
fn an_edited_file_in_the_cached_checkout_is_restored() {
    let fetched = Fetched::new();
    let api = fetched.checkout.join("src/api.ids");
    std::fs::write(
        &api,
        "struct Thing {\n    id: u64\n}\nstruct Extra {\n    id: u64\n}\n",
    )
    .unwrap();

    // Compiled as it stands, this is another dependency: the pin would fail.
    let (resolved, lines) = fetched.resolve_again();

    // (A Windows checkout may have CRLF line endings, whatever was committed.)
    let restored = std::fs::read_to_string(&api).unwrap().replace("\r\n", "\n");
    assert_eq!(restored, SCHEMA, "back to the pinned commit");
    assert_eq!(resolved.context.schema_contexts.len(), 1);
    assert_eq!(restores(&lines).len(), 1, "one line says so: {lines:?}");
}

#[test]
fn a_deleted_file_in_the_cached_checkout_is_restored() {
    let fetched = Fetched::new();
    std::fs::remove_file(fetched.checkout.join("src/api.ids")).unwrap();

    let (resolved, lines) = fetched.resolve_again();

    assert!(fetched.checkout.join("src/api.ids").exists());
    assert_eq!(resolved.context.schema_contexts.len(), 1);
    assert_eq!(restores(&lines).len(), 1, "{lines:?}");
}

#[test]
fn an_added_schema_in_the_cached_checkout_is_removed() {
    let fetched = Fetched::new();
    let planted = fetched.checkout.join("src/planted_by_hand.ids");
    std::fs::write(&planted, "struct Planted {\n    id: u64\n}\n").unwrap();

    let (resolved, lines) = fetched.resolve_again();

    assert!(!planted.exists(), "removed");
    assert_eq!(
        resolved.context.schema_contexts.len(),
        1,
        "and not compiled"
    );
    assert_eq!(restores(&lines).len(), 1, "{lines:?}");
}

#[test]
fn an_ignored_planted_schema_is_cleaned_too() {
    let fetched = Fetched::new();
    // The dependency's own `.gitignore` names this file: it's still a file
    // that isn't the commit's.
    let planted = fetched.checkout.join("src/planted.ids");
    std::fs::write(&planted, "struct Planted {\n    id: u64\n}\n").unwrap();

    let (resolved, lines) = fetched.resolve_again();

    assert!(!planted.exists(), "removed");
    assert_eq!(
        resolved.context.schema_contexts.len(),
        1,
        "and not compiled"
    );
    assert_eq!(restores(&lines).len(), 1, "{lines:?}");
}

#[test]
fn a_clean_cached_checkout_is_reused_as_it_is() {
    let fetched = Fetched::new();
    // Reusing the checkout needs nothing from the repository it came from:
    // with the bare repository gone, a restore would have to fetch again.
    let db = git_db_dir(
        &fetched.consumer.path().join("cache"),
        &fetched.repo.path().to_string_lossy(),
    );
    std::fs::remove_dir_all(&db).unwrap();

    let (_, lines) = fetched.resolve_again();
    let (_, again) = fetched.resolve_again();

    assert!(!db.exists(), "not fetched again");
    assert!(restores(&lines).is_empty(), "{lines:?}");
    assert!(restores(&again).is_empty(), "{again:?}");
}

#[test]
fn a_checkout_has_no_git_directory_of_its_own() {
    let fetched = Fetched::new();
    assert!(fetched.checkout.join("config.idp").is_file());
    assert!(
        !fetched.checkout.join(".git").exists(),
        "nothing in it is read as git configuration"
    );
}

/// Two consumers pinning the same commit share one checkout, and a second
/// commit of the same repository is fetched into the same bare repository.
#[test]
fn consumers_share_checkouts_and_repositories() {
    let (repo, first) = fixture();
    let cache = tempfile::tempdir().unwrap();
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());

    let (from_a, _) = resolve_with_cache(a.path(), cache.path(), &dependency(repo.path(), &first, None));
    let (from_b, _) = resolve_with_cache(b.path(), cache.path(), &dependency(repo.path(), &first, None));
    assert_eq!(
        from_a.unwrap().resolved_path,
        from_b.unwrap().resolved_path,
        "one checkout for one pin"
    );

    std::fs::write(repo.path().join("src/more.ids"), "struct More {\n    id: u64\n}\n").unwrap();
    git(repo.path(), &["add", "."]);
    git(repo.path(), &["commit", "--quiet", "-m", "more"]);
    let second = git(repo.path(), &["rev-parse", "HEAD"]);
    let (newer, _) = resolve_with_cache(a.path(), cache.path(), &dependency(repo.path(), &second, None));
    assert_eq!(newer.unwrap().context.schema_contexts.len(), 2);

    let repositories = std::fs::read_dir(cache.path().join("git/db"))
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().path().is_dir())
        .count();
    assert_eq!(repositories, 1, "one bare repository for both commits");
    assert_eq!(std::fs::read_dir(cache.path().join("git/checkouts")).unwrap().count(), 2);
}

/// A dependency's own git dependency goes to the same cache, not inside the
/// dependency's checkout, so the checkout stays what was checked out.
#[test]
fn a_dependencys_own_git_dependency_goes_to_the_shared_cache() {
    let inner = tempfile::tempdir().unwrap();
    let inner_sha = commit_repo(
        inner.path(),
        &[("config.idp", &config("")), ("src/inner.ids", SCHEMA)],
    );
    let inner_uri = inner.path().to_string_lossy().replace('\\', "/");

    let outer = tempfile::tempdir().unwrap();
    let outer_config = config(&format!(
        "\ndependencies = {{\n    inner = {{\n        version = \"1.0.0\"\n        \
         uri = \"{inner_uri}\"\n        commit = \"{inner_sha}\"\n    }}\n}}\n"
    ));
    let outer_sha = commit_repo(
        outer.path(),
        &[("config.idp", &outer_config), ("src/outer.ids", SCHEMA)],
    );

    let consumer = tempfile::tempdir().unwrap();
    let dep = dependency(outer.path(), &outer_sha, None);
    let (first, lines) = resolve_in(consumer.path(), &dep);
    first.expect("the first resolve fetches both");
    assert!(restores(&lines).is_empty(), "{lines:?}");

    let checkout = checkout_of(consumer.path(), outer.path(), &outer_sha);
    assert!(!checkout.join(".comline").exists(), "nothing written inside the checkout");
    assert!(git_checkout_dir(&consumer.path().join("cache"), &inner_uri, &inner_sha).is_dir());

    let (again, lines) = resolve_in(consumer.path(), &dep);
    again.expect("resolves again");
    assert!(
        restores(&lines).is_empty(),
        "reused, not restored: {lines:?}"
    );
}

/// A fetch that fails partway (remote unreachable, flaky network) must
/// not leave a checkout the next attempt mistakes for a finished one.
#[test]
fn a_failed_fetch_is_retried_instead_of_reusing_a_half_made_checkout() {
    let (repo, sha) = fixture();
    let consumer = tempfile::tempdir().unwrap();
    let dep = dependency(repo.path(), &sha, None);

    // Take the remote away: the bare repository is made, the fetch fails.
    let away = repo.path().with_extension("away");
    std::fs::rename(repo.path(), &away).unwrap();
    let (result, _) = resolve_in(consumer.path(), &dep);
    let Err(error) = result else { panic!("the remote is gone") };
    assert!(error.to_string().contains("git fetch"), "names the failing git step: {error}");

    // Bring it back: the same pin now resolves, with nothing left over.
    std::fs::rename(&away, repo.path()).unwrap();
    let (result, _) = resolve_in(consumer.path(), &dep);
    result.expect("the retry fetches again");
    let leftovers: Vec<_> = std::fs::read_dir(consumer.path().join("cache/git/checkouts"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(leftovers.len(), 1, "only the finished checkout remains: {leftovers:?}");
}

/// A package named by its git source alone (a consumer's `comline.toml`)
/// is the same checkout a dependency on that pin gets.
#[test]
fn a_git_checkout_is_the_one_a_dependency_gets() {
    let fetched = Fetched::new();
    let checkout = with_cache_root(&fetched.consumer.path().join("cache"), || {
        git_checkout(&fetched.repo.path().to_string_lossy(), &fetched.sha)
    })
    .unwrap();
    assert_eq!(checkout, fetched.checkout);
}
