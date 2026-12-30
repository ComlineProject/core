//! Named connection sets (core#301): what the conformance cases (`connection`
//! group, run by `compiler_cases`) don't say. `@connection` is read from the
//! source and never frozen, every error is collected, and each message says
//! which part of a wire entry a set can't have.

use comline_core::package::build::compile_package;
use comline_core::schema::idl::annotations::HandshakeValue;
use comline_core::schema::ir::compiler::connection_sets::ConnectionSet;
use comline_core::schema::ir::frozen::unit::FrozenUnit;
use comline_core::schema::ir::frozen::unit_items;

use crate::utils::vectors::vectors;

fn write(dir: &std::path::Path, config: &str, schema: &str) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("config.idp"),
        format!("congregation app\nspecification_version = 1\n{config}"),
    )
    .unwrap();
    std::fs::write(dir.join("src/api.ids"), schema).unwrap();
}

/// What building the package says: its error, or `None` if it built.
fn error_of(config: &str, schema: &str) -> Option<String> {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), config, schema);
    compile_package(tmp.path()).err().map(|e| format!("{e:?}"))
}

#[test]
fn connection_is_not_frozen_and_the_protocols_parameters_are_as_without_it() {
    let tmp = tempfile::tempdir().unwrap();
    let schema = "@connection = admin\nprotocol Ops {\n    function restart();\n}\n\n\
                  @connection = [admin, public]\nprotocol Health {\n    function ping();\n}\n\n\
                  @connection = public\nprotocol Chat {\n    function send();\n}\n";
    write(tmp.path(), "wire = { handshake = \"comline.handshake@2\" }\n", schema);
    let context = compile_package(tmp.path()).unwrap();

    let mut protocols = 0;
    for schema in &context.schema_contexts {
        let schema = schema.borrow();
        let frozen = schema.frozen_schema.borrow();
        for unit in frozen.iter().flatten() {
            let FrozenUnit::Protocol(unit_items::Protocol { parameters, .. }) = unit else {
                continue;
            };
            protocols += 1;
            // Neither the name (`Property`) nor a list's items (which the
            // generic freezing would make `ValidatorRef`s) are in the IR.
            for parameter in parameters {
                match parameter {
                    FrozenUnit::Property { name, .. } => assert_ne!(name, "connection"),
                    FrozenUnit::ValidatorRef(unit_items::ValidatorRef { name, .. }) => {
                        panic!("a set froze as a validator call: {name}")
                    }
                    _ => {}
                }
            }
        }
    }
    assert_eq!(protocols, 3);
}

#[test]
fn every_error_is_reported_not_the_first() {
    let schema = "@connection = Admin\nprotocol Ops {\n    function restart();\n}\n\n\
                  @connection = []\nprotocol Health {\n    function ping();\n}\n\n\
                  @connection = [public, public]\nprotocol Chat {\n    function send();\n}\n\n\
                  protocol Left {\n    function out();\n}\n";
    let config = "wire = { handshake = \"comline.handshake@2\" }\nconnections = { reports = { wire = { envelope = \"comline.call@3\" } } }\n";
    let error = error_of(config, schema).expect("the package has errors");
    for code in [
        "connection::bad-set-name",
        "connection::empty-list",
        "connection::duplicate-set",
        "connection::unassigned",
        "connection::unknown-set",
    ] {
        assert!(error.contains(code), "{code} isn't in:\n{error}");
    }
}

#[test]
fn a_refused_wire_says_whether_it_is_the_handshake_or_the_envelope() {
    let schema = "@connection = admin\nprotocol Ops {\n    function restart();\n}\n";

    let error = error_of("wire = { handshake = \"comline.handshake@1\" }\n", schema).unwrap();
    assert!(
        error.contains("connection::unsupported-wire"),
        "{error}"
    );
    assert!(error.contains("handshake `comline.handshake@1`"), "{error}");
    assert!(error.contains("whole_schema"), "{error}");

    let error = error_of(
        "wire = { handshake = \"comline.handshake@2\" envelope = \"comline.call@2\" }\n",
        schema,
    )
    .unwrap();
    assert!(
        error.contains("connection::unsupported-wire"),
        "{error}"
    );
    assert!(error.contains("envelope `comline.call@2`"), "{error}");
    assert!(error.contains("by_index"), "{error}");
}

