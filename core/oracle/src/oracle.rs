//! What core must do with a graph, worked out from the rules and nothing
//! else: whether it builds, and what each protocol then gives up.
//!
//! Deliberately naive, and independent of the compiler. It reads only the
//! [`Model`](crate::model::Model) and walks types by plain depth-first search
//! (it never says "the compiler's bounds pass does X"). Each rule says where
//! it comes from: the proposal (docs#162, *Granular `@unverified`*), the
//! issue (core#223), or the specification's compiler cases
//! (`core/tests/spec/cases/*.json`, by id).
//!
//! The rules, in the order they are checked:
//!
//! 1. **Causes** ([`given_up`]). A protocol gives up `schema_agreement` and
//!    `wire_agreement` when its handshake is `none`: its own `@handshake`,
//!    else its package's. It gives up `bounded_size` when anything it reaches,
//!    through any chain of types, schemas and packages, has a string or list
//!    without a maximum, or contains itself without `@max_depth`.
//! 2. **Where bounds are checked** ([`bounds_errors`], and `chains`). A
//!    position without a maximum is allowed only where a marker of its own
//!    package is on the way to it: from each protocol, every path to a cause;
//!    and from a type no protocol of its own schema reaches, each position of
//!    its own, because another package can use it (`bounded/other-schema-*`).
//!    A marker covers what is reached through the element it is on, on a
//!    protocol, its function, an argument, a field or a struct, and only its own
//!    package's counts: each package that reaches a cause acknowledges it once,
//!    and the origin's marker satisfies only the origin (`chain/*`; docs#162,
//!    *Chains: once per package, never inherited*).
//! 3. **Acknowledgement** ([`protocol_errors`]). A protocol is acknowledged for
//!    what its marker covers (plain: all; keyed: the keys listed, which has to
//!    include everything it gives up and no key that isn't a guarantee), plus
//!    what its package covers for it: a cause that comes from the package's
//!    `handshake`, for a protocol that writes no `@handshake`, if the
//!    package's `unverified` says it (`package/*`, `marker/*`, `keyed/*`).
//! 4. **The gate.** `@unverified` and the package's `unverified` need
//!    `annotations.unverified.allowed = true` in that package
//!    (`marker/gate-off`, `package/gate-off`). The package's `unverified` can't
//!    name `bounded_size` or anything that isn't a guarantee
//!    (`package/wrong-scope`).
//! 5. **Acceptance** ([`acceptance_errors`]). A consumer's
//!    `accept_unverified` under each dependency has to cover what every
//!    protocol of that dependency's package, and of what it depends on, gives
//!    up, whenever that is anything (`acceptance/*`, `chain/*`). In the set form
//!    it has to equal, as a set, the guarantees. Pinned (docs#162, *Pinned to
//!    the causes*; core#317), every chain to every cause has to be listed
//!    ([`pins`]): a hop is one the oracle's chains pass through, a chain with
//!    none is the setting's token or, for a value in an argument, the entry. A
//!    chain listed that is not given up is only a warning. Entries for
//!    protocols that give up nothing are not read.
//!
//! A package is judged by its own settings, so a build is every package in
//! the closure being sound on its own and every one of its dependency edges
//! being accepted (`acceptance/judged-by-its-own-package`).

use std::collections::{BTreeMap, BTreeSet};

use crate::model::*;

/// What a build of the root must do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prediction {
    /// It builds, and each protocol of every package in the closure gives up
    /// this (frozen with it: empty is nothing frozen).
    Builds(BTreeMap<String, BTreeSet<G>>),
    /// It doesn't, for these reasons (any one is enough), each starting with
    /// its kind in brackets: `[gate]`, `[package-unverified]`, `[bounds]`,
    /// `[marker]`, `[acceptance]`.
    Fails(Vec<String>),
}

impl Prediction {
    pub fn is_builds(&self) -> bool {
        matches!(self, Prediction::Builds(_))
    }
}

pub fn predict(m: &Model, root: usize) -> Prediction {
    let closure = m.closure(root);
    let mut errors = vec![];
    for &pkg in &closure {
        errors.extend(package_errors(m, pkg));
        errors.extend(acceptance_errors(m, pkg));
    }
    if !errors.is_empty() {
        return Prediction::Fails(errors);
    }
    // An unmarked, uncovered protocol that gives something up is an error
    // above, so what is given up is always what is frozen.
    Prediction::Builds(m.protocols_of(&closure).into_iter().map(|p| (m.protocol_name(p), given_up(m, p))).collect())
}

// ---- 1. Causes ----

/// Every struct reachable from `tys` by following fields, however far, in any
/// schema or package: a plain depth-first search.
fn reachable(m: &Model, tys: &[Ty]) -> BTreeSet<TypeId> {
    let mut seen = BTreeSet::new();
    let mut work: Vec<TypeId> = tys.iter().filter_map(of).collect();
    while let Some(id) = work.pop() {
        if seen.insert(id) {
            work.extend(m.strukt(id).fields.iter().filter_map(of));
        }
    }
    seen
}

