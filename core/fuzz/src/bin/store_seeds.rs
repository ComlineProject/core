//! Writes the seeds of the `store_migrate` target from stores that
//! `core/tests/migrations/fixtures/generate.sh` wrote: one file for each
//! distinct blob of every version, `<role byte><the blob's bytes>` as the
//! target reads them. It only reads stores, and builds none: the stores are
//! the CLI's, from the fixture histories, and nothing else in the tree builds
//! them. The seeds are committed (`seeds/store_migrate/`), so the fuzz job
//! copies files and runs nothing more. To regenerate them:
//!
//!   bash core/tests/migrations/fixtures/generate.sh        # writes stores/format-N/
//!   cargo run --manifest-path core/fuzz/Cargo.toml --bin store_seeds -- \
//!       core/tests/migrations/stores/format-3 core/fuzz/seeds/store_migrate
//!
//! Each argument but the last is a store (a directory with `refs/`) or a
//! directory of stores (`stores/format-N/`, or a `COMLINE_FIXTURES_KEEP`
//! scratch output). Once the format 4 pull request commits the stores, they
//! are read from there. Format 3 is frozen, so seeds of it don't go stale.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use comline_core::package::build::cas::migrate::{Container, Content, Format, Node, V3};
use comline_core_fuzz::store::Role;
use comline_ir_formats::v3::codec;

/// Seeds past this are cut by the fuzz job's `-max_len`.
const LARGEST: usize = 1000;

/// The stores under `path`: itself if it is one, else each directory in it
/// that is.
fn stores(path: &Path) -> Vec<PathBuf> {
    if path.join("refs").is_dir() {
        return vec![path.to_path_buf()];
    }
    let mut found: Vec<_> = fs::read_dir(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|dir| dir.join("refs").is_dir())
        .collect();
    found.sort();
    found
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
    let mut args: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    let out = args
        .pop()
        .filter(|_| !args.is_empty())
        .expect("usage: store_seeds <store dir>... <out dir>");
    let mut written = BTreeSet::new();
    let mut read = 0;
    for store in args.iter().flat_map(|path| stores(path)) {
        read += 1;
        let container = Container::open(&store).unwrap_or_else(|e| panic!("{}: {e:#}", store.display()));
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
    assert!(read > 0, "no store in the arguments");
    fs::create_dir_all(&out).unwrap();
    // Named by what they hold, so a regeneration changes only what changed.
    for seed in &written {
        let name = comline_core::package::build::cas::Hash::from_bytes(seed).to_hex();
        fs::write(out.join(&name[..16]), seed).unwrap();
    }
    println!("{} seeds from {read} stores in {}", written.len(), out.display());
}
