//! The documentation model: everything a renderer needs to document a
//! package, as one versioned, serializable value (core#145).
//!
//! [`model`] builds a [`DocModel`] from a compiled [`ProjectContext`]: the
//! package's name, version and `//!` header, each of its modules with its own
//! `//!` header, every unit declared in them with its `///` docs, and each
//! protocol's wire summary from [`crate::inspect`]. [`changelog`] adds what
//! changed between two frozen versions, from the same analysis `comline diff`
//! reports ([`analyze_package_changes_with`]), under each version's own
//! `wire` config.
//!
//! The model is the one contract between core and renderers. Its JSON
//! Schema ([`json_schema`]) is committed as `schemas/doc-model.json` and a
//! test fails when it drifts. Theming belongs to each renderer: nothing here
//! describes how the model is presented.
//!
//! **Versioning** (core#158). An additive change keeps
//! [`DOC_MODEL_VERSION`]: a new unit, type or change kind, or a new field
//! that may be absent. So a reader must tolerate what it doesn't know: skip a
//! unit, type or changelog entry of an unknown `kind`, and ignore unknown
//! fields. A consumer validating strictly against `doc-model/1.json` should
//! expect the schema to grow. Only a change an existing reader would
//! misread bumps the version: a field removed, renamed or retyped, or a
//! meaning changed. The generator protocol follows the same rule.
//!
//! Everything a package declares is documented: there is no way to hide a
//! unit. Only the package's own modules are its [`DocModel::modules`]; a
//! type from a dependency or `std` appears as a [`UnitRef`] to it. What the
//! package reaches of each dependency (and of `std`) is listed apart, in
//! [`DocModel::dependencies`], by the same reach `comline build` versions a
//! dependency by ([`reached_by`]): the declarations its own use or
//! re-export, and what those use in turn.
//!
//! **Where the docs come from.** A unit's `///` docstring is in the frozen IR,
//! so it's there for any built version. The `//!` headers are frozen too, as
//! [`FrozenDocs`]: a build stores them in its commit's root tree as a `docs`
//! blob, next to `config`. [`frozen_docs`] reads them from a compiled context
//! (a module's from the source the context keeps, the package's from
//! `config.idp` on disk, so a package compiled from memory has no package
//! header); [`read_docs`] reads them back from a built version, which
//! [`model_frozen`] documents. A version built before headers were stored has
//! none.

// Standard Uses
use std::collections::BTreeMap;

// Crate Uses
use crate::inspect::{self, ProtocolSummary};
use crate::package::build::cas::objects::{Blob, EntryMode, Tree};
use crate::package::build::cas::object_store::ObjectStore;
use crate::package::build::cas::storage::{from_cbor, to_cbor, Hash};
use crate::package::config::ir::context::{Origin, ProjectContext};
use crate::package::config::ir::frozen::FrozenUnit as ConfigUnit;
use crate::schema::ir::frozen::unit_items;
use crate::schema::idl::module_docs::module_docs;
use crate::schema::ir::diff::{
    analyze_package_changes_with, reached_by, within_reach, BreakingChange, Modification,
    NewFeature, Version, WireFacts,
};
use crate::schema::ir::resolve::Import;
use crate::schema::ir::snippet;
use crate::schema::ir::frozen::types::TypeRef;
use crate::schema::ir::size::{self, FrozenLookup};
use crate::schema::ir::frozen::unit::{DeprecatedValue, FrozenUnit};
use crate::settings::{SettingsDict, SettingsValue};

// External Uses
use schemars::JsonSchema;
use serde_derive::{Deserialize, Serialize};

/// The model's version, so a renderer can refuse a model it can't read.
/// Additive changes (new kinds, new fields that may be absent) keep it;
/// readers tolerate unknown kinds and fields. Only an incompatible change
/// bumps it.
pub const DOC_MODEL_VERSION: u32 = 1;

/// The JSON Schema's `$id`.
pub const SCHEMA_ID: &str = "https://comlineproject.github.io/docs/schemas/doc-model/1.json";

/// A package's documentation.
///
/// Version 1 grows additively: new unit, type and change kinds and new
/// fields that may be absent keep the version, so a reader skips kinds it
/// doesn't know and ignores unknown fields. Only an incompatible change
/// bumps `model_version`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DocModel {
    /// The model's version when it was produced. Additive changes keep it;
    /// only an incompatible one bumps it.
    pub model_version: u32,
    pub package: Package,
    /// The package's modules (schemas), in the order they compiled.
    pub modules: Vec<Module>,
    /// What changed, one entry per pair of versions compared. Empty unless
    /// one was asked for.
    #[serde(default)]
    pub changelog: Vec<Changelog>,
    /// What the package reaches of each dependency, `std` included: one
    /// entry per dependency package it reaches anything of, by name, in
    /// name order. Not the package's own: its modules hold only the
    /// declarations the package's own use or re-export, and what those use.
    /// Absent in a model from before it was added.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<Dependency>,
}

/// A dependency (or `std`), as far as the documented package reaches it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Dependency {
    /// Its name, as the documented package names it (`std` for the
    /// standard library); a [`UnitRef::package`] to it says the same.
    pub package: String,
    /// Its modules the package reaches anything of, each with only the
    /// units reached, in declaration order. A module's path is within the
    /// dependency (`http`, not `std::http`); its header isn't kept.
    pub modules: Vec<Module>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Package {
    pub name: String,
    /// The version it was built as, when the caller knows it.
    pub version: Option<String>,
    /// The `//!` header of its `config.idp`.
    pub docs: Option<String>,
}

/// One schema file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Module {
    /// Its path within the package: `api`, `types::user`.
    pub path: String,
    /// Its `//!` header.
    pub docs: Option<String>,
    /// What it declares, in declaration order.
    pub units: Vec<Unit>,
}

/// A `///` docstring: its description and its `/// @name: ...` lines.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Doc {
    /// Every line that isn't an `@name:` line, joined with newlines.
    pub text: String,
    /// The `/// @name: description` lines, in order: a field or an argument
    /// each.
    pub params: Vec<DocParam>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DocParam {
    pub name: String,
    pub text: String,
}

/// One `@key` or `@key = value` annotation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Annotation {
    pub key: String,
    /// The value as written; `None` for a bare `@key`.
    pub value: Option<String>,
}

/// How many bytes a type takes in one data format: at least `min` and at
/// most `max`, from the format's size rules in the specification
/// ([`crate::schema::ir::size`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SizeRange {
    /// The format, by its wire name (`comline.packed@1`).
    pub format: String,
    /// The fewest bytes any value takes.
    pub min: u64,
    /// The most. Absent where there is no bound: a `string` or a `T[]` with
    /// no maximum, or a type that contains itself with no `@max_depth`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u64>,
    /// `max` is only a bound that no value is known to reach (none of the
    /// official formats has one). Absent otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub upper_bound: bool,
}

