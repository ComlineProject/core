// CAS-based build process implementation
// Mirrors basic_storage but uses content-addressable storage
//
// Build Process: Append-Only Commit Chain
// - Each build creates a new commit pointing to previous
// - History is never modified or deleted
// - refs/heads/main always moves forward, never rewinds

// Standard Uses
use std::path::Path;

// Crate Uses
use super::object_store::ObjectStore;
use super::objects::{Commit, EntryMode, Tree};
use super::reconcile::{self, read_heads, Heads};
use super::refs::{REF_HEAD_MAIN_FILENAME, ref_exists, update_ref};
use super::storage::Hash;
use super::version::{dev_version, next_release, VersionBump};
use crate::compat::release_of;
use crate::package::config::ir::context::ProjectContext;
use crate::package::config::ir::diff::{analyze_config_changes, ConfigChanges};
use crate::package::config::ir::frozen::cas::blob::{self as config_blob, StoredConfigs};
use crate::schema::ir::diff::SchemaChanges;
use crate::schema::ir::frozen::cas::blob::build_tree_from_schema;
use crate::schema::ir::resolve::Resolver;
use crate::schema::ir::frozen::cas::commit::{create_initial_commit, create_version_commit};

// External Uses
use eyre::Result;

/// Information returned from build processing
pub struct BuildInfo {
    /// The bump this build's own changes call for, against the build before.
    pub version_bump: VersionBump,
    /// The bump everything since the last release calls for: what
    /// `comline release` would apply now.
    pub release_bump: VersionBump,
    /// The last release, if there is one.
    pub last_release: Option<String>,
    pub previous_version: Option<String>,
    pub current_version: String,
    pub schema_changes: Option<SchemaChanges>,
    /// Changes inside dependencies present in both builds, per dependency.
    pub dependency_changes: Vec<crate::schema::ir::diff::DependencyChanges>,
    pub config_changes: ConfigChanges,
    /// Configs the comparison against the build before couldn't see
    /// ([`Comparison::unseen`]); empty for a first build.
    pub unseen: Vec<UnseenConfig>,
}

/// Vendor one resolved dependency's own frozen schema into the commit: a
/// `schema_{idx}` subtree per schema file in the dependency (same shape a
/// local package's schemas get), a `manifest` blob recording the verified
/// content hash, the dependency's own frozen `config` blob, and, where it has
/// dependencies of its own, their configs as `dependency_configs`. The
/// configs are what a stored version's compatibility check reads beside the
/// schemas (its wire declarations and defaults, core#251): the
/// same `config_frozen` the content hash covers. Returns the tree ready to be
/// written and added to the root tree under `dep_<name>`.
#[cfg(feature = "deps")]
fn build_dependency_tree(
    resolved: &crate::package::deps::ResolvedDependency,
    store: &ObjectStore,
) -> Result<Tree> {
    let mut dep_tree = Tree::new();

    for (idx, schema_ctx) in resolved.context.schema_contexts.iter().enumerate() {
        let schema_ref = schema_ctx.borrow();
        let frozen_ref = schema_ref.frozen_schema.borrow();
        if let Some(frozen_schema) = frozen_ref.as_ref() {
            let schema_tree = build_tree_from_schema(frozen_schema, store)?;
            let tree_hash = store.write(&schema_tree.to_bytes()?)?;
            dep_tree.add_entry(EntryMode::Tree, format!("schema_{}", idx), tree_hash);
        }
    }

    let manifest_hash = store.write(
        &super::objects::Blob::new(resolved.content_hash.to_hex().into_bytes()).to_bytes()?,
    )?;
    dep_tree.add_entry(EntryMode::Blob, "manifest".to_string(), manifest_hash);

    // Always written, even for a config with nothing in it: a dependency
    // tree without it was stored by a build that didn't keep it, and reads
    // as unknown.
    let config = resolved.context.config_frozen.as_deref().unwrap_or(&[]);
    let config_hash = config_blob::write_config(config, store)?;
    dep_tree.add_entry(EntryMode::Blob, config_blob::DEPENDENCY_CONFIG_ENTRY.to_string(), config_hash);
    if !resolved.context.dependency_configs.is_empty() {
        let theirs =
            config_blob::write_dependency_configs(&resolved.context.dependency_configs, store)?;
        dep_tree.add_entry(EntryMode::Blob, config_blob::DEPENDENCY_CONFIGS_ENTRY.to_string(), theirs);
    }

    Ok(dep_tree)
}

