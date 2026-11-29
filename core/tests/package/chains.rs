//! Guarantee chains (core#314, part of core#222): for each guarantee a
//! protocol gives up, the path to each of its causes, package by package,
//! computed by each build and never stored.
//!
//! This is the data only. What a build passes or refuses is the same as
//! before (`unverified.rs`, `unverified_inner.rs` and the specification's
//! cases hold that); these tests say what the chains are.

use comline_catalog::Scope;
use comline_core::package::build::PackageSources;
use comline_core::package::config::ir::context::ProjectContext;
use comline_core::schema::ir::compiler::bounds::{self, Foreign, Strict, Tails};
use comline_core::schema::ir::frozen::unit::{FrozenUnit, Guarantee};
use comline_core::schema::ir::unverified::chain::{
    Chain, ChainCause, Chains, PackageRef, MAX_CHAINS,
};

const ALLOW: &str = "settings = { annotations = { unverified = { allowed = true } } }\n";

fn app_config(extra: &str) -> String {
    format!("congregation app\nspecification_version = 1\n{ALLOW}{extra}")
}

fn api(context: &ProjectContext, protocol: &str) -> Option<Chains> {
    context.protocol_chains(&["api".to_string()], protocol)
}

fn paths(chains: &Chains, guarantee: Guarantee) -> Vec<String> {
    chains.of(guarantee).map(Chain::path).collect()
}

/// `(scope, path, reason)` of each marker that acknowledges a package's link.
fn acks(chain: &Chain, package: &str) -> Vec<(Scope, String, String)> {
    chain
        .links
        .iter()
        .find(|link| link.package.name == package)
        .unwrap_or_else(|| panic!("no link for `{package}` in {:?}", chain.links))
        .acknowledged_by
        .iter()
        .map(|a| (a.scope, a.path.clone(), a.reason.clone()))
        .collect()
}

/// Whether the package's link on the chain says it was asked.
fn asked(chain: &Chain, package: &str) -> bool {
    chain
        .links
        .iter()
        .find(|link| link.package.name == package)
        .unwrap()
        .asked
}

// ---- Within one package ----

fn compile(schemas: &[(&str, &str)]) -> ProjectContext {
    let mut sources = PackageSources::new().config(app_config(""));
    for (name, schema) in schemas {
        sources = sources.schema([*name], *schema);
    }
    sources.compile().unwrap()
}

#[test]
fn nothing_given_up_has_no_chains() {
    let context = compile(&[(
        "api",
        "protocol Orders {\n    function send(s: char[max 8]);\n}\n",
    )]);
    assert_eq!(api(&context, "Orders"), None);
}

#[test]
fn a_value_in_an_argument_is_a_chain_of_no_hops_from_its_entry() {
    let context = compile(&[(
        "api",
        "@unverified = \"free text\"\nprotocol Orders {\n    function send(note: string);\n}\n",
    )]);
    let chains = api(&context, "Orders").unwrap();
    assert!(!chains.truncated);
    let [chain] = &chains.chains[..] else {
        panic!("{chains:?}")
    };
    assert_eq!(chain.guarantee, Guarantee::BoundedSize);
    assert!(chain.hops.is_empty());
    assert_eq!(chain.entries, ["Orders.send(note)"]);
    assert!(
        matches!(&chain.cause, ChainCause::Unbounded { ty } if ty.contains("string") || ty.contains("char")),
        "{:?}",
        chain.cause
    );
    // The package is the origin, and says why.
    let [link] = &chain.links[..] else {
        panic!("{:?}", chain.links)
    };
    assert_eq!(link.package.name, "app");
    assert!(link.origin);
    assert_eq!(chain.origin_reason(), Some("free text"));
    assert_eq!(
        acks(chain, "app"),
        [(
            Scope::Protocol,
            "Orders".to_string(),
            "free text".to_string()
        )]
    );
}

#[test]
fn hops_are_named_by_package_namespace_type_and_member() {
    let context = compile(&[(
        "api",
        "struct Order {\n    note: string\n}\n\n\
         @unverified = \"orders carry free text\"\nprotocol Orders {\n    function send(o: Order);\n}\n",
    )]);
    let chains = api(&context, "Orders").unwrap();
    assert_eq!(
        paths(&chains, Guarantee::BoundedSize),
        ["app::api::Order.note"]
    );
    assert_eq!(chains.chains[0].entries, ["Orders.send(o)"]);
}