fn of(ty: &Ty) -> Option<TypeId> {
    match ty {
        Ty::Struct { of, .. } => Some(*of),
        _ => None,
    }
}

fn is_unbounded_value(ty: &Ty) -> bool {
    matches!(ty, Ty::Str { bounded: false } | Ty::Bytes { bounded: false })
}

/// A struct that contains itself: a cycle, through a list, as it is the only
/// way a struct can (core#167). It needs `@max_depth` (`bounded/recursion-*`).
fn recursive_without_depth(m: &Model, id: TypeId) -> bool {
    !m.strukt(id).max_depth && reachable(m, &m.strukt(id).fields).contains(&id)
}

/// Whether `id`'s own fields, not what they name, hold a position without a
/// maximum: a string or list, or itself.
fn holds_own_unbounded(m: &Model, id: TypeId) -> bool {
    m.strukt(id).fields.iter().any(is_unbounded_value) || recursive_without_depth(m, id)
}

/// Whether anything reached from `tys`, or `tys` themselves, has no maximum.
fn reaches_unbounded(m: &Model, tys: &[Ty]) -> bool {
    tys.iter().any(is_unbounded_value) || reachable(m, tys).into_iter().any(|id| holds_own_unbounded(m, id))
}

/// The handshake a protocol has: its own, else its package's, else `comline.handshake@1`.
pub fn effective_handshake(m: &Model, p: ProtocolId) -> Handshake {
    match m.protocol(p).handshake {
        Handshake::Default => m.packages[p.pkg].handshake,
        own => own,
    }
}

/// What the protocol gives up, marked or not (core#223, docs#162).
pub fn given_up(m: &Model, p: ProtocolId) -> BTreeSet<G> {
    let mut set = BTreeSet::new();
    if effective_handshake(m, p) == Handshake::None {
        set.extend([G::SchemaAgreement, G::WireAgreement]);
    }
    if reaches_unbounded(m, &m.protocol(p).args) {
        set.insert(G::BoundedSize);
    }
    set
}

// ---- 2. Where bounds are checked ----

/// Every position without a maximum that isn't acknowledged, in package `pkg`:
/// each path from a protocol to a cause, and each position of a struct no
/// protocol of its schema reaches, has to have a marker of this package on it
/// (`chains::unacknowledged` says where, and why a path of another package's
/// marker is no use). Another package's marker, the origin's included, never
/// stands in for it.
pub fn bounds_errors(m: &Model, pkg: usize) -> Vec<String> {
    crate::chains::unacknowledged(m, pkg)
        .into_iter()
        .map(|at| format!("[bounds] {at}: a position without a maximum, and no `@unverified` of the package on the way to it"))
        .collect()
}

// ---- 3 and 4. Acknowledgement and the gate ----

/// What the package's `unverified` covers for `p`: a guarantee given up whose
/// only cause is a package setting `p` takes, which the package says why of.
/// `bounded_size` comes from a type, never a setting (docs#162).
pub fn covered_by_package(m: &Model, p: ProtocolId) -> BTreeSet<G> {
    let package = &m.packages[p.pkg];
    let takes_handshake = m.protocol(p).handshake == Handshake::Default;
    let says = |g: G| match &package.unverified {
        None => false,
        Some(Ack::Plain) => true,
        Some(Ack::Keyed(keys)) => keys.contains(&Key::Guarantee(g)),
    };
    given_up(m, p)
        .into_iter()
        .filter(|g| matches!(g, G::SchemaAgreement | G::WireAgreement) && takes_handshake && says(*g))
        .collect()
}

/// Everything wrong with one protocol's acknowledgement.
pub fn protocol_errors(m: &Model, p: ProtocolId) -> Vec<String> {
    let name = m.protocol_name(p);
    let given = given_up(m, p);
    let covered = covered_by_package(m, p);
    let listed: BTreeSet<G> = match &m.protocol(p).marker {
        None => BTreeSet::new(),
        // One reason for everything (`marker/plain-marker`).
        Some(Ack::Plain) => given.clone(),
        Some(Ack::Keyed(keys)) => keys.iter().filter_map(|k| if let Key::Guarantee(g) = k { Some(*g) } else { None }).collect(),
    };
    let mut errors = vec![];
    if let Some(Ack::Keyed(keys)) = &m.protocol(p).marker {
        if keys.contains(&Key::Unknown) {
            errors.push(format!("[marker] {name}: a key that is no guarantee's id (`keyed/unknown-guarantee`)"));
        }
    }
    // A marker covers its own listing, the package what it covers.
    // `bounded_size` is acknowledged where its causes are, on the way to each
    // (`bounds_errors`), and not by the protocol's marker alone.
    let missing: Vec<&str> = given
        .iter()
        .filter(|g| **g != G::BoundedSize && !listed.contains(g) && !covered.contains(g))
        .map(|g| g.name())
        .collect();
    if !missing.is_empty() {
        errors.push(format!("[marker] {name}: gives up {missing:?} without saying why"));
    }
    errors
}

