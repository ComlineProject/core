//! What the `store_migrate` target checks of the IR migration engine
//! (core#268, `docs/proposals/ir-migrations/proof.md`, "A fuzz target").
//!
//! A version's root tree holds blobs, each with a [`Role`] its place in the
//! tree gives it. Bytes for a role are either arbitrary ([`bytes`]) or
//! encoded from a value the fuzzer drew of the frozen types ([`values`],
//! which covers what no real build produces). Either way, bytes that decode
//! under the format's codec are made into a one-version store, run through
//! the engine's chain and read back; bytes that don't decode must be
//! refused, never panic.
//!
//! Only the real formats are reachable from here (format 3 today). Formats
//! that exist in the test tree only (core#268, step 1.4) are not, which is
//! fine: they are proved by the harness, with their own steps. A format that
//! becomes the target needs its codec added to [`through_the_chain`], which
//! says so by failing until it is.

use std::fmt::Debug;
use std::fs;
use std::path::Path;

use ciborium::value::Value;
use comline_core::config_value::MAX_VALUE_DEPTH;
use comline_core::package::build::cas::migrate::{
    Consent, Container, Engine, Format, MemObjects, MigrateOptions, Migrated, Sink, V3,
};
use comline_core::package::build::cas::objects::{Commit, EntryMode, Tree};
use comline_core::package::build::cas::storage::Hash;
use comline_core::package::build::cas::{update_ref, ObjectStore, REF_HEAD_MAIN_FILENAME};
use comline_ir_formats::v3::codec;
use comline_ir_formats::v3::types::{ConfigUnit, FrozenDocs, History, ProducedBy, SchemaUnit, UnknownRecord};
use libfuzzer_sys::arbitrary::{self, Arbitrary, Unstructured};
use serde::de::DeserializeOwned;
use serde::Serialize;

/// The format the codecs here read and write.
pub const FORMAT: u32 = comline_ir_formats::v3::FORMAT;

/// What a blob of a version is, by where the tree puts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// A frozen unit of a `schema_<n>` tree.
    Unit,
    Config,
    Docs,
    Facts,
    Unknown,
    ProducedBy,
    /// A dependency's `dependency_configs`.
    DependencyConfigs,
    /// A dependency's `manifest`: text, not decoded.
    Manifest,
    /// A blob this comline has no role for, kept as it is.
    Opaque,
}

/// Every role, in the order the first byte of an input picks one (and the
/// seeds, `bin/store_seeds.rs`, write it).
pub const ROLES: [Role; 9] = [
    Role::Unit,
    Role::Config,
    Role::Docs,
    Role::Facts,
    Role::Unknown,
    Role::ProducedBy,
    Role::DependencyConfigs,
    Role::Manifest,
    Role::Opaque,
];

impl Role {
    /// The number the first byte of a seed holds for this role.
    pub fn index(self) -> u8 {
        ROLES.iter().position(|role| *role == self).expect("a role") as u8
    }

    /// Where the blob is in a root tree: the directory it is in, and its name.
    fn place(self) -> (Option<&'static str>, &'static str) {
        match self {
            Role::Unit => (Some("schema_0"), "unit_0"),
            Role::Config => (None, "config"),
            Role::Docs => (None, "docs"),
            Role::Facts => (None, "facts"),
            Role::Unknown => (None, "unknown"),
            Role::ProducedBy => (None, "produced_by"),
            Role::DependencyConfigs => (Some("dep_x"), "dependency_configs"),
            Role::Manifest => (Some("dep_x"), "manifest"),
            Role::Opaque => (None, "extra"),
        }
    }

    /// Whether `content` is a value of the type this role holds, by the
    /// format's codec. A blob that is kept as it is always is.
    pub fn decodes(self, content: &[u8]) -> bool {
        match self {
            Role::Unit => codec::decode_unit(content).is_ok(),
            Role::Config => codec::decode_config(content).is_ok(),
            Role::Docs => codec::decode_docs(content).is_ok(),
            Role::Facts => codec::decode_history(content).is_ok(),
            Role::Unknown => codec::decode_unknown(content).is_ok(),
            Role::ProducedBy => codec::decode_produced_by(content).is_ok(),
            Role::DependencyConfigs => {
                codec::decode::<Vec<(String, Vec<ConfigUnit>)>>("dependency configs", content).is_ok()
            }
            Role::Manifest | Role::Opaque => true,
        }
    }

    /// A value of the frozen type this role holds, drawn from `u` and
    /// encoded. The value has to encode and decode back to itself. A
    /// configuration value nested past `MAX_VALUE_DEPTH` dictionaries is not
    /// drawn (the input is refused): it is not part of the format. Nor is a
    /// value nested past `codec::MAX_DECODE_DEPTH` arrays and maps, which the
    /// encoder refuses as one that could be written and never read back.
    pub fn draw(self, u: &mut Unstructured) -> arbitrary::Result<Vec<u8>> {
        match self {
            Role::Unit => drawn::<SchemaUnit>(u),
            Role::Config => drawn::<Vec<ConfigUnit>>(u),
            Role::Docs => drawn::<FrozenDocs>(u),
            Role::Facts => drawn::<History>(u),
            Role::Unknown => drawn::<Vec<UnknownRecord>>(u),
            Role::ProducedBy => drawn::<ProducedBy>(u),
            Role::DependencyConfigs => drawn::<Vec<(String, Vec<ConfigUnit>)>>(u),
            Role::Manifest | Role::Opaque => Vec::<u8>::arbitrary(u),
        }
    }
}