/// A declared handshake is judged by what its profile states, as an official
/// one is, whoever writes it.
#[test]
fn a_declared_handshake_is_judged_by_what_it_states() {
    for (stated, fine) in [("per_protocol", true), ("whole_schema", false), ("", false)] {
        let fact = if stated.is_empty() {
            String::new()
        } else {
            format!(r#", "schema_comparison": {{ "value": "{stated}", "proven_by": [] }}"#)
        };
        let profile = format!(
            r#"{{ "name": "com.acme.hello@1", "kind": "handshake", "facts": {{
                "schema_agreement": {{ "value": "true", "proven_by": [] }},
                "wire_agreement": {{ "value": "true", "proven_by": [] }}{fact}
            }} }}"#
        );
        // What the package, the set and the protocol write as their handshake.
        let [hello, official] = ["com.acme.hello@1", "comline.handshake@2"].map(|name| format!("handshake = \"{name}\""));
        for (package, set, protocol) in [(&hello, "", ""), (&official, hello.as_str(), ""), (&official, hello.as_str(), hello.as_str())] {
            let tmp = tempfile::tempdir().unwrap();
            let config = format!(
                "wire = {{\n    {package}\n    declares = {{ \"com.acme.hello@1\" = {{ kind = \"handshake\" \
                 profile = \"hello.json\" }} }}\n}}\nconnections = {{ admin = {{ wire = {{ format = \"json@1\" {set} }} }} }}\n"
            );
            let own = if protocol.is_empty() { String::new() } else { format!("@{protocol}\n") };
            write(tmp.path(), &config, &format!("@connection = admin\n{own}protocol Ops {{\n    function restart();\n}}\n"));
            std::fs::write(tmp.path().join("hello.json"), &profile).unwrap();
            let cases = vectors("handshake", "com.acme.hello@1", &["hello/checks"]);
            std::fs::write(tmp.path().join("hello.vectors.json"), cases).unwrap();
            let error = compile_package(tmp.path()).err().map(|e| format!("{e:?}")).unwrap_or_default();
            let at = format!("{stated:?} as {package}, {set:?} and {protocol:?}: {error}");
            if fine {
                assert!(error.is_empty(), "{at}");
            } else {
                assert!(error.contains("set `admin` can't have the handshake `com.acme.hello@1`"), "{at}");
                assert!(error.contains("its `schema_comparison` is `whole_schema`"), "{at}");
                assert_eq!(error.contains("protocol `Ops` writes the handshake"), !protocol.is_empty(), "{at}");
            }
        }
    }
}

#[test]
fn a_bad_set_name_is_only_one_that_is_not_snake_case() {
    let named = |name: &str| {
        let schema =
            format!("@connection = {name}\nprotocol Ops {{\n    function restart();\n}}\n");
        error_of("wire = { handshake = \"comline.handshake@2\" }\n", &schema)
    };
    assert!(named("Admin").unwrap().contains("snake_case"));
    // No keyword list: a set is `<set>_connection` in generated code.
    for fine in ["public", "loop", "interface", "serve", "services"] {
        assert!(named(fine).is_none(), "{fine}");
    }
}

#[test]
fn a_set_whose_generated_name_is_taken_says_by_what() {
    let config = "wire = { handshake = \"comline.handshake@2\" }\n";
    let protocol = "@connection = public\nprotocol PublicConnection {\n    function send();\n}\n";
    let error = error_of(config, protocol).unwrap();
    assert!(error.contains("connection::name-taken"), "{error}");
    assert!(error.contains("the protocol `PublicConnection`"), "{error}");

    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        config,
        "@connection = shop\nprotocol Ops {\n    function restart();\n}\n",
    );
    std::fs::write(
        tmp.path().join("src/shop_connection.ids"),
        "struct Item {\n    id: u32\n}\n",
    )
    .unwrap();
    let error = format!("{:?}", compile_package(tmp.path()).unwrap_err());
    assert!(error.contains("connection::name-taken"), "{error}");
    assert!(error.contains("the schema `shop_connection`"), "{error}");
}

