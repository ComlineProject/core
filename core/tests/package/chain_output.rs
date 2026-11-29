//! What a build says of a chain (core#314, step 4): the notes of an error and
//! of a warning, the chains `inspect` reports, and `unverified::unseen`.
//!
//! Nothing here changes what a build passes or refuses: the same builds fail
//! as before, with more to say. `chains.rs` holds what the chains are; this
//! holds how they are shown.

use comline_catalog::Scope;
use comline_core::package::build::PackageSources;
use comline_core::schema::ir::frozen::unit::Guarantee;
use comline_core::schema::ir::unverified::chain::{
    text, Chain, ChainCause, Hop, PackageLink, PackageRef, MAX_CHAINS,
};
use comline_core::schema::ir::unverified::Acknowledgement;

const ALLOW: &str = "settings = { annotations = { unverified = { allowed = true } } }\n";

/// `text` without the colour sequences the renderer writes on a terminal.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

// ---- The text of a chain, from chains made by hand ----

fn package(name: &str) -> PackageRef {
    PackageRef::named(name, None)
}

fn hop(package_name: &str, ty: &str, member: Option<&str>) -> Hop {
    Hop {
        package: package(package_name),
        namespace: "api".to_string(),
        ty: ty.to_string(),
        member: member.map(str::to_string),
    }
}

fn ack(scope: Scope, path: &str, reason: &str) -> Acknowledgement {
    Acknowledgement {
        guarantee: Guarantee::BoundedSize,
        scope,
        path: path.to_string(),
        reason: reason.to_string(),
    }
}

fn link(name: &str, asked: bool, origin: bool, acks: Vec<Acknowledgement>) -> PackageLink {
    PackageLink {
        package: package(name),
        asked,
        acknowledged_by: acks,
        origin,
    }
}

/// `c::api::Order.blob → b::api::Upload.data → a::api::Blob`, with `c` asked.
fn example(c_acknowledged: bool, entry: &str) -> Chain {
    let c_acks = if c_acknowledged {
        vec![ack(
            Scope::Field,
            "Order.blob",
            "orders carry uploads as they are",
        )]
    } else {
        vec![]
    };
    Chain {
        guarantee: Guarantee::BoundedSize,
        entries: vec![entry.to_string()],
        hops: vec![
            hop("c", "Order", Some("blob")),
            hop("b", "Upload", Some("data")),
            hop("a", "Blob", None),
        ],
        cause: ChainCause::Unbounded {
            ty: "u8[]".to_string(),
        },
        links: vec![
            link("c", true, false, c_acks),
            link(
                "b",
                false,
                false,
                vec![ack(
                    Scope::Field,
                    "Upload.data",
                    "uploads pass through whatever a gives us",
                )],
            ),
            link(
                "a",
                false,
                true,
                vec![ack(
                    Scope::Type,
                    "Blob",
                    "legacy gateway, sized by the gateway",
                )],
            ),
        ],
    }
}

#[test]
fn one_chain_is_a_line_for_each_hop_with_each_packages_state() {
    let chain = example(false, "Orders.send(o)");
    assert_eq!(
        text::note("Orders", "bounded_size", &[&chain], ""),
        [
            "`Orders` gives up `bounded_size` through 1 chain, from `Orders.send(o)`:",
            "    c::api::Order.blob    `c`: NOT acknowledged",
            "  → b::api::Upload.data   `b`: not asked; marker on field `data` of `Upload`: \
             \"uploads pass through whatever a gives us\"",
            "  → a::api::Blob          `a` (origin): `u8[]` has no maximum; type `Blob`: \
             \"legacy gateway, sized by the gateway\"",
        ]
    );
}

#[test]
fn an_acknowledged_package_says_by_what() {
    let chain = example(true, "Orders.send(o)");
    let lines = text::note("Orders", "bounded_size", &[&chain], "");
    assert_eq!(
        lines[1],
        "    c::api::Order.blob    `c`: acknowledged by field `blob` of `Order`: \
         \"orders carry uploads as they are\""
    );
}

#[test]
fn several_chains_are_numbered_and_the_unacknowledged_are_counted() {
    let first = example(false, "Orders.send(o)");
    let second = example(true, "Orders.send(p)");
    let lines = text::note("Orders", "bounded_size", &[&first, &second], "");
    assert_eq!(
        lines[0],
        "`Orders` gives up `bounded_size` through 2 chains, 1 not acknowledged in `c`:"
    );
    assert_eq!(lines[1], "  1. from `Orders.send(o)`");
    assert_eq!(lines[2], "     c::api::Order.blob    `c`: NOT acknowledged");
    assert_eq!(
        lines[3],
        "   → b::api::Upload.data   `b`: not asked; marker on field `data` of `Upload`: \
         \"uploads pass through whatever a gives us\""
    );
    assert_eq!(lines[5], "  2. from `Orders.send(p)`");
    assert_eq!(lines.len(), 9);
}

