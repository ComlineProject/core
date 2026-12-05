//! A struct that can contain itself, with `@unverified` on it or on the way
//! round (core#321): the judgement walked the cycle again and again, each lap
//! with the cycle's markers added to what it carried, and overflowed the
//! stack. Each case builds on the smallest stack a test can ask for, 1 MiB,
//! which a walk that doesn't end would not survive.

use comline_core::package::build::PackageSources;
use comline_core::schema::ir::compiler::bounds::{self, Foreign};
use comline_core::schema::ir::frozen::unit::{FrozenUnit, Guarantee};
use comline_core::schema::ir::frozen::unit_items;
use comline_core::schema::ir::unverified;

const ALLOW: &str = "settings = { annotations = { unverified = { allowed = true } } }\n";

/// Run `f` on a thread with a 1 MiB stack.
fn small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(f)
        .unwrap()
        .join()
        .expect("it overflowed the stack, or panicked")
}

fn build(schema: &'static str) -> eyre::Result<Vec<FrozenUnit>> {
    small_stack(move || {
        let config = format!("congregation app\nspecification_version = 1\n{ALLOW}");
        let context = PackageSources::new()
            .config(config)
            .schema(["api"], schema)
            .compile()?;
        let api = context.schema_contexts[0].borrow();
        let units = api.frozen_schema.borrow().clone().unwrap();
        Ok(units)
    })
}

fn protocol_set(units: &[FrozenUnit], name: &str) -> Vec<Guarantee> {
    units
        .iter()
        .find_map(|u| match u {
            FrozenUnit::Protocol(unit_items::Protocol {
                name: n,
                parameters,
                ..
            }) if n == name => Some(unverified::frozen_set(parameters).to_vec()),
            _ => None,
        })
        .unwrap()
}

#[test]
fn a_marker_on_a_struct_that_contains_itself() {
    let units = build(
        "@unverified(bounded_size = \"trees\")\nstruct Node {\n    children: Node[max 4]\n    data: string\n}\n\n\
         protocol P {\n    function f(n: Node);\n}\n",
    )
    .unwrap();
    assert_eq!(protocol_set(&units, "P"), [Guarantee::BoundedSize]);
}

#[test]
fn a_marker_on_a_struct_that_contains_itself_and_gives_nothing_up() {
    // The report: nothing in it is unbounded, and it still overflowed.
    let units = build(
        "@unverified(bounded_size = \"x\")\n@max_depth = 4\nstruct Node {\n    children: Node[max 4]\n}\n\n\
         protocol P {\n    function f(n: Node);\n}\n",
    )
    .unwrap();
    assert!(protocol_set(&units, "P").is_empty());
}

#[test]
fn a_marker_on_the_field_that_closes_the_cycle() {
    let units = build(
        "@max_depth = 4\nstruct Node {\n    @unverified(bounded_size = \"trees\")\n    children: Node[max 4]\n    data: string\n}\n\n\
         @unverified = \"data\"\nprotocol P {\n    function f(n: Node);\n}\n",
    )
    .unwrap();
    assert_eq!(protocol_set(&units, "P"), [Guarantee::BoundedSize]);
}

#[test]
fn a_marker_on_a_cycle_through_two_structs() {
    let schema = "@unverified(bounded_size = \"a graph\")\nstruct A {\n    b: B[max 2]\n    note: string\n}\n\n\
         struct B {\n    a: A[max 2]\n}\n\n\
         protocol P {\n    function f(a: A);\n}\n";
    let units = build(schema).unwrap();
    assert_eq!(protocol_set(&units, "P"), [Guarantee::BoundedSize]);

    // On the field that runs from the one to the other.
    let units = build(
        "@max_depth = 2\nstruct A {\n    @unverified(bounded_size = \"a graph\")\n    b: B[max 2]\n    note: char[max 8]\n}\n\n\
         @max_depth = 2\nstruct B {\n    @unverified(bounded_size = \"and back\")\n    a: A[max 2]\n}\n\n\
         protocol P {\n    function f(a: A);\n}\n",
    )
    .unwrap();
    assert!(protocol_set(&units, "P").is_empty());
}

#[test]
fn a_marked_struct_no_protocol_reaches_is_walked_from_itself() {
    let units = build("@unverified(bounded_size = \"trees\")\nstruct Node {\n    children: Node[max 4]\n    data: string\n}\n").unwrap();
    assert!(units
        .iter()
        .any(|u| matches!(u, FrozenUnit::Struct(unit_items::Struct { name, .. }) if name == "Node")));
}

#[test]
fn a_cycle_the_marker_is_not_on_is_judged_as_it_was() {
    // The marker is on the protocol, outside the cycle: what always worked.
    let units = build(
        "struct Node {\n    children: Node[max 4]\n    data: string\n}\n\n\
         @unverified = \"trees\"\nprotocol P {\n    function f(n: Node);\n}\n",
    )
    .unwrap();
    assert_eq!(protocol_set(&units, "P"), [Guarantee::BoundedSize]);
    // And without any marker, still refused for what it holds.
    let err = build("struct Node {\n    children: Node[max 4]\n    data: string\n}\n\nprotocol P {\n    function f(n: Node);\n}\n")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("has no maximum") || err.contains("can contain itself"),
        "{err}"
    );
}

/// What the language server runs: `check_bounded` on the schema's units, with
/// what another schema holds as a plain yes or no.
#[test]
fn the_language_servers_check_ends_on_a_marked_cycle_too() {
    small_stack(|| {
        let units = build(
            "@unverified(bounded_size = \"trees\")\nstruct Node {\n    children: Node[max 4]\n    data: string\n}\n\n\
             protocol P {\n    function f(n: Node);\n}\n",
        )
        .unwrap();
        let mut judged = units.clone();
        let errors = bounds::check_bounded(&mut judged, &|_| false);
        assert!(errors.is_empty(), "{errors:?}");
        let mut judged = units;
        let bounded = bounds::check_bounded_in(&mut judged, &|_| Foreign::Bounded);
        assert!(bounded.errors.is_empty(), "{:?}", bounded.errors);
    });
}
