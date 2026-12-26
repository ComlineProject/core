// Standard Uses

// Crate Uses
use crate::package::build::VersionBump;
use crate::package::config::ir::frozen::{package_id, wire, wire_format, wire_envelope, Dependency, FrozenUnit, LanguageDetails, ProvenGenerator};
use crate::schema::idl::annotations::{DEFAULT_ENVELOPE, IMPLICIT_ENVELOPE};

// External Uses

/// A single change to the frozen congregation, carrying its version-bump weight.
///
/// Only units that affect the package's *schema API* appear here.
/// `publish_registries` (publish metadata) and `namespace` (a rename is a new
/// package) are deliberately not compared, and neither is which languages
/// `code_generation` declares (core#376): only the generator a language that
/// stays was proven with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigChange {
    /// The package moved to another edition (core#102). No bump by itself:
    /// the compiled schema doesn't depend on the edition, so whatever the
    /// move changed in it (a default envelope, say) is a change there, with
    /// its own bump.
    SpecificationVersionChanged { old: u8, new: u8 },
    /// A dependency was removed. A patch: a dependency counts only as far as
    /// the package reaches into it, and what it used of one shows in its own
    /// schemas (a type it re-exported, removed, is a removal there).
    DependencyRemoved { project: String },
    /// A dependency's version changed. A patch on its own: the changes within
    /// the package's reach are compared and carry their own bump.
    DependencyVersionChanged {
        project: String,
        old: String,
        new: String,
    },
    /// A dependency was added. A patch: the schema content that uses it
    /// carries its own bump.
    DependencyAdded { project: String, version: String },
    /// The package's wire format changed: old and new peers can't read each
    /// other.
    WireFormatChanged { old: String, new: String },
    /// The envelope a protocol without `@envelope` gets changed: old and new
    /// peers frame calls differently.
    WireEnvelopeChanged { old: String, new: String },
    /// The package's `id` changed: it claims to be another package. Major
    /// (identity). Adding an id to a package that had none is no change.
    PackageIdChanged { old: String, new: String },
    /// A language declared before and after names another generator as the one
    /// it was proven with, or names one where it named none, or the reverse. A
    /// patch: what the package promises comes from its schemas, whichever
    /// generator reads them.
    GeneratorChanged {
        language: String,
        old: Option<ProvenGenerator>,
        new: Option<ProvenGenerator>,
    },
}

impl ConfigChange {
    pub fn bump(&self) -> VersionBump {
        use ConfigChange::*;
        match self {
            SpecificationVersionChanged { .. } => VersionBump::None,
            WireFormatChanged { .. }
            | WireEnvelopeChanged { .. }
            | PackageIdChanged { .. } => VersionBump::Major,
            GeneratorChanged { .. } => VersionBump::Patch,
            // Dependencies count by reach (core#119), compared on their own.
            DependencyAdded { .. } | DependencyRemoved { .. } | DependencyVersionChanged { .. } => {
                VersionBump::Patch
            }
        }
    }
}

/// The set of congregation changes between two frozen versions.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ConfigChanges(pub Vec<ConfigChange>);

impl ConfigChanges {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The largest bump any single change implies.
    pub fn bump(&self) -> VersionBump {
        self.0
            .iter()
            .map(ConfigChange::bump)
            .max()
            .unwrap_or(VersionBump::None)
    }
}

