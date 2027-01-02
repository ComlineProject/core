//! `@waives`: required where a protocol gives up a guarantee, gated off
//! by default, frozen with the set core works out, and compared by the diff.

use comline_core::package::build::PackageSources;
use comline_core::schema::ir::compiler::interpreter::incremental::IncrementalInterpreter;
use comline_core::schema::ir::compiler::Compile;
use comline_core::schema::ir::diff::{
    analyze_schema_changes, BreakingChange, Modification, NewFeature,
};
use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit, Guarantee};
use comline_core::schema::ir::frozen::unit_items;
use comline_core::schema::ir::waiver;

const ALLOW: &str = "settings = { annotations = { waives = { allowed = true } } }\n";

fn config(extra: &str) -> String {
    format!(
        "congregation app\nspecification_version = 1\n\
         code_generation = {{ languages = {{ rust#1.70.0 = {{}} }} }}\n{extra}"
    )
}

/// Compile one schema; the frozen units and the warning codes.
fn compile(config: &str, schema: &str) -> eyre::Result<(Vec<FrozenUnit>, Vec<String>)> {
    let ctx = PackageSources::new().config(config).schema(["app"], schema).compile()?;
    let schema = ctx.schema_contexts[0].borrow();
    let units = schema.frozen_schema.borrow().clone().unwrap();
    let warnings = schema.warnings.borrow().iter().map(|w| w.code.id.to_string()).collect();
    Ok((units, warnings))
}

fn protocol_params<'a>(units: &'a [FrozenUnit], protocol: &str) -> &'a [FrozenUnit] {
    units
        .iter()
        .find_map(|u| match u {
            FrozenUnit::Protocol(unit_items::Protocol { name, parameters, .. }) if name == protocol => {
                Some(parameters.as_slice())
            }
            _ => None,
        })
        .unwrap()
}

const NONE_MARKED: &str =
    "@handshake = \"none\"\n@waives = \"the gateway predates Comline\"\nprotocol P {\n    function f();\n}\n";

/// `NONE_MARKED`, with a reason for each guarantee a `none` handshake gives up.
const NONE_KEYED: &str = "@handshake = \"none\"\n\
     @waives = {\n    schema_agreement = \"the gateway predates Comline\",\n    \
     wire_agreement = \"the gateway only speaks one wire entry\"\n}\n\
     protocol P {\n    function f();\n}\n";

#[test]
fn giving_something_up_without_the_marker_is_an_error() {
    let schema = "@handshake = \"none\"\nprotocol P {\n    function f();\n}\n";
    let err = format!("{:?}", compile(&config(ALLOW), schema).unwrap_err());
    assert!(err.contains("waiver::missing-marker"), "{err}");
    assert!(err.contains("schema agreement and wire agreement"), "{err}");
}

#[test]
fn the_marker_is_off_by_default() {
    let err = format!("{:?}", compile(&config(""), NONE_MARKED).unwrap_err());
    assert!(err.contains("annotations.waives.allowed"), "{err}");
}

// The names before core#370. None is an alias: each one left behind stops the
// build, so nothing given up slips through on it.

#[test]
fn the_old_marker_is_no_annotation() {
    // Whether it would have given something up or not.
    for handshake in ["@handshake = \"none\"\n", ""] {
        let schema = format!("{handshake}@unverified = \"the gateway predates Comline\"\nprotocol P {{\n    function f();\n}}\n");
        let err = format!("{:?}", compile(&config(ALLOW), &schema).unwrap_err());
        assert!(err.contains("there is no annotation `@unverified`"), "{err}");
    }
    let field = "struct S {\n    @unverified(bounded_size = \"free text\")\n    body: string\n}\n";
    let err = format!("{:?}", compile(&config(ALLOW), field).unwrap_err());
    assert!(err.contains("there is no annotation `@unverified`"), "{err}");
}

