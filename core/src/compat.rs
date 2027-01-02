//! What a frozen version provides for checking compatibility at connection
//! time (`comline.handshake@2`, runtime#15): the package id, each protocol's line and
//! wire-shape hash, each function's "since" version, and each wire entry's
//! name and parameter hash.
//!
//! - **Line:** the release at which a protocol last had a breaking change,
//!   by the diff's rules (`schema::ir::diff`): its own breaking changes and
//!   those of the declarations it reaches (dependencies' included, by
//!   reach). A break elsewhere in the package doesn't move it; a change to
//!   the package's wire defaults (`wire.format`, `wire.envelope`,
//!   `handshake`'s name and wire parameters) moves every protocol's. A
//!   handshake's policies are each end's own, so changing one moves no line,
//!   even where giving up version honesty makes it major. Before 1.0 a
//!   breaking change makes a `0.x` minor release, so the line is that
//!   release.
//! - **Since:** the release in which a function first appeared in its
//!   protocol. One removed and later added again starts again.
//!
//! Both name **releases** only. A build between releases (`0.4.0-dev.2`)
//! carries the lines of the release it leads to (`0.4.0`); `comline
//! package release` renames them if the release it makes is another version (a
//! raised bump, or 1.0). Both are computed against the last release, not
//! build by build, so what a series of builds did and undid doesn't count.
//!
//! - **Number:** each protocol's `u16` wire number, unique in the package,
//!   and each function's, unique in its protocol (core#127). Numbered
//!   against the last release too: what it fixed never changes, and a
//!   build after it numbers what it added above every number the scope
//!   has ever had, retired ones included. A number becomes binding at
//!   `comline package release`; until then a reconcile (core#198) renumbers it.
//!   A number whose item is gone is retired and never reused. `@id = N`
//!   writes one out; see [`number_scope`].
//!
//! - **Identity:** what each number stands for, which the handshake compares
//!   beside the number (core#440). Until a release fixes them, two builds can
//!   give one number to different items, and the numbers alone wouldn't show
//!   it. A protocol's is the path its number was first released under, so a
//!   rename doesn't change it. A function's is its name and what its calls
//!   carry, as of the release that fixed both its number and its protocol's
//!   line, so a compatible change made since doesn't change it: the enum
//!   variants and the errors its calls gained are listed beside it, each with
//!   its own ([`AdditionFacts`]). What no release has fixed yet is identified
//!   by what the version declares.
//!
//! - **WireEntries:** a protocol's format, envelope and handshake are read from
//!   the declarations the package sees, its own and its dependencies' (what
//!   `inspect` reads), so an envelope a dependency declares decides the
//!   default format, and a profile it declares is in the wire entry's
//!   parameters (`profile`). A version stores each dependency's frozen
//!   config in its `dep_<name>` tree for that (core#251). One stored before
//!   that doesn't have them: they are **unseen**, not empty, so a wire entry
//!   it can't find is unknown (`profile = "unknown"`, see
//!   [`WireEntryFacts::is_unknown`]) and its format a guess, the rules read
//!   the strictest facts, and a comparison against it lists what it
//!   couldn't see (`Comparison::unseen`) and is at least a patch.
//!
//! - **Connection sets:** a named set (core#300) can state a wire of its own, so
//!   what depends on the wire is worked out once more for each protocol in it
//!   ([`ConnectionSetFacts`]). Its number and its line are the package's. The line
//!   only sees what breaks on the package's wire, so where a set's is stricter,
//!   what a release fixed isn't relied on ([`line_sees`]). Only a compiled
//!   package says its sets; a stored version doesn't have them until core#302.
//!
//! They need history, so each build records them in its root tree, as a
//! `facts` blob ([`FACTS_ENTRY`]) beside `config` and `docs`; a version
//! built before that gets them computed when read. The hashes need only
//! the version itself, and an identity only the release that fixed it, so
//! both are computed on demand.

//
mod identities;

// Standard Uses
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

// Crate Uses
use crate::package::build::cas::build::{compare, last_release};
use crate::package::build::cas::object_store::ObjectStore;
use crate::package::build::cas::objects::{Blob, Commit, EntryMode, Tree};
use crate::package::build::cas::object_store::ensure_compatible_store;
use crate::package::build::cas::refs::{REF_HEAD_MAIN_FILENAME, read_ref, ref_exists};
use crate::package::build::cas::storage::{from_cbor, to_cbor, Hash};
use crate::package::config::ir::context::ProjectContext;
use crate::package::config::ir::diff::ConfigChange;
use crate::package::config::ir::frozen::cas::blob::StoredConfigs;
use crate::schema::ir::frozen::unit_items;
use crate::package::config::ir::frozen::FrozenUnit as ConfigUnit;
use crate::schema::idl::annotations::HandshakeValue;
use crate::schema::ir::compiler::connection_sets::{ConnectionSet, Member};
use crate::schema::ir::diff::{
    concerns_protocol, protocol_reach, variant_names, BreakingChange, Names, WireFacts,
};
use crate::schema::ir::frozen::types::TypeRef;
use crate::schema::ir::frozen::unit::{max_depth, property, schema_namespace, ConfigValue, FrozenUnit};
use crate::schema::ir::provenance::Provenance;
use crate::schema::ir::resolve::{Found, Resolver, Unresolved};
use crate::schema::ir::unverified::WireEntries;
use crate::wire::frozen::{freeze_kind, freeze_name};
use identities::{identify, protocol_identity, Calls};

// External Uses
use comline_catalog::fact;
use eyre::{bail, Result};
use serde_derive::{Deserialize, Serialize};


/// The root tree entry holding a version's [`History`].
pub const FACTS_ENTRY: &str = "facts";

type Schemas = Vec<Vec<FrozenUnit>>;

/// What history gives each protocol: stored per version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    pub protocols: Vec<ProtocolHistory>,
    /// Protocol numbers the package has had and no protocol holds now,
    /// by number: never assigned again.
    
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired: Vec<Retired>,
    /// Whether the numbers were assigned. `false` in a history stored
    /// before there were any: they're computed when it's read.
    
    #[serde(default)]
    pub numbered: bool,
}

/// One protocol's line and its functions' "since" versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolHistory {
    /// Its qualified path, `namespace::Protocol`: protocols of the same name
    /// in two schemas are two protocols.
    pub path: String,

    /// The release at which it last broke.
    pub line: String,
    
    /// Its wire number, unique in the package.
    #[serde(default)]
    pub number: u16,
    
    /// In wire (declaration) order.
    pub functions: Vec<FunctionHistory>,
    
    /// Function numbers it has had and no function holds now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired: Vec<Retired>,
    
    /// The format, envelope and handshake it used, resolved when this version
    /// was built, so a later change to core's defaults can't change what this
    /// version is read as. Empty in a history stored before they were
    /// recorded: they're then resolved when read. Stored as `encodings`,
    /// each with its kind's and name's stored spellings ([`crate::wire::frozen`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty", rename = "encodings", with = "stored_wire_facts")]
    pub wire_entries: Vec<WireEntryFacts>,
}

/// A function and the release it first appeared in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionHistory {
    pub name: String,
    
    pub since: String,

    /// Its wire number, unique in its protocol.
    #[serde(default)]
    pub number: u16,
}

/// A number no item holds any more, and the item that last held it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retired {
    pub number: u16,
    
    /// The protocol's path, or the function's name.
    pub name: String,
}

/// Everything a version provides for `comline.handshake@2`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageFacts {
    /// `id` in `config.idp`; `None` for a version built without one.
    pub id: Option<String>,
    
    /// The version these are the facts of.
    pub version: String,
    
    /// The package's own protocols, in schema and declaration order.
    pub protocols: Vec<ProtocolFacts>,
    
    /// Every wire entry the protocols use, by kind then name.
    pub wire_entries: Vec<WireEntryFacts>,
    
    /// The named connection sets of a compiled package, by name. Empty for one
    /// without `@connection`, and for a stored version, which doesn't record
    /// them (core#302): there it doesn't mean that it had none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connection_sets: Vec<ConnectionSetFacts>,
}

/// What a package provides on the connection of one of its sets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionSetFacts {
    /// Its name in `@connection`.
    pub name: String,
    
    /// The protocols in it, in schema and declaration order, as they are on the
    /// set's wire. A protocol's path, line, number and identity are those it has
    /// among the package's, and so are its functions' names, numbers and "since";
    /// its shape hash, its functions' identities and its additions may not be.
    pub protocols: Vec<ProtocolFacts>,
    
    /// Every wire entry of the set, by kind then name.
    pub wire_entries: Vec<WireEntryFacts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolFacts {
    /// `namespace::Protocol`: what the facts are keyed by.
    pub path: String,
    
    /// The schema it's declared in.
    pub namespace: String,
    pub name: String,
    pub line: String,
    
    /// Its wire number, unique in the package.
    pub number: u16,
    
    /// What the number stands for: blake3, hex, of the path it was first
    /// released under. Two versions that give the number to one protocol
    /// have the same, whatever it's called in each.
    pub identity: String,
    
    /// blake3, hex, of the protocol's canonical wire shape ([`shape_hash`]).
    pub shape_hash: String,
    
    pub functions: Vec<FunctionFacts>,
    
    /// What its functions' calls carry that they didn't as of the release that
    /// fixed each function's identity, by path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additions: Vec<AdditionFacts>,
}