#[test]
fn two_arguments_reaching_a_type_are_one_chain_with_two_entries() {
    let context = compile(&[(
        "api",
        "struct Order {\n    note: string\n}\n\n\
         @unverified = \"orders carry free text\"\nprotocol Orders {\n    function send(a: Order, b: Order);\n}\n",
    )]);
    let chains = api(&context, "Orders").unwrap();
    let [chain] = &chains.chains[..] else {
        panic!("{chains:?}")
    };
    assert_eq!(chain.entries, ["Orders.send(a)", "Orders.send(b)"]);
}

#[test]
fn a_diamond_is_a_chain_for_each_path() {
    let schema = "struct Leaf {\n    note: string\n}\n\n\
         struct Left {\n    leaf: Leaf\n}\n\n\
         struct Right {\n    leaf: Leaf\n}\n\n\
         struct Order {\n    left: Left\n    right: Right\n}\n\n\
         @unverified = \"free text\"\nprotocol Orders {\n    function send(o: Order);\n}\n";
    let chains = api(&compile(&[("api", schema)]), "Orders").unwrap();
    assert_eq!(
        paths(&chains, Guarantee::BoundedSize),
        [
            "app::api::Order.left → app::api::Left.leaf → app::api::Leaf.note",
            "app::api::Order.right → app::api::Right.leaf → app::api::Leaf.note",
        ]
    );
}

#[test]
fn the_innermost_marker_on_each_path_is_the_one_it_is_credited_to() {
    let schema = "struct Order {\n    @unverified(bounded_size = \"the note is free text\")\n    note: string\n    memo: string\n}\n\n\
         @unverified = \"orders\"\nprotocol Orders {\n    function send(o: Order);\n}\n";
    let chains = api(&compile(&[("api", schema)]), "Orders").unwrap();
    let by_path = |path: &str| chains.chains.iter().find(|c| c.path() == path).unwrap();
    assert_eq!(
        acks(by_path("app::api::Order.note"), "app"),
        [(
            Scope::Field,
            "Order.note".to_string(),
            "the note is free text".to_string()
        )]
    );
    assert_eq!(
        acks(by_path("app::api::Order.memo"), "app"),
        [(Scope::Protocol, "Orders".to_string(), "orders".to_string())]
    );
}

#[test]
fn a_cycle_is_followed_once() {
    let schema = "struct Node {\n    note: string\n    children: Node[max 4]\n}\n\n\
         @unverified = \"trees\"\nprotocol Orders {\n    function send(n: Node);\n}\n";
    let chains = api(&compile(&[("api", schema)]), "Orders").unwrap();
    let paths = paths(&chains, Guarantee::BoundedSize);
    assert!(
        paths.contains(&"app::api::Node.note".to_string()),
        "{paths:?}"
    );
    assert!(
        paths.iter().any(|p| p == "app::api::Node"),
        "the depth: {paths:?}"
    );
    assert_eq!(paths.len(), 2, "{paths:?}");
}

#[test]
fn a_type_another_schema_of_the_package_declares_continues_the_chain() {
    let models = "@unverified(bounded_size = \"models are free text\")\nstruct Blob {\n    data: string\n}\n";
    let api_schema = "use package::models::Blob\n\n\
         @unverified = \"orders carry blobs\"\nprotocol Orders {\n    function send(b: Blob);\n}\n";
    let chains = api(
        &compile(&[("api", api_schema), ("models", models)]),
        "Orders",
    )
    .unwrap();
    let [chain] = &chains.chains[..] else {
        panic!("{chains:?}")
    };
    assert_eq!(chain.path(), "app::models::Blob.data");
    // One package, one link: the marker in the other schema is on the path.
    let [link] = &chain.links[..] else {
        panic!("{:?}", chain.links)
    };
    assert!(link.origin);
    assert_eq!(chain.origin_reason(), Some("models are free text"));
}