#[test]
fn the_old_keys_of_config_idp_are_no_keys() {
    let schema = "struct S {\n    x: u32\n}\n";
    for (key, place, text) in [
        ("unverified", "config.idp", "wire = { handshake = \"none\" }\nunverified = \"the gateway predates Comline\"\n"),
        (
            "unverified",
            "connections.admin",
            "connections = { admin = { wire = { handshake = \"none\" } unverified = \"a console\" } }\n",
        ),
        (
            "accept_unverified",
            "dependencies.billing",
            "dependencies = {\n    billing = {\n        path = \"../billing\"\n        \
             accept_unverified = { Billing = [\"schema_agreement\"] }\n    }\n}\n",
        ),
    ] {
        let err = format!("{:?}", compile(&config(&format!("{text}{ALLOW}")), schema).unwrap_err());
        let refusal = format!("`{key}` isn't allowed in '{place}'");
        assert!(err.contains("config::unknown-key") && err.contains(&refusal), "{refusal}: {err}");
    }
}

#[test]
fn the_old_setting_allows_nothing() {
    let old = "settings = { annotations = { unverified = { allowed = true } } }\n";
    let err = format!("{:?}", compile(&config(old), NONE_MARKED).unwrap_err());
    assert!(err.contains("settings::forbidden") && err.contains("annotations.waives.allowed"), "{err}");
}

#[test]
fn a_marked_protocol_freezes_what_it_gives_up() {
    let (units, warnings) = compile(&config(ALLOW), NONE_MARKED).unwrap();
    let params = protocol_params(&units, "P");
    assert_eq!(
        waiver::frozen_set(params),
        [Guarantee::SchemaAgreement, Guarantee::WireAgreement]
    );
    assert_eq!(waiver::reason(params), Some("the gateway predates Comline"));
    assert!(warnings.contains(&"waiver::schema-agreement".to_string()), "{warnings:?}");
    assert!(warnings.contains(&"waiver::wire-agreement".to_string()), "{warnings:?}");
}

#[test]
fn the_package_default_handshake_counts_too() {
    let config = config(&format!("wire = {{ handshake = \"none\" }}\n{ALLOW}"));
    let bare = "protocol P {\n    function f();\n}\n";
    let err = format!("{:?}", compile(&config, bare).unwrap_err());
    assert!(err.contains("waiver::missing-marker"), "{err}");

    let marked = "@waives = \"legacy\"\nprotocol P {\n    function f();\n}\n";
    let (units, _) = compile(&config, marked).unwrap();
    assert_eq!(waiver::frozen_set(protocol_params(&units, "P")).len(), 2);
}

#[test]
fn a_reason_is_required() {
    let schema = "@handshake = \"none\"\n@waives = \"  \"\nprotocol P {\n    function f();\n}\n";
    let err = format!("{:?}", compile(&config(ALLOW), schema).unwrap_err());
    assert!(err.contains("waiver::missing-reason"), "{err}");
}

#[test]
fn a_marker_where_nothing_is_given_up_is_a_warning() {
    let schema = "@waives = \"just in case\"\nprotocol P {\n    function f();\n}\n";
    let (units, warnings) = compile(&config(ALLOW), schema).unwrap();
    assert_eq!(warnings, ["waiver::nothing-given-up"]);
    assert!(waiver::frozen_set(protocol_params(&units, "P")).is_empty());
}

/// The diff reads the frozen set, which a build writes; do the same here.
fn frozen(source: &str) -> Vec<FrozenUnit> {
    let mut units = IncrementalInterpreter::from_source(source);
    waiver::freeze(&mut units, &Default::default());
    units
}

