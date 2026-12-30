//! Comline's standard library: the schemas of the `std` package in
//! `packages/std`, embedded so every consumer of `comline-core` (the CLI, the
//! language server, the wasm playground) can resolve `use std::…` with no files
//! on disk and no network. Its version is the toolchain's.

/// The `std` package's manifest. Its `//!` header documents the package
/// itself (see `comline_core::schema::idl::module_docs`).
pub const MANIFEST: &str = include_str!("../packages/std/config.idp");

/// The schemas of the `std` package a schema can `use`: each one's path under `src/` without the
/// extension (`/`-separated when nested), and its source.
pub const SCHEMAS: &[(&str, &str)] = &[
    ("http", include_str!("../packages/std/src/http.ids")),
    ("validators", include_str!("../packages/std/src/validators.ids")),
];

/// The schemas of the `std` package a `config.idp` names things from, listed as
/// [`SCHEMAS`] are. They hold no type to send, so no schema can `use` them and no
/// build merges them.
///
/// They're in `config/`, not in `src/` with the others: a build refuses them, and
/// std's directory has to compile like any package's (the docs site's pages are
/// `comline doc` run on it).
pub const CONFIG_SCHEMAS: &[(&str, &str)] = &[
    ("config", include_str!("../packages/std/config/config.ids")),
    ("publish", include_str!("../packages/std/config/publish.ids")),
];

/// The official wire entries package (`packages/comline`): its manifest, which
/// declares `comline.packed@1`, `comline.call@2` and the rest under `wire.declares`. Every
/// package sees its declarations, as it sees std.
pub const OFFICIAL_MANIFEST: &str = include_str!("../packages/comline/config.idp");

/// The official wire entries' profiles: each one's path as the manifest names
/// it, and its contents.
pub const OFFICIAL_PROFILES: &[(&str, &str)] = &[
    ("profiles/comline.packed@1.json", include_str!("../packages/comline/profiles/comline.packed@1.json")),
    ("profiles/json@1.json", include_str!("../packages/comline/profiles/json@1.json")),
    ("profiles/msgpack@1.json", include_str!("../packages/comline/profiles/msgpack@1.json")),
    ("profiles/jsonrpc@1.json", include_str!("../packages/comline/profiles/jsonrpc@1.json")),
    ("profiles/comline.call@1.json", include_str!("../packages/comline/profiles/comline.call@1.json")),
    ("profiles/comline.call@2.json", include_str!("../packages/comline/profiles/comline.call@2.json")),
    ("profiles/comline.call@3.json", include_str!("../packages/comline/profiles/comline.call@3.json")),
    ("profiles/comline.handshake@1.json", include_str!("../packages/comline/profiles/comline.handshake@1.json")),
    ("profiles/comline.handshake@2.json", include_str!("../packages/comline/profiles/comline.handshake@2.json")),
];
