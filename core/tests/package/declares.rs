//! `wire.declares = { ... }` in `config.idp`: a package declares formats,
//! envelopes and handshakes beyond the official ones, each with a profile,
//! and it and its dependents can then use them (core#120).

use std::path::Path;

use crate::utils::vectors::vectors;

use comline_core::wire::{WireKind, WireMapping};
use comline_core::package::build::{compile_package, PackageSources};
use comline_core::package::config::ir::frozen::FrozenUnit as ConfigUnit;
use comline_core::schema::ir::frozen::unit_items;

const ENVELOPE_PROFILE: &str = r#"{
  "name": "com.acme.lines@1",
  "kind": "envelope",
  "facts": {
    "calls": { "value": "by_name", "proven_by": ["lines/request"] },
    "directions": { "value": "both", "proven_by": ["lines/request"] },
    "errors": { "value": "by_name", "proven_by": ["lines/error"] },
    "payload": { "value": "opaque", "proven_by": ["lines/request-binary"] },
    "protocol": { "value": "named", "proven_by": ["lines/request"] }
  }
}"#;

const FORMAT_PROFILE: &str = r#"{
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

const LINES: &str = r#"wire = { declares = {
    "com.acme.lines@1" = {
        kind = "envelope"
        profile = "profiles/lines.json"
        map = {
            rust = { type = "acme_lines::Lines" package = "acme-lines" version = "0.3" }
            typescript = { type = "LinesEnvelope" }
        }
    }
} }
"#;

