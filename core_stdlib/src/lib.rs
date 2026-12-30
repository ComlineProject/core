//! The packages every `comline-core` has, as the text of their files: Comline's
//! standard library (`packages/std`) and the official wire entries
//! (`packages/comline`). They're embedded so the CLI, the language server and the wasm
//! playground can resolve `use std::…` with no files on disk and no network. Their
//! version is the toolchain's.
//!
//! What is here is text and its names. Core depends on this crate, so what parses or
//! compiles a package is in core (`comline_core::package::embedded`).

/// Files by name, and what each contains.
type Files = &'static [(&'static str, &'static str)];

/// An embedded package.
pub struct Package {
    /// What it's called: the first segment of std's namespaces (`std::http`).
    pub name: &'static str,

    /// Its `config.idp`. The `//!` header documents the package itself (see
    /// `comline_core::schema::idl::module_docs`).
    pub manifest: &'static str,

    /// Each schema's path under `src/` without the extension, `/`-separated when nested.
    schemas: Files,

    /// The same, under `config/`.
    config_schemas: Files,

    /// The profiles of the wire entries it declares, each by its path as the manifest
    /// names it.
    pub profiles: Files,
}

impl Package {
    /// The schemas another package can `use`: the namespace of each there, its first
    /// segment this package's name, and its source.
    pub fn schemas(&self) -> impl Iterator<Item = (Vec<String>, &'static str)> { named(self.name, self.schemas) }

    /// The schemas a `config.idp` names things from, as [`schemas`](Self::schemas).
    /// They hold no type to send, so no schema can `use` them and no build merges them.
    ///
    /// They're in `config/`, not in `src/` with the others: a build refuses them, and
    /// std's directory has to compile like any package's (the docs site's pages are
    /// `comline doc` run on it).
    pub fn config_schemas(&self) -> impl Iterator<Item = (Vec<String>, &'static str)> {
        named(self.name, self.config_schemas)
    }

    /// The profile at `path`.
    pub fn profile(&self, path: &str) -> Option<&'static str> {
        self.profiles.iter().find(|(name, _)| *name == path).map(|(_, contents)| *contents)
    }
}

fn named(package: &'static str, files: Files) -> impl Iterator<Item = (Vec<String>, &'static str)> {
    files.iter().map(move |(path, source)| {
        let namespace = std::iter::once(package).chain(path.split('/')).map(String::from);
        (namespace.collect(), *source)
    })
}

/// The standard library.
pub const STD: Package = Package {
    name: "std",
    manifest: include_str!("../packages/std/config.idp"),
    schemas: &[
        ("http", include_str!("../packages/std/src/http.ids")),
        ("validators", include_str!("../packages/std/src/validators.ids")),
    ],
    config_schemas: &[
        ("config", include_str!("../packages/std/config/config.ids")),
        ("publish", include_str!("../packages/std/config/publish.ids")),
    ],
    profiles: &[],
};

/// The official wire entries package. Its manifest declares `comline.packed@1`,
/// `comline.call@2` and the rest under `wire.declares`, and every package sees its
/// declarations, as it sees std.
pub const OFFICIAL: Package = Package {
    name: "comline",
    manifest: include_str!("../packages/comline/config.idp"),
    schemas: &[],
    config_schemas: &[],
    profiles: &[
        ("profiles/comline.packed@1.json", include_str!("../packages/comline/profiles/comline.packed@1.json")),
        ("profiles/json@1.json", include_str!("../packages/comline/profiles/json@1.json")),
        ("profiles/msgpack@1.json", include_str!("../packages/comline/profiles/msgpack@1.json")),
        ("profiles/jsonrpc@1.json", include_str!("../packages/comline/profiles/jsonrpc@1.json")),
        ("profiles/comline.call@1.json", include_str!("../packages/comline/profiles/comline.call@1.json")),
        ("profiles/comline.call@2.json", include_str!("../packages/comline/profiles/comline.call@2.json")),
        ("profiles/comline.call@3.json", include_str!("../packages/comline/profiles/comline.call@3.json")),
        ("profiles/comline.handshake@1.json", include_str!("../packages/comline/profiles/comline.handshake@1.json")),
        ("profiles/comline.handshake@2.json", include_str!("../packages/comline/profiles/comline.handshake@2.json")),
    ],
};