#[test]
fn giving_up_is_major_restoring_is_minor_rewording_is_a_patch() {
    let plain = "protocol P {\n    function f();\n}\n";
    let reworded = NONE_MARKED.replace("predates Comline", "is from 2009");

    let gave_up = analyze_schema_changes(&frozen(plain), &frozen(NONE_MARKED));
    assert!(gave_up.breaking_changes.iter().any(|c| matches!(
        c,
        BreakingChange::GaveUpGuarantees { guarantees, .. } if guarantees.len() == 2
    )));

    let restored = analyze_schema_changes(&frozen(NONE_MARKED), &frozen(plain));
    assert!(restored.new_features.iter().any(|c| matches!(
        c,
        NewFeature::RestoredGuarantees { guarantees, .. } if guarantees.len() == 2
    )));

    let changes = analyze_schema_changes(&frozen(NONE_MARKED), &frozen(&reworded));
    assert!(changes.breaking_changes.is_empty(), "{:?}", changes.breaking_changes);
    assert!(matches!(
        changes.modifications.as_slice(),
        [Modification::ChangedAnnotation { key, .. }] if key == "waives"
    ));

    // The keyed form: rewording a reason, or switching between the forms,
    // changes no set, so it's a patch as well.
    let keyed_reworded = NONE_KEYED.replace("the gateway", "the old gateway");
    for (old, new) in [(NONE_KEYED, keyed_reworded.as_str()), (NONE_MARKED, NONE_KEYED), (NONE_KEYED, NONE_MARKED)] {
        let changes = analyze_schema_changes(&frozen(old), &frozen(new));
        assert!(changes.breaking_changes.is_empty(), "{:?}", changes.breaking_changes);
        assert!(changes.new_features.is_empty(), "{:?}", changes.new_features);
        assert!(matches!(
            changes.modifications.as_slice(),
            [Modification::ChangedAnnotation { key, .. }] if key == "waives"
        ));
    }

    let gave_up = analyze_schema_changes(&frozen(plain), &frozen(NONE_KEYED));
    assert!(gave_up.breaking_changes.iter().any(|c| matches!(
        c,
        BreakingChange::GaveUpGuarantees { guarantees, .. } if guarantees.len() == 2
    )));
}

#[test]
fn comline_and_none_give_up_what_they_always_did() {
    let wire_entries = waiver::WireEntries::default();
    let params = |handshake: &str| {
        vec![FrozenUnit::Property {
            name: "handshake".into(),
            value: comline_core::schema::ir::frozen::unit::ConfigValue::Str(handshake.into()),
        }]
    };
    assert!(waiver::given_up(&[], &wire_entries).is_empty());
    assert!(waiver::given_up(&params("comline.handshake@1"), &wire_entries).is_empty());
    assert_eq!(waiver::cause(&params("comline.handshake@1"), &wire_entries), "handshake `comline.handshake@1`");
    assert_eq!(
        waiver::given_up(&params("none"), &wire_entries),
        [Guarantee::SchemaAgreement, Guarantee::WireAgreement]
    );
    assert_eq!(waiver::cause(&params("none"), &wire_entries), "handshake `none`");
}

// The keyed form, `@waives = { <guarantee> = "<reason>" }`: a reason for
// each guarantee given up, under its id in the specification's catalog.

#[test]
fn the_keyed_form_covering_exactly_the_set_is_accepted() {
    let (units, warnings) = compile(&config(ALLOW), NONE_KEYED).unwrap();
    let params = protocol_params(&units, "P");
    // The frozen set is what core works out; the reasons stay in the annotation.
    assert_eq!(
        waiver::frozen_set(params),
        [Guarantee::SchemaAgreement, Guarantee::WireAgreement]
    );
    assert_eq!(
        waiver::marker(params),
        Some(&ConfigValue::Dict(vec![
            ("schema_agreement".into(), ConfigValue::Str("the gateway predates Comline".into())),
            (
                "wire_agreement".into(),
                ConfigValue::Str("the gateway only speaks one wire entry".into())
            ),
        ]))
    );
    assert_eq!(waiver::reason(params), None);
    assert_eq!(
        waiver::reason_for(params, Guarantee::WireAgreement),
        Some("the gateway only speaks one wire entry")
    );
    assert_eq!(waiver::reason_for(params, Guarantee::BoundedSize), None);
    assert_eq!(warnings, ["waiver::schema-agreement", "waiver::wire-agreement"]);
}

#[test]
fn the_keyed_form_is_shown_with_each_guarantees_own_reason() {
    let (plain, _) = compile(&config(ALLOW), NONE_MARKED).unwrap();
    let (keyed, _) = compile(&config(ALLOW), NONE_KEYED).unwrap();
    let set = [Guarantee::SchemaAgreement, Guarantee::WireAgreement];
    assert_eq!(
        waiver::protocols(&plain),
        [("P", &set[..], Some("\"the gateway predates Comline\"".to_string()))]
    );
    assert_eq!(
        waiver::protocols(&keyed),
        [(
            "P",
            &set[..],
            Some(
                "schema agreement \"the gateway predates Comline\", \
                 wire agreement \"the gateway only speaks one wire entry\""
                    .to_string()
            )
        )]
    );
}

