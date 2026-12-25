// Dependency configuration structures
// Parsed from congregation config dependencies block

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};

use crate::package::build::cas::storage::Hash;
use crate::schema::ir::frozen::unit::Guarantee;
pub use crate::schema::ir::unverified::pin::{Acceptance, ChainPin, Pins};

/// Where a package kept its `Git` dependencies' checkouts before they moved
/// to the shared cache (core#346), relative to the package's own directory.
/// Nothing reads it any more; `comline store prune` deletes it.
pub const OLD_DEPS_CACHE_DIR: &str = ".comline/deps-cache";

/// The environment variable that moves the shared cache (see [`cache_root`]).
pub const CACHE_ENV: &str = "COMLINE_CACHE";

thread_local! {
    /// The cache [`with_cache_root`] set for this thread, over the one the
    /// environment names.
    static CACHE_ROOT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// The shared cache every package and consumer fetches git dependencies into
/// (core#346): `COMLINE_CACHE` when it's set, else `comline` in the
/// platform's cache directory: `$XDG_CACHE_HOME` (or `~/.cache`) on Linux and
/// other Unixes, `~/Library/Caches` on macOS, `%LOCALAPPDATA%` on Windows.
/// `None` when none of those is known (no home directory, or a wasm build).
pub fn cache_root() -> Option<PathBuf> {
    if let Some(root) = CACHE_ROOT.with_borrow(Clone::clone) {
        return Some(root);
    }
    let var = |name| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    if let Some(root) = var(CACHE_ENV) {
        return Some(root);
    }
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library/Caches"))
    } else {
        // The XDG spec ignores a relative `XDG_CACHE_HOME`.
        var("XDG_CACHE_HOME")
            .filter(|dir| dir.is_absolute())
            .or_else(|| var("HOME").map(|home| home.join(".cache")))
    };
    base.map(|base| base.join("comline"))
}

/// Run `f` with [`cache_root`] answering `root` on this thread: a test's
/// own cache, or one a tool was told to use.
pub fn with_cache_root<T>(root: &Path, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CACHE_ROOT.set(self.0.take());
        }
    }
    let _restore = Restore(CACHE_ROOT.replace(Some(root.to_path_buf())));
    f()
}

/// A git pin's checkout in the cache at `cache_root`, keyed by `uri` +
/// `commit` so distinct pins never collide.
pub fn git_checkout_dir(cache_root: &Path, uri: &str, commit: &str) -> PathBuf {
    cache_root
        .join("git/checkouts")
        .join(Hash::from_bytes(format!("{uri}#{commit}").as_bytes()).to_hex())
}

/// The bare repository the cache at `cache_root` fetches `uri`'s commits
/// into, one per repository.
pub fn git_db_dir(cache_root: &Path, uri: &str) -> PathBuf {
    cache_root.join("git/db").join(Hash::from_bytes(uri.as_bytes()).to_hex())
}

/// The keys a dependency entry takes, for the error that names a key it
/// doesn't.
const FIELDS: &[&str] = &[
    "path",
    "version",
    "uri",
    "commit",
    "hash",
    "signature",
    "accept_unverified",
];

/// Dependency configuration from config.idp
#[derive(Debug, Clone)]
pub struct DependencyConfig {
    pub name: String,
    pub source: DependencySource,
    /// `accept_unverified = { Billing = { bounded_size = [[...]] } }`: the
    /// dependency's `@unverified` protocols this package accepts, each pinned
    /// to the chains to the causes it was accepted for, or, in the set form
    /// of format 3 (`Billing = ["schema_agreement"]`), to the guarantees
    /// alone. A snapshot: if the dependency gives up more, the build stops
    /// until it's accepted again.
    pub accept_unverified: BTreeMap<String, Acceptance>,
}