/// A declared unit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Unit {
    Struct {
        name: String,
        docs: Option<Doc>,
        annotations: Vec<Annotation>,
        fields: Vec<Field>,
        /// What it takes in each format its package's protocols use, those
        /// with size rules (the official ones). Absent where it can't be told
        /// (a `union` in it) and in a model of a built version, which keeps no
        /// protocol to say which formats.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sizes: Vec<SizeRange>,
    },
    Enum {
        name: String,
        docs: Option<Doc>,
        variants: Vec<String>,
        /// As for a struct.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sizes: Vec<SizeRange>,
    },
    Protocol {
        name: String,
        docs: Option<Doc>,
        annotations: Vec<Annotation>,
        functions: Vec<Function>,
        /// What it resolves to on the wire ([`crate::inspect`]).
        wire: Option<ProtocolSummary>,
    },
    Error {
        name: String,
        docs: Option<Doc>,
        annotations: Vec<Annotation>,
        /// Its slot in the schema's error space.
        ordinal: u16,
        /// The message template, `{path}` placeholders intact.
        message: String,
        fields: Vec<Field>,
    },
    Validator {
        name: String,
        docs: Option<Doc>,
        annotations: Vec<Annotation>,
        /// The types it applies to (after `for`).
        targets: Vec<Type>,
        /// Its parameters.
        params: Vec<Field>,
        asserts: Vec<Assert>,
    },
    Constant {
        name: String,
        docs: Option<Doc>,
        #[serde(rename = "type")]
        ty: Type,
        /// The value as written.
        value: Option<String>,
    },
    TypeAlias {
        name: String,
        docs: Option<Doc>,
        annotations: Vec<Annotation>,
        target: Type,
        /// What the type it names takes; as for a struct.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sizes: Vec<SizeRange>,
    },
    Settings {
        /// `None` for the schema's unnamed block.
        name: Option<String>,
        docs: Option<Doc>,
        /// Each leaf by its dotted key, in key order.
        values: Vec<SettingsEntry>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Field {
    pub name: String,
    pub docs: Option<Doc>,
    pub annotations: Vec<Annotation>,
    #[serde(rename = "type")]
    pub ty: Type,
    pub optional: bool,
    /// `= value`, as written.
    pub default: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Function {
    pub name: String,
    pub docs: Option<Doc>,
    pub annotations: Vec<Annotation>,
    pub arguments: Vec<Argument>,
    /// `None` when the function has no reply at all; [`Type::Unit`] for `()`.
    pub returns: Option<Type>,
    /// What the reply takes, as a struct's `sizes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub returns_sizes: Vec<SizeRange>,
    /// The errors it declares with `!`, each a reference to the error.
    pub throws: Vec<Type>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Argument {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: Type,
    /// What it takes, as a struct's `sizes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sizes: Vec<SizeRange>,
}

/// One `assert(condition, message)` of a validator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Assert {
    pub condition: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SettingsEntry {
    pub key: String,
    pub value: String,
}

/// A type as written, with every name in it resolved to the unit it names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Type {
    /// `u32`, `string`, ...
    Primitive { name: String },
    /// A struct, enum, error or alias, by the name written (`User`,
    /// `types::User`), and the unit it resolves to; `None` when it doesn't
    /// resolve to a compiled unit.
    Named {
        name: String,
        target: Option<UnitRef>,
    },
    /// `T[]`, `T[N]` (`length`) or `T[max N]` (`max`), at most one of the
    /// two. An array of `char` is a string: `char[max 64]` holds at most 64
    /// characters. `max` is absent when there is none.
    Array {
        element: Box<Type>,
        length: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<u64>,
    },
    /// `union(A B ...)`.
    Union { members: Vec<Type> },
    /// `()`.
    Unit,
}

/// Where a unit is declared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnitRef {
    /// The package: the documented one, a dependency (by the name the
    /// documented package gives it) or `std`.
    pub package: String,
    /// The module within that package (`api`, `validators`).
    pub schema: String,
    pub name: String,
}

/// What changed from one version to another, as `comline diff` reports it.
///
/// Names in it are as the declarations write them, not qualified by
/// module.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Changelog {
    pub from: String,
    pub to: String,
    /// Which versions it spans. Absent means [`ChangelogSpan::Step`].
    #[serde(default, skip_serializing_if = "ChangelogSpan::is_step")]
    pub span: ChangelogSpan,
    /// Changes an older peer can't work with: a major bump.
    pub breaking: Vec<ChangelogEntry<BreakingChange>>,
    /// Additions: a minor bump.
    pub features: Vec<ChangelogEntry<NewFeature>>,
    /// The rest: a patch bump.
    pub modifications: Vec<ChangelogEntry<Modification>>,
}

/// Which versions a [`Changelog`] spans.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangelogSpan {
    /// From the version just before `to`: one step of the history. A
    /// comparison across versions composes these.
    #[default]
    Step,
    /// A release's changes since the previous release (`from`): what the
    /// release's changelog shows, its dev builds' steps composed.
    Release,
    /// A dev build's (or the unreleased state's) changes since the last
    /// release (`from`): everything the release it leads to holds so far.
    SinceRelease,
}

impl ChangelogSpan {
    pub fn is_step(&self) -> bool {
        *self == ChangelogSpan::Step
    }
}

/// One change, as `comline diff` reports it (its `kind` and that kind's
/// fields), with the IDL it's about: one line of the declaration or member
/// before (`old`) and after (`new`), printed from the frozen schemas. An
/// addition has only `new`, a removal only `old`, and a kind with nothing
/// to print as IDL (a docstring change, an error's ordinal) neither.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "{C}Entry")]
pub struct ChangelogEntry<C> {
    #[serde(flatten)]
    pub change: C,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new: Option<String>,
}

impl<C> ChangelogEntry<C> {
    fn new(change: C, (old, new): snippet::Lines) -> Self {
        ChangelogEntry { change, old, new }
    }
}

/// What changed between two versions of a package, each given as its frozen
/// schemas (a commit's, loaded with
/// [`crate::schema::ir::frozen::cas::blob::load_schema_from_tree`], or a
/// compiled context's, [`frozen_schemas`]), its frozen config (a commit's,
/// or [`frozen_config`]) and the wire entries it sees (a commit's configs,
/// [`StoredConfigs::wire entries`](crate::package::config::ir::frozen::cas::blob::StoredConfigs::wire entries),
/// or a compiled context's,
/// [`WireEntries::of`](crate::schema::ir::unverified::WireEntries::of)). `from` and `to` label them.
///
/// The config's `wire` decides which format-dependent rules apply, as
/// `comline diff` applies them: under `json@1` an optional field added is a
/// feature, under core's default format a break. An empty config means
/// core's defaults. Where the package sets no `wire.format`, its envelope
/// decides, and an envelope a dependency declares is read from the wire entries
/// (as `comline inspect` reads it): ones that aren't
/// [complete](crate::schema::ir::unverified::WireEntries::complete) leave what an envelope they don't hold
/// writes unknown, which is the strictest reading.
pub fn changelog(
    from: &str,
    old: Version<'_>,
    to: &str,
    new: Version<'_>,
) -> Changelog {
    let (old_schemas, new_schemas) = (old.0, new.0);
    let facts = WireFacts::of(old, new);
    let changes = analyze_package_changes_with(old_schemas, new_schemas, &facts);
    Changelog {
        from: from.to_string(),
        to: to.to_string(),
        span: ChangelogSpan::Step,
        breaking: changes
            .breaking_changes
            .into_iter()
            .map(|c| {
                let lines = snippet::breaking(&c, old_schemas, new_schemas);
                ChangelogEntry::new(c, lines)
            })
            .collect(),
        features: changes
            .new_features
            .into_iter()
            .map(|c| {
                let lines = snippet::feature(&c, old_schemas, new_schemas);
                ChangelogEntry::new(c, lines)
            })
            .collect(),
        modifications: changes
            .modifications
            .into_iter()
            .map(|c| {
                let lines = snippet::modification(&c, old_schemas, new_schemas);
                ChangelogEntry::new(c, lines)
            })
            .collect(),
    }
}

/// The `//!` headers of a package version: what a build freezes next to its
/// schemas, so documenting a built version has them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenDocs {
    /// The `//!` header of `config.idp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// Each own module's `//!` header, by its path (`api`, `types::user`).
    /// A module without one isn't listed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub modules: BTreeMap<String, String>,
}

impl FrozenDocs {
    pub fn is_empty(&self) -> bool {
        self.package.is_none() && self.modules.is_empty()
    }
}

/// The root tree entry a build stores [`FrozenDocs`] under.
pub const DOCS_ENTRY: &str = "docs";

/// The `//!` headers of the package `context` compiled.
pub fn frozen_docs(context: &ProjectContext) -> FrozenDocs {
    let index = Index::of(context);
    let package = match &context.origin {
        Origin::Disk(path) => std::fs::read_to_string(path)
            .ok()
            .and_then(|s| module_docs(&s)),
        Origin::Virtual | Origin::Official => None,
    };
    let modules = context
        .schema_contexts
        .iter()
        .filter_map(|schema| {
            let schema = schema.borrow();
            if !index.own(&schema.namespace) {
                return None;
            }
            let docs = schema.codemap.files().first().and_then(|f| module_docs(f.contents()))?;
            Some((schema.namespace.join("::"), docs))
        })
        .collect();
    FrozenDocs { package, modules }
}

/// Store `docs` as a blob, for a root tree's [`DOCS_ENTRY`].
pub fn write_docs(docs: &FrozenDocs, store: &ObjectStore) -> eyre::Result<Hash> {
    store.write(&Blob::new(to_cbor(docs)?).to_bytes()?)
}