#[test]
fn a_protocol_with_more_chains_than_are_kept_is_refused_in_its_own_package() {
    // Nine levels of two fields each: 2^9 paths to the string at the bottom,
    // of which core keeps `MAX_CHAINS`, and a consumer could not accept one by
    // one (core#317). The protocol is marked, so nothing else is wrong.
    let mut schema = String::new();
    for level in 0..9 {
        schema.push_str(&format!(
            "struct L{level} {{\n    a: L{next}\n    b: L{next}\n}}\n\n",
            next = level + 1
        ));
    }
    schema.push_str("struct L9 {\n    data: string\n}\n\n");
    schema.push_str("@unverified = \"deep\"\nprotocol Orders {\n    function send(o: L0);\n}\n");
    let error = PackageSources::new()
        .config(app_config(""))
        .schema(["api"], &schema)
        .compile()
        .map(|_| ())
        .unwrap_err();
    let error = format!("{error:?}");
    assert!(error.contains("unverified::too-many-chains"), "{error}");
    assert!(
        error.contains("protocol `Orders` has more than 256 chains"),
        "{error}"
    );
    // What to do about it: a marker removes no chain, so it isn't asked for.
    assert!(
        error.contains("bound the shared type or the field"),
        "{error}"
    );
    assert!(!error.contains("narrower marker"), "{error}");
}

#[test]
fn exactly_as_many_chains_as_a_consumer_can_accept_is_allowed() {
    // 256 fields, each a string without a maximum: 256 chains of one hop.
    let fields: String = (0..MAX_CHAINS)
        .map(|n| format!("    f{n}: string\n"))
        .collect();
    let schema = format!(
        "struct Wide {{\n{fields}}}\n\n@unverified = \"wide\"\nprotocol Orders {{\n    function send(w: Wide);\n}}\n"
    );
    let chains = api(&compile(&[("api", &schema)]), "Orders").unwrap();
    assert_eq!(chains.chains.len(), MAX_CHAINS);
    assert!(!chains.truncated);
}

// ---- Package settings and encodings ----

#[test]
fn a_package_setting_is_a_chain_of_no_hops_acknowledged_at_package_scope() {
    let config = format!(
        "congregation app\nspecification_version = 1\n{ALLOW}handshake = \"none\"\n\
         unverified = {{ schema_agreement = \"pinned by contract\" encoding_agreement = \"pinned by contract\" }}\n"
    );
    let context = PackageSources::new()
        .config(config)
        .schema(
            ["api"],
            "protocol Orders {\n    function send(s: char[max 8]);\n}\n",
        )
        .compile()
        .unwrap();
    let chains = api(&context, "Orders").unwrap();
    for guarantee in [Guarantee::SchemaAgreement, Guarantee::EncodingAgreement] {
        let [chain] = &chains.of(guarantee).collect::<Vec<_>>()[..] else {
            panic!("{chains:?}")
        };
        assert!(chain.hops.is_empty());
        assert_eq!(
            chain.cause,
            ChainCause::PackageSetting {
                key: "handshake".into(),
                value: "none".into()
            }
        );
        assert_eq!(
            acks(chain, "app"),
            [(
                Scope::Package,
                String::new(),
                "pinned by contract".to_string()
            )]
        );
    }
    assert_eq!(chains.of(Guarantee::BoundedSize).count(), 0);
}

#[test]
fn a_protocols_own_setting_is_its_own_cause() {
    let schema = "@handshake = \"none\"\n@unverified = \"no handshake\"\nprotocol Orders {\n    function send(s: char[max 8]);\n}\n";
    let chains = api(&compile(&[("api", schema)]), "Orders").unwrap();
    let [chain, ..] = &chains.chains[..] else {
        panic!("{chains:?}")
    };
    assert_eq!(
        chain.cause,
        ChainCause::ProtocolSetting {
            annotation: "@handshake".into(),
            value: "none".into()
        }
    );
    assert_eq!(acks(chain, "app").len(), 1);
}

// ---- Across packages ----

#[cfg(feature = "deps")]
pub(crate) mod across {
    use std::path::Path;

    use super::*;
    use comline_core::encodings::EncodingKind;
    use comline_core::package::build::compile_package;

