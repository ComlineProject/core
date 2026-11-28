// How deep a configuration value may nest (core#268; `config_value::
// MAX_VALUE_DEPTH`). A value is stored as CBOR, and the decoder reads 256
// arrays and maps nested in one another and no more, so a value deeper than
// that could be written and never read back (the build left objects no ref
// reached). Both parsers refuse past 64 levels, with a diagnostic, and the
// encoders refuse what the decoder would. What was seen before, per level
// count, on a build of a package with the value in `config.idp`'s `settings`
// and in a schema's dotted `settings` key:
//
//     10, 100        built, and the store reads back
//     300            `CBOR decode failed: RecursionLimitExceeded`, objects
//                    written and no ref; and a stack overflow in the parser
//                    on a 1 MiB stack (a thread's, a wasm build's)
//     1000, 10000    the same, and on an 8 MiB stack too, at about 3000
//                    (`config.idp`) and 10000 (a schema's key)

use std::fs;
use std::path::Path;

use comline_core::config_value::MAX_VALUE_DEPTH;
use comline_core::package::build::build;
use comline_core::package::build::cas::migrate::Engine;
use comline_core::package::build::cas::storage::{from_cbor, to_cbor};
use comline_core::package::config::ir::frozen::FrozenUnit as LiveConfigUnit;
use comline_core::schema::ir::frozen::unit::ConfigValue as LiveValue;
use comline_core::settings::{SettingsDict as LiveDict, SettingsValue as LiveSettingsValue};
use comline_ir_formats::v3::codec::{self, MAX_DECODE_DEPTH};
use comline_ir_formats::v3::types::{
    ConfigUnit, ConfigValue, FrozenArgument, SchemaUnit, SettingsDict, SettingsValue,
};
use tempfile::TempDir;

const ID: &str = "id = \"00000000000000000000000000000001\"";

/// A package whose `config.idp` has `settings` nested `levels` dictionaries.
fn config_package(levels: usize) -> TempDir {
    let mut value = "1".to_string();
    for _ in 0..levels {
        value = format!("{{ a = {value} }}");
    }
    package(
        &format!("congregation p\n{ID}\nspecification_version = 1\nsettings = {value}\n"),
        "",
    )
}

/// A package whose schema has a `settings` key of `segments` segments.
fn schema_package(segments: usize) -> TempDir {
    let key = vec!["a"; segments].join(".");
    package(
        &format!("congregation p\n{ID}\nspecification_version = 1\n"),
        &format!("settings {{\n    {key} = 1\n}}\n"),
    )
}

fn package(config: &str, schema: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("config.idp"), config).unwrap();
    fs::write(
        dir.path().join("src/s0.ids"),
        format!("{schema}struct S {{\n    f: char[max 8]\n}}\n"),
    )
    .unwrap();
    dir
}

/// Nothing of a store: no objects, no ref.
fn no_store(root: &Path) -> bool {
    let has_entries =
        |dir: &Path| fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some());
    !root.join(".comline/refs/heads/main").exists() && !has_entries(&root.join(".comline/objects"))
}

#[test]
fn a_value_at_the_limit_is_built_and_read_back() {
    for dir in [
        config_package(MAX_VALUE_DEPTH),
        schema_package(MAX_VALUE_DEPTH),
    ] {
        build(dir.path()).expect("a value at the limit builds");
        Engine::current()
            .verify(dir.path())
            .expect("and the store reads back");
    }
}

#[test]
fn a_value_past_the_limit_is_refused_by_both_parsers_and_nothing_is_written() {
    for levels in [MAX_VALUE_DEPTH + 1, 100, 300, 1000, 10_000] {
        for (what, dir) in [
            ("config.idp", config_package(levels)),
            ("a schema", schema_package(levels)),
        ] {
            let error = build(dir.path())
                .map(|_| ())
                .expect_err(&format!("{levels} levels in {what}"));
            let error = format!("{error:#}");
            assert!(
                error.contains("parse::value-too-deep"),
                "{levels} levels in {what}: {error}"
            );
            assert!(
                no_store(dir.path()),
                "{levels} levels in {what} left a store"
            );
        }
    }
}

