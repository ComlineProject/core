//! Writes the seeds of the `store_migrate` target: the blobs of the stores
//! that core builds from the fixture histories (`tests/migrations/corpus/
//! histories`), one file each, `<role byte><the blob's bytes>` as the
//! target reads them. The seeds are committed (`seeds/store_migrate/`), so
//! the fuzz job copies files and builds nothing more; this regenerates them:
//!
//!   cargo run --manifest-path core/fuzz/Cargo.toml --bin store_seeds -- core/fuzz/seeds/store_migrate
//!
//! Format 3 is frozen, so seeds of it don't go stale. A history is run with
//! core's own `build` and `release`, as `generate.sh` runs it with the CLI;
//! the actions that need a second head (`mark`, `rewind`, `reconcile`) are
//! skipped, since a seed is a blob and not a store.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use comline_core::package::build::cas::migrate::{Container, Content, Format, Node, V3};
use comline_core::package::build::{build, release, ReleaseRequest};
use comline_core::package::id;
use comline_core_fuzz::store::Role;
use comline_ir_formats::v3::codec;

/// Seeds past this are cut by the fuzz job's `-max_len`.
const LARGEST: usize = 1000;

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// `id = "<id>"` in the package's config, if it has none: seeds are the same
/// bytes each time they are made, so no id is random.
fn add_id(package: &Path, id: &str) {
    let path = package.join("config.idp");
    let source = fs::read_to_string(&path).unwrap();
    if let Some((updated, random)) = id::add_to_config_source(&source) {
        fs::write(path, updated.replacen(&random, id, 1)).unwrap();
    }
}

/// Run a history in `work`, and return the package directory it ends with.
fn run(tests: &Path, history: &Path, work: &Path) -> PathBuf {
    let mut package = PathBuf::from(".");
    let mut anonymous = 0u128;
    for line in fs::read_to_string(history.join("history")).unwrap().lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (verb, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let argument = rest.split_whitespace().next().unwrap_or("");
        match verb {
            "from" => copy_dir(&tests.join(argument), work),
            "package" => package = PathBuf::from(argument),
            "overlay" => copy_dir(&history.join(argument), work),
            "remove" => {
                let _ = fs::remove_dir_all(work.join(argument)).or_else(|_| fs::remove_file(work.join(argument)));
            }
            "build" | "release" => {
                let dir = work.join(&package);
                // What the CLI does before a build: a package gets an id.
                anonymous += 1;
                add_id(&dir, &format!("{anonymous:032x}"));
                build(&dir).unwrap_or_else(|e| panic!("{}: {line}: {e:?}", history.display()));
                if verb == "release" {
                    release(&dir, &ReleaseRequest::default())
                        .unwrap_or_else(|e| panic!("{}: {line}: {e:?}", history.display()));
                }
            }
            "id" => add_id(&work.join(argument), rest.split_whitespace().nth(1).expect("an id")),
            "mark" | "rewind" | "reconcile" => {}
            other => panic!("{}: unknown action {other}", history.display()),
        }
    }
    work.join(package)
}

fn blobs(entries: &[(String, Node)], into: &mut Vec<(Role, Vec<u8>)>) {
    for (_, node) in entries {
        match node {
            Node::Dir(inside) => blobs(inside, into),
            Node::Blob(content) => {
                let seed = match content {
                    Content::Unit(v) => (Role::Unit, codec::encode(v)),
                    Content::Config(v) => (Role::Config, codec::encode(v)),
                    Content::Docs(v) => (Role::Docs, codec::encode(v)),
                    Content::Facts(v) => (Role::Facts, codec::encode(v)),
                    Content::Unknown(v) => (Role::Unknown, codec::encode(v)),
                    Content::ProducedBy(v) => (Role::ProducedBy, codec::encode(v)),
                    Content::DependencyConfigs(v) => (Role::DependencyConfigs, codec::encode(v)),
                    Content::Manifest(bytes) => (Role::Manifest, Ok(bytes.clone())),
                    Content::Opaque(bytes) => (Role::Opaque, Ok(bytes.clone())),
                };
                into.push((seed.0, seed.1.expect("a decoded blob encodes")));
            }
        }
    }
}

fn main() {
    let out = PathBuf::from(std::env::args().nth(1).expect("the directory to write the seeds to"));
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests");
    let histories = tests.join("migrations/corpus/histories");
    fs::create_dir_all(&out).unwrap();
    let mut written = BTreeSet::new();
    let mut names: Vec<_> = fs::read_dir(&histories)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    names.sort();
    for history in names {
        let work = tempfile::tempdir().unwrap();
        let package = run(&tests, &history, work.path());
        let container = Container::open(&package.join(".comline")).expect("the store a history built");
        for node in &container.commits {
            let payload = V3
                .decode(&container.store, &node.commit.tree)
                .expect("a version of format 3");
            let mut found = vec![];
            blobs(&payload.entries, &mut found);
            for (role, bytes) in found {
                if bytes.len() >= LARGEST {
                    continue;
                }
                let mut seed = vec![role.index()];
                seed.extend(bytes);
                written.insert(seed);
            }
        }
    }
    // Named by what they hold, so a regeneration changes only what changed.
    for seed in &written {
        let name = comline_core::package::build::cas::Hash::from_bytes(seed).to_hex();
        fs::write(out.join(&name[..16]), seed).unwrap();
    }
    println!("{} seeds in {}", written.len(), out.display());
}
