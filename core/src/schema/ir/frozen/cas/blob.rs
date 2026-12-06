// Schema integration utilities for CAS
// Converts FrozenUnits to CAS blobs and builds trees

use crate::package::build::cas::objects::{Blob, Tree, TreeEntry, EntryMode};
use crate::package::build::cas::object_store::ObjectStore;
use crate::package::build::cas::storage::{from_cbor, to_cbor, Hash};
use crate::schema::ir::frozen::unit::FrozenUnit;
use crate::schema::ir::frozen::unit_items;
use crate::schema::ir::frozen::identity;
use eyre::Result;

/// A canonical, cross-language-stable digest of one schema's frozen units:
/// BLAKE3 over their CBOR encoding — the same serialization the CAS uses
/// for blobs (see [`frozen_unit_to_blob`]), with every span cleared
/// ([`identity`](crate::schema::ir::frozen::identity)) — folded to 64 bits
/// for the connection handshake's `ir_hash`.
///
/// Deterministic for a given frozen IR: independent of the generator, the host,
/// whether the units were read from the working tree or a committed
/// version, and how the schema's source is laid out (line endings, blank
/// lines, comments). Two ends of a connection generated from the same schema — in any
/// target language — get the same value, so a generator embeds this verbatim
/// rather than hashing its own (language-specific) rendering. A core version
/// that changes the IR's own encoding changes this value too - the intended
/// signal per `Handshake`'s own doc comment, not a regression.
pub fn schema_ir_hash(units: &[FrozenUnit]) -> u64 {
    let bytes = to_cbor(&identity::without_spans(units))
        .expect("FrozenUnit implements Serialize; in-memory encoding cannot fail");
    let digest = blake3::hash(&bytes);
    u64::from_le_bytes(
        digest.as_bytes()[..8]
            .try_into()
            .expect("a BLAKE3 digest is 32 bytes"),
    )
}

/// Convert a FrozenUnit to a Blob
pub fn frozen_unit_to_blob(unit: &FrozenUnit) -> Result<Blob> {
    Ok(Blob::new(to_cbor(unit)?))
}

/// Deserialize a Blob back to FrozenUnit
pub fn blob_to_frozen_unit(blob: &Blob) -> Result<FrozenUnit> {
    from_cbor(&blob.content)
}

/// Build a tree from a collection of FrozenUnits
/// Each FrozenUnit becomes a blob entry in the tree
pub fn build_tree_from_schema(
    schema: &[FrozenUnit],
    store: &ObjectStore,
) -> Result<Tree> {
    let mut tree = Tree::new();
    
    for (index, unit) in schema.iter().enumerate() {
        // Convert unit to blob
        let blob = frozen_unit_to_blob(unit)?;
        let blob_bytes = blob.to_bytes()?;
        
        // Write blob to store and get hash
        let hash = store.write(&blob_bytes)?;
        
        // Generate a name for this entry
        // Use the unit's name if available, otherwise use index
        let name = get_unit_name(unit, index);
        
        tree.add_entry(EntryMode::Blob, name, hash);
    }
    
    Ok(tree)
}

/// Extract a meaningful name from a FrozenUnit
fn get_unit_name(unit: &FrozenUnit, index: usize) -> String {
    match unit {
        FrozenUnit::Namespace(ns) => format!("namespace_{}", ns),
        FrozenUnit::Struct(unit_items::Struct { name, .. }) => format!("struct_{}", name),
        FrozenUnit::Enum(unit_items::Enum { name, .. }) => format!("enum_{}", name),
        FrozenUnit::Protocol(unit_items::Protocol { name, .. }) => format!("protocol_{}", name),
        FrozenUnit::Constant(unit_items::Constant { name, .. }) => format!("const_{}", name),
        FrozenUnit::Import(_) => format!("import_{}", index),
        _ => format!("unit_{}", index), // Catch-all for other variants
    }
}

/// Load a FrozenUnit from the store by its hash
pub fn load_frozen_unit_from_store(store: &ObjectStore, hash: &Hash) -> Result<FrozenUnit> {
    // Read blob bytes from store
    let blob_bytes = store.read(hash)?;
    
    // Deserialize blob
    let blob = Blob::from_bytes(&blob_bytes)?;
    
    // Convert blob to FrozenUnit
    blob_to_frozen_unit(&blob)
}

/// Load an entire schema from a tree
pub fn load_schema_from_tree(store: &ObjectStore, tree: &Tree) -> Result<Vec<FrozenUnit>> {
    let mut schema = Vec::new();
    
    for entry in &tree.entries {
        if entry.mode == EntryMode::Blob {
            let unit = load_frozen_unit_from_store(store, &entry.hash)?;
            schema.push(unit);
        }
    }
    
    Ok(schema)
}