/// A package in `dir`: `config.idp` (after the header), `src/api.ids`, and
/// each `(path, contents)` file.
fn write_package(dir: &Path, name: &str, config: &str, schema: &str, files: &[(&str, &str)]) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("config.idp"),
        format!(
            "congregation {name}\nspecification_version = 1\n\n\
             settings = {{ annotations = {{ envelope = {{ allowed = true }} unverified = {{ allowed = true }} }} }}\n\n{config}"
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

fn compile_one(config: &str, schema: &str, files: &[(&str, &str)]) -> eyre::Result<Vec<ConfigUnit>> {
    let tmp = tempfile::tempdir().unwrap();
    write_package(tmp.path(), "app", config, schema, files);
    Ok(compile_package(tmp.path())?.config_frozen.unwrap())
}

fn error_of(config: &str, schema: &str, files: &[(&str, &str)]) -> String {
    format!("{:?}", compile_one(config, schema, files).unwrap_err())
}

/// `declares`, a `wire` that only declares, with `entries` too.
fn with_wire(declares: &str, entries: &str) -> String {
    let open = declares.trim_end().strip_suffix('}').expect("a dictionary");
    format!("{open}{entries} }}\n")
}

const PLAIN: &str = "struct S {\n    a: u32\n}\n";

/// Vectors with every case [`ENVELOPE_PROFILE`] names.
fn lines_vectors() -> String {
    vectors("envelope", "com.acme.lines@1", &["lines/request", "lines/error", "lines/request-binary"])
}

#[test]
fn a_package_declares_a_envelope_and_uses_it() {
    let schema = "@envelope = \"com.acme.lines@1\"\nprotocol P {\n    function f();\n}\n";
    let vectors = lines_vectors();
    let files = [("profiles/lines.json", ENVELOPE_PROFILE), ("profiles/lines.vectors.json", vectors.as_str())];
    let config = compile_one(LINES, schema, &files).unwrap();

    let wire_entry = config.iter().find(|u| matches!(u, ConfigUnit::WireDeclaration { .. })).unwrap();
    let ConfigUnit::WireDeclaration { name, kind, profile_hash, map, .. } = wire_entry else { unreachable!() };
    assert_eq!(name, "com.acme.lines@1");
    assert_eq!(*kind, WireKind::Envelope);
    assert_eq!(*profile_hash, blake3::hash(ENVELOPE_PROFILE.as_bytes()).to_hex().to_string());
    assert_eq!(
        map["rust"],
        WireMapping {
            ty: "acme_lines::Lines".into(),
            package: Some("acme-lines".into()),
            version: Some("0.3".into()),
        }
    );
    assert_eq!(map["typescript"], WireMapping { ty: "LinesEnvelope".into(), package: None, version: None });

    // The dictionary form too, and as the package's `wire.envelope`.
    let schema = "@envelope = { name = \"com.acme.lines@1\" }\nprotocol P {\n    function f();\n}\n";
    compile_one(LINES, schema, &files).unwrap();
    let config = with_wire(LINES, "envelope = \"com.acme.lines@1\"");
    compile_one(&config, PLAIN, &files).unwrap();
}

#[test]
fn an_wire_round_trips_through_the_cas_wire() {
    let config = compile_one(LINES, PLAIN, &[("profiles/lines.json", ENVELOPE_PROFILE)]).unwrap();
    let mut bytes = vec![];
    ciborium::ser::into_writer(&config, &mut bytes).unwrap();
    let back: Vec<ConfigUnit> = ciborium::de::from_reader(bytes.as_slice()).unwrap();
    assert_eq!(back, config);
}

#[test]
fn an_undeclared_envelope_is_an_error_never_a_default() {
    // cli#81: an unknown envelope used to compile and generate as comline.call.
    for envelope in ["nonsense", "com.acme.lines@1"] {
        let schema = format!("@envelope = \"{envelope}\"\nprotocol P {{\n    function f();\n}}\n");
        let err = error_of("", &schema, &[]);
        assert!(err.contains(&format!("envelope `{envelope}` isn't")) || err.contains(&format!("got \"{envelope}\"")), "{envelope}: {err}");
        assert!(!err.contains("settings::forbidden"), "{err}");
    }
    let err = error_of("", "@envelope = \"com.acme.lines@1\"\nprotocol P {\n    function f();\n}\n", &[]);
    assert!(err.contains("envelope `com.acme.lines@1` isn't declared"), "{err}");

    // Declared as a format isn't declared as an envelope.
    let cbor = "wire = { declares = {\n    \"com.acme.cbor@1\" = { kind = \"format\" profile = \"cbor.json\" }\n} }\n";
    let schema = "@envelope = \"com.acme.cbor@1\"\nprotocol P {\n    function f();\n}\n";
    let err = error_of(cbor, schema, &[("cbor.json", FORMAT_PROFILE)]);
    assert!(err.contains("envelope `com.acme.cbor@1` isn't declared"), "{err}");

    // In `wire`, with no protocol to carry it, still an error.
    let err = error_of("wire = { envelope = \"com.acme.lines@1\" }\n", PLAIN, &[]);
    assert!(err.contains("`wire.envelope`: envelope `com.acme.lines@1` isn't declared"), "{err}");
    let err = error_of("wire = { format = \"com.acme.cbor@1\" }\n", PLAIN, &[]);
    assert!(err.contains("`wire.format`: format `com.acme.cbor@1` isn't declared"), "{err}");
}

#[test]
fn names_are_namespaced_and_versioned() {
    let profile = [("profiles/lines.json", ENVELOPE_PROFILE)];
    for (name, expected) in [
        ("lines@1", "bare names are reserved to official wire entries; use a namespaced name such as com.acme.lines@1"),
        ("json@1", "bare names are reserved to official wire entries"),
        ("com.acme.lines", "needs a version"),
        ("Com.Acme.Lines@1", "isn't a valid name"),
        ("com..lines@1", "isn't a valid name"),
    ] {
        let config = LINES.replace("\"com.acme.lines@1\" =", &format!("\"{name}\" ="));
        let err = error_of(&config, PLAIN, &profile);
        assert!(err.contains(expected), "{name}: {err}");
        assert!(err.contains("config::wire-declaration-name"), "{name}: {err}");
    }
    // An unquoted bare key reads the same, and is refused the same.
    let config = LINES.replace("\"com.acme.lines@1\" =", "lines@1 =");
    assert!(error_of(&config, PLAIN, &profile).contains("bare names are reserved"));
}

#[test]
fn profiles_are_read_and_checked() {
    let err = error_of(LINES, PLAIN, &[]);
    assert!(err.contains("its profile `profiles/lines.json` can't be read"), "{err}");
    assert!(err.contains("config::wire-declaration-profile"), "{err}");
    // The diagnostic points into config.idp.
    assert!(err.contains("config.idp"), "{err}");

    let err = error_of(LINES, PLAIN, &[("profiles/lines.json", "{ not json")]);
    assert!(err.contains("is malformed: it isn't a profile"), "{err}");

    let wrong_fact = ENVELOPE_PROFILE.replace("\"by_name\", \"proven_by\": [\"lines/request\"]", "\"by_magic\", \"proven_by\": []");
    let err = error_of(LINES, PLAIN, &[("profiles/lines.json", &wrong_fact)]);
    assert!(err.contains("its `calls` is `by_magic`"), "{err}");

    let err = error_of(LINES, PLAIN, &[("profiles/lines.json", &FORMAT_PROFILE.replace("com.acme.cbor@1", "com.acme.lines@1"))]);
    assert!(err.contains("declaration `com.acme.lines@1` is an envelope, but its profile `profiles/lines.json` is a format profile"), "{err}");

    let err = error_of(LINES, PLAIN, &[("profiles/lines.json", &ENVELOPE_PROFILE.replace("com.acme.lines@1", "com.acme.other@1"))]);
    assert!(err.contains("is for `com.acme.other@1`"), "{err}");

    let outside = LINES.replace("profiles/lines.json", "../lines.json");
    assert!(error_of(&outside, PLAIN, &[]).contains("must be a path inside the package"));

    let no_profile = LINES.replace("profile = \"profiles/lines.json\"", "");
    assert!(error_of(&no_profile, PLAIN, &[]).contains("needs a `profile`"));
}

#[test]
fn an_in_memory_package_cannot_read_a_profile() {
    let config = format!("congregation app\nspecification_version = 1\n{LINES}");
    let err = PackageSources::new().config(config).schema(["app"], PLAIN).compile().unwrap_err();
    assert!(err.to_string().contains("can't be read without a package directory"), "{err}");
}

/// A dependency declares a format; its dependent speaks it in `wire`.
#[cfg(feature = "deps")]
#[test]
fn a_dependent_uses_its_dependencys_format() {
    let tmp = tempfile::tempdir().unwrap();
    let cbor = r#"wire = { declares = {
    "com.acme.cbor@1" = { kind = "format" profile = "cbor.json" map = { rust = { type = "acme_cbor::Cbor" } } }
} }
"#;
    write_package(&tmp.path().join("acme"), "acme", cbor, PLAIN, &[("cbor.json", FORMAT_PROFILE)]);

    let deps = "dependencies = {\n    acme = { path = \"../acme\" }\n}\n";
    let config = format!("{deps}wire = {{ format = \"com.acme.cbor@1\" }}\n");
    write_package(&tmp.path().join("app"), "app", &config, PLAIN, &[]);
    let context = compile_package(&tmp.path().join("app")).unwrap();
    let frozen = context.config_frozen.unwrap();
    assert_eq!(comline_core::package::config::ir::frozen::wire_format(&frozen), "com.acme.cbor@1");
    // The declaration stays the dependency's.
    assert!(!frozen.iter().any(|u| matches!(u, ConfigUnit::WireDeclaration { .. })));

    // Without the dependency, the same name is undeclared.
    write_package(&tmp.path().join("alone"), "alone", "wire = { format = \"com.acme.cbor@1\" }\n", PLAIN, &[]);
    let err = format!("{:?}", compile_package(&tmp.path().join("alone")).unwrap_err());
    assert!(err.contains("format `com.acme.cbor@1` isn't declared"), "{err}");
}