/// A function of a [`ProtocolFacts`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionFacts {
    pub name: String,
    
    /// The release it first appeared in.
    pub since: String,
    
    /// Its wire number, unique in its protocol.
    pub number: u16,
    
    /// What the number stands for: blake3, hex, of the function's name and
    /// what its calls carry, as of the release that fixed it. In two versions
    /// that have the protocol at one line, a number with another identity is
    /// another function.
    pub identity: String,
}

/// The numbers added at one place in a protocol's calls: to an enum, whose
/// variants travel by position, or as an error, which travels by its ordinal.
/// Two builds can each give one of them to another variant or error, and the
/// functions' identities, the same in both, wouldn't show it (core#440).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdditionFacts {
    /// The path of the enum or the error.
    pub path: String,
    
    /// The same in every version of the package that has the protocol at this
    /// line, whatever the path is there: blake3, hex, of the path the enum had
    /// when a release first carried it, or of `error` and the ordinal.
    pub place: String,
    
    /// The numbers of the functions whose calls carry it, ascending. Only those
    /// a release had: any other's identity covers all it carries.
    pub functions: Vec<u16>,
    
    /// Ascending by number.
    pub added: Vec<AddedFacts>,
}

/// A number of an [`AdditionFacts`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddedFacts {
    /// The variant's or the error's name.
    pub name: String,
    
    /// The variant's position, or the error's ordinal.
    pub number: u32,
    
    /// What the number stands for: blake3, hex, of the variant's name, or of
    /// the error's and what it holds, as first released.
    pub identity: String,
}

/// A history's [`WireEntryFacts`], as stored: their kind and name in the stored
/// spellings (`framing`, `datagram@3`), thawed when read.
mod stored_wire_facts {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::WireEntryFacts;
    use crate::wire::frozen::{freeze_kind, freeze_name, thaw_kind, thaw_name};