/// The headers a built version's root tree froze; empty for a version built
/// before they were stored, or for a package without any.
pub fn read_docs(store: &ObjectStore, root: &Tree) -> eyre::Result<FrozenDocs> {
    crate::package::build::cas::entries::require_known(store, root)?;
    let Some(entry) = root
        .entries
        .iter()
        .find(|e| e.name == DOCS_ENTRY && e.mode == EntryMode::Blob)
    else {
        return Ok(FrozenDocs::default());
    };
    let blob = Blob::from_bytes(&store.read(&entry.hash)?)?;
    from_cbor(&blob.content)
}

/// The frozen config `context` compiled, for [`changelog`]; empty when it
/// wasn't interpreted.
pub fn frozen_config(context: &ProjectContext) -> Vec<ConfigUnit> {
    context.config_frozen.clone().unwrap_or_default()
}

/// The frozen schemas `context` compiled for its own package, for
/// [`changelog`].
pub fn frozen_schemas(context: &ProjectContext) -> Vec<Vec<FrozenUnit>> {
    let index = Index::of(context);
    context
        .schema_contexts
        .iter()
        .filter(|schema| index.own(&schema.borrow().namespace))
        .filter_map(|schema| schema.borrow().frozen_schema.borrow().clone())
        .collect()
}

/// The documentation of the package `context` compiled, as `version`.
///
/// A version isn't part of what compiles: the CAS gives one to each build
/// (`BuildResult::current_version`, a commit's `version`), so the caller
/// passes it.
pub fn model(context: &ProjectContext, version: Option<String>) -> DocModel {
    let mut headers = frozen_docs(context);
    let package = Package {
        name: context.config.name.value.to_string(),
        version,
        docs: headers.package.take(),
    };

    let index = Index::of(context);
    let mut protocols = inspect::protocols(context)
        .into_iter()
        .filter(|p| !p.dependency)
        .collect::<Vec<_>>();

    // Every compiled schema, the package's and what it reaches: a type's
    // names resolve into a dependency's or `std`'s.
    let compiled: Vec<Vec<FrozenUnit>> = context
        .schema_contexts
        .iter()
        .filter_map(|schema| schema.borrow().frozen_schema.borrow().clone())
        .collect();
    let sizing = Sizing {
        formats: size_formats(context, &protocols),
        lookup: FrozenLookup::with_packages(
            compiled.iter().map(Vec::as_slice),
            // The packages the schemas came from: the dependencies', and `std`.
            context
                .schema_contexts
                .iter()
                .filter_map(|schema| schema.borrow().provenance.package().map(str::to_string))
                .chain(std::iter::once(crate::schema::ir::provenance::STD.to_string()))
                .collect::<std::collections::BTreeSet<String>>(),
        ),
    };

    let mut modules = vec![];
    for schema in &context.schema_contexts {
        let schema = schema.borrow();
        if !index.own(&schema.namespace) {
            continue;
        }
        let frozen = schema.frozen_schema.borrow();
        let units = frozen.as_deref().unwrap_or(&[]);
        let path = schema.namespace.join("::");
        let scope = Scope {
            index: &index,
            namespace: path.clone(),
            units,
            sizing: Some(&sizing),
        };
        let units = units
            .iter()
            .filter_map(|unit| {
                let mut unit = scope.unit(unit)?;
                if let Unit::Protocol { name, wire, .. } = &mut unit {
                    let at = protocols
                        .iter()
                        .position(|p| p.schema == path && &p.name == name);
                    *wire = at.map(|at| protocols.remove(at));
                }
                Some(unit)
            })
            .collect();
        modules.push(Module {
            docs: headers.modules.remove(&path),
            path,
            units,
        });
    }

    let own = frozen_schemas(context);
    let others = context
        .schema_contexts
        .iter()
        .filter_map(|schema| {
            let schema = schema.borrow();
            if index.own(&schema.namespace) {
                return None;
            }
            let units = schema.frozen_schema.borrow().clone()?;
            Some((schema.namespace.clone(), units))
        })
        .collect();
    DocModel {
        model_version: DOC_MODEL_VERSION,
        package,
        modules,
        changelog: vec![],
        dependencies: dependencies(&index, &own, others),
    }
}

/// What `own` (the package's own frozen schemas) reaches of `others` (every
/// other compiled schema, by namespace), one [`Dependency`] per package
/// reached.
fn dependencies(
    index: &Index,
    own: &[Vec<FrozenUnit>],
    others: Vec<(Vec<String>, Vec<FrozenUnit>)>,
) -> Vec<Dependency> {
    let all: Vec<Vec<FrozenUnit>> = others.iter().map(|(_, units)| units.clone()).collect();
    let reach = reached_by(&[own], &[&all]);
    let mut packages: BTreeMap<String, Vec<(Vec<String>, Vec<FrozenUnit>)>> = BTreeMap::new();
    for (namespace, units) in others {
        let package = index.split(&namespace).0.to_string();
        packages.entry(package).or_default().push((namespace, units));
    }
    let mut dependencies = vec![];
    for (package, schemas) in packages {
        let all: Vec<Vec<FrozenUnit>> = schemas.iter().map(|(_, units)| units.clone()).collect();
        let kept = within_reach(&all, &reach);
        let modules: Vec<Module> = schemas
            .iter()
            .zip(&kept)
            .filter_map(|((namespace, _), units)| {
                let scope = Scope {
                    index,
                    namespace: namespace.join("::"),
                    units,
                    sizing: None,
                };
                let units: Vec<Unit> = units.iter().filter_map(|u| scope.unit(u)).collect();
                if units.is_empty() {
                    return None;
                }
                Some(Module {
                    path: index.split(namespace).1,
                    docs: None,
                    units,
                })
            })
            .collect();
        if !modules.is_empty() {
            dependencies.push(Dependency { package, modules });
        }
    }
    dependencies
}

/// The names of the dependencies a built version vendored (its root tree's
/// `dep_<name>` entries), for [`model_frozen`] and [`own_frozen_schemas`].
pub fn frozen_dependencies(root: &Tree) -> Vec<String> {
    root.entries
        .iter()
        .filter(|e| e.mode == EntryMode::Tree)
        .filter_map(|e| e.name.strip_prefix("dep_").map(str::to_string))
        .collect()
}

/// Of a built version's frozen schemas (its root tree's, which hold every
/// compiled schema: the package's own, its dependencies' and `std`'s), the
/// package's own, for [`changelog`]. `dependencies` are
/// [`frozen_dependencies`].
pub fn own_frozen_schemas(
    name: &str,
    schemas: &[Vec<FrozenUnit>],
    dependencies: &[String],
) -> Vec<Vec<FrozenUnit>> {
    let index = Index {
        own_name: name.to_string(),
        dependencies: dependencies.to_vec(),
        declared: BTreeMap::new(),
    };
    schemas
        .iter()
        .filter(|units| match frozen_namespace(units) {
            Some(namespace) => index.own(&segments(&namespace)),
            None => true,
        })
        .cloned()
        .collect()
}

fn frozen_namespace(units: &[FrozenUnit]) -> Option<String> {
    units.iter().find_map(|u| match u {
        FrozenUnit::Namespace(ns) => Some(ns.clone()),
        _ => None,
    })
}

fn segments(namespace: &str) -> Vec<String> {
    namespace.split("::").map(str::to_string).collect()
}