    pub fn package(dir: &Path, name: &str, extra: &str, schema: &str, files: &[(&str, &str)]) {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("config.idp"),
            format!(
                "congregation {name}\nid = \"{}\"\nspecification_version = 1\n{ALLOW}{extra}",
                id_of(name)
            ),
        )
        .unwrap();
        std::fs::write(dir.join("src/api.ids"), schema).unwrap();
        for (path, contents) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
    }

    /// A package `id`: 32 hex digits, a different one for each name.
    fn id_of(name: &str) -> String {
        let n = name.bytes().fold(0u128, |n, b| n * 257 + u128::from(b));
        format!("{:032x}", 0xc0ffee_0000_0000_0000_u128 + n)
    }

    pub fn built(root: &Path, name: &str) -> ProjectContext {
        compile_package(&root.join(name)).unwrap_or_else(|e| panic!("{e:?}"))
    }

    const A: &str =
        "@unverified(bounded_size = \"legacy gateway, sized by the gateway\")\ntype Blob = u8[]\n";
    const B: &str = "use a::api::Blob\n\nstruct Upload {\n    @unverified(bounded_size = \"uploads pass through whatever a gives us\")\n    data: Blob\n}\n";
    const C: &str = "use b::api::Upload\n\nstruct Order {\n    @unverified(bounded_size = \"orders carry uploads as they are\")\n    blob: Upload\n}\n\nprotocol Orders {\n    function send(o: Order);\n}\n";
    const DEP_A: &str = "dependencies = {\n    a = { path = \"../a\" }\n}\n";
    const DEP_B: &str = "dependencies = {\n    b = { path = \"../b\" }\n}\n";

    #[test]
    fn a_chain_names_each_package_and_the_marker_that_acknowledged_it_in_each() {
        let tmp = tempfile::tempdir().unwrap();
        package(&tmp.path().join("a"), "a", "", A, &[]);
        package(&tmp.path().join("b"), "b", DEP_A, B, &[]);
        package(&tmp.path().join("c"), "c", DEP_B, C, &[]);
        let context = built(tmp.path(), "c");

        let chains = api(&context, "Orders").unwrap();
        let [chain] = &chains.chains[..] else {
            panic!("{chains:?}")
        };
        assert_eq!(
            chain.path(),
            "c::api::Order.blob → b::api::Upload.data → a::api::Blob"
        );
        assert_eq!(chain.entries, ["Orders.send(o)"]);
        assert!(
            matches!(&chain.cause, ChainCause::Unbounded { ty } if ty.contains("u8")),
            "{:?}",
            chain.cause
        );

        // Each package acknowledged it once, in its own marker.
        assert_eq!(
            acks(chain, "c"),
            [(
                Scope::Field,
                "Order.blob".to_string(),
                "orders carry uploads as they are".to_string()
            )]
        );
        assert_eq!(
            acks(chain, "b"),
            [(
                Scope::Field,
                "Upload.data".to_string(),
                "uploads pass through whatever a gives us".to_string()
            )]
        );
        assert_eq!(
            acks(chain, "a"),
            [(
                Scope::Type,
                "Blob".to_string(),
                "legacy gateway, sized by the gateway".to_string()
            )]
        );
        assert!(chain.acknowledged());

        // Only `c`, whose protocol reaches it, is asked: `b` and `a` hold types
        // and no protocol, and their link says so, with the marker they have.
        assert_eq!(
            [asked(chain, "c"), asked(chain, "b"), asked(chain, "a")],
            [true, false, false]
        );

        // The origin's reason travels with it; only the origin is the origin.
        let origins: Vec<&str> = chain
            .links
            .iter()
            .filter(|l| l.origin)
            .map(|l| l.package.name.as_str())
            .collect();
        assert_eq!(origins, ["a"]);
        assert_eq!(
            chain.origin_reason(),
            Some("legacy gateway, sized by the gateway")
        );
        // The packages carry their `id`.
        let ids: Vec<Option<String>> = chain
            .links
            .iter()
            .map(|link| link.package.id.clone())
            .collect();
        assert_eq!(ids, [Some(id_of("c")), Some(id_of("b")), Some(id_of("a"))]);
    }

    #[test]
    fn a_package_may_acknowledge_through_a_protocol_of_its_own_that_reaches_the_type() {
        let tmp = tempfile::tempdir().unwrap();
        package(&tmp.path().join("a"), "a", "", A, &[]);
        // `b` marks no field: its protocol, which reaches `Upload`, says why.
        let b = "use a::api::Blob\n\nstruct Upload {\n    data: Blob\n}\n\n\
                 @unverified = \"b's uploader hands the blob on\"\nprotocol Uploader {\n    function put(u: Upload);\n}\n";
        package(&tmp.path().join("b"), "b", DEP_A, b, &[]);
        let c = "use b::api::Upload\n\nstruct Order {\n    @unverified(bounded_size = \"orders carry uploads as they are\")\n    blob: Upload\n}\n\n\
                 protocol Orders {\n    function send(o: Order);\n}\n";
        let deps = "dependencies = {\n    b = { path = \"../b\" accept_unverified = { Uploader = [\"bounded_size\"] } }\n}\n";
        package(&tmp.path().join("c"), "c", deps, c, &[]);
        let context = built(tmp.path(), "c");

        let chains = api(&context, "Orders").unwrap();
        let [chain] = &chains.chains[..] else {
            panic!("{chains:?}")
        };
        assert_eq!(
            chain.path(),
            "c::api::Order.blob → b::api::Upload.data → a::api::Blob"
        );
        // `b` is asked, because a protocol of its own reaches the cause.
        assert!(asked(chain, "b"));
        // `b`'s acknowledgement is its protocol's marker, which isn't on `c`'s path.
        assert_eq!(
            acks(chain, "b"),
            [(
                Scope::Protocol,
                "Uploader".to_string(),
                "b's uploader hands the blob on".to_string()
            )]
        );
        // And `b`'s own protocol has its own chain, which `c` doesn't see here.
        let own = context
            .protocol_chains(&["b".to_string(), "api".to_string()], "Uploader")
            .unwrap();
        assert_eq!(own.chains[0].path(), "b::api::Upload.data → a::api::Blob");
    }

    #[test]
    fn two_causes_are_two_chains_each_with_its_own_origin() {
        let tmp = tempfile::tempdir().unwrap();
        let a = format!(
            "{A}\n@unverified(bounded_size = \"free text from the old CRM\")\ntype Note = string\n"
        );
        package(&tmp.path().join("a"), "a", "", &a, &[]);
        let b = format!(
            "use a::api::Blob\nuse a::api::Note\n\n{}\nstruct Memo {{\n    @unverified(bounded_size = \"memos are a's notes\")\n    text: Note\n}}\n",
            B.trim_start_matches("use a::api::Blob\n\n")
        );
        package(&tmp.path().join("b"), "b", DEP_A, &b, &[]);
        let c = "use b::api::Memo\nuse b::api::Upload\n\nstruct Order {\n    blob: Upload\n    memo: Memo\n}\n\n\
                 @unverified = \"orders carry both\"\nprotocol Orders {\n    function send(o: Order);\n}\n";
        package(&tmp.path().join("c"), "c", DEP_B, c, &[]);
        let context = built(tmp.path(), "c");

        let chains = api(&context, "Orders").unwrap();
        assert_eq!(
            paths(&chains, Guarantee::BoundedSize),
            [
                "c::api::Order.blob → b::api::Upload.data → a::api::Blob",
                "c::api::Order.memo → b::api::Memo.text → a::api::Note",
            ]
        );
        let reasons: Vec<Option<&str>> = chains.chains.iter().map(Chain::origin_reason).collect();
        assert_eq!(
            reasons,
            [
                Some("legacy gateway, sized by the gateway"),
                Some("free text from the old CRM")
            ]
        );
        // `c`'s one protocol marker acknowledges both.
        for chain in &chains.chains {
            assert_eq!(
                acks(chain, "c"),
                [(
                    Scope::Protocol,
                    "Orders".to_string(),
                    "orders carry both".to_string()
                )]
            );
        }
    }

    #[test]
    fn an_encoding_declared_in_a_dependency_names_where() {
        let tmp = tempfile::tempdir().unwrap();
        let cbor = "encodings = {\n    \"com.acme.cbor@1\" = { kind = \"format\" profile = \"cbor.json\" }\n}\n";
        let profile = r#"{
  "name": "com.acme.cbor@1",
  "kind": "format",
  "facts": {
    "struct_fields": { "value": "by_name", "proven_by": [] },
    "unknown_field": { "value": "ignored", "proven_by": [] },
    "missing_optional": { "value": "absent", "proven_by": [] },
    "enum_variants": { "value": "by_name", "proven_by": [] },
    "unknown_variant": { "value": "rejected", "proven_by": [] },
    "integer_width": { "value": "by_value", "proven_by": [] },
    "output": { "value": "bytes", "proven_by": [] }
  }
}"#;
        package(
            &tmp.path().join("acme"),
            "acme",
            cbor,
            "struct S {\n    a: u32\n}\n",
            &[("cbor.json", profile)],
        );
        let app = "@unverified = \"cbor has no vectors yet\"\nprotocol Orders {\n    function send(a: u32);\n}\n";
        let config = "dependencies = {\n    acme = { path = \"../acme\"  }\n}\nwire = { format = \"com.acme.cbor@1\" }\n";
        package(&tmp.path().join("app"), "app", config, app, &[]);
        let context = built(tmp.path(), "app");

        let chains = api(&context, "Orders").unwrap();
        let [chain] = &chains.chains[..] else {
            panic!("{chains:?}")
        };
        assert_eq!(chain.guarantee, Guarantee::EncodingConformance);
        assert!(chain.hops.is_empty());
        let ChainCause::Encoding {
            kind,
            name,
            declared_in,
        } = &chain.cause
        else {
            panic!("{:?}", chain.cause)
        };
        assert_eq!(
            (*kind, name.as_str()),
            (EncodingKind::Format, "com.acme.cbor@1")
        );
        assert_eq!(declared_in.as_ref().map(|p| p.name.as_str()), Some("acme"));
        assert_eq!(acks(chain, "app").len(), 1);
    }
}