/// The official wire entries are declared by the embedded `comline` package,
/// which every package sees: each name and alias works where it did, folds
/// onto the same canonical spelling, and none of the official declarations
/// land in the package's own frozen config.
#[test]
fn every_official_name_and_alias_resolves_as_before() {
    for (written, canonical) in [
        ("jsonrpc", "jsonrpc@1"),
        ("json-rpc", "jsonrpc@1"),
        ("jsonrpc-2.0", "jsonrpc@1"),
        ("jsonrpc@1", "jsonrpc@1"),
        ("comline.call@1", "comline.call@1"),
        ("comline.call@2", "comline.call@2"),
    ] {
        let config = compile_one(&format!("wire = {{ envelope = \"{written}\" }}\n"), PLAIN, &[]).unwrap();
        assert!(
            config.contains(&ConfigUnit::Wire { format: None, envelope: Some(canonical.to_string()) }),
            "{written}: {config:?}"
        );
        assert!(!config.iter().any(|u| matches!(u, ConfigUnit::WireDeclaration { .. })), "{written}: {config:?}");

        let schema = format!("@envelope = \"{written}\"\nprotocol P {{\n    function f();\n}}\n");
        compile_one("", &schema, &[]).unwrap_or_else(|e| panic!("{written}: {e:?}"));
    }
    for format in ["comline.packed@1", "json@1", "msgpack@1"] {
        let config = compile_one(&format!("wire = {{ format = \"{format}\" }}\n"), PLAIN, &[]).unwrap();
        assert!(config.contains(&ConfigUnit::Wire { format: Some(format.to_string()), envelope: None }), "{format}");
    }
    // `none` (and `@unverified`, which it needs) is `handshake.rs`'s.
    let config = compile_one("wire = { handshake = \"comline.handshake@1\" }\n", PLAIN, &[]).unwrap();
    assert!(config.contains(&ConfigUnit::Handshake("comline.handshake@1".to_string())), "{config:?}");
    compile_one("", "@handshake = \"comline.handshake@1\"\nprotocol P {\n    function f();\n}\n", &[]).unwrap();
}

