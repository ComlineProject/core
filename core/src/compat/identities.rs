//! What a version's wire numbers stand for, which a handshake compares beside
//! them (core#440). Until a release fixes a number, two builds can give it to
//! different things, and the number alone wouldn't show it.
//!
//! - **A protocol** is the path its number was first released under, so a rename
//!   doesn't change it.
//! - **A function** is its name and what its calls carry, as of the release that
//!   fixed both its number and its protocol's line, so a compatible change made
//!   since doesn't change it.
//! - **What was added to its calls since** is listed beside the functions
//!   ([`AdditionFacts`]): an enum's variants, where the format writes their
//!   positions, and the errors a function can end with, which travel by ordinal.
//!   Nothing else that travels by a number can be added and leave the line where
//!   it was.
//!
//! What no release has fixed yet is identified by what the version declares.
//!
//! A protocol in a connection set has these on the set's wire too. A release
//! doesn't say which wire a set had, so its calls are read on the one the set has
//! now: a peer whose set had another is refused for that. Where the line doesn't
//! see all that breaks on the set's wire ([`line_sees`](super::line_sees)), no
//! release is relied on there, and what the version declares identifies each
//! function. Then a compatible change makes it another one, and none is misread.
//!
//! None of it is stored: it's worked out from the releases when the facts are
//! read, and only those that fixed something are loaded. The hashes must never
//! change, as the shape hash must not: peers compare them, whichever core made
//! each.

// Standard Uses
use std::collections::{BTreeMap, BTreeSet, HashMap};

// Crate Uses
use super::{
    functions_of, history, line_sees, protocol_path, release_of, stored_or, wire_entries_of, AddedFacts, AdditionFacts,
    Builder, Declared, Function, FunctionHistory, History, Index, Loaded, Order, PackageFacts, ProtocolFacts,
    ProtocolHistory, Ty, WireEntryFacts,
};
use crate::package::build::cas::build::last_release;
use crate::package::build::cas::object_store::ObjectStore;
use crate::package::build::cas::objects::Tree;
use crate::package::build::cas::storage::{to_cbor, Hash};
use crate::schema::ir::diff::variant_names;
use crate::schema::ir::frozen::unit::{schema_namespace, FrozenUnit};
use crate::schema::ir::frozen::unit_items;

// External Uses
use eyre::{bail, Result};
use serde_derive::Serialize;

/// Put into `facts`, those of the version `now` as it declares itself, what the
/// releases at and before the commit `before` fixed, and what its calls carry
/// that those releases' didn't.
pub(super) fn identify(
    store: &ObjectStore,
    before: Hash,
    now: &Loaded,
    numbers: &History,
    facts: &mut PackageFacts,
) -> Result<()> {
    let index = Index::of(now);
    let mut protocols = vec![];
    let mut add = |facts, set: Option<&[WireEntryFacts]>| -> Result<()> {
        let facts: &mut ProtocolFacts = facts;
        let Some(history) = numbers.protocols.iter().find(|p| p.path == facts.path) else { return Ok(()) };
        let declared = Declaration::of(now, history)?;
        let fixed = set.map_or(true, |set| line_sees(&declared.wire_entries, set));
        let order = set.map(Order::of);
        protocols.push(Protocol::new(facts, declared.calls(&index, order), order, fixed));
        Ok(())
    };
    for facts in &mut facts.protocols {
        add(facts, None)?;
    }
    for set in &mut facts.connection_sets {
        for facts in &mut set.protocols {
            add(facts, Some(&set.wire_entries))?;
        }
    }
    for Release { history, tree } in releases(store, before)? {
        let mut learning = vec![];
        for protocol in &mut protocols {
            let Some(was) = history.protocols.iter().find(|p| p.number == protocol.facts.number) else { continue };
            if !std::mem::replace(&mut protocol.released, true) {
                protocol.facts.identity = protocol_identity(&was.path);
            }
            // A break moves the line, and what an older line fixed says nothing
            // about the new one.
            if protocol.fixed && was.line == protocol.facts.line && protocol.learns_from(was) {
                learning.push((protocol, was));
            }
        }
        if learning.is_empty() {
            continue;
        }
        let loaded = Loaded::of(store, &tree)?;
        let index = Index::of(&loaded);
        for (protocol, was) in learning {
            let then = Declaration::of(&loaded, was)?.calls(&index, protocol.order);
            protocol.learn(was, &then);
        }
    }
    for protocol in protocols {
        protocol.facts.additions = protocol.additions();
    }
    Ok(())
}

/// A release a version comes after.
struct Release {
    history: History,
    tree: Tree,
}

/// The releases at and before the commit `from`, oldest first.
fn releases(store: &ObjectStore, from: Hash) -> Result<Vec<Release>> {
    let mut commits = vec![];
    let mut next = Some(from);
    while let Some(hash) = next {
        let (Some((_, commit)), _) = last_release(store, hash)? else { break };
        next = commit.parents.first().copied();
        commits.push(commit);
    }
    let mut releases: Vec<Release> = vec![];
    for commit in commits.into_iter().rev() {
        let tree = Tree::from_bytes(&store.read(&commit.tree)?)?;
        let history = stored_or(store, &tree, || {
            let previous = releases.last().map(|r| (&r.history, &r.tree));
            history(store, previous, &tree, &release_of(&commit.version))
        })?;
        releases.push(Release { history, tree });
    }
    Ok(releases)
}

