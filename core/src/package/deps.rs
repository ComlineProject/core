// Dependency resolution — feature = "deps".
//
// Turns a declared `DependencyConfig` into an actually-compiled dependency:
// fetch it (a local path is already "fetched"; a git source is cloned/checked
// out at its pinned commit into a cache dir, by shelling out to `git` — see
// `resolve_git`), compile it the same way any Comline package compiles, and
// verify its content against the declared hash. Registry sources are parsed
// but rejected here — there's no registry server yet to resolve against.
//
// This module is opt-in (not part of `default`): only a native consumer that
// actually runs `comline build`/`check` (the CLI) needs it. Every other
// consumer of `comline-core` — including the wasm32 ones (the playground
// editor, the language server's analysis-only build) — simply doesn't enable
// the feature and is unaffected.

// Standard Uses
use std::collections::HashSet;
use std::path::{Path, PathBuf};

// Crate Uses
use crate::package::build::cas::storage::{to_cbor, Hash};
use crate::package::build::compile_package_with;
use crate::package::config::dependency::{git_checkout_dir, DependencyConfig, DependencySource, DEPS_CACHE_DIR};
use crate::package::config::ir::context::ProjectContext;
use crate::schema::ir::context::SchemaContext;
use crate::schema::ir::frozen::unit::FrozenUnit;

// External Uses
use eyre::{bail, eyre, Result};

/// A dependency, fetched and compiled.
pub struct ResolvedDependency {
    pub name: String,
    /// Where it ended up on disk — a `Path` dependency's target directory, or
    /// a `Git` dependency's cache checkout.
    pub resolved_path: PathBuf,
    /// The compiled dependency — its own schemas, ready to be merged into
    /// the consuming project's or vendored into its CAS tree.
    pub context: ProjectContext,
    /// blake3 hash over the dependency's frozen schema content (all schema
    /// contexts, in order) and its frozen config (`wire`, declared encodings,
    /// `unverified`, `settings`, ...) — stable across incidental source formatting, and the same
    /// wherever the dependency sits. Compared against `DependencyConfig::declared_hash()` when the author
    /// wrote one; always computed and recorded either way so drift is
    /// detectable on a later build even without a declared hash.
    pub content_hash: Hash,
    /// The dependency's effective version: what its own CAS history reports
    /// if it has one (`comline build` has been run inside it at least once),
    /// else the `MINIMUM_VERSION` placeholder used for anything unbuilt.
    pub version: String,
}

thread_local! {
    /// Whether resolving may fetch a git dependency. Off only inside
    /// [`without_fetching`].
    static FETCHING: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Run `f` with dependency resolution limited to what's already on disk:
/// path dependencies, and git dependencies `comline check` has fetched. One
/// that isn't there is an error rather than a fetch, and nothing in the
/// cache is changed. For an editor, which mustn't reach the network or
/// rewrite the cache as the user types.
pub fn without_fetching<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            FETCHING.set(self.0);
        }
    }
    let _restore = Restore(FETCHING.replace(false));
    f()
}

/// Resolve one dependency: fetch its source (if needed), compile it, and
/// verify its content hash. `project_root` is the *consuming* package's
/// directory (a `Path` dependency resolves relative to it); `cache_dir` is
/// where `Git` sources get cloned/checked out (conventionally
/// `<project_root>/.comline/deps-cache/`).
pub fn resolve(
    dep: &DependencyConfig,
    project_root: &Path,
    cache_dir: &Path,
) -> Result<ResolvedDependency> {
    resolve_with(dep, project_root, cache_dir, &mut HashSet::new())
}

/// [`resolve`], threading a set of package roots currently being compiled
/// somewhere up this same call stack — every recursive dependency compile
/// (this package's own dependencies, and theirs, ...) shares one set, so a
/// cycle anywhere in the graph (A depends on B depends on A, directly or
/// transitively) is a clean error instead of a stack overflow. Canonical
/// paths, so a symlink or a relative-vs-absolute spelling difference can't
/// hide a real cycle from this check.
pub(crate) fn resolve_with(
    dep: &DependencyConfig,
    project_root: &Path,
    cache_dir: &Path,
    in_progress: &mut HashSet<PathBuf>,
) -> Result<ResolvedDependency> {
    let resolved_path = match &dep.source {
        DependencySource::Path { path, .. } => project_root.join(path),
        DependencySource::Git { uri, commit, .. } => resolve_git(uri, commit, cache_dir)?,
        DependencySource::Registry { .. } => bail!(
            "dependency '{}': registry dependencies aren't supported yet — \
             no registry server exists to resolve against",
            dep.name
        ),
    };

    let canonical = resolved_path.canonicalize().unwrap_or_else(|_| resolved_path.clone());
    if !in_progress.insert(canonical.clone()) {
        bail!(
            "dependency cycle detected: '{}' (at '{}') depends on a package that's already \
             being resolved higher up this same dependency chain",
            dep.name,
            canonical.display()
        );
    }

    let context = compile_package_with(&resolved_path, in_progress).map_err(|e| {
        eyre!(
            "dependency '{}': failed to compile at '{}': {e}",
            dep.name,
            resolved_path.display()
        )
    });
    in_progress.remove(&canonical);
    let context = context?;

    let content_hash = hash_frozen_content(&context)?;

    match dep.declared_hash() {
        Some(declared) => {
            let computed = format!("blake3:{}", content_hash.to_hex());
            if declared != computed {
                bail!("{}", mismatch_message(&dep.name, declared, &computed, &context));
            }
        }
        None => {
            tracing::warn!(
                "dependency '{}' has no declared hash — trusting this resolution. \
                 Consider pinning: hash = \"blake3:{}\"",
                dep.name,
                content_hash.to_hex()
            );
        }
    }

    check_accepted(dep, &context)?;

    let version = resolved_version(&resolved_path);

    Ok(ResolvedDependency {
        name: dep.name.clone(),
        resolved_path,
        context,
        content_hash,
        version,
    })
}

