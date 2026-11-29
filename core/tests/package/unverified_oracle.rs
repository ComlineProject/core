//! Guarantee safety across package graphs (core#223): random graphs of
//! packages, schemas, types, protocols, markers and acceptances, built with
//! `compile_package`, against an oracle that works out from the rules alone
//! what core must do (`core/oracle`, which shares no code with the compiler).
//!
//! The invariant: if a package compiles, every guarantee given up anywhere a
//! protocol reaches, through any chain of types, schemas and packages, has
//! been acknowledged in that package and accepted by every consumer of that
//! protocol. So a build succeeds exactly when the oracle says it must, and
//! when it does, each protocol's frozen given-up set is the oracle's. Each
//! graph is also built again after an upstream change (an added field, a
//! swapped type, a changed handshake) with every consumer's acceptance as it
//! was: the consumer has to fail exactly when the oracle says.
//!
//! The cases are 256 by default; `PROPTEST_CASES` changes it. They are drawn
//! from a fixed seed, so a run is the same run everywhere: the non-vacuity
//! gates below count what the cases happened to contain, and with a random
//! seed one in a while fell under a count. `ORACLE_SEED=<number>` (decimal or
//! `0x` hex) runs another seed, and `ORACLE_SEED=random` a fresh one, to look
//! for a graph the fixed seed doesn't reach. A failure is
//! shrunk and printed as the packages' files. `unverified_oracle.regressions`
//! (next to this file), where proptest keeps a failure's seed to replay first,
//! is committed when there is one; the chains the issue names are written out
//! as fixed graphs below, and a graph core is wrong about is kept there as an
//! `#[ignore]`d test with the rule it breaks.
//!
//! The nightly fuzz run drives the same check from arbitrary bytes
//! (`fuzz/fuzz_targets/unverified_oracle.rs`).

#[path = "../../oracle/harness.rs"]
mod harness;

use std::collections::BTreeMap;
use std::sync::Mutex;

use comline_core_oracle::chains;
use comline_core_oracle::check::{self, Stats};
use comline_core_oracle::gen;
use comline_core_oracle::model::*;
use comline_core_oracle::oracle::predict;
use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, RngAlgorithm, TestRng, TestRunner};

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(256)
}

/// The seed the cases are drawn from when `ORACLE_SEED` doesn't say another.
/// Chosen from the first 24 by what each left for the gates below, at 256
/// cases, once pinned acceptances joined the generator (core#317): the one
/// with the most room to its tightest gate (chains across packages 104 for a
/// minimum of 15; the graphs that built 152 of 477 for a minimum of 48; every
/// other count at least 3.2 times its threshold). The counts are the same on
/// every platform. The graphs depend on the generator, so a change to it asks
/// for the counts to be looked at again.
const SEED: u64 = 5;

/// A runner for `config`: from `ORACLE_SEED` where it is set (`random` for a
/// fresh seed), from [`SEED`] where it isn't.
fn runner(config: ProptestConfig) -> TestRunner {
    let seed = match std::env::var("ORACLE_SEED") {
        Ok(text) if text == "random" => {
            eprintln!("unverified_oracle: a random seed");
            return TestRunner::new(config);
        }
        Ok(text) => {
            let parsed = match text.strip_prefix("0x") {
                Some(hex) => u64::from_str_radix(hex, 16),
                None => text.parse(),
            };
            parsed.unwrap_or_else(|_| {
                panic!("ORACLE_SEED is a number (decimal or 0x hex) or `random`, not {text:?}")
            })
        }
        Err(_) => SEED,
    };
    eprintln!("unverified_oracle: seed {seed:#x} (ORACLE_SEED=<n> to change it)");
    seeded(config, seed)
}

/// A runner for `config` that draws from `seed`. (proptest 1.5 has no seed in
/// its `Config`, so the generator is made here; ChaCha's output for a seed is
/// the same on every platform.)
fn seeded(mut config: ProptestConfig, seed: u64) -> TestRunner {
    // 32 bytes from the seed, by splitmix64.
    let mut state = seed;
    let mut bytes = [0u8; 32];
    for chunk in bytes.chunks_mut(8) {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        chunk.copy_from_slice(&(z ^ (z >> 31)).to_le_bytes());
    }
    config.rng_algorithm = RngAlgorithm::ChaCha;
    TestRunner::new_with_rng(config, TestRng::from_seed(RngAlgorithm::ChaCha, &bytes))
}