    pub fn serialize<S: Serializer>(facts: &[WireEntryFacts], s: S) -> Result<S::Ok, S::Error> {
        let stored: Vec<WireEntryFacts> = facts
            .iter()
            .map(|f| WireEntryFacts { kind: freeze_kind(&f.kind).to_string(), name: freeze_name(&f.name).to_string(), ..f.clone() })
            .collect();
        stored.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<WireEntryFacts>, D::Error> {
        let mut facts = Vec::<WireEntryFacts>::deserialize(d)?;
        for f in &mut facts {
            f.kind = thaw_kind(&f.kind).to_string();
            f.name = thaw_name(&f.name).to_string();
        }
        Ok(facts)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireEntryFacts {
    /// `format`, `envelope` or `handshake`.
    pub kind: String,
    
    /// The canonical name (`comline.packed@1`, `comline.call@2`, `comline.handshake@1`).
    pub name: String,
    
    /// Its parameters that aren't at their default: an envelope's
    /// `{ name = ..., k = v }` entries other than `name`, and a handshake's wire
    /// parameters (its policies are each end's own, so two ends differing in
    /// them still agree). Plus `profile`: a declared wire entry's profile hash.
    pub params: BTreeMap<String, String>,
    
    /// blake3, hex, of the CBOR of `(kind, name, params)`.
    pub param_hash: String,
}

// ---------- reading and storing ----------

/// A version's stored history, if its tree has one.
pub fn read_history(store: &ObjectStore, tree: &Tree) -> Result<Option<History>> {
    crate::package::build::cas::entries::require_known(store, tree)?;
    
    let Some(entry) = tree.entries.iter().find(|e| e.name == FACTS_ENTRY && e.mode == EntryMode::Blob)
    else {
        return Ok(None);
    };
    
    let blob = Blob::from_bytes(&store.read(&entry.hash)?)?;
    
    Ok(Some(from_cbor(&blob.content)?))
}

/// Store `history` as a blob, for a root tree's [`FACTS_ENTRY`].
pub fn write_history(store: &ObjectStore, history: &History) -> Result<Hash> {
    store.write(&Blob::new(to_cbor(history)?).to_bytes()?)
}

/// `tree` without its [`FACTS_ENTRY`].
pub fn without_facts(tree: &Tree) -> Tree {
    Tree { entries: tree.entries.iter().filter(|e| e.name != FACTS_ENTRY).cloned().collect() }
}

/// `tree` with `history` as its [`FACTS_ENTRY`], replacing any it had.
pub fn with_facts(store: &ObjectStore, tree: &Tree, history: &History) -> Result<Tree> {
    let mut tree = without_facts(tree);
    
    tree.add_entry(EntryMode::Blob, FACTS_ENTRY.to_string(), write_history(store, history)?);
    
    Ok(tree)
}

/// The release a commit's version is, or leads to: `0.4.0-dev.2` -> `0.4.0`.
pub fn release_of(version: &str) -> String {
    match semver::Version::parse(version) {
        Ok(v) => semver::Version::new(v.major, v.minor, v.patch).to_string(),
        Err(_) => version.to_string(),
    }
}

/// The history of the commit `hash`: stored, or computed for a version
/// built before it was stored.
pub fn history_of_commit(store: &ObjectStore, hash: &Hash) -> Result<History> {
    let commit = Commit::from_bytes(&store.read(hash)?)?;
    let tree = Tree::from_bytes(&store.read(&commit.tree)?)?;
    
    stored_or(store, &tree, || compute_history_of_commit(store, &commit, &tree))
}

/// The history `tree` stores, with what it lacks taken from `compute`.
fn stored_or(store: &ObjectStore, tree: &Tree, compute: impl FnOnce() -> Result<History>) -> Result<History> {
    match read_history(store, tree)? {
        Some(history) if history.numbered => Ok(history),
        // Stored before numbers were: its lines and "since" as stored, its
        // numbers computed as a build would have assigned them.
        Some(mut history) => {
            let computed = compute()?;
            for p in &mut history.protocols {
                let Some(c) = computed.protocols.iter().find(|c| c.path == p.path) else { continue };
                p.number = c.number;
                p.retired = c.retired.clone();
                p.wire_entries = c.wire_entries.clone();
                for f in &mut p.functions {
                    if let Some(cf) = c.functions.iter().find(|cf| cf.name == f.name) {
                        f.number = cf.number;
                    }
                }
            }
            history.retired = computed.retired;
            history.numbered = true;
            Ok(history)
        }
        None => compute(),
    }
}

/// The history of `commit` computed from what came before, ignoring any it
/// stores. Recomputing a stored one gives it back (the test of
/// reproducibility).
pub fn compute_history_of_commit(store: &ObjectStore, commit: &Commit, tree: &Tree) -> Result<History> {
    let previous = match commit.parents.first() {
        Some(parent) => last_release(store, *parent)?.0,
        None => None,
    };
    let previous = match previous {
        Some((hash, release)) => {
            let release_tree = Tree::from_bytes(&store.read(&release.tree)?)?;
            Some((history_of_commit(store, &hash)?, release_tree))
        }
        None => None,
    };

    history(store, previous.as_ref().map(|(h, t)| (h, t)), tree, &release_of(&commit.version))
}

/// The history of the version `tree`, which is or leads to the release
/// `target`, after the last release (its history and tree), if any.
pub fn history(
    store: &ObjectStore,
    previous: Option<(&History, &Tree)>,
    tree: &Tree,
    target: &str,
) -> Result<History> {
    let new = Loaded::of(store, tree)?;
    let Some((before, old_tree)) = previous else {
        return first_history(&new, target);
    };
    let old = Loaded::of(store, old_tree)?;
    
    let comparison = compare(store, old_tree, tree)?;
    let dependency_breaking: Vec<_> =
        comparison.dependency_changes.iter().flat_map(|d| &d.changes.breaking_changes).collect();
    
    // The package's handshake isn't compared here: core freezes it into
    // every protocol it reaches (where it isn't `comline.handshake@1`, what an absent
    // one means), so each protocol's own diff sees it, read as it was built.
    let package_wire_moved = comparison.config_changes.0.iter().any(|c| {
        matches!(c, ConfigChange::WireFormatChanged { .. } | ConfigChange::WireEnvelopeChanged { .. })
    });

    let every: Vec<&[Vec<FrozenUnit>]> = old.all().chain(new.all()).collect();
    let names = Names::of((&old.own, &old.dependencies), (&new.own, &new.dependencies));
    
    // Renames keep a protocol's history: a namespace or a protocol renamed
    // is the same protocol under another path.
    let namespace_renames: Vec<(&str, &str)> = comparison
        .schema_changes
        .breaking_changes
        .iter()
        .filter_map(|c| match c {
            BreakingChange::RenamedNamespace { old_name, new_name } => Some((old_name.as_str(), new_name.as_str())),
            _ => None,
        })
        .collect();
    
    let protocol_renames: Vec<(&str, &str)> = comparison
        .schema_changes
        .breaking_changes
        .iter()
        .filter_map(|c| match c {
            BreakingChange::RenamedProtocol { old_name, new_name } => Some((old_name.as_str(), new_name.as_str())),
            _ => None,
        })
        .collect();
    let old_paths: BTreeSet<String> =
        old.protocols().into_iter().map(|d| protocol_path(d.namespace, d.name)).collect();
    let (old_wire, new_wire) = (old.wire_entries(), new.wire_entries());
    let mut facts = WireFacts::of(
        (&old.own, &old.configs.own, &old_wire),
        (&new.own, &new.configs.own, &new_wire),
    );
    facts.numbers = number_map(before);

    let mut protocols = vec![];
    let mut earliers = vec![];
    for ProtocolDecl { namespace, name, parameters, functions } in new.protocols() {
        // Where it was at the last release.
        let was_namespace = namespace_renames
            .iter()
            .find(|(_, to)| *to == namespace)
            .map_or(namespace, |(from, _)| *from);
        let was_name = protocol_renames.iter().find(|(_, to)| *to == name).map_or(name, |(from, _)| *from);
        let was: Option<(&str, &str)> = [(was_namespace, was_name), (was_namespace, name)]
            .into_iter()
            .find(|(ns, n)| old_paths.contains(&protocol_path(ns, n)));
        let earlier = was.and_then(|(ns, n)| {
            let path = protocol_path(ns, n);
            before.protocols.iter().find(|p| p.path == path)
        });

        // Its own changes: the diff with every other protocol left out, so
        // a change to one of the same name elsewhere isn't its; then what
        // it reaches, here and in dependencies.
        let (old_ns, old_name) = was.unwrap_or((namespace, name));
        let own = names.compare(
            &only_protocol(&old.own, old_ns, old_name),
            &only_protocol(&new.own, namespace, name),
            &facts,
        );
        let namespaces = [old_ns, namespace];
        let mut reach = protocol_reach(name, Some(&namespaces), &every);
        reach.extend(protocol_reach(old_name, Some(&namespaces), &every));
        let broke = own.breaking_changes.iter().any(|c| concerns_protocol(c, name, &reach) || concerns_protocol(c, old_name, &reach))
            // A dependency's own protocols are never this one.
            || dependency_breaking.iter().any(|c| concerns_protocol(c, "", &reach));
        let line = match earlier {
            Some(p) if !broke && !package_wire_moved => p.line.clone(),
            _ => target.to_string(),
        };
        let functions = functions
            .into_iter()
            .map(|(f, _)| {
                let since = earlier
                    .and_then(|p| p.functions.iter().find(|e| e.name == f))
                    .map_or_else(|| target.to_string(), |e| e.since.clone());
                FunctionHistory { name: f.to_string(), since, number: 0 }
            })
            .collect();
        protocols.push(ProtocolHistory {
            path: protocol_path(namespace, name),
            line,
            number: 0,
            functions,
            retired: vec![],
            wire_entries: wire_in_play(parameters, &new.configs),
        });
        earliers.push(earlier);
    }
    
    let mut history = History { protocols, retired: vec![], numbered: false };
    number(&mut history, Some(before), &earliers, &new)?;
    
    Ok(history)
}

/// The history of a first version, not numbered yet: everything is `target`'s.
fn unnumbered_history(new: &Loaded, target: &str) -> History {
    let protocols = new
        .protocols()
        .into_iter()
        .map(|ProtocolDecl { namespace, name, parameters, functions }| ProtocolHistory {
            path: protocol_path(namespace, name),
            line: target.to_string(),
            number: 0,
            functions: functions
                .into_iter()
                .map(|(f, _)| FunctionHistory { name: f.to_string(), since: target.to_string(), number: 0 })
                .collect(),
            retired: vec![],
            wire_entries: wire_in_play(parameters, &new.configs),
        })
        .collect();
    
    History { protocols, retired: vec![], numbered: false }
}

/// The history of a first version, numbered from 0 in declaration order
/// (written `@id`s aside).
fn first_history(new: &Loaded, target: &str) -> Result<History> {
    let mut history = unnumbered_history(new, target);
    let earliers = vec![None; history.protocols.len()];
    
    number(&mut history, None, &earliers, new)?;
    
    Ok(history)
}

// ---------- numbers ----------

/// A history's numbers as [`WireFacts::numbers`] keys them.
pub fn number_map(history: &History) -> BTreeMap<String, u16> {
    let mut numbers = BTreeMap::new();
    if !history.numbered { return numbers; }

    for p in &history.protocols {
        numbers.insert(p.path.clone(), p.number);
        for f in &p.functions {
            numbers.insert(format!("{}.{}", p.path, f.name), f.number);
        }
    }
    
    numbers
}

/// Number `history`'s protocols and functions (`history.protocols` in the
/// order of `new.protocols()`), against the last release's history
/// `before`, where `earliers[i]` is protocol `i` as that release had it
/// (renames followed), if it had it.
fn number(
    history: &mut History,
    before: Option<&History>,
    earliers: &[Option<&ProtocolHistory>],
    new: &Loaded,
) -> Result<()> {
    let declared = new.protocols();
    
    let mut items = vec![];
    for (d, earlier) in declared.iter().zip(earliers) {
        let path = protocol_path(d.namespace, d.name);
        let explicit = explicit_id(d.parameters, &format!("protocol `{path}`"))?;
        items.push(Item { name: path, earlier: earlier.map(|e| e.path.clone()), explicit });
    }

    let (released, retired): (Vec<(String, u16)>, &[Retired]) = match before {
        Some(b) => (b.protocols.iter().map(|p| (p.path.clone(), p.number)).collect(), &b.retired),
        None => (vec![], &[]),
    };
    
    let (numbers, retired) = number_scope("protocol", "the package", &released, retired, &items)?;
    history.retired = retired;

    for (((p, d), earlier), number) in history.protocols.iter_mut().zip(&declared).zip(earliers).zip(numbers) {
        p.number = number;
        
        let mut items = vec![];
        for (f, parameters) in &d.functions {
            let explicit = explicit_id(parameters, &format!("function `{}.{f}`", p.path))?;
            items.push(Item { name: f.to_string(), earlier: Some(f.to_string()), explicit });
        }
        
        let (released, retired): (Vec<(String, u16)>, &[Retired]) = match earlier {
            Some(e) => (e.functions.iter().map(|f| (f.name.clone(), f.number)).collect(), &e.retired),
            None => (vec![], &[]),
        };
        
        let scope = format!("protocol `{}`", p.path);
        let (numbers, retired) = number_scope("function", &scope, &released, retired, &items)?;
        for (f, n) in p.functions.iter_mut().zip(numbers) {
            f.number = n;
        }
        
        p.retired = retired;
    }

    history.numbered = true;
    
    Ok(())
}

/// One item to number: its name now, its name at the last release if it
/// was there, and the `@id` written on it.
struct Item {
    name: String,
    earlier: Option<String>,
    explicit: Option<u16>,
}

/// Number one scope's items (a package's protocols, or a protocol's
/// functions), given what the last release numbered (`released`, by name)
/// and had retired. Returns each item's number, and the scope's retired
/// numbers after.
///
/// - An `@id` wins. It's unique in the scope, and it can't be a number
///   that history shows belonged to another item (the reuse guard): that
///   would make an old peer call the wrong thing.
/// - An item the release had keeps its number.
/// - A new item gets the next number above every number the scope has
///   ever had (released and retired), skipping any taken by an `@id`.
/// - A number the release had that no item holds now is retired.
///
/// Every number is computed against the release, so the numbers a build
/// assigned and a later build of the same line undid don't count: until
/// a release fixes them, numbers are provisional.
fn number_scope(
    what: &str,
    scope: &str,
    released: &[(String, u16)],
    retired: &[Retired],
    items: &[Item],
) -> Result<(Vec<u16>, Vec<Retired>)> {
    // Who each number has belonged to.
    let mut owner: BTreeMap<u16, &str> = BTreeMap::new();
    for r in retired {
        owner.insert(r.number, &r.name);
    }
    for (name, n) in released {
        owner.insert(*n, name);
    }

    let mut used: BTreeMap<u16, &str> = BTreeMap::new();
    for item in items {
        let Some(id) = item.explicit else { continue };
        if let Some(other) = used.insert(id, &item.name) {
            bail!(
                "{what}s `{other}` and `{}` both have `@id = {id}`: an id is unique in {scope}",
                item.name
            );
        }

        if let Some(was) = owner.get(&id) {
            if *was != item.name && item.earlier.as_deref() != Some(*was) {
                bail!(
                    "`@id = {id}` on {what} `{}`: {id} was {what} `{was}`'s number in an earlier \
                     release, and a number is never reused, since an older peer would call `{was}`; \
                     pick another id",
                    item.name
                );
            }
        }
    }

    let mut numbers: Vec<Option<u16>> = vec![None; items.len()];
    for (i, item) in items.iter().enumerate() {
        if let Some(id) = item.explicit {
            numbers[i] = Some(id);
            continue;
        }

        let kept = item
            .earlier
            .as_ref()
            .and_then(|e| released.iter().find(|(name, _)| name == e))
            .map(|(_, n)| *n);
        
        if let Some(n) = kept.filter(|n| !used.contains_key(n)) {
            numbers[i] = Some(n);
            used.insert(n, &item.name);
        }
    }

    let mut next: u32 = owner.keys().next_back().map_or(0, |n| u32::from(*n) + 1);
    for (i, item) in items.iter().enumerate() {
        if numbers[i].is_some() { continue; }

        while next <= u32::from(u16::MAX) && used.contains_key(&(next as u16)) {
            next += 1;
        }

        if next > u32::from(u16::MAX) {
            bail!("no {what} number is left for `{}` in {scope}: all 65536 have been used", item.name);
        }
        
        numbers[i] = Some(next as u16);
        used.insert(next as u16, &item.name);
        next += 1;
    }

    let retired = owner
        .iter()
        .filter(|(n, _)| !used.contains_key(n))
        .map(|(n, name)| Retired { number: *n, name: name.to_string() })
        .collect();
    
    Ok((numbers.into_iter().map(|n| n.expect("numbered")).collect(), retired))
}

/// The `@id = N` written on a protocol or function, if any.
fn explicit_id(parameters: &[FrozenUnit], what: &str) -> Result<Option<u16>> {
    for p in parameters {
        let FrozenUnit::Property { name, value } = p else { continue };
        if name != "id" { continue; }

        return match value {
            ConfigValue::Integer(n) => match u16::try_from(*n) {
                Ok(n) => Ok(Some(n)),
                Err(_) => {
                    bail!("`@id = {n}` on {what}: an id is a u16, from 0 to 65535");
                }
            },
            other => {
                bail!("`@id` on {what} is {other:?}: an id is an integer, from 0 to 65535");
            }
        };
    }
    
    Ok(None)
}

/// `history` with every version `from` named as `to`: a release made as
/// another version than its builds led to.
pub fn renamed(history: &History, from: &str, to: &str) -> History {
    let rename = |v: &String| if v == from { to.to_string() } else { v.clone() };
    History {
        protocols: history
            .protocols
            .iter()
            .map(|p| ProtocolHistory {
                path: p.path.clone(),
                line: rename(&p.line),
                number: p.number,
                functions: p
                    .functions
                    .iter()
                    .map(|f| FunctionHistory { name: f.name.clone(), since: rename(&f.since), number: f.number })
                    .collect(),
                retired: p.retired.clone(),
                wire_entries: p.wire_entries.clone(),
            })
            .collect(),
        retired: history.retired.clone(),
        numbered: history.numbered,
    }
}

/// A protocol's qualified path: `namespace::Protocol`.
pub fn protocol_path(namespace: &str, name: &str) -> String {
    if namespace.is_empty() {
        name.to_string()
    } else {
        format!("{namespace}::{name}")
    }
}

/// `schemas` with every protocol but `namespace::name` left out.
fn only_protocol(schemas: &Schemas, namespace: &str, name: &str) -> Schemas {
    schemas
        .iter()
        .map(|units| {
            let here = schema_namespace(units).unwrap_or("");
            units
                .iter()
                .filter(|u| match u {
                    FrozenUnit::Protocol(unit_items::Protocol { name: n, .. }) => here == namespace && n == name,
                    _ => true,
                })
                .cloned()
                .collect()
        })
        .collect()
}

/// A protocol as declared: where, its annotations, and its functions with
/// theirs, in order.
struct ProtocolDecl<'a> {
    namespace: &'a str,
    name: &'a str,
    parameters: &'a [FrozenUnit],
    functions: Vec<(&'a str, &'a [FrozenUnit])>,
}

/// Where a stored version's schemas came from. The format-3 IR records no
/// provenance, so it is worked out here, once, from what the version does
/// keep: the `dep_<name>` entries of its tree, and the namespace rule, which
/// has been exact since the shadowing guard (core#256). `std` is built in and
/// never vendored (no `dep_std` entry) yet compiled into every build, so it
/// is its own provenance, compared by reach like a dependency.
///
/// This is the only place a stored schema's provenance is read off its
/// namespace; everything that splits a package's schemas from the others'
/// asks it.
pub struct StoredProvenance {
    dependencies: BTreeSet<String>,
}

impl StoredProvenance {
    /// The provenance of the schemas of `trees`, the vendored dependencies
    /// of any of them being the dependencies.
    pub fn of<'t>(trees: impl IntoIterator<Item = &'t Tree>) -> Self {
        StoredProvenance {
            dependencies: trees.into_iter().flat_map(vendored).map(str::to_string).collect(),
        }
    }

    /// The provenance of one schema, from its frozen units.
    pub fn of_schema(&self, units: &[FrozenUnit]) -> Provenance {
        schema_namespace(units).map_or(Provenance::Own, |ns| Provenance::of_namespace(ns, &self.dependencies))
    }
}

/// A build tree's vendored dependencies: its `dep_<name>` entries. How a
/// version *stores* what it vendored; [`StoredProvenance`] is what says where
/// a schema came from.
pub fn vendored(tree: &Tree) -> impl Iterator<Item = &str> {
    tree.entries
        .iter()
        .filter(|e| e.mode == EntryMode::Tree)
        .filter_map(|e| e.name.strip_prefix("dep_"))
}

/// A stored version: its own schemas, its dependencies' (vendored), and
/// its configs, its own and its dependencies' (what a version stored before
/// core#251 doesn't hold of them is unseen, see [`StoredConfigs`]).
struct Loaded {
    own: Schemas,
    /// The other packages' schemas, by the package they came from: a
    /// dependency's name, or `std`.
    dependencies: BTreeMap<String, Schemas>,
    configs: StoredConfigs,
}

impl Loaded {
    fn of(store: &ObjectStore, tree: &Tree) -> Result<Self> {
        use crate::schema::ir::frozen::cas::blob::load_schema_from_tree;

        let provenance = StoredProvenance::of([tree]);
        let mut own = vec![];
        let mut dependencies: BTreeMap<String, Schemas> = BTreeMap::new();
        for entry in &tree.entries {
            if entry.mode == EntryMode::Tree && entry.name.starts_with("schema_") {
                let schema_tree = Tree::from_bytes(&store.read(&entry.hash)?)?;
                let units = load_schema_from_tree(store, &schema_tree)?;
                match provenance.of_schema(&units).package() {
                    Some(package) => dependencies.entry(package.to_string()).or_default().push(units),
                    None => own.push(units),
                }
            }
        }
        let configs = StoredConfigs::read(store, tree)?;
        Ok(Loaded { own, dependencies, configs })
    }

