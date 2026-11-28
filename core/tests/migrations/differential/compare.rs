// The comparison (core#268, proof.md, "What is compared"), on real stores:
// what the engine made of the old store (`migrated`) against what the current
// core built from the same history (`fresh`), and against the old store itself
// where the table says so.
//
// Equality is on the versions' root trees, which are canonical, so equal tree
// hashes are equal bytes. Per part of a version:
//
//   a tree's entries         exactly, as decoded values; a tree that is the
//                            same hash needs no looking at
//   a dependency `manifest`  not against the fresh build (it records the hash
//                            verified at build time, under the pin scheme
//                            then in force), but against the old store's
//   `facts`                  exactly. With a step that moves a rule, the
//                            fixture's `known-differences.toml` is what is
//                            let through; no step does yet, so nothing is.
//   version, release and     exactly, through the position of the commit in the
//   parents                  history, which is the same in both stores
//   author, timestamp,       not compared: the fresh build can't share them
//   message and the hash
//
// `forget` (the square's other half) acts on the paths a step's `unknown` list
// names. There is no step, so no list: a migrated store is compared as it is.
// The format that adds a step adds `forget` here, over `Node`s instead of the
// test-only formats' JSON models (`proof/square.rs`), whose comparison reads
// payloads of types that exist only in the test tree.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::path::Path;

use comline_core::package::build::cas::migrate::{
    Container, Content, Format, Node, Report, V3Payload, V3,
};

/// The commit's place in the history, as everything a commit says that is
/// compared: its version, its release record and its parents, the commits they
/// name by position.
#[derive(Debug, PartialEq)]
struct Shape {
    version: String,
    release: Option<(String, String, Option<String>, bool, bool, Option<usize>)>,
    parents: Vec<usize>,
}

fn shape(container: &Container, position: usize) -> Shape {
    let at = |hash| container.index[hash].0;
    let commit = &container.commits[position].commit;
    Shape {
        version: commit.version.clone(),
        release: commit.release.as_ref().map(|release| {
            (
                format!("{:?}", release.computed),
                format!("{:?}", release.applied),
                release.reason.clone(),
                release.covered,
                release.stable,
                release.since.as_ref().map(at),
            )
        }),
        parents: commit.parents.iter().map(at).collect(),
    }
}

/// The refs, with each head as a position.
fn heads(container: &Container) -> BTreeMap<String, Vec<usize>> {
    container
        .refs
        .iter()
        .map(|(name, heads)| {
            use comline_core::package::build::cas::reconcile::Heads;
            let hashes = match heads {
                Heads::One(head) => vec![*head],
                Heads::Two(ours, theirs) => vec![*ours, *theirs],
            };
            (
                name.clone(),
                hashes.iter().map(|hash| container.index[hash].0).collect(),
            )
        })
        .collect()
}

/// Every blob of a version, by its path in the root tree.
fn contents<'a>(
    entries: &'a [(String, Node)],
    prefix: &str,
    into: &mut BTreeMap<String, &'a Content>,
) {
    for (name, node) in entries {
        let path = format!("{prefix}{name}");
        match node {
            Node::Dir(inside) => contents(inside, &format!("{path}/"), into),
            Node::Blob(content) => {
                into.insert(path, content);
            }
        }
    }
}

fn blobs(payload: &V3Payload) -> BTreeMap<String, &Content> {
    let mut found = BTreeMap::new();
    contents(&payload.entries, "", &mut found);
    found
}

fn short(value: &impl Debug) -> String {
    let text = format!("{value:?}");
    match text.char_indices().nth(700) {
        Some((end, _)) => format!("{}... ({} bytes)", &text[..end], text.len()),
        None => text,
    }
}

fn is_manifest(path: &str) -> bool {
    path.split('/').last() == Some("manifest")
}

/// The first part in which two versions' blobs differ, other than the
/// manifests (when `manifests` is false).
fn first_difference(a: &V3Payload, b: &V3Payload, manifests: bool) -> Option<String> {
    let (a, b) = (blobs(a), blobs(b));
    for path in a.keys().chain(b.keys()) {
        if !manifests && is_manifest(path) {
            continue;
        }
        match (a.get(path), b.get(path)) {
            (Some(x), Some(y)) if x == y => {}
            (Some(x), Some(y)) => {
                return Some(format!("{path}: {} against {}", short(x), short(y)))
            }
            (Some(x), None) => return Some(format!("{path}: {} against nothing", short(x))),
            (None, Some(y)) => return Some(format!("{path}: nothing against {}", short(y))),
            (None, None) => unreachable!(),
        }
    }
    None
}