#[test]
fn a_quoted_name_is_the_annotation_value_error_and_says_to_drop_the_quotes() {
    let schema = "@connection = \"admin\"\nprotocol Ops {\n    function restart();\n}\n";
    let error = error_of("wire = { handshake = \"comline.handshake@2\" }\n", schema).unwrap();
    assert!(
        error.contains("validation::annotation-value-mismatch"),
        "{error}"
    );
    assert!(error.contains("drop the quotes"), "{error}");
}

#[test]
fn a_package_that_never_writes_it_builds_as_before() {
    let schema = "protocol Ops {\n    function restart();\n}\n";
    assert!(error_of(
        "wire = { handshake = \"comline.handshake@1\" envelope = \"comline.call@2\" }\n",
        schema
    )
    .is_none());
}

#[test]
fn a_forbidden_annotation_is_the_settings_error() {
    let schema = "@connection = admin\nprotocol Ops {\n    function restart();\n}\n";
    let config = "wire = { handshake = \"comline.handshake@2\" }\nsettings = { annotations = { connection = { allowed = false } } }\n";
    let error = error_of(config, schema).unwrap();
    assert!(error.contains("settings::forbidden"), "{error}");
}

/// Write the profile of the envelope `com.acme.{name}@1`, which a set can have
/// if its `directions` are `both`, with vectors beside it.
fn write_envelope(dir: &std::path::Path, name: &str, directions: &str) {
    let profile = format!(
        r#"{{ "name": "com.acme.{name}@1", "kind": "envelope", "facts": {{
        "calls": {{ "value": "by_id", "proven_by": [] }}, "directions": {{ "value": "{directions}", "proven_by": [] }},
        "errors": {{ "value": "by_ordinal", "proven_by": [] }}, "payload": {{ "value": "opaque", "proven_by": [] }},
        "protocol": {{ "value": "named", "proven_by": [] }}
    }} }}"#
    );
    std::fs::write(dir.join(format!("{name}.json")), profile).unwrap();
    let cases = vectors("envelope", &format!("com.acme.{name}@1"), &[&format!("{name}/all")]);
    std::fs::write(dir.join(format!("{name}.vectors.json")), cases).unwrap();
}

/// What a protocol writes of its own has to be something a set can have, and
/// what its sets have. The message says which wire entry it is, and whose.
#[test]
fn a_protocols_own_wire_has_to_be_its_sets() {
    let frames = "envelope = \"com.acme.frames@1\"";
    let symmetric = "handshake = { name = \"comline.handshake@2\" exchange = \"symmetric\" }";
    // The sets a protocol is in, what it writes, the wire of the set `public`.
    for (sets, own, public, message) in [
        ("public", "@envelope = \"comline.call@2\"", "", "writes the envelope `comline.call@2` in `@envelope`, which a set can't have: its `calls` is"),
        ("public", "@handshake = \"comline.handshake@1\"", "", "writes the handshake `comline.handshake@1` in `@handshake`, which a set can't have: its"),
        ("public", "@envelope = \"comline.call@3\"", frames, "writes the envelope `comline.call@3`, which isn't its set's: set `public` has `com.acme.frames@1`"),
        (
            "public",
            "@handshake = \"comline.handshake@2\"",
            symmetric,
            "writes the handshake `comline.handshake@2`, which isn't its set's: set `public` has `comline.handshake@2` (exchange = symmetric)",
        ),
        ("[admin, public]", "@envelope = \"comline.call@3\"", frames, "is in sets whose envelopes differ, so it can't write its own `@envelope`"),
        ("[admin, public]", "@handshake = \"comline.handshake@2\"", symmetric, "is in sets whose handshakes differ, so it can't write its own `@handshake`"),
        // A declared envelope is held to its set's as an official one is, in either form.
        ("public", "@envelope = \"com.acme.frames@1\"", "", "writes the envelope `com.acme.frames@1`, which isn't its set's: set `public` has `comline.call@3`"),
        ("public", "@envelope = { name = \"com.acme.frames@1\" }", "", "writes the envelope `com.acme.frames@1`, which isn't its set's: set `public` has `comline.call@3`"),
        ("[admin, public]", "@envelope = \"com.acme.frames@1\"", frames, "is in sets whose envelopes differ, so it can't write its own `@envelope`"),
        ("public", "@envelope = \"com.acme.frames@1\"", frames, ""),
        // An alias is the envelope it stands for.
        ("public", "@envelope = \"json-rpc\"", "", "writes the envelope `jsonrpc@1` in `@envelope`, which a set can't have: its `protocol` is"),
        // A policy is each end's own.
        ("public", "@handshake = { name = \"comline.handshake@2\", newer_consumer = refuse }", "", ""),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let config = format!(
            "wire = {{\n    handshake = \"comline.handshake@2\"\n    declares = {{ \"com.acme.frames@1\" = {{ kind = \"envelope\" \
             profile = \"frames.json\" }} }}\n}}\nsettings = {{ annotations = {{ envelope = {{ allowed = true }} }} }}\n\
             connections = {{ public = {{ wire = {{ format = \"json@1\" {public} }} }} }}\n"
        );
        write(tmp.path(), &config, &format!("@connection = {sets}\n{own}\nprotocol Ops {{\n    function restart();\n}}\n"));
        write_envelope(tmp.path(), "frames", "both");
        let error = compile_package(tmp.path()).err().map(|e| format!("{e:?}")).unwrap_or_default();
        let expected = if message.is_empty() { String::new() } else { format!("protocol `Ops` {message}") };
        assert!(error.contains(&expected) && error.is_empty() == expected.is_empty(), "{own} in {sets}: {error}");
    }
}