/// One of the version's protocols, on the package's wire or a set's, and what the
/// releases read so far, the oldest first, fixed of it.
struct Protocol<'f, 'a, 'i> {
    facts: &'f mut ProtocolFacts,
    now: Calls<'a, 'i>,
    /// Where order travels on its set's wire. On the package's each release says.
    order: Option<Order>,
    /// Whether its line vouches for what a release fixed.
    fixed: bool,
    /// Whether a release had it.
    released: bool,
    /// Its functions that a release had, by number: the name of each, and the
    /// errors it could end with there.
    functions: BTreeMap<u16, (String, BTreeSet<u16>)>,
    /// The enums that a release's calls carried, by path now: the path each had
    /// there, and how many variants.
    enums: HashMap<String, (String, usize)>,
    /// The errors that a release's calls could end with, by ordinal, and what
    /// each was there.
    errors: HashMap<u16, String>,
}

impl<'f, 'a, 'i> Protocol<'f, 'a, 'i> {
    fn new(facts: &'f mut ProtocolFacts, now: Calls<'a, 'i>, order: Option<Order>, fixed: bool) -> Self {
        Protocol {
            facts,
            now,
            order,
            fixed,
            released: false,
            functions: BTreeMap::new(),
            enums: HashMap::new(),
            errors: HashMap::new(),
        }
    }

    /// Whether a release that had it as `was` fixed one of its functions, or can
    /// be the first with an error that one gained later.
    fn learns_from(&self, was: &ProtocolHistory) -> bool {
        let fixes = |f: &FunctionHistory| {
            !self.functions.contains_key(&f.number) && self.facts.functions.iter().any(|now| now.number == f.number)
        };
        let gained = |name: &str| self.now.throws(name).iter().any(|error| !self.errors.contains_key(error));
        was.functions.iter().any(fixes) || self.functions.values().any(|(name, _)| gained(name))
    }

    /// Take in the release that had it as `was`, whose calls are `then`.
    fn learn(&mut self, was: &ProtocolHistory, then: &Calls) {
        for f in &was.functions {
            let Some(function) = self.facts.functions.iter_mut().find(|now| now.number == f.number) else { continue };
            let throws = then.throws(&f.name);
            // Where variants go by position, a call on one line carries what it
            // always did but for more variants and errors. So with the same
            // errors both reach the same enums, in the same order, whatever the
            // schemas are called by now. Only an older core can have kept a line
            // where that isn't so, and then an enum counts as new.
            let enums = then.enums(&f.name, &throws).into_iter().zip(self.now.enums(&function.name, &throws));
            for ((was, released), (path, variants)) in enums {
                if variants.starts_with(&released) {
                    self.enums.entry(path).or_insert((was, released.len()));
                }
            }
            for error in &throws {
                self.errors.entry(*error).or_insert_with(|| then.error_identity(*error));
            }
            self.functions.entry(f.number).or_insert_with(|| {
                function.identity = then.identity(&f.name);
                (function.name.clone(), throws)
            });
        }
    }

    /// What the functions that a release had carry now and didn't there.
    fn additions(&self) -> Vec<AdditionFacts> {
        let mut additions: BTreeMap<String, AdditionFacts> = BTreeMap::new();
        for (number, (name, threw)) in &self.functions {
            let mut add = |path: String, place: &str, added: Vec<AddedFacts>| {
                let new = || AdditionFacts { path: path.clone(), place: hash_of(place.as_bytes()), functions: vec![], added };
                additions.entry(path.clone()).or_insert_with(new).functions.push(*number);
            };
            let throws = self.now.throws(name);
            for error in throws.difference(threw) {
                let Some((path, name)) = self.now.error(*error) else { continue };
                let identity = self.errors.get(error).cloned().unwrap_or_else(|| self.now.error_identity(*error));
                add(path, &format!("error {error}"), vec![AddedFacts { name, number: (*error).into(), identity }]);
            }
            // What an error holds that no release had is in its identity.
            let released = throws.into_iter().filter(|error| self.errors.contains_key(error)).collect();
            for (path, variants) in self.now.enums(name, &released) {
                let (was, known) = self.enums.get(&path).cloned().unwrap_or_else(|| (path.clone(), 0));
                let added: Vec<AddedFacts> = (0..)
                    .zip(variants)
                    .skip(known)
                    .map(|(number, name)| AddedFacts { name: name.to_string(), number, identity: hash_of(name.as_bytes()) })
                    .collect();
                if !added.is_empty() {
                    add(path, &was, added);
                }
            }
        }
        additions.into_values().collect()
    }
}

/// A protocol as a version declares it.
struct Declaration<'a> {
    protocol: &'a FrozenUnit,
    /// Its schema.
    namespace: &'a str,
    /// Those the package gives it.
    wire_entries: Vec<WireEntryFacts>,
}