#[test]
fn a_build_succeeds_exactly_when_the_oracle_says() {
    let cases = cases();
    let config = ProptestConfig {
        cases,
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("regressions"))),
        // Where the persistence file goes: beside this one. (`TestRunner` used
        // directly, not through `proptest!`, doesn't know it.)
        source_file: Some(file!()),
        ..ProptestConfig::default()
    };
    let stats = Mutex::new(Stats::default());
    let result = runner(config).run(&gen::spec(), |spec| {
        let seen = check::run(&spec, harness::build).map_err(TestCaseError::fail)?;
        stats.lock().unwrap().add(&seen);
        Ok(())
    });
    if let Err(failure) = result {
        panic!("{failure}");
    }

    // Not vacuous: graphs the oracle sends both ways, across packages, with
    // each kind of reason to refuse and each guarantee frozen, and changes
    // that flip a build. Only at a case count where that is a certainty.
    let stats = stats.into_inner().unwrap();
    if std::env::var_os("ORACLE_STATS").is_some() {
        eprintln!("{stats:#?}");
    }
    if cases >= 200 {
        let enough = |n: u32, of: u32| n * of >= stats.graphs;
        assert!(
            enough(stats.built, 10),
            "fewer than 1 in 10 graphs built: {stats:#?}"
        );
        assert!(
            enough(stats.refused, 10),
            "fewer than 1 in 10 graphs were refused: {stats:#?}"
        );
        assert!(stats.built_with_dependencies >= 5, "{stats:#?}");
        assert!(stats.dependency_protocols_compared >= 5, "{stats:#?}");
        assert!(stats.change_flipped >= 1, "{stats:#?}");
        // Chains were compared, across packages, and some were acknowledged
        // below the protocol; and a refusal for a position without a maximum
        // named the oracle's.
        assert!(stats.chains_compared >= 100, "{stats:#?}");
        assert!(stats.chains_across_packages >= 15, "{stats:#?}");
        assert!(stats.chains_acknowledged_below >= 50, "{stats:#?}");
        assert!(stats.positions_named >= 30, "{stats:#?}");
        // Acceptances pinned to chains were judged, and some left a chain
        // unpinned (core#317).
        assert!(stats.pins_judged >= 10, "{stats:#?}");
        assert!(stats.pins_refused >= 1, "{stats:#?}");
        for kind in [
            "gate",
            "package-unverified",
            "bounds",
            "marker",
            "acceptance",
        ] {
            assert!(
                stats.refused_for.get(kind).copied().unwrap_or(0) >= 1,
                "nothing refused for {kind}: {stats:#?}"
            );
        }
        for guarantee in ["schema_agreement", "encoding_agreement", "bounded_size"] {
            assert!(
                stats.frozen.get(guarantee).copied().unwrap_or(0) >= 1,
                "nothing froze {guarantee}: {stats:#?}"
            );
        }
    }
}

// ---- Fixed graphs ----
//
// The chains the issue names, written out as graphs (`chain/*` and
// `acceptance/*` in the specification's cases are their small forms). Each is
// built and has to be what the oracle says, and what the oracle says is
// asserted here too, so a change to the oracle that makes it agree with a
// wrong core, or the reverse, is seen.

const BLOB: TypeId = TypeId {
    pkg: 0,
    schema: 0,
    idx: 0,
};

fn package(gate: bool, deps: Vec<Dep>, structs: Vec<Struct>, protocols: Vec<Protocol>) -> Package {
    Package {
        gate,
        handshake: Handshake::Default,
        unverified: None,
        schemas: vec![Schema { structs, protocols }],
        deps,
    }
}

fn dep(on: usize, accepts: &[(&str, &[G])]) -> Dep {
    Dep {
        on,
        accepts: accepts
            .iter()
            .map(|(name, set)| (name.to_string(), set.to_vec()))
            .collect::<BTreeMap<_, _>>(),
        pinned: BTreeMap::new(),
    }
}

fn protocol(marker: Option<Ack>, args: Vec<Ty>) -> Protocol {
    Protocol {
        handshake: Handshake::Default,
        marker,
        args,
        ..Protocol::default()
    }
}