/// Source of a dependency
#[derive(Debug, Clone)]
pub enum DependencySource {
    /// Registry with version and URI
    Registry {
        version: String,
        uri: String,
        hash: Option<String>,
        signature: Option<String>,
    },
    /// Git repository with commit hash
    Git {
        version: String,
        uri: String,
        commit: String,
        hash: Option<String>,
    },
    /// Local filesystem path
    Path { path: PathBuf, hash: Option<String> },
}

/// Why `name` can't be used as a dependency's local alias - the name a
/// consuming package's own `use` statements address it by - or `None` if
/// it's fine. Two reasons: it's `self`/`parent`/`package`, a `use`-path
/// prefix keyword (`use self::...` means "this schema," never "the
/// dependency named self"), or it's `std`, the embedded standard library's
/// own reserved name (every package can already `use std::...` with no
/// `dependencies` entry at all - see `package::stdlib` - so a real
/// dependency aliased to `std` would silently shadow it instead of adding
/// a second meaning).
fn reserved_dependency_name(name: &str) -> Option<&'static str> {
    if name == crate::package::stdlib::NAMESPACE {
        return Some("it's the embedded standard library's own name (every package can already `use std::...`)");
    }
    if crate::schema::idl::vocabulary::keyword(name)
        .is_some_and(|k| k.kind == crate::schema::idl::vocabulary::KeywordKind::PathPrefix)
    {
        return Some("it's a `use`-path prefix keyword (self/parent/package)");
    }
    None
}

/// `path` with its `.` and `..` folded away, without asking the filesystem
/// (as Cargo reads a path dependency): `a/missing/../b` is `a/b`.
pub(crate) fn folded(path: &Path) -> PathBuf {
    let mut folded = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if matches!(folded.components().next_back(), Some(Component::Normal(_))) => {
                folded.pop();
            }
            part => folded.push(part),
        }
    }
    folded
}

impl DependencyConfig {
    /// Where this dependency's package lives once resolved, for a consuming
    /// package at `package_root`: a `Path` dependency's own directory, or a
    /// `Git` pin's checkout in the shared cache ([`cache_root`]), fetched yet
    /// or not. `None` for a `Registry` source, which nothing resolves yet, and
    /// for a `Git` one when there's no cache directory.
    ///
    /// Pure: it only says where, `package::deps` does the fetching. Not behind
    /// the `deps` feature, so the language server finds a fetched pin exactly
    /// where `comline package check` put it.
    pub fn package_dir(&self, package_root: &Path) -> Option<PathBuf> {
        match &self.source {
            DependencySource::Path { path, .. } => Some(folded(&package_root.join(path))),
            DependencySource::Git { uri, commit, .. } => {
                cache_root().map(|root| git_checkout_dir(&root, uri, commit))
            }
            DependencySource::Registry { .. } => None,
        }
    }

    /// The version declared in `config.idp`, when the source carries one.
    /// `Path` dependencies have no declared version — their effective version
    /// is whatever their own last build produced, known only after resolving
    /// them (see `package::deps::resolve`).
    pub fn declared_version(&self) -> Option<&str> {
        match &self.source {
            DependencySource::Registry { version, .. } => Some(version),
            DependencySource::Git { version, .. } => Some(version),
            DependencySource::Path { .. } => None,
        }
    }

    /// The declared integrity hash, if any. A `Path` dependency can carry one
    /// too — its content isn't immutable the way a pinned commit is, so a
    /// hash is the only thing that catches "the sibling package changed
    /// without the pin being updated."
    pub fn declared_hash(&self) -> Option<&str> {
        match &self.source {
            DependencySource::Registry { hash, .. } => hash.as_deref(),
            DependencySource::Git { hash, .. } => hash.as_deref(),
            DependencySource::Path { hash, .. } => hash.as_deref(),
        }
    }