impl<'a> Declaration<'a> {
    /// The protocol that the version `loaded` has as `history`.
    fn of(loaded: &'a Loaded, history: &ProtocolHistory) -> Result<Self> {
        for units in &loaded.own {
            let namespace = schema_namespace(units).unwrap_or("");
            for unit in units {
                let FrozenUnit::Protocol(unit_items::Protocol { name, parameters, .. }) = unit else { continue };
                if protocol_path(namespace, name) == history.path {
                    let wire_entries = wire_entries_of(Some(history), parameters, &loaded.configs);
                    return Ok(Declaration { protocol: unit, namespace, wire_entries });
                }
            }
        }

        bail!("a version records the facts of a protocol `{}` that it doesn't declare", history.path);
    }

    /// Its calls, with order travelling as `order` says, else as on the
    /// package's wire.
    fn calls<'i>(&self, index: &'i Index<'a>, order: Option<Order>) -> Calls<'a, 'i> {
        Calls::new(self.protocol, self.namespace, index, order.unwrap_or_else(|| Order::of(&self.wire_entries)))
    }
}

/// One protocol's calls, as a version declares them.
pub(super) struct Calls<'a, 'i> {
    index: &'i Index<'a>,
    /// The protocol's schema.
    namespace: &'a str,
    order: Order,
    /// Its functions by name, each with its position.
    functions: HashMap<&'a str, (u16, &'a unit_items::Function)>,
}

impl<'a, 'i> Calls<'a, 'i> {
    pub(super) fn new(
        protocol: &'a FrozenUnit,
        namespace: &'a str,
        index: &'i Index<'a>,
        order: Order,
    ) -> Self {
        let functions = (0..).zip(functions_of(protocol)).map(|(at, f)| (f.name.as_str(), (at, f))).collect();
        Calls { index, namespace, order, functions }
    }

    fn builder(&self) -> Builder<'a, '_> {
        Builder::new(self.index, self.namespace, &self.order)
    }

    /// What the number of `function` stands for: blake3, hex, of the CBOR of the
    /// function as [`shape_hash`](super::shape_hash) has it (name, arguments,
    /// return, thrown errors, direction) with every declaration it reaches, and
    /// its position where the envelope calls by it.
    pub(super) fn identity(&self, function: &str) -> String {
        #[derive(Serialize)]
        struct Call {
            #[serde(skip_serializing_if = "Option::is_none")]
            position: Option<u16>,
            function: Function,
            declared: Vec<Declared>,
        }

        let (position, function) = self.functions[function];
        let mut builder = self.builder();
        let function = builder.function(function);
        hash_of_cbor(&Call { position: self.order.calls.then_some(position), function, declared: builder.declared() })
    }

    /// The errors `function` can end with, by ordinal.
    fn throws(&self, function: &str) -> BTreeSet<u16> {
        self.functions[function].1.throws.iter().copied().collect()
    }

    /// The path and the name of the error `ordinal`, where it's declared.
    fn error(&self, ordinal: u16) -> Option<(String, String)> {
        let FrozenUnit::Error(error) = self.index.errors.get(&(self.namespace.to_string(), ordinal))? else {
            return None;
        };
        let resolver = &self.index.resolver;
        let (schema, error) = resolver.declared_error(self.index.scope_of(self.namespace), error);
        Some((protocol_path(resolver.namespace(schema), &error.name), error.name.clone()))
    }

    /// What the error `ordinal` stands for: blake3, hex, of the CBOR of its
    /// name, its fields and every declaration they reach.
    fn error_identity(&self, ordinal: u16) -> String {
        #[derive(Serialize)]
        struct Thrown {
            error: Ty,
            declared: Vec<Declared>,
        }

        let mut builder = self.builder();
        let error = builder.error(ordinal);
        hash_of_cbor(&Thrown { error, declared: builder.declared() })
    }

    /// The enums that a call of `function` carries, by path, with the names of
    /// their variants: through what it takes and returns, then through those of
    /// its errors in `throws`. None where the format writes a variant's name.
    fn enums(&self, function: &str, throws: &BTreeSet<u16>) -> Vec<(String, Vec<&'a str>)> {
        if !self.order.variants {
            return vec![];
        }
        let function = self.functions[function].1.clone();
        let mut builder = self.builder();
        builder.function(&unit_items::Function { throws: throws.iter().copied().collect(), ..function });
        let mut enums = vec![];
        for found in builder.reached {
            if let FrozenUnit::Enum(unit_items::Enum { name, variants, .. }) = found.unit {
                let path = protocol_path(self.index.resolver.namespace(found.schema), name);
                enums.push((path, variant_names(variants)));
            }
        }
        enums
    }
}

/// What a protocol's number stands for, first released as `path`.
pub(super) fn protocol_identity(path: &str) -> String {
    hash_of(path.as_bytes())
}

fn hash_of(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn hash_of_cbor(value: &impl serde::Serialize) -> String {
    hash_of(&to_cbor(value).expect("CBOR of what a call carries"))
}
