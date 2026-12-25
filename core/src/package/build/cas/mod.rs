// Content Addressable Storage (CAS) for Comline
// Git-inspired immutable storage for schema versioning
//
// CAS Design Philosophy: Append-Only Immutable Storage
//
// Comline's CAS is designed for permanent, linear versioning:
// - Commits form an unbroken chain via first-parent links
// - Objects are NEVER deleted or garbage collected
// - All versions remain buildable forever
// - One ref, `refs/heads/main`; no force pushes or history rewriting
//
// Git branches that each build are joined back into one line by the next
// build after the merge (`reconcile`): it continues from one head and
// records the other as a second parent, which history walks don't follow.
//
// This ensures 100% reproducible builds for any historical version.
// Every version on the line is reachable from refs/heads/main by first
// parents.

// Objects are stored by their blake3 hash with lz4 compression.

// Modules
pub mod storage;       // Hash type and compression utilities
pub mod object_store;  // CAS operations (read/write)
pub mod objects;       // Blob, Tree, Commit types
pub mod refs;          // Git-style references management
#[cfg(feature = "compiler")]
pub mod build;         // Build process implementation
pub mod version;       // Version bump types
pub mod entries;       // Entries reserved for unknowns and who wrote a version
pub mod migrate;       // Migrating a store between IR formats, and `comline store` (core#268)
#[cfg(feature = "compiler")]
pub mod release;       // Releases on top of builds
pub mod reconcile;     // Joining two heads after a Git merge

// Re-exports
pub use storage::{Hash, compress, decompress};
pub use object_store::ObjectStore;
pub use refs::{update_ref, read_ref, ref_exists, REF_HEAD_MAIN_FILENAME};
pub use version::VersionBump;