    /// Best-effort "author" for the frozen `Dependency` unit's diffing
    /// identity — the org/user segment of a `Git`/`Registry` URI
    /// (`https://github.com/acme/std` → `"acme"`), falling back to the whole
    /// URI when that shape doesn't apply. A `Path` dependency has no natural
    /// author; it resolves to `"local"`.
    pub fn author(&self) -> String {
        match &self.source {
            DependencySource::Path { .. } => "local".to_string(),
            DependencySource::Git { uri, .. } | DependencySource::Registry { uri, .. } => {
                let trimmed = uri.trim_end_matches('/');
                let segments: Vec<&str> = trimmed.rsplitn(3, '/').collect();
                // rsplitn(3, '/') on ".../acme/std" yields ["std", "acme", "..."]
                match segments.as_slice() {
                    [_repo, org, _rest] if !org.is_empty() => org.to_string(),
                    _ => uri.clone(),
                }
            }
        }
    }

    /// Parse dependency config from grammar Dictionary value
    pub fn from_dict(
        name: String,
        dict: &crate::package::config::idl::grammar::Dictionary,
    ) -> Result<Self, String> {
        use crate::package::config::idl::grammar::{Key, Value};

        if let Some(reason) = reserved_dependency_name(&name) {
            return Err(format!("dependency name '{name}' is reserved: {reason}"));
        }

        let mut version = None;
        let mut uri = None;
        let mut hash = None;
        let mut commit = None;
        let mut path = None;
        let mut signature = None;
        let mut accept_unverified = BTreeMap::new();

        // Parse assignments in the dictionary. A key the reader doesn't know
        // is an error, not skipped: a misspelt `versoin` would otherwise
        // surface as a missing `version` (core#293).
        for assignment in &dict.assignments {
            let assignment = &assignment.value;
            let Key::Identifier(id) = &assignment.key else {
                return Err(format!(
                    "dependency '{name}': its keys must be plain identifiers, one of {}",
                    FIELDS.join(", ")
                ));
            };
            let key_str = id.value.as_str();
            let string = || match &assignment.value {
                Value::String(s) => Ok(strip_quotes(&s.value)),
                _ => Err(format!("dependency '{name}': '{key_str}' should be a string")),
            };

            match key_str {
                "version" => version = Some(string()?),
                "uri" => uri = Some(string()?),
                "hash" => hash = Some(string()?),
                "commit" => commit = Some(string()?),
                "path" => path = Some(PathBuf::from(string()?)),
                "signature" => signature = Some(string()?),
                "accept_unverified" => {
                    accept_unverified = parse_accept_unverified(&name, &assignment.value)?;
                }
                other => {
                    return Err(format!(
                        "dependency '{name}': '{other}' isn't a dependency key; expected one of {}",
                        FIELDS.join(", ")
                    ))
                }
            }
        }

        // One source: `path` makes it a Path dependency, `commit` a Git one,
        // and neither a Registry one. A key that belongs to another source is
        // an error rather than dropped, since a pin nobody reads no longer
        // describes what was built (core#180).
        let (kind, others) = if path.is_some() {
            (
                "path",
                vec![
                    ("version", version.is_some()),
                    ("uri", uri.is_some()),
                    ("commit", commit.is_some()),
                    ("signature", signature.is_some()),
                ],
            )
        } else if commit.is_some() {
            ("commit", vec![("signature", signature.is_some())])
        } else {
            ("", vec![])
        };
        let conflicting: Vec<String> = others
            .into_iter()
            .filter(|(_, given)| *given)
            .map(|(key, _)| format!("'{key}'"))
            .collect();
        if !conflicting.is_empty() {
            return Err(format!(
                "dependency '{name}': '{kind}' can't be given with {}; a dependency has one source: \
                 'path', or 'version' + 'uri' + 'commit' (git), or 'version' + 'uri' (registry), \
                 and only a registry one takes 'signature'",
                conflicting.join(", ")
            ));
        }

        let source = if let Some(path) = path {
            DependencySource::Path { path, hash }
        } else if let Some(commit) = commit {
            // Git source
            DependencySource::Git {
                version: version
                    .ok_or_else(|| format!("dependency '{name}': git source missing 'version'"))?,
                uri: uri.ok_or_else(|| format!("dependency '{name}': git source missing 'uri'"))?,
                commit,
                hash,
            }
        } else {
            // Registry source
            DependencySource::Registry {
                version: version.ok_or_else(|| {
                    format!("dependency '{name}': registry source missing 'version'")
                })?,
                uri: uri
                    .ok_or_else(|| format!("dependency '{name}': registry source missing 'uri'"))?,
                hash,
                signature,
            }
        };

        Ok(DependencyConfig { name, source, accept_unverified })
    }

