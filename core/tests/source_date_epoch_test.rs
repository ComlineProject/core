// SOURCE_DATE_EPOCH fixes the timestamp of a commit (core#268, step 1.5): the
// one input of a build that isn't its sources, apart from the author. It has
// its own test binary because it sets an environment variable, which every
// other test in the process would read.

use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use comline_core::package::build::build;
use comline_core::package::build::cas::objects::Commit;
use comline_core::package::build::cas::{read_ref, Hash, ObjectStore, REF_HEAD_MAIN_FILENAME};
use comline_core::schema::ir::frozen::cas::commit::{
    create_initial_commit, create_version_commit, get_timestamp, parse_source_date_epoch,
    SOURCE_DATE_EPOCH,
};
use tempfile::TempDir;

static ENV: Mutex<()> = Mutex::new(());

/// `SOURCE_DATE_EPOCH` set to `value` (or removed) while this is alive, and
/// restored when it drops. Holds the lock: the tests run on several threads.
struct Epoch {
    previous: Option<OsString>,
    _lock: MutexGuard<'static, ()>,
}

impl Epoch {
    fn set(value: Option<&str>) -> Self {
        let lock = ENV.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = std::env::var_os(SOURCE_DATE_EPOCH);
        match value {
            Some(value) => std::env::set_var(SOURCE_DATE_EPOCH, value),
            None => std::env::remove_var(SOURCE_DATE_EPOCH),
        }
        Self {
            previous,
            _lock: lock,
        }
    }
}

impl Drop for Epoch {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(SOURCE_DATE_EPOCH, value),
            None => std::env::remove_var(SOURCE_DATE_EPOCH),
        }
    }
}

#[test]
fn test_the_variable_sets_the_timestamp() {
    let _epoch = Epoch::set(Some("1700000000"));

    assert_eq!(get_timestamp().unwrap(), 1_700_000_000);

    let tree_hash = Hash::from_bytes(b"tree");
    let initial = create_initial_commit(tree_hash, "0.1.0").unwrap();
    assert_eq!(initial.timestamp, 1_700_000_000);

    let next =
        create_version_commit(tree_hash, Hash::from_bytes(b"parent"), "0.2.0", "Build").unwrap();
    assert_eq!(next.timestamp, 1_700_000_000);
}

#[test]
fn test_without_the_variable_the_clock_is_used() {
    let _epoch = Epoch::set(None);

    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let timestamp = get_timestamp().unwrap();

    assert!(timestamp >= before);
    assert!(timestamp <= before + 60);
}

#[test]
fn test_the_epoch_is_digits_only() {
    assert_eq!(parse_source_date_epoch("0").unwrap(), 0);
    assert_eq!(
        parse_source_date_epoch("1700000000").unwrap(),
        1_700_000_000
    );
    assert_eq!(
        parse_source_date_epoch(&i64::MAX.to_string()).unwrap(),
        i64::MAX
    );

    for bad in [
        "", " ", "-1", "+1", "1.5", "1e3", " 10", "10 ", "0x10", "tomorrow", "١٢٣",
    ] {
        assert!(
            parse_source_date_epoch(bad).is_err(),
            "{bad:?} should be refused"
        );
    }
    // Digits, but not a timestamp.
    assert!(parse_source_date_epoch("9223372036854775808").is_err());
}

#[test]
fn test_an_invalid_value_fails_instead_of_reading_the_clock() {
    for bad in ["", "yesterday", "-5", "1.5"] {
        let _epoch = Epoch::set(Some(bad));

        let error = get_timestamp().unwrap_err().to_string();
        assert!(error.contains(SOURCE_DATE_EPOCH), "{error}");

        let tree_hash = Hash::from_bytes(b"tree");
        assert!(
            create_initial_commit(tree_hash, "0.1.0").is_err(),
            "{bad:?}"
        );
    }
}

/// A package with an id (a build in core doesn't add one) in `dir`.
fn package(dir: &Path, field: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("config.idp"),
        "congregation epoch\nid = \"0123456789abcdef0123456789abcdef\"\nspecification_version = 1\n",
    )
    .unwrap();
    fs::write(
        dir.join("src/api.ids"),
        format!("struct Ping {{\n    {field}: u32\n}}\n"),
    )
    .unwrap();
}

/// The head commit of the store a build of `dir` wrote.
fn head(dir: &Path) -> (Hash, Commit) {
    let hash = read_ref(dir, REF_HEAD_MAIN_FILENAME).unwrap();
    let commit = Commit::from_bytes(&ObjectStore::new(dir).read(&hash).unwrap()).unwrap();
    (hash, commit)
}

#[test]
fn test_a_build_is_the_same_bytes_in_two_directories() {
    let _epoch = Epoch::set(Some("1700000000"));

    let (a, b) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let (a, b) = (a.path().join("epoch"), b.path().join("epoch"));
    for dir in [&a, &b] {
        package(dir, "seq");
        build(dir).unwrap();
    }

    let ((hash_a, commit_a), (hash_b, _)) = (head(&a), head(&b));
    assert_eq!(commit_a.timestamp, 1_700_000_000);
    assert_eq!(
        hash_a, hash_b,
        "the same source, the same epoch and author: the same commit"
    );
}

#[test]
fn test_a_build_stops_on_an_invalid_value() {
    let _epoch = Epoch::set(Some("not-a-number"));

    let dir = TempDir::new().unwrap();
    let dir = dir.path().join("epoch");
    package(&dir, "seq");

    let error = build(&dir).unwrap_err();
    assert!(
        format!("{error:?}").contains(SOURCE_DATE_EPOCH),
        "{error:?}"
    );
}