/// The documentation of a built version of package `name`: its frozen
/// schemas (each starting with its `Namespace` unit, as
/// [`crate::schema::ir::frozen::cas::blob::load_schema_from_tree`] returns
/// them: the root tree's, which hold its dependencies' and `std`'s too),
/// the names of the dependencies it vendored ([`frozen_dependencies`]), and
/// the headers [`read_docs`] read from it.
///
/// A schema of `std` or of a dependency in `dependencies` isn't one of the
/// package's modules: what the package reaches of it is in
/// [`DocModel::dependencies`]. A built version keeps no source, so
/// protocols have no wire summary (`wire` is `None`), unlike [`model`]'s.
pub fn model_frozen(
    name: &str,
    version: Option<String>,
    schemas: &[Vec<FrozenUnit>],
    dependencies: &[String],
    mut headers: FrozenDocs,
) -> DocModel {
    let namespace = |units: &[FrozenUnit]| frozen_namespace(units);
    let index = Index {
        own_name: name.to_string(),
        dependencies: dependencies.to_vec(),
        declared: schemas
            .iter()
            .filter_map(|units| {
                Some((namespace(units)?, units.iter().filter_map(declared_name).collect()))
            })
            .collect(),
    };
    let mut own = vec![];
    let mut others = vec![];
    for units in schemas {
        match namespace(units) {
            Some(ns) if !index.own(&segments(&ns)) => others.push((segments(&ns), units.clone())),
            _ => own.push(units.clone()),
        }
    }
    let modules = own
        .iter()
        .filter_map(|units| {
            let path = namespace(units)?;
            let scope = Scope {
                index: &index,
                namespace: path.clone(),
                units,
                sizing: None,
            };
            Some(Module {
                docs: headers.modules.remove(&path),
                units: units.iter().filter_map(|u| scope.unit(u)).collect(),
                path,
            })
        })
        .collect();
    let dependencies = self::dependencies(&index, &own, others);
    DocModel {
        model_version: DOC_MODEL_VERSION,
        package: Package {
            name: name.to_string(),
            version,
            docs: headers.package,
        },
        modules,
        changelog: vec![],
        dependencies,
    }
}

/// The model's JSON Schema (draft-07), as committed in
/// `schemas/doc-model.json`.
pub fn json_schema() -> serde_json::Value {
    let schema = schemars::generate::SchemaSettings::draft07()
        .into_generator()
        .into_root_schema_for::<DocModel>();
    let mut value = schema.to_value();
    let object = value.as_object_mut().expect("a root schema is an object");
    object.insert("$id".into(), SCHEMA_ID.into());
    object.insert("title".into(), "Comline documentation model".into());
    value
}

/// Split a docstring into its description and its `@name:` lines.
pub fn parse_docstring(docstring: &str) -> Doc {
    let mut text = vec![];
    let mut params = vec![];
    for line in docstring.lines() {
        let param = line.trim_start().strip_prefix('@').and_then(|rest| {
            let (name, desc) = rest.split_once(':')?;
            let is_name =
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            is_name.then(|| DocParam {
                name: name.to_string(),
                text: desc.trim().to_string(),
            })
        });
        match param {
            Some(param) => params.push(param),
            None => text.push(line),
        }
    }
    let text = text.join("\n").trim().to_string();
    Doc { text, params }
}

fn doc(docstring: &Option<String>) -> Option<Doc> {
    docstring
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map(parse_docstring)
}

/// Every compiled unit name, by schema namespace, and which namespaces are
/// the package's own.
struct Index {
    own_name: String,
    dependencies: Vec<String>,
    /// Namespace (`api`, `billing::api`, `std::validators`) to the names it
    /// declares.
    declared: BTreeMap<String, Vec<String>>,
}

impl Index {
    fn of(context: &ProjectContext) -> Self {
        let mut declared = BTreeMap::new();
        for schema in &context.schema_contexts {
            let schema = schema.borrow();
            let frozen = schema.frozen_schema.borrow();
            let names = frozen
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .filter_map(declared_name)
                .collect();
            declared.insert(schema.namespace.join("::"), names);
        }
        Index {
            own_name: context.config.name.value.to_string(),
            dependencies: context
                .dependency_configs
                .iter()
                .map(|(n, _)| n.clone())
                .collect(),
            declared,
        }
    }

    /// The package a namespace belongs to, and the module within it.
    fn split<'a>(&'a self, namespace: &'a [String]) -> (&'a str, String) {
        match namespace {
            [first, rest @ ..]
                if !rest.is_empty() && (first == "std" || self.dependencies.contains(first)) =>
            {
                (first, rest.join("::"))
            }
            _ => (&self.own_name, namespace.join("::")),
        }
    }

    fn own(&self, namespace: &[String]) -> bool {
        self.split(namespace).0 == self.own_name
    }

    /// The unit `name` in the namespace `namespace`, if it declares one.
    fn find(&self, namespace: &str, name: &str) -> Option<UnitRef> {
        let names = self.declared.get(namespace)?;
        if !names.iter().any(|n| n == name) {
            return None;
        }
        let segments: Vec<String> = namespace.split("::").map(str::to_string).collect();
        let (package, schema) = self.split(&segments);
        Some(UnitRef {
            package: package.to_string(),
            schema,
            name: name.to_string(),
        })
    }

    /// A `::` path (`types::User`, `app::types::User`, `std::x::Y`).
    fn path(&self, path: &str) -> Option<UnitRef> {
        let (namespace, name) = path.rsplit_once("::")?;
        self.find(namespace, name).or_else(|| {
            let local = namespace.strip_prefix(&self.own_name)?.strip_prefix("::")?;
            self.find(local, name)
        })
    }
}

fn declared_name(unit: &FrozenUnit) -> Option<String> {
    match unit {
        FrozenUnit::Struct(unit_items::Struct { name, .. })
        | FrozenUnit::Enum(unit_items::Enum { name, .. })
        | FrozenUnit::Protocol(unit_items::Protocol { name, .. })
        | FrozenUnit::Validator(unit_items::Validator { name, .. })
        | FrozenUnit::Constant(unit_items::Constant { name, .. })
        | FrozenUnit::TypeAlias(unit_items::TypeAlias { name, .. }) => Some(name.clone()),
        FrozenUnit::Error(unit_items::Error {
            name,
            imported_from: None,
            ..
        }) => Some(name.clone()),
        _ => None,
    }
}

/// One schema, while its units are documented.
struct Scope<'a> {
    index: &'a Index,
    /// The schema's namespace, `::`-joined.
    namespace: String,
    units: &'a [FrozenUnit],
    /// What the package's types take in its formats, where the model has it:
    /// not for a dependency's modules or a built version's.
    sizing: Option<&'a Sizing<'a>>,
}

/// The formats the documented package's protocols use that have size rules,
/// and the names its types resolve through, for [`SizeRange`].
struct Sizing<'a> {
    formats: Vec<(&'static str, &'static size::Sizes)>,
    lookup: FrozenLookup<'a>,
}

impl Sizing<'_> {
    /// What `ty`, written in the schema `namespace`, takes in each format.
    fn of(&self, ty: &TypeRef, namespace: &str) -> Vec<SizeRange> {
        let Some(scope) = self.lookup.scope_of(namespace) else {
            return vec![];
        };
        self.formats
            .iter()
            .filter_map(|(format, rules)| {
                let range = size::range(ty, rules, &self.lookup, scope)?;
                Some(SizeRange {
                    format: format.to_string(),
                    min: range.min,
                    max: range.max,
                    upper_bound: range.upper_bound,
                })
            })
            .collect()
    }
}

/// The official formats with size rules that the package's own protocols use,
/// in the order they are first used; the package's default format where it
/// has no protocol.
fn size_formats(
    context: &ProjectContext,
    protocols: &[ProtocolSummary],
) -> Vec<(&'static str, &'static size::Sizes)> {
    let mut names: Vec<&str> = protocols.iter().map(|p| p.format.value.as_str()).collect();
    if names.is_empty() {
        let config = context.config_frozen.as_deref().unwrap_or(&[]);
        names.push(crate::package::config::ir::frozen::wire_format(config));
    }
    let mut formats: Vec<(&'static str, &'static size::Sizes)> = vec![];
    for name in names {
        let Some(wire_entry) = comline_catalog::resolve(name) else {
            continue;
        };
        if let Some(rules) = wire_entry.sizes {
            if !formats.iter().any(|(id, _)| *id == wire_entry.id) {
                formats.push((wire_entry.id, rules));
            }
        }
    }
    formats
}

