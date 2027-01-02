// The envelope rename (core#341) and the stored IR: in memory everything has
// the names of specification 0.17, on disk format 3 keeps the spellings it
// was written with (`comline_core::wire::frozen`, until core#319's 3 -> 4
// step). Three ways of looking: a store the recorded CLI wrote reads back with
// the new names; a fresh build writes the old spellings; and what the
// golden files and `live_frozen` hold (every byte core writes, unchanged) is
// theirs. The recorded CLI is from after the rename (core#421), and stores the
// same spellings as the one from before it did.

use std::fs;

use comline_core::package::build::cas::objects::{Blob, Commit, EntryMode, Tree};
use comline_core::package::build::cas::ObjectStore;
use comline_core::package::config::ir::frozen::cas::blob::read_config;
use comline_core::package::config::ir::frozen::FrozenUnit as ConfigUnit;
use comline_core::schema::ir::frozen::cas::blob::blob_to_frozen_unit;
use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit, Guarantee};
use comline_core::settings::SettingsValue;

use super::corpus::{self, Built};

/// The head of a committed store, `stores/format-3/<name>`, the recorded CLI's.
fn stored_head(name: &str) -> (ObjectStore, Tree) {
    let dir = corpus::tests_dir().join("migrations/stores/format-3").join(name);
    let store = ObjectStore::at(&dir);
    let head = fs::read_to_string(dir.join("refs/heads/main")).unwrap();
    let commit = Commit::from_bytes(&store.read(&comline_core::package::build::cas::Hash::from_hex(head.trim()).unwrap()).unwrap()).unwrap();
    let tree = Tree::from_bytes(&store.read(&commit.tree).unwrap()).unwrap();
    (store, tree)
}

/// Every schema unit under `tree`'s `schema_*` trees, and the raw bytes of
/// every blob under it.
fn walk(store: &ObjectStore, tree: &Tree, schema: bool, units: &mut Vec<FrozenUnit>, raw: &mut Vec<u8>) {
    for entry in &tree.entries {
        let bytes = store.read(&entry.hash).unwrap();
        match entry.mode {
            EntryMode::Blob => {
                let blob = Blob::from_bytes(&bytes).unwrap();
                raw.extend_from_slice(&blob.content);
                if schema {
                    units.push(blob_to_frozen_unit(&blob).unwrap());
                }
            }
            _ => {
                let sub = Tree::from_bytes(&bytes).unwrap();
                walk(store, &sub, schema || entry.name.starts_with("schema_"), units, raw);
            }
        }
    }
}

fn config_of(store: &ObjectStore, tree: &Tree) -> Vec<ConfigUnit> {
    let entry = tree.entries.iter().find(|e| e.name == "config").expect("a config entry");
    read_config(store, &entry.hash).unwrap()
}

/// Every `Property` under `units`, protocols' and functions' parameters included.
fn properties(units: &[FrozenUnit]) -> Vec<(String, ConfigValue)> {
    let mut found = vec![];
    for unit in units {
        match unit {
            FrozenUnit::Property { name, value } => found.push((name.clone(), value.clone())),
            FrozenUnit::Protocol(p) => {
                found.extend(properties(&p.parameters));
                found.extend(properties(&p.functions));
            }
            FrozenUnit::Function(f) => found.extend(properties(&f.parameters)),
            _ => {}
        }
    }
    found
}