/// Resolve and vendor every declared dependency into `root_tree`, one
/// `dep_<name>` subtree each, returning the resolved dependencies so a
/// caller that also needs to *diff* them (see `process_changes`) doesn't
/// have to resolve everything a second time. A no-op (empty vec) when the
/// project declares none. Building without `feature = "deps"` at all skips
/// this entirely — the frozen `config` blob still carries each dependency's
/// declared identity/version either way (`interpret_assignment_dependencies`
/// doesn't need this feature), just not its vendored schema content.
#[cfg(feature = "deps")]
fn vendor_dependencies(
    project_path: &Path,
    latest_project: &ProjectContext,
    store: &ObjectStore,
    root_tree: &mut Tree,
) -> Result<Vec<crate::package::deps::ResolvedDependency>> {
    let mut in_progress = std::collections::HashSet::new();
    in_progress.insert(project_path.canonicalize().unwrap_or_else(|_| project_path.to_path_buf()));
    let resolved_deps =
        crate::package::deps::resolve_all(latest_project, project_path, &mut in_progress)?;
    for resolved in &resolved_deps {
        let dep_tree = build_dependency_tree(resolved, store)?;
        let tree_hash = store.write(&dep_tree.to_bytes()?)?;
        root_tree.add_entry(EntryMode::Tree, format!("dep_{}", resolved.name), tree_hash);
    }
    Ok(resolved_deps)
}

/// The bump a set of changes calls for on its own.
fn changes_bump(changes: &SchemaChanges) -> VersionBump {
    if changes.is_breaking() {
        VersionBump::Major
    } else if changes.is_feature() {
        VersionBump::Minor
    } else if !changes.modifications.is_empty() {
        VersionBump::Patch
    } else {
        VersionBump::None
    }
}

/// What changed between two stored trees, and the bump that calls for.
#[derive(Debug)]
pub struct Comparison {
    pub schema_changes: SchemaChanges,
    /// Changes inside dependencies present in both trees, per dependency.
    pub dependency_changes: Vec<crate::schema::ir::diff::DependencyChanges>,
    pub config_changes: ConfigChanges,
    /// Configs one of the two trees doesn't hold, so that what they declare
    /// (wire entries, wire defaults) couldn't be compared: a tree stored before
    /// core#251 kept no dependency's, and one before configs at all not the
    /// package's. Where it matters the facts the rules read are the
    /// strictest, and the bump is at least a patch: a comparison that can't
    /// see part of what it compares doesn't say nothing changed.
    pub unseen: Vec<UnseenConfig>,
    pub bump: VersionBump,
}