/// What an unknown official-looking name is told comes from the official
/// package's declarations.
#[test]
fn an_unknown_name_lists_the_declared_official_ones() {
    let err = error_of("wire = { envelope = \"comline.call@4\" }\n", PLAIN, &[]);
    assert!(err.contains("expected one of `jsonrpc@1`, `comline.call@1`, `comline.call@2`, `comline.call@3`"), "{err}");
    let err = error_of("wire = { format = \"packed\" }\n", PLAIN, &[]);
    assert!(err.contains("expected one of `comline.packed@1`, `json@1`, `msgpack@1`"), "{err}");
}

/// Bare names are the official package's by where it comes from, not by
/// its name: a user package called `comline` is refused one like any other.
#[test]
fn a_user_package_named_comline_cannot_declare_a_bare_name() {
    let tmp = tempfile::tempdir().unwrap();
    let config = LINES.replace("\"com.acme.lines@1\" =", "\"lines@1\" =").replace("com.acme.lines@1", "lines@1");
    write_package(tmp.path(), "comline", &config, PLAIN, &[("profiles/lines.json", &ENVELOPE_PROFILE.replace("com.acme.lines@1", "lines@1"))]);
    let err = format!("{:?}", compile_package(tmp.path()).unwrap_err());
    assert!(err.contains("bare names are reserved to official wire entries"), "{err}");
}

// --- What a declared wire entry gives up (core#147) ---

use comline_core::schema::ir::frozen::unit::{FrozenUnit, Guarantee};
use comline_core::schema::ir::unverified;

const HELLO: &str = r#"wire = { declares = {
    "com.acme.hello@1" = { kind = "handshake" profile = "profiles/hello.json" }
} }
"#;