/// Which protocols run on a connection is read from the envelope each one
/// writes, a declared one too: only those go in a set, and all of them do.
#[test]
fn a_protocols_own_declared_envelope_says_whether_it_runs_on_a_connection() {
    // The package's envelope, what `Ops` writes, and the errors of its set.
    for (package, own, errors) in [
        ("comline.call@3", "@connection = admin\n@envelope = \"com.acme.lines@1\"", &["not-on-a-connection"][..]),
        ("comline.call@3", "@envelope = \"com.acme.lines@1\"", &[]),
        ("comline.call@1", "@connection = admin\n@envelope = \"com.acme.frames@1\"", &[]),
        ("comline.call@1", "@envelope = \"com.acme.frames@1\"", &["unassigned"]),
        // One nobody declares is refused as that, which is all there is to say of it.
        ("comline.call@3", "@connection = admin\n@envelope = \"com.acme.nothing@1\"", &[]),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let config = format!(
            "wire = {{\n    envelope = \"{package}\"\n    handshake = \"comline.handshake@2\"\n    declares = {{\n\
             \"com.acme.frames@1\" = {{ kind = \"envelope\" profile = \"frames.json\" }}\n\
             \"com.acme.lines@1\" = {{ kind = \"envelope\" profile = \"lines.json\" }}\n}}\n}}\n\
             settings = {{ annotations = {{ envelope = {{ allowed = true }} }} }}\n\
             connections = {{ admin = {{ wire = {{ envelope = \"com.acme.frames@1\" }} }} }}\n"
        );
        write(
            tmp.path(),
            &config,
            &format!(
                "{own}\nprotocol Ops {{\n    function restart();\n}}\n\n@connection = admin\n\
                 @envelope = \"com.acme.frames@1\"\nprotocol Health {{\n    function ping();\n}}\n"
            ),
        );
        write_envelope(tmp.path(), "frames", "both");
        write_envelope(tmp.path(), "lines", "one");
        let error = compile_package(tmp.path()).err().map(|e| format!("{e:?}")).unwrap_or_default();
        let said: Vec<&str> = error.split("[connection::").skip(1).filter_map(|e| e.split(']').next()).collect();
        assert_eq!(said, errors, "{own} on {package}: {error}");
        assert_eq!(error.is_empty(), errors.is_empty() && !own.contains("nothing"), "{own} on {package}: {error}");
    }
}

/// The sets a compiled package says it has: each one's name, members and wire,
/// a member written `schema::Protocol`.
fn sets_of(config: &str, schemas: &[(&str, &str)]) -> Vec<ConnectionSet> {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), config, "");
    std::fs::remove_file(tmp.path().join("src/api.ids")).unwrap();
    for (path, schema) in schemas {
        let path = tmp.path().join("src").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, schema).unwrap();
    }
    let context = compile_package(tmp.path()).unwrap();
    let sets = context.connection_sets.borrow().clone();
    sets.expect("a compiled package says its sets")
}

fn members(set: &ConnectionSet) -> Vec<String> {
    set.members.iter().map(|m| format!("{}::{}", m.namespace.join("::"), m.name)).collect()
}