// ---- What a build can't see ----

#[test]
fn a_part_of_a_chain_the_build_cant_see_is_a_cause_that_counts_as_given_up() {
    let models = "struct Blob {\n    data: string\n}\n\n\
         @unverified = \"the uploader streams whatever it's given\"\nprotocol Upload {\n    function put(b: Blob);\n}\n";
    let api_schema = "use package::models::Blob\n\n\
         @unverified = \"orders carry the upload\"\nprotocol Orders {\n    function send(b: Blob);\n}\n";
    let context = compile(&[("api", api_schema), ("models", models)]);
    let schema = context.schema_contexts[0].borrow();
    let mut units: Vec<FrozenUnit> = schema.frozen_schema.borrow().clone().unwrap();

    // `Blob` is another schema's, which holds a value without a maximum, and
    // the build knows nothing more of it.
    let foreign = |name: &str| {
        if name == "Blob" {
            Foreign::Unbounded
        } else {
            Foreign::Bounded
        }
    };
    let tails = |_: &str| Tails::Unseen {
        package: Some(PackageRef::named("models", None)),
        why: "its declaration wasn't compiled".to_string(),
    };
    let bounded = bounds::check_bounded_chained(&mut units, &foreign, &tails, &Strict::default());
    assert!(bounded.errors.is_empty(), "{:?}", bounded.errors);

    let chains = &bounded.chains.protocols["Orders"];
    let [chain] = &chains.chains[..] else {
        panic!("{chains:?}")
    };
    assert!(chain.hops.is_empty());
    assert_eq!(
        chain.cause,
        ChainCause::Unseen {
            package: Some(PackageRef::named("models", None)),
            why: "its declaration wasn't compiled".to_string()
        }
    );
    // What the package did acknowledge is still there; the origin isn't known.
    assert_eq!(chain.links.len(), 1);
    assert!(!chain.links[0].origin);
    assert_eq!(chain.links[0].acknowledged_by.len(), 1);
    assert_eq!(chain.origin_reason(), None);
}