fn holding(of: TypeId) -> Struct {
    Struct {
        max_depth: false,
        fields: vec![Ty::Struct { of, array: false }],
        ..Struct::default()
    }
}

/// `p0` holds a string without a maximum in `Blob`, its `Upload` marked; `p1`
/// wraps `Blob` and marks `Wrap`; `p2` sends `Wrapper`. `p1` accepts `p0`'s,
/// and `p2` what is given as `accepted`; `p2`'s protocol is marked or not.
fn chain(accepted: &[(&str, &[G])], p2_marker: Option<Ack>) -> Model {
    let bs: &[G] = &[G::BoundedSize];
    let wrapper = TypeId {
        pkg: 1,
        schema: 0,
        idx: 0,
    };
    Model {
        packages: vec![
            package(
                true,
                vec![],
                vec![Struct {
                    max_depth: false,
                    fields: vec![Ty::Str { bounded: false }],
                    ..Struct::default()
                }],
                vec![protocol(
                    Some(Ack::Plain),
                    vec![Ty::Struct {
                        of: BLOB,
                        array: false,
                    }],
                )],
            ),
            package(
                true,
                vec![dep(0, &[("P0S0Q0", bs)])],
                vec![holding(BLOB)],
                vec![protocol(
                    Some(Ack::Plain),
                    vec![Ty::Struct {
                        of: wrapper,
                        array: false,
                    }],
                )],
            ),
            package(
                true,
                vec![dep(1, accepted)],
                vec![],
                vec![protocol(
                    p2_marker,
                    vec![Ty::Struct {
                        of: wrapper,
                        array: false,
                    }],
                )],
            ),
        ],
    }
}

fn expect(m: &Model, builds: bool) {
    assert_eq!(
        predict(m, m.root()).is_builds(),
        builds,
        "the oracle on:\n{}",
        m.describe()
    );
    check::run_model(m, "the fixed graph", &mut harness::build)
        .unwrap_or_else(|why| panic!("{why}"));
}

const BS: &[G] = &[G::BoundedSize];

#[test]
fn a_chain_builds_when_every_link_is_accepted_and_the_last_says_why() {
    expect(
        &chain(&[("P1S0Q0", BS), ("P0S0Q0", BS)], Some(Ack::Plain)),
        true,
    );
}

#[test]
fn accepting_the_middle_is_not_enough_the_first_link_is_accepted_too() {
    expect(&chain(&[("P1S0Q0", BS)], Some(Ack::Plain)), false);
}

#[test]
fn a_consumer_that_reaches_an_unbounded_type_has_to_say_why() {
    expect(&chain(&[("P1S0Q0", BS), ("P0S0Q0", BS)], None), false);
}

#[test]
fn an_acceptance_for_less_or_more_than_is_given_up_stops() {
    let both: &[G] = &[G::BoundedSize, G::SchemaAgreement];
    expect(
        &chain(&[("P1S0Q0", BS), ("P0S0Q0", &[])], Some(Ack::Plain)),
        false,
    );
    expect(
        &chain(&[("P1S0Q0", BS), ("P0S0Q0", both)], Some(Ack::Plain)),
        false,
    );
}

#[test]
fn an_upstream_field_swapped_for_a_bounded_one_leaves_the_acceptances_unread() {
    let mut m = chain(&[("P1S0Q0", BS), ("P0S0Q0", BS)], Some(Ack::Plain));
    m.packages[0].schemas[0].structs[0].fields[0] = Ty::Str { bounded: true };
    // Nothing is given up anywhere now: the acceptances name protocols that
    // give up nothing, which no one reads.
    expect(&m, true);
}

#[test]
fn an_upstream_field_made_unbounded_is_not_accepted_by_a_consumer_that_accepted_nothing() {
    let mut m = chain(&[], Some(Ack::Plain));
    for p in m.packages.iter_mut() {
        p.deps.iter_mut().for_each(|d| d.accepts.clear());
    }
    m.packages[0].schemas[0].structs[0].fields[0] = Ty::Str { bounded: true };
    expect(&m, true);
    m.packages[0].schemas[0].structs[0].fields[0] = Ty::Str { bounded: false };
    expect(&m, false);
}