#[test]
fn a_package_that_is_asked_and_has_nothing_to_say_is_the_only_one_not_acknowledged() {
    let all = example(true, "Orders.send(o)");
    let lines = text::note("Orders", "bounded_size", &[&all, &all], "");
    assert_eq!(
        lines[0],
        "`Orders` gives up `bounded_size` through 2 chains, all acknowledged in `c`:"
    );
}

#[test]
fn text_shows_eight_chains_and_counts_the_rest() {
    let chain = example(false, "Orders.send(o)");
    let chains: Vec<&Chain> = (0..11).map(|_| &chain).collect();
    let lines = text::note("Orders", "bounded_size", &chains, "");
    assert_eq!(lines.last().unwrap(), "  and 3 more");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("  1.") || line.starts_with("  8."))
            .count(),
        2
    );
    assert!(!lines.iter().any(|line| line.starts_with("  9.")));
}

#[test]
fn two_packages_of_one_name_are_told_apart_by_their_id() {
    let mut chain = example(false, "Orders.send(o)");
    chain.hops[1].package = PackageRef::named("x", Some("0123456789abcdef".to_string()));
    chain.hops[2].package = PackageRef::named("x", Some("fedcba9876543210".to_string()));
    chain.links[1].package = chain.hops[1].package.clone();
    chain.links[2].package = chain.hops[2].package.clone();
    assert_eq!(
        text::hops(&chain, ""),
        [
            "c::api::Order.blob",
            "x#01234567::api::Upload.data",
            "x#fedcba98::api::Blob"
        ]
    );
}

#[test]
fn a_cause_in_the_protocols_own_function_is_one_line() {
    let chain = Chain {
        guarantee: Guarantee::BoundedSize,
        entries: vec!["Orders.send(note)".to_string()],
        hops: vec![],
        cause: ChainCause::Unbounded {
            ty: "string".to_string(),
        },
        links: vec![link("app", true, true, vec![])],
    };
    assert_eq!(
        text::note("Orders", "bounded_size", &[&chain], ""),
        [
            "`Orders` gives up `bounded_size` through 1 chain, from `Orders.send(note)`:",
            "    `app` (origin): `string` has no maximum; NOT acknowledged",
        ]
    );
}

// ---- What a build says ----

fn config(extra: &str) -> String {
    format!("congregation app\nspecification_version = 1\n{ALLOW}{extra}")
}

/// The error a build that is refused says, as plain text.
fn refused(sources: PackageSources) -> String {
    match sources.compile() {
        Ok(_) => panic!("the build should have been refused"),
        Err(error) => plain(&format!("{error:?}")),
    }
}

#[test]
fn a_chain_through_one_package_is_shown_hop_by_hop_in_the_one_refused() {
    let schema = "struct Leaf {\n    note: string\n}\n\n\
         struct Left {\n    leaf: Leaf\n}\n\n\
         struct Right {\n    leaf: Leaf\n}\n\n\
         struct Order {\n    left: Left\n    right: Right\n}\n\n\
         protocol Orders {\n    function send(o: Order);\n}\n";
    let error = refused(
        PackageSources::new()
            .config(config(""))
            .schema(["api"], schema),
    );
    assert!(error.contains("`string` has no maximum"), "{error}");
    // What the report says from the help on, as it is written.
    let block = "Help: write `char[max N]`, or set `bounds.string.max` in settings; or give up bounded size with `@unverified = \"…\"` on `Orders`, or `@unverified(bounded_size = \"…\")` on field `note` of `Leaf`\n\
         \x20  │ \n\
         \x20  │ Note: `Orders` gives up `bounded_size` through 2 chains, 2 not acknowledged in `app`:\n\
         \x20  │   1. from `Orders.send(o)`\n\
         \x20  │      app::api::Order.left\n\
         \x20  │    → app::api::Left.leaf\n\
         \x20  │    → app::api::Leaf.note     `app` (origin): `string` has no maximum; NOT acknowledged\n\
         \x20  │   2. from `Orders.send(o)`\n\
         \x20  │      app::api::Order.right\n\
         \x20  │    → app::api::Right.leaf\n\
         \x20  │    → app::api::Leaf.note     `app` (origin): `string` has no maximum; NOT acknowledged\n\
         ───╯";
    assert!(error.contains(block), "{error}");
    // Two paths to the one cause: two chains, numbered.
    assert!(
        error.contains(
            "`Orders` gives up `bounded_size` through 2 chains, 2 not acknowledged in `app`:"
        ),
        "{error}"
    );
    assert!(error.contains("1. from `Orders.send(o)`"), "{error}");
    assert!(error.contains("2. from `Orders.send(o)`"), "{error}");
    assert!(error.contains("app::api::Order.left"), "{error}");
    assert!(error.contains("→ app::api::Left.leaf"), "{error}");
    assert!(error.contains("app::api::Order.right"), "{error}");
    assert!(error.contains("→ app::api::Right.leaf"), "{error}");
    assert!(
        error.contains("`app` (origin): `string` has no maximum; NOT acknowledged"),
        "{error}"
    );
}

