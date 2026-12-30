//! What a [`Manifest`] becomes in a frozen version.
//!
//! What each key accepts is [`manifest`](crate::package::config::manifest)'s;
//! here is only what is stored for it, and what takes more than the file to
//! judge: a declared wire entry's profile and vectors.

// Standard Uses
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

// Crate Uses
use crate::diagnostics::{Diagnostic, DiagnosticCode};
use crate::package::config::idl::grammar::Assignment;
use crate::package::config::ir::context::{Origin, ProjectContext};
use crate::package::config::ir::frozen::{Dependency, FrozenUnit, LanguageDetails};
use crate::package::config::manifest::read::{At, Read, Span};
use crate::package::config::manifest::{self, Declaration, Handshake, Manifest, PackageId, Registry, Settings, Unverified};
use crate::schema::ir::compiler::settings::conformance::check_settings_conformance;
use crate::schema::ir::frozen::unit::ConfigValue;
use crate::settings::SettingsDict;
use crate::wire::{self, Profile};

// External Uses
use comline_catalog::fact;
use comline_core_stdlib::OFFICIAL;
use rust_sitter::Spanned;

pub const INVALID_SETTINGS: DiagnosticCode = DiagnosticCode::error("config::invalid-settings");

/// The units of `manifest`, in the order its keys are written: a frozen
/// version's hash depends on it.
///
/// `adopted` is the settings a `settings = <dep>::settings::<name>` names,
/// already found.
pub fn freeze(
    context: &ProjectContext,
    manifest: Manifest,
    adopted: Option<&SettingsDict>,
) -> Read<Vec<FrozenUnit>> {
    let mut units = Units::default();

    let edition = &manifest.specification_version;
    units.add(edition.span, FrozenUnit::SpecificationVersion(edition.value.number()));

    if let Some(At { span, value: PackageId(id) }) = manifest.id {
        units.add(span, FrozenUnit::PackageId(id));
    }

    if let Some(At { span, value }) = manifest.code_generation {
        for (name, target) in value.languages.entries {
            units.add(span, FrozenUnit::CodeGeneration(LanguageDetails { name, generator: target.generator }));
        }
    }

    if let Some(wire) = manifest.wire {
        freeze_wire(context, wire, &mut units)?;
    }

    if let Some(At { span, value: Unverified(reasons) }) = manifest.unverified {
        units.add(span, FrozenUnit::Unverified(reasons));
    }

    if let Some(settings) = manifest.settings {
        units.add(settings.span, FrozenUnit::Settings(settings_of(settings, adopted)?));
    }

    if let Some(At { span, value }) = manifest.publish_registries {
        for (name, Registry(registry)) in value.entries {
            units.add(span, FrozenUnit::PublishRegistry((name, registry)));
        }
    }

    if let Some(At { span, value }) = manifest.dependencies {
        let mut dependencies: Vec<_> = value.entries.into_iter().map(|(name, entry)| entry.named(name)).collect();
        dependencies.sort_by(|a, b| a.name.cmp(&b.name));

        for dependency in dependencies {
            units.add(
                span,
                FrozenUnit::Dependency(Dependency {
                    author: dependency.author(),
                    // A path dependency's version is only known once it's resolved,
                    // which overwrites this (`compile_package`).
                    version: dependency.declared_version().unwrap_or("unresolved").to_string(),
                    project: dependency.name,
                }),
            );
        }
    }

    // `connections` isn't frozen: what a set is and who is in it enters the IR
    // with core#302.
    Ok(units.in_order())
}

/// Units with where each was written.
#[derive(Default)]
struct Units(Vec<(usize, FrozenUnit)>);

impl Units {
    fn add(&mut self, span: Span, unit: FrozenUnit) {
        self.0.push((span.0, unit));
    }

    fn in_order(mut self) -> Vec<FrozenUnit> {
        self.0.sort_by_key(|(start, _)| *start);
        self.0.into_iter().map(|(_, unit)| unit).collect()
    }
}

fn settings_of(settings: At<Settings>, adopted: Option<&SettingsDict>) -> Read<SettingsDict> {
    if let Some(adopted) = adopted {
        return Ok(adopted.clone());
    }
    let fail = |message| Diagnostic::new(INVALID_SETTINGS, message).with_span(settings.span);

    let own = match settings.value {
        Settings::Own(own) => own,
        Settings::Named(path) => {
            return Err(fail(format!(
                "settings = {path} is a cross-package reference, which needs a filesystem build \
                 with dependency resolution, not available in this context"
            )))
        }
    };

    // The registry check the `.ids` path runs, which has no spans to give here.
    let spans = crate::settings::SettingsSpans::new();
    check_settings_conformance(&own, &spans, "the package's 'settings'", None).map_err(|problems| {
        let each: Vec<String> = problems.iter().map(|d| format!("[{}] {}", d.code.id, d.message)).collect();
        fail(format!("invalid 'settings': {}", each.join("; ")))
    })?;
    Ok(own)
}

/// `format` and `envelope` freeze as one [`FrozenUnit::Wire`], where the first of
/// them is, or alone for an empty `wire`. So a package written as the top-level
/// `handshake`, `wire` and `encodings` of before freezes to the same units, when
/// its entries are written in that order.
fn freeze_wire(context: &ProjectContext, wire: At<manifest::Wire>, units: &mut Units) -> Read<()> {
    let At { span, value: manifest::Wire { format, envelope, handshake, declares } } = wire;

    let first = [format.as_ref().map(|f| f.span), envelope.as_ref().map(|e| e.span)].into_iter().flatten().min();
    let alone = handshake.is_none() && declares.is_none();
    if let Some(span) = first.or(alone.then_some(span)) {
        let (format, envelope) = (format.map(|f| f.value.0), envelope.map(|e| e.value.0));
        units.add(span, FrozenUnit::Wire { format, envelope });
    }

    if let Some(At { span, value: Handshake { name, params } }) = handshake {
        units.add(span, FrozenUnit::Handshake(name));
        if !params.is_empty() {
            units.add(span, FrozenUnit::HandshakeParams(params));
        }
    }

    for (name, declaration) in declares.map(|d| d.value.entries).unwrap_or_default() {
        units.add(declaration.span, freeze_declaration(context, name, declaration)?);
    }
    Ok(())
}