/// A config a stored version doesn't hold ([`Comparison::unseen`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnseenConfig {
    /// The package's own, in the old or the new tree.
    Own,
    /// A vendored dependency's, by its declared name, in the old or the new
    /// tree.
    Dependency(String),
}
/// Compare two root trees from the store: the package's own schema files
/// (paired by namespace), every dependency vendored into both, and the
/// congregation.
pub fn compare(store: &ObjectStore, old: &Tree, new: &Tree) -> Result<Comparison> {
    use crate::schema::ir::diff::{
        analyze_package_changes_among, reached_by, within_reach, DependencyChanges, WireFacts,
    };
    use crate::schema::ir::frozen::cas::blob::load_schema_from_tree;
    use std::collections::{BTreeMap, BTreeSet};

    // A version with parts its format could not know isn't compared as if
    // it were complete (core#268).
    super::entries::require_known(store, old)?;
    super::entries::require_known(store, new)?;

    // `schema_{idx}` entries only: a `dep_<name>` entry is a vendored
    // dependency's own copy, kept so the commit is reproducible.
    let local = |tree: &Tree| -> Result<Vec<_>> {
        let mut schemas = vec![];
        for entry in &tree.entries {
            if entry.mode == EntryMode::Tree && entry.name.starts_with("schema_") {
                let schema_tree = Tree::from_bytes(&store.read(&entry.hash)?)?;
                schemas.push(load_schema_from_tree(store, &schema_tree)?);
            }
        }
        Ok(schemas)
    };
    // Each tree's configs, its own and its dependencies' (core#251). What a
    // tree doesn't hold is unseen, and its wire declarations aren't complete.
    let (old_configs, new_configs) = (StoredConfigs::read(store, old)?, StoredConfigs::read(store, new)?);
    let (old_config, new_config) = (&old_configs.own, &new_configs.own);
    let (old_wire, new_wire) = (old_configs.wire_entries(), new_configs.wire_entries());
    let mut unseen = vec![];
    if !old_configs.own_stored || !new_configs.own_stored {
        unseen.push(UnseenConfig::Own);
    }
    let unstored: BTreeSet<&String> = old_configs.unstored.iter().chain(&new_configs.unstored).collect();
    unseen.extend(unstored.into_iter().map(|name| UnseenConfig::Dependency(name.clone())));

    // A package's compiled schemas include every dependency's, each under
    // the dependency's name (`shared_types::models`): those are split off
    // by where they came from, and compared by reach below, `std`'s too.
    use crate::compat::StoredProvenance;
    let provenance = StoredProvenance::of([old, new]);
    type Schemas = Vec<Vec<crate::schema::ir::frozen::unit::FrozenUnit>>;
    let split = |schemas: Schemas| -> (Schemas, BTreeMap<String, Schemas>) {
        let mut own = vec![];
        let mut dependencies: BTreeMap<String, Schemas> = BTreeMap::new();
        for units in schemas {
            match provenance.of_schema(&units).package() {
                Some(package) => dependencies.entry(package.to_string()).or_default().push(units),
                None => own.push(units),
            }
        }
        (own, dependencies)
    };
    let (old_own, old_dependencies) = split(local(old)?);
    let (new_own, new_dependencies) = split(local(new)?);
    // What a name stands for is read among all of a version's schemas: a
    // package's own can name a dependency's, and a dependency's another's.
    fn names<'a>(own: &'a Schemas, dependencies: &'a BTreeMap<String, Schemas>) -> Resolver<'a> {
        let schemas = own.iter().chain(dependencies.values().flatten());
        Resolver::new(schemas.map(Vec::as_slice), dependencies.keys().cloned())
    }
    let old_names = names(&old_own, &old_dependencies);
    let new_names = names(&new_own, &new_dependencies);

    // Files are paired by namespace, not by their position in the glob:
    // adding, renaming or reordering a file must not pair the wrong schemas.
    // The format-dependent rules read the facts of the wire entries in play.
    let mut facts =
        WireFacts::of((&old_own, old_config, &old_wire), (&new_own, new_config, &new_wire));
    // The old version's wire numbers: an `@id` is judged against them.
    facts.numbers = crate::compat::read_history(store, old)?
        .map(|h| crate::compat::number_map(&h))
        .unwrap_or_default();

    // A dependency counts only as far as this package reaches into it: what
    // its own declarations use or re-export, and what those use in turn, in
    // the same dependency or in another. (One only a dependency depends on is
    // stored in that one's copy, and isn't read here: core#307.)
    // Compared with the same rules, under the dependency's own `wire` and the
    // declarations its package sees (its stored config, core#251). A change
    // anywhere else in it doesn't move the version, and adding or removing
    // one is a patch (`analyze_config_changes`).
    let others: Vec<_> =
        old_dependencies.values().chain(new_dependencies.values()).map(Vec::as_slice).collect();
    let reach = reached_by(&[&old_own, &new_own], &others);
    let compared = |old: &Schemas, new: &Schemas, facts: &WireFacts| {
        analyze_package_changes_among((old, &old_names), (new, &new_names), &reach, facts)
    };
    let schema_changes = compared(&old_own, &new_own, &facts);
    let mut bump = changes_bump(&schema_changes);

    let mut dependency_changes = vec![];
    let names: BTreeSet<&String> = old_dependencies.keys().chain(new_dependencies.keys()).collect();
    for name in names {
        let reached = |dependencies: &BTreeMap<String, Schemas>| {
            dependencies.get(name).map(|schemas| within_reach(schemas, &reach)).unwrap_or_default()
        };
        let (before, after) = (reached(&old_dependencies), reached(&new_dependencies));
        // A dependency's protocols are on its own `wire`, where one is on
        // none stored; the wire entries are the whole package's.
        let facts = WireFacts::of(
            (&before, old_configs.dependency(name).unwrap_or(&[]), &old_wire),
            (&after, new_configs.dependency(name).unwrap_or(&[]), &new_wire),
        );
        let changes = compared(&before, &after, &facts);
        bump = bump.max(changes_bump(&changes));
        if !changes.is_empty() {
            dependency_changes.push(DependencyChanges { name: name.to_string(), changes });
        }
    }

    // Congregation changes. Only units that affect the schema API count
    // (spec version, dependencies). A tree from before config was stored
    // has none.
    let config_changes = analyze_config_changes(old_config, new_config);
    bump = bump.max(config_changes.bump());
    if !unseen.is_empty() {
        bump = bump.max(VersionBump::Patch);
    }

    Ok(Comparison { schema_changes, dependency_changes, config_changes, unseen, bump })
}