#[test]
fn an_unknown_key_is_an_error_with_a_suggestion() {
    let schema = NONE_KEYED.replace("\n}\nprotocol", ",\n    bounded_sise = \"x\"\n}\nprotocol");
    let err = format!("{:?}", compile(&config(ALLOW), &schema).unwrap_err());
    assert!(err.contains("waiver::unknown-guarantee"), "{err}");
    assert!(err.contains("`bounded_sise` isn't a guarantee - did you mean `bounded_size`?"), "{err}");
    assert!(!err.contains("missing-guarantee"), "{err}");

    let schema = NONE_KEYED.replace("wire_agreement", "wibble");
    let err = format!("{:?}", compile(&config(ALLOW), &schema).unwrap_err());
    assert!(err.contains("`wibble` isn't a guarantee") && !err.contains("did you mean"), "{err}");
}

#[test]
fn a_guarantee_given_up_and_not_listed_is_an_error() {
    let schema = NONE_KEYED.replace(",\n    wire_agreement = \"the gateway only speaks one wire entry\"", "");
    let err = format!("{:?}", compile(&config(ALLOW), &schema).unwrap_err());
    assert!(err.contains("waiver::missing-guarantee"), "{err}");
    assert!(err.contains("gives up wire agreement (handshake `none`)"), "{err}");
    assert!(err.contains("add `wire_agreement = \"...\"` to `@waives`"), "{err}");
    assert!(!err.contains("schema agreement (handshake"), "{err}");
}

#[test]
fn a_guarantee_listed_and_not_given_up_is_a_warning() {
    let schema = NONE_KEYED.replace("\n}\nprotocol", ",\n    version_honesty = \"just in case\"\n}\nprotocol");
    let (units, warnings) = compile(&config(ALLOW), &schema).unwrap();
    assert!(warnings.contains(&"waiver::not-given-up".to_string()), "{warnings:?}");
    assert_eq!(
        waiver::frozen_set(protocol_params(&units, "P")),
        [Guarantee::SchemaAgreement, Guarantee::WireAgreement]
    );
}

#[test]
fn a_keyed_reason_has_to_be_a_string_that_says_something() {
    for reason in ["\"  \"", "\"\"", "true"] {
        let schema = NONE_KEYED.replace("\"the gateway predates Comline\"", reason);
        let err = format!("{:?}", compile(&config(ALLOW), &schema).unwrap_err());
        assert!(err.contains("waiver::missing-reason"), "{reason}: {err}");
        assert!(err.contains("needs a reason for `schema_agreement`"), "{reason}: {err}");
    }
}

#[test]
fn a_guarantee_listed_twice_is_an_error() {
    let schema = NONE_KEYED.replace("\n}\nprotocol", ",\n    schema_agreement = \"again\"\n}\nprotocol");
    let err = format!("{:?}", compile(&config(ALLOW), &schema).unwrap_err());
    assert!(err.contains("waiver::duplicate-guarantee"), "{err}");
}

#[test]
fn bounded_size_has_to_be_listed_where_a_string_has_no_maximum() {
    let unbounded = |marker: &str| {
        format!("{marker}protocol P {{\n    function put(s: string);\n}}\n")
    };
    let keyed = unbounded("@waives = { bounded_size = \"the uploader streams whatever it's given\" }\n");
    let (units, warnings) = compile(&config(ALLOW), &keyed).unwrap();
    assert_eq!(waiver::frozen_set(protocol_params(&units, "P")), [Guarantee::BoundedSize]);
    assert!(warnings.contains(&"waiver::bounded-size".to_string()), "{warnings:?}");

    // Listing something else doesn't cover it.
    let other = unbounded("@waives = { version_honesty = \"not this\" }\n");
    let err = format!("{:?}", compile(&config(ALLOW), &other).unwrap_err());
    assert!(err.contains("waiver::missing-guarantee"), "{err}");
    assert!(err.contains("bounded size") && err.contains("add `bounded_size = \"...\"`"), "{err}");
}