const OPS_HEALTH_CHAT: &str = "@connection = [public, admin]\nprotocol Health {\n    function ping();\n}\n\n\
                               @connection = public\nprotocol Chat {\n    function send();\n}\n\n\
                               @connection = admin\nprotocol Ops {\n    function restart();\n}\n";

/// Two sets that share a protocol, and state no wire: both run on the package's.
#[test]
fn a_compiled_package_says_who_is_in_each_set() {
    let sets = sets_of("", &[("api.ids", OPS_HEALTH_CHAT)]);
    let [admin, public] = sets.as_slice() else { panic!("{sets:?}") };
    assert_eq!((admin.name.as_str(), public.name.as_str()), ("admin", "public"));
    assert_eq!(members(admin), ["api::Health", "api::Ops"]);
    assert_eq!(members(public), ["api::Health", "api::Chat"]);
    for set in [admin, public] {
        assert_eq!(set.format, "comline.packed@1");
        assert_eq!(set.envelope, "comline.call@3");
        assert_eq!(set.handshake, HandshakeValue::named("comline.handshake@2"));
    }
}

#[test]
fn protocols_of_one_name_in_two_schemas_are_two_members() {
    let ops = "@connection = admin\nprotocol Ops {\n    function restart();\n}\n";
    let sets = sets_of("", &[("api.ids", ops), ("shop/api.ids", ops)]);
    assert_eq!(sets.len(), 1);
    let mut members = members(&sets[0]);
    members.sort();
    assert_eq!(members, ["api::Ops", "shop::api::Ops"]);
}

/// What a set states is its own, part by part, and the rest is the package's.
#[test]
fn a_set_takes_from_the_package_what_it_does_not_state() {
    let config = "wire = { format = \"msgpack@1\" handshake = \"comline.handshake@2\" }\n\
                  connections = { admin = { wire = { format = \"json@1\" \
                  handshake = { name = \"comline.handshake@2\" exchange = \"symmetric\" } } } }\n";
    let sets = sets_of(config, &[("api.ids", OPS_HEALTH_CHAT)]);
    let [admin, public] = sets.as_slice() else { panic!("{sets:?}") };
    assert_eq!((admin.format.as_str(), public.format.as_str()), ("json@1", "msgpack@1"));
    assert_eq!((admin.envelope.as_str(), public.envelope.as_str()), ("comline.call@3", "comline.call@3"));
    assert_eq!(admin.handshake.params.get("exchange").map(String::as_str), Some("symmetric"));
    assert!(public.handshake.params.is_empty());
    // A protocol in both runs each set's.
    for set in [admin, public] {
        assert!(set.members.iter().all(|m| m.handshake == set.handshake), "{set:?}");
    }
}

/// The package's own wire may be one no set can have, once every set states its
/// own.
#[test]
fn a_sets_own_wire_is_not_the_packages() {
    let config = "wire = { envelope = \"comline.call@2\" handshake = \"comline.handshake@1\" }\n\
                  connections = { admin = { wire = { envelope = \"comline.call@3\" handshake = \"comline.handshake@2\" } } }\n";
    let sets = sets_of(config, &[("api.ids", "@connection = admin\nprotocol Ops {\n    function restart();\n}\n")]);
    assert_eq!(sets[0].envelope, "comline.call@3");
    assert_eq!(sets[0].handshake.name, "comline.handshake@2");
}

#[test]
fn a_member_keeps_the_policies_it_writes() {
    let schema = "@connection = admin\n@handshake = { name = \"comline.handshake@2\", scope = \"protocol\" }\n\
                  protocol Ops {\n    function restart();\n}\n\n\
                  @connection = admin\nprotocol Health {\n    function ping();\n}\n";
    let sets = sets_of("", &[("api.ids", schema)]);
    let [ops, health] = sets[0].members.as_slice() else { panic!("{sets:?}") };
    assert_eq!(ops.handshake.param("scope"), Some("protocol"));
    assert_eq!(health.handshake, sets[0].handshake);
}

#[test]
fn a_package_without_sets_says_it_has_none() {
    assert_eq!(sets_of("", &[("api.ids", "protocol Ops {\n    function restart();\n}\n")]), []);
}