/// Regression test for core#245: a dependency's `use package::s0::A`, naming a
/// sibling schema of its own package, resolves within that package, not
/// against the consumer's schema of the same name. Two packages that each have
/// an `s0` and import across them used to be reported as an import cycle
/// (`p0::s1 -> s0 -> p0::s1`). The graphs here share schema names across
/// packages, so random ones cover this too.
#[test]
fn a_dependencys_use_of_its_sibling_schema_is_not_the_consumers() {
    let files = [
        ("p0/config.idp", "congregation p0\nspecification_version = 1\n"),
        ("p0/src/s0.ids", "struct A {\n    f0: char[max 64]\n}\n"),
        ("p0/src/s1.ids", "use package::s0::A\n\nstruct B {\n    f0: A\n}\n"),
        (
            "p1/config.idp",
            "congregation p1\nspecification_version = 1\ndependencies = {\n    p0 = {\n        path = \"../p0\"\n    }\n}\n",
        ),
        ("p1/src/s0.ids", "use p0::s1::B\n\nprotocol Q {\n    function f(a0: B);\n}\n"),
    ];
    let tmp = tempfile::tempdir().unwrap();
    for (path, text) in files {
        let path = tmp.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    comline_core::package::build::compile_package(&tmp.path().join("p1")).expect("p1 builds");
}

// ---- Chains (core#314) ----
//
// The proposal's example, as graphs: `p0` holds bytes without a maximum in
// `T0`, `p1` holds `T0` in `T1`, `p2` sends `T1` in its protocol. Each package
// acknowledges once, in a marker of its own, wherever on its part of the path;
// no package's marker stands in for another's, and the origin's reason travels
// with the chain.

const KEYED: Option<Inner> = Some(Inner::Keyed);

fn of_struct(of: TypeId) -> Ty {
    Ty::Struct { of, array: false }
}

/// `p0::T0 { f0: u8[] }`, `p1::T1 { f0: T0 }`, `p2::T2 { f0: T1 }` and `p2`'s
/// protocol over `T2`; `marks` says which of them is marked, as
/// `(p0's type, p1's field, p2's field)`.
fn three(marks: (Option<Inner>, Option<Inner>, Option<Inner>)) -> Model {
    let t = |pkg| TypeId {
        pkg,
        schema: 0,
        idx: 0,
    };
    let bytes = Struct {
        fields: vec![Ty::Bytes { bounded: false }],
        mark: marks.0,
        ..Struct::default()
    };
    let wrap = |of, mark| Struct {
        fields: vec![of_struct(of)],
        field_marks: vec![mark],
        ..Struct::default()
    };
    Model {
        packages: vec![
            package(true, vec![], vec![bytes], vec![]),
            package(true, vec![dep(0, &[])], vec![wrap(t(0), marks.1)], vec![]),
            package(
                true,
                vec![dep(1, &[])],
                vec![wrap(t(1), marks.2)],
                vec![protocol(None, vec![of_struct(t(2))])],
            ),
        ],
    }
}

fn root_protocol(m: &Model) -> ProtocolId {
    ProtocolId {
        pkg: 2,
        schema: 0,
        idx: 0,
    }
}

#[test]
fn each_package_acknowledges_a_chain_in_a_marker_of_its_own() {
    let m = three((KEYED, KEYED, KEYED));
    let p = root_protocol(&m);
    let chains = chains::chains(&m, p);
    let text: Vec<String> = chains
        .iter()
        .map(|c| {
            c.hops
                .iter()
                .map(|h| chains::hop_text(&m, h))
                .collect::<Vec<_>>()
                .join(" → ")
        })
        .collect();
    assert_eq!(
        text,
        ["p2::s0::P2S0T0.f0 → p1::s0::P1S0T0.f0 → p0::s0::P0S0T0.f0"]
    );
    assert_eq!(chains::packages(&chains[0], p), [2, 1, 0]);
    assert_eq!(chains::origin_pkg(&chains[0], p), 0);
    // Each package's own marker, and nobody else's.
    let own = |q: usize| {
        chains::allowed(&m, p, &chains[0], q)
            .into_iter()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        own(2),
        [Site::Field(
            TypeId {
                pkg: 2,
                schema: 0,
                idx: 0
            },
            0
        )]
    );
    assert_eq!(
        own(1),
        [Site::Field(
            TypeId {
                pkg: 1,
                schema: 0,
                idx: 0
            },
            0
        )]
    );
    assert_eq!(
        own(0),
        [Site::Type(TypeId {
            pkg: 0,
            schema: 0,
            idx: 0
        })]
    );
    expect(&m, true);
}

#[test]
fn the_origins_and_the_middles_markers_do_not_acknowledge_for_the_last_package() {
    let m = three((KEYED, KEYED, None));
    let at = chains::unacknowledged(&m, 2);
    assert_eq!(
        at,
        ["struct `P2S0T0`, field `f0`"],
        "p2 reaches the cause through nobody's marker but its own"
    );
    expect(&m, false);
}

#[test]
fn a_package_that_marks_nothing_where_the_chain_passes_it_is_refused_whoever_marked_the_rest() {
    expect(&three((KEYED, None, KEYED)), false);
    expect(&three((None, KEYED, KEYED)), false);
}

#[test]
fn a_package_acknowledges_through_a_protocol_of_its_own_that_reaches_the_type() {
    // `p1` marks no field: its protocol over `T1` says why.
    let mut m = three((KEYED, None, KEYED));
    m.packages[1].schemas[0].protocols.push(protocol(
        Some(Ack::Plain),
        vec![of_struct(TypeId {
            pkg: 1,
            schema: 0,
            idx: 0,
        })],
    ));
    m.packages[2].deps[0]
        .accepts
        .insert("P1S0Q0".to_string(), vec![G::BoundedSize]);
    let p = root_protocol(&m);
    let chain = &chains::chains(&m, p)[0];
    assert_eq!(
        chains::allowed(&m, p, chain, 1)
            .into_iter()
            .collect::<Vec<_>>(),
        [Site::Protocol(ProtocolId {
            pkg: 1,
            schema: 0,
            idx: 0
        })]
    );
    expect(&m, true);
}

#[test]
fn a_marker_on_the_function_an_argument_or_the_struct_covers_what_is_under_it() {
    for (name, edit) in [
        (
            "the struct",
            (|m: &mut Model| m.packages[2].schemas[0].structs[0].mark = KEYED) as fn(&mut Model),
        ),
        ("the function", |m| {
            m.packages[2].schemas[0].protocols[0].function_mark = Some(Inner::Plain)
        }),
        ("the argument", |m| {
            m.packages[2].schemas[0].protocols[0].arg_marks = vec![KEYED]
        }),
    ] {
        let mut m = three((KEYED, KEYED, None));
        edit(&mut m);
        let p = root_protocol(&m);
        let chain = &chains::chains(&m, p)[0];
        assert!(!chains::allowed(&m, p, chain, 2).is_empty(), "{name}");
        expect(&m, true);
    }
}

#[test]
fn a_keyed_protocol_marker_that_does_not_name_bounded_size_covers_nothing_of_it() {
    let mut m = three((KEYED, KEYED, None));
    m.packages[2].schemas[0].protocols[0].marker =
        Some(Ack::Keyed([Key::Guarantee(G::SchemaAgreement)].into()));
    expect(&m, false);
}

#[test]
fn a_package_is_asked_about_what_its_own_protocols_reach() {
    // `p1` and `p0` hold types and no protocol: they are not asked, and say why
    // in the markers they have; `p2`, whose protocol reaches the cause, is.
    let m = three((KEYED, KEYED, KEYED));
    let p = root_protocol(&m);
    let chain = &chains::chains(&m, p)[0];
    assert_eq!(
        [2, 1, 0].map(|q| chains::asked(&m, p, chain, q)),
        [true, false, false]
    );

    // With a protocol of `p1` that reaches the cause, `p1` is asked.
    let mut m = three((KEYED, KEYED, KEYED));
    m.packages[1].schemas[0].protocols.push(protocol(
        Some(Ack::Plain),
        vec![of_struct(TypeId {
            pkg: 1,
            schema: 0,
            idx: 0,
        })],
    ));
    m.packages[2].deps[0]
        .accepts
        .insert("P1S0Q0".to_string(), vec![G::BoundedSize]);
    let chain = &chains::chains(&m, p)[0];
    assert!(chains::asked(&m, p, chain, 1));
    expect(&m, true);
}

// ---- What the oracle found in core (core#321, core#322) ----
//
// Kept as the graphs that showed it, since a failure the property test finds
// is a seed that stops meaning anything when a strategy changes.

/// core#321: a struct that can contain itself, with a marker on it or on the
/// field that closes the cycle, overflowed the stack.
#[test]
fn a_marker_on_a_struct_that_contains_itself_builds() {
    let cycle = |mark, field_mark, max_depth| {
        let own = TypeId {
            pkg: 0,
            schema: 0,
            idx: 0,
        };
        Model {
            packages: vec![package(
                true,
                vec![],
                vec![Struct {
                    max_depth,
                    fields: vec![
                        Ty::Struct {
                            of: own,
                            array: true,
                        },
                        Ty::Str { bounded: false },
                    ],
                    mark,
                    field_marks: vec![field_mark],
                }],
                vec![protocol(None, vec![of_struct(own)])],
            )],
        }
    };
    // On the struct: it covers the depth and the string.
    expect(&cycle(KEYED, None, false), true);
    // On the field that closes it, with the depth limited: that covers
    // nothing, and the string is the struct's to say.
    expect(&cycle(None, KEYED, true), false);
    let mut both = cycle(None, KEYED, true);
    both.packages[0].schemas[0].protocols[0].marker = Some(Ack::Plain);
    expect(&both, true);
}

/// core#322: a chain was credited to the marker on a sibling field. Two schemas
/// of one package, `T0` marked and its first field too, the second field
/// covered by the struct's marker alone.
#[test]
fn a_chain_is_credited_to_its_own_path_not_a_sibling_fields() {
    let t0 = TypeId {
        pkg: 0,
        schema: 0,
        idx: 0,
    };
    let marked = Struct {
        fields: vec![Ty::Str { bounded: false }, Ty::Str { bounded: false }],
        mark: KEYED,
        field_marks: vec![Some(Inner::Plain)],
        ..Struct::default()
    };
    let m = Model {
        packages: vec![Package {
            gate: true,
            handshake: Handshake::Default,
            unverified: None,
            schemas: vec![
                Schema {
                    structs: vec![marked],
                    protocols: vec![],
                },
                Schema {
                    structs: vec![],
                    protocols: vec![protocol(None, vec![of_struct(t0)])],
                },
            ],
            deps: vec![],
        }],
    };
    let p = ProtocolId {
        pkg: 0,
        schema: 1,
        idx: 0,
    };
    for chain in chains::chains(&m, p) {
        let allowed = chains::allowed(&m, p, &chain, 0);
        let second = chain.hops.last().is_some_and(|h| h.field == Some(1));
        assert_eq!(allowed.contains(&Site::Field(t0, 0)), !second, "{chain:?}");
        assert!(allowed.contains(&Site::Type(t0)) || !second);
    }
    expect(&m, true);
}

/// core#322, second part: a protocol that reaches the cause by another route
/// acknowledges it for a chain through a type no protocol of the package
/// reaches, and asks the package.
#[test]
fn a_protocol_that_reaches_the_cause_by_another_route_asks_the_package() {
    let t1 = TypeId {
        pkg: 0,
        schema: 0,
        idx: 0,
    };
    let t2 = TypeId {
        pkg: 0,
        schema: 0,
        idx: 1,
    };
    let looping = Struct {
        fields: vec![Ty::Struct {
            of: t1,
            array: true,
        }],
        ..Struct::default()
    };
    let m = Model {
        packages: vec![
            package(
                true,
                vec![],
                vec![looping, holding(t1)],
                vec![protocol(Some(Ack::Plain), vec![of_struct(t1)])],
            ),
            package(
                true,
                vec![dep(0, &[("P0S0Q0", BS)])],
                vec![holding(t2)],
                vec![protocol(
                    Some(Ack::Plain),
                    vec![of_struct(TypeId {
                        pkg: 1,
                        schema: 0,
                        idx: 0,
                    })],
                )],
            ),
        ],
    };
    let p = ProtocolId {
        pkg: 1,
        schema: 0,
        idx: 0,
    };
    let chain = &chains::chains(&m, p)[0];
    assert!(chains::asked(&m, p, chain, 0));
    assert_eq!(
        chains::allowed(&m, p, chain, 0)
            .into_iter()
            .collect::<Vec<_>>(),
        [Site::Protocol(ProtocolId {
            pkg: 0,
            schema: 0,
            idx: 0
        })]
    );
    expect(&m, true);
}