    /// The wire entry declarations the version sees: its own and its
    /// dependencies', complete where it stored them all.
    fn wire_entries(&self) -> WireEntries<'_> {
        self.configs.wire_entries()
    }

    fn all(&self) -> impl Iterator<Item = &[Vec<FrozenUnit>]> {
        std::iter::once(self.own.as_slice()).chain(self.dependencies.values().map(Vec::as_slice))
    }

    /// The package's own protocols and their functions, in order. Std's
    /// schemas aren't the package's, and aren't among its own.
    fn protocols(&self) -> Vec<ProtocolDecl<'_>> {
        let mut found = vec![];
        for units in &self.own {
            for unit in units {
                if let FrozenUnit::Protocol(unit_items::Protocol { name, functions, parameters, .. }) = unit {
                    let functions = functions
                        .iter()
                        .filter_map(|f| match f {
                            FrozenUnit::Function(unit_items::Function { name, parameters, .. }) => {
                                Some((name.as_str(), parameters.as_slice()))
                            }
                            _ => None,
                        })
                        .collect();
                    found.push(ProtocolDecl {
                        namespace: schema_namespace(units).unwrap_or(""),
                        name: name.as_str(),
                        parameters: parameters.as_slice(),
                        functions,
                    });
                }
            }
        }
        found
    }
}

// ---------- the facts ----------