impl Scope<'_> {
    /// What `ty` takes in each of the package's formats.
    fn sizes(&self, ty: &TypeRef) -> Vec<SizeRange> {
        self.sizing.map(|s| s.of(ty, &self.namespace)).unwrap_or_default()
    }

    /// What `name`, written in this schema, names.
    fn resolve(&self, name: &str) -> Option<UnitRef> {
        if name.contains("::") {
            return self.index.path(name);
        }
        if let Some(found) = self.index.find(&self.namespace, name) {
            return Some(found);
        }
        Import::in_order(self.units).into_iter().find_map(|Import { path, alias }| {
            if let Some(glob) = path.strip_suffix("::*") {
                return self
                    .index
                    .find(glob, name)
                    .or_else(|| self.index.path(&format!("{glob}::{name}")));
            }
            let (_, last) = path.rsplit_once("::").unwrap_or(("", path));
            if alias.unwrap_or(last) != name {
                return None;
            }
            self.index.path(path)
        })
    }

    fn ty(&self, ty: &TypeRef) -> Type {
        match ty {
            TypeRef::Primitive(p) => Type::Primitive {
                name: p.to_string(),
            },
            TypeRef::Named(name) => Type::Named {
                name: name.clone(),
                target: self.resolve(name),
            },
            TypeRef::Array { element, length, max } => Type::Array {
                element: Box::new(self.ty(element)),
                length: *length,
                max: *max,
            },
            TypeRef::Union(members) => Type::Union {
                members: members.iter().map(|m| self.ty(m)).collect(),
            },
            TypeRef::Unit => Type::Unit,
        }
    }

    fn field(&self, unit: &FrozenUnit) -> Option<Field> {
        let FrozenUnit::Field(unit_items::Field {
            docstring,
            parameters,
            optional,
            name,
            ty,
            default,
            ..
        }) = unit
        else {
            return None;
        };
        Some(Field {
            name: name.clone(),
            docs: doc(docstring),
            annotations: annotations(parameters),
            ty: self.ty(ty),
            optional: *optional,
            default: default.as_ref().map(ToString::to_string),
        })
    }

    fn fields(&self, units: &[FrozenUnit]) -> Vec<Field> {
        units.iter().filter_map(|u| self.field(u)).collect()
    }

    /// The error at `ordinal` in this schema's error space.
    fn thrown(&self, ordinal: u16) -> Type {
        let error = self.units.iter().find_map(|u| match u {
            FrozenUnit::Error(unit_items::Error {
                ordinal: o,
                name,
                imported_from,
                ..
            }) if *o == ordinal => Some((name, imported_from)),
            _ => None,
        });
        match error {
            Some((name, None)) => Type::Named {
                name: name.clone(),
                target: self.resolve(name),
            },
            Some((name, Some(from))) => Type::Named {
                name: name.clone(),
                target: self.index.find(from, name).or_else(|| self.resolve(name)),
            },
            None => Type::Named {
                name: format!("#{ordinal}"),
                target: None,
            },
        }
    }

    fn unit(&self, unit: &FrozenUnit) -> Option<Unit> {
        Some(match unit {
            FrozenUnit::Struct(unit_items::Struct {
                docstring,
                parameters,
                name,
                fields,
                ..
            }) => Unit::Struct {
                name: name.clone(),
                docs: doc(docstring),
                annotations: annotations(parameters),
                fields: self.fields(fields),
                sizes: self.sizes(&TypeRef::Named(name.clone())),
            },
            FrozenUnit::Enum(unit_items::Enum {
                docstring,
                name,
                variants,
                ..
            }) => Unit::Enum {
                name: name.clone(),
                docs: doc(docstring),
                variants: variants
                    .iter()
                    .filter_map(|v| match v {
                        FrozenUnit::EnumVariant(name, _) => Some(name.clone()),
                        _ => None,
                    })
                    .collect(),
                sizes: self.sizes(&TypeRef::Named(name.clone())),
            },
            FrozenUnit::Protocol(unit_items::Protocol {
                docstring,
                parameters,
                name,
                functions,
                ..
            }) => Unit::Protocol {
                name: name.clone(),
                docs: doc(&Some(docstring.clone())),
                annotations: annotations(parameters),
                functions: functions
                    .iter()
                    .filter_map(|f| {
                        let FrozenUnit::Function(unit_items::Function {
                            docstring,
                            parameters,
                            name,
                            arguments,
                            _return,
                            throws,
                            ..
                        }) = f
                        else {
                            return None;
                        };
                        Some(Function {
                            name: name.clone(),
                            docs: doc(&Some(docstring.clone())),
                            annotations: annotations(parameters),
                            arguments: arguments
                                .iter()
                                .map(|a| Argument {
                                    name: a.name.clone(),
                                    ty: self.ty(&a.ty),
                                    sizes: self.sizes(&a.ty),
                                })
                                .collect(),
                            returns: _return.as_ref().map(|t| self.ty(t)),
                            returns_sizes: _return.as_ref().map(|t| self.sizes(t)).unwrap_or_default(),
                            throws: throws.iter().map(|o| self.thrown(*o)).collect(),
                        })
                    })
                    .collect(),
                wire: None,
            },
            FrozenUnit::Error(unit_items::Error {
                docstring,
                parameters,
                ordinal,
                imported_from: None,
                name,
                message,
                fields,
                ..
            }) => Unit::Error {
                name: name.clone(),
                docs: doc(docstring),
                annotations: annotations(parameters),
                ordinal: *ordinal,
                message: message.clone(),
                fields: self.fields(fields),
            },
            FrozenUnit::Validator(unit_items::Validator {
                docstring,
                properties,
                name,
                targets,
                expression_block,
                ..
            }) => Unit::Validator {
                name: name.clone(),
                docs: doc(docstring),
                annotations: annotations(properties),
                targets: targets.iter().map(|t| self.ty(t)).collect(),
                params: self.fields(properties),
                asserts: match expression_block.as_ref() {
                    FrozenUnit::ExpressionBlock { asserts } => asserts
                        .iter()
                        .filter_map(|a| match a {
                            FrozenUnit::Assert(unit_items::Assert {
                                condition, message, ..
                            }) => Some(Assert {
                                condition: condition.clone(),
                                message: message.clone(),
                            }),
                            _ => None,
                        })
                        .collect(),
                    _ => vec![],
                },
            },
            FrozenUnit::Constant(unit_items::Constant {
                docstring,
                name,
                ty,
                value,
                ..
            }) => Unit::Constant {
                name: name.clone(),
                docs: doc(docstring),
                ty: self.ty(ty),
                value: value.as_ref().map(ToString::to_string),
            },
            FrozenUnit::TypeAlias(unit_items::TypeAlias {
                docstring,
                parameters,
                name,
                target,
                ..
            }) => Unit::TypeAlias {
                name: name.clone(),
                docs: doc(docstring),
                annotations: annotations(parameters),
                target: self.ty(target),
                sizes: self.sizes(&TypeRef::Named(name.clone())),
            },
            FrozenUnit::Settings(unit_items::Settings {
                docstring,
                name,
                values,
                ..
            }) => {
                let mut entries = vec![];
                flatten("", values, &mut entries);
                Unit::Settings {
                    name: name.clone(),
                    docs: doc(docstring),
                    values: entries,
                }
            }
            _ => return None,
        })
    }
}

fn flatten(prefix: &str, dict: &SettingsDict, out: &mut Vec<SettingsEntry>) {
    for (key, value) in &dict.0 {
        let key = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match value {
            SettingsValue::Dict(inner) => flatten(&key, inner, out),
            value => out.push(SettingsEntry {
                key,
                value: value.to_string(),
            }),
        }
    }
}