#[test]
fn the_frozen_reasons_are_what_the_build_recorded() {
    let reasons = |schema: &str| {
        let (units, _) = compile(&config(ALLOW), schema).unwrap();
        waiver::frozen_reasons(protocol_params(&units, "P"))
    };
    let some = |g, why: &str| (g, Some(why.to_string()));

    // Given up only for `bounded_size`: its reason, never a handshake's.
    let bounded = "@waives = \"the uploader streams whatever it's given\"\n\
                   protocol P {\n    function put(s: string);\n}\n";
    assert_eq!(reasons(bounded), [some(Guarantee::BoundedSize, "the uploader streams whatever it's given")]);

    // The plain form's one reason covers everything given up.
    assert_eq!(
        reasons(NONE_MARKED),
        [
            some(Guarantee::SchemaAgreement, "the gateway predates Comline"),
            some(Guarantee::WireAgreement, "the gateway predates Comline"),
        ]
    );

    // The keyed form gives each key's own.
    assert_eq!(
        reasons(NONE_KEYED),
        [
            some(Guarantee::SchemaAgreement, "the gateway predates Comline"),
            some(Guarantee::WireAgreement, "the gateway only speaks one wire entry"),
        ]
    );

    // Nothing given up, nothing to say, marked or not.
    let unmarked = "protocol P {\n    function f();\n}\n";
    assert!(reasons(unmarked).is_empty());
    assert!(reasons("@waives = \"just in case\"\nprotocol P {\n    function f();\n}\n").is_empty());
}

#[test]
fn a_bounded_size_the_build_recorded_no_reason_for_reads_as_inspect_shows_it() {
    // A frozen set with no reason beside it (an older or hand-built version).
    let params = [FrozenUnit::GivenUp(vec![Guarantee::BoundedSize, Guarantee::SchemaAgreement])];
    assert_eq!(
        waiver::frozen_reasons(&params),
        [(Guarantee::BoundedSize, Some(waiver::UNBOUNDED_CAUSE.to_string())), (Guarantee::SchemaAgreement, None)]
    );
}

// Bounded size across schemas: a type another schema declares may hold a
// value without a maximum that only that schema's marked protocols reach.
// Wherever it's used, it's held to the same rule.

const MODELS: &str = "struct Blob {\n    data: string\n}\n\n\
     @waives = \"the uploader streams whatever it's given\"\n\
     protocol Upload {\n    function put(b: Blob);\n}\n";

/// `api`, then the schemas it uses: `api` is added first, so it builds
/// only once they have.
fn compile_with(schemas: &[(&str, &str)], api: &str) -> eyre::Result<Vec<FrozenUnit>> {
    let mut sources = PackageSources::new()
        .config(&config(ALLOW))
        .schema(["api"], api);
    for (name, schema) in schemas {
        sources = sources.schema([*name], *schema);
    }
    let ctx = sources.compile()?;
    let api = ctx.schema_contexts[0].borrow();
    let units = api.frozen_schema.borrow().clone().unwrap();
    Ok(units)
}

const ORDERS: &str = "protocol Orders {\n    function send(b: Blob);\n}\n";
const MARKED_ORDERS: &str =
    "@waives = \"orders carry the upload\"\nprotocol Orders {\n    function send(b: Blob);\n}\n";

