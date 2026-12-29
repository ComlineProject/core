//! The wire a package declares (`wire = { declares = { ... } }` in `config.idp`):
//! formats, envelopes and handshakes beyond the official ones, each with a
//! profile and suggested mappings per language (core#120).
//!
//! The official names (`comline.packed@1`, `comline.call@2`, ...) are declared the same
//! way, by the embedded official package ([`official`]), which every package
//! sees as it sees std. Any other name has to be declared by the package or
//! one of its dependencies.

// Relative Modules
pub mod frozen;
pub mod official;
pub mod profile;
pub mod vectors;

// Standard Uses
use std::collections::BTreeMap;

// Crate Uses
#[cfg(feature = "compiler")]
use crate::package::config::ir::context::ProjectContext;
use crate::package::config::ir::frozen::FrozenUnit;

// External Uses
use serde_derive::{Deserialize, Serialize};

pub use profile::{Profile, ProfileKind};


/// What a wire entry is. The same set as [`ProfileKind`], whose profile it
/// must have.
pub type WireKind = ProfileKind;

/// A declaring package's suggested mapping of a wire entry onto one
/// language: the type implementing it, and optionally the package and
/// version that type comes from.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct WireMapping {
    #[serde(rename = "type")]
    pub ty: String,
    pub package: Option<String>,
    pub version: Option<String>,
}

/// Which wire entry names a package may declare.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamePolicy {
    /// Namespaced names only (`com.acme.x@1`). Every package but the
    /// official one.
    User,
    /// Bare names too (`json@1`): the official wire entries package.
    Official,
}

/// **The hook:** which names `context` may declare. The embedded official
/// package ([`official`]) may declare bare names; every other package is a
/// [`NamePolicy::User`] one. Decided by where the package came from, not by
/// its name, so a user package called `comline` is still a user package.
#[cfg(feature = "compiler")]
pub(crate) fn name_policy(context: &ProjectContext) -> NamePolicy {
    use crate::package::config::ir::context::Origin;
    match context.origin {
        Origin::Official => NamePolicy::Official,
        Origin::Virtual | Origin::Disk(_) => NamePolicy::User,
    }
}

/// Whether `name` is a namespaced wire entry name: reverse-DNS-like
/// segments, at least one dot before the base name, then `@<n>`
/// (`com.acme.hello@1`).
pub fn is_namespaced(name: &str) -> bool {
    match split_version(name) {
        Some((base, _)) => {
            let segments: Vec<&str> = base.split('.').collect();
            segments.len() >= 2 && segments.iter().all(|s| is_segment(s))
        }
        None => false,
    }
}

/// Whether `name` is a bare wire entry name: one segment, then `@<n>`
/// (`json@1`). Reserved to the official wire entries.
pub fn is_bare(name: &str) -> bool {
    matches!(split_version(name), Some((base, _)) if is_segment(base))
}

fn split_version(name: &str) -> Option<(&str, &str)> {
    let (base, version) = name.rsplit_once('@')?;
    (!version.is_empty() && version.chars().all(|c| c.is_ascii_digit())).then_some((base, version))
}

fn is_segment(segment: &str) -> bool {
    let mut chars = segment.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Whether `name` is under the `comline.` namespace, which only the official
/// package declares in (`comline.call@3`): a name there that it doesn't
/// declare is unknown, not one a dependency may declare.
pub fn is_official_namespace(name: &str) -> bool {
    name.starts_with("comline.")
}

/// Check a name a package declares under `wire.declares`. The error is a
/// sentence.
pub fn check_declared_name(name: &str, policy: NamePolicy) -> Result<(), String> {
    if split_version(name).is_none() {
        return Err(format!(
            "declaration `{name}` needs a version: write it as `<name>@<n>`, such as `{}@1`",
            name.trim_end_matches('@')
        ));
    }
    if is_official_namespace(name) {
        return match policy {
            NamePolicy::Official => Ok(()),
            NamePolicy::User => Err(format!(
                "declaration `{name}`: names under `comline.` are reserved to official wire \
                 entries; use your own namespace, such as com.acme.{}",
                &name["comline.".len()..]
            )),
        };
    }
    if is_namespaced(name) {
        return Ok(());
    }
    if is_bare(name) {
        return match policy {
            NamePolicy::Official => Ok(()),
            NamePolicy::User => Err(format!(
                "declaration `{name}`: bare names are reserved to official wire entries; use a \
                 namespaced name such as com.acme.{name}"
            )),
        };
    }
    Err(format!(
        "declaration `{name}` isn't a valid name: write a namespaced name such as \
         com.acme.x@1 (lowercase segments separated by dots, then `@<n>`)"
    ))
}

/// The wire entries a package's frozen config declares, by name.
pub fn declared(units: &[FrozenUnit]) -> impl Iterator<Item = (&str, WireKind)> {
    units.iter().filter_map(|unit| match unit {
        FrozenUnit::WireDeclaration { name, kind, .. } => Some((name.as_str(), *kind)),
        _ => None,
    })
}

/// Whether `name` is declared as a `kind` by the official package, the
/// package `context` holds, or any of its dependencies. An official name may
/// be written as any of its spellings (`json-rpc`).
#[cfg(feature = "compiler")]
pub fn is_declared(context: &ProjectContext, kind: WireKind, name: &str) -> bool {
    if official::resolve(kind, name).is_some() {
        return true;
    }
    let own = context.config_frozen.iter().flatten();
    let dependencies = context.dependency_configs.iter().flat_map(|(_, units)| units);
    declared_in(own.chain(dependencies), kind, name)
}

#[cfg(feature = "compiler")]
fn declared_in<'a>(
    units: impl Iterator<Item = &'a FrozenUnit>,
    kind: WireKind,
    name: &str,
) -> bool {
    units.into_iter().any(|unit| {
        matches!(unit, FrozenUnit::WireDeclaration { name: n, kind: k, .. } if n == name && *k == kind)
    })
}

/// The error for a namespaced `name` used as a `kind` that nothing
/// declares.
pub fn undeclared(kind: WireKind, name: &str) -> String {
    format!(
        "{} `{name}` isn't declared: declare it under `wire.declares` in this package's \
         config.idp, or depend on a package that does",
        kind.as_str()
    )
}

/// `map = { <language> = { type = "...", package = "...", version = "..." } }`,
/// already read into entries; sorted by language.
pub type WireMap = BTreeMap<String, WireMapping>;

use crate::diagnostics::DiagnosticCode;

/// A wire entry's name is malformed, reserved, or declared twice.
pub const WIRE_DECLARATION_NAME: DiagnosticCode = DiagnosticCode::error("config::wire-declaration-name");
/// A wire entry's entry is malformed (its `kind` or `map`).
pub const WIRE_DECLARATION: DiagnosticCode = DiagnosticCode::error("config::wire-declaration");
/// A wire entry's profile is missing, malformed, or of another kind.
pub const WIRE_DECLARATION_PROFILE: DiagnosticCode = DiagnosticCode::error("config::wire-declaration-profile");
/// A wire entry's vectors file is malformed, or couldn't prove its profile.
pub const WIRE_DECLARATION_VECTORS: DiagnosticCode = DiagnosticCode::error("config::wire-declaration-vectors");