/// A unit's annotations, as written. `@validators = [...]` is one entry per
/// validator; what `@unverified` gives up is in the protocol's `wire`.
fn annotations(parameters: &[FrozenUnit]) -> Vec<Annotation> {
    parameters
        .iter()
        .filter_map(|p| match p {
            // Where each guarantee was acknowledged is the protocol's `wire`'s.
            FrozenUnit::Property { name, .. } if name == crate::schema::ir::unverified::SCOPES_KEY => None,
            FrozenUnit::Property { name, value } => Some(Annotation {
                key: name.clone(),
                value: (!value.is_marker()).then(|| value.source_text()),
            }),
            FrozenUnit::Deprecated(value) => Some(Annotation {
                key: "deprecated".to_string(),
                value: match value {
                    DeprecatedValue::False => Some("false".to_string()),
                    DeprecatedValue::True => None,
                    DeprecatedValue::Message(m) => Some(format!("{m:?}")),
                    DeprecatedValue::Malformed(m) => Some(m.clone()),
                },
            }),
            FrozenUnit::ValidatorRef(unit_items::ValidatorRef { name, args, .. }) => {
                let args: Vec<String> = args
                    .iter()
                    .filter_map(|a| match a {
                        FrozenUnit::Property { name, value } => {
                            Some(format!("{name} = {}", value.source_text()))
                        }
                        _ => None,
                    })
                    .collect();
                Some(Annotation {
                    key: "validators".to_string(),
                    value: Some(format!("{name}({})", args.join(", "))),
                })
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::ir::unverified::WireEntries;
    use std::path::{Path, PathBuf};

    const CONFIG: &str = "//! A small package for testing the documentation model.\n\
        //!\n//! Second paragraph.\ncongregation shop\nspecification_version = 1\nsettings = {\n    bounds = {\n        string = {\n            max = 256\n        }\n        array = {\n            max = 1024\n        }\n    }\n}\n";

    const TYPES: &str = "//! Shared types.\n\n\
        /// Who buys.\n\
        /// @id: unique per shop\n\
        struct Customer {\n    /// The customer's id.\n    id: u64\n    @deprecated = \"use email\"\n    name: string\n    optional email: string\n}\n\n\
        /// How an order is paid.\nenum Payment {\n    Card\n    Cash\n}\n\n\
        /// The longest name.\nconst MAX_NAME: u32 = 64\n\n\
        type CustomerId = u64\n";

    const API: &str = "//! The shop's API.\n\n\
        use package::types::Customer\n\
        use package::types::Payment\n\n\
        /// Not in stock.\nerror OutOfStock {\n    message = f\"{item} is out of stock\"\n    item: string\n}\n\n\
        /// One order.\nstruct Order {\n    customer: Customer\n    payments: Payment[]\n    lines: union(u32 string)\n}\n\n\
        /// Orders things.\nprotocol Orders {\n    \
        /// Place an order.\n    /// @order: what to place\n    \
        function place(order: Order) -> u64 ! OutOfStock;\n    \
        function ping();\n}\n";

    fn package(dir: &Path, types: &str) -> PathBuf {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("config.idp"), CONFIG).unwrap();
        std::fs::write(dir.join("src/types.ids"), types).unwrap();
        std::fs::write(dir.join("src/api.ids"), API).unwrap();
        dir.to_path_buf()
    }

    fn unit<'a>(model: &'a DocModel, module: &str, name: &str) -> &'a Unit {
        let module = model.modules.iter().find(|m| m.path == module).unwrap();
        module
            .units
            .iter()
            .find(|u| match u {
                Unit::Struct { name: n, .. }
                | Unit::Enum { name: n, .. }
                | Unit::Protocol { name: n, .. }
                | Unit::Error { name: n, .. }
                | Unit::Validator { name: n, .. }
                | Unit::Constant { name: n, .. }
                | Unit::TypeAlias { name: n, .. } => n == name,
                Unit::Settings { name: n, .. } => n.as_deref() == Some(name),
            })
            .unwrap_or_else(|| panic!("no `{name}` in {module:?}"))
    }

    fn named(name: &str, schema: &str) -> Type {
        Type::Named {
            name: name.to_string(),
            target: Some(UnitRef {
                package: "shop".into(),
                schema: schema.into(),
                name: name.into(),
            }),
        }
    }

    #[test]
    fn documents_the_package_its_modules_and_units() {
        let tmp = tempfile::tempdir().unwrap();
        let context =
            crate::package::build::compile_package(&package(&tmp.path().join("shop"), TYPES))
                .unwrap();
        let model = model(&context, Some("0.1.0".into()));

        assert_eq!(model.model_version, DOC_MODEL_VERSION);
        assert_eq!(model.package.name, "shop");
        assert_eq!(model.package.version.as_deref(), Some("0.1.0"));
        assert_eq!(
            model.package.docs.as_deref(),
            Some("A small package for testing the documentation model.\n\nSecond paragraph.")
        );
        let mut paths: Vec<&str> = model.modules.iter().map(|m| m.path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, ["api", "types"], "std isn't the package's");
        let types = model.modules.iter().find(|m| m.path == "types").unwrap();
        assert_eq!(types.docs.as_deref(), Some("Shared types."));

        let Unit::Struct { docs, fields, .. } = unit(&model, "types", "Customer") else {
            panic!()
        };
        let docs = docs.as_ref().unwrap();
        assert_eq!(docs.text, "Who buys.");
        assert_eq!(
            docs.params,
            [DocParam {
                name: "id".into(),
                text: "unique per shop".into()
            }]
        );
        assert_eq!(fields[0].docs.as_ref().unwrap().text, "The customer's id.");
        assert_eq!(fields[0].ty, Type::Primitive { name: "u64".into() });
        assert_eq!(
            fields[1].annotations,
            [Annotation {
                key: "deprecated".into(),
                value: Some("\"use email\"".into())
            }]
        );
        assert!(fields[2].optional);

        let Unit::Enum { variants, .. } = unit(&model, "types", "Payment") else {
            panic!()
        };
        assert_eq!(variants, &["Card", "Cash"]);
        let Unit::Constant { ty, value, .. } = unit(&model, "types", "MAX_NAME") else {
            panic!()
        };
        assert_eq!(
            (ty, value.as_deref()),
            (&Type::Primitive { name: "u32".into() }, Some("64"))
        );
        assert!(matches!(
            unit(&model, "types", "CustomerId"),
            Unit::TypeAlias { .. }
        ));

        // A name from another module carries where it's declared.
        let Unit::Struct { fields, .. } = unit(&model, "api", "Order") else {
            panic!()
        };
        assert_eq!(fields[0].ty, named("Customer", "types"));
        assert_eq!(
            fields[1].ty,
            Type::Array {
                element: Box::new(named("Payment", "types")),
                length: None,
                max: Some(1024)
            }
        );
        assert!(matches!(&fields[2].ty, Type::Union { members } if members.len() == 2));

        let Unit::Error {
            message,
            ordinal,
            fields,
            ..
        } = unit(&model, "api", "OutOfStock")
        else {
            panic!()
        };
        assert_eq!(
            (message.as_str(), *ordinal, fields.len()),
            ("{item} is out of stock", 0, 1)
        );

        let Unit::Protocol {
            docs,
            functions,
            wire,
            ..
        } = unit(&model, "api", "Orders")
        else {
            panic!()
        };
        assert_eq!(docs.as_ref().unwrap().text, "Orders things.");
        let [place, ping] = functions.as_slice() else {
            panic!()
        };
        let place_docs = place.docs.as_ref().unwrap();
        assert_eq!(place_docs.text, "Place an order.");
        assert_eq!(
            place_docs.params,
            [DocParam {
                name: "order".into(),
                text: "what to place".into()
            }]
        );
        assert_eq!(place.arguments[0].ty, named("Order", "api"));
        assert_eq!(place.returns, Some(Type::Primitive { name: "u64".into() }));
        assert_eq!(place.throws, [named("OutOfStock", "api")]);
        assert_eq!((ping.docs.as_ref(), ping.returns.as_ref()), (None, None));
        let wire = wire.as_ref().unwrap();
        assert_eq!(
            (wire.schema.as_str(), wire.name.as_str()),
            ("api", "Orders")
        );

        // It round-trips through JSON.
        let json = serde_json::to_value(&model).unwrap();
        assert!(json["modules"][0]["units"][0]["kind"].is_string());
        let back: DocModel = serde_json::from_value(json).unwrap();
        assert_eq!(back, model);
    }

    fn range(format: &str, min: u64, max: u64) -> Vec<SizeRange> {
        vec![SizeRange {
            format: format.into(),
            min,
            max: Some(max),
            upper_bound: false,
        }]
    }

    fn sizes_of<'a>(model: &'a DocModel, module: &str, name: &str) -> &'a [SizeRange] {
        match unit(model, module, name) {
            Unit::Struct { sizes, .. }
            | Unit::Enum { sizes, .. }
            | Unit::TypeAlias { sizes, .. } => sizes,
            other => panic!("{other:?} has no sizes"),
        }
    }

    #[test]
    fn documents_what_each_type_takes_in_the_packages_format() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = package(&tmp.path().join("shop"), TYPES);
        let context = crate::package::build::compile_package(&dir).unwrap();
        let packed = model(&context, None);

        // `comline.packed@1`, the default: `Customer` is a `u64`, a string of at most
        // 256 characters (1 to 1026 bytes) and an optional one (1 to 1027).
        assert_eq!(sizes_of(&packed, "types", "Customer"), range("comline.packed@1", 10, 2061));
        assert_eq!(sizes_of(&packed, "types", "Payment"), range("comline.packed@1", 1, 1));
        assert_eq!(sizes_of(&packed, "types", "CustomerId"), range("comline.packed@1", 8, 8));
        // An order holds a `union`, which no format says the size of.
        assert!(sizes_of(&packed, "api", "Order").is_empty());

        let Unit::Protocol { functions, .. } = unit(&packed, "api", "Orders") else {
            panic!()
        };
        let [place, ping] = functions.as_slice() else {
            panic!()
        };
        assert!(place.arguments[0].sizes.is_empty());
        assert_eq!(place.returns_sizes, range("comline.packed@1", 8, 8));
        assert!(ping.returns_sizes.is_empty());

        // The format the package's protocols use is the one shown.
        let config = format!("{CONFIG}wire = {{ format = \"json@1\" }}\n");
        let json = tmp.path().join("json").join("shop");
        std::fs::create_dir_all(json.join("src")).unwrap();
        std::fs::write(json.join("config.idp"), config).unwrap();
        std::fs::write(json.join("src/types.ids"), TYPES).unwrap();
        std::fs::write(json.join("src/api.ids"), API).unwrap();
        let context = crate::package::build::compile_package(&json).unwrap();
        let json_model = model(&context, None);
        assert_eq!(sizes_of(&json_model, "types", "Customer"), range("json@1", 29, 3120));

        // In the JSON, a size has its format, least and most; a type with none
        // has no `sizes` at all.
        let value = serde_json::to_value(&json_model).unwrap();
        let customer = &value["modules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["path"] == "types")
            .unwrap()["units"][0];
        assert_eq!(customer["sizes"][0], serde_json::json!({ "format": "json@1", "min": 29, "max": 3120 }));
        let order = &value["modules"].as_array().unwrap().iter().find(|m| m["path"] == "api").unwrap()["units"];
        assert!(order
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["name"] == "Order" && u.get("sizes").is_none()));
    }

    #[test]
    fn a_changelog_between_two_versions() {
        let tmp = tempfile::tempdir().unwrap();
        let old = crate::package::build::compile_package(&package(&tmp.path().join("shop"), TYPES))
            .unwrap();
        let changed = TYPES
            .replace(
                "    optional email: string\n",
                "    optional email: string\n    optional phone: string\n",
            )
            .replace("    Cash\n", "");
        let new =
            crate::package::build::compile_package(&package(&tmp.path().join("shop2"), &changed))
                .unwrap();

        let log = changelog(
            "0.1.0",
            (&frozen_schemas(&old), &frozen_config(&old), &WireEntries::of(&old)),
            "0.2.0",
            (&frozen_schemas(&new), &frozen_config(&new), &WireEntries::of(&new)),
        );
        assert_eq!((log.from.as_str(), log.to.as_str()), ("0.1.0", "0.2.0"));
        // Under core's default format (`comline.packed@1`: fields by position, an
        // unknown field rejected), an optional field is breaking too.
        let breaking: Vec<_> = log.breaking.iter().map(|e| e.change.clone()).collect();
        assert_eq!(
            breaking,
            [
                BreakingChange::AddedOptionalField {
                    type_name: "Customer".into(),
                    field_name: "phone".into(),
                    field_type: "char[max 256]".into(),
                },
                BreakingChange::RemovedEnumVariant {
                    enum_name: "Payment".into(),
                    variant: "Cash".into()
                },
            ]
        );
        assert!(!log.features.iter().any(|f| matches!(f.change, NewFeature::AddedField { .. })));
        // Each entry carries the IDL it's about: an addition only its new
        // line, a removal only its old one.
        assert_eq!(
            (log.breaking[0].old.as_deref(), log.breaking[0].new.as_deref()),
            (None, Some("optional phone: char[max 256]"))
        );
        assert_eq!(
            (log.breaking[1].old.as_deref(), log.breaking[1].new.as_deref()),
            (Some("Cash"), None)
        );

        let mut model = model(&new, Some("0.2.0".into()));
        model.changelog.push(log);
        let json = serde_json::to_value(&model).unwrap();
        assert_eq!(
            json["changelog"][0]["breaking"][1]["kind"],
            "removed_enum_variant"
        );
        assert_eq!(json["changelog"][0]["breaking"][1]["old"], "Cash");
        assert!(json["changelog"][0]["breaking"][1].get("new").is_none());
        let back: DocModel = serde_json::from_value(json).unwrap();
        assert_eq!(back, model);
    }

    /// The changelog applies the package's own `wire`, as `comline diff`
    /// does (core#157): under `json@1` (fields by name, an unknown field
    /// ignored) an optional field added is a feature, not a break.
    #[test]
    fn a_changelog_follows_the_package_wire_format() {
        let tmp = tempfile::tempdir().unwrap();
        let json_package = |dir: &Path, types: &str| {
            let dir = package(dir, types);
            std::fs::write(
                dir.join("config.idp"),
                format!("{CONFIG}wire = {{ format = \"json@1\" }}\n"),
            )
            .unwrap();
            crate::package::build::compile_package(&dir).unwrap()
        };
        let old = json_package(&tmp.path().join("shop"), TYPES);
        let new = json_package(
            &tmp.path().join("shop2"),
            &TYPES.replace(
                "    optional email: string\n",
                "    optional email: string\n    optional phone: string\n",
            ),
        );
        let log = changelog(
            "0.1.0",
            (&frozen_schemas(&old), &frozen_config(&old), &WireEntries::of(&old)),
            "0.2.0",
            (&frozen_schemas(&new), &frozen_config(&new), &WireEntries::of(&new)),
        );
        assert!(log.breaking.is_empty(), "{:?}", log.breaking);
        assert!(
            log.features.iter().any(|f| matches!(
                &f.change,
                NewFeature::AddedField { type_name, field_name, .. }
                    if type_name == "Customer" && field_name == "phone"
            )),
            "{:?}",
            log.features
        );

        // Without the config, core's default format makes it a break.
        let defaults = changelog(
            "0.1.0",
            (&frozen_schemas(&old), &[], &WireEntries::default()),
            "0.2.0",
            (&frozen_schemas(&new), &[], &WireEntries::default()),
        );
        assert!(defaults
            .breaking
            .iter()
            .any(|e| matches!(e.change, BreakingChange::AddedOptionalField { .. })));
    }

    /// A bare name is what its `use` names, whatever else has the name in a
    /// schema brought in before it: for the link, and for the size.
    #[test]
    fn a_bare_name_is_the_item_its_use_names() {
        let tmp = tempfile::tempdir().unwrap();
        for uses in [
            "use package::types\nuse package::people::Customer",
            "use package::people::Customer\nuse package::types",
            "use package::types::*\nuse package::people::Customer",
        ] {
            let dir = package(&tmp.path().join("shop"), TYPES);
            std::fs::write(dir.join("src/people.ids"), "struct Customer {\n    age: u8\n}\n").unwrap();
            let web = format!("{uses}\n\nstruct Call {{\n    from: Customer\n}}\n");
            std::fs::write(dir.join("src/web.ids"), web).unwrap();
            let context = crate::package::build::compile_package(&dir).unwrap();
            let model = model(&context, None);
            let Unit::Struct { fields, .. } = unit(&model, "web", "Call") else { panic!() };
            assert_eq!(fields[0].ty, named("Customer", "people"), "{uses}");
            assert_eq!(sizes_of(&model, "web", "Call"), range("comline.packed@1", 1, 1), "{uses}");
        }
    }

    /// Only what the package reaches of `std` is listed, apart from its
    /// own modules, and a type from it points there.
    #[test]
    fn dependencies_hold_only_what_the_package_reaches() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = package(&tmp.path().join("shop"), TYPES);
        std::fs::write(
            dir.join("src/web.ids"),
            "use std::http::Request\n\nstruct Call {\n    request: Request\n}\n",
        )
        .unwrap();
        let context = crate::package::build::compile_package(&dir).unwrap();
        let model = model(&context, None);

        let mut paths: Vec<&str> = model.modules.iter().map(|m| m.path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, ["api", "types", "web"]);
        assert_eq!(model.dependencies.len(), 1, "{:?}", model.dependencies);
        let std = &model.dependencies[0];
        assert_eq!(std.package, "std");
        let modules: Vec<&str> = std.modules.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(modules, ["http"], "std::validators isn't reached");
        let names: Vec<&str> = std.modules[0]
            .units
            .iter()
            .filter_map(|u| match u {
                Unit::Struct { name, .. } | Unit::Enum { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert!(names.contains(&"Request"), "{names:?}");
        assert!(!names.contains(&"Response"), "{names:?}");
        let Unit::Struct { fields, .. } = unit(&model, "web", "Call") else { panic!() };
        assert_eq!(
            fields[0].ty,
            Type::Named {
                name: "Request".into(),
                target: Some(UnitRef { package: "std".into(), schema: "http".into(), name: "Request".into() }),
            }
        );

        // A built version's frozen schemas hold std's too: they aren't its
        // modules either.
        let all: Vec<Vec<FrozenUnit>> = context
            .schema_contexts
            .iter()
            .filter_map(|s| s.borrow().frozen_schema.borrow().clone())
            .collect();
        let frozen = model_frozen("shop", None, &all, &[], FrozenDocs::default());
        let mut paths: Vec<&str> = frozen.modules.iter().map(|m| m.path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, ["api", "types", "web"]);
        assert_eq!(frozen.dependencies, model.dependencies);
        assert_eq!(own_frozen_schemas("shop", &all, &[]), frozen_schemas(&context));

        let json = serde_json::to_value(&model).unwrap();
        let back: DocModel = serde_json::from_value(json).unwrap();
        assert_eq!(back, model);
    }

    /// A dependency's protocol is listed with the errors it throws, which its
    /// functions name and link to.
    #[cfg(feature = "deps")]
    #[test]
    fn a_dependencys_protocol_is_listed_with_what_it_throws() {
        let tmp = tempfile::tempdir().unwrap();
        let rules = tmp.path().join("rules");
        std::fs::create_dir_all(rules.join("src")).unwrap();
        std::fs::write(rules.join("config.idp"), CONFIG.replace("congregation shop", "congregation rules")).unwrap();
        std::fs::write(
            rules.join("src/checks.ids"),
            "error Refused {\n    message = \"refused\"\n}\n\nerror Unused {\n    message = \"unused\"\n}\n\nprotocol Checks {\n    function check(id: u64) ! Refused;\n}\n",
        )
        .unwrap();
        let dir = package(&tmp.path().join("shop"), TYPES);
        let config = format!("{CONFIG}dependencies = {{\n    rules = {{ path = \"../rules\" }}\n}}\n");
        std::fs::write(dir.join("config.idp"), config).unwrap();
        std::fs::write(dir.join("src/web.ids"), "use rules::checks::Checks\n").unwrap();
        let context = crate::package::build::compile_package(&dir).unwrap();
        let model = model(&context, None);

        let [dependency] = model.dependencies.as_slice() else { panic!("{:?}", model.dependencies) };
        let mut names = vec![];
        let mut thrown = vec![];
        for unit in &dependency.modules[0].units {
            match unit {
                Unit::Error { name, .. } => names.push(name.as_str()),
                Unit::Protocol { functions, .. } => thrown.extend(functions.iter().flat_map(|f| &f.throws)),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(names, ["Refused"]);
        let refused = UnitRef { package: "rules".into(), schema: "checks".into(), name: "Refused".into() };
        assert_eq!(thrown, [&Type::Named { name: "Refused".into(), target: Some(refused) }]);
    }

    #[test]
    fn a_changelog_span_defaults_to_a_step() {
        let log: Changelog = serde_json::from_value(serde_json::json!({
            "from": "0.1.0", "to": "0.2.0", "breaking": [], "features": [], "modifications": []
        }))
        .unwrap();
        assert_eq!(log.span, ChangelogSpan::Step);
        assert!(serde_json::to_value(&log).unwrap().get("span").is_none());
        let release = Changelog { span: ChangelogSpan::Release, ..log };
        assert_eq!(serde_json::to_value(&release).unwrap()["span"], "release");
    }

    /// The IDL lines of a changed signature, an added function, a changed
    /// constant and a docstring change, which has none.
    #[test]
    fn changelog_entries_carry_their_idl_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let old = crate::package::build::compile_package(&package(&tmp.path().join("shop"), TYPES))
            .unwrap();
        let dir = package(
            &tmp.path().join("shop2"),
            &TYPES
                .replace("const MAX_NAME: u32 = 64", "const MAX_NAME: u32 = 80")
                .replace("/// How an order is paid.", "/// How it's paid."),
        );
        let api = API
            .replace("function place(order: Order) -> u64", "function place(order: Order, rush: bool) -> u64")
            .replace("    function ping();\n", "    function ping();\n    function cancel(id: u64) -> bool;\n");
        std::fs::write(dir.join("src/api.ids"), api).unwrap();
        let new = crate::package::build::compile_package(&dir).unwrap();
        let log = changelog(
            "0.1.0",
            (&frozen_schemas(&old), &frozen_config(&old), &WireEntries::of(&old)),
            "0.2.0",
            (&frozen_schemas(&new), &frozen_config(&new), &WireEntries::of(&new)),
        );
        let all: Vec<(String, Option<String>, Option<String>)> = log
            .breaking
            .iter()
            .map(|e| (serde_json::to_value(&e.change).unwrap()["kind"].as_str().unwrap().to_string(), e.old.clone(), e.new.clone()))
            .chain(log.features.iter().map(|e| (serde_json::to_value(&e.change).unwrap()["kind"].as_str().unwrap().to_string(), e.old.clone(), e.new.clone())))
            .chain(log.modifications.iter().map(|e| (serde_json::to_value(&e.change).unwrap()["kind"].as_str().unwrap().to_string(), e.old.clone(), e.new.clone())))
            .collect();
        let find = |kind: &str| all.iter().find(|(k, ..)| k == kind).unwrap_or_else(|| panic!("no {kind} in {all:?}"));
        let some = |s: &str| Some(s.to_string());
        let signature = find("changed_function_signature");
        assert_eq!(
            (&signature.1, &signature.2),
            (
                &some("function place(order: Order) -> u64 ! OutOfStock;"),
                &some("function place(order: Order, rush: bool) -> u64 ! OutOfStock;")
            )
        );
        assert_eq!(find("added_function").1, None);
        assert_eq!(find("added_function").2, some("function cancel(id: u64) -> bool;"));
        let constant = find("changed_constant_value");
        assert_eq!((&constant.1, &constant.2), (&some("const MAX_NAME: u32 = 64"), &some("const MAX_NAME: u32 = 80")));
        let doc = find("docstring_changed");
        assert_eq!((&doc.1, &doc.2), (&None, &None));
    }

    #[test]
    fn docstring_params() {
        let doc = parse_docstring(
            "Send it.\n@message: the message\nReturns whether it went.\n@ not a param",
        );
        assert_eq!(
            doc.text,
            "Send it.\nReturns whether it went.\n@ not a param"
        );
        assert_eq!(
            doc.params,
            [DocParam {
                name: "message".into(),
                text: "the message".into()
            }]
        );
    }

    fn schema_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../schemas/doc-model.json")
    }

    /// `schemas/doc-model.json` is generated from these types. Regenerate it
    /// with `COMLINE_BLESS=1 cargo test -p comline-core --lib doc::tests`.
    #[test]
    fn the_committed_schema_matches_the_types() {
        let generated = serde_json::to_string_pretty(&json_schema()).unwrap() + "\n";
        let path = schema_path();
        if std::env::var_os("COMLINE_BLESS").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &generated).unwrap();
            return;
        }
        let committed = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            committed == generated,
            "{} is out of date with comline_core::doc - regenerate it with \
             `COMLINE_BLESS=1 cargo test -p comline-core --lib doc::tests`",
            path.display()
        );
    }
}