#[test]
fn an_unbounded_type_from_another_schema_is_unbounded_where_used() {
    let err = compile_with(
        &[("models", MODELS)],
        &format!("use package::models::Blob\n\n{ORDERS}"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("protocol `Orders`, function `send`, argument `b`: `Blob` holds a value without a maximum"),
        "{err}"
    );
}

#[test]
fn a_marked_protocol_using_it_gives_up_bounded_size() {
    let units = compile_with(
        &[("models", MODELS)],
        &format!("use package::models::Blob\n\n{MARKED_ORDERS}"),
    )
    .unwrap();
    assert_eq!(
        waiver::frozen_set(protocol_params(&units, "Orders")),
        [Guarantee::BoundedSize]
    );
}

#[test]
fn a_type_bounded_where_declared_is_bounded_where_used() {
    let models = MODELS.replace("data: string", "data: char[max 64]");
    let units = compile_with(
        &[("models", &models)],
        &format!("use package::models::Blob\n\n{ORDERS}"),
    )
    .unwrap();
    assert!(waiver::frozen_set(protocol_params(&units, "Orders")).is_empty());
}

#[test]
fn it_stays_unbounded_through_a_rename_a_struct_and_another_schema() {
    let renamed = "use package::models::Blob as Payload\n\n\
         protocol Orders {\n    function send(b: Payload);\n}\n";
    let err = compile_with(&[("models", MODELS)], renamed)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("argument `b`: `Payload` holds a value without a maximum"),
        "{err}"
    );

    // `Order` holds a `Blob`; no protocol here reaches it, so another
    // schema could use it, and it has to be bounded.
    let held = "use package::models::Blob\n\nstruct Order {\n    blob: Blob\n}\n";
    let err = compile_with(&[("models", MODELS)], held)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("struct `Order`, field `blob`: `Blob` holds a value without a maximum"),
        "{err}"
    );

    // `wrap` holds it in `Wrapper`, reached only by its own marked
    // protocol; `api` uses `Wrapper`.
    let wrap = "use package::models::Blob\n\nstruct Wrapper {\n    blob: Blob\n}\n\n\
         @waives = \"wraps uploads\"\nprotocol Wrap {\n    function wrap(w: Wrapper);\n}\n";
    let api = "use package::wrap::Wrapper\n\nprotocol Orders {\n    function send(w: Wrapper);\n}\n";
    let err = compile_with(&[("wrap", wrap), ("models", MODELS)], api)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("argument `w`: `Wrapper` holds a value without a maximum"),
        "{err}"
    );
}

// The package's own `waives`, in `config.idp`: why the package gives up
// what its own settings give up, once for every protocol that takes them.

const WHY: &str = "the gateway pins schemas by contract";

/// A package with no handshake, its `waives` as given.
fn without_handshake(waives: &str) -> String {
    config(&format!("wire = {{ handshake = \"none\" }}\n{waives}{ALLOW}"))
}

/// `waives`, keyed, with `WHY` for what a `none` handshake gives up.
const PACKAGE_KEYED: &str =
    "waives = {\n    schema_agreement = \"the gateway pins schemas by contract\"\n    \
     wire_agreement = \"the gateway pins schemas by contract\"\n}\n";

const BARE: &str = "protocol P {\n    function f();\n}\n";

fn package_reasons() -> ConfigValue {
    ConfigValue::Dict(vec![
        ("schema_agreement".into(), ConfigValue::Str(WHY.into())),
        ("wire_agreement".into(), ConfigValue::Str(WHY.into())),
    ])
}

#[test]
fn a_package_acknowledgement_covers_a_protocol_that_takes_the_package_handshake() {
    let (units, warnings) = compile(&without_handshake(PACKAGE_KEYED), BARE).unwrap();
    let params = protocol_params(&units, "P");
    // What's given up is what core works out, marker or not.
    assert_eq!(
        waiver::frozen_set(params),
        [Guarantee::SchemaAgreement, Guarantee::WireAgreement]
    );
    assert_eq!(waiver::marker(params), None);
    assert_eq!(waiver::package_scope(params), Some(&package_reasons()));
    assert_eq!(waiver::reason_for(params, Guarantee::SchemaAgreement), Some(WHY));
    assert_eq!(warnings, ["waiver::schema-agreement", "waiver::wire-agreement"]);

    // Consumers are shown the package's reasons.
    let set = [Guarantee::SchemaAgreement, Guarantee::WireAgreement];
    assert_eq!(
        waiver::protocols(&units),
        [(
            "P",
            &set[..],
            Some(format!("schema agreement \"{WHY}\", wire agreement \"{WHY}\""))
        )]
    );
}

#[test]
fn the_plain_form_covers_every_guarantee_a_package_setting_gives_up() {
    let config = without_handshake(&format!("waives = \"{WHY}\"\n"));
    let (units, _) = compile(&config, BARE).unwrap();
    let params = protocol_params(&units, "P");
    assert_eq!(waiver::frozen_set(params).len(), 2);
    // Frozen as the dictionary, the plain reason for each guarantee covered.
    assert_eq!(waiver::package_scope(params), Some(&package_reasons()));
}