const OPS: &str = "@connection = admin\nprotocol Ops {\n    function restart();\n}\n";
const ALLOW: &str = "settings = { annotations = { unverified = { allowed = true } } }\n";
const WARN: &str = "handshake = { name = \"comline.handshake@2\" same_version_differs = \"warn\" }";

/// `connections` with one set, `admin`: its own `wire`, and what is beside it.
fn admin(wire: &str, beside: &str) -> String {
    format!("connections = {{ admin = {{ wire = {{ {wire} }} {beside} }} }}\n")
}

/// The codes of the warnings a package that builds has.
fn warnings_of(config: &str, schema: &str) -> Vec<String> {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), config, schema);
    let context = compile_package(tmp.path()).unwrap_or_else(|e| panic!("{config}: {e:?}"));
    let schemas = context.schema_contexts.iter();
    schemas.flat_map(|s| s.borrow().warnings.borrow().iter().map(|w| w.code.id.to_string()).collect::<Vec<_>>()).collect()
}

/// What the package's `wire` can't give up in silence, a set's can't either
/// (core#444).
#[test]
fn what_a_sets_own_wire_gives_up_needs_a_reason_beside_it() {
    let error = error_of(&format!("{ALLOW}{}", admin(WARN, "")), OPS).expect("it has no reason");
    assert!(error.contains("unverified::missing-marker"), "{error}");
    assert!(error.contains("set `admin`'s own `wire` gives up version honesty"), "{error}");
    assert!(error.contains("same_version_differs = warn"), "{error}");

    for reason in ["unverified = \"the console is redeployed first\"", "unverified = { version_honesty = \"redeployed first\" }"] {
        let config = format!("{ALLOW}{}", admin(WARN, reason));
        assert_eq!(warnings_of(&config, OPS), ["unverified::version-honesty"], "{reason}");
    }
}

/// The reason goes beside the set, whose setting it is about: one on a member
/// or for the package is about something else.
#[test]
fn only_the_sets_own_reason_covers_its_wire() {
    let marked = format!("@unverified = \"trusted\"\n{OPS}");
    let package = "unverified = \"trusted\"\n";
    for (config, schema) in [("", marked.as_str()), (package, OPS)] {
        let error = error_of(&format!("{ALLOW}{config}{}", admin(WARN, "")), schema).expect("the set has no reason");
        assert!(error.contains("unverified::missing-marker"), "{error}");
        assert!(error.contains("set `admin`'s own `wire`"), "{error}");
    }
}

/// What a set takes from the package's `wire` is the package's to acknowledge.
#[test]
fn what_a_set_takes_from_the_package_is_the_packages() {
    let wire = format!("{ALLOW}wire = {{ {WARN} }}\n");
    let set = admin("format = \"json@1\"", "");
    let error = error_of(&format!("{wire}{set}"), OPS).expect("the package has no reason");
    assert!(error.contains("protocol `Ops` gives up version honesty"), "{error}");
    assert!(!error.contains("set `admin`"), "{error}");
    let warnings = warnings_of(&format!("{wire}unverified = \"redeployed first\"\n{set}"), OPS);
    assert_eq!(warnings, ["unverified::version-honesty"]);
}

#[test]
fn a_sets_reason_is_held_to_the_packages_gate_and_strict_mode() {
    let plain = admin(WARN, "unverified = \"redeployed first\"");
    let error = error_of(&plain, OPS).expect("it isn't allowed");
    assert!(error.contains("annotations.unverified.allowed"), "{error}");
    assert!(error.contains("connections.admin.unverified"), "{error}");

    let strict = "settings = { annotations = { unverified = { allowed = true strict = true } } }\n";
    let error = error_of(&format!("{strict}{plain}"), OPS).expect("it isn't keyed");
    assert!(error.contains("unverified::strict-keyed"), "{error}");
    assert!(error.contains("version_honesty = \"redeployed first\""), "{error}");
    let keyed = admin(WARN, "unverified = { version_honesty = \"redeployed first\" }");
    assert!(error_of(&format!("{strict}{keyed}"), OPS).is_none());
}

