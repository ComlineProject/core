//! proptest strategies for a [`Spec`]: one to three packages in a dependency
//! chain or DAG, one or two schemas each, a few structs, up to three protocols
//! in a package.
//!
//! Alternatives are listed simplest first, which is where proptest shrinks to
//! (`Nothing`, bounded, default handshake, no change), so a shrunk graph has
//! only what the failure needs. The weights keep most graphs near the
//! interesting edge: about half build, so both sides of the oracle's decisions
//! (and the frozen sets of the ones that do) are exercised.

use proptest::collection::vec;
use proptest::prelude::*;

use crate::history::{Action, Edit, History, Level, Release};
use crate::model::Handshake;
use crate::spec::*;

fn handshake() -> impl Strategy<Value = Handshake> {
    prop_oneof![8 => Just(Handshake::Default), 2 => Just(Handshake::None), 1 => Just(Handshake::Comline1)]
}

/// A protocol's marker: mostly what an author who got it right writes, and
/// the rest what a careless one does.
fn marker() -> impl Strategy<Value = AckSpec> {
    prop_oneof![
        3 => Just(AckSpec::Nothing),
        3 => Just(AckSpec::Plain),
        2 => Just(AckSpec::Needed),
        10 => Just(AckSpec::Auto),
        // Any keys, a misspelt one among them.
        1 => (0u8..64).prop_map(AckSpec::Keys),
    ]
}

/// The package's `unverified`: mostly absent.
fn package_ack() -> impl Strategy<Value = AckSpec> {
    prop_oneof![
        8 => Just(AckSpec::Nothing),
        1 => Just(AckSpec::Plain),
        1 => Just(AckSpec::Needed),
        4 => Just(AckSpec::Auto),
        1 => (0u8..64).prop_map(AckSpec::Keys),
    ]
}

/// A marker below the protocol: mostly none, so a graph's protocols and
/// packages still carry most of the acknowledgements.
fn inner() -> impl Strategy<Value = InnerSpec> {
    prop_oneof![5 => Just(InnerSpec::Nothing), 1 => Just(InnerSpec::Plain), 2 => Just(InnerSpec::Keyed)]
}

/// A field or an argument: mostly bounded, mostly a plain struct where one
/// can be named, a list of it (which closes cycles) less often.
fn ty() -> impl Strategy<Value = TySpec> {
    let kind = prop_oneof![
        4 => Just(TyKind::Str { bounded: true }),
        3 => Just(TyKind::Bytes { bounded: true }),
        10 => Just(TyKind::Struct { array: false }),
        2 => Just(TyKind::Struct { array: true }),
        3 => Just(TyKind::Str { bounded: false }),
        3 => Just(TyKind::Bytes { bounded: false }),
    ];
    (kind, any::<u8>(), inner()).prop_map(|(kind, pick, mark)| TySpec { kind, pick, mark })
}

/// What an upstream change puts in a field: as often one without a maximum
/// as not, since that is what a change a consumer didn't accept looks like.
fn change_ty() -> impl Strategy<Value = TySpec> {
    let kind = prop_oneof![
        2 => Just(TyKind::Str { bounded: false }),
        2 => Just(TyKind::Bytes { bounded: false }),
        1 => Just(TyKind::Str { bounded: true }),
        2 => any::<bool>().prop_map(|array| TyKind::Struct { array }),
    ];
    (kind, any::<u8>(), inner()).prop_map(|(kind, pick, mark)| TySpec { kind, pick, mark })
}

fn accept() -> impl Strategy<Value = AcceptSpec> {
    prop_oneof![
        6 => Just(AcceptSpec::Exact),
        5 => Just(AcceptSpec::Pinned),
        1 => Just(AcceptSpec::Omit),
        1 => (0u8..32).prop_map(AcceptSpec::Set),
        1 => (1u8..32).prop_map(AcceptSpec::Plus),
        1 => any::<u8>().prop_map(AcceptSpec::PinnedWithout),
        1 => Just(AcceptSpec::PinnedPlus),
    ]
}

fn dep() -> impl Strategy<Value = DepSpec> {
    (any::<u8>(), vec(accept(), 0..6), prop_oneof![5 => Just(false), 1 => Just(true)])
        .prop_map(|(on, accepts, reversed)| DepSpec { on, accepts, reversed })
}

fn structure() -> impl Strategy<Value = StructSpec> {
    (prop_oneof![1 => Just(false), 2 => Just(true)], vec(ty(), 1..4), inner())
        .prop_map(|(max_depth, fields, mark)| StructSpec { max_depth, fields, mark })
}

fn protocol() -> impl Strategy<Value = ProtocolSpec> {
    (handshake(), marker(), vec(ty(), 1..3), inner()).prop_map(|(handshake, marker, args, mark)| ProtocolSpec { handshake, marker, args, mark })
}

fn schema() -> impl Strategy<Value = SchemaSpec> {
    (vec(structure(), 1..4), vec(protocol(), 1..3)).prop_map(|(structs, protocols)| SchemaSpec { structs, protocols })
}

fn package() -> impl Strategy<Value = PackageSpec> {
    (
        prop_oneof![19 => Just(true), 1 => Just(false)],
        handshake(),
        package_ack(),
        vec(schema(), 1..3),
        vec(dep(), 1..3),
    )
        .prop_map(|(gate, handshake, unverified, schemas, deps)| PackageSpec { gate, handshake, unverified, schemas, deps })
}