#[test]
fn the_parsers_stay_within_a_small_stack() {
    // What a thread of an editor, or a wasm build, has.
    std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(|| {
            for levels in [300, 10_000] {
                assert!(build(config_package(levels).path()).is_err());
                assert!(build(schema_package(levels).path()).is_err());
            }
            build(config_package(MAX_VALUE_DEPTH).path()).unwrap();
        })
        .unwrap()
        .join()
        .expect("no stack overflow on 1 MiB");
}

// ---------- the encoders ----------

fn frozen_value(levels: usize) -> ConfigValue {
    (0..levels).fold(ConfigValue::Integer(1), |inner, _| {
        ConfigValue::Dict(vec![("a".into(), inner)])
    })
}

fn live_value(levels: usize) -> LiveValue {
    (0..levels).fold(LiveValue::Integer(1), |inner, _| {
        LiveValue::Dict(vec![("a".into(), inner)])
    })
}

fn frozen_settings(levels: usize) -> SettingsDict {
    (0..levels).fold(SettingsDict(Default::default()), |inner, _| {
        let mut dict = SettingsDict(Default::default());
        dict.0.insert(
            "a".into(),
            if inner.0.is_empty() {
                SettingsValue::Integer(1)
            } else {
                SettingsValue::Dict(inner)
            },
        );
        dict
    })
}

fn live_settings(levels: usize) -> LiveDict {
    (0..levels).fold(LiveDict::default(), |inner, _| {
        let mut dict = LiveDict::default();
        dict.0.insert(
            "a".into(),
            if inner.0.is_empty() {
                LiveSettingsValue::Integer(1)
            } else {
                LiveSettingsValue::Dict(inner)
            },
        );
        dict
    })
}

/// A `Property` holding `value`, as deep in a unit as the format puts one: in
/// a function's `parameters`, in a protocol's `functions`.
fn deepest_property(value: ConfigValue) -> SchemaUnit {
    SchemaUnit::Protocol {
        docstring: String::new(),
        parameters: vec![],
        name: "P".into(),
        functions: vec![SchemaUnit::Function {
            docstring: String::new(),
            parameters: vec![SchemaUnit::Property {
                name: "p".into(),
                value,
            }],
            name: "f".into(),
            arguments: Vec::<FrozenArgument>::new(),
            _return: None,
            throws: vec![],
            span: (0, 0),
        }],
        span: (0, 0),
    }
}

#[test]
fn the_arithmetic_of_the_limit() {
    let depth = |bytes: Vec<u8>| codec::depth(&bytes);
    // Three arrays and maps a level of a `ConfigValue`, one for the value at
    // the bottom, two around a config unit's, and eight around a property's
    // in a function in a protocol.
    let unverified = vec![ConfigUnit::Unverified(frozen_value(MAX_VALUE_DEPTH))];
    assert_eq!(
        depth(codec::encode(&unverified).unwrap()),
        3 * MAX_VALUE_DEPTH + 1 + 2
    );
    let worst = codec::encode(&deepest_property(frozen_value(MAX_VALUE_DEPTH))).unwrap();
    assert_eq!(depth(worst), 3 * MAX_VALUE_DEPTH + 1 + 8);
    assert_eq!(3 * MAX_VALUE_DEPTH + 1 + 8, 201);
    // Two a level of a `SettingsDict`, and two around it in a config.
    let settings = vec![ConfigUnit::Settings(frozen_settings(MAX_VALUE_DEPTH))];
    assert_eq!(
        depth(codec::encode(&settings).unwrap()),
        2 * MAX_VALUE_DEPTH + 2
    );
    assert!(
        3 * MAX_VALUE_DEPTH + 1 + 8 + 50 < MAX_DECODE_DEPTH,
        "clearly under"
    );
}