/// Everything wrong inside package `pkg`, apart from its dependencies.
pub fn package_errors(m: &Model, pkg: usize) -> Vec<String> {
    let package = &m.packages[pkg];
    let mut errors = vec![];

    let marked = package.schemas.iter().any(|s| {
        s.protocols.iter().any(|q| q.marker.is_some() || q.function_mark.is_some() || q.arg_marks.iter().any(Option::is_some))
            || s.structs.iter().any(|st| st.mark.is_some() || st.field_marks.iter().any(Option::is_some))
    });
    if (marked || package.unverified.is_some()) && !package.gate {
        errors.push(format!("[gate] p{pkg}: `unverified` used, and the package's settings don't allow it"));
    }
    if let Some(Ack::Keyed(keys)) = &package.unverified {
        if keys.contains(&Key::Guarantee(G::BoundedSize)) || keys.contains(&Key::Unknown) {
            errors.push(format!("[package-unverified] p{pkg}: the package's `unverified` names `bounded_size` or no guarantee"));
        }
    }
    errors.extend(bounds_errors(m, pkg));
    for (schema, s) in package.schemas.iter().enumerate() {
        for idx in 0..s.protocols.len() {
            errors.extend(protocol_errors(m, ProtocolId { pkg, schema, idx }));
        }
    }
    errors
}

// ---- 5. Acceptance ----

/// The chains to each cause `p` gives up, as a consumer pins them (core#317):
/// for `bounded_size`, the hops of each chain through types, and for a value
/// without a maximum written directly in an argument the entry
/// (`P0S0Q0.f(a1)`), since the cause is that position; for the handshake, the
/// setting's token, `@handshake = none` where the protocol writes its own and
/// `wire.handshake = none` where it takes the package's.
pub fn pins(m: &Model, p: ProtocolId) -> BTreeMap<G, BTreeSet<Pin>> {
    let mut out: BTreeMap<G, BTreeSet<Pin>> = BTreeMap::new();
    for chain in crate::chains::chains(m, p) {
        if !chain.hops.is_empty() {
            let hops = chain
                .hops
                .iter()
                .map(|hop| crate::chains::hop_text(m, hop))
                .collect();
            out.entry(G::BoundedSize)
                .or_default()
                .insert(Pin::Hops(hops));
        }
    }
    for (n, ty) in m.protocol(p).args.iter().enumerate() {
        if is_unbounded_value(ty) {
            out.entry(G::BoundedSize)
                .or_default()
                .insert(Pin::Cause(format!("{}.f(a{n})", m.protocol_name(p))));
        }
    }
    if effective_handshake(m, p) == Handshake::None {
        let token = if m.protocol(p).handshake != Handshake::Default {
            "@handshake = none"
        } else {
            "wire.handshake = none"
        };
        for g in [G::SchemaAgreement, G::WireAgreement] {
            out.entry(g)
                .or_default()
                .insert(Pin::Cause(token.to_string()));
        }
    }
    out
}

/// The chains `p` gives up through that `listed` doesn't pin.
pub fn unpinned(m: &Model, p: ProtocolId, listed: &Pins) -> Vec<(G, Pin)> {
    let mut out = vec![];
    for (g, chains) in pins(m, p) {
        for pin in chains {
            if !listed.get(&g).is_some_and(|l| l.contains(&pin)) {
                out.push((g, pin));
            }
        }
    }
    out
}

/// What `pkg` fails to accept of each dependency.
pub fn acceptance_errors(m: &Model, pkg: usize) -> Vec<String> {
    let mut errors = vec![];
    for dep in &m.packages[pkg].deps {
        for p in m.protocols_of(&m.closure(dep.on)) {
            let name = m.protocol_name(p);
            let given = given_up(m, p);
            if given.is_empty() {
                continue;
            }
            if let Some(listed) = dep.pinned.get(&name) {
                for (g, pin) in unpinned(m, p, listed) {
                    errors.push(format!("[acceptance] p{pkg}: {name} now gives up {} through {pin:?}, which isn't pinned", g.name()));
                }
                continue;
            }
            let accepted: Option<BTreeSet<G>> = dep.accepts.get(&name).map(|set| set.iter().copied().collect());
            if accepted.as_ref() != Some(&given) {
                errors.push(format!("[acceptance] p{pkg}: {name} gives up {:?}, accepted for {accepted:?}", given.iter().map(|g| g.name()).collect::<Vec<_>>()));
            }
        }
    }
    errors
}