/// The last release at or before `from`, and how many builds come after it
/// up to and including `from`. `None` when the history has no release yet.
pub fn last_release(store: &ObjectStore, from: Hash) -> Result<(Option<(Hash, Commit)>, u64)> {
    let mut hash = from;
    let mut builds = 0;
    loop {
        let commit = Commit::from_bytes(&store.read(&hash)?)?;
        if commit.is_release() {
            return Ok((Some((hash, commit)), builds));
        }
        builds += 1;
        match commit.parents.first() {
            Some(parent) => hash = *parent,
            None => return Ok((None, builds)),
        }
    }
}

/// The root tree a build of `latest_project` freezes, its facts aside: each
/// schema, every dependency vendored, the congregation and the `//!`
/// headers. Written to `store`, which may be a
/// [`scratch`](ObjectStore::scratch) one.
#[cfg_attr(not(feature = "deps"), allow(unused_variables))]
pub fn working_tree(project_path: &Path, latest_project: &ProjectContext, store: &ObjectStore) -> Result<Tree> {
    let mut root_tree = Tree::new();

    // A package the dependencies depend on (core#345) is stored inside the
    // `dep_<name>` of each that brings it, as before: at the root, a stored
    // version would read it as one of the package's own, since what's stored
    // says which package a schema is of by the declared names.
    let transitive = |provenance: &crate::schema::ir::provenance::Provenance| match provenance.package() {
        Some(package) if provenance.is_other_package() && package != crate::schema::ir::provenance::STD => {
            !latest_project.dependency_packages.iter().any(|dependency| dependency.chain == [package])
        }
        _ => false,
    };
    let stored = latest_project.schema_contexts.iter().filter(|schema| !transitive(&schema.borrow().provenance));
    for (idx, schema_ctx) in stored.enumerate() {
        let schema_ref = schema_ctx.borrow();
        let frozen_ref = schema_ref.frozen_schema.borrow();

        if let Some(frozen_schema) = frozen_ref.as_ref() {
            let schema_tree = build_tree_from_schema(frozen_schema, store)?;
            let tree_hash = store.write(&schema_tree.to_bytes()?)?;
            // Index as name: stable across builds for the same file set.
            root_tree.add_entry(EntryMode::Tree, format!("schema_{}", idx), tree_hash);
        }
    }

    // Vendor every declared dependency's own frozen schema (feature = "deps")
    // so the commit is reproducible on its own, without re-resolving them;
    // `compare` diffs the vendored content.
    #[cfg(feature = "deps")]
    vendor_dependencies(project_path, latest_project, store, &mut root_tree)?;

    // The frozen congregation, so a version is reproducible from the commit
    // alone. A config change alters the root tree, so a rebuild that only
    // touches config still produces a new commit.
    if let Some(config) = latest_project.config_frozen.as_ref() {
        let config_hash = config_blob::write_config(config, store)?;
        root_tree.add_entry(EntryMode::Blob, "config".to_string(), config_hash);
    }

    // The `//!` headers, so documenting this version has them (core#145).
    // Only stored when there are any, so a package without headers keeps
    // the tree it had.
    let docs = crate::doc::frozen_docs(latest_project);
    if !docs.is_empty() {
        let docs_hash = crate::doc::write_docs(&docs, store)?;
        root_tree.add_entry(EntryMode::Blob, crate::doc::DOCS_ENTRY.to_string(), docs_hash);
    }
    Ok(root_tree)
}