fn hello_profile(facts: &str) -> String {
    format!(r#"{{ "name": "com.acme.hello@1", "kind": "handshake", "facts": {{ {facts} }} }}"#)
}

const FULL_FACTS: &str = r#""schema_agreement": { "value": true, "proven_by": ["hello/agree", "hello/reject-schema"] },
    "wire_agreement": { "value": true, "proven_by": ["hello/agree", "hello/reject-wire"] }"#;

/// Compile one package; its protocol `P`'s frozen given-up set and the
/// schema's warning codes.
fn compile_protocol(
    config: &str,
    schema: &str,
    files: &[(&str, &str)],
) -> eyre::Result<(Vec<Guarantee>, Vec<String>)> {
    let tmp = tempfile::tempdir().unwrap();
    write_package(tmp.path(), "app", config, schema, files);
    let context = compile_package(tmp.path())?;
    let schema = context.schema_contexts[0].borrow();
    let units = schema.frozen_schema.borrow().clone().unwrap();
    let set = units
        .iter()
        .find_map(|u| match u {
            FrozenUnit::Protocol(unit_items::Protocol { name, parameters, .. }) if name == "P" => {
                Some(unverified::frozen_set(parameters).to_vec())
            }
            _ => None,
        })
        .unwrap();
    let warnings = schema.warnings.borrow().iter().map(|w| w.code.id.to_string()).collect();
    Ok((set, warnings))
}

/// What the compiled protocol `P` says why it gives up each guarantee.
fn frozen_reasons_of(config: &str, schema: &str, files: &[(&str, &str)]) -> Vec<(Guarantee, Option<String>)> {
    let tmp = tempfile::tempdir().unwrap();
    write_package(tmp.path(), "app", config, schema, files);
    let context = compile_package(tmp.path()).unwrap();
    let schema = context.schema_contexts[0].borrow();
    let units = schema.frozen_schema.borrow().clone().unwrap();
    units
        .iter()
        .find_map(|u| match u {
            FrozenUnit::Protocol(unit_items::Protocol { name, parameters, .. }) if name == "P" => Some(unverified::frozen_reasons(parameters)),
            _ => None,
        })
        .unwrap()
}

#[test]
fn wire_conformance_reads_back_its_reason_not_a_handshake() {
    let marked = "@envelope = \"com.acme.lines@1\"\n@unverified = \"lines has no vectors yet\"\nprotocol P {\n    function f();\n}\n";
    let reasons = frozen_reasons_of(LINES, marked, &[("profiles/lines.json", ENVELOPE_PROFILE)]);
    assert_eq!(reasons, [(Guarantee::WireConformance, Some("lines has no vectors yet".to_string()))]);
}

const HELLO_P: &str = "@handshake = \"com.acme.hello@1\"\nprotocol P {\n    function f();\n}\n";
const HELLO_P_MARKED: &str =
    "@handshake = \"com.acme.hello@1\"\n@unverified = \"hello checks the schema out of band\"\nprotocol P {\n    function f();\n}\n";

#[test]
fn a_custom_handshake_stating_both_facts_needs_no_marker() {
    let profile = hello_profile(FULL_FACTS);
    let (set, warnings) = compile_protocol(HELLO, HELLO_P, &[("profiles/hello.json", &profile)]).unwrap();
    assert!(set.is_empty());
    assert!(warnings.is_empty(), "{warnings:?}");

    // Its declaration carries what it establishes.
    let config = compile_one(HELLO, PLAIN, &[("profiles/hello.json", &profile)]).unwrap();
    assert!(config.iter().any(|u| matches!(
        u,
        ConfigUnit::WireDeclaration { establishes, .. }
            if establishes == &[Guarantee::SchemaAgreement, Guarantee::WireAgreement]
    )));

    // Marked anyway: nothing is given up.
    let (_, warnings) = compile_protocol(HELLO, HELLO_P_MARKED, &[("profiles/hello.json", &profile)]).unwrap();
    assert!(warnings.contains(&"unverified::nothing-given-up".to_string()), "{warnings:?}");
}

#[test]
fn a_custom_handshake_gives_up_what_its_profile_doesnt_establish() {
    // States wire agreement only; schema agreement left out.
    let profile = hello_profile(
        r#""wire_agreement": { "value": true, "proven_by": ["hello/agree", "hello/reject-wire"] }"#,
    );
    let files = [("profiles/hello.json", profile.as_str())];
    let err = format!("{:?}", compile_protocol(HELLO, HELLO_P, &files).unwrap_err());
    assert!(err.contains("unverified::missing-marker"), "{err}");
    assert!(err.contains("gives up schema agreement (handshake `com.acme.hello@1` doesn't establish it)"), "{err}");

    let (set, warnings) = compile_protocol(HELLO, HELLO_P_MARKED, &files).unwrap();
    assert_eq!(set, [Guarantee::SchemaAgreement]);
    assert_eq!(warnings, ["unverified::schema-agreement"]);

    // Stated `false` reads the same as left out.
    let profile = hello_profile(
        r#""schema_agreement": { "value": false },
    "wire_agreement": { "value": true, "proven_by": ["hello/agree"] }"#,
    );
    let (set, _) = compile_protocol(HELLO, HELLO_P_MARKED, &[("profiles/hello.json", &profile)]).unwrap();
    assert_eq!(set, [Guarantee::SchemaAgreement]);

    // States nothing: both, as `none`.
    let profile = hello_profile("");
    let (set, _) = compile_protocol(HELLO, HELLO_P_MARKED, &[("profiles/hello.json", &profile)]).unwrap();
    assert_eq!(set, [Guarantee::SchemaAgreement, Guarantee::WireAgreement]);

    // As the package's default handshake too.
    let config = with_wire(HELLO, "handshake = \"com.acme.hello@1\"");
    let bare = "protocol P {\n    function f();\n}\n";
    let err = format!("{:?}", compile_protocol(&config, bare, &[("profiles/hello.json", &profile)]).unwrap_err());
    assert!(err.contains("unverified::missing-marker"), "{err}");
}

#[test]
fn a_handshake_fact_takes_a_boolean() {
    let profile = hello_profile(r#""schema_agreement": { "value": "maybe", "proven_by": [] }"#);
    let err = error_of(HELLO, PLAIN, &[("profiles/hello.json", &profile)]);
    assert!(err.contains("its `schema_agreement` is `maybe`: expected one of `true`, `false`"), "{err}");
}

#[test]
fn an_wire_without_vectors_gives_up_wire_conformance() {
    let unmarked = "@envelope = \"com.acme.lines@1\"\nprotocol P {\n    function f();\n}\n";
    let marked = "@envelope = \"com.acme.lines@1\"\n@unverified = \"lines has no vectors yet\"\nprotocol P {\n    function f();\n}\n";
    let profile = ("profiles/lines.json", ENVELOPE_PROFILE);

    let err = format!("{:?}", compile_protocol(LINES, unmarked, &[profile]).unwrap_err());
    assert!(err.contains("unverified::missing-marker"), "{err}");
    assert!(err.contains("gives up wire conformance (envelope `com.acme.lines@1` ships no conformance vectors)"), "{err}");

    let (set, warnings) = compile_protocol(LINES, marked, &[profile]).unwrap();
    assert_eq!(set, [Guarantee::WireConformance]);
    assert_eq!(warnings, ["unverified::wire-conformance"]);

    // With vectors beside the profile, nothing is given up.
    let lines = lines_vectors();
    let with_vectors = [profile, ("profiles/lines.vectors.json", lines.as_str())];
    let (set, warnings) = compile_protocol(LINES, unmarked, &with_vectors).unwrap();
    assert!(set.is_empty());
    assert!(warnings.is_empty(), "{warnings:?}");
    let config = compile_one(LINES, PLAIN, &with_vectors).unwrap();
    assert!(config.iter().any(|u| matches!(u, ConfigUnit::WireDeclaration { has_vectors: true, .. })));

    // The package's `wire.envelope`, and a `wire.format`, count for every
    // protocol that uses them.
    let config = with_wire(LINES, "envelope = \"com.acme.lines@1\"");
    let bare = "protocol P {\n    function f();\n}\n";
    let err = format!("{:?}", compile_protocol(&config, bare, &[profile]).unwrap_err());
    assert!(err.contains("ships no conformance vectors"), "{err}");

    let cbor = "wire = { declares = {\n    \"com.acme.cbor@1\" = { kind = \"format\" profile = \"profiles/cbor.json\" }\n} format = \"com.acme.cbor@1\" }\n";
    let err = format!("{:?}", compile_protocol(cbor, bare, &[("profiles/cbor.json", FORMAT_PROFILE)]).unwrap_err());
    assert!(err.contains("format `com.acme.cbor@1` ships no conformance vectors"), "{err}");
    let vectors = vectors("format", "com.acme.cbor@1", &["cbor/all"]);
    compile_protocol(
        cbor,
        bare,
        &[("profiles/cbor.json", FORMAT_PROFILE), ("profiles/cbor.vectors.json", &vectors)],
    )
    .unwrap();
}

/// A vectors file that couldn't prove its profile kept wire conformance by
/// being there (core#430). What's checked is `comline_core::wire::vectors`'.
#[test]
fn vectors_that_prove_nothing_are_refused() {
    let empty = r#"{ "feature": "lines", "cases": [] }"#.to_string();
    let missing = vectors("envelope", "com.acme.lines@1", &["lines/request", "lines/request-binary"]);
    let of_another = vectors("envelope", "jsonrpc@1", &["lines/request", "lines/error", "lines/request-binary"]);
    for (text, expected) in [
        (empty, "it has no cases"),
        (missing, "it has no case `lines/error`, which the profile's `errors` is proven by"),
        (of_another, "its case `lines/request` is for the envelope `jsonrpc@1`, not `com.acme.lines@1`"),
        ("{}".to_string(), "it isn't a vectors file"),
    ] {
        // Whether or not a protocol uses it: a dependent might.
        let err = error_of(LINES, PLAIN, &[("profiles/lines.json", ENVELOPE_PROFILE), ("profiles/lines.vectors.json", &text)]);
        let expected = format!(
            "declaration `com.acme.lines@1`: its vectors `profiles/lines.vectors.json` can't prove its profile: {expected}"
        );
        assert!(err.contains(&expected), "{err}");
        assert!(err.contains("config::wire-declaration-vectors"), "{err}");
        assert!(err.contains("config.idp"), "{err}");
    }
}

/// What an envelope needs of a format, by their facts. Nothing here names an
/// wire entry but the fixtures: a third party's is held to the same rule.
mod format_fits_envelope {
    use super::*;

    const JSONRPC: &str = "@envelope = \"jsonrpc\"\nprotocol P {\n    function f();\n}\n";

    fn envelope_profile(payload: &str) -> String {
        format!(
            r#"{{ "name": "com.acme.lines@1", "kind": "envelope", "facts": {{
                "calls": {{ "value": "by_name", "proven_by": [] }},
                "directions": {{ "value": "both", "proven_by": [] }},
                "errors": {{ "value": "by_ordinal", "proven_by": [] }},
                "payload": {{ "value": "{payload}", "proven_by": [] }},
                "protocol": {{ "value": "named", "proven_by": [] }}
            }} }}"#
        )
    }

    fn format_profile(output: &str) -> String {
        format!(
            r#"{{ "name": "com.acme.fast@1", "kind": "format", "facts": {{
                "struct_fields": {{ "value": "by_name", "proven_by": [] }},
                "unknown_field": {{ "value": "ignored", "proven_by": [] }},
                "missing_optional": {{ "value": "absent", "proven_by": [] }},
                "enum_variants": {{ "value": "by_name", "proven_by": [] }},
                "unknown_variant": {{ "value": "rejected", "proven_by": [] }},
                "integer_width": {{ "value": "by_value", "proven_by": [] }},
                "output": {{ "value": "{output}", "proven_by": [] }}
            }} }}"#
        )
    }

    /// `com.acme.lines@1`, or `com.acme.fast@1` as `wire.format`.
    const DECLARES_LINES: &str = r#"wire = { declares = {
    "com.acme.lines@1" = { kind = "envelope" profile = "profiles/lines.json" map = { } }
} }
"#;
    const DECLARES_FAST: &str = r#"wire = { declares = {
    "com.acme.fast@1" = { kind = "format" profile = "profiles/fast.json" map = { } }
} format = "com.acme.fast@1" }
"#;
    const LINES_PROTOCOL: &str = "@envelope = \"com.acme.lines@1\"\n@unverified = \"a test\"\nprotocol P {\n    function f();\n}\n";

    const MISFIT: &str = "validation::format-doesnt-fit-envelope";

    #[test]
    fn jsonrpc_takes_json_or_its_default() {
        compile_one("wire = { format = \"json@1\" }\n", JSONRPC, &[]).unwrap();
        compile_one("", JSONRPC, &[]).unwrap();
    }

    #[test]
    fn jsonrpc_refuses_a_format_that_writes_bytes() {
        for format in ["comline.packed@1", "msgpack@1"] {
            let error = error_of(&format!("wire = {{ format = \"{format}\" }}\n"), JSONRPC, &[]);
            assert!(error.contains(MISFIT), "{format}: {error}");
            assert!(error.contains(format), "{error}");
        }
        // However the envelope is spelled or set.
        for (config, schema) in [
            ("wire = { format = \"comline.packed@1\" }\n", "@envelope = { name = \"jsonrpc@1\" }\nprotocol P {\n    function f();\n}\n"),
            ("wire = { format = \"comline.packed@1\" envelope = \"json-rpc\" }\n", "protocol P {\n    function f();\n}\n"),
        ] {
            let error = error_of(config, schema, &[]);
            assert!(error.contains(MISFIT), "{schema}: {error}");
        }
    }

    #[test]
    fn a_call_envelope_takes_any_format() {
        let protocol = "protocol P {\n    function f();\n}\n";
        for format in ["comline.packed@1", "msgpack@1", "json@1"] {
            compile_one(&format!("wire = {{ format = \"{format}\" }}\n"), protocol, &[]).unwrap();
        }
    }

    #[test]
    fn a_third_party_format_is_judged_by_what_it_writes() {
        let schema = "@envelope = \"jsonrpc\"\n@unverified = \"a test\"\nprotocol P {\n    function f();\n}\n";
        let json = format_profile("json");
        compile_one(DECLARES_FAST, schema, &[("profiles/fast.json", &json)]).unwrap();
        let bytes = format_profile("bytes");
        let error = error_of(DECLARES_FAST, schema, &[("profiles/fast.json", &bytes)]);
        assert!(error.contains(MISFIT), "{error}");
    }

    #[test]
    fn a_third_party_envelope_is_judged_by_what_it_carries() {
        let config = with_wire(DECLARES_LINES, "format = \"comline.packed@1\"");
        let opaque = envelope_profile("opaque");
        compile_one(&config, LINES_PROTOCOL, &[("profiles/lines.json", &opaque)]).unwrap();
        let json = envelope_profile("json");
        let error = error_of(&config, LINES_PROTOCOL, &[("profiles/lines.json", &json)]);
        assert!(error.contains(MISFIT), "{error}");
        let config = with_wire(DECLARES_LINES, "format = \"json@1\"");
        compile_one(&config, LINES_PROTOCOL, &[("profiles/lines.json", &json)]).unwrap();
    }

    #[test]
    fn a_profile_has_to_state_them() {
        let missing = r#"{ "name": "com.acme.lines@1", "kind": "envelope", "facts": {
            "calls": { "value": "by_name", "proven_by": [] },
            "directions": { "value": "both", "proven_by": [] },
            "errors": { "value": "by_ordinal", "proven_by": [] }
        } }"#;
        let error = error_of(DECLARES_LINES, PLAIN, &[("profiles/lines.json", missing)]);
        assert!(error.contains("doesn't state `payload`"), "{error}");
        let wrong = envelope_profile("cbor");
        let error = error_of(DECLARES_LINES, PLAIN, &[("profiles/lines.json", &wrong)]);
        assert!(error.contains("its `payload` is `cbor`"), "{error}");
    }
}