/// The facts of a built version: the latest build, or the version
/// `version` (`0.3.0`, `0.4.0-dev.2`) in its history.
pub fn facts(project_path: &Path, version: Option<&str>) -> Result<PackageFacts> {
    // Read-only, and refuses a store in another format without touching it.
    ensure_compatible_store(project_path)?;
    
    if !ref_exists(project_path, REF_HEAD_MAIN_FILENAME) {
        bail!("nothing built yet: run `comline package build` first");
    }
    let store = ObjectStore::new(project_path);
    let mut hash = read_ref(project_path, REF_HEAD_MAIN_FILENAME)?;

    loop {
        let commit = Commit::from_bytes(&store.read(&hash)?)?;
        if version.map_or(true, |v| v == commit.version) {
            return facts_of_commit(&store, &hash);
        }

        match commit.parents.first() {
            Some(parent) => hash = *parent,
            None => {
                bail!("no version {} in the package's history", version.unwrap_or_default());
            }
        }
    }
}

/// The facts of the commit `hash`.
pub fn facts_of_commit(store: &ObjectStore, hash: &Hash) -> Result<PackageFacts> {
    facts_of_commit_with(store, hash, &[])
}

/// [`facts_of_commit`], of a package compiled to the same tree with these `sets`.
fn facts_of_commit_with(store: &ObjectStore, hash: &Hash, sets: &[ConnectionSet]) -> Result<PackageFacts> {
    let commit = Commit::from_bytes(&store.read(hash)?)?;
    let tree = Tree::from_bytes(&store.read(&commit.tree)?)?;
    let history = history_of_commit(store, hash)?;
    let loaded = Loaded::of(store, &tree)?;
    let mut facts = assemble(&loaded, &history, &commit.version, sets);
    
    if let Some(parent) = commit.parents.first() {
        identify(store, *parent, &loaded, &history, &mut facts)?;
    }

    Ok(facts)
}

/// The facts of the compiled project `context` at `project_path`, as its
/// next `comline package build` would record them: lines and "since" versions
/// against the last release, wire numbers against it and every number the
/// package retired. Nothing is written. The numbers stay provisional until
/// a release, as a build's are. Where the working tree is what the head
/// build froze, they're that build's stored facts; with no build at all,
/// they're a first build's. The connection sets are the working tree's in each
/// case, as a build doesn't store them.
pub fn facts_of_working_tree(project_path: &Path, context: &ProjectContext) -> Result<PackageFacts> {
    use crate::package::build::cas::build::{first_version, next_build, working_tree, NextBuild};
    use crate::package::build::cas::reconcile::{plan, read_heads, Heads};

    ensure_compatible_store(project_path)?;
    
    let sets = sets_of(context);
    let store = ObjectStore::scratch(project_path);
    let tree = working_tree(context, &store)?;
    if !ref_exists(project_path, REF_HEAD_MAIN_FILENAME) {
        let version = first_version().to_string();
        let history = history(&store, None, &tree, &release_of(&version))?;
        return Ok(assemble(&Loaded::of(&store, &tree)?, &history, &version, &sets));
    }

    // After a Git merge, from the head the reconciling build would continue.
    let parent = match read_heads(project_path)? {
        Heads::One(head) => head,
        Heads::Two(ours, theirs) => plan(&store, ours, theirs)?.onto,
    };
    let parent_commit = Commit::from_bytes(&store.read(&parent)?)?;
    let parent_tree = Tree::from_bytes(&store.read(&parent_commit.tree)?)?;
    
    if tree.hash()? == without_facts(&parent_tree).hash()? {
        return facts_of_commit_with(&store, &parent, &sets);
    }
    
    let NextBuild { version, history, .. } = next_build(&store, parent, &tree)?;
    let loaded = Loaded::of(&store, &tree)?;
    let mut facts = assemble(&loaded, &history, &version.to_string(), &sets);
    
    identify(&store, parent, &loaded, &history, &mut facts)?;
    
    Ok(facts)
}

/// The facts of a compiled project, as its next build would record them,
/// when the history isn't at hand: every line and since is `version`.
pub fn facts_of_context(context: &ProjectContext, version: &str) -> PackageFacts {
    // Each schema is split by the provenance it was compiled with.
    let (mut mine, mut theirs): (Schemas, BTreeMap<String, Schemas>) = (vec![], BTreeMap::new());
    for schema in &context.schema_contexts {
        let schema = schema.borrow();
        let Some(units) = schema.frozen_schema.borrow().clone() else { continue };
        match schema.provenance.package() {
            Some(package) => theirs.entry(package.to_string()).or_default().push(units),
            None => mine.push(units),
        }
    }
    let loaded = Loaded {
        own: mine,
        dependencies: theirs,
        // A compiled package has all of its configs, its dependencies' too.
        configs: StoredConfigs {
            own: context.config_frozen.clone().unwrap_or_default(),
            own_stored: true,
            dependencies: context.dependency_configs.clone(),
            unstored: vec![],
        },
    };
    // Numbered as a first version is; an `@id` the numbering refuses is
    // the build's to report, so the facts leave the numbers at 0.
    let history = first_history(&loaded, version).unwrap_or_else(|_| unnumbered_history(&loaded, version));
    assemble(&loaded, &history, version, &sets_of(context))
}

/// The connection sets of the compiled project `context`.
fn sets_of(context: &ProjectContext) -> Vec<ConnectionSet> {
    context.connection_sets.borrow().clone().unwrap_or_default()
}

/// The facts of the version `loaded`, whose history is `history`, with its
/// connection `sets`. Its numbers are identified as a first version's are, by
/// what it declares; [`identify`] then puts in what the releases before it fixed.
fn assemble(loaded: &Loaded, history: &History, version: &str, sets: &[ConnectionSet]) -> PackageFacts {
    let index = Index::of(loaded);
    let mut package = OnAWire::default();
    let mut on_sets: Vec<OnAWire> = sets.iter().map(|_| OnAWire::default()).collect();

    for units in &loaded.own {
        let namespace = schema_namespace(units).unwrap_or("");
        for unit in units {
            let FrozenUnit::Protocol(unit_items::Protocol { name, parameters, .. }) = unit else { continue };
            let path = protocol_path(namespace, name);
            let h = history.protocols.iter().find(|p| p.path == path);
            
            package.add(unit, namespace, &index, h, wire_entries_of(h, parameters, &loaded.configs));
            
            for (set, on_set) in sets.iter().zip(&mut on_sets) {
                let Some(member) = set.members.iter().find(|m| m.name == *name && m.namespace.join("::") == namespace)
                else {
                    continue;
                };
                on_set.add(unit, namespace, &index, h, wire_of_member(set, member, parameters, &loaded.configs));
            }
        }
    }

    let connection_sets = sets
        .iter()
        .zip(on_sets)
        .map(|(set, on_set)| ConnectionSetFacts {
            name: set.name.clone(),
            protocols: on_set.protocols,
            wire_entries: on_set.wire_entries.into_values().collect(),
        })
        .collect();
    
    PackageFacts {
        id: crate::package::config::ir::frozen::package_id(&loaded.configs.own).map(str::to_string),
        version: version.to_string(),
        protocols: package.protocols,
        wire_entries: package.wire_entries.into_values().collect(),
        connection_sets,
    }
}

/// The facts of the protocols on the package's wire, or on one of its sets'.
#[derive(Default)]
struct OnAWire {
    protocols: Vec<ProtocolFacts>,
    
    /// Ordered by their stored spellings, so the facts list them in the order
    /// they had before the rename (`crate::wire::frozen`).
    wire_entries: BTreeMap<(String, String, String), WireEntryFacts>,
}

impl OnAWire {
    /// Add `protocol`, of the schema `namespace`, with the wire entries
    /// `in_play`. Only those, where the version has no history of it.
    fn add(
        &mut self,
        protocol: &FrozenUnit,
        namespace: &str,
        index: &Index,
        history: Option<&ProtocolHistory>,
        in_play: Vec<WireEntryFacts>,
    ) {
        if let (Some(h), FrozenUnit::Protocol(unit_items::Protocol { name, .. })) = (history, protocol) {
            let calls = Calls::new(protocol, namespace, index, Order::of(&in_play));
            self.protocols.push(ProtocolFacts {
                identity: protocol_identity(&h.path),
                path: h.path.clone(),
                namespace: namespace.to_string(),
                name: name.clone(),
                line: h.line.clone(),
                number: h.number,
                shape_hash: shape_hash(protocol, namespace, index, &in_play, h),
                functions: h
                    .functions
                    .iter()
                    .map(|f| FunctionFacts {
                        name: f.name.clone(),
                        since: f.since.clone(),
                        number: f.number,
                        identity: calls.identity(&f.name),
                    })
                    .collect(),
                additions: vec![],
            });
        }
        for e in in_play {
            let key = (freeze_kind(&e.kind).to_string(), freeze_name(&e.name).to_string(), e.param_hash.clone());
            self.wire_entries.insert(key, e);
        }
    }
}

// ---------- wire entries ----------