#[test]
fn a_value_at_the_limit_round_trips_through_the_frozen_and_the_live_codec() {
    let frozen = vec![ConfigUnit::Unverified(frozen_value(MAX_VALUE_DEPTH))];
    let live = vec![LiveConfigUnit::Unverified(live_value(MAX_VALUE_DEPTH))];
    let bytes = codec::encode(&frozen).unwrap();
    assert_eq!(
        to_cbor(&live).unwrap(),
        bytes,
        "the two write the same bytes"
    );
    assert_eq!(
        codec::decode::<Vec<ConfigUnit>>("config", &bytes).unwrap(),
        frozen
    );
    assert_eq!(from_cbor::<Vec<LiveConfigUnit>>(&bytes).unwrap(), live);

    let frozen = vec![ConfigUnit::Settings(frozen_settings(MAX_VALUE_DEPTH))];
    let live = vec![LiveConfigUnit::Settings(live_settings(MAX_VALUE_DEPTH))];
    let bytes = codec::encode(&frozen).unwrap();
    assert_eq!(to_cbor(&live).unwrap(), bytes);
    assert_eq!(
        codec::decode::<Vec<ConfigUnit>>("config", &bytes).unwrap(),
        frozen
    );
    assert_eq!(from_cbor::<Vec<LiveConfigUnit>>(&bytes).unwrap(), live);

    let unit = deepest_property(frozen_value(MAX_VALUE_DEPTH));
    let bytes = codec::encode(&unit).unwrap();
    assert_eq!(codec::decode::<SchemaUnit>("unit", &bytes).unwrap(), unit);
}

#[test]
fn the_encoders_refuse_what_the_decoder_would_and_only_that() {
    // The decoder reads 256 arrays and maps nested in one another. A
    // `ConfigValue` in a config unit is `3 * levels + 3` of them: 84 levels
    // are 255 and are read, 85 are 258 and are not. A `SettingsDict` is
    // `2 * levels + 2`: 127 are 256, 128 are 258.
    let unverified = |levels| vec![ConfigUnit::Unverified(frozen_value(levels))];
    let bytes = codec::encode(&unverified(84)).unwrap();
    assert!(codec::decode::<Vec<ConfigUnit>>("config", &bytes).is_ok());
    let refused = codec::encode(&unverified(85)).unwrap_err().to_string();
    assert!(
        refused.contains("258") && refused.contains("never read back"),
        "{refused}"
    );

    let settings = |levels| vec![ConfigUnit::Settings(frozen_settings(levels))];
    let bytes = codec::encode(&settings(127)).unwrap();
    assert!(codec::decode::<Vec<ConfigUnit>>("config", &bytes).is_ok());
    assert!(codec::encode(&settings(128)).is_err());

    // The live encoder, the same way, with an error and not a panic.
    let live = |levels| vec![LiveConfigUnit::Unverified(live_value(levels))];
    assert!(from_cbor::<Vec<LiveConfigUnit>>(&to_cbor(&live(84)).unwrap()).is_ok());
    let error = to_cbor(&live(85)).unwrap_err().to_string();
    assert!(
        error.contains("CBOR encode failed") && error.contains("never read back"),
        "{error}"
    );
    let live = |levels| vec![LiveConfigUnit::Settings(live_settings(levels))];
    assert!(from_cbor::<Vec<LiveConfigUnit>>(&to_cbor(&live(127)).unwrap()).is_ok());
    assert!(to_cbor(&live(128)).is_err());

    // Deep and far past it, without a stack of its own to overflow: the
    // encoder is serde's, which recurses, so only how deep the scan goes is
    // checked here, on bytes.
    let mut deep = vec![0x81; 100_000];
    deep.push(0x01);
    assert!(codec::check_depth(&deep).is_err());
}