    /// Parse a `dependencies = { name = {...}, ... }` dictionary's *inner*
    /// assignments (one `name = {...}` per dependency) into a name → config
    /// map. Errors on the first malformed declaration — a `dependencies`
    /// block is a schema input like any other; a typo in it should fail the
    /// build the same way a malformed `code_generation` block does, not
    /// silently disappear.
    pub fn parse_dict(
        dict: &crate::package::config::idl::grammar::Dictionary,
    ) -> Result<HashMap<String, DependencyConfig>, String> {
        use crate::package::config::idl::grammar::{Key, Value};

        let mut deps = HashMap::new();

        for dep_assignment in &dict.assignments {
            let dep_assignment = &dep_assignment.value;
            let Key::Identifier(dep_name) = &dep_assignment.key else {
                return Err("dependency names must be plain identifiers".to_string());
            };
            let Value::Dictionary(dep_dict) = &dep_assignment.value else {
                return Err(format!(
                    "dependency '{}' must be a dictionary",
                    dep_name.value
                ));
            };

            let dep = DependencyConfig::from_dict(dep_name.value.clone(), dep_dict)?;
            deps.insert(dep.name.clone(), dep);
        }

        Ok(deps)
    }

    /// Find the top-level `dependencies = {...}` assignment in a
    /// congregation's assignments (if any) and parse it via [`parse_dict`].
    pub fn parse_dependencies(
        assignments: &[rust_sitter::Spanned<crate::package::config::idl::grammar::Assignment>],
    ) -> Result<HashMap<String, DependencyConfig>, String> {
        use crate::package::config::idl::grammar::{Key, Value};

        for assignment in assignments {
            let assignment = &assignment.value;
            if let Key::Identifier(id) = &assignment.key {
                if id.value == "dependencies" {
                    let Value::Dictionary(dict) = &assignment.value else {
                        return Err("'dependencies' must be a dictionary".to_string());
                    };
                    return DependencyConfig::parse_dict(dict);
                }
            }
        }

        Ok(HashMap::new())
    }
}