fn annotations_keys(config: &[ConfigUnit]) -> Vec<String> {
    let settings = config
        .iter()
        .find_map(|u| match u {
            ConfigUnit::Settings(dict) => Some(dict),
            _ => None,
        })
        .expect("settings");
    match settings.0.get("annotations") {
        Some(SettingsValue::Dict(annotations)) => annotations.0.keys().cloned().collect(),
        _ => vec![],
    }
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// (a) A store the CLI of format 3 wrote, in the old spellings, reads back with
/// the new names: the package's `wire` and handshake, the envelope core froze
/// into each protocol, `settings.annotations.envelope`.
#[test]
fn a_committed_store_reads_with_the_new_names() {
    let (store, tree) = stored_head("connection");
    let config = config_of(&store, &tree);
    assert!(config.contains(&ConfigUnit::Handshake("comline.handshake@2".into())), "{config:?}");
    assert!(
        config.contains(&ConfigUnit::Wire { format: Some("json@1".into()), envelope: Some("comline.call@3".into()) }),
        "{config:?}"
    );
    let keys = annotations_keys(&config);
    assert!(keys.contains(&"envelope".to_string()) && !keys.contains(&"framing".to_string()), "{keys:?}");

    let (mut units, mut raw) = (vec![], vec![]);
    walk(&store, &tree, false, &mut units, &mut raw);
    let props = properties(&units);
    assert!(props.iter().any(|(n, v)| n == "envelope" && *v == ConfigValue::Str("comline.call@3".into())), "{props:?}");
    assert!(!props.iter().any(|(n, _)| n == "framing"), "{props:?}");
    // What it read is what is on disk, in the old spellings.
    assert!(contains(&raw, "datagram@3") && !contains(&raw, "comline.call@3"));
}

/// (a) The guarantees and their keys a store holds as
/// `EncodingAgreement` and `encoding_agreement` read as `wire_agreement`.
#[test]
fn a_committed_store_reads_its_guarantees_by_their_new_names() {
    let (store, tree) = stored_head("unverified");
    let (mut units, mut raw) = (vec![], vec![]);
    walk(&store, &tree, false, &mut units, &mut raw);
    let given_up: Vec<Guarantee> = units
        .iter()
        .flat_map(|u| match u {
            FrozenUnit::Protocol(p) => p.parameters.clone(),
            _ => vec![],
        })
        .flat_map(|u| match u {
            FrozenUnit::Unverified(set) => set,
            _ => vec![],
        })
        .collect();
    assert!(given_up.contains(&Guarantee::WireAgreement), "{given_up:?}");
    let props = properties(&units);
    let unverified = props.iter().find(|(n, v)| n == "unverified" && matches!(v, ConfigValue::Dict(_))).unwrap();
    let ConfigValue::Dict(entries) = &unverified.1 else { unreachable!() };
    assert!(entries.iter().any(|(k, _)| k == "wire_agreement"), "{entries:?}");
    assert!(!entries.iter().any(|(k, _)| k == "encoding_agreement"), "{entries:?}");
    assert!(contains(&raw, "encoding_agreement") && !contains(&raw, "wire_agreement"));
}

/// (b) A fresh build of a package written with the new names writes the old
/// spellings, and none of the new ones.
#[test]
fn a_fresh_build_writes_the_old_spellings() {
    let fixture = &corpus::Fixture { name: "connection", source: "migrations/corpus/connection", package: ".", deps: false };
    let source = fs::read_to_string(corpus::tests_dir().join(fixture.source).join("config.idp")).unwrap();
    assert!(source.contains("comline.call@3") && source.contains("comline.handshake@2"));
    let built = Built::of(fixture);
    let (_, tree) = built.head();
    let (mut units, mut raw) = (vec![], vec![]);
    walk(&built.store, &tree, false, &mut units, &mut raw);
    for old in ["datagram@3", "comline@2", "framing"] {
        assert!(contains(&raw, old), "{old} is written");
    }
    for new in ["comline.call", "comline.handshake", "envelope"] {
        assert!(!contains(&raw, new), "{new} is not written");
    }
    // And reads back as it was written.
    assert!(config_of(&built.store, &tree).contains(&ConfigUnit::Handshake("comline.handshake@2".into())));
}

/// Every unit round-trips through the store with its annotations, at every
/// depth that carries them (an alias, a struct and its fields, a protocol, a
/// function and its arguments; the grammar takes none on an enum), whether they are written in
/// today's names or in the old ones a source may still write: the boundary
/// swaps the two spellings, so neither is lost.
#[test]
fn annotations_round_trip_at_every_depth_in_either_spelling() {
    use comline_core::schema::idl::parse::parse_schema;
    use comline_core::schema::ir::compiler::interpreter::incremental::IncrementalInterpreter;
    use comline_core::schema::ir::frozen::cas::blob::frozen_unit_to_blob;

    for (envelope, handshake, guarantee) in [
        ("envelope", "comline.handshake@2", "wire_agreement"),
        ("framing", "comline@2", "encoding_agreement"),
    ] {
        let source = format!(
            "@unverified({guarantee} = \"a\", bounded_size = \"b\")\ntype Blob = string\n\n\
             @unverified({guarantee} = \"a\")\nstruct Message {{\n    \
             @unverified({guarantee} = \"a\", bounded_size = \"b\")\n    body: string\n}}\n\n\
             enum Color {{\n    Red\n}}\n\n\
             @{envelope} = {{ name = \"comline.call@3\" }}\n@handshake = {{ name = \"{handshake}\", scope = \"package\" }}\n\
             @unverified = {{ schema_agreement = \"a\", {guarantee} = \"b\" }}\nprotocol Mail {{\n    \
             @unverified({guarantee} = \"a\")\n    \
             function send(@unverified({guarantee} = \"a\", bounded_size = \"b\") note: string, m: Message);\n}}\n"
        );
        let document = parse_schema(&source).unwrap_or_else(|e| panic!("{e:?}\n{source}"));
        let units = IncrementalInterpreter::check_and_from_declarations(document.0, None)
            .unwrap_or_else(|e| panic!("{e:?}\n{source}"));
        assert!(units.len() >= 4, "{units:?}");
        for unit in &units {
            let blob = frozen_unit_to_blob(unit).unwrap();
            assert_eq!(&blob_to_frozen_unit(&blob).unwrap(), unit, "{envelope}");
        }
        // Today's names are stored as before the rename.
        if envelope == "envelope" {
            let raw: Vec<u8> = units.iter().flat_map(|u| frozen_unit_to_blob(u).unwrap().content).collect();
            assert!(contains(&raw, "framing") && contains(&raw, "encoding_agreement") && contains(&raw, "comline@2"));
            assert!(!contains(&raw, "wire_agreement") && !contains(&raw, "comline.handshake"));
        }
    }
}