#[test]
fn a_sets_reasons_have_to_be_about_what_it_gives_up() {
    let with = |wire: &str, reasons: &str| format!("{ALLOW}{}", admin(wire, &format!("unverified = {reasons}")));
    for (reasons, code) in [
        ("{ schema_agreement = \"by contract\" }", "unverified::missing-guarantee"),
        ("{ version_honesty = \"\" }", "unverified::missing-reason"),
        ("\"\"", "unverified::missing-reason"),
        ("{ version_honest = \"by contract\" }", "unverified::unknown-guarantee"),
        ("{ version_honesty = \"by contract\" bounded_size = \"small\" }", "unverified::wrong-scope"),
    ] {
        let error = error_of(&with(WARN, reasons), OPS).unwrap_or_else(|| panic!("{reasons} built"));
        assert!(error.contains(code), "{reasons}: {error}");
    }
    let extra = "{ version_honesty = \"by contract\" schema_agreement = \"by contract\" }";
    assert_eq!(warnings_of(&with(WARN, extra), OPS), ["unverified::not-given-up", "unverified::version-honesty"]);
    let json = "format = \"json@1\"";
    assert_eq!(warnings_of(&with(json, "\"by contract\""), OPS), ["unverified::nothing-given-up"]);
    assert_eq!(warnings_of(&with(json, "{ version_honesty = \"by contract\" }"), OPS), ["unverified::not-given-up"]);
}

/// A custom format or envelope without vectors, and a custom handshake that
/// doesn't establish agreement, in a set's own wire.
#[test]
fn a_custom_wire_entry_of_a_set_is_judged_as_the_packages_is() {
    let fact = |name: &str, value: &str| format!(r#""{name}": {{ "value": "{value}", "proven_by": [] }}"#);
    let envelope = [
        fact("calls", "by_id"),
        fact("directions", "both"),
        fact("errors", "by_ordinal"),
        fact("payload", "opaque"),
        fact("protocol", "named"),
    ]
    .join(", ");
    let handshake = fact("schema_comparison", "per_protocol");
    let format = [
        fact("struct_fields", "by_name"),
        fact("unknown_field", "ignored"),
        fact("missing_optional", "absent"),
        fact("enum_variants", "by_name"),
        fact("unknown_variant", "rejected"),
        fact("integer_width", "by_value"),
        fact("output", "bytes"),
    ]
    .join(", ");
    for (kind, facts, gives_up) in [
        ("format", format, "wire conformance"),
        ("envelope", envelope, "wire conformance"),
        ("handshake", handshake, "schema agreement and wire agreement"),
    ] {
        let config = |beside: &str| {
            format!(
                "{ALLOW}wire = {{ declares = {{ \"com.acme.own@1\" = {{ kind = \"{kind}\" profile = \"own.json\" }} }} }}\n{}",
                admin(&format!("{kind} = \"com.acme.own@1\""), beside)
            )
        };
        let build = |beside: &str| {
            let tmp = tempfile::tempdir().unwrap();
            write(tmp.path(), &config(beside), OPS);
            let profile = format!(r#"{{ "name": "com.acme.own@1", "kind": "{kind}", "facts": {{ {facts} }} }}"#);
            std::fs::write(tmp.path().join("own.json"), profile).unwrap();
            compile_package(tmp.path()).err().map(|e| format!("{e:?}"))
        };
        let error = build("").unwrap_or_else(|| panic!("the {kind} built"));
        assert!(error.contains("unverified::missing-marker"), "{kind}: {error}");
        assert!(error.contains(&format!("set `admin`'s own `wire` gives up {gives_up}")), "{kind}: {error}");
        assert_eq!(build("unverified = \"ours\""), None, "{kind}");
    }
}

/// Neither the sets nor their reasons are in the frozen IR (core#302).
#[test]
fn a_sets_reason_is_not_frozen() {
    let frozen = |config: &str, schema: &str| {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), config, schema);
        let context = compile_package(tmp.path()).unwrap();
        let units = context.schema_contexts[0].borrow().frozen_schema.borrow().clone();
        (units, context.config_frozen)
    };
    let handshake = "wire = { handshake = \"comline.handshake@2\" }\n";
    let set = admin(WARN, "unverified = \"redeployed first\"");
    assert_eq!(
        format!("{:?}", frozen(&format!("{ALLOW}{handshake}{set}"), OPS)),
        format!("{:?}", frozen(&format!("{ALLOW}{handshake}"), OPS)),
    );
}