#[test]
fn a_chain_two_arguments_share_is_shown_from_the_refused_one_alone() {
    // `a` is marked and `b` isn't: the chain is one, with two entries, and the
    // marker on `a`'s path isn't on `b`'s.
    let schema = "protocol P {\n    function f(@unverified(bounded_size = \"legacy blob\") a: string, b: string);\n}\n";
    let error = refused(
        PackageSources::new()
            .config(config(""))
            .schema(["api"], schema),
    );
    assert!(
        error.contains("`P` gives up `bounded_size` through 1 chain, from `P.f(b)`:"),
        "{error}"
    );
    assert!(
        error.contains("`app` (origin): `string` has no maximum; NOT acknowledged"),
        "{error}"
    );
    assert!(!error.contains("acknowledged by"), "{error}");
}

#[test]
fn text_shows_at_most_eight_chains_of_a_diamond_of_many() {
    // Nine levels of two fields: 512 paths to the string at the bottom, of
    // which core keeps `MAX_CHAINS`.
    let mut schema = String::new();
    for level in 0..9 {
        schema.push_str(&format!(
            "struct L{level} {{\n    a: L{next}\n    b: L{next}\n}}\n\n",
            next = level + 1
        ));
    }
    schema.push_str("struct L9 {\n    data: string\n}\n\n");
    schema.push_str("protocol Orders {\n    function send(o: L0);\n}\n");
    let error = refused(
        PackageSources::new()
            .config(config(""))
            .schema(["api"], &schema),
    );
    assert!(
        error.contains(&format!("through {MAX_CHAINS} chains")),
        "{error}"
    );
    assert!(
        error.contains(&format!("and {} more", MAX_CHAINS - text::MAX_SHOWN)),
        "{error}"
    );
    assert!(error.contains("  8. from"), "{error}");
    assert!(!error.contains("  9. from"), "{error}");
}

#[cfg(feature = "deps")]
mod across {
    use super::super::chains::across::{built, package};
    use super::*;
    use comline_core::inspect;
    use comline_core::package::build::compile_package;

    const A: &str =
        "@unverified(bounded_size = \"legacy gateway, sized by the gateway\")\ntype Blob = u8[]\n";
    const B: &str = "use a::api::Blob\n\nstruct Upload {\n    @unverified(bounded_size = \"uploads pass through whatever a gives us\")\n    data: Blob\n}\n";
    const DEP_A: &str = "dependencies = {\n    a = { path = \"../a\" }\n}\n";
    const DEP_B: &str = "dependencies = {\n    b = { path = \"../b\" }\n}\n";

    /// `c` whose `Orders` reaches `a`'s value through `b`, with no marker.
    const C_UNMARKED: &str = "use b::api::Upload\n\nstruct Order {\n    blob: Upload\n}\n\n\
         protocol Orders {\n    function send(o: Order);\n}\n";
    /// And with one on the field.
    const C_MARKED: &str = "use b::api::Upload\n\nstruct Order {\n    @unverified(bounded_size = \"orders carry uploads as they are\")\n    blob: Upload\n}\n\n\
         protocol Orders {\n    function send(o: Order);\n}\n";

    fn three(c: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        package(&tmp.path().join("a"), "a", "", A, &[]);
        package(&tmp.path().join("b"), "b", DEP_A, B, &[]);
        package(&tmp.path().join("c"), "c", DEP_B, c, &[]);
        tmp
    }