/// Strip leading and trailing quotes from a string
pub(crate) fn strip_quotes(s: &str) -> String {
    s.trim_matches('"').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::config::idl::grammar;

    fn parse_deps(source: &str) -> HashMap<String, DependencyConfig> {
        let congregation = grammar::parse(source).expect("parses");
        DependencyConfig::parse_dependencies(&congregation.assignments).expect("valid deps")
    }

    #[test]
    fn parses_a_path_dependency() {
        let deps = parse_deps(
            r#"congregation my_api
            specification_version = 1
            dependencies = {
                shared_types = {
                    path = "../shared-types"
                }
            }
            "#,
        );
        let dep = deps.get("shared_types").expect("present");
        assert_eq!(dep.declared_version(), None);
        assert_eq!(dep.author(), "local");
        match &dep.source {
            DependencySource::Path { path, hash } => {
                assert_eq!(path, &PathBuf::from("../shared-types"));
                assert_eq!(hash, &None);
            }
            other => panic!("expected Path, got {other:?}"),
        }
    }

    #[test]
    fn parses_a_git_dependency() {
        let deps = parse_deps(
            r#"congregation my_api
            specification_version = 1
            dependencies = {
                acme_lib = {
                    version = "1.0.0"
                    uri = "https://github.com/acme/std"
                    commit = "abc123"
                    hash = "blake3:deadbeef"
                }
            }
            "#,
        );
        let dep = deps.get("acme_lib").expect("present");
        assert_eq!(dep.declared_version(), Some("1.0.0"));
        assert_eq!(dep.declared_hash(), Some("blake3:deadbeef"));
        assert_eq!(dep.author(), "acme");
    }

    #[test]
    fn rejects_a_malformed_dependency_instead_of_dropping_it() {
        let congregation = grammar::parse(
            r#"congregation my_api
            specification_version = 1
            dependencies = {
                acme_lib = {
                    uri = "https://github.com/acme/std"
                }
            }
            "#,
        )
        .expect("parses");
        let result = DependencyConfig::parse_dependencies(&congregation.assignments);
        assert!(
            result.is_err(),
            "missing version+commit should error, not warn-and-drop"
        );
    }

    /// The error `parse_dependencies` gives for a dependency `d` with these
    /// fields, or `None` where it takes it.
    fn dependency_error(fields: &str) -> Option<String> {
        let congregation = grammar::parse(&format!(
            "congregation my_api\nspecification_version = 1\ndependencies = {{\n    d = {{\n        \
             {fields}\n    }}\n}}\n"
        ))
        .expect("parses");
        DependencyConfig::parse_dependencies(&congregation.assignments).err()
    }

    #[test]
    fn a_path_dependency_with_a_key_of_another_source_is_refused() {
        let e = dependency_error("path = \"dep\"\n uri = \"https://example.com/x\"").unwrap();
        assert!(e.contains("dependency 'd': 'path' can't be given with 'uri'"), "{e}");
        assert!(e.contains("a dependency has one source"), "{e}");

        for key in ["version", "commit", "signature"] {
            let e = dependency_error(&format!("path = \"dep\"\n {key} = \"x\"")).unwrap();
            assert!(e.contains(&format!("'path' can't be given with '{key}'")), "{e}");
        }

        let e = dependency_error(
            "path = \"dep\"\n version = \"1.0.0\"\n uri = \"x\"\n commit = \"c\"",
        )
        .unwrap();
        assert!(
            e.contains("'path' can't be given with 'version', 'uri', 'commit'"),
            "every key that conflicts is named: {e}"
        );
    }

    #[test]
    fn a_git_dependency_with_a_signature_is_refused() {
        let e = dependency_error(
            "version = \"1.0.0\"\n uri = \"x\"\n commit = \"c\"\n signature = \"s\"",
        )
        .unwrap();
        assert!(e.contains("'commit' can't be given with 'signature'"), "{e}");
        assert!(e.contains("only a registry one takes 'signature'"), "{e}");
    }

    #[test]
    fn each_source_takes_its_own_keys() {
        for fields in [
            "path = \"dep\"\n hash = \"blake3:abc\"",
            "version = \"1.0.0\"\n uri = \"x\"\n commit = \"c\"\n hash = \"blake3:abc\"",
            "version = \"1.0.0\"\n uri = \"x\"\n hash = \"blake3:abc\"\n signature = \"s\"",
        ] {
            assert_eq!(dependency_error(fields), None, "{fields}");
        }
    }

    #[test]
    fn an_unknown_key_is_refused_by_name() {
        let e = dependency_error("versoin = \"1.0.0\"\n uri = \"x\"").unwrap();
        assert!(e.contains("'versoin' isn't a dependency key"), "{e}");
        assert!(e.contains("expected one of path, version, uri"), "{e}");
    }

    #[test]
    fn a_value_that_is_not_a_string_is_refused() {
        let e = dependency_error("path = \"dep\"\n hash = 1").unwrap();
        assert!(e.contains("dependency 'd': 'hash' should be a string"), "{e}");
    }

    #[test]
    fn rejects_self_parent_package_and_std_as_a_dependency_name() {
        for reserved in ["self", "parent", "package", "std"] {
            let congregation = grammar::parse(&format!(
                r#"congregation my_api
                specification_version = 1
                dependencies = {{
                    {reserved} = {{
                        path = "../whatever"
                    }}
                }}
                "#,
            ))
            .expect("parses");
            let result = DependencyConfig::parse_dependencies(&congregation.assignments);
            let error = result.unwrap_err();
            assert!(error.contains(reserved), "{reserved}: {error}");
            assert!(error.contains("reserved"), "{reserved}: {error}");
        }
    }

    #[test]
    fn an_ordinary_name_is_not_reserved() {
        assert!(reserved_dependency_name("shared_types").is_none());
        assert!(reserved_dependency_name("standard").is_none(), "only the exact word std is reserved");
    }

    #[test]
    fn package_dir_for_each_source() {
        let root = Path::new("/work/consumer");
        let deps = parse_deps(
            r#"congregation consumer
            specification_version = 1
            dependencies = {
                local = {
                    path = "../shared-types"
                }
                pinned = {
                    version = "1.0.0"
                    uri = "https://example.test/acme/net"
                    commit = "4f2c9e1"
                }
                hosted = {
                    version = "1.0.0"
                    uri = "comline://registry.example.test/std"
                }
            }"#,
        );

        assert_eq!(deps["local"].package_dir(root), Some(PathBuf::from("/work/shared-types")));

        let cache = Path::new("/cache/comline");
        let pinned = with_cache_root(cache, || deps["pinned"].package_dir(root))
            .expect("a git pin has a checkout dir");
        assert_eq!(pinned.parent(), Some(cache.join("git/checkouts").as_path()));
        assert_eq!(
            pinned,
            git_checkout_dir(cache, "https://example.test/acme/net", "4f2c9e1")
        );
        assert_eq!(pinned.file_name().unwrap().len(), 64, "a blake3 hex key");
        assert_ne!(
            git_db_dir(cache, "https://example.test/acme/net"),
            git_db_dir(cache, "https://example.test/acme/other"),
            "one bare repository per repository"
        );
        assert_eq!(deps["hosted"].package_dir(root), None);
    }

    /// The `accept_unverified` entry of a dependency `shop`, as the reader
    /// takes it.
    fn accepted(entry: &str) -> Result<BTreeMap<String, Acceptance>, String> {
        let source = format!(
            "congregation app\nspecification_version = 1\ndependencies = {{\n    shop = {{\n        \
             path = \"../shop\"\n        accept_unverified = {entry}\n    }}\n}}\n"
        );
        let congregation = grammar::parse(&source).expect("parses");
        DependencyConfig::parse_dependencies(&congregation.assignments)
            .map(|mut deps| deps.remove("shop").expect("declared").accept_unverified)
    }

    fn hops(hops: &[&str]) -> ChainPin {
        ChainPin::Hops(hops.iter().map(|hop| hop.to_string()).collect())
    }

    #[test]
    fn an_acceptance_pinned_to_chains_is_read_beside_the_set_form() {
        let read = accepted(
            "{ Orders = {\n            bounded_size = [\n                \
             [shop::orders::Order.blob, uploads::api::Upload.data, blobs::api::Blob],\n                \
             [blobs#1a2b3c4d::api::Blob.data],\n                [\"Orders.send(note)\"]\n            ]\n            \
             schema_agreement = [[\"wire.handshake = none\"]]\n        }\n        \
             Billing = [\"wire_agreement\", \"schema_agreement\"] }",
        )
        .unwrap();
        assert_eq!(
            read["Billing"],
            Acceptance::Set(vec![
                Guarantee::SchemaAgreement,
                Guarantee::WireAgreement
            ])
        );
        let Acceptance::Pinned(pins) = &read["Orders"] else {
            panic!("{:?}", read["Orders"])
        };
        assert_eq!(
            pins[&Guarantee::BoundedSize],
            [
                hops(&[
                    "shop::orders::Order.blob",
                    "uploads::api::Upload.data",
                    "blobs::api::Blob"
                ]),
                hops(&["blobs#1a2b3c4d::api::Blob.data"]),
                ChainPin::Cause("Orders.send(note)".to_string()),
            ]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
        );
        assert_eq!(
            pins[&Guarantee::SchemaAgreement],
            [ChainPin::Cause("wire.handshake = none".to_string())]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
        );
    }

    #[test]
    fn the_order_chains_are_written_in_does_not_matter() {
        let one = accepted("{ Orders = { bounded_size = [[a::b::C.d], [e::f::G]] } }").unwrap();
        let other =
            accepted("{ Orders = { bounded_size = [[e::f::G], [a::b::C.d], [a::b::C.d]] } }")
                .unwrap();
        assert_eq!(one, other);
    }

    #[test]
    fn a_pinned_entry_that_is_malformed_says_where() {
        let err = |entry: &str| accepted(entry).unwrap_err();
        let e = err("{ Orders = { bounded_sise = [[a::b::C.d]] } }");
        assert!(
            e.contains("'bounded_sise' in accept_unverified.Orders isn't a guarantee"),
            "{e}"
        );
        let e = err("{ Orders = { bounded_size = [] } }");
        assert!(
            e.contains("accept_unverified.Orders.bounded_size lists no chain"),
            "{e}"
        );
        let e = err("{ Orders = { bounded_size = [[]] } }");
        assert!(e.contains("has an empty chain"), "{e}");
        let e = err("{ Orders = { bounded_size = [a::b::C.d] } }");
        assert!(e.contains("should be a list of chains"), "{e}");
        let e = err("{ Orders = { bounded_size = [[a::b::C.d, \"wire.handshake = none\"]] } }");
        assert!(e.contains("should be a list of chains"), "{e}");
        let e = err("{ Orders = { bounded_size = [[\"a\", \"b\"]] } }");
        assert!(e.contains("should be a list of chains"), "{e}");
        let e = err("{ Orders = { bounded_size = [[a::b::C.d]] bounded_size = [[e::f::G]] } }");
        assert!(e.contains("bounded_size is listed twice"), "{e}");
        let e = err("{ Orders = \"bounded_size\" }");
        assert!(
            e.contains("should be a dictionary of protocol names"),
            "{e}"
        );
    }

    #[test]
    fn a_pinned_entry_with_more_chains_than_a_protocol_can_have_is_refused() {
        let chains: Vec<String> = (0..=256).map(|n| format!("[a::b::C.f{n}]")).collect();
        let e = accepted(&format!(
            "{{ Orders = {{ bounded_size = [{}] }} }}",
            chains.join(", ")
        ))
        .unwrap_err();
        assert!(e.contains("pins 257 chains, more than the 256"), "{e}");
        let chains: Vec<String> = (0..256).map(|n| format!("[a::b::C.f{n}]")).collect();
        accepted(&format!(
            "{{ Orders = {{ bounded_size = [{}] }} }}",
            chains.join(", ")
        ))
        .expect("256 is the most");
    }
}

