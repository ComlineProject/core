// Dependency resolution — feature = "deps".
//
// Turns a declared `DependencyConfig` into an actually-compiled dependency:
// fetch it (a local path is already "fetched"; a git source is checked out at
// its pinned commit into the shared cache, by shelling out to `git` — see
// `deps::git`), compile it the same way any Comline package compiles, and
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
use crate::package::config::idl::PACKAGE_CONFIG_FILENAME;
use crate::package::config::dependency::{folded, DependencyConfig, DependencySource};
use crate::package::config::ir::context::{DependencyPackage, ProjectContext};
use crate::schema::ir::context::SchemaContext;
use crate::schema::ir::frozen::unit::FrozenUnit;

// External Uses
use eyre::{bail, eyre, Result};

mod git;
mod inline;
pub use git::MANIFEST as GIT_CHECKOUT_MANIFEST;

/// A dependency, fetched and compiled.
pub struct ResolvedDependency {
    pub name: String,
    /// Where it ended up on disk — a `Path` dependency's target directory, or
    /// a `Git` dependency's cache checkout.
    pub resolved_path: PathBuf,
    /// Its source as declared, for messages: a path as written, or
    /// `<uri> at <commit>`.
    pub source: String,
    /// The compiled dependency — its own schemas, ready to be merged into
    /// the consuming project's or vendored into its CAS tree.
    pub context: ProjectContext,
    /// blake3 hash over the dependency's frozen schema content (all schema
    /// contexts, in order) and its frozen config (`wire`, declared wire entries,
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
/// directory (a `Path` dependency resolves relative to it). `Git` sources are
/// fetched into the shared cache (`config::dependency::cache_root`; a test
/// picks its own with `with_cache_root`).
pub fn resolve(dep: &DependencyConfig, project_root: &Path) -> Result<ResolvedDependency> {
    resolve_with(dep, project_root, &mut HashSet::new())
}

/// The checkout of `uri` at `commit` in the shared cache, fetched first if
/// it isn't there yet (inside [`without_fetching`], an error instead): for a
/// package named by its git source alone, as a consumer's `comline.toml` can
/// (cli#205), with no dependency entry to resolve.
pub fn git_checkout(uri: &str, commit: &str) -> Result<PathBuf> {
    git::resolve(uri, commit)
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
    in_progress: &mut HashSet<PathBuf>,
) -> Result<ResolvedDependency> {
    let resolved_path = match &dep.source {
        DependencySource::Path { path, .. } => folded(&project_root.join(path)),
        DependencySource::Git { uri, commit, .. } => git::resolve(uri, commit)?,
        DependencySource::Registry { .. } => bail!(
            "dependency '{}': registry dependencies aren't supported yet — \
             no registry server exists to resolve against",
            dep.name
        ),
    };

    if !resolved_path.is_dir() {
        bail!(
            "dependency `{}`: there's no directory at `{}`\n{}",
            dep.name,
            shown(&resolved_path).display(),
            declared_at(dep, project_root)
        );
    }
    if !resolved_path.join(PACKAGE_CONFIG_FILENAME).is_file() {
        bail!(
            "dependency `{}`: `{}` isn't a Comline package, it has no `{PACKAGE_CONFIG_FILENAME}`\n{}",
            dep.name,
            shown(&resolved_path).display(),
            declared_at(dep, project_root)
        );
    }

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
            "dependency `{}`, at `{}`, doesn't compile:\n\n{e}",
            dep.name,
            shown(&resolved_path).display()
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

    let source = match &dep.source {
        DependencySource::Path { path, .. } => path.display().to_string(),
        DependencySource::Git { uri, commit, .. } => format!("{uri} at {commit}"),
        DependencySource::Registry { uri, version, .. } => format!("{uri} {version}"),
    };
    Ok(ResolvedDependency {
        name: dep.name.clone(),
        resolved_path,
        source,
        context,
        content_hash,
        version,
    })
}

/// The line of a message saying where `dep` is declared: what its source
/// says, in the `config.idp` it's written in.
fn declared_at(dep: &DependencyConfig, project_root: &Path) -> String {
    let source = match &dep.source {
        DependencySource::Path { path, .. } => format!("path = \"{}\"", path.display()),
        DependencySource::Git { uri, commit, .. } => format!("uri = \"{uri}\" commit = \"{commit}\""),
        DependencySource::Registry { uri, version, .. } => format!("uri = \"{uri}\" version = \"{version}\""),
    };
    format!(
        "declared as `{source}` in `{}`",
        shown(&project_root.join(PACKAGE_CONFIG_FILENAME)).display()
    )
}

/// `path` as a message shows it: [`folded`], its longest part that exists
/// canonical, without Windows' `\\?\`.
fn shown(path: &Path) -> PathBuf {
    let path = folded(path);
    let mut existing = path.as_path();
    let mut rest = Vec::new();
    let canonical = loop {
        if let Ok(canonical) = existing.canonicalize() {
            break canonical;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                existing = parent;
            }
            _ => return path.clone(),
        }
    };
    let canonical = match canonical.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(plain) if !plain.starts_with("UNC\\") => PathBuf::from(plain),
        _ => canonical,
    };
    rest.iter().rev().fold(canonical, |path, part| path.join(part))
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

    let mut names: Vec<&String> = deps.keys().collect();
    names.sort();

    names
        .into_iter()
        .map(|name| resolve_with(&deps[name], project_root, in_progress))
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
    /// Every package in the graph (see `ProjectContext::dependency_packages`).
    pub packages: Vec<DependencyPackage>,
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
///
/// The packages its dependencies depend on come too (core#345), each once,
/// as a module of its own (see `deps::inline`): under the name the consumer
/// declares it by, else the first name it's declared by in the graph. The
/// consumer's own schemas can't `use` one it doesn't declare
/// (`compiler::import_resolver::check_imports`).
pub(crate) fn resolve_dependency_schemas(
    context: &ProjectContext,
    project_root: &Path,
    in_progress: &mut HashSet<PathBuf>,
) -> Result<DependencySchemas> {
    use crate::schema::ir::provenance::Provenance;
    use std::collections::{BTreeMap, BTreeSet};

    let resolved_all = resolve_all(context, project_root, in_progress)?;
    let mut found =
        DependencySchemas { schemas: Vec::new(), sources: Vec::new(), configs: Vec::new(), packages: Vec::new() };
    for resolved in &resolved_all {
        found.packages.push(DependencyPackage {
            chain: vec![resolved.name.clone()],
            dir: canonical(&resolved.resolved_path),
            content: resolved.content_hash.to_hex(),
            source: resolved.source.clone(),
        });
        found.packages.extend(resolved.context.dependency_packages.iter().map(|package| DependencyPackage {
            chain: std::iter::once(resolved.name.clone()).chain(package.chain.iter().cloned()).collect(),
            ..package.clone()
        }));
    }
    one_package_per_name(&found.packages)?;

    // The module each package (by its content, as #296 tells them apart) is
    // here: the name this package declares it by, else the first name it's
    // declared by in the graph.
    let mut module_of: BTreeMap<String, String> = BTreeMap::new();
    for resolved in &resolved_all {
        module_of.entry(resolved.content_hash.to_hex()).or_insert_with(|| resolved.name.clone());
    }
    for package in &found.packages {
        module_of.entry(package.content.clone()).or_insert_with(|| package.name().to_string());
    }
    // The packages whose schemas are already here: the direct dependencies,
    // which bring their own.
    let mut brought: BTreeSet<String> = resolved_all.iter().map(|resolved| resolved.content_hash.to_hex()).collect();

    for resolved in &resolved_all {
        // Its names for the packages it depends on, and how they're renamed
        // where this package calls them something else.
        let contents: BTreeMap<&str, &String> =
            resolved.context.dependency_packages.iter().map(|package| (package.name(), &package.content)).collect();
        let module = |name: &str| {
            contents.get(name).map(|content| module_of[*content].clone()).unwrap_or_else(|| name.to_string())
        };
        let renames: BTreeMap<String, String> = contents
            .keys()
            .filter_map(|name| Some((name.to_string(), module(name))).filter(|(from, to)| from != to))
            .collect();

        if !found.configs.iter().any(|(name, _)| *name == resolved.name) {
            found.configs.push((resolved.name.clone(), resolved.context.config_frozen.clone().unwrap_or_default()));
        }
        for (name, config) in &resolved.context.dependency_configs {
            let name = module(name);
            if !found.configs.iter().any(|(seen, _)| *seen == name) {
                found.configs.push((name, config.clone()));
            }
        }

        // Its own schemas.
        let own_schemas = crate::package::build::glob_schema_sources(&resolved.resolved_path)?;
        let own: BTreeSet<String> = own_schemas.iter().filter_map(|(namespace, _)| namespace.first().cloned()).collect();
        for (namespace, source) in own_schemas {
            let compiled = resolved
                .context
                .schema_contexts
                .iter()
                .find(|schema| schema.borrow().namespace == namespace)
                .ok_or_else(|| eyre!("dependency '{}': schema '{}' wasn't compiled", resolved.name, namespace.join("::")))?;
            let mut prefixed = vec![resolved.name.clone()];
            prefixed.extend(namespace);
            let schema = rehome(&compiled.borrow(), &prefixed, &resolved.name, &own, &renames)?;
            found.schemas.push(schema);
            found.sources.push((prefixed, source));
        }

        // The packages it depends on, as its compile brought them in, each
        // the first time one reaches it.
        let mut bringing = BTreeSet::new();
        for compiled in &resolved.context.schema_contexts {
            let compiled = compiled.borrow();
            let Provenance::Dependency(name) = &compiled.provenance else { continue };
            let Some(content) = contents.get(name.as_str()) else { continue };
            if brought.contains(*content) && !bringing.contains(*content) {
                continue;
            }
            bringing.insert((*content).clone());
            let module = module_of[*content].clone();
            let theirs: BTreeSet<String> = resolved
                .context
                .schema_contexts
                .iter()
                .filter_map(|schema| {
                    let schema = schema.borrow();
                    (schema.provenance == compiled.provenance).then(|| schema.namespace.get(1).cloned()).flatten()
                })
                .collect();
            let mut namespace = vec![module.clone()];
            namespace.extend(compiled.namespace.iter().skip(1).cloned());
            let schema = rehome(&compiled, &namespace, &module, &theirs, &renames)?;
            if let Some(file) = schema.codemap.files().first() {
                found.sources.push((namespace, file.contents().to_string()));
            }
            found.schemas.push(schema);
        }
        brought.extend(bringing);
    }
    Ok(found)
}