fn change() -> impl Strategy<Value = Option<Change>> {
    let (p, s, t) = (any::<u8>(), any::<u8>(), any::<u8>());
    prop_oneof![
        2 => Just(None::<Change>),
        // Mostly what the issue names: a field that holds no maximum, and a
        // type swapped.
        4 => (p, s, t, change_ty()).prop_map(|(pkg, schema, strukt, ty)| Some(Change::AddField { pkg, schema, strukt, ty })),
        4 => (p, s, t, any::<u8>(), change_ty()).prop_map(|(pkg, schema, strukt, field, ty)| Some(Change::SwapField { pkg, schema, strukt, field, ty })),
        1 => (p, handshake()).prop_map(|(pkg, handshake)| Some(Change::SetHandshake { pkg, handshake })),
        1 => (p, s, t, handshake()).prop_map(|(pkg, schema, protocol, handshake)| Some(Change::SetProtocolHandshake { pkg, schema, protocol, handshake })),
    ]
}

/// Any graph.
pub fn spec() -> impl Strategy<Value = Spec> {
    (vec(package(), 1..4), change()).prop_map(|(packages, change)| Spec { packages, change })
}

// ---- Histories ----

/// A field or an argument an edit puts in: mostly bounded, so that a history
/// mostly builds.
fn edit_ty() -> impl Strategy<Value = TySpec> {
    let kind = prop_oneof![
        6 => Just(TyKind::Str { bounded: true }),
        5 => Just(TyKind::Bytes { bounded: true }),
        8 => Just(TyKind::Struct { array: false }),
        2 => Just(TyKind::Struct { array: true }),
        1 => Just(TyKind::Str { bounded: false }),
        1 => Just(TyKind::Bytes { bounded: false }),
    ];
    (kind, any::<u8>(), inner()).prop_map(|(kind, pick, mark)| TySpec { kind, pick, mark })
}

fn edit() -> impl Strategy<Value = Edit> {
    let (pkg, sc, strukt, field) = (any::<u8>(), any::<u8>(), any::<u8>(), any::<u8>());
    prop_oneof![
        4 => (pkg, sc, strukt, edit_ty()).prop_map(|(pkg, schema, strukt, ty)| Edit::AddField { pkg, schema, strukt, ty }),
        4 => (pkg, sc, strukt, field, edit_ty()).prop_map(|(pkg, schema, strukt, field, ty)| Edit::SwapField { pkg, schema, strukt, field, ty }),
        2 => (pkg, sc, strukt, field).prop_map(|(pkg, schema, strukt, field)| Edit::RemoveField { pkg, schema, strukt, field }),
        3 => (pkg, sc, strukt, field, prop_oneof![1 => Just(false), 3 => Just(true)])
            .prop_map(|(pkg, schema, strukt, field, bounded)| Edit::SetBound { pkg, schema, strukt, field, bounded }),
        1 => (pkg, sc, strukt, any::<bool>()).prop_map(|(pkg, schema, strukt, on)| Edit::SetMaxDepth { pkg, schema, strukt, on }),
        1 => (pkg, sc, vec(edit_ty(), 1..3)).prop_map(|(pkg, schema, fields)| Edit::AddStruct { pkg, schema, fields }),
        2 => (pkg, sc, protocol()).prop_map(|(pkg, schema, protocol)| Edit::AddProtocol { pkg, schema, protocol }),
        1 => (pkg, sc, any::<u8>()).prop_map(|(pkg, schema, protocol)| Edit::RemoveProtocol { pkg, schema, protocol }),
        1 => (pkg, schema()).prop_map(|(pkg, schema)| Edit::AddSchema { pkg, schema }),
        2 => (pkg, handshake()).prop_map(|(pkg, handshake)| Edit::SetHandshake { pkg, handshake }),
        2 => (pkg, sc, any::<u8>(), handshake()).prop_map(|(pkg, schema, protocol, handshake)| Edit::SetProtocolHandshake { pkg, schema, protocol, handshake }),
        2 => (pkg, dep()).prop_map(|(pkg, dep)| Edit::AddDependency { pkg, dep }),
        1 => (pkg, any::<u8>()).prop_map(|(pkg, dep)| Edit::RemoveDependency { pkg, dep }),
    ]
}

fn release() -> impl Strategy<Value = Release> {
    prop_oneof![
        8 => Just(Release::Plain),
        2 => prop_oneof![Just(Level::Patch), Just(Level::Minor), Just(Level::Major)].prop_map(Release::Raise),
        1 => Just(Release::Stable),
    ]
}

fn action() -> impl Strategy<Value = Action> {
    prop_oneof![
        10 => edit().prop_map(Action::Edit),
        4 => Just(Action::Build),
        3 => release().prop_map(Action::Release),
    ]
}

/// A history: a graph that is mostly well written, built, then up to ten
/// edits, builds and releases. A shrunk one has the fewest actions, and
/// the simplest graph, that still show what it shows.
pub fn history() -> impl Strategy<Value = History> {
    (vec(package(), 1..4), vec(action(), 0..10)).prop_map(|(packages, actions)| History {
        spec: Spec { packages, change: None }.well_written().mostly_bounded(),
        actions,
    })
}