/// Every `@unverified` protocol in a dependency has to be accepted by the
/// consumer, under that dependency in its `config.idp`: pinned to the chains to
/// each cause it gives up (core#317), so that a new cause asks again, or, in
/// the set form of format 3, for exactly the set. Not a diagnostic with a
/// level: if it could be lowered, accepting would mean nothing.
///
/// A protocol the build has no chains for is refused whatever is written: a
/// dependency judged without seeing it counts as given up (fail closed).
fn check_accepted(dep: &DependencyConfig, context: &ProjectContext) -> Result<()> {
    use crate::package::config::dependency::Acceptance;
    use crate::schema::ir::unverified::{self, pin};

    let mut problems = Vec::new();
    for schema_ctx in &context.schema_contexts {
        let schema_ref = schema_ctx.borrow();
        let frozen_ref = schema_ref.frozen_schema.borrow();
        let Some(units) = frozen_ref.as_ref() else { continue };
        for (protocol, set, reason) in unverified::protocols(units) {
            let chains = context.protocol_chains_as(
                &schema_ref.namespace,
                protocol,
                Some(dep.name.as_str()),
            );
            let given_up = unverified::describe(set);
            let reason = reason.map(|r| format!(": {r}")).unwrap_or_default();
            match dep.accept_unverified.get(protocol) {
                Some(Acceptance::Set(accepted)) if accepted.as_slice() == set => {
                    if chains.is_none() {
                        problems.push(pin::judge(&dep.name, protocol, set, None, &pin::Pins::new()).refusal.unwrap_or_default());
                        continue;
                    }
                    tracing::warn!(
                        "dependency '{}': `{protocol}` is accepted as a set of guarantees, which pins no chain, \
                         so a new cause behind one of them isn't asked about; `comline deps accept {}::{protocol}` pins it",
                        dep.name,
                        dep.name
                    );
                }
                Some(Acceptance::Set(old)) => problems.push(format!(
                    "protocol `{protocol}` now gives up {given_up}{reason}; it was accepted for {}\n  help: accept it under \
                     the dependency in config.idp:\n    {} = {{ accept_unverified = {{ {protocol} = {} }} }}",
                    if old.is_empty() { "nothing".to_string() } else { unverified::describe(old) },
                    dep.name,
                    unverified::written(set)
                )),
                Some(Acceptance::Pinned(pins)) => {
                    let verdict = pin::judge(&dep.name, protocol, set, chains.as_ref(), pins);
                    for stale in &verdict.stale {
                        tracing::warn!("dependency '{}': {stale}", dep.name);
                    }
                    problems.extend(verdict.refusal);
                }
                None => {
                    // Nothing accepted: shown with the pins it would take.
                    let verdict = pin::judge(&dep.name, protocol, set, chains.as_ref(), &pin::Pins::new());
                    let Some(live) = chains.as_ref().map(|chains| pin::live(chains, &dep.name)).filter(|live| {
                        !live.too_many && live.unseen.is_empty() && !live.pins.is_empty()
                    }) else {
                        problems.extend(verdict.refusal);
                        continue;
                    };
                    let entry = std::collections::BTreeMap::from([(protocol.to_string(), Acceptance::Pinned(live.pins()))]);
                    problems.push(format!(
                        "protocol `{protocol}` is unverified, giving up {given_up}{reason}\n  help: accept it with \
                         `comline deps accept {}::{protocol}`, or under the dependency in config.idp:\n    {} = {{\n        \
                         accept_unverified = {}\n    }}",
                        dep.name,
                        dep.name,
                        unverified::pin::written_pins(&entry, "        ", "    ")
                    ));
                }
            }
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        bail!("dependency '{}':\n{}", dep.name, problems.join("\n"))
    }
}

/// Resolve every dependency declared in `context`'s raw congregation, in a
/// deterministic (name-sorted) order regardless of `HashMap` iteration —
/// matching the freeze order `interpret_assignment_dependencies` already
/// uses. Shared by [`resolve_dependency_schemas`] (schema merging, during
/// `compile_package`) and CAS vendoring (during `build`, in
/// `package::build::cas::build`).
pub(crate) fn resolve_all(
    context: &ProjectContext,
    project_root: &Path,
    in_progress: &mut HashSet<PathBuf>,
) -> Result<Vec<ResolvedDependency>> {
    let deps = DependencyConfig::parse_dependencies(&context.config.assignments)
        .map_err(|e| eyre!("{e}"))?;
    if deps.is_empty() {
        return Ok(Vec::new());
    }

    let cache_dir = project_root.join(DEPS_CACHE_DIR);

    let mut names: Vec<&String> = deps.keys().collect();
    names.sort();

    names
        .into_iter()
        .map(|name| resolve_with(&deps[name], project_root, &cache_dir, in_progress))
        .collect()
}

/// Every declared dependency's own schemas, as its own compile froze them.
pub(crate) struct DependencySchemas {
    /// Each schema, namespaced under the dependency's declared name, with
    /// its frozen units already in place (`compile_state.complete`).
    pub schemas: Vec<SchemaContext>,
    /// Their sources, for finding the std schemas they import.
    pub sources: Vec<(Vec<String>, String)>,
    /// Each dependency's frozen config under its declared name, then its
    /// own dependencies' (see `ProjectContext::dependency_configs`).
    pub configs: Vec<(String, Vec<crate::package::config::ir::frozen::FrozenUnit>)>,
}

/// For every declared dependency: resolve it, verify its hash, and take its
/// own schemas from its own compile, each namespaced under the dependency's
/// declared name - `shared_types = { path = "../shared-types" }`'s `foo.ids`
/// becomes `shared_types::foo` in the consuming project, so
/// `use shared_types::foo::X` resolves the normal way. They're not compiled
/// again: a dependency is judged once, by its own package (its settings, its
/// default handshake), and the consumer sees the IR its authors built. Only
/// the `Namespace` unit changes, to the prefixed name. Called from
/// `package::build::interpret_schemas`.
pub(crate) fn resolve_dependency_schemas(
    context: &ProjectContext,
    project_root: &Path,
    in_progress: &mut HashSet<PathBuf>,
) -> Result<DependencySchemas> {
    let mut found = DependencySchemas { schemas: Vec::new(), sources: Vec::new(), configs: Vec::new() };
    for resolved in resolve_all(context, project_root, in_progress)? {
        found.configs.push((resolved.name.clone(), resolved.context.config_frozen.clone().unwrap_or_default()));
        found.configs.extend(resolved.context.dependency_configs.iter().cloned());
        // Its own schemas only: the std schemas and any dependencies of its
        // own that its compile pulled in aren't part of what it publishes.
        for (namespace, source) in
            crate::package::build::glob_schema_sources(&resolved.resolved_path)?
        {
            let compiled = resolved
                .context
                .schema_contexts
                .iter()
                .find(|schema| schema.borrow().namespace == namespace)
                .ok_or_else(|| eyre!("dependency '{}': schema '{}' wasn't compiled", resolved.name, namespace.join("::")))?;
            let mut schema = compiled.borrow().clone();
            let mut prefixed = vec![resolved.name.clone()];
            prefixed.extend(namespace);
            let joined = prefixed.join("::");
            if let Some(units) = schema.frozen_schema.get_mut() {
                for unit in units {
                    if let FrozenUnit::Namespace(name) = unit {
                        *name = joined.clone();
                    }
                }
            }
            // Its warnings are its authors' to act on.
            schema.warnings.get_mut().clear();
            schema.namespace = prefixed.clone();
            schema.provenance = crate::schema::ir::provenance::Provenance::Dependency(resolved.name.clone());
            found.schemas.push(schema);
            found.sources.push((prefixed, source));
        }
    }
    Ok(found)
}

/// A resolved dependency's effective version: whatever its own `.comline/`
/// history's `refs/heads/main` currently points to, or a fixed placeholder
/// if it has never been built. Declared `version` strings on `Git`/`Registry`
/// sources describe the *pin*, not necessarily what the resolved content's
/// own CAS history says — this reads the ground truth.
fn resolved_version(package_path: &Path) -> String {
    use crate::package::build::cas::objects::Commit;
    use crate::package::build::cas::{REF_HEAD_MAIN_FILENAME, read_ref, ref_exists, ObjectStore};

    if !ref_exists(package_path, REF_HEAD_MAIN_FILENAME) {
        return "0.0.0-unbuilt".to_string();
    }

    (|| -> Result<String> {
        let store = ObjectStore::new(package_path);
        let commit_hash = read_ref(package_path, REF_HEAD_MAIN_FILENAME)?;
        let commit = Commit::from_bytes(&store.read(&commit_hash)?)?;
        Ok(commit.version)
    })()
    .unwrap_or_else(|_| "0.0.0-unbuilt".to_string())
}

/// Names the scheme [`hash_frozen_content`] hashes under, and starts its
/// input. A pin is a bare `blake3:<hex>`, so the scheme can't be read off
/// one; the tag is what keeps two schemes from ever producing the same hash
/// for the same content. Changing what is hashed, or how, means a new tag.
///
/// v3 clears the schemas' spans; v2 hashed them, so a pin changed with the
/// schemas' line endings, blank lines and comments ([`PREVIOUS_SCHEME`]).
const CONTENT_HASH_SCHEME: &str = "comline-dep-content-v3";

/// The scheme before [`CONTENT_HASH_SCHEME`]: the same content, spans and
/// all. Kept to recognise a pin made with it (see [`mismatch_message`]),
/// never to accept one.
const PREVIOUS_SCHEME: &str = "comline-dep-content-v2";

/// The dependency's content hash: blake3 over [`CONTENT_HASH_SCHEME`] and two
/// sections, each length-prefixed so the parts can't run into each other.
///
/// - **schemas:** every schema context's frozen units, in order, as CBOR.
///   Mirrors the shape that becomes the dependency's vendored CAS subtree.
/// - **config:** the dependency's frozen `config.idp` (`config_frozen`), one
///   CBOR value per unit, sorted by those bytes, so the order the keys are
///   written in doesn't matter. This is what the consumer reads beside the
///   schemas: `wire`, the declared encodings (each with its `profile_hash`
///   and `has_vectors`), `unverified`, the default `handshake`, `settings`,
///   `id` and the edition. See [`covered_by_pin`] for what is left out.
///
/// Both are the frozen form, not source text: no spans
/// ([`identity`](crate::schema::ir::frozen::identity)), paths or comments
/// reach the hash, and every map in it is ordered, so it is the same on
/// every platform, however the schemas are laid out and wherever the
/// dependency sits.
fn hash_frozen_content(context: &ProjectContext) -> Result<Hash> {
    hash_content(context, CONTENT_HASH_SCHEME, Spans::Cleared, Facts::Kept)
}

/// What a pin was made of before declared encodings froze their profile's
/// `facts` (format row 3.24): the same, with every `facts` empty, which is
/// how such a unit was written. Kept to recognise such a pin (see
/// [`mismatch_message`]), never to accept one.
fn hash_frozen_content_before_facts(context: &ProjectContext) -> Result<Hash> {
    hash_content(context, CONTENT_HASH_SCHEME, Spans::Cleared, Facts::Cleared)
}

/// What a pin was made of under [`PREVIOUS_SCHEME`], which no core that
/// froze `facts` hashed under: spans kept, every `facts` empty.
fn hash_frozen_content_v2(context: &ProjectContext) -> Result<Hash> {
    hash_content(context, PREVIOUS_SCHEME, Spans::Kept, Facts::Cleared)
}

/// Whether the schemas' spans reach a hash.
#[derive(Clone, Copy)]
enum Spans {
    Cleared,
    /// Only to recognise pins made before they were cleared.
    Kept,
}

/// Whether a declared encoding's `facts` reach a hash.
#[derive(Clone, Copy)]
enum Facts {
    Kept,
    /// Only to recognise pins made before they were frozen.
    Cleared,
}

fn hash_content(context: &ProjectContext, scheme: &str, spans: Spans, facts: Facts) -> Result<Hash> {
    use crate::package::config::ir::frozen::FrozenUnit as Config;

    let mut input = Vec::new();
    input.extend_from_slice(scheme.as_bytes());
    input.push(0);
    push_section(&mut input, "schemas", &[schema_units_cbor(context, spans)?]);

    let mut config = context
        .config_frozen
        .iter()
        .flatten()
        .filter(|unit| covered_by_pin(unit))
        .map(|unit| match (facts, unit) {
            (Facts::Cleared, Config::Encoding { .. }) => {
                let mut unit = unit.clone();
                if let Config::Encoding { facts, .. } = &mut unit {
                    facts.clear();
                }
                to_cbor(&unit)
            }
            _ => to_cbor(unit),
        })
        .collect::<Result<Vec<_>>>()?;
    config.sort();
    push_section(&mut input, "config", &config);

    Ok(Hash::from_bytes(&input))
}

/// Whether a frozen config unit is part of what a pin covers: all of them
/// but two, each left out on purpose.
///
/// - `PublishRegistry` says where the package publishes to, not what it
///   guarantees; moving a registry is no new version.
/// - `Dependency` names the dependency's own dependencies. Each of those is
///   pinned by its own `hash` where this dependency declares it, and checked
///   when this one is resolved; their schemas are in the schema section.
///
/// `Settings` stay in: they set the dependency's default bounds and the
/// annotations it allows, so a change is a change to what it declares even
/// where no frozen unit moves yet. No wildcard arm: a new kind of unit has
/// to be decided here.
fn covered_by_pin(unit: &crate::package::config::ir::frozen::FrozenUnit) -> bool {
    use crate::package::config::ir::frozen::FrozenUnit as Config;
    match unit {
        Config::PublishRegistry(_) | Config::Dependency(_) => false,
        Config::Namespace(_)
        | Config::PackageId(_)
        | Config::SpecificationVersion(_)
        | Config::PackageVersion(_)
        | Config::SchemaPath(_)
        | Config::CodeGeneration(_)
        | Config::Settings(_)
        | Config::Handshake(_)
        | Config::HandshakeParams(_)
        | Config::Wire { .. }
        | Config::Encoding { .. }
        | Config::Unverified(_) => true,
    }
}

/// A section's name and parts, each with its length (8 bytes, little-endian).
fn push_section(input: &mut Vec<u8>, name: &str, parts: &[Vec<u8>]) {
    let len = |n: usize| (n as u64).to_le_bytes();
    input.extend_from_slice(&len(name.len()));
    input.extend_from_slice(name.as_bytes());
    input.extend_from_slice(&len(parts.len()));
    for part in parts {
        input.extend_from_slice(&len(part.len()));
        input.extend_from_slice(part);
    }
}

/// Every schema context's frozen units, as CBOR.
fn schema_units_cbor(context: &ProjectContext, spans: Spans) -> Result<Vec<u8>> {
    let mut all_units = Vec::new();
    for schema_ctx in &context.schema_contexts {
        let schema_ref = schema_ctx.borrow();
        let frozen_ref = schema_ref.frozen_schema.borrow();
        if let Some(units) = frozen_ref.as_ref() {
            all_units.push(match spans {
                Spans::Cleared => crate::schema::ir::frozen::identity::without_spans(units),
                Spans::Kept => units.clone(),
            });
        }
    }
    to_cbor(&all_units)
}

/// What a pin was made of before [`CONTENT_HASH_SCHEME`]: the schemas alone.
/// Kept to recognise such a pin (see [`mismatch_message`]), never to accept
/// one.
fn hash_frozen_content_v1(context: &ProjectContext) -> Result<Hash> {
    Ok(Hash::from_bytes(&schema_units_cbor(context, Spans::Kept)?))
}

/// What a hash mismatch says. An older comline's pin of what was resolved is
/// told so, and how to re-pin, rather than "tampered":
/// - made before declared encodings' `facts` were frozen (row 3.24): only
///   those are new to it;
/// - made under [`PREVIOUS_SCHEME`]: it changed with how the schemas are laid
///   out, and the `facts` are new to it too;
/// - the schemas-only hash, made before pins covered config (core#252): the
///   schemas haven't changed, and the pin was never checking the rest.
///
/// A pin older than that and for a dependency that has changed since can't be
/// told from any other wrong pin, and gets the plain mismatch.
fn mismatch_message(
    name: &str,
    declared: &str,
    computed: &str,
    context: &ProjectContext,
) -> String {
    let made_with = |hash: Result<Hash>| {
        hash.map(|old| declared == format!("blake3:{}", old.to_hex())).unwrap_or(false)
    };
    if made_with(hash_frozen_content_before_facts(context)) {
        format!(
            "dependency '{name}': this pin was made by an older comline. Pins now also cover the \
             facts its declared encodings' profiles state, which the old ones left unchecked; \
             its schemas and the rest of its config are the ones that were pinned. Review its \
             declared encodings, then re-pin: in the `{name}` entry of your config.idp, set \
             hash = \"{computed}\""
        )
    } else if made_with(hash_frozen_content_v2(context)) {
        format!(
            "dependency '{name}': this pin was made by an older comline, whose pins changed with \
             how the dependency's schemas are laid out (line endings, blank lines, comments), and \
             which left the facts its declared encodings' profiles state unchecked; its schemas \
             and the rest of its config are the ones that were pinned. Review its declared \
             encodings, then re-pin: in the `{name}` entry of your config.idp, set \
             hash = \"{computed}\""
        )
    } else if made_with(hash_frozen_content_v1(context)) {
        format!(
            "dependency '{name}': this pin was made by an older comline. Pins now also cover the \
             dependency's config (its `wire`, declared encodings, `unverified` and `settings`), \
             which the old ones left unchecked; its schemas are the ones that were pinned. \
             Review its config.idp, then re-pin: in the `{name}` entry of your config.idp, set \
             hash = \"{computed}\""
        )
    } else {
        format!(
            "dependency '{name}': hash mismatch — declared {declared}, resolved to {computed}. \
             Either the source changed without updating the pin, or something tampered with it. \
             (A pin made before pins covered the dependency's config is re-pinned the same \
             way: review what changed, then set hash = \"{computed}\" in the `{name}` entry \
             of your config.idp.)"
        )
    }
}

/// Fetch (or reuse a cached checkout of) a git dependency at its pinned
/// commit, by shelling out to the system `git` binary. Cache key is a hash of
/// `uri` + `commit`, so distinct pins never collide and re-resolving the same
/// pin is a no-op after the first fetch.
///
/// Deliberately not a `git2`/`libgit2` dependency: `libgit2`'s HTTPS
/// transport links OpenSSL, a C library that isn't reliably available to
/// build against everywhere this crate builds (and would need vendoring or a
/// system install either way). Shelling out to `git` needs nothing but `git`
/// itself already being on `PATH` — true of essentially every dev machine
/// and CI image, and the same assumption the rest of this toolchain already
/// makes (`comline new --git` runs `git init` the same way).
///
/// The checkout is made next to its final place and renamed into it only once
/// `git checkout` succeeded, so a fetch that dies partway (remote unreachable,
/// dropped connection, a commit that doesn't exist) leaves nothing behind for
/// the next attempt to mistake for a finished checkout. A checkout in the
/// cache that is *not* at the pinned commit (one an earlier version left
/// half-made) is thrown away and fetched again rather than reused.
///
/// A checkout is reused only if it is also *clean* (see [`is_clean`]): the
/// commit pins what the dependency is, but not what is on disk in the cache,
/// and what gets compiled is the files. One that was edited, or has files
/// added to it, is thrown away the same way and fetched again, and the log
/// says so. Not repaired in place: it is the checkout's own `.git` that
/// would do the repairing, and the cache is already managed by being deleted
/// and fetched again.
fn resolve_git(uri: &str, commit: &str, cache_dir: &Path) -> Result<PathBuf> {
    let checkout_path = git_checkout_dir(cache_dir, uri, commit);

    if checkout_path.join(".git").exists() {
        // Already fetched for this exact uri+commit pin — reuse it. The pin
        // is the commit, which is immutable, so there is nothing to update.
        if is_checked_out_at(&checkout_path, commit) {
            if is_clean(&checkout_path) {
                return Ok(checkout_path);
            }
            if !FETCHING.get() {
                bail!(
                    "'{uri}' at {commit} has been changed in the dependency cache — run `comline check` to restore it"
                );
            }
            tracing::warn!(
                "the cached checkout of '{uri}' at {commit} had been changed; restoring it from the pinned commit"
            );
        } else if !FETCHING.get() {
            bail!("'{uri}' at {commit} isn't fetched correctly — run `comline check` to fetch it again");
        }
        remove_dir(&checkout_path)?;
    }
    if !FETCHING.get() {
        bail!("'{uri}' at {commit} isn't fetched yet — run `comline check` to fetch it");
    }

    let mut staging_name = checkout_path.file_name().unwrap_or_default().to_os_string();
    staging_name.push(".partial");
    let staging_path = checkout_path.with_file_name(staging_name);

    // A staging dir left by an interrupted run (killed mid-fetch) starts over.
    remove_dir(&staging_path)?;
    std::fs::create_dir_all(&staging_path).map_err(|e| {
        eyre!(
            "failed to create dependency checkout dir '{}': {e}",
            staging_path.display()
        )
    })?;

    if let Err(error) = fetch_commit(&staging_path, uri, commit) {
        let _ = std::fs::remove_dir_all(&staging_path);
        return Err(error);
    }

    // `rename` won't replace an existing directory on every platform.
    remove_dir(&checkout_path)?;
    std::fs::rename(&staging_path, &checkout_path).map_err(|e| {
        eyre!(
            "failed to move dependency checkout '{}' into place at '{}': {e}",
            staging_path.display(),
            checkout_path.display()
        )
    })?;

    Ok(checkout_path)
}

/// Fetch `commit` from `uri` into a new repository at `dir` and check it out.
fn fetch_commit(dir: &Path, uri: &str, commit: &str) -> Result<()> {
    run_git(dir, &["init", "--quiet"])?;
    run_git(dir, &["remote", "add", "origin", uri])?;
    // `--depth 1` works for a branch/tag ref on most forges; a bare commit
    // SHA needs the full history on servers that don't support fetching an
    // arbitrary commit directly (classic `git`/`smart HTTP` does; some do
    // not) — fall back to a full fetch if the shallow one fails.
    if run_git_allow_failure(dir, &["fetch", "--depth", "1", "origin", commit]).is_err() {
        run_git(dir, &["fetch", "origin"])?;
    }
    run_git(dir, &["checkout", "--quiet", commit])
}

/// Whether the repository at `dir` has `commit` checked out: its `HEAD` is
/// the commit `commit` names. A repository that was `init`ed but never
/// checked out has an unborn `HEAD` and answers no.
fn is_checked_out_at(dir: &Path, commit: &str) -> bool {
    let rev_parse = |rev: &str| git_output(dir, &["rev-parse", "--verify", "--quiet", rev]);
    match (rev_parse("HEAD"), rev_parse(&format!("{commit}^{{commit}}"))) {
        (Ok(head), Ok(pinned)) => head == pinned,
        _ => false,
    }
}

/// Whether the working tree at `dir` is exactly what `HEAD` has: nothing
/// edited, nothing deleted, nothing added. Added includes what git is told to
/// ignore (`--ignored`): a `.gitignore` in the dependency is the
/// dependency's to write, so it can't be what decides which files in it are
/// looked at. Nested git dependencies are the one exception: compiling a
/// dependency fetches *its* git dependencies into its own
/// `.comline/deps-cache`, and each of those is checked the same way when it
/// is resolved.
///
/// Anything that goes wrong asking is "not clean".
fn is_clean(dir: &Path) -> bool {
    let nested = format!(":(exclude){DEPS_CACHE_DIR}");
    git_output(
        dir,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignored",
            "--",
            ".",
            &nested,
        ],
    )
    .is_ok_and(|changes| changes.is_empty())
}