#[test]
fn an_incomplete_view_counts_a_declaration_it_cant_find_as_given_up() {
    use comline_core::encodings::EncodingKind;
    use comline_core::schema::ir::frozen::unit::ConfigValue;
    use comline_core::schema::ir::unverified::{self, Encodings, Inherits};

    // A protocol that names a framing the view holds no declaration of.
    let parameters = [FrozenUnit::Property {
        name: "framing".to_string(),
        value: ConfigValue::Str("com.acme.lines@1".to_string()),
    }];
    let none = |_: EncodingKind, _: &str| None;

    // The build's own view says it: not declared, no vectors, a cause.
    let complete = Encodings {
        complete: true,
        ..Encodings::default()
    };
    let chains = unverified::chains(&parameters, &complete, Inherits::default(), &none);
    assert!(
        chains
            .iter()
            .any(|c| matches!(c.cause, ChainCause::Encoding { .. })),
        "{chains:?}"
    );

    // An editor's can't say, and `causes` skips it; the chain counts it as given up.
    let incomplete = Encodings::default();
    assert!(unverified::given_up(&parameters, &incomplete).is_empty());
    let chains = unverified::chains(&parameters, &incomplete, Inherits::default(), &none);
    assert!(
        chains
            .iter()
            .any(|c| c.guarantee == Guarantee::EncodingConformance
                && matches!(c.cause, ChainCause::Unseen { .. })),
        "{chains:?}"
    );
}