/// Diff two frozen congregations into the changes that move the package version.
///
/// `prev` is empty for a project whose last commit predates config being stored
/// in CAS — treated as "no prior config", so nothing is reported.
pub fn analyze_config_changes(prev: &[FrozenUnit], cur: &[FrozenUnit]) -> ConfigChanges {
    if prev.is_empty() {
        return ConfigChanges::default();
    }

    let mut changes = Vec::new();

    if let (Some(old), Some(new)) = (spec_version(prev), spec_version(cur)) {
        if old != new {
            changes.push(ConfigChange::SpecificationVersionChanged { old, new });
        }
    }

    if let (Some(old), Some(new)) = (package_id(prev), package_id(cur)) {
        if old != new {
            changes.push(ConfigChange::PackageIdChanged { old: old.to_string(), new: new.to_string() });
        }
    }

    // Compared as resolved, so writing out a default is no change.
    if wire_format(prev) != wire_format(cur) {
        changes.push(ConfigChange::WireFormatChanged {
            old: wire_format(prev).to_string(),
            new: wire_format(cur).to_string(),
        });
    }
    // An envelope left out meant `comline.call@2` before core's default moved to
    // `comline.call@3`, and the config alone can't say which a version was built
    // under: only a change that holds either way is reported here. Each
    // protocol's IR carries the envelope it was built with, so its own diff
    // judges the rest.
    fn envelopes(units: &[FrozenUnit]) -> Vec<&str> {
        match wire(units).1 {
            Some(stated) => vec![stated],
            None => vec![IMPLICIT_ENVELOPE, DEFAULT_ENVELOPE],
        }
    }
    if !envelopes(prev).iter().any(|f| envelopes(cur).contains(f)) {
        changes.push(ConfigChange::WireEnvelopeChanged {
            old: wire_envelope(prev).to_string(),
            new: wire_envelope(cur).to_string(),
        });
    }

    let prev_deps = dependencies(prev);
    let cur_deps = dependencies(cur);

    for cd in &cur_deps {
        match prev_deps.iter().find(|pd| pd.project == cd.project) {
            None => changes.push(ConfigChange::DependencyAdded {
                project: cd.project.clone(),
                version: cd.version.clone(),
            }),
            Some(pd) if pd.version != cd.version => {
                changes.push(ConfigChange::DependencyVersionChanged {
                    project: cd.project.clone(),
                    old: pd.version.clone(),
                    new: cd.version.clone(),
                })
            }
            Some(_) => {}
        }
    }
    for pd in &prev_deps {
        if !cur_deps.iter().any(|cd| cd.project == pd.project) {
            changes.push(ConfigChange::DependencyRemoved {
                project: pd.project.clone(),
            });
        }
    }

    let prev_languages = languages(prev);
    for language in languages(cur) {
        let Some(before) = prev_languages.iter().find(|l| l.name == language.name) else {
            continue;
        };
        if before.generator != language.generator {
            changes.push(ConfigChange::GeneratorChanged {
                language: language.name.clone(),
                old: before.generator.clone(),
                new: language.generator.clone(),
            });
        }
    }

    ConfigChanges(changes)
}

fn languages(units: &[FrozenUnit]) -> Vec<&LanguageDetails> {
    units
        .iter()
        .filter_map(|u| match u {
            FrozenUnit::CodeGeneration(l) => Some(l),
            _ => None,
        })
        .collect()
}

fn spec_version(units: &[FrozenUnit]) -> Option<u8> {
    units.iter().find_map(|u| match u {
        FrozenUnit::SpecificationVersion(v) => Some(*v),
        _ => None,
    })
}