/// `compiled`, a schema of package `package` (as this package names it),
/// moved to `namespace`, with the paths that name other packages renamed by
/// `renames` (`own`: the first segments of the package's own namespaces).
fn rehome(
    compiled: &SchemaContext,
    namespace: &[String],
    package: &str,
    own: &std::collections::BTreeSet<String>,
    renames: &std::collections::BTreeMap<String, String>,
) -> Result<SchemaContext> {
    let mut schema = compiled.clone();
    let joined = namespace.join("::");
    if let Some(units) = schema.frozen_schema.get_mut() {
        for unit in units.iter_mut() {
            if let FrozenUnit::Namespace(name) = unit {
                *name = joined.clone();
            }
        }
        inline::rename_packages(units, package, own, renames)?;
    }
    // Its warnings are its authors' to act on.
    schema.warnings.get_mut().clear();
    schema.namespace = namespace.to_vec();
    schema.provenance = crate::schema::ir::provenance::Provenance::Dependency(package.to_string());
    Ok(schema)
}

/// One name stands for one package anywhere in a dependency graph
/// (core#296): a schema's `base::x::T` is resolved by name, so two
/// different packages called `base` would be read as one. Refused, naming
/// the chain to each. Packages are told apart by their content hash: the same
/// package reached by several chains, under several names, or from two
/// directories with the same content (a vendored copy) is fine.
fn one_package_per_name(packages: &[DependencyPackage]) -> Result<()> {
    let mut first: std::collections::BTreeMap<&str, &DependencyPackage> = Default::default();
    let mut problems = Vec::new();
    for package in packages {
        match first.get(package.name()) {
            None => {
                first.insert(package.name(), package);
            }
            Some(seen) if seen.content != package.content && !problems.iter().any(|(name, _)| *name == package.name()) => {
                problems.push((package.name(), format!(
                    "two different packages are named `{}` in the dependency graph:\n  \
                     {} ({})\n  {} ({})",
                    package.name(),
                    seen.chain.join(" → "),
                    seen.source,
                    package.chain.join(" → "),
                    package.source,
                )));
            }
            Some(_) => {}
        }
    }
    if problems.is_empty() {
        return Ok(());
    }
    let mut message = problems.into_iter().map(|(_, problem)| problem).collect::<Vec<_>>().join("\n");
    message.push_str(
        "\n  help: a name stands for one package across the graph, since schemas refer to each other's \
         types by it. Point both at the same package, or rename one of the dependencies where it's declared",
    );
    Err(eyre!(message))
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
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
///   schemas: `wire`, the declared wire entries (each with its `profile_hash`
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

/// What a pin was made of before declared wire entries froze their profile's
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

/// Whether a declared wire entry's `facts` reach a hash.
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
            (Facts::Cleared, Config::WireDeclaration { .. }) => {
                let mut unit = unit.clone();
                if let Config::WireDeclaration { facts, .. } = &mut unit {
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
        | Config::WireDeclaration { .. }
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
/// - made before declared wire entries' `facts` were frozen (row 3.24): only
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
             facts its declared wire entries' profiles state, which the old ones left unchecked; \
             its schemas and the rest of its config are the ones that were pinned. Review its \
             declared wire_entries, then re-pin: in the `{name}` entry of your config.idp, set \
             hash = \"{computed}\""
        )
    } else if made_with(hash_frozen_content_v2(context)) {
        format!(
            "dependency '{name}': this pin was made by an older comline, whose pins changed with \
             how the dependency's schemas are laid out (line endings, blank lines, comments), and \
             which left the facts its declared wire entries' profiles state unchecked; its schemas \
             and the rest of its config are the ones that were pinned. Review its declared \
             wire_entries, then re-pin: in the `{name}` entry of your config.idp, set \
             hash = \"{computed}\""
        )
    } else if made_with(hash_frozen_content_v1(context)) {
        format!(
            "dependency '{name}': this pin was made by an older comline. Pins now also cover the \
             dependency's config (its `wire`, declared wire_entries, `unverified` and `settings`), \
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::config::dependency::{git_checkout_dir, with_cache_root, Acceptance, ChainPin, OLD_DEPS_CACHE_DIR};

    /// [`super::resolve`], fetching git dependencies into `cache`.
    fn resolve(dep: &DependencyConfig, project_root: &Path, cache: &Path) -> Result<ResolvedDependency> {
        with_cache_root(cache, || super::resolve(dep, project_root))
    }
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

    /// A path dependency that's missing, or isn't a package, says which of
    /// the two, at its path with the `..`s resolved, and where it's declared.
    #[test]
    fn a_path_dependency_missing_or_not_a_package_says_which_and_where() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("nested/app");
        std::fs::create_dir_all(app.join("src")).unwrap();
        std::fs::write(
            app.join("config.idp"),
            "congregation app\nspecification_version = 1\n\
             dependencies = {\n    shapes = { path = \"../../thing/../shapes\" }\n}\n",
        )
        .unwrap();
        std::fs::write(app.join("src/api.ids"), "struct Thing {\n    id: u64\n}\n").unwrap();
        let shapes = shown(tmp.path()).join("shapes");
        assert!(!shapes.to_string_lossy().contains(r"\\?\"), "{}", shapes.display());
        assert_eq!(shown(&app.join("../../thing/../shapes")), shapes);
        let declared = format!(
            "declared as `path = \"../../thing/../shapes\"` in `{}`",
            shown(tmp.path()).join("nested").join("app").join("config.idp").display()
        );

        let err = crate::package::build::compile_package(&app).unwrap_err().to_string();
        assert_eq!(
            err,
            format!("dependency `shapes`: there's no directory at `{}`\n{declared}", shapes.display())
        );

        std::fs::create_dir_all(&shapes).unwrap();
        let err = crate::package::build::compile_package(&app).unwrap_err().to_string();
        assert_eq!(
            err,
            format!(
                "dependency `shapes`: `{}` isn't a Comline package, it has no `config.idp`\n{declared}",
                shapes.display()
            )
        );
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
                 wire_agreement = [[\"@handshake = none\"]]\n            }\n        }"
            ),
            "{err}"
        );

        // Accepted for less than it now gives up: stopped again.
        let stale = resolve(&accepting(&[Guarantee::SchemaAgreement])).unwrap_err().to_string();
        assert!(stale.contains("it was accepted for schema agreement"), "{stale}");

        resolve(&accepting(&[Guarantee::SchemaAgreement, Guarantee::WireAgreement]))
            .expect("accepted for its whole set");
    }

    #[test]
    fn the_acceptance_shows_the_reasons_the_package_gave() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("billing");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("config.idp"),
            "congregation billing\nspecification_version = 1\nwire = { handshake = \"none\" }\n\
             unverified = {\n    schema_agreement = \"the gateway pins schemas by contract\"\n    \
             wire_agreement = \"the gateway only speaks one wire entry\"\n}\n\
             settings = { annotations = { unverified = { allowed = true } } }\n",
        )
        .unwrap();
        // No marker of its own: the package says why.
        std::fs::write(dir.join("src/api.ids"), "protocol Billing {\n    function charge();\n}\n").unwrap();
        let cache = tmp.path().join("cache");

        let err = resolve(&path_dep("billing", "billing", None), tmp.path(), &cache).map(|_| ()).unwrap_err().to_string();
        assert!(err.contains("protocol `Billing` is unverified, giving up schema agreement and wire agreement"), "{err}");
        assert!(
            err.contains(
                "schema agreement \"the gateway pins schemas by contract\", \
                 wire agreement \"the gateway only speaks one wire entry\""
            ),
            "{err}"
        );
        resolve(&accepting(&[Guarantee::SchemaAgreement, Guarantee::WireAgreement]), tmp.path(), &cache)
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
            "congregation billing\nspecification_version = 1\nwire = { handshake = \"none\" }\n\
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
            "accept_unverified = { Billing = [\"schema_agreement\", \"wire_agreement\"] }",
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
        // wire agreement only, and uses it by default.
        let tmp = tempfile::tempdir().unwrap();
        let billing = tmp.path().join("billing");
        std::fs::create_dir_all(billing.join("src")).unwrap();
        std::fs::create_dir_all(billing.join("profiles")).unwrap();
        std::fs::write(
            billing.join("config.idp"),
            "congregation billing\nspecification_version = 1\n\
             wire = { declares = {\n    \"com.acme.hello@1\" = { kind = \"handshake\" profile = \"profiles/hello.json\" }\n} handshake = \"com.acme.hello@1\" }\n\
             settings = { annotations = { unverified = { allowed = true } } }\n",
        )
        .unwrap();
        std::fs::write(
            billing.join("profiles/hello.json"),
            r#"{ "name": "com.acme.hello@1", "kind": "handshake",
                 "facts": { "wire_agreement": { "value": true, "proven_by": ["hello/agree"] } } }"#,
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
        let deps = parse("accept_unverified = { Billing = [\"wire_agreement\", \"schema_agreement\"] }")
            .unwrap();
        assert_eq!(
            deps["billing"].accept_unverified["Billing"],
            Acceptance::Set(vec![
                Guarantee::SchemaAgreement,
                Guarantee::WireAgreement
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
            (Guarantee::WireAgreement, &own),
        ])))
        .expect("every chain is pinned");

        // One guarantee pinned: the other has a cause that was not accepted.
        let err = resolve(&accepting(pinned(&[(Guarantee::SchemaAgreement, &own)])))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("`wire_agreement` through a cause that was not accepted"),
            "{err}"
        );
        assert!(err.contains("NEW  \"@handshake = none\""), "{err}");
        assert!(
            err.contains("comline deps accept billing::Billing"),
            "{err}"
        );

        // Pinned to the package's setting, which isn't this protocol's cause.
        let package = [token("wire.handshake = none")];
        let err = resolve(&accepting(pinned(&[
            (Guarantee::SchemaAgreement, &package),
            (Guarantee::WireAgreement, &package),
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
            (Guarantee::WireAgreement, &own),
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

        let cache = consumer.path().join("cache");
        let resolved = resolve(&dep, consumer.path(), &cache).expect("resolves a pinned commit from a local remote");
        assert_eq!(resolved.context.schema_contexts.len(), 1);
        assert_eq!(
            Some(resolved.resolved_path.clone()),
            with_cache_root(&cache, || dep.package_dir(consumer.path())),
            "fetched exactly where `package_dir` says, so an editor finds it there"
        );
        assert!(!resolved.resolved_path.join(".git").exists(), "a checkout has no `.git` of its own");
        assert!(!consumer.path().join(OLD_DEPS_CACHE_DIR).exists(), "nothing in the consumer's own tree");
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

    /// A checkout without its manifest (made by hand, or left by something
    /// else) is checked out again, not trusted.
    #[test]
    fn a_checkout_without_its_manifest_is_checked_out_again() {
        let (repo, sha) = local_git_fixture();
        let consumer = tempfile::tempdir().unwrap();
        let cache = consumer.path().join("cache");
        let dep = git_dep(repo.path(), &sha);

        let checkout = git_checkout_dir(&cache, &repo.path().to_string_lossy(), &sha);
        std::fs::create_dir_all(checkout.join("src")).unwrap();
        std::fs::write(checkout.join("src/planted.ids"), "struct Planted {\n    id: u64\n}\n").unwrap();

        let resolved = resolve(&dep, consumer.path(), &cache).expect("repairs the half-made checkout");
        assert_eq!(resolved.context.schema_contexts.len(), 1);
        assert!(!checkout.join("src/planted.ids").exists());
        assert!(checkout.join(GIT_CHECKOUT_MANIFEST).exists());
    }

    #[test]
    fn without_fetching_an_unfetched_git_dependency_is_an_error_not_a_fetch() {
        let (repo, sha) = local_git_fixture();
        let consumer = tempfile::tempdir().unwrap();
        let cache = consumer.path().join("cache");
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
        let cache = consumer.path().join("cache");
        let dep = git_dep(repo.path(), &sha);

        let checkout = git_checkout_dir(&cache, &repo.path().to_string_lossy(), &sha);
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::write(checkout.join("config.idp"), "").unwrap();

        let Err(error) = without_fetching(|| resolve(&dep, consumer.path(), &cache)) else {
            panic!("the checkout has no manifest")
        };
        assert!(error.to_string().contains("isn't fetched correctly"), "{error}");
        assert!(checkout.join("config.idp").exists(), "the checkout is left for `comline check` to repair");
    }

    /// A package at `dir` declaring `dependencies` (`name = path` pairs).
    fn package_depending_on(dir: &Path, name: &str, dependencies: &[(&str, &str)]) {
        write_minimal_package(dir, name);
        let entries: String = dependencies
            .iter()
            .map(|(alias, path)| format!("    {alias} = {{\n        path = \"{path}\"\n    }}\n"))
            .collect();
        std::fs::write(
            dir.join("config.idp"),
            format!("congregation {name}\nspecification_version = 1\n\ndependencies = {{\n{entries}}}\n"),
        )
        .unwrap();
    }

    /// core#296: `app`'s `base` and `p0`'s `base` are different packages, so
    /// a `base::…` path in `p0`'s schemas would be read against `app`'s.
    #[test]
    fn two_different_packages_with_one_name_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        write_minimal_package(&tmp.path().join("base-a"), "base");
        write_minimal_package(&tmp.path().join("base-b"), "base");
        std::fs::write(tmp.path().join("base-b/src/more.ids"), "struct More {\n    id: u64\n}\n").unwrap();
        package_depending_on(&tmp.path().join("p0"), "p0", &[("base", "../base-b")]);
        package_depending_on(&tmp.path().join("app"), "app", &[("base", "../base-a"), ("p0", "../p0")]);

        let error = crate::package::build::compile_package(&tmp.path().join("app")).unwrap_err().to_string();
        assert!(error.contains("two different packages are named `base`"), "{error}");
        assert!(error.contains("base (../base-a)"), "the direct one: {error}");
        assert!(error.contains("p0 → base (../base-b)"), "the transitive one: {error}");
    }

    /// One package reached by two chains, and under another name, is one
    /// package.
    #[test]
    fn one_package_reached_twice_or_renamed_is_fine() {
        let tmp = tempfile::tempdir().unwrap();
        write_minimal_package(&tmp.path().join("base"), "base");
        package_depending_on(&tmp.path().join("p0"), "p0", &[("base", "../base")]);
        package_depending_on(&tmp.path().join("app"), "app", &[("base", "../base"), ("p0", "./../p0")]);
        let context = crate::package::build::compile_package(&tmp.path().join("app")).unwrap();
        let chains: Vec<_> = context.dependency_packages.iter().map(|package| package.chain.join(" → ")).collect();
        assert_eq!(chains, ["base", "p0", "p0 → base"]);

        // `app` calls `p0`'s `base` something else; still one package.
        package_depending_on(&tmp.path().join("app"), "app", &[("b", "../base"), ("p0", "../p0")]);
        crate::package::build::compile_package(&tmp.path().join("app")).unwrap();

        // And a different package under the other name is fine too.
        write_minimal_package(&tmp.path().join("other"), "base");
        std::fs::write(tmp.path().join("other/src/more.ids"), "struct More {\n    id: u64\n}\n").unwrap();
        package_depending_on(&tmp.path().join("app"), "app", &[("b", "../other"), ("p0", "../p0")]);
        crate::package::build::compile_package(&tmp.path().join("app")).unwrap();

        // A copy of `base` elsewhere, with the same content, is `base`.
        write_minimal_package(&tmp.path().join("vendored"), "base");
        package_depending_on(&tmp.path().join("app"), "app", &[("base", "../vendored"), ("p0", "../p0")]);
        crate::package::build::compile_package(&tmp.path().join("app")).unwrap();
    }

    /// core#345's `app → shared → base`: `shared/geo.ids` uses `base`'s
    /// `Coord`.
    fn chain(root: &Path, app: &[(&str, &str)], app_schema: &str) -> PathBuf {
        write_minimal_package(&root.join("base"), "base");
        std::fs::write(root.join("base/src/units.ids"), "struct Coord {\n    v: u32\n}\n").unwrap();
        package_depending_on(&root.join("shared"), "shared", &[("base", "../base")]);
        std::fs::write(
            root.join("shared/src/geo.ids"),
            "use base::units::Coord\n\nstruct Point {\n    c: Coord\n}\n",
        )
        .unwrap();
        package_depending_on(&root.join("app"), "app", app);
        std::fs::write(root.join("app/src/api.ids"), app_schema).unwrap();
        root.join("app")
    }

    const USES_POINT: &str = "use shared::geo::Point\n\nstruct Shape {\n    p: Point\n}\n";

    fn imports_of(context: &ProjectContext, namespace: &str) -> Vec<String> {
        let schema = context
            .schema_contexts
            .iter()
            .find(|schema| schema.borrow().namespace_joined() == namespace)
            .unwrap_or_else(|| panic!("no schema {namespace}"));
        let schema = schema.borrow();
        let frozen = schema.frozen_schema.borrow();
        frozen
            .iter()
            .flatten()
            .filter_map(|unit| match unit {
                FrozenUnit::Import(import) => Some(import.path.clone()),
                _ => None,
            })
            .collect()
    }

    fn provenance_of(context: &ProjectContext, namespace: &str) -> Option<crate::schema::ir::provenance::Provenance> {
        context
            .schema_contexts
            .iter()
            .find(|schema| schema.borrow().namespace_joined() == namespace)
            .map(|schema| schema.borrow().provenance.clone())
    }

    #[test]
    fn a_dependencys_own_dependency_comes_in_as_a_module_of_its_own() {
        use crate::schema::ir::provenance::Provenance;
        let tmp = tempfile::tempdir().unwrap();
        let app = chain(tmp.path(), &[("shared", "../shared")], USES_POINT);

        let context = crate::package::build::compile_package(&app).unwrap();
        assert_eq!(provenance_of(&context, "base::units"), Some(Provenance::Dependency("base".into())));
        assert_eq!(imports_of(&context, "shared::geo"), ["base::units::Coord"]);
        assert!(context.dependency_configs.iter().any(|(name, _)| name == "base"));
    }

    #[test]
    fn under_the_consumers_own_name_for_it_the_paths_are_renamed() {
        let tmp = tempfile::tempdir().unwrap();
        let app = chain(tmp.path(), &[("b", "../base"), ("shared", "../shared")], USES_POINT);

        let context = crate::package::build::compile_package(&app).unwrap();
        assert_eq!(imports_of(&context, "shared::geo"), ["b::units::Coord"]);
        assert_eq!(provenance_of(&context, "base::units"), None, "one module for one package");
        assert!(provenance_of(&context, "b::units").is_some());
    }

    #[test]
    fn reached_by_two_chains_it_comes_in_once() {
        let tmp = tempfile::tempdir().unwrap();
        let app = chain(tmp.path(), &[("shared", "../shared"), ("other", "../other")], USES_POINT);
        package_depending_on(&tmp.path().join("other"), "other", &[("basis", "../base")]);

        let context = crate::package::build::compile_package(&app).unwrap();
        let units: Vec<_> = context
            .schema_contexts
            .iter()
            .map(|schema| schema.borrow().namespace_joined())
            .filter(|namespace| namespace.ends_with("::units"))
            .collect();
        // Dependencies are taken in name order: `other`, which calls it
        // `basis`, comes first, and `shared`'s path follows.
        assert_eq!(units, ["basis::units"], "once, under the first name it's declared by");
        assert_eq!(imports_of(&context, "shared::geo"), ["basis::units::Coord"]);
    }

    /// A package reached only through a dependency resolves its own `use`s
    /// within itself, like a declared one: `p0`'s `s0` is `p0::s0`, never the
    /// consumer's `s0` (found by the differential fuzzer as an import cycle).
    #[test]
    fn a_transitive_packages_own_paths_are_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        write_minimal_package(&tmp.path().join("p0"), "p0");
        std::fs::write(tmp.path().join("p0/src/s0.ids"), "struct A {\n    v: u32\n}\n").unwrap();
        std::fs::write(tmp.path().join("p0/src/s1.ids"), "use package::s0::A\n\nstruct B {\n    a: A\n}\n").unwrap();
        package_depending_on(&tmp.path().join("p1"), "p1", &[("p0", "../p0")]);
        std::fs::write(tmp.path().join("p1/src/s0.ids"), "use p0::s1::B\n\nstruct C {\n    b: B\n}\n").unwrap();
        package_depending_on(&tmp.path().join("app"), "app", &[("p1", "../p1")]);
        std::fs::write(tmp.path().join("app/src/s0.ids"), "use p1::s0::C\n\nstruct D {\n    c: C\n}\n").unwrap();

        crate::package::build::compile_package(&tmp.path().join("app")).unwrap();
    }

    #[test]
    fn the_consumer_cant_use_a_package_it_doesnt_declare() {
        let tmp = tempfile::tempdir().unwrap();
        let app = chain(
            tmp.path(),
            &[("shared", "../shared")],
            "use base::units::Coord\n\nstruct Mine {\n    c: Coord\n}\n",
        );
        let error = format!("{:?}", crate::package::build::compile_package(&app).unwrap_err());
        assert!(error.contains("`base` isn't a dependency of this package"), "{error}");
    }

    #[test]
    fn a_schema_named_like_a_transitive_package_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let app = chain(tmp.path(), &[("shared", "../shared")], USES_POINT);
        std::fs::write(app.join("src/base.ids"), "struct Mine {\n    v: u32\n}\n").unwrap();
        let error = crate::package::build::compile_package(&app).unwrap_err().to_string();
        assert!(error.contains("named like 'base', a package this one's dependencies depend on"), "{error}");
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
        let cache = consumer.path().join("cache");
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

        let resolved = resolve(&dep, tmp.path(), &tmp.path().join("cache"))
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
            &tmp.path().join("cache"),
        )
        .expect("resolves cleanly");
        let pin = format!("blake3:{}", first.content_hash.to_hex());

        let pinned = path_dep("shared_types", "shared-types", Some(&pin));
        let second = resolve(&pinned, tmp.path(), &tmp.path().join("cache"))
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

        let err = match resolve(&dep, tmp.path(), &tmp.path().join("cache")) {
            Err(e) => e,
            Ok(_) => panic!("a wrong pin must fail the build, not silently pass"),
        };
        assert!(err.to_string().contains("hash mismatch"), "got: {err}");
    }

    /// The hole core#252 closed: what the pin used to hash (the schemas)
    /// doesn't move when the config does, and what it hashes now does.
    #[test]
    fn config_moves_the_content_hash_though_it_left_the_schemas_alone() {
        let profile = r#"{ "name": "com.acme.lines@1", "kind": "envelope", "facts": {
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
                     settings = {{ annotations = {{ envelope = {{ allowed = true }} unverified = {{ allowed = true }} }} }}\n\
                     wire = {{ declares = {{ \"com.acme.lines@1\" = {{ kind = \"envelope\" profile = \"profiles/lines.json\" }} }} format = \"{wire}\" }}\n{unverified}"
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
        let err = match resolve(&dep, tmp.path(), &tmp.path().join("cache")) {
            Err(e) => e,
            Ok(_) => panic!("registry sources aren't supported yet"),
        };
        assert!(err
            .to_string()
            .contains("registry dependencies aren't supported yet"));
    }
}