/// What `connections` states for one set: each part of its wire is `None` where
/// the set leaves it to the package's `wire`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetWire {
    /// `wire.format`, canonical, as `wire` takes it.
    pub format: Option<String>,

    /// `wire.envelope`, canonical.
    pub envelope: Option<String>,

    /// `wire.handshake`: its name, canonical, and the parameters written with it.
    pub handshake: Option<(String, BTreeMap<String, String>)>,

    /// `unverified`, beside `wire`: why the set gives up what its own wire
    /// does, a reason or a dictionary of them, as written.
    pub unverified: Option<ConfigValue>,
}

/// What each set of `connections` states, in the order written.
pub fn connections_table(items: &[Spanned<Assignment>]) -> Read<Vec<(String, SetWire)>> {
    let sets = manifest::connections(items)?.entries.into_iter().map(|(name, set)| {
        let mut stated = SetWire { unverified: set.unverified.map(|u| u.0), ..SetWire::default() };
        if let Some(wire) = set.wire {
            stated.format = wire.format.map(|f| f.0);
            stated.envelope = wire.envelope.map(|e| e.0);
            stated.handshake = wire.handshake.map(|h| (h.name, h.params));
        }
        (name, stated)
    });
    Ok(sets.collect())
}

/// One entry of `wire.declares`, its profile read from the package's directory
/// and checked, as are the vectors beside it.
fn freeze_declaration(context: &ProjectContext, name: String, declaration: At<Declaration>) -> Read<FrozenUnit> {
    let At { span, value: Declaration { kind, profile, map } } = declaration;
    let refuse = |code, why: String| Diagnostic::new(code, format!("declaration `{name}`{why}")).with_span(span);
    let refuse_profile = |why: &str| refuse(wire::WIRE_DECLARATION_PROFILE, format!(": its profile `{profile}` {why}"));

    wire::check_declared_name(&name, wire::name_policy(context))
        .map_err(|why| Diagnostic::new(wire::WIRE_DECLARATION_NAME, why).with_span(span))?;

    let root = match &context.origin {
        Origin::Official => Some(ProfileRoot::Official),
        Origin::Disk(config) => config.parent().map(ProfileRoot::Dir),
        Origin::Virtual => None,
    }
    .ok_or_else(|| refuse_profile("can't be read without a package directory"))?;

    let path = Path::new(&profile);
    if path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(refuse_profile("must be a path inside the package, relative to it"));
    }

    let bytes = root.read(path).map_err(|e| refuse_profile(&format!("can't be read: {e}")))?;
    let parsed = Profile::parse(&bytes).map_err(|why| refuse_profile(&format!("is malformed: {why}")))?;
    if parsed.kind != kind {
        let why = format!(
            " is {} {}, but its profile `{profile}` is {} {} profile",
            kind.article(),
            kind.as_str(),
            parsed.kind.article(),
            parsed.kind.as_str()
        );
        return Err(refuse(wire::WIRE_DECLARATION_PROFILE, why));
    }
    if parsed.name != name {
        return Err(refuse_profile(&format!("is for `{}`", parsed.name)));
    }

    let has_vectors = has_vectors(&root, path, &parsed)
        .map_err(|why| refuse(wire::WIRE_DECLARATION_VECTORS, format!(": its vectors {why}")))?;

    Ok(FrozenUnit::WireDeclaration {
        name,
        kind,
        profile_hash: blake3::hash(&bytes).to_hex().to_string(),
        map: map.entries.into_iter().collect(),
        establishes: parsed.establishes(),
        has_vectors,
        grammar: parsed.grammar(),
        calls: parsed.stated(fact::CALLS),
        directions: parsed.stated(fact::DIRECTIONS),
        facts: parsed.facts.iter().map(|(fact, stated)| (fact.clone(), stated.value.clone())).collect(),
    })
}

/// Whether there are vectors beside `profile`, which must prove it. The official
/// wire entries always have them (the runtime's corpus).
fn has_vectors(root: &ProfileRoot, profile: &Path, parsed: &Profile) -> Result<bool, String> {
    let ProfileRoot::Dir(dir) = root else { return Ok(true) };
    let path = vectors_path(profile);

    match std::fs::read(dir.join(&path)) {
        Ok(bytes) => wire::vectors::check(&bytes, parsed)
            .map(|_| true)
            .map_err(|why| format!("`{}` can't prove its profile: {why}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("`{}` can't be read: {e}", path.display())),
    }
}

/// Where a wire entry's conformance vectors sit, by convention: beside its
/// profile, `profiles/x.json` → `profiles/x.vectors.json`.
pub fn vectors_path(profile: &Path) -> PathBuf {
    profile.with_extension("vectors.json")
}

/// Where a package's profile paths resolve: its directory, or the official
/// package's embedded files.
enum ProfileRoot<'a> {
    Dir(&'a Path),
    Official,
}

impl ProfileRoot<'_> {
    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        match self {
            ProfileRoot::Dir(dir) => std::fs::read(dir.join(path)),
            ProfileRoot::Official => OFFICIAL
                .profiles
                .iter()
                .find(|(embedded, _)| Path::new(embedded) == path)
                .map(|(_, contents)| contents.as_bytes().to_vec())
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound)),
        }
    }
}