/// `accept_unverified = { Proto = ["schema_agreement", ...] Other = { bounded_size
/// = [[a::b::C.d, e::f::G]] schema_agreement = [["wire.handshake = none"]] } }`: each
/// protocol as the set form of format 3, or pinned to chains (core#317).
fn parse_accept_unverified(
    dependency: &str,
    value: &crate::package::config::idl::grammar::Value,
) -> Result<BTreeMap<String, Acceptance>, String> {
    use crate::package::config::idl::grammar::{Key, Value};

    let shape = || {
        format!(
            "dependency '{dependency}': 'accept_unverified' should be a dictionary of protocol \
             names to the guarantees accepted, like {{ Billing = [\"schema_agreement\"] }}, or \
             to each guarantee's chains, like {{ Billing = {{ schema_agreement = [[\"wire.handshake = none\"]] }} }}"
        )
    };
    let Value::Dictionary(dict) = value else {
        return Err(shape());
    };
    let mut accepted = BTreeMap::new();
    for assignment in &dict.assignments {
        let assignment = &assignment.value;
        let Key::Identifier(protocol) = &assignment.key else {
            return Err(shape());
        };
        let entry = match &assignment.value {
            Value::List(list) => {
                let mut set = Vec::new();
                for item in &list.items {
                    let Value::String(s) = item else {
                        return Err(shape());
                    };
                    set.push(guarantee_named(
                        dependency,
                        &protocol.value,
                        &strip_quotes(&s.value),
                    )?);
                }
                set.sort();
                set.dedup();
                Acceptance::Set(set)
            }
            Value::Dictionary(chains) => {
                Acceptance::Pinned(parse_pins(dependency, &protocol.value, chains)?)
            }
            _ => return Err(shape()),
        };
        accepted.insert(protocol.value.clone(), entry);
    }
    Ok(accepted)
}