/// A schema that holds a value without a maximum and recorded no chain behind
/// it: what `imports_tails` can't be told, so the chain through it is `Unseen`
/// and counts as given up, whatever the consumer's marker covers.
///
/// A real build always records the chains of what it compiles, so this can't be
/// reached through `compile_package`: the context is made by hand. `models` is
/// compiled for real, then stands in for a schema another package compiled
/// that recorded no chains (its `decl_chains` taken away, its `unbounded` set
/// kept), and `api`, which uses it, is interpreted again against it.
#[test]
fn a_type_that_holds_an_unbounded_value_and_recorded_no_chain_is_unseen() {
    use comline_core::package::config::ir::compiler::interpret::interpret_context;

    let models = "struct Blob {\n    data: string\n}\n\n\
         @unverified = \"the uploader streams whatever it's given\"\nprotocol Upload {\n    function put(b: Blob);\n}\n";
    let api_schema = "use package::models::Blob\n\n\
         @unverified = \"orders carry the upload\"\nprotocol Orders {\n    function send(b: Blob);\n}\n";
    let context = compile(&[("api", api_schema), ("models", models)]);

    let by_namespace = |name: &str| {
        context
            .schema_contexts
            .iter()
            .find(|s| s.borrow().namespace == [name.to_string()])
            .unwrap_or_else(|| panic!("no schema `{name}`"))
    };
    let models = by_namespace("models");
    assert!(models
        .borrow()
        .unbounded
        .borrow()
        .as_ref()
        .unwrap()
        .contains("Blob"));
    assert!(models
        .borrow()
        .decl_chains
        .borrow()
        .as_ref()
        .unwrap()
        .contains_key("Blob"));
    *models.borrow().decl_chains.borrow_mut() = None;
    // `api` is interpreted again; `models` stays as it was compiled, which is
    // how a schema of another package reaches it.
    by_namespace("api")
        .borrow()
        .compile_state
        .borrow_mut()
        .complete = false;
    // A build refuses what it can't see (`unverified::unseen`); the chain is
    // recorded all the same.
    let refused = format!("{:?}", interpret_context(&context).unwrap_err());
    assert!(refused.contains("unverified::unseen"), "{refused}");
    assert!(refused.contains("protocol `Orders`"), "{refused}");
    assert!(refused.contains("can't see"), "{refused}");

    let chains = api(&context, "Orders").unwrap();
    let [chain] = &chains.chains[..] else {
        panic!("{chains:?}")
    };
    assert_eq!(chain.guarantee, Guarantee::BoundedSize);
    assert!(
        matches!(&chain.cause, ChainCause::Unseen { why, .. } if why.contains("recorded no chain")),
        "{:?}",
        chain.cause
    );
    // Counted as given up, and what the package did acknowledge is there.
    assert_eq!(
        acks(chain, "app"),
        [(
            Scope::Protocol,
            "Orders".to_string(),
            "orders carry the upload".to_string()
        )]
    );
    assert_eq!(chain.origin_reason(), None);
}

// ---- Which marker acknowledges a chain, and who is asked (core#322) ----

#[test]
fn a_chain_is_credited_to_the_markers_on_its_own_path_not_a_sibling_fields() {
    // `T0` is marked, and so is `f0`; `f1` is covered by the struct's marker
    // only. A schema of the package that uses `T0` has a chain for each.
    let models = "@unverified(bounded_size = \"the struct\")\nstruct T0 {\n    @unverified(bounded_size = \"the first field\")\n    f0: string\n    f1: string\n}\n";
    let api_schema = "use package::models::T0\n\nprotocol Orders {\n    function send(t: T0);\n}\n";
    let context = compile(&[("api", api_schema), ("models", models)]);
    let chains = api(&context, "Orders").unwrap();
    let by_path = |path: &str| {
        chains
            .chains
            .iter()
            .find(|c| c.path() == path)
            .unwrap_or_else(|| panic!("{path} in {chains:?}"))
    };
    assert_eq!(
        acks(by_path("app::models::T0.f0"), "app"),
        [(
            Scope::Field,
            "T0.f0".to_string(),
            "the first field".to_string()
        )]
    );
    assert_eq!(
        acks(by_path("app::models::T0.f1"), "app"),
        [(Scope::Type, "T0".to_string(), "the struct".to_string())]
    );
}

