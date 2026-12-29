//! The package's `wire = { format, envelope }`: the envelope a protocol without
//! `@envelope` gets (else `comline.call@2`), frozen into each protocol it reaches,
//! and the format its generated code speaks (else `comline.packed@1`).

use comline_core::package::build::PackageSources;
use comline_core::package::config::ir::frozen::{self as config_ir, FrozenUnit as ConfigUnit};
use comline_core::schema::ir::frozen::unit_items;
use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};

const SCHEMA: &str = "protocol Plain {\n    function f();\n}\n\n\
                      struct S {\n    a: u32\n}\n";

fn config(wire: Option<&str>, extra: &str) -> String {
    let line = wire.map(|w| format!("wire = {w}\n")).unwrap_or_default();
    format!(
        "congregation app\nspecification_version = 1\n{line}\n\
         code_generation = {{\n    languages = {{\n        rust#1.70.0 = {{}}\n    }}\n}}\n{extra}"
    )
}

type Compiled = (Vec<FrozenUnit>, Vec<ConfigUnit>);

fn compile_with(wire: Option<&str>, extra: &str, schema: &str) -> eyre::Result<Compiled> {
    let ctx = PackageSources::new().config(config(wire, extra)).schema(["app"], schema).compile()?;
    let config = ctx.config_frozen.clone().unwrap();
    let schema = ctx.schema_contexts[0].borrow();
    let units = schema.frozen_schema.borrow().clone().unwrap();
    Ok((units, config))
}

fn compile(wire: Option<&str>, schema: &str) -> eyre::Result<Compiled> {
    compile_with(wire, "", schema)
}

/// A protocol's `@envelope`, as frozen.
fn envelope_of(units: &[FrozenUnit], protocol: &str) -> Option<String> {
    units.iter().find_map(|u| match u {
        FrozenUnit::Protocol(unit_items::Protocol { name, parameters, .. }) if name == protocol => {
            Some(parameters.iter().find_map(|p| match p {
                FrozenUnit::Property { name, value: ConfigValue::Str(v) } if name == "envelope" => Some(v.clone()),
                _ => None,
            }))
        }
        _ => None,
    })?
}

#[test]
fn nothing_declared_means_packed_on_call3_frozen_in() {
    let (units, config) = compile(None, SCHEMA).unwrap();
    assert_eq!(envelope_of(&units, "Plain").as_deref(), Some("comline.call@3"));
    assert_eq!(config_ir::wire_format(&config), "comline.packed@1");
    assert_eq!(config_ir::wire_envelope(&config), "comline.call@3");

    // Writing the default out changes no schema IR.
    let (explicit, config) =
        compile(Some("{ format = \"comline.packed@1\" envelope = \"comline.call@3\" }"), SCHEMA).unwrap();
    assert_eq!(envelope_of(&explicit, "Plain").as_deref(), Some("comline.call@3"));
    assert_eq!(config_ir::wire(&config), (Some("comline.packed@1"), Some("comline.call@3")));
}

/// `comline.call@2`, the default before `comline.call@3`, is what an absent
/// `@envelope` means: a package that states it keeps the IR it had.
#[test]
fn call2_stated_stays_implicit() {
    let (units, config) =
        compile(Some("{ format = \"comline.packed@1\" envelope = \"comline.call@2\" }"), SCHEMA).unwrap();
    assert_eq!(envelope_of(&units, "Plain"), None);
    assert_eq!(config_ir::wire(&config), (Some("comline.packed@1"), Some("comline.call@2")));
}

#[test]
fn the_package_envelope_is_frozen_into_protocols_without_their_own() {
    let schema = format!("{SCHEMA}\n@envelope = \"comline.call@2\"\nprotocol Own {{\n    function g();\n}}\n");
    let allow = "settings = { annotations = { envelope = { allowed = true } } }\n";
    let (units, _) = compile_with(Some("{ envelope = \"comline.call@1\" }"), allow, &schema).unwrap();
    // Canonical: `comline.call@1` is a spelling of `comline.call`.
    assert_eq!(envelope_of(&units, "Plain").as_deref(), Some("comline.call@1"));
    assert_eq!(envelope_of(&units, "Own").as_deref(), Some("comline.call@2"));
    let s = units.iter().find(|u| matches!(u, FrozenUnit::Struct(unit_items::Struct { name, .. }) if name == "S"));
    assert!(matches!(s, Some(FrozenUnit::Struct(unit_items::Struct { parameters, .. })) if parameters.is_empty()));
}

#[test]
fn the_package_envelope_isnt_held_to_the_envelope_gate() {
    // `@envelope` is forbidden by default; the package's own choice isn't
    // an annotation in a schema, so it goes through.
    let (units, _) = compile(Some("{ envelope = \"jsonrpc\" }"), SCHEMA).unwrap();
    assert_eq!(envelope_of(&units, "Plain").as_deref(), Some("jsonrpc@1"));
}

#[test]
fn a_declared_format_other_than_json_is_refused_next_to_jsonrpc() {
    let err = compile(Some("{ format = \"comline.packed@1\" envelope = \"jsonrpc\" }"), SCHEMA)
        .unwrap_err()
        .to_string();
    assert!(err.contains("protocol `Plain` uses the envelope `jsonrpc@1`, which carries json"), "{err}");
    assert!(err.contains("`wire.format = \"comline.packed@1\"`"), "{err}");

    compile(Some("{ format = \"json@1\" envelope = \"jsonrpc\" }"), SCHEMA).unwrap();
    // Left out, the format applies to the other protocols only.
    compile(Some("{ envelope = \"jsonrpc\" }"), SCHEMA).unwrap();
}

#[test]
fn wire_entries_are_checked() {
    for (wire, expected) in [
        ("{ format = \"packed\" }", "wire format `packed` isn't known"),
        ("{ envelope = \"comline.call@4\" }", "envelope `comline.call@4` isn't known"),
        ("{ codec = \"json@1\" }", "`codec` isn't allowed in 'wire'"),
        ("{ format = \"json@1\" format = \"comline.packed@1\" }", "`format` is set twice in 'wire'"),
        ("\"comline.packed@1\"", "'wire' should be a dictionary"),
    ] {
        let err = format!("{:?}", compile(Some(wire), SCHEMA).unwrap_err());
        assert!(err.contains(expected), "{wire}: {err}");
    }
}