/// What a schema may ask of an envelope, by its facts: a third party's is held
/// to the same rules as the official ones.
mod envelope_facts {
    use super::*;

    const DECLARES_LINES: &str = r#"wire = { declares = {
    "com.acme.lines@1" = { kind = "envelope" profile = "profiles/lines.json" map = { } }
} }
"#;

    fn profile(calls: &str, directions: &str) -> String {
        format!(
            r#"{{ "name": "com.acme.lines@1", "kind": "envelope", "facts": {{
                "calls": {{ "value": "{calls}", "proven_by": [] }},
                "directions": {{ "value": "{directions}", "proven_by": [] }},
                "errors": {{ "value": "by_ordinal", "proven_by": [] }},
                "payload": {{ "value": "opaque", "proven_by": [] }},
                "protocol": {{ "value": "named", "proven_by": [] }}
            }} }}"#
        )
    }

    fn schema(envelope: &str, more: &str) -> String {
        format!("@envelope = {envelope}\n{more}@unverified = \"a test\"\nprotocol P {{\n    function f();\n}}\n")
    }

    const LINES: &str = "\"com.acme.lines@1\"";
    const REVERSE: &str = "validation::reverse-calls-need-envelope";

    #[test]
    fn every_fact_the_profile_states_is_frozen() {
        let profile = profile("by_name", "both");
        let config = compile_one(DECLARES_LINES, &schema(LINES, ""), &[("profiles/lines.json", &profile)]).unwrap();
        let facts = config
            .iter()
            .find_map(|unit| match unit {
                ConfigUnit::WireDeclaration { name, facts, .. } if name == "com.acme.lines@1" => Some(facts),
                _ => None,
            })
            .expect("the declaration is frozen");

        // `protocol` and `errors` too, which no field of their own carries.
        let stated: Vec<(&str, &str)> = facts.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(stated, [
            ("calls", "by_name"),
            ("directions", "both"),
            ("errors", "by_ordinal"),
            ("payload", "opaque"),
            ("protocol", "named"),
        ]);
    }

    #[test]
    fn calls_the_server_starts_go_by_directions() {
        let client = "@provider = Client\n";
        let both = profile("by_name", "both");
        compile_one(DECLARES_LINES, &schema(LINES, client), &[("profiles/lines.json", &both)]).unwrap();
        let one = profile("by_name", "one");
        let error = error_of(DECLARES_LINES, &schema(LINES, client), &[("profiles/lines.json", &one)]);
        assert!(error.contains(REVERSE), "{error}");
        assert!(error.contains("com.acme.lines@1"), "{error}");
        // Calls the client starts ask nothing of it.
        compile_one(DECLARES_LINES, &schema(LINES, ""), &[("profiles/lines.json", &one)]).unwrap();
    }

    #[test]
    fn method_names_goes_by_calls() {
        let named = "{ name = \"com.acme.lines@1\", method_names = qualified }";
        let by_name = profile("by_name", "both");
        compile_one(DECLARES_LINES, &schema(named, ""), &[("profiles/lines.json", &by_name)]).unwrap();

        let by_index = profile("by_index", "both");
        let error = error_of(DECLARES_LINES, &schema(named, ""), &[("profiles/lines.json", &by_index)]);
        assert!(error.contains("`method_names` applies to an envelope that names its calls"), "{error}");
        assert!(error.contains("com.acme.lines@1"), "{error}");

        let loud = "{ name = \"com.acme.lines@1\", method_names = loud }";
        let error = error_of(DECLARES_LINES, &schema(loud, ""), &[("profiles/lines.json", &by_name)]);
        assert!(error.contains("'method_names' must be"), "{error}");
        let other = "{ name = \"com.acme.lines@1\", colour = \"red\" }";
        let error = error_of(DECLARES_LINES, &schema(other, ""), &[("profiles/lines.json", &by_name)]);
        assert!(error.contains("`colour` isn't allowed"), "{error}");
    }
}