fn drawn<T>(u: &mut Unstructured) -> arbitrary::Result<Vec<u8>>
where
    T: for<'a> Arbitrary<'a> + Serialize + DeserializeOwned + PartialEq + Debug,
{
    let value = T::arbitrary(u)?;
    if dictionaries(&value) > MAX_VALUE_DEPTH {
        return Err(arbitrary::Error::IncorrectFormat);
    }
    let mut cbor = Vec::new();
    ciborium::into_writer(&value, &mut cbor).expect("a frozen value serializes");
    if codec::depth(&cbor) > codec::MAX_DECODE_DEPTH {
        return Err(arbitrary::Error::IncorrectFormat);
    }
    let content =
        codec::encode(&value).unwrap_or_else(|e| panic!("a value of a frozen type doesn't encode: {e}\n{value:?}"));
    let back: T = codec::decode("value", &content)
        .unwrap_or_else(|e| panic!("what a value of a frozen type encodes to doesn't decode: {e}\n{value:?}"));
    assert_eq!(back, value, "a value of a frozen type changed in its encoding");
    Ok(content)
}

/// The most `Dict` variants (of `ConfigValue` and of `SettingsValue`) on one
/// path through `value`, found without recursing on the serialized form.
/// Past `MAX_VALUE_DEPTH` of them a value is refused by both parsers and by
/// the encoders (core#312), so it is not a value of the format.
fn dictionaries<T: Serialize>(value: &T) -> usize {
    let value = Value::serialized(value).expect("a frozen value serializes");
    let mut deepest = 0;
    let mut pending = vec![(&value, 0usize)];
    while let Some((value, depth)) = pending.pop() {
        match value {
            Value::Map(entries) => {
                // A variant with a value is a map of one entry, by name.
                let named = matches!(entries.as_slice(), [(Value::Text(name), _)] if name == "Dict");
                let depth = depth + usize::from(named);
                deepest = deepest.max(depth);
                pending.extend(entries.iter().map(|(_, inside)| (inside, depth)));
            }
            Value::Array(items) => pending.extend(items.iter().map(|inside| (inside, depth))),
            Value::Tag(_, inside) => pending.push((inside, depth)),
            _ => {}
        }
    }
    deepest
}

/// A version's root tree holding `content` as `role`'s blob, in `objects`.
fn version_tree(role: Role, content: &[u8], objects: &mut MemObjects) -> Hash {
    let blob = objects.blob(content.to_vec()).expect("a blob");
    let (directory, name) = role.place();
    let mut root = Tree::new();
    match directory {
        None => root.add_entry(EntryMode::Blob, name.into(), blob),
        Some(directory) => {
            let mut inside = Tree::new();
            inside.add_entry(EntryMode::Blob, name.into(), blob);
            let inside = objects.tree(&inside).expect("a tree");
            root.add_entry(EntryMode::Tree, directory.into(), inside);
        }
    }
    objects.tree(&root).expect("a tree")
}

/// Arbitrary bytes as a `role` blob: refused by the format's decoder exactly
/// when the codec refuses them, and when it doesn't, through the chain.
pub fn bytes(role: Role, content: &[u8]) {
    if role.decodes(content) {
        through_the_chain(role, content);
        return;
    }
    let mut objects = MemObjects::default();
    let root = version_tree(role, content, &mut objects);
    assert!(
        V3.decode(&objects, &root).is_err(),
        "the codec refuses these bytes as {role:?} and the format decodes them"
    );
}

/// A value of the frozen types, drawn from `data` as a `role` blob, through
/// the chain. Running out of data stops: there is nothing more to draw.
pub fn values(role: Role, data: &[u8]) {
    if let Ok(content) = role.draw(&mut Unstructured::new(data)) {
        assert!(
            role.decodes(&content),
            "what a value encodes to doesn't decode as {role:?}"
        );
        through_the_chain(role, &content);
    }
}