/// Whether there is a store in `dir`: a build that refused every time leaves
/// none.
pub fn has_store(dir: &Path) -> bool {
    dir.join("refs/heads/main").is_file()
}

/// What was compared, for the test to say it wasn't vacuous.
#[derive(Debug, Default, Clone, Copy)]
pub struct Compared {
    pub versions: usize,
    pub releases: usize,
    /// Versions that vendor a dependency.
    pub with_dependencies: usize,
}

/// The migrated store against the fresh one, and the old one where it is the
/// reference. `report` is the migration's: it says which commit became which.
pub fn stores(
    old: &Path,
    migrated: &Path,
    fresh: &Path,
    report: &Report,
) -> Result<Compared, String> {
    let open = |dir: &Path, what: &str| {
        Container::open(dir).map_err(|e| format!("the {what} store doesn't read: {e:#}"))
    };
    let (old, migrated, fresh) = (
        open(old, "old")?,
        open(migrated, "migrated")?,
        open(fresh, "fresh")?,
    );

    if migrated.commits.len() != fresh.commits.len() {
        return Err(format!(
            "the migrated store has {} versions ({}), the fresh one {} ({})",
            migrated.commits.len(),
            versions(&migrated),
            fresh.commits.len(),
            versions(&fresh)
        ));
    }
    if heads(&migrated) != heads(&fresh) {
        return Err(format!(
            "the refs name {:?} in the migrated store, {:?} in the fresh one",
            heads(&migrated),
            heads(&fresh)
        ));
    }

    // The hash of a commit that migrated: the same, with no step.
    if report.from == report.to {
        for (before, after) in &report.map {
            if before != after {
                return Err(format!(
                    "a migration with no step moved the commit {before} to {after}"
                ));
            }
        }
    }

    let mut compared = Compared::default();
    for position in 0..migrated.commits.len() {
        let (m, f) = (&migrated.commits[position], &fresh.commits[position]);
        let (ours, theirs) = (shape(&migrated, position), shape(&fresh, position));
        if ours != theirs {
            return Err(format!(
                "version {} (the {position}th): migrated {ours:?}, fresh {theirs:?}",
                m.commit.version
            ));
        }
        compared.versions += 1;
        compared.releases += usize::from(m.commit.release.is_some());
        if m.commit.tree == f.commit.tree {
            let payload = V3
                .decode(&migrated.store, &m.commit.tree)
                .map_err(|e| format!("{e:#}"))?;
            compared.with_dependencies +=
                usize::from(blobs(&payload).keys().any(|path| path.starts_with("dep_")));
            continue;
        }
        let decode =
            |container: &Container,
             node: &comline_core::package::build::cas::migrate::CommitNode| {
                V3.decode(&container.store, &node.commit.tree)
                    .map_err(|e| format!("version {}: {e:#}", node.commit.version))
            };
        let (mine, other) = (decode(&migrated, m)?, decode(&fresh, f)?);
        compared.with_dependencies +=
            usize::from(blobs(&mine).keys().any(|path| path.starts_with("dep_")));
        if let Some(difference) = first_difference(&mine, &other, false) {
            return Err(format!("version {} (the {position}th) differs from what the current core builds, at {difference}", m.commit.version));
        }
    }

    // A manifest is compared with the one the old store recorded.
    for (before, after) in &report.map {
        let (Some(from), Some(to)) = (old.index.get(before), migrated.index.get(after)) else {
            return Err(format!(
                "the migration maps {before} to {after}, and one of them is not in its store"
            ));
        };
        let (from, to) = (&old.commits[from.0], &migrated.commits[to.0]);
        let kept = |a: &Container, b: &Container| -> Result<bool, String> {
            let (x, y) = (
                V3.decode(&a.store, &from.commit.tree)
                    .map_err(|e| format!("{e:#}"))?,
                V3.decode(&b.store, &to.commit.tree)
                    .map_err(|e| format!("{e:#}"))?,
            );
            let manifests = |p: &V3Payload| -> BTreeMap<String, Content> {
                blobs(p)
                    .into_iter()
                    .filter(|(path, _)| is_manifest(path))
                    .map(|(path, c)| (path, c.clone()))
                    .collect()
            };
            Ok(manifests(&x) == manifests(&y))
        };
        if !kept(&old, &migrated)? {
            return Err(format!(
                "version {}: a dependency's manifest is not the one the old store recorded",
                to.commit.version
            ));
        }
    }
    Ok(compared)
}

fn versions(container: &Container) -> String {
    container
        .commits
        .iter()
        .map(|node| node.commit.version.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}