#[cfg(feature = "deps")]
#[test]
fn a_protocol_that_reaches_the_cause_by_another_route_asks_the_package_and_acknowledges_it() {
    // `p0`'s `Q0` reaches `T1`, which can contain itself; no protocol of `p0`
    // reaches `T2`, which holds `T1`. `p1` uses `T2`.
    let tmp = tempfile::tempdir().unwrap();
    let p0 = "struct T1 {\n    f0: T1[max 4]\n}\n\nstruct T2 {\n    f0: T1\n}\n\n\
              @unverified = \"the protocol\"\nprotocol Q0 {\n    function f(a0: T1);\n}\n";
    across::package(&tmp.path().join("p0"), "p0", "", p0, &[]);
    let p1 = "use p0::api::T2\n\nstruct S {\n    f0: T2\n}\n\n@unverified = \"p1 says\"\nprotocol Q1 {\n    function f(a0: S);\n}\n";
    let deps = "dependencies = {\n    p0 = { path = \"../p0\" accept_unverified = { Q0 = [\"bounded_size\"] } }\n}\n";
    across::package(&tmp.path().join("p1"), "p1", deps, p1, &[]);
    let context = across::built(tmp.path(), "p1");

    let chains = api(&context, "Q1").unwrap();
    let [chain] = &chains.chains[..] else {
        panic!("{chains:?}")
    };
    assert_eq!(chain.path(), "p1::api::S.f0 → p0::api::T2.f0 → p0::api::T1");
    assert!(
        matches!(chain.cause, ChainCause::NoDepthLimit { .. }),
        "{:?}",
        chain.cause
    );
    // `p0` is asked about it, because `Q0` reaches the cause, and `Q0` says why.
    assert!(asked(chain, "p0"));
    assert_eq!(
        acks(chain, "p0"),
        [(
            Scope::Protocol,
            "Q0".to_string(),
            "the protocol".to_string()
        )]
    );
    assert!(chain.acknowledged());
}

#[test]
fn a_package_that_was_not_asked_is_held_to_nothing_and_one_that_was_is() {
    use comline_core::schema::ir::unverified::chain::PackageLink;

    let ack = |reason: &str| comline_core::schema::ir::unverified::Acknowledgement {
        guarantee: Guarantee::BoundedSize,
        scope: Scope::Type,
        path: "T".to_string(),
        reason: reason.to_string(),
    };
    let link = |name: &str, asked: bool, acks: Vec<_>| PackageLink {
        package: PackageRef::named(name, None),
        asked,
        acknowledged_by: acks,
        origin: false,
    };
    let chain = |links| Chain {
        guarantee: Guarantee::BoundedSize,
        entries: vec![],
        hops: vec![],
        cause: ChainCause::Unbounded {
            ty: "string".into(),
        },
        links,
    };
    // Not asked, nothing to say: fine. Asked, with a marker: fine.
    assert!(chain(vec![
        link("c", true, vec![ack("c")]),
        link("b", false, vec![])
    ])
    .acknowledged());
    // Not asked, with a marker: its reason is there, and it is fine.
    let held = chain(vec![
        link("c", true, vec![ack("c")]),
        link("b", false, vec![ack("b")]),
    ]);
    assert!(held.acknowledged());
    assert_eq!(held.unacknowledged().count(), 0);
    // Asked and nothing to say: not acknowledged, and it is that link.
    let missing = chain(vec![
        link("c", true, vec![]),
        link("b", false, vec![ack("b")]),
    ]);
    assert!(!missing.acknowledged());
    assert_eq!(
        missing
            .unacknowledged()
            .map(|l| l.package.name.as_str())
            .collect::<Vec<_>>(),
        ["c"]
    );
}