/// `content`, which decodes, as the only version of a store of format
/// [`FORMAT`] that has lost its stamp, migrated by the engine to what this
/// comline writes: the chain must produce a store that verifies, whose
/// version encodes and decodes, with every step's witness held (the engine
/// refuses a migration whose witness fails).
pub fn through_the_chain(role: Role, content: &[u8]) {
    // The version as the codec reads it, and its canonical bytes: bytes that
    // decode need not be what the encoder writes back, and the engine holds a
    // store to the canonical form.
    let mut objects = MemObjects::default();
    let root = version_tree(role, content, &mut objects);
    let payload = V3
        .decode(&objects, &root)
        .unwrap_or_else(|e| panic!("{role:?} bytes decode, and the version holding them doesn't: {e:#}"));
    let mut canonical = MemObjects::default();
    let root = V3
        .encode(&payload, &mut canonical)
        .unwrap_or_else(|e| panic!("a decoded version doesn't encode: {e:#}"));
    let again = V3
        .decode(&canonical, &root)
        .unwrap_or_else(|e| panic!("an encoded version doesn't decode: {e:#}"));
    assert_eq!(again, payload, "decoding what was encoded gives another version");
    let mut scratch = MemObjects::default();
    assert_eq!(
        V3.encode(&again, &mut scratch).expect("a version encodes"),
        root,
        "the encoding is not canonical"
    );

    let project = tempfile::tempdir().expect("a temporary directory");
    write_store(project.path(), &canonical, root);
    let mut engine = Engine::current();
    let report = match engine.migrate(
        project.path(),
        &MigrateOptions {
            assume_format: Some(FORMAT),
            restart: false,
        },
        Consent::Command,
    ) {
        Ok(Migrated::Done(report)) => report,
        Ok(Migrated::NothingToDo) => panic!("a store assumed to be format {FORMAT} had nothing to migrate"),
        Err(e) => panic!("the chain refused a version whose {role:?} bytes decode: {e:#}"),
    };
    let verified = engine
        .verify(project.path())
        .unwrap_or_else(|e| panic!("the migrated store doesn't verify: {e:#}"));
    assert_eq!(verified.versions, 1);
    assert!(
        verified.not_canonical.is_empty(),
        "the engine wrote a version that is not canonical: {:?}",
        verified.not_canonical
    );

    let migrated = Container::open(&project.path().join(".comline")).expect("the migrated store reads");
    assert_eq!(
        migrated.commits.len(),
        1,
        "one version in, {} out",
        migrated.commits.len()
    );
    let commit = &migrated.commits[0].commit;
    match report.to {
        FORMAT => {
            let result = V3
                .decode(&migrated.store, &commit.tree)
                .unwrap_or_else(|e| panic!("the migrated version doesn't decode: {e:#}"));
            if report.from == report.to {
                // No step: nothing may change, not a byte.
                assert_eq!(result, payload, "a migration with no step changed the version");
                assert_eq!(commit.tree, root, "a migration with no step changed the tree");
            }
        }
        other => panic!(
            "format {other} is what this comline writes, and this target has no codec for it: \
             add it to store.rs"
        ),
    }
}

/// `root` as the only version of `project`'s store, with no stamp.
fn write_store(project: &Path, objects: &MemObjects, root: Hash) {
    let store = ObjectStore::new(project);
    store.init().expect("a store");
    for (_, bytes) in objects.iter() {
        store.write(bytes).expect("an object");
    }
    let commit = Commit::new(root, vec![], "fuzz".into(), 0, "fuzz".into(), "0.1.0-dev.1".into());
    let head = store.write(&commit.to_bytes().expect("a commit")).expect("a commit");
    update_ref(project, REF_HEAD_MAIN_FILENAME, &head).expect("a ref");
    fs::remove_file(project.join(".comline/FORMAT_VERSION")).expect("the stamp init wrote");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every committed seed is a blob of a real store: it decodes, and goes
    /// through the chain. (The fuzz job runs the seeds first, too.)
    #[test]
    fn the_seeds_go_through_the_chain() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("seeds/store_migrate");
        let mut count = 0;
        for entry in fs::read_dir(dir).unwrap() {
            let seed = fs::read(entry.unwrap().path()).unwrap();
            let role = ROLES[seed[0] as usize];
            assert!(role.decodes(&seed[1..]), "a seed that doesn't decode as {role:?}");
            bytes(role, &seed[1..]);
            count += 1;
        }
        assert!(count > 0, "no seeds");
    }

    #[test]
    fn a_value_past_the_limit_is_not_drawn_and_one_at_it_is() {
        use comline_ir_formats::v3::types::ConfigValue;
        let nested = |levels| {
            (0..levels).fold(ConfigValue::Integer(1), |inner, _| {
                ConfigValue::Dict(vec![("a".into(), inner)])
            })
        };
        assert_eq!(dictionaries(&nested(0)), 0);
        assert_eq!(dictionaries(&nested(MAX_VALUE_DEPTH)), MAX_VALUE_DEPTH);
        assert_eq!(dictionaries(&nested(MAX_VALUE_DEPTH + 1)), MAX_VALUE_DEPTH + 1);
        // Siblings are not depth.
        let wide = ConfigValue::Dict((0..100).map(|i| (format!("k{i}"), nested(3))).collect());
        assert_eq!(dictionaries(&wide), 4);
    }

    #[test]
    fn bytes_that_are_not_a_blob_are_refused_not_a_panic() {
        for role in ROLES {
            for content in [&b""[..], b"\xff", b"\x01", b"\xa0", b"\x9f\xff"] {
                bytes(role, content);
            }
        }
    }
}