/// The wire entries of the protocol whose history is `history`: as the version
/// recorded them, or resolved now where it didn't.
fn wire_entries_of(
    history: Option<&ProtocolHistory>,
    parameters: &[FrozenUnit],
    configs: &StoredConfigs,
) -> Vec<WireEntryFacts> {
    match history {
        Some(history) if !history.wire_entries.is_empty() => history.wire_entries.clone(),
        _ => wire_in_play(parameters, configs),
    }
}

/// The format, envelope and handshake a protocol uses, resolved as
/// `comline_core::inspect` resolves them. A compiled protocol carries its
/// envelope and handshake unless they're the implicit ones
/// ([`IMPLICIT_ENVELOPE`](crate::schema::idl::annotations::IMPLICIT_ENVELOPE),
/// `comline.handshake@1`), so a version built before core's defaults moved reads as
/// it was built.
fn wire_in_play(parameters: &[FrozenUnit], configs: &StoredConfigs) -> Vec<WireEntryFacts> {
    use crate::schema::idl::annotations::IMPLICIT_ENVELOPE;
    use crate::schema::ir::unverified::default_format_known;
    let wire_entries = configs.wire_entries();
    let (wire_format, wire_envelope) = crate::package::config::ir::frozen::wire(&configs.own);
    let (envelope, envelope_params) = frozen_envelope(parameters)
        .unwrap_or_else(|| (wire_envelope.unwrap_or(IMPLICIT_ENVELOPE).to_string(), BTreeMap::new()));
    
    // Where the envelope may be declared out of sight, the format it implies
    // isn't known either: core's default stands in for the name, and the
    // fact says it's a guess.
    let (format, format_guessed) = match wire_format {
        Some(f) => (f.to_string(), false),
        None => match default_format_known(&envelope, &wire_entries) {
            Some(f) => (f.to_string(), false),
            None => (crate::schema::ir::unverified::default_format(&envelope, &wire_entries).to_string(), true),
        },
    };
    
    wire_entry_facts((format, format_guessed), (envelope, envelope_params), &HandshakeValue::of_protocol(parameters), &wire_entries)
}

/// The envelope a protocol's frozen parameters have, and its parameters.
fn frozen_envelope(parameters: &[FrozenUnit]) -> Option<(String, BTreeMap<String, String>)> {
    use crate::schema::idl::annotations::{canonical_value, MethodNames};

    let value = property(parameters, "envelope")?;
    let (name, mut params) = crate::inspect::split(value);
    // A default written out hashes as leaving it out, as a handshake's does.
    if MethodNames::of(value) == Some(MethodNames::default()) {
        params.remove("method_names");
    }
    Some((canonical_value("envelope", &name).map(str::to_string).unwrap_or(name), params))
}

/// The format, envelope and handshake `member` uses in `set`, given the
/// protocol's frozen `parameters`: what they say of the envelope counts where
/// it's the set's.
fn wire_of_member(
    set: &ConnectionSet,
    member: &Member,
    parameters: &[FrozenUnit],
    configs: &StoredConfigs,
) -> Vec<WireEntryFacts> {
    let envelope = frozen_envelope(parameters)
        .filter(|(name, _)| *name == set.envelope)
        .unwrap_or_else(|| (set.envelope.clone(), BTreeMap::new()));
    // A compiled package has every config, so its format is no guess.
    wire_entry_facts((set.format.clone(), false), envelope, &member.handshake, &configs.wire_entries())
}

/// The facts of a format (and whether it's a guess), an envelope with its
/// parameters, and a handshake, as `wire_entries` declare them.
fn wire_entry_facts(
    (format, format_guessed): (String, bool),
    (envelope, envelope_params): (String, BTreeMap<String, String>),
    handshake: &HandshakeValue,
    wire_entries: &WireEntries,
) -> Vec<WireEntryFacts> {
    use crate::wire::{official, WireKind};

    [
        ("format", WireKind::Format, format, BTreeMap::new(), format_guessed),
        ("envelope", WireKind::Envelope, envelope, envelope_params, false),
        ("handshake", WireKind::Handshake, handshake.name.clone(), handshake.wire_params(), false),
    ]
    .into_iter()
    .map(|(kind, which, name, mut params, guessed)| {
        // Declared by the package or a dependency: the profile it has now. An
        // official name needs none. A name nothing declares, where these
        // aren't all the configs there are, may be declared where they can't
        // be seen: its profile is unknown, and a hash made of that is no hash
        // of anything a peer could hold, so it can't read as the same.
        let official = official::resolve(which, &name).is_some();
        match wire_entries.find(which, &name) {
            Some(ConfigUnit::WireDeclaration { profile_hash, .. }) if !official => {
                params.insert(PROFILE_PARAM.to_string(), profile_hash.clone());
            }
            Some(_) => {}
            None if official || wire_entries.complete => {}
            None => {
                params.insert(PROFILE_PARAM.to_string(), UNKNOWN.to_string());
            }
        }
        if guessed {
            params.insert(PROFILE_PARAM.to_string(), UNKNOWN.to_string());
        }
        wire_facts(kind, &name, params)
    })
    .collect()
}

/// The parameter holding a declared wire entry's profile hash.
pub const PROFILE_PARAM: &str = "profile";

/// What [`PROFILE_PARAM`] holds where the profile couldn't be seen: the
/// declaration of the wire entry is in a config the version didn't store
/// (core#251). The parameter hash then covers that, so it is never one a
/// profile makes; and no two of them are the same wire entry for that reason
/// alone, see [`WireEntryFacts::is_unknown`].
pub const UNKNOWN: &str = "unknown";

impl WireEntryFacts {
    /// Whether the wire entry's profile couldn't be seen, so what it is isn't
    /// known: whatever is judged from it can't claim to be the same as, or
    /// compatible with, another's.
    pub fn is_unknown(&self) -> bool {
        self.params.get(PROFILE_PARAM).is_some_and(|p| p == UNKNOWN)
    }
}

/// A wire entry's facts: its parameter hash covers its kind, name and
/// parameters, in their stored spellings ([`crate::wire::frozen`]), so the
/// hash of a name is the one recorded before the rename.
pub fn wire_facts(kind: &str, name: &str, params: BTreeMap<String, String>) -> WireEntryFacts {
    let bytes = to_cbor(&(freeze_kind(kind), freeze_name(name), &params)).expect("CBOR of strings");

    WireEntryFacts {
        kind: kind.to_string(),
        name: name.to_string(),
        param_hash: blake3::hash(&bytes).to_hex().to_string(),
        params,
    }
}

// ---------- the wire shape ----------

/// The declarations a protocol can reach, resolved as the validator resolved
/// the names that reach them.
struct Index<'a> {
    resolver: Resolver<'a>,
    /// Errors by ordinal, per namespace.
    errors: HashMap<(String, u16), &'a FrozenUnit>,
}

impl<'a> Index<'a> {
    fn of(loaded: &'a Loaded) -> Self {
        // The names of the other packages the schemas are of: what a
        // dependency's schemas are namespaced under, and `std`.
        let packages: BTreeSet<&str> = loaded.dependencies.keys().map(String::as_str).collect();
        let resolver = Resolver::new(loaded.all().flatten().map(Vec::as_slice), packages);
        let mut errors = HashMap::new();
        for schemas in loaded.all() {
            for units in schemas {
                let ns = schema_namespace(units).unwrap_or("");
                for unit in units {
                    if let FrozenUnit::Error(unit_items::Error { ordinal, .. }) = unit {
                        errors.insert((ns.to_string(), *ordinal), unit);
                    }
                }
            }
        }
        Index { resolver, errors }
    }

    /// The schema whose namespace is `namespace`, as the resolver numbers it.
    fn scope_of(&self, namespace: &str) -> usize {
        self.resolver
            .scope_of(namespace)
            .unwrap_or_else(|| panic!("internal error: no schema '{namespace}' among those a protocol reaches"))
    }

    /// The declaration `name` names, written in the schema `from`, and the
    /// schema it is declared in. `None` for a name in a dependency whose
    /// declaration is in a package the dependency has and the version doesn't
    /// hold (its own dependency's, which it doesn't publish).
    ///
    /// Every other name resolved when its schema was validated, so one that
    /// doesn't is a bug here, not in the schema.
    fn find(&self, name: &str, from: usize) -> Option<Found<'a>> {
        match self.resolver.resolve(from, name) {
            Ok(found) => Some(found),
            Err(Unresolved::NotLoaded(_)) if self.resolver.is_other_package(from) => None,
            Err(why) => panic!(
                "internal error: the name '{name}' written in the schema '{}' names no declaration ({why:?}), \
                 though the schema was validated",
                self.resolver.namespace(from)
            ),
        }
    }
}

/// A type as it travels: aliases resolved, named declarations by their
/// position in the shape's table (names of types don't travel).
#[derive(Serialize)]
enum Ty {
    Primitive(String),
    Declared(u32),
    Array(Box<Ty>, Option<u64>),
    Union(Vec<Ty>),
    Unit,
    Unresolved(String),
    /// `T[max N]`, `char[max N]` included: a changed maximum changes what a
    /// peer accepts (core#98). Its own variant, so a type without one hashes
    /// as it did before bounds.
    Bounded(Box<Ty>, u64),
}