#[test]
fn a_protocol_with_its_own_handshake_is_not_covered() {
    let own = "@handshake = \"none\"\nprotocol Q {\n    function g();\n}\n";
    let schema = format!("{BARE}\n{own}");
    let err = format!("{:?}", compile(&without_handshake(PACKAGE_KEYED), &schema).unwrap_err());
    assert!(err.contains("waiver::missing-marker"), "{err}");
    assert!(err.contains("protocol `Q` gives up schema agreement and wire agreement"), "{err}");
    assert!(!err.contains("protocol `P` gives up"), "{err}");

    // A protocol can't write the property the compiler freezes the package's
    // reasons in: only the compiler says what the package covers.
    let forged = "@handshake = \"none\"\n\
         @package_waivers = {\n    schema_agreement = \"mine\",\n    wire_agreement = \"mine\"\n}\n\
         protocol Q {\n    function g();\n}\n";
    let err = format!("{:?}", compile(&without_handshake(PACKAGE_KEYED), forged).unwrap_err());
    assert!(err.contains("there is no annotation `@package_waivers`"), "{err}");
}

#[test]
fn bounded_size_is_not_the_packages_to_acknowledge() {
    // The handshake's losses are covered; the unbounded string isn't.
    let unbounded = "protocol P {\n    function put(s: string);\n}\n";
    let err = format!("{:?}", compile(&without_handshake(PACKAGE_KEYED), unbounded).unwrap_err());
    assert!(err.contains("argument `s`: `string` has no maximum"), "{err}");

    let keyed = format!("waives = {{ bounded_size = \"{WHY}\" }}\n");
    let err = format!("{:?}", compile(&without_handshake(&keyed), BARE).unwrap_err());
    assert!(err.contains("waiver::wrong-scope"), "{err}");
    assert!(
        err.contains("`bounded_size` can't be acknowledged at package scope; the scopes it allows are protocol, function, argument, field, type"),
        "{err}"
    );
}

#[test]
fn the_package_acknowledgement_is_checked_like_a_marker() {
    let err = format!("{:?}", compile(&without_handshake("waives = { schema_agreemnt = \"x\" }\n"), BARE).unwrap_err());
    assert!(err.contains("waiver::unknown-guarantee"), "{err}");
    assert!(err.contains("`schema_agreemnt` isn't a guarantee - did you mean `schema_agreement`?"), "{err}");

    for reason in ["\"\"", "\"  \"", "true"] {
        let keyed = format!("waives = {{ schema_agreement = {reason} }}\n");
        let err = format!("{:?}", compile(&without_handshake(&keyed), BARE).unwrap_err());
        assert!(err.contains("waiver::missing-reason"), "{reason}: {err}");
        assert!(err.contains("needs a reason for `schema_agreement`"), "{reason}: {err}");
    }
    let err = format!("{:?}", compile(&without_handshake("waives = \"\"\n"), BARE).unwrap_err());
    assert!(err.contains("waiver::missing-reason"), "{err}");

    let twice = "waives = { schema_agreement = \"a\" schema_agreement = \"b\" }\n";
    let err = format!("{:?}", compile(&without_handshake(twice), BARE).unwrap_err());
    assert!(err.contains("waiver::duplicate-guarantee"), "{err}");
}

#[test]
fn a_guarantee_no_protocol_gives_up_through_the_package_is_a_warning() {
    let keyed = format!(
        "waives = {{\n    schema_agreement = \"{WHY}\"\n    wire_agreement = \"{WHY}\"\n    \
         version_honesty = \"just in case\"\n}}\n"
    );
    let (units, warnings) = compile(&without_handshake(&keyed), BARE).unwrap();
    assert!(warnings.contains(&"waiver::not-given-up".to_string()), "{warnings:?}");
    // It isn't in what the protocol is covered for.
    assert_eq!(waiver::package_reason_for(protocol_params(&units, "P"), Guarantee::VersionHonesty), None);

    // The handshake is the default one: there's nothing for it to cover.
    let (units, warnings) = compile(&config(&format!("{PACKAGE_KEYED}{ALLOW}")), BARE).unwrap();
    assert_eq!(warnings.iter().filter(|w| *w == "waiver::not-given-up").count(), 2, "{warnings:?}");
    assert_eq!(waiver::package_scope(protocol_params(&units, "P")), None);
    assert!(waiver::frozen_set(protocol_params(&units, "P")).is_empty());
}