fn guarantee_named(dependency: &str, protocol: &str, written: &str) -> Result<Guarantee, String> {
    Guarantee::from_name(written).ok_or_else(|| {
        let known: Vec<&str> = Guarantee::ALL.iter().map(|g| g.name()).collect();
        format!(
            "dependency '{dependency}': '{written}' in accept_unverified.{protocol} isn't a \
             guarantee; expected one of {}",
            known.join(", ")
        )
    })
}

/// `{ bounded_size = [[a::b::C.d, e::f::G], ["Orders.send(note)"]] ... }`: a
/// list of chains for each guarantee, each chain a list of hops (a bare path,
/// `a::b::C` or `a::b::C.d`, with a short id after the package where two share
/// a name) or one quoted cause token.
fn parse_pins(
    dependency: &str,
    protocol: &str,
    dict: &crate::package::config::idl::grammar::Dictionary,
) -> Result<Pins, String> {
    use crate::package::config::idl::grammar::{Key, Value};
    use crate::schema::ir::unverified::chain::MAX_CHAINS;

    let at = |guarantee: &str| {
        format!("dependency '{dependency}': accept_unverified.{protocol}.{guarantee}")
    };
    let mut pins = Pins::new();
    for assignment in &dict.assignments {
        let assignment = &assignment.value;
        let Key::Identifier(key) = &assignment.key else {
            return Err(format!(
                "dependency '{dependency}': accept_unverified.{protocol} should name guarantees, \
                 like {{ bounded_size = [[shop::orders::Order.blob]] }}"
            ));
        };
        let guarantee = guarantee_named(dependency, protocol, &key.value)?;
        let shape = || {
            format!(
                "{} should be a list of chains, each a list of hops like \
                 [shop::orders::Order.blob, blobs::api::Blob] or one quoted cause like \
                 [\"wire.handshake = none\"]",
                at(&key.value)
            )
        };
        let Value::List(chains) = &assignment.value else {
            return Err(shape());
        };
        if chains.items.is_empty() {
            return Err(format!(
                "{} lists no chain; leave the guarantee out instead",
                at(&key.value)
            ));
        }
        let mut set = std::collections::BTreeSet::new();
        for chain in &chains.items {
            let Value::List(items) = chain else {
                return Err(shape());
            };
            let mut hops = Vec::new();
            let mut token = None;
            for item in &items.items {
                match item {
                    Value::Hop(hop) => hops.push(hop.value.clone()),
                    Value::Namespaced(path) => hops.push(path.value.clone()),
                    Value::String(s) if items.items.len() == 1 => {
                        token = Some(strip_quotes(&s.value))
                    }
                    _ => return Err(shape()),
                }
            }
            set.insert(match (hops.is_empty(), token) {
                (false, None) => ChainPin::Hops(hops),
                (true, Some(token)) => ChainPin::Cause(token),
                _ => return Err(format!("{} has an empty chain", at(&key.value))),
            });
        }
        if pins.insert(guarantee, set).is_some() {
            return Err(format!("{} is listed twice", at(&key.value)));
        }
    }
    let total: usize = pins.values().map(|set| set.len()).sum();
    if total > MAX_CHAINS {
        return Err(format!(
            "dependency '{dependency}': accept_unverified.{protocol} pins {total} chains, more than \
             the {MAX_CHAINS} a protocol can have; no protocol gives up that many"
        ));
    }
    Ok(pins)
}