#[derive(Serialize)]
enum Declared {
    Struct(Vec<Field>),
    Enum(Vec<String>),
    Error { ordinal: u16, name: String, fields: Vec<Field> },
    /// A struct that can contain itself, with its `@max_depth`, resolved
    /// (core#98): decoders refuse deeper values, so it travels.
    DepthLimited(Vec<Field>, u64),
}

#[derive(Serialize)]
struct Field {
    name: String,
    ty: Ty,
    optional: bool,
}

#[derive(Serialize)]
struct Function {
    /// Its number, where the envelope calls by number (`calls = by_id`).
    /// Left out otherwise, so a shape hashes as it did before numbers.
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<u16>,
    name: String,
    arguments: Vec<(String, Ty)>,
    returns: Option<Ty>,
    throws: Vec<Ty>,
    /// Direction annotations (`@provider`, `@consumer`): who calls it.
    direction: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct Shape<'a> {
    /// The protocol's number, where the envelope calls by number.
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<u16>,
    /// Each wire entry's kind, name and parameter hash, in their stored
    /// spellings under the name they had ([`crate::wire::frozen`]), so a
    /// shape hashes as it did before the rename.
    #[serde(rename = "encodings")]
    wire_entries: Vec<(&'a str, &'a str, &'a str)>,
    functions: Vec<Function>,
    declared: Vec<Declared>,
}

/// Where order travels, by the wire entries' profiles (as the diff reads them,
/// `WireFacts`). A wire entry without an official profile counts as the
/// strictest, order-sensitive.
#[derive(Clone, Copy)]
struct Order {
    /// Where the format keys fields by position (`struct_fields`): their
    /// order travels. Otherwise they're hashed sorted by name.
    fields: bool,
    /// Where the format encodes variants by index (`enum_variants`).
    variants: bool,
    /// Where the envelope calls functions by index (`calls`).
    calls: bool,
    /// Where it calls them by number, which is hashed instead.
    by_id: bool,
}

impl Order {
    fn of(wire_entries: &[WireEntryFacts]) -> Self {
        use crate::wire::WireKind;

        let states = |kind, key, fact, values: &[&str]| states(wire_entries, kind, key, fact, values);
        Order {
            fields: !states(WireKind::Format, "format", fact::STRUCT_FIELDS, &["by_name"]),
            variants: !states(WireKind::Format, "format", fact::ENUM_VARIANTS, &["by_name"]),
            calls: !states(WireKind::Envelope, "envelope", fact::CALLS, &["by_name", "by_id"]),
            by_id: states(WireKind::Envelope, "envelope", fact::CALLS, &["by_id"]),
        }
    }
}

/// Whether a protocol's line moves for whatever breaks it on a set's wire. It
/// moves for what breaks on `package`, the wire the package gives it, so it
/// doesn't where `set` is stricter: an optional field added to a struct breaks
/// `comline.packed@1` and not `json@1`. The facts are those the diff's rules
/// go by (`WireFacts`). How each wire's envelope calls a function isn't among
/// them: a set's always calls by number, and no other function ever gets one
/// that a release fixed.
fn line_sees(package: &[WireEntryFacts], set: &[WireEntryFacts]) -> bool {
    use crate::wire::WireKind;

    let tolerant = [
        (WireKind::Format, "format", fact::STRUCT_FIELDS, "by_name"),
        (WireKind::Format, "format", fact::UNKNOWN_FIELD, "ignored"),
        (WireKind::Format, "format", fact::MISSING_OPTIONAL, "absent"),
        (WireKind::Format, "format", fact::ENUM_VARIANTS, "by_name"),
        (WireKind::Envelope, "envelope", fact::ERRORS, "by_name"),
    ];
    tolerant.into_iter().all(|(kind, key, fact, value)| {
        states(set, kind, key, fact, &[value]) || !states(package, kind, key, fact, &[value])
    })
}

/// Whether the official profile of the `kind` (`key`) among `wire_entries`
/// states one of `values` for `fact`. One without an official profile states
/// nothing.
fn states(wire_entries: &[WireEntryFacts], kind: crate::wire::WireKind, key: &str, fact: &str, values: &[&str]) -> bool {
    wire_entries
        .iter()
        .find(|e| e.kind == key)
        .and_then(|e| crate::wire::official::profile(kind, &e.name))
        .and_then(|p| p.facts.get(fact))
        .is_some_and(|f| values.contains(&f.value.as_str()))
}

/// A protocol's functions, in declaration order.
fn functions_of(protocol: &FrozenUnit) -> impl Iterator<Item = &unit_items::Function> {
    let functions = match protocol {
        FrozenUnit::Protocol(unit_items::Protocol { functions, .. }) => functions.as_slice(),
        _ => &[],
    };
    functions.iter().filter_map(|f| match f {
        FrozenUnit::Function(function) => Some(function),
        _ => None,
    })
}

struct Builder<'a, 'i> {
    index: &'i Index<'a>,
    order: &'i Order,
    /// The schema the functions are written in, and as the resolver numbers it.
    namespace: &'i str,
    from: usize,
    seen: HashMap<*const FrozenUnit, u32>,
    declared: Vec<Option<Declared>>,
    /// The declaration each of `declared` is of.
    reached: Vec<Found<'a>>,
}

impl<'a, 'i> Builder<'a, 'i> {
    fn new(index: &'i Index<'a>, namespace: &'i str, order: &'i Order) -> Self {
        let from = index.scope_of(namespace);
        Builder { index, order, namespace, from, seen: HashMap::new(), declared: vec![], reached: vec![] }
    }

    /// `function`, without its number.
    fn function(&mut self, function: &unit_items::Function) -> Function {
        let from = self.from;
        let arguments =
            function.arguments.iter().map(|a| (a.name.clone(), self.ty(&a.ty, from, 0))).collect();
        let returns = function._return.as_ref().map(|t| self.ty(t, from, 0));
        let throws = function.throws.iter().map(|ordinal| self.error(*ordinal)).collect();
        let direction = function
            .parameters
            .iter()
            .filter_map(|p| match p {
                FrozenUnit::Property { name, value } if name == "provider" || name == "consumer" => {
                    Some((name.clone(), render(value)))
                }
                _ => None,
            })
            .collect();
        Function { number: None, name: function.name.clone(), arguments, returns, throws, direction }
    }

    /// The error the functions throw by `ordinal`.
    fn error(&mut self, ordinal: u16) -> Ty {
        match self.index.errors.get(&(self.namespace.to_string(), ordinal)) {
            Some(unit) => Ty::Declared(self.declare(unit, self.from, 0)),
            None => Ty::Unresolved(format!("error #{ordinal}")),
        }
    }

    /// Every declaration what it built reaches.
    fn declared(self) -> Vec<Declared> {
        self.declared.into_iter().map(|d| d.expect("declared")).collect()
    }

    /// `ty`, written in the schema `from`.
    fn ty(&mut self, ty: &TypeRef, from: usize, depth: usize) -> Ty {
        if depth > 64 {
            return Ty::Unresolved(ty.to_string());
        }
        match ty {
            TypeRef::Primitive(p) => Ty::Primitive(TypeRef::Primitive(*p).to_string()),
            TypeRef::Unit => Ty::Unit,
            // A maximum is part of the wire contract (core#98).
            TypeRef::Array { element, length, max } => {
                let element = Box::new(self.ty(element, from, depth + 1));
                match max {
                    Some(max) => Ty::Bounded(element, *max),
                    None => Ty::Array(element, *length),
                }
            }
            TypeRef::Union(types) => {
                Ty::Union(types.iter().map(|t| self.ty(t, from, depth + 1)).collect())
            }
            // A declaration's own names are written in its own schema, which
            // is where an alias's target is read too.
            TypeRef::Named(name) => match self.index.find(name, from) {
                Some(Found { unit: FrozenUnit::TypeAlias(unit_items::TypeAlias { target, .. }), schema }) => {
                    self.ty(target, schema, depth + 1)
                }
                Some(Found { unit, schema }) => Ty::Declared(self.declare(unit, schema, depth)),
                None => Ty::Unresolved(name.rsplit_once("::").map_or(name.as_str(), |(_, l)| l).to_string()),
            },
        }
    }

