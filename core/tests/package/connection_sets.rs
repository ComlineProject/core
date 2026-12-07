//! Named connection sets (core#301): what the conformance cases (`connection`
//! group, run by `compiler_cases`) don't say. `@connection` is read from the
//! source and never frozen, every error is collected, and each message says
//! which part of a wire entry a set can't have.

use comline_core::package::build::compile_package;
use comline_core::schema::ir::frozen::unit::FrozenUnit;
use comline_core::schema::ir::frozen::unit_items;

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
