// Relative Modules
pub mod unit;
pub mod unit_items;
pub mod types;
pub mod identity;  // The units without their spans, for the hashes that stand for a schema
// Removed: basic_storage - replaced by CAS
pub mod cas;  // CAS module (public for tests and build)

/// Canonical frozen-schema digest for the connection handshake's `ir_hash`.
pub use cas::blob::schema_ir_hash;