fn dependencies(units: &[FrozenUnit]) -> Vec<&Dependency> {
    units
        .iter()
        .filter_map(|u| match u {
            FrozenUnit::Dependency(d) => Some(d),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dep(project: &str, version: &str) -> FrozenUnit {
        FrozenUnit::Dependency(Dependency {
            author: "acme".into(),
            project: project.into(),
            version: version.into(),
        })
    }

    #[test]
    fn empty_previous_reports_nothing() {
        let cur = vec![FrozenUnit::SpecificationVersion(2)];
        assert!(analyze_config_changes(&[], &cur).is_empty());
    }

    #[test]
    fn an_edition_change_is_reported_without_a_bump() {
        let prev = vec![FrozenUnit::SpecificationVersion(1)];
        let cur = vec![FrozenUnit::SpecificationVersion(2)];
        let changes = analyze_config_changes(&prev, &cur);
        assert_eq!(changes.bump(), VersionBump::None);
        assert_eq!(
            changes.0,
            vec![ConfigChange::SpecificationVersionChanged { old: 1, new: 2 }]
        );
    }

    #[test]
    fn dependency_added_or_removed_is_a_patch() {
        let prev = vec![dep("std", "1.0.0")];
        let cur = vec![dep("std", "1.0.0"), dep("uuid", "4.1.0")];
        assert_eq!(analyze_config_changes(&prev, &cur).bump(), VersionBump::Patch);
        assert_eq!(analyze_config_changes(&cur, &prev).bump(), VersionBump::Patch);
    }

    #[test]
    fn dependency_version_change_is_a_patch_on_its_own() {
        let prev = vec![dep("std", "1.0.0")];
        let cur = vec![dep("std", "2.0.0")];
        let changes = analyze_config_changes(&prev, &cur);
        assert_eq!(changes.bump(), VersionBump::Patch);
        assert!(matches!(
            changes.0[0],
            ConfigChange::DependencyVersionChanged { .. }
        ));
    }

    #[test]
    fn a_wire_change_is_major_and_a_written_default_is_none() {
        let wire = |format: Option<&str>, envelope: Option<&str>| FrozenUnit::Wire {
            format: format.map(Into::into),
            envelope: envelope.map(Into::into),
        };
        let base = FrozenUnit::SpecificationVersion(1);
        let plain = vec![base.clone()];

        // An envelope left out is `comline.call@3` now and was `comline.call@2` before:
        // stating either is no change the config can show (each protocol's
        // IR, which carries its envelope, shows the one there is).
        for envelope in ["comline.call@2", "comline.call@3"] {
            let explicit = vec![base.clone(), wire(Some("comline.packed@1"), Some(envelope))];
            assert!(analyze_config_changes(&plain, &explicit).is_empty(), "{envelope}");
            assert!(analyze_config_changes(&explicit, &plain).is_empty(), "{envelope}");
        }

        let msgpack = vec![base.clone(), wire(Some("msgpack@1"), None)];
        let changes = analyze_config_changes(&plain, &msgpack);
        assert_eq!(changes.bump(), VersionBump::Major);
        assert_eq!(
            changes.0,
            vec![ConfigChange::WireFormatChanged { old: "comline.packed@1".into(), new: "msgpack@1".into() }]
        );

        let call1 = vec![base, wire(None, Some("comline.call@1"))];
        assert_eq!(
            analyze_config_changes(&plain, &call1).0,
            vec![ConfigChange::WireEnvelopeChanged { old: "comline.call@3".into(), new: "comline.call@1".into() }]
        );
    }

    #[test]
    fn a_language_proven_with_another_generator_is_a_patch() {
        let proven = |version: &str| {
            Some(ProvenGenerator {
                name: "comline/rust".into(),
                version: version.into(),
                hash: format!("blake3:{}", "0".repeat(64)),
            })
        };
        let config = |generator: Option<ProvenGenerator>| {
            vec![FrozenUnit::CodeGeneration(LanguageDetails { name: "rust#1.70.0".into(), generator })]
        };
        for (old, new) in [
            (None, proven("0.3.0")),
            (proven("0.3.0"), proven("0.3.1")),
            (proven("0.3.0"), None),
        ] {
            let changes = analyze_config_changes(&config(old.clone()), &config(new.clone()));
            assert_eq!(changes.bump(), VersionBump::Patch);
            assert_eq!(
                changes.0,
                vec![ConfigChange::GeneratorChanged { language: "rust#1.70.0".into(), old, new }]
            );
        }
        assert!(analyze_config_changes(&config(proven("0.3.0")), &config(proven("0.3.0"))).is_empty());
    }

    #[test]
    fn which_languages_are_declared_is_not_compared() {
        let cg = |name: &str| {
            FrozenUnit::CodeGeneration(LanguageDetails { name: name.into(), generator: None })
        };
        let prev = vec![FrozenUnit::SpecificationVersion(1), cg("rust#1.70.0")];
        let cur = vec![
            FrozenUnit::SpecificationVersion(1),
            cg("rust#1.70.0"),
            cg("python#3.11.0"),
        ];
        assert!(analyze_config_changes(&prev, &cur).is_empty());
    }
}