/// What a build of `root_tree` after the build `parent_hash` records.
pub struct NextBuild {
    /// The last release, if there is one.
    pub release: Option<(Hash, Commit)>,
    /// What everything since the last release calls for.
    pub release_bump: VersionBump,
    /// The build's version.
    pub version: semver::Version,
    /// Each protocol's line, "since" versions and wire numbers.
    pub history: crate::compat::History,
}

/// The version and facts a build of `root_tree` after `parent_hash` gets.
/// Its version is the release it leads to - the last release bumped by
/// everything since - plus a count of builds since that release. A build
/// whose changes call for no bump is still a patch ahead, so it never sorts
/// before the release it follows. Its history is against the last release
/// (see `crate::compat`).
pub fn next_build(store: &ObjectStore, parent_hash: Hash, root_tree: &Tree) -> Result<NextBuild> {
    let (release, builds_since) = last_release(store, parent_hash)?;
    let (release_bump, last_release_version) = match &release {
        Some((_, commit)) => {
            let release_tree = Tree::from_bytes(&store.read(&commit.tree)?)?;
            let bump = compare(store, &release_tree, root_tree)?.bump;
            (bump, Some(semver::Version::parse(&commit.version)?))
        }
        None => (VersionBump::None, None),
    };
    let target = next_release(last_release_version.as_ref(), release_bump.max(VersionBump::Patch));
    let version = dev_version(&target, builds_since + 1);

    let previous = match &release {
        Some((hash, commit)) => Some((
            crate::compat::history_of_commit(store, hash)?,
            Tree::from_bytes(&store.read(&commit.tree)?)?,
        )),
        None => None,
    };
    let history = crate::compat::history(
        store,
        previous.as_ref().map(|(h, t)| (h, t)),
        root_tree,
        &target.to_string(),
    )?;
    Ok(NextBuild { release, release_bump, version, history })
}

/// The version a package's first build gets.
pub fn first_version() -> semver::Version {
    dev_version(&next_release(None, VersionBump::None), 1)
}

/// Process initial freezing using CAS (first build)
pub fn process_initial_freezing(
    project_path: &Path,
    latest_project: &ProjectContext,
) -> Result<BuildInfo> {
    tracing::debug!("CAS: Processing initial freezing");

    let store = ObjectStore::new(project_path);
    store.init()?;

    let root_tree = working_tree(project_path, latest_project, &store)?;

    // Create initial commit: a build leading to the first release, 0.1.0.
    let initial_version = first_version().to_string();

    // What `comline.handshake@2` needs from history: every protocol's line and its
    // functions' "since", all the first release's.
    let history = crate::compat::history(&store, None, &root_tree, &release_of(&initial_version))?;
    let root_tree = crate::compat::with_facts(&store, &root_tree, &history)?;

    // Write root tree
    let root_tree_bytes = root_tree.to_bytes()?;
    let root_tree_hash = store.write(&root_tree_bytes)?;

    let commit = create_initial_commit(root_tree_hash, &initial_version)?;
    let commit_bytes = commit.to_bytes()?;
    let commit_hash = store.write(&commit_bytes)?;

    // Update main ref to point to this commit
    update_ref(project_path, REF_HEAD_MAIN_FILENAME, &commit_hash)?;

    tracing::info!("CAS: Initial commit {} created", commit_hash);

    Ok(BuildInfo {
        version_bump: VersionBump::None,
        release_bump: VersionBump::None,
        last_release: None,
        previous_version: None,
        current_version: initial_version,
        schema_changes: None,
        dependency_changes: vec![],
        config_changes: ConfigChanges::default(),
        unseen: vec![],
    })
}