    /// The declaration `unit`, of the schema `from`.
    fn declare(&mut self, unit: &'a FrozenUnit, from: usize, depth: usize) -> u32 {
        let key = unit as *const FrozenUnit;
        if let Some(i) = self.seen.get(&key) {
            return *i;
        }
        let i = self.declared.len() as u32;
        self.seen.insert(key, i);
        self.declared.push(None);
        self.reached.push(Found { schema: from, unit });
        let declared = match unit {
            FrozenUnit::Struct(unit_items::Struct { fields, parameters, .. }) => {
                let fields = self.fields(fields, from, depth);
                match max_depth(parameters) {
                    Some(max) => Declared::DepthLimited(fields, max),
                    None => Declared::Struct(fields),
                }
            }
            // The number `from` throws it by, and what it holds where it is
            // declared.
            FrozenUnit::Error(error) => {
                let (schema, declared) = self.index.resolver.declared_error(from, error);
                Declared::Error {
                    ordinal: error.ordinal,
                    name: error.name.clone(),
                    fields: self.fields(&declared.fields, schema, depth),
                }
            }
            FrozenUnit::Enum(unit_items::Enum { variants, .. }) => {
                let mut names = variant_names(variants);
                if !self.order.variants {
                    names.sort();
                }
                Declared::Enum(names.into_iter().map(str::to_string).collect())
            }
            _ => Declared::Enum(vec![]),
        };
        self.declared[i as usize] = Some(declared);
        i
    }

    fn fields(&mut self, fields: &'a [FrozenUnit], from: usize, depth: usize) -> Vec<Field> {
        // Sorted before they're walked, so what they reach is numbered in
        // an order their declaration order doesn't decide.
        let mut fields: Vec<&'a FrozenUnit> = fields.iter().collect();
        if !self.order.fields {
            fields.sort_by_key(|f| match f {
                FrozenUnit::Field(unit_items::Field { name, .. }) => name.as_str(),
                _ => "",
            });
        }
        fields
            .into_iter()
            .filter_map(|f| match f {
                FrozenUnit::Field(unit_items::Field { name, ty, optional, .. }) => Some(Field {
                    name: name.clone(),
                    ty: self.ty(ty, from, depth + 1),
                    optional: *optional,
                }),
                _ => None,
            })
            .collect()
    }
}

/// blake3, hex, of a protocol's canonical wire shape: the CBOR of its
/// wire entries in play (each by its parameter hash), its functions (names,
/// arguments, return, thrown errors, direction) and every declaration they
/// reach, aliases resolved, each numbered in the order it's first reached.
/// Order counts only where it travels: functions in declaration order
/// where the envelope calls them by index, fields and variants where the
/// format goes by position; otherwise each is sorted by name. Numbers
/// count only where the envelope calls by number (`calls = by_id`): then
/// the protocol's and each function's number is hashed, and the order
/// isn't. Bounds
/// travel: each maximum (`T[max N]`, `char[max N]`) and `@max_depth`,
/// resolved, since a changed one changes what a peer accepts. Docstrings,
/// spans, validators, constants, defaults, advisory annotations and every
/// namespace and type name are left out: none of them travels.
fn shape_hash(
    protocol: &FrozenUnit,
    namespace: &str,
    index: &Index,
    wire_entries: &[WireEntryFacts],
    history: &ProtocolHistory,
) -> String {
    shape_hash_with(protocol, namespace, index, wire_entries, history, &Order::of(wire_entries))
}

/// [`shape_hash`], with where order travels decided.
fn shape_hash_with(
    protocol: &FrozenUnit,
    namespace: &str,
    index: &Index,
    wire_entries: &[WireEntryFacts],
    history: &ProtocolHistory,
    order: &Order,
) -> String {
    let mut functions: Vec<&unit_items::Function> = functions_of(protocol).collect();
    if !order.calls {
        functions.sort_by_key(|f| f.name.as_str());
    }

    let mut builder = Builder::new(index, namespace, order);
    let functions = functions
        .into_iter()
        .map(|function| {
            let numbered = history.functions.iter().find(|f| order.by_id && f.name == function.name);
            Function { number: numbered.map(|f| f.number), ..builder.function(function) }
        })
        .collect();
    
    let shape = Shape {
        number: order.by_id.then_some(history.number),
        wire_entries: wire_entries
            .iter()
            .map(|e| (freeze_kind(&e.kind), freeze_name(&e.name), e.param_hash.as_str()))
            .collect(),
        functions,
        declared: builder.declared(),
    };

    blake3::hash(&to_cbor(&shape).expect("CBOR of a shape")).to_hex().to_string()
}

fn render(value: &ConfigValue) -> String {
    match value {
        ConfigValue::Str(s) | ConfigValue::Name(s) | ConfigValue::Path(s) => s.clone(),
        other => format!("{other:?}"),
    }
}

#[cfg(all(test, feature = "compiler"))]
mod tests {
    use super::*;
    use crate::schema::ir::compiler::interpreter::incremental::IncrementalInterpreter;
    use crate::schema::ir::compiler::Compile;

    fn loaded(code: &str) -> Loaded {
        let mut units = vec![FrozenUnit::Namespace("pkg::api".to_string())];
        units.extend(IncrementalInterpreter::from_source(code));
        Loaded { own: vec![units], dependencies: BTreeMap::new(), configs: StoredConfigs { own_stored: true, ..Default::default() } }
    }

    fn numbered(protocol: u16, functions: &[(&str, u16)]) -> ProtocolHistory {
        ProtocolHistory {
            path: "pkg::api::P".to_string(),
            line: "0.1.0".to_string(),
            number: protocol,
            functions: functions
                .iter()
                .map(|(name, number)| FunctionHistory { name: name.to_string(), since: "0.1.0".to_string(), number: *number })
                .collect(),
            retired: vec![],
            wire_entries: vec![],
        }
    }

    /// The shape hash, under the official wire entries in play (`by_id: None`)
    /// or with calls by number forced on or off.
    fn hash(code: &str, history: &ProtocolHistory, by_id: Option<bool>) -> String {
        let loaded = loaded(code);
        let index = Index::of(&loaded);
        let protocol = loaded.own[0].iter().find(|u| matches!(u, FrozenUnit::Protocol(_))).unwrap();
        let FrozenUnit::Protocol(unit_items::Protocol { parameters, .. }) = protocol else { unreachable!() };
        let wire_entries = wire_in_play(parameters, &StoredConfigs { own_stored: true, ..Default::default() });
        match by_id {
            None => shape_hash(protocol, "pkg::api", &index, &wire_entries, history),
            Some(by_id) => {
                let order = Order { calls: !by_id, by_id, ..Order::of(&wire_entries) };
                shape_hash_with(protocol, "pkg::api", &index, &wire_entries, history, &order)
            }
        }
    }

    const P: &str = "protocol P {\n    function a();\n    function b() -> u32;\n}\n";
    const REORDERED: &str = "protocol P {\n    function b() -> u32;\n    function a();\n}\n";

    #[test]
    fn numbers_count_in_the_shape_only_where_calls_are_by_number() {
        let first = numbered(0, &[("a", 0), ("b", 1)]);
        let moved = numbered(0, &[("a", 0), ("b", 2)]);
        let other_protocol = numbered(4, &[("a", 0), ("b", 1)]);

        // By index (core's default envelope): numbers don't count, order does.
        assert_eq!(hash(P, &first, None), hash(P, &moved, None));
        assert_eq!(hash(P, &first, None), hash(P, &other_protocol, None));
        assert_ne!(hash(P, &first, None), hash(P, &first, Some(true)));
        assert_ne!(hash(P, &first, None), hash(REORDERED, &first, None));
        // The same as before numbers existed: forced off is the default.
        assert_eq!(hash(P, &first, None), hash(P, &first, Some(false)));

        // By number: the numbers count, the order doesn't.
        assert_eq!(hash(P, &first, Some(true)), hash(REORDERED, &first, Some(true)));
        assert_ne!(hash(P, &first, Some(true)), hash(P, &moved, Some(true)));
        assert_ne!(hash(P, &first, Some(true)), hash(P, &other_protocol, Some(true)));
    }

    /// The line vouches for a set's calls only where nothing the package's wire
    /// tolerates breaks the set's.
    #[test]
    fn the_line_sees_no_more_than_the_packages_wire_does() {
        let wire = |format: &str, envelope: &str| {
            vec![wire_facts("format", format, BTreeMap::new()), wire_facts("envelope", envelope, BTreeMap::new())]
        };
        let (packed, json) = (wire("comline.packed@1", "comline.call@3"), wire("json@1", "comline.call@3"));
        let custom = wire("acme.bits@1", "comline.call@3");
        for wire in [&packed, &json, &custom] {
            assert!(line_sees(wire, wire));
        }
        assert!(line_sees(&packed, &json));
        assert!(!line_sees(&json, &packed));
        assert!(!line_sees(&json, &custom), "a format without an official profile is the strictest");
        assert!(line_sees(&custom, &json));
        // Fields by position in both, and variants by name in one.
        let msgpack = wire("msgpack@1", "comline.call@3");
        assert!(line_sees(&packed, &msgpack));
        assert!(!line_sees(&msgpack, &packed));
        assert!(!line_sees(&json, &msgpack));
    }
}