/// Remove `dir` and everything in it; a directory that isn't there is fine.
fn remove_dir(dir: &Path) -> Result<()> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(eyre!("failed to remove '{}': {e}", dir.display())),
    }
}

fn run_git(dir: &Path, args: &[&str]) -> Result<()> {
    run_git_allow_failure(dir, args)
        .map_err(|e| eyre!("git {} (in '{}'): {e}", args.join(" "), dir.display()))
}

fn run_git_allow_failure(dir: &Path, args: &[&str]) -> Result<()> {
    git_output(dir, args).map(|_| ())
}

/// Run `git` with `args` in `dir`: its trimmed stdout, or an error carrying
/// its stderr.
///
/// A checkout in the cache is somebody else's repository, and its
/// `.git/config` is read by every command run in it. `core.fsmonitor` names a
/// program git runs whenever it looks at the index (`status`, `reset`,
/// `checkout`), so it is set off on the command line, which wins over the
/// config. (Hooks are not a way in here: none of these commands runs one,
/// and a fresh `git init` has none.) `GIT_OPTIONAL_LOCKS=0` keeps `status`
/// from refreshing, and so writing, the index.
fn git_output(dir: &Path, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("git")
        .args(["-c", "core.fsmonitor=false", "-c", "core.ignoreStat=false"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(dir)
        .output()
        .map_err(|e| {
            eyre!(
                "failed to run `git {}`: {e} (is git installed and on PATH?)",
                args.join(" ")
            )
        })?;

    if !output.status.success() {
        bail!(
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::config::dependency::{Acceptance, ChainPin};
    use crate::schema::ir::frozen::unit::Guarantee;
    use crate::schema::ir::frozen::unit_items;

    /// End to end: a consumer package whose schema `use`s a type from a
    /// `Path` dependency compiles, and the cross-package reference resolves
    /// — this is the actual point of vendoring a dependency's schema into
    /// the same `interpret_schema_sources` pass, not just fetching it.
    #[test]
    fn a_consumer_resolves_a_type_from_its_path_dependency() {
        let tmp = tempfile::tempdir().unwrap();

        let dep_dir = tmp.path().join("shared-types");
        std::fs::create_dir_all(dep_dir.join("src")).unwrap();
        std::fs::write(
            dep_dir.join("config.idp"),
            "congregation shared_types\nspecification_version = 1\n",
        )
        .unwrap();
        std::fs::write(
            dep_dir.join("src/models.ids"),
            "struct Thing {\n    id: u64\n}\n",
        )
        .unwrap();

        let consumer_dir = tmp.path().join("consumer");
        std::fs::create_dir_all(consumer_dir.join("src")).unwrap();
        std::fs::write(
            consumer_dir.join("config.idp"),
            "congregation consumer\n\
             specification_version = 1\n\
             \n\
             dependencies = {\n    \
                 shared_types = {\n        \
                     path = \"../shared-types\"\n    \
                 }\n\
             }\n",
        )
        .unwrap();
        std::fs::write(
            consumer_dir.join("src/api.ids"),
            "use shared_types::models::Thing\n\
             \n\
             struct Holder {\n    \
                 thing: Thing\n\
             }\n",
        )
        .unwrap();

        let context = crate::package::build::compile_package(&consumer_dir)
            .expect("consumer package with a resolvable dependency should compile");
        assert_eq!(
            context.schema_contexts.len(),
            2,
            "the consumer's own schema plus the dependency's, merged into one pass"
        );
    }

    /// A dependency with a named `settings Strict { ... }` block in one of
    /// its schemas, plus a consumer whose `.idp` adopts it via
    /// `settings = shared_types::settings::Strict` — end to end, the
    /// consumer's own frozen settings should be exactly that block's
    /// content, not merged against anything, not the empty default.
    #[test]
    fn a_cross_package_settings_reference_resolves_to_the_named_blocks_content() {
        use crate::package::config::ir::frozen::settings;
        use crate::settings::value::SettingsValue;

        let tmp = tempfile::tempdir().unwrap();

        let dep_dir = tmp.path().join("shared-types");
        std::fs::create_dir_all(dep_dir.join("src")).unwrap();
        std::fs::write(
            dep_dir.join("config.idp"),
            "congregation shared_types\nspecification_version = 1\n",
        )
        .unwrap();
        std::fs::write(
            dep_dir.join("src/policy.ids"),
            "settings Strict {\n    max_depth = 4\n}\n",
        )
        .unwrap();

        let consumer_dir = tmp.path().join("consumer");
        std::fs::create_dir_all(consumer_dir.join("src")).unwrap();
        std::fs::write(
            consumer_dir.join("config.idp"),
            "congregation consumer\n\
             specification_version = 1\n\
             \n\
             dependencies = {\n    \
                 shared_types = {\n        \
                     path = \"../shared-types\"\n    \
                 }\n\
             }\n\
             \n\
             settings = shared_types::settings::Strict\n",
        )
        .unwrap();
        std::fs::write(consumer_dir.join("src/api.ids"), "struct Thing {\n    id: u64\n}\n")
            .unwrap();

        let context = crate::package::build::compile_package(&consumer_dir)
            .expect("a resolvable cross-package settings reference should compile");
        let frozen = context.config_frozen.as_deref().expect("config_frozen should be set");
        let dict = settings(frozen).expect("a Settings unit should be frozen");
        assert_eq!(
            dict.get("max_depth"),
            Some(&SettingsValue::Integer(4)),
            "the consumer's settings should be exactly the referenced block's content: {dict:?}"
        );
    }

    #[test]
    fn a_cross_package_settings_reference_to_an_undeclared_dependency_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let consumer_dir = tmp.path().join("consumer");
        std::fs::create_dir_all(consumer_dir.join("src")).unwrap();
        std::fs::write(
            consumer_dir.join("config.idp"),
            "congregation consumer\n\
             specification_version = 1\n\
             \n\
             settings = nonexistent::settings::Strict\n",
        )
        .unwrap();
        std::fs::write(consumer_dir.join("src/api.ids"), "struct Thing {\n    id: u64\n}\n")
            .unwrap();

        let err = crate::package::build::compile_package(&consumer_dir)
            .expect_err("no `nonexistent` dependency is declared");
        assert!(err.to_string().contains("no dependency named `nonexistent`"), "got: {err}");
    }

    #[test]
    fn a_cross_package_settings_reference_to_a_missing_block_errors() {
        let tmp = tempfile::tempdir().unwrap();

        let dep_dir = tmp.path().join("shared-types");
        write_minimal_package(&dep_dir, "shared_types");

        let consumer_dir = tmp.path().join("consumer");
        std::fs::create_dir_all(consumer_dir.join("src")).unwrap();
        std::fs::write(
            consumer_dir.join("config.idp"),
            "congregation consumer\n\
             specification_version = 1\n\
             \n\
             dependencies = {\n    \
                 shared_types = {\n        \
                     path = \"../shared-types\"\n    \
                 }\n\
             }\n\
             \n\
             settings = shared_types::settings::Strict\n",
        )
        .unwrap();
        std::fs::write(consumer_dir.join("src/api.ids"), "struct Thing {\n    id: u64\n}\n")
            .unwrap();

        let err = crate::package::build::compile_package(&consumer_dir)
            .expect_err("shared_types has no settings block named Strict");
        assert!(
            err.to_string().contains("no settings block named `Strict`"),
            "got: {err}"
        );
    }

    #[test]
    fn an_ambiguous_cross_package_settings_block_errors() {
        let tmp = tempfile::tempdir().unwrap();

        let dep_dir = tmp.path().join("shared-types");
        std::fs::create_dir_all(dep_dir.join("src")).unwrap();
        std::fs::write(
            dep_dir.join("config.idp"),
            "congregation shared_types\nspecification_version = 1\n",
        )
        .unwrap();
        std::fs::write(dep_dir.join("src/a.ids"), "settings Strict {\n    max_depth = 4\n}\n")
            .unwrap();
        std::fs::write(dep_dir.join("src/b.ids"), "settings Strict {\n    max_depth = 8\n}\n")
            .unwrap();

        let consumer_dir = tmp.path().join("consumer");
        std::fs::create_dir_all(consumer_dir.join("src")).unwrap();
        std::fs::write(
            consumer_dir.join("config.idp"),
            "congregation consumer\n\
             specification_version = 1\n\
             \n\
             dependencies = {\n    \
                 shared_types = {\n        \
                     path = \"../shared-types\"\n    \
                 }\n\
             }\n\
             \n\
             settings = shared_types::settings::Strict\n",
        )
        .unwrap();
        std::fs::write(consumer_dir.join("src/api.ids"), "struct Thing {\n    id: u64\n}\n")
            .unwrap();

        let err = crate::package::build::compile_package(&consumer_dir)
            .expect_err("two schemas both define settings Strict - ambiguous");
        assert!(err.to_string().contains("ambiguous"), "got: {err}");
    }

    /// A ↔ B, each the other's `Path` dependency: a direct cycle. Without
    /// the guard, this recurses forever (stack overflow); with it, a clean
    /// error naming the cycle.
    #[test]
    fn a_dependency_cycle_is_a_clean_error_not_a_stack_overflow() {
        let tmp = tempfile::tempdir().unwrap();

        let a_dir = tmp.path().join("a");
        let b_dir = tmp.path().join("b");
        std::fs::create_dir_all(a_dir.join("src")).unwrap();
        std::fs::create_dir_all(b_dir.join("src")).unwrap();
        std::fs::write(
            a_dir.join("config.idp"),
            "congregation a\n\
             specification_version = 1\n\
             \n\
             dependencies = {\n    \
                 b = {\n        \
                     path = \"../b\"\n    \
                 }\n\
             }\n",
        )
        .unwrap();
        std::fs::write(a_dir.join("src/api.ids"), "struct Thing {\n    id: u64\n}\n").unwrap();
        std::fs::write(
            b_dir.join("config.idp"),
            "congregation b\n\
             specification_version = 1\n\
             \n\
             dependencies = {\n    \
                 a = {\n        \
                     path = \"../a\"\n    \
                 }\n\
             }\n",
        )
        .unwrap();
        std::fs::write(b_dir.join("src/api.ids"), "struct Thing {\n    id: u64\n}\n").unwrap();

        let err = crate::package::build::compile_package(&a_dir)
            .expect_err("A depends on B depends on A should be a clean error");
        assert!(err.to_string().contains("cycle"), "got: {err}");
    }

    /// A package whose `Billing` protocol runs no handshake, marked.
    fn write_unverified_package(dir: &Path) {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("config.idp"),
            "congregation billing\nspecification_version = 1\n\
             settings = { annotations = { unverified = { allowed = true } } }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/api.ids"),
            "@handshake = \"none\"\n@unverified = \"the 2009 gateway\"\n\
             protocol Billing {\n    function charge();\n}\n",
        )
        .unwrap();
    }

    fn accepting(set: &[Guarantee]) -> DependencyConfig {
        let mut dep = path_dep("billing", "billing", None);
        dep.accept_unverified
            .insert("Billing".to_string(), Acceptance::Set(set.to_vec()));
        dep
    }

    #[test]
    fn an_unverified_protocol_has_to_be_accepted_for_exactly_its_set() {
        let tmp = tempfile::tempdir().unwrap();
        write_unverified_package(&tmp.path().join("billing"));
        let cache = tmp.path().join("cache");
        let resolve = |dep: &DependencyConfig| resolve(dep, tmp.path(), &cache).map(|_| ());

        let err = resolve(&path_dep("billing", "billing", None)).unwrap_err().to_string();
        assert!(err.contains("protocol `Billing` is unverified"), "{err}");
        assert!(err.contains("the 2009 gateway"), "{err}");
        // What it shows to write is the pinned form, with the chain: this
        // protocol's own `@handshake`.
        assert!(
            err.contains("comline deps accept billing::Billing"),
            "{err}"
        );
        assert!(
            err.contains(
                "        accept_unverified = {\n            Billing = {\n                \
                 schema_agreement = [[\"@handshake = none\"]]\n                \
                 encoding_agreement = [[\"@handshake = none\"]]\n            }\n        }"
            ),
            "{err}"
        );

        // Accepted for less than it now gives up: stopped again.
        let stale = resolve(&accepting(&[Guarantee::SchemaAgreement])).unwrap_err().to_string();
        assert!(stale.contains("it was accepted for schema agreement"), "{stale}");

        resolve(&accepting(&[Guarantee::SchemaAgreement, Guarantee::EncodingAgreement]))
            .expect("accepted for its whole set");
    }

    #[test]
    fn the_acceptance_shows_the_reasons_the_package_gave() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("billing");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("config.idp"),
            "congregation billing\nspecification_version = 1\nhandshake = \"none\"\n\
             unverified = {\n    schema_agreement = \"the gateway pins schemas by contract\"\n    \
             encoding_agreement = \"the gateway only speaks one encoding\"\n}\n\
             settings = { annotations = { unverified = { allowed = true } } }\n",
        )
        .unwrap();
        // No marker of its own: the package says why.
        std::fs::write(dir.join("src/api.ids"), "protocol Billing {\n    function charge();\n}\n").unwrap();
        let cache = tmp.path().join("cache");

        let err = resolve(&path_dep("billing", "billing", None), tmp.path(), &cache).map(|_| ()).unwrap_err().to_string();
        assert!(err.contains("protocol `Billing` is unverified, giving up schema agreement and encoding agreement"), "{err}");
        assert!(
            err.contains(
                "schema agreement \"the gateway pins schemas by contract\", \
                 encoding agreement \"the gateway only speaks one encoding\""
            ),
            "{err}"
        );
        resolve(&accepting(&[Guarantee::SchemaAgreement, Guarantee::EncodingAgreement]), tmp.path(), &cache)
            .expect("accepted for its whole set");
    }

    #[test]
    fn a_consumer_judges_a_dependencys_schemas_by_the_dependencys_own_package() {
        use crate::schema::ir::frozen::unit::FrozenUnit;
        use crate::schema::ir::unverified;

        // The dependency allows `@unverified` and defaults to no handshake;
        // its protocol relies on that default.
        let tmp = tempfile::tempdir().unwrap();
        let billing = tmp.path().join("billing");
        std::fs::create_dir_all(billing.join("src")).unwrap();
        std::fs::write(
            billing.join("config.idp"),
            "congregation billing\nspecification_version = 1\nhandshake = \"none\"\n\
             settings = { annotations = { unverified = { allowed = true } } }\n",
        )
        .unwrap();
        std::fs::write(
            billing.join("src/api.ids"),
            "@unverified = \"the 2009 gateway\"\nprotocol Billing {\n    function charge();\n}\n",
        )
        .unwrap();

        // The consumer allows neither, and only accepts.
        let app = tmp.path().join("app");
        std::fs::create_dir_all(app.join("src")).unwrap();
        std::fs::write(app.join("src/a.ids"), "struct A {\n    x: u32\n}\n").unwrap();
        let write_config = |accept: &str| {
            std::fs::write(
                app.join("config.idp"),
                format!(
                    "congregation app\nspecification_version = 1\ndependencies = {{\n    \
                     billing = {{\n        path = \"../billing\"\n        {accept}\n    }}\n}}\n"
                ),
            )
            .unwrap();
        };

        write_config("");
        let err = crate::package::build::compile_package(&app).unwrap_err().to_string();
        assert!(err.contains("protocol `Billing` is unverified"), "{err}");

        write_config(
            "accept_unverified = { Billing = [\"schema_agreement\", \"encoding_agreement\"] }",
        );
        let context = crate::package::build::compile_package(&app).expect("accepted");
        let merged = context
            .schema_contexts
            .iter()
            .find(|s| s.borrow().namespace == ["billing", "api"])
            .unwrap()
            .borrow()
            .frozen_schema
            .borrow()
            .clone()
            .unwrap();
        let params = merged
            .iter()
            .find_map(|u| match u {
                FrozenUnit::Protocol(unit_items::Protocol { parameters, .. }) => Some(parameters.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(unverified::handshake(&params), "none");
        assert_eq!(unverified::frozen_set(&params).len(), 2);
    }

    #[test]
    fn a_consumer_accepts_what_a_dependencys_custom_handshake_gives_up() {
        use crate::schema::ir::frozen::unit::{FrozenUnit, Guarantee};
        use crate::schema::ir::unverified;

        // The dependency declares a handshake whose profile establishes
        // encoding agreement only, and uses it by default.
        let tmp = tempfile::tempdir().unwrap();
        let billing = tmp.path().join("billing");
        std::fs::create_dir_all(billing.join("src")).unwrap();
        std::fs::create_dir_all(billing.join("profiles")).unwrap();
        std::fs::write(
            billing.join("config.idp"),
            "congregation billing\nspecification_version = 1\n\
             encodings = {\n    \"com.acme.hello@1\" = { kind = \"handshake\" profile = \"profiles/hello.json\" }\n}\n\
             handshake = \"com.acme.hello@1\"\n\
             settings = { annotations = { unverified = { allowed = true } } }\n",
        )
        .unwrap();
        std::fs::write(
            billing.join("profiles/hello.json"),
            r#"{ "name": "com.acme.hello@1", "kind": "handshake",
                 "facts": { "encoding_agreement": { "value": true, "proven_by": ["hello/agree"] } } }"#,
        )
        .unwrap();
        std::fs::write(
            billing.join("src/api.ids"),
            "@unverified = \"hello checks the schema out of band\"\nprotocol Billing {\n    function charge();\n}\n",
        )
        .unwrap();

        let app = tmp.path().join("app");
        std::fs::create_dir_all(app.join("src")).unwrap();
        std::fs::write(app.join("src/a.ids"), "struct A {\n    x: u32\n}\n").unwrap();
        let write_config = |accept: &str| {
            std::fs::write(
                app.join("config.idp"),
                format!(
                    "congregation app\nspecification_version = 1\ndependencies = {{\n    \
                     billing = {{\n        path = \"../billing\"\n        {accept}\n    }}\n}}\n"
                ),
            )
            .unwrap();
        };

        write_config("");
        let err = crate::package::build::compile_package(&app).unwrap_err().to_string();
        assert!(err.contains("protocol `Billing` is unverified"), "{err}");

        write_config("accept_unverified = { Billing = [\"schema_agreement\"] }");
        let context = crate::package::build::compile_package(&app).expect("accepted");
        let merged = context
            .schema_contexts
            .iter()
            .find(|s| s.borrow().namespace == ["billing", "api"])
            .unwrap()
            .borrow()
            .frozen_schema
            .borrow()
            .clone()
            .unwrap();
        let params = merged
            .iter()
            .find_map(|u| match u {
                FrozenUnit::Protocol(unit_items::Protocol { parameters, .. }) => Some(parameters.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(unverified::frozen_set(&params), [Guarantee::SchemaAgreement]);
    }

    #[test]
    fn accept_unverified_is_parsed_and_checked() {
        let parse = |entry: &str| {
            let src = format!(
                "congregation app\nspecification_version = 1\ndependencies = {{\n    \
                 billing = {{\n        path = \"../billing\"\n        {entry}\n    }}\n}}\n"
            );
            let context = crate::package::config::ir::interpreter::ProjectInterpreter::from_config_source(&src)
                .unwrap();
            DependencyConfig::parse_dependencies(&context.config.assignments)
        };
        let deps = parse("accept_unverified = { Billing = [\"encoding_agreement\", \"schema_agreement\"] }")
            .unwrap();
        assert_eq!(
            deps["billing"].accept_unverified["Billing"],
            Acceptance::Set(vec![
                Guarantee::SchemaAgreement,
                Guarantee::EncodingAgreement
            ])
        );

        let err = parse("accept_unverified = { Billing = [\"schema\"] }").unwrap_err();
        assert!(err.contains("'schema' in accept_unverified.Billing isn't a guarantee"), "{err}");
    }

    /// `a`'s `Blob` holds a string without a maximum that only `a`'s own
    /// marked `Upload` reaches; `b` uses it in `Orders`.
    fn write_unbounded_chain(root: &Path, orders: &str) {
        let write = |dir: &str, config: &str, schema: &str| {
            std::fs::create_dir_all(root.join(dir).join("src")).unwrap();
            std::fs::write(root.join(dir).join("config.idp"), config).unwrap();
            std::fs::write(root.join(dir).join("src/api.ids"), schema).unwrap();
        };
        let allow = "settings = { annotations = { unverified = { allowed = true } } }\n";
        write(
            "a",
            &format!("congregation a\nspecification_version = 1\n{allow}"),
            "struct Blob {\n    data: string\n}\n\n\
             @unverified = \"the uploader streams whatever it's given\"\n\
             protocol Upload {\n    function put(b: Blob);\n}\n",
        );
        write(
            "b",
            &format!(
                "congregation b\nspecification_version = 1\n{allow}\
                 dependencies = {{\n    a = {{\n        path = \"../a\"\n        \
                 accept_unverified = {{ Upload = [\"bounded_size\"] }}\n    }}\n}}\n"
            ),
            &format!("use a::api::Blob\n\n{orders}protocol Orders {{\n    function send(b: Blob);\n}}\n"),
        );
    }

    #[test]
    fn a_dependency_type_without_a_maximum_is_unbounded_where_used() {
        let tmp = tempfile::tempdir().unwrap();
        write_unbounded_chain(tmp.path(), "");
        let err = crate::package::build::compile_package(&tmp.path().join("b")).unwrap_err().to_string();
        assert!(
            err.contains("protocol `Orders`, function `send`, argument `b`: `Blob` holds a value without a maximum"),
            "{err}"
        );
    }

    #[test]
    fn giving_up_bounded_size_for_a_dependency_type_is_for_consumers_to_accept() {
        let tmp = tempfile::tempdir().unwrap();
        write_unbounded_chain(tmp.path(), "@unverified = \"orders carry the upload\"\n");
        crate::package::build::compile_package(&tmp.path().join("b")).expect("b gives up bounded size");

        let cache = tmp.path().join("cache");
        let resolve = |dep: &DependencyConfig| resolve(dep, tmp.path(), &cache).map(|_| ());
        let err = resolve(&path_dep("b", "b", None)).unwrap_err().to_string();
        assert!(err.contains("protocol `Orders` is unverified, giving up bounded size"), "{err}");

        let mut accepting = path_dep("b", "b", None);
        accepting.accept_unverified.insert(
            "Orders".to_string(),
            Acceptance::Set(vec![Guarantee::BoundedSize]),
        );
        accepting.accept_unverified.insert(
            "Upload".to_string(),
            Acceptance::Set(vec![Guarantee::BoundedSize]),
        );
        resolve(&accepting).expect("accepted for exactly its set");
    }

    fn pinned(pins: &[(Guarantee, &[ChainPin])]) -> Acceptance {
        Acceptance::Pinned(
            pins.iter()
                .map(|(g, chains)| (*g, chains.iter().cloned().collect()))
                .collect(),
        )
    }

    fn token(text: &str) -> ChainPin {
        ChainPin::Cause(text.to_string())
    }

    fn hops(hops: &[&str]) -> ChainPin {
        ChainPin::Hops(hops.iter().map(|hop| hop.to_string()).collect())
    }

    #[test]
    fn a_pinned_acceptance_matches_the_chains_not_the_set() {
        let tmp = tempfile::tempdir().unwrap();
        write_unverified_package(&tmp.path().join("billing"));
        let cache = tmp.path().join("cache");
        let resolve = |dep: &DependencyConfig| resolve(dep, tmp.path(), &cache).map(|_| ());
        let accepting = |entry: Acceptance| {
            let mut dep = path_dep("billing", "billing", None);
            dep.accept_unverified.insert("Billing".to_string(), entry);
            dep
        };
        // `Billing` writes its own `@handshake = "none"`, which gives up both.
        let own = [token("@handshake = none")];
        resolve(&accepting(pinned(&[
            (Guarantee::SchemaAgreement, &own),
            (Guarantee::EncodingAgreement, &own),
        ])))
        .expect("every chain is pinned");

        // One guarantee pinned: the other has a cause that was not accepted.
        let err = resolve(&accepting(pinned(&[(Guarantee::SchemaAgreement, &own)])))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("`encoding_agreement` through a cause that was not accepted"),
            "{err}"
        );
        assert!(err.contains("NEW  \"@handshake = none\""), "{err}");
        assert!(
            err.contains("comline deps accept billing::Billing"),
            "{err}"
        );

        // Pinned to the package's setting, which isn't this protocol's cause.
        let package = [token("handshake = none")];
        let err = resolve(&accepting(pinned(&[
            (Guarantee::SchemaAgreement, &package),
            (Guarantee::EncodingAgreement, &package),
        ])))
        .unwrap_err()
        .to_string();
        assert!(err.contains("NEW  \"@handshake = none\""), "{err}");

        // A pin for a chain it no longer gives up is a warning, not a refusal.
        let extra = [
            token("@handshake = none"),
            hops(&["billing::api::Gone.field"]),
        ];
        resolve(&accepting(pinned(&[
            (Guarantee::SchemaAgreement, &extra),
            (Guarantee::EncodingAgreement, &own),
        ])))
        .expect("a stale pin is only a warning");
    }

    /// `a`'s `Blob` holds a string without a maximum, and `a`'s `Upload`
    /// reaches it; `b`'s `Orders` does too. `b` accepts `a`'s `Upload` for
    /// the chains in `b_pins` (a list of chains, written as in `config.idp`).
    fn write_pinned_chain(root: &Path, a_fields: &str, b_pins: &str) {
        let write = |dir: &str, config: &str, schema: &str| {
            std::fs::create_dir_all(root.join(dir).join("src")).unwrap();
            std::fs::write(root.join(dir).join("config.idp"), config).unwrap();
            std::fs::write(root.join(dir).join("src/api.ids"), schema).unwrap();
        };
        let allow = "settings = { annotations = { unverified = { allowed = true } } }\n";
        write(
            "a",
            &format!("congregation a\nspecification_version = 1\n{allow}"),
            &format!(
                "struct Blob {{\n{a_fields}}}\n\n\
                 @unverified = \"the uploader streams whatever it's given\"\n\
                 protocol Upload {{\n    function put(b: Blob);\n}}\n"
            ),
        );
        write(
            "b",
            &format!(
                "congregation b\nspecification_version = 1\n{allow}\
                 dependencies = {{\n    a = {{\n        path = \"../a\"\n        \
                 accept_unverified = {{ Upload = {{ bounded_size = [{b_pins}] }} }}\n    }}\n}}\n"
            ),
            "use a::api::Blob\n\n@unverified = \"orders carry the upload\"\n\
             protocol Orders {\n    function send(b: Blob);\n}\n",
        );
    }

    #[test]
    fn a_new_field_upstream_asks_again_at_each_package_that_pinned_the_chain() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cache = root.join("cache");
        let resolve_b = |entry: &[(&str, &[ChainPin])]| {
            let mut dep = path_dep("b", "b", None);
            for (protocol, chains) in entry {
                dep.accept_unverified.insert(
                    protocol.to_string(),
                    pinned(&[(Guarantee::BoundedSize, chains)]),
                );
            }
            resolve(&dep, root, &cache)
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        let data = [hops(&["a::api::Blob.data"])];
        let both = [hops(&["a::api::Blob.data"]), hops(&["a::api::Blob.extra"])];

        write_pinned_chain(root, "    data: string\n", "[a::api::Blob.data]");
        resolve_b(&[("Orders", &data), ("Upload", &data)])
            .expect("b and the consumer pinned the one chain");

        // `a` gives up the same guarantee through one more field. Its own
        // package is content (the protocol's marker covers it), and the set a
        // consumer would have accepted is the same: only the pin sees it.
        write_pinned_chain(
            root,
            "    data: string\n    extra: string\n",
            "[a::api::Blob.data]",
        );
        let err = resolve_b(&[("Orders", &data), ("Upload", &data)]).unwrap_err();
        assert!(
            err.contains("protocol `Upload` of `a` now gives up bounded_size"),
            "{err}"
        );
        assert!(err.contains("NEW  a::api::Blob.extra"), "{err}");
        assert!(err.contains("has no maximum, in `a`"), "{err}");

        // `b` accepts the new chain; its own consumer still hasn't.
        write_pinned_chain(
            root,
            "    data: string\n    extra: string\n",
            "[a::api::Blob.data], [a::api::Blob.extra]",
        );
        let err = resolve_b(&[("Orders", &data), ("Upload", &data)]).unwrap_err();
        assert!(
            err.contains("protocol `Orders` of `b` now gives up bounded_size"),
            "{err}"
        );
        assert!(err.contains("NEW  a::api::Blob.extra"), "{err}");
        assert!(!err.contains("NEW  a::api::Blob.data"), "{err}");

        resolve_b(&[("Orders", &both), ("Upload", &both)]).expect("every chain pinned again");
    }

    fn write_minimal_package(dir: &Path, congregation_name: &str) {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("config.idp"),
            format!("congregation {congregation_name}\nspecification_version = 1\n"),
        )
        .unwrap();
        std::fs::write(dir.join("src/api.ids"), "struct Thing {\n    id: u64\n}\n").unwrap();
    }

    fn path_dep(name: &str, path: &str, hash: Option<&str>) -> DependencyConfig {
        DependencyConfig {
            name: name.to_string(),
            accept_unverified: Default::default(),
            source: DependencySource::Path {
                path: PathBuf::from(path),
                hash: hash.map(str::to_string),
            },
        }
    }

    /// A local git repo with one commit containing a minimal package —
    /// returns (repo path, commit sha). No network access needed; `git`
    /// happily takes a plain filesystem path as a remote.
    fn local_git_fixture() -> (tempfile::TempDir, String) {
        let tmp = tempfile::tempdir().unwrap();
        write_minimal_package(tmp.path(), "shared_types");
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(tmp.path())
                .output()
                .expect("git must be on PATH to run this test");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init", "--quiet"]);
        git(&["config", "user.email", "test@example.test"]);
        git(&["config", "user.name", "Test"]);
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "initial"]);
        let sha = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let sha = String::from_utf8(sha.stdout).unwrap().trim().to_string();
        (tmp, sha)
    }

    #[test]
    fn resolves_a_git_dependency_from_a_local_remote() {
        let (repo, sha) = local_git_fixture();
        let consumer = tempfile::tempdir().unwrap();

        let dep = DependencyConfig {
            name: "shared_types".to_string(),
            accept_unverified: Default::default(),
            source: DependencySource::Git {
                version: "1.0.0".to_string(),
                uri: repo.path().to_string_lossy().to_string(),
                commit: sha,
                hash: None,
            },
        };

        let resolved = resolve(
            &dep,
            consumer.path(),
            &consumer.path().join(".comline/deps-cache"),
        )
        .expect("resolves a pinned commit from a local remote");
        assert_eq!(resolved.context.schema_contexts.len(), 1);
        assert_eq!(
            Some(resolved.resolved_path),
            dep.package_dir(consumer.path()),
            "fetched exactly where `package_dir` says, so an editor finds it there"
        );
    }

    fn git_dep(repo: &Path, sha: &str) -> DependencyConfig {
        DependencyConfig {
            name: "shared_types".to_string(),
            accept_unverified: Default::default(),
            source: DependencySource::Git {
                version: "1.0.0".to_string(),
                uri: repo.to_string_lossy().to_string(),
                commit: sha.to_string(),
                hash: None,
            },
        }
    }

    /// A fetch that fails partway (remote unreachable, flaky network) must
    /// not leave a checkout the next attempt mistakes for a finished one.
    #[test]
    fn a_failed_fetch_is_retried_instead_of_reusing_a_half_made_checkout() {
        let (repo, sha) = local_git_fixture();
        let consumer = tempfile::tempdir().unwrap();
        let cache = consumer.path().join(".comline/deps-cache");
        let dep = git_dep(repo.path(), &sha);

        // Take the remote away: `git init` and `remote add` succeed, the fetch fails.
        let away = repo.path().with_extension("away");
        std::fs::rename(repo.path(), &away).unwrap();
        let Err(error) = resolve(&dep, consumer.path(), &cache) else { panic!("the remote is gone") };
        assert!(error.to_string().contains("git fetch"), "names the failing git step: {error}");

        // Bring it back: the same pin now resolves, with nothing left over.
        std::fs::rename(&away, repo.path()).unwrap();
        resolve(&dep, consumer.path(), &cache).expect("the retry fetches again");
        let leftovers: Vec<_> = std::fs::read_dir(&cache)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(leftovers.len(), 1, "only the finished checkout remains: {leftovers:?}");
    }

    /// Checkouts an older version left half-made are repaired, not trusted.
    #[test]
    fn a_checkout_that_never_reached_the_commit_is_fetched_again() {
        let (repo, sha) = local_git_fixture();
        let consumer = tempfile::tempdir().unwrap();
        let cache = consumer.path().join(".comline/deps-cache");
        let dep = git_dep(repo.path(), &sha);

        let checkout = git_checkout_dir(&cache, &repo.path().to_string_lossy(), &sha);
        std::fs::create_dir_all(&checkout).unwrap();
        run_git(&checkout, &["init", "--quiet"]).unwrap();
        run_git(&checkout, &["remote", "add", "origin", &repo.path().to_string_lossy()]).unwrap();

        let resolved = resolve(&dep, consumer.path(), &cache).expect("repairs the half-made checkout");
        assert_eq!(resolved.context.schema_contexts.len(), 1);
    }

    #[test]
    fn without_fetching_an_unfetched_git_dependency_is_an_error_not_a_fetch() {
        let (repo, sha) = local_git_fixture();
        let consumer = tempfile::tempdir().unwrap();
        let cache = consumer.path().join(".comline/deps-cache");
        let dep = git_dep(repo.path(), &sha);

        let Err(error) = without_fetching(|| resolve(&dep, consumer.path(), &cache)) else {
            panic!("nothing is fetched yet")
        };
        assert!(error.to_string().contains("isn't fetched yet"), "{error}");
        assert!(!cache.exists(), "nothing written to the cache");
        assert!(FETCHING.get(), "fetching is allowed again afterwards");

        // Fetched once, normally: from then on it resolves without fetching.
        resolve(&dep, consumer.path(), &cache).unwrap();
        let resolved = without_fetching(|| resolve(&dep, consumer.path(), &cache)).unwrap();
        assert_eq!(resolved.context.schema_contexts.len(), 1);
    }

    #[test]
    fn without_fetching_a_half_made_checkout_is_left_alone() {
        let (repo, sha) = local_git_fixture();
        let consumer = tempfile::tempdir().unwrap();
        let cache = consumer.path().join(".comline/deps-cache");
        let dep = git_dep(repo.path(), &sha);

        let checkout = git_checkout_dir(&cache, &repo.path().to_string_lossy(), &sha);
        std::fs::create_dir_all(&checkout).unwrap();
        run_git(&checkout, &["init", "--quiet"]).unwrap();

        let Err(error) = without_fetching(|| resolve(&dep, consumer.path(), &cache)) else {
            panic!("the checkout never reached the commit")
        };
        assert!(error.to_string().contains("isn't fetched correctly"), "{error}");
        assert!(checkout.join(".git").exists(), "the checkout is left for `comline check` to repair");
    }

    /// What the editor needs: a dependency whose schemas import its own
    /// dependency compiles on its own, as long as everything is on disk.
    #[test]
    fn without_fetching_a_dependencys_own_path_dependencies_still_resolve() {
        let tmp = tempfile::tempdir().unwrap();
        write_minimal_package(&tmp.path().join("base"), "base");
        let middle = tmp.path().join("middle");
        std::fs::create_dir_all(middle.join("src")).unwrap();
        std::fs::write(
            middle.join("config.idp"),
            "congregation middle\nspecification_version = 1\n\n\
             dependencies = {\n    base = {\n        path = \"../base\"\n    }\n}\n",
        )
        .unwrap();
        std::fs::write(
            middle.join("src/wrapper.ids"),
            "use base::api::Thing\n\nstruct Wrapper {\n    thing: Thing\n}\n",
        )
        .unwrap();

        let context = crate::package::build::compile_package_without_fetching(&middle).unwrap();
        assert_eq!(context.schema_contexts.len(), 2);
    }

    #[test]
    fn a_wrong_commit_reports_the_git_error_every_time() {
        let (repo, _) = local_git_fixture();
        let consumer = tempfile::tempdir().unwrap();
        let cache = consumer.path().join(".comline/deps-cache");
        let dep = git_dep(repo.path(), &"0".repeat(40));

        for _ in 0..2 {
            let Err(error) = resolve(&dep, consumer.path(), &cache) else { panic!("no such commit") };
            assert!(error.to_string().contains("git "), "a git error, not a compile error: {error}");
        }
    }

    #[test]
    fn resolves_a_path_dependency() {
        let tmp = tempfile::tempdir().unwrap();
        let dep_dir = tmp.path().join("shared-types");
        write_minimal_package(&dep_dir, "shared_types");

        let dep = path_dep("shared_types", "shared-types", None);

        let resolved = resolve(&dep, tmp.path(), &tmp.path().join(".comline/deps-cache"))
            .expect("resolves cleanly");
        assert_eq!(resolved.name, "shared_types");
        assert_eq!(resolved.context.schema_contexts.len(), 1);
        assert_eq!(resolved.version, "0.0.0-unbuilt");
    }

    #[test]
    fn a_correct_declared_hash_is_accepted() {
        let tmp = tempfile::tempdir().unwrap();
        let dep_dir = tmp.path().join("shared-types");
        write_minimal_package(&dep_dir, "shared_types");

        // Resolve once, hash-free, to learn the real content hash — mirrors
        // how an author would pin it the first time.
        let unpinned = path_dep("shared_types", "shared-types", None);
        let first = resolve(
            &unpinned,
            tmp.path(),
            &tmp.path().join(".comline/deps-cache"),
        )
        .expect("resolves cleanly");
        let pin = format!("blake3:{}", first.content_hash.to_hex());

        let pinned = path_dep("shared_types", "shared-types", Some(&pin));
        let second = resolve(&pinned, tmp.path(), &tmp.path().join(".comline/deps-cache"))
            .expect("the just-computed pin must verify against itself");
        assert_eq!(second.content_hash.to_hex(), first.content_hash.to_hex());
    }

    #[test]
    fn a_wrong_declared_hash_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let dep_dir = tmp.path().join("shared-types");
        write_minimal_package(&dep_dir, "shared_types");

        let dep = path_dep(
            "shared_types",
            "shared-types",
            Some("blake3:0000000000000000000000000000000000000000000000000000000000000000"),
        );

        let err = match resolve(&dep, tmp.path(), &tmp.path().join(".comline/deps-cache")) {
            Err(e) => e,
            Ok(_) => panic!("a wrong pin must fail the build, not silently pass"),
        };
        assert!(err.to_string().contains("hash mismatch"), "got: {err}");
    }

    /// The hole core#252 closed: what the pin used to hash (the schemas)
    /// doesn't move when the config does, and what it hashes now does.
    #[test]
    fn config_moves_the_content_hash_though_it_left_the_schemas_alone() {
        let profile = r#"{ "name": "com.acme.lines@1", "kind": "framing", "facts": {
            "calls": { "value": "by_name", "proven_by": [] },
            "directions": { "value": "both", "proven_by": [] },
            "errors": { "value": "by_name", "proven_by": [] },
            "payload": { "value": "opaque", "proven_by": [] },
            "protocol": { "value": "named", "proven_by": [] }
        } }"#;
        let hashes = |wire: &str, unverified: &str, vectors: bool| {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::create_dir_all(dir.join("profiles")).unwrap();
            std::fs::write(
                dir.join("config.idp"),
                format!(
                    "congregation acme\nspecification_version = 1\n\
                     settings = {{ annotations = {{ framing = {{ allowed = true }} unverified = {{ allowed = true }} }} }}\n\
                     encodings = {{ \"com.acme.lines@1\" = {{ kind = \"framing\" profile = \"profiles/lines.json\" }} }}\n\
                     wire = {{ format = \"{wire}\" }}\n{unverified}"
                ),
            )
            .unwrap();
            std::fs::write(dir.join("src/api.ids"), "struct Thing {\n    id: u64\n}\n").unwrap();
            std::fs::write(dir.join("profiles/lines.json"), profile).unwrap();
            if vectors {
                std::fs::write(dir.join("profiles/lines.vectors.json"), "[]").unwrap();
            }
            let context = crate::package::build::compile_package(dir).unwrap();
            (
                hash_frozen_content_v1(&context).unwrap().to_hex(),
                hash_frozen_content(&context).unwrap().to_hex(),
            )
        };

        let base = hashes("json@1", "", false);
        for (what, changed) in [
            ("wire.format", hashes("msgpack@1", "", false)),
            ("unverified", hashes("json@1", "unverified = \"a reason\"\n", false)),
            ("vectors", hashes("json@1", "", true)),
        ] {
            assert_eq!(changed.0, base.0, "{what}: the schemas didn't change");
            assert_ne!(changed.1, base.1, "{what}: the content hash has to");
        }
        assert_ne!(base.0, base.1, "the schemes can't produce the same hash");
    }

    #[test]
    fn registry_sources_are_rejected_with_a_clear_error() {
        let dep = DependencyConfig {
            name: "std".to_string(),
            accept_unverified: Default::default(),
            source: DependencySource::Registry {
                version: "1.0.0".to_string(),
                uri: "comline://registry.comline.io/std".to_string(),
                hash: None,
                signature: None,
            },
        };
        let tmp = tempfile::tempdir().unwrap();
        let err = match resolve(&dep, tmp.path(), &tmp.path().join(".comline/deps-cache")) {
            Err(e) => e,
            Ok(_) => panic!("registry sources aren't supported yet"),
        };
        assert!(err
            .to_string()
            .contains("registry dependencies aren't supported yet"));
    }
}