/// Process changes using CAS (subsequent builds)
pub fn process_changes(project_path: &Path, latest_project: &ProjectContext) -> Result<BuildInfo> {
    tracing::debug!("CAS: Processing changes");

    let store = ObjectStore::new(project_path);
    store.init()?;

    // Read previous commit
    if !ref_exists(project_path, REF_HEAD_MAIN_FILENAME) {
        // No previous commit, treat as initial
        return process_initial_freezing(project_path, latest_project);
    }

    // After a Git merge the ref can hold two heads: continue from one, and
    // record the other as this build's second parent (see `reconcile`).
    // Refuses, before anything is written, if both sides released.
    let (parent_hash, reconciling) = match read_heads(project_path)? {
        Heads::One(head) => (head, None),
        Heads::Two(ours, theirs) => {
            let plan = reconcile::plan(&store, ours, theirs)?;
            tracing::info!(
                "CAS: reconciling diverged heads {ours} and {theirs}: continuing from {}",
                plan.onto
            );
            (plan.onto, Some(plan.other))
        }
    };
    let parent_bytes = store.read(&parent_hash)?;
    let parent_commit = Commit::from_bytes(&parent_bytes)?;

    // Load previous schema from parent commit's tree
    let prev_tree_bytes = store.read(&parent_commit.tree)?;
    let prev_tree = Tree::from_bytes(&prev_tree_bytes)?;

    let root_tree = working_tree(project_path, latest_project, &store)?;

    // Check if tree changed. The facts are left out: they follow from the
    // rest, and a version built before they were stored has none.
    let unchanged = root_tree.hash()? == crate::compat::without_facts(&prev_tree).hash()?;

    if unchanged {
        // No changes
        tracing::debug!("CAS: No changes detected");
        // Reconciling onto a head whose tree is already the merged one:
        // nothing to build, but the ref is repaired to that head.
        if reconciling.is_some() {
            update_ref(project_path, REF_HEAD_MAIN_FILENAME, &parent_hash)?;
        }
        let (release, _) = last_release(&store, parent_hash)?;
        return Ok(BuildInfo {
            version_bump: VersionBump::None,
            release_bump: VersionBump::None,
            last_release: release.map(|(_, commit)| commit.version),
            previous_version: Some(parent_commit.version.clone()),
            current_version: parent_commit.version.clone(),
            schema_changes: None,
            dependency_changes: vec![],
            config_changes: ConfigChanges::default(),
        unseen: vec![],
        });
    }

    // What this build changed, against the one before it.
    let Comparison { schema_changes: all_changes, dependency_changes, config_changes, unseen, bump } =
        compare(&store, &prev_tree, &root_tree)?;
    let version_bump = bump;

    let NextBuild { release, release_bump, version: new_version, history } =
        next_build(&store, parent_hash, &root_tree)?;
    let root_tree = crate::compat::with_facts(&store, &root_tree, &history)?;
    let root_tree_hash = store.write(&root_tree.to_bytes()?)?;

    // Create new commit
    let mut commit = create_version_commit(
        root_tree_hash,
        parent_hash,
        &new_version.to_string(),
        &format!("Build ({version_bump:?} change)"),
    )?;
    // A build that reconciles two heads (fast-forwards have no `other`):
    // the other head as a second parent, so its commits stay reachable.
    // Every history walk follows first parents only.
    if let Some(Some(other)) = reconciling {
        commit.parents.push(other);
        commit.message = format!("Build ({version_bump:?} change), reconciling {other}");
    }
    let commit_bytes = commit.to_bytes()?;
    let commit_hash = store.write(&commit_bytes)?;

    // Update main ref
    update_ref(project_path, REF_HEAD_MAIN_FILENAME, &commit_hash)?;

    tracing::info!("CAS: New commit {} created ({})", commit_hash, new_version);

    // Return aggregated changes
    let merged_changes = if all_changes.is_empty() {
        None
    } else {
        Some(all_changes)
    };

    Ok(BuildInfo {
        version_bump,
        release_bump,
        last_release: release.map(|(_, commit)| commit.version),
        previous_version: Some(parent_commit.version.clone()),
        current_version: new_version.to_string(),
        schema_changes: merged_changes,
        dependency_changes,
        config_changes,
        unseen,
    })
}