#[test]
fn a_keyed_marker_need_not_list_what_the_package_covers() {
    let unbounded = |marker: &str| format!("{marker}protocol P {{\n    function put(s: string);\n}}\n");
    let only_bounded = unbounded("@waives = { bounded_size = \"the uploader streams whatever it's given\" }\n");
    let (units, _) = compile(&without_handshake(PACKAGE_KEYED), &only_bounded).unwrap();
    let params = protocol_params(&units, "P");
    assert_eq!(
        waiver::frozen_set(params),
        [Guarantee::SchemaAgreement, Guarantee::WireAgreement, Guarantee::BoundedSize]
    );
    // Its own reason for one, the package's for the rest.
    assert_eq!(
        waiver::reason_for(params, Guarantee::BoundedSize),
        Some("the uploader streams whatever it's given")
    );
    assert_eq!(waiver::reason_for(params, Guarantee::WireAgreement), Some(WHY));

    // Listing one the package covers is fine too, and its own reason wins.
    let both = unbounded(
        "@waives = {\n    schema_agreement = \"mine\",\n    bounded_size = \"the uploader streams whatever it's given\"\n}\n",
    );
    let (units, warnings) = compile(&without_handshake(PACKAGE_KEYED), &both).unwrap();
    assert!(!warnings.contains(&"waiver::not-given-up".to_string()), "{warnings:?}");
    assert_eq!(waiver::reason_for(protocol_params(&units, "P"), Guarantee::SchemaAgreement), Some("mine"));

    // Without the package, the same marker leaves them unsaid.
    let err = format!("{:?}", compile(&config(&format!("wire = {{ handshake = \"none\" }}\n{ALLOW}")), &only_bounded).unwrap_err());
    assert!(err.contains("waiver::missing-guarantee"), "{err}");
}

#[test]
fn a_package_acknowledgement_is_off_without_the_gate() {
    let config = config(&format!("wire = {{ handshake = \"none\" }}\n{PACKAGE_KEYED}"));
    let err = format!("{:?}", compile(&config, BARE).unwrap_err());
    assert!(err.contains("annotations.waives.allowed"), "{err}");
    assert!(err.contains("config.idp's `waives`"), "{err}");
}

#[test]
fn rewording_the_package_reason_is_a_patch_and_moving_it_is_too() {
    let compiled = |config: &str, schema: &str| compile(config, schema).unwrap().0;
    let old = compiled(&without_handshake(PACKAGE_KEYED), BARE);
    let reworded = compiled(&without_handshake(&PACKAGE_KEYED.replace("pins schemas", "fixes the schemas")), BARE);
    let changes = analyze_schema_changes(&old, &reworded);
    assert!(changes.breaking_changes.is_empty(), "{:?}", changes.breaking_changes);
    assert!(changes.new_features.is_empty(), "{:?}", changes.new_features);
    assert!(matches!(
        changes.modifications.as_slice(),
        [Modification::ChangedAnnotation { key, .. }] if key == "package_waivers"
    ));

    // The protocol says it itself, as it could before: the same set is given
    // up, so this changes what's said and no more.
    let own = compiled(&without_handshake(""), NONE_MARKED.replace("@handshake = \"none\"\n", "").as_str());
    let changes = analyze_schema_changes(&old, &own);
    assert!(changes.breaking_changes.is_empty(), "{:?}", changes.breaking_changes);
    assert!(changes.new_features.is_empty(), "{:?}", changes.new_features);
    assert!(matches!(
        changes.modifications.as_slice(),
        [Modification::ChangedAnnotation { key, .. }] if key == "package_waivers"
    ));

    // What's given up decides major and minor, not who says why.
    let plain = compiled(&config(ALLOW), BARE);
    let changes = analyze_schema_changes(&plain, &old);
    assert!(changes.breaking_changes.iter().any(|c| matches!(
        c,
        BreakingChange::GaveUpGuarantees { guarantees, .. } if guarantees.len() == 2
    )));
    let changes = analyze_schema_changes(&old, &plain);
    assert!(changes.new_features.iter().any(|c| matches!(
        c,
        NewFeature::RestoredGuarantees { guarantees, .. } if guarantees.len() == 2
    )));
}