    #[test]
    fn the_error_names_the_package_says_where_to_acknowledge_it_and_shows_the_chain() {
        let tmp = three(C_UNMARKED);
        let error = match compile_package(&tmp.path().join("c")) {
            Ok(_) => panic!("the build should have been refused"),
            Err(error) => plain(&format!("{error:?}")),
        };
        // The message keeps its prefix, and says which package the type is in.
        assert!(
            error.contains(
                "struct `Order`, field `blob`: `Upload` holds a value without a maximum, in `b` \
                 (reached through `Orders.send(o) -> Order.blob`)"
            ),
            "{error}"
        );
        // Where to acknowledge it in this package, and that the others' don't count.
        assert!(
            error.contains(
                "Help: acknowledge it in `c`: `@unverified(bounded_size = \"…\")` on field `blob` of `Order`, \
                 or `@unverified = \"…\"` on `Orders`. The markers in `b` and `a` don't count here: \
                 each package on the chain acknowledges for itself"
            ),
            "{error}"
        );
        let block = "Help: acknowledge it in `c`: `@unverified(bounded_size = \"…\")` on field `blob` of `Order`, or `@unverified = \"…\"` on `Orders`. The markers in `b` and `a` don't count here: each package on the chain acknowledges for itself\n\
             \x20  │ \n\
             \x20  │ Note: `Orders` gives up `bounded_size` through 1 chain, from `Orders.send(o)`:\n\
             \x20  │     c::api::Order.blob    `c`: NOT acknowledged\n\
             \x20  │   → b::api::Upload.data   `b`: not asked; marker on field `data` of `Upload`: \"uploads pass through whatever a gives us\"\n\
             \x20  │   → a::api::Blob          `a` (origin): `u8[]` has no maximum; type `Blob`: \"legacy gateway, sized by the gateway\"\n\
             ───╯";
        assert!(error.contains(block), "{error}");
        // The chain, one line for each hop.
        assert!(
            error.contains(
                "Note: `Orders` gives up `bounded_size` through 1 chain, from `Orders.send(o)`:"
            ),
            "{error}"
        );
        assert!(
            error.contains("c::api::Order.blob    `c`: NOT acknowledged"),
            "{error}"
        );
        assert!(
            error.contains(
                "→ b::api::Upload.data   `b`: not asked; marker on field `data` of `Upload`: \
                 \"uploads pass through whatever a gives us\""
            ),
            "{error}"
        );
        assert!(
            error.contains(
                "→ a::api::Blob          `a` (origin): `u8[]` has no maximum; type `Blob`: \
                 \"legacy gateway, sized by the gateway\""
            ),
            "{error}"
        );
    }

    #[test]
    fn a_passing_build_s_warning_says_the_cause_and_shows_the_chain() {
        let tmp = three(C_MARKED);
        let context = built(tmp.path(), "c");
        let warnings = context.warnings();
        let warning = warnings
            .iter()
            .find(|w| w.code.id == "unverified::bounded-size")
            .unwrap_or_else(|| panic!("{warnings:?}"));
        assert!(
            warning
                .message
                .contains("`u8[]` has no maximum in `a`, through 1 chain"),
            "{}",
            warning.message
        );
        assert_eq!(
            warning.notes,
            [
                "`Orders` gives up `bounded_size` through 1 chain, from `Orders.send(o)`:",
                "    c::api::Order.blob    `c`: acknowledged by field `blob` of `Order`: \
                 \"orders carry uploads as they are\"",
                "  → b::api::Upload.data   `b`: not asked; marker on field `data` of `Upload`: \
                 \"uploads pass through whatever a gives us\"",
                "  → a::api::Blob          `a` (origin): `u8[]` has no maximum; type `Blob`: \
                 \"legacy gateway, sized by the gateway\"",
            ]
        );
    }

    #[test]
    fn inspect_reports_each_chain_of_a_given_up_guarantee() {
        let tmp = three(C_MARKED);
        let context = built(tmp.path(), "c");
        let summary = inspect::protocol(&context, "api", "Orders").expect("the protocol");
        let row = summary
            .guarantees
            .iter()
            .find(|row| row.guarantee == Guarantee::BoundedSize)
            .unwrap();
        let chains = row.chains.as_ref().expect("computed by this build");
        let [chain] = &chains[..] else {
            panic!("{chains:?}")
        };
        assert_eq!(chain.from, ["Orders.send(o)"]);
        assert_eq!(
            chain.hops,
            ["c::api::Order.blob", "b::api::Upload.data", "a::api::Blob"]
        );
        assert_eq!(chain.cause.kind, "unbounded");
        assert_eq!(chain.cause.ty.as_deref(), Some("u8[]"));
        let asked: Vec<(&str, bool, bool)> = chain
            .packages
            .iter()
            .map(|p| (p.package.as_str(), p.asked, p.origin))
            .collect();
        assert_eq!(
            asked,
            [("c", true, false), ("b", false, false), ("a", false, true)]
        );
        let [marker] = &chain.packages[0].acknowledged_by[..] else {
            panic!("{:?}", chain.packages[0])
        };
        assert_eq!(
            (marker.scope.as_str(), marker.path.as_str()),
            ("field", "Order.blob")
        );

        // A guarantee held has none, and says so by leaving the key out.
        let held = summary
            .guarantees
            .iter()
            .find(|row| row.guarantee == Guarantee::SchemaAgreement)
            .unwrap();
        assert!(held.chains.is_none());
        let json = serde_json::to_value(held).unwrap();
        assert!(json.get("chains").is_none(), "{json}");
        let json = serde_json::to_value(row).unwrap();
        assert_eq!(json["chains"][0]["cause"]["type"], "u8[]");
        assert_eq!(json["chains"][0]["packages"][2]["origin"], true);
        assert!(
            json["chains"][0]["packages"][0].get("origin").is_none(),
            "{json}"
        );
    }
}
