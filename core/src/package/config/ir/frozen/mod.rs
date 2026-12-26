// Relative Modules
pub mod cas;

// Standard Uses
use std::collections::BTreeMap;
use std::slice::Iter;
use std::iter::FilterMap;

// External Uses
use serde_derive::{Serialize, Deserialize};


/// Persisted into `.comline/` as CBOR, same as `schema::ir::frozen::unit::FrozenUnit`
/// (a separate enum of the same name, one level up in this module tree) -
/// see that type's own doc comment for what that means for safely
/// growing/reordering this one.
#[derive(Debug, Eq, PartialEq, Clone)]
#[derive(Deserialize, Serialize)]
pub enum FrozenUnit {
    Namespace(String),
    /// `id = "..."`: the package's identity, a random id tooling writes
    /// (`comline package new`, or `comline package build` for a package without one). A
    /// rename keeps it; a copy must change it. Checked by
    /// [`crate::package::id::check`].
    PackageId(String),
    SpecificationVersion(u8),
    PackageVersion(String),
    SchemaPath(String),
    Dependency(Dependency),
    CodeGeneration(LanguageDetails),
    PublishRegistry((String, PublishRegistry)),
    Settings(#[serde(with = "crate::wire::frozen::settings")] crate::settings::SettingsDict),
    /// `handshake = "..."`: the handshake a protocol without its own
    /// `@handshake` runs, canonical. Absent means `comline.handshake@1`.
    Handshake(#[serde(with = "crate::wire::frozen::name")] String),
    /// `handshake = { name = "...", k = v }`: the parameters written beside
    /// [`FrozenUnit::Handshake`]'s name, as written. Absent when none are, so
    /// a package using the plain form keeps its IR.
    HandshakeParams(BTreeMap<String, String>),
    /// `wire = { format = "...", envelope = "..." }`: what the package speaks
    /// when a protocol doesn't say, each canonical. An entry left out is
    /// `None`, and means the built-in default.
    Wire {
        #[serde(with = "crate::wire::frozen::option_name")]
        format: Option<String>,
        #[serde(rename = "framing", with = "crate::wire::frozen::option_name")]
        envelope: Option<String>,
    },
    /// One entry of `wire.declares = { "<name>@<n>" = { ... } }`: a wire entry
    /// this package declares. `profile_hash` is the blake3 of the profile
    /// file's bytes, hex, as the CAS hashes; `map` the suggested mappings,
    /// by language id.
    ///
    /// `grammar` is what [`Profile::grammar`](crate::wire::Profile::grammar)
    /// says, so that the envelope and format check needs no profile file. It's
    /// left out when there's none, as for a declaration frozen before it existed.
    /// `calls` and `directions` are an envelope's facts of those names, frozen for
    /// the same reason, and left out the same way.
    ///
    /// `facts` is every fact the profile states, by name, as written
    /// (`calls = by_name`, `protocol = named`): what a consumer asks of a
    /// declared wire entry the way it asks an official one's profile, whatever
    /// the fact. Empty for a declaration frozen before it existed, which then
    /// still has `grammar`, `calls` and `directions`.
    ///
    /// The two facts the guarantee check (`schema::ir::unverified`) needs
    /// are frozen beside the hash, so a consumer reads them from the
    /// declaration without the profile file:
    /// - `establishes`: what a handshake's profile states as established
    ///   (`schema_agreement`, `wire_agreement`); empty for a format or
    ///   envelope.
    /// - `has_vectors`: whether the package ships conformance vectors beside
    ///   the profile (`profiles/x.vectors.json` for `profiles/x.json`).
    ///   Always true for an official wire entry.
    ///
    /// Both default to the strict reading, nothing established and no
    /// vectors, so a declaration frozen before they existed claims nothing
    /// it never proved.
    #[serde(rename = "Encoding")]
    WireDeclaration {
        #[serde(with = "crate::wire::frozen::declared_name")]
        name: String,
        #[serde(with = "crate::wire::frozen::kind")]
        kind: crate::wire::WireKind,
        profile_hash: String,
        map: crate::wire::WireMap,
        #[serde(default)]
        establishes: Vec<crate::schema::ir::frozen::unit::Guarantee>,
        #[serde(default)]
        has_vectors: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grammar: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        calls: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directions: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty", with = "crate::wire::frozen::fact_keys")]
        facts: BTreeMap<String, String>,
    },
    /// `unverified = ...`: why the package gives up what its own settings
    /// give up, once for every protocol that takes them: a reason, or a
    /// dictionary with one per guarantee, as `@unverified` takes. Frozen as
    /// written, the keys unchecked; `schema::ir::unverified` and the compiler
    /// judge it. Absent when the package says nothing.
    Unverified(#[serde(with = "crate::wire::frozen::unverified")] crate::schema::ir::frozen::unit::ConfigValue),
}

#[derive(Deserialize, Serialize)]
#[derive(Debug, Eq, PartialEq, Clone)]
pub struct Dependency {
    pub author: String,
    pub project: String,
    pub version: String
}

/// One entry from `code_generation.languages`, a declared
/// `language#lang_version` the package supports being generated as. It is a
/// *capability declaration* only: which of these a consumer realises, where the
/// code lands, and which historical package versions to emit are all consumer
/// concerns, configured outside the congregation.
#[derive(Deserialize, Serialize)]
#[derive(Debug, Eq, PartialEq, Clone)]
pub struct LanguageDetails {
    pub name: String,
    /// `generator = { ... }`: the generator the package was proven with for
    /// this language. Left out when it names none, so such a package keeps
    /// its IR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generator: Option<ProvenGenerator>,
}

/// The exact generator a declared language was proven with, a component
/// (`comline/rust`). It says what the author ran, not what a consumer has to:
/// that is a consumer's own choice. Where to download it from isn't part of
/// it, as for a dependency's sources.
#[derive(Deserialize, Serialize)]
#[derive(Debug, Eq, PartialEq, Clone)]
pub struct ProvenGenerator {
    /// `<owner>/<name>`.
    pub name: String,
    /// An exact version, `0.3.0`.
    pub version: String,
    /// The component file's hash, `blake3:<64 hex digits>`.
    pub hash: String,
}

impl ProvenGenerator {
    /// Whether each part has the form a component's has, in the words that
    /// follow what names the entry: "needs a `version` ...".
    pub fn check(&self) -> Result<(), String> {
        // Lowercase only, so two names never differ by case alone.
        let part = |p: &str| {
            p.starts_with(|c: char| c.is_ascii_lowercase())
                && !p.ends_with('-')
                && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        };
        if !self.name.split_once('/').is_some_and(|(owner, name)| part(owner) && part(name)) {
            return Err(format!(
                "needs a `name` like `comline/rust`, `<owner>/<name>` in lowercase letters, \
                 digits and `-` (got `{}`)",
                self.name
            ));
        }
        if semver::Version::parse(&self.version).is_err() {
            return Err(format!(
                "needs an exact `version` like `0.3.0` (got `{}`)",
                self.version
            ));
        }
        let digits = self.hash.strip_prefix("blake3:").unwrap_or_default();
        if digits.len() != 64 || !digits.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(format!(
                "needs a `hash` that is `blake3:` and 64 lowercase hex digits (got `{}`)",
                self.hash
            ));
        }
        Ok(())
    }
}

// TODO: Optimization might be possible here, and for other structures
#[derive(Deserialize, Serialize)]
#[derive(Debug, Eq, PartialEq, Clone)]
pub struct PublishRegistry {
    pub kind: RegistryKind,
    pub uri: String,
}

#[derive(Deserialize, Serialize)]
#[derive(Debug, Eq, PartialEq, Clone)]
pub enum RegistryKind {
    LocalStorage, RegistryServer
}

pub fn namespace(units: &[FrozenUnit]) -> Option<&str> {
    for unit in units {
        if let FrozenUnit::Namespace(namespace) = unit {
            return Some(namespace)
        }
    }

    None
}

pub fn version(units: &[FrozenUnit]) -> Option<&str> {
    for unit in units {
        if let FrozenUnit::PackageVersion(version) = unit {
            return Some(version)
        }
    }

    None
}

pub fn dependencies(units: &[FrozenUnit]) -> Vec<&Dependency> {
    let mut deps = vec![];

    for unit in units {
        if let FrozenUnit::Dependency(dep) = unit {
            deps.push(dep)
        }
    }

    deps
}

pub fn publish_registries(
    units: &[FrozenUnit]
) -> FilterMap<Iter<'_, FrozenUnit>, fn(&FrozenUnit) -> Option<&(String, PublishRegistry)>>
{
    units.iter().filter_map(|unit| {
        match unit {
            FrozenUnit::PublishRegistry(reg) => Some(reg),
            _ => None
        }
    })
}

/// The package-level `settings` dictionary. Always present once config is
/// frozen - `interpret_context` synthesises an empty one when the user
/// writes no `settings` key at all - so `None` here only ever means
/// `units` hasn't been through that freezing pass yet.
pub fn settings(units: &[FrozenUnit]) -> Option<&crate::settings::SettingsDict> {
    units.iter().find_map(|unit| match unit {
        FrozenUnit::Settings(dict) => Some(dict),
        _ => None
    })
}

/// The package's `handshake = "..."`, if it states one.
pub fn stated_handshake(units: &[FrozenUnit]) -> Option<&str> {
    units.iter().find_map(|unit| match unit {
        FrozenUnit::Handshake(name) => Some(name.as_str()),
        _ => None,
    })
}

/// The package's default handshake: its `handshake = "..."`, else
/// [`default_handshake`](crate::schema::idl::annotations::default_handshake)
/// for its envelope.
pub fn handshake(units: &[FrozenUnit]) -> &str {
    stated_handshake(units).unwrap_or_else(|| crate::schema::idl::annotations::default_handshake(wire_envelope(units)))
}

/// The parameters written with the package's default handshake. Empty for
/// the plain form.
pub fn handshake_params(units: &[FrozenUnit]) -> BTreeMap<String, String> {
    units
        .iter()
        .find_map(|unit| match unit {
            FrozenUnit::HandshakeParams(params) => Some(params.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// The package's `unverified`, as written, if it says one.
pub fn unverified(units: &[FrozenUnit]) -> Option<&crate::schema::ir::frozen::unit::ConfigValue> {
    units.iter().find_map(|unit| match unit {
        FrozenUnit::Unverified(value) => Some(value),
        _ => None,
    })
}

/// The package's declared `wire` entries, `(format, envelope)`, as written
/// (canonical). `None` for one it leaves out.
/// The package's `id`, if its config declares one.
pub fn package_id(units: &[FrozenUnit]) -> Option<&str> {
    units.iter().find_map(|unit| match unit {
        FrozenUnit::PackageId(id) => Some(id.as_str()),
        _ => None,
    })
}

pub fn wire(units: &[FrozenUnit]) -> (Option<&str>, Option<&str>) {
    units
        .iter()
        .find_map(|unit| match unit {
            FrozenUnit::Wire { format, envelope } => Some((format.as_deref(), envelope.as_deref())),
            _ => None,
        })
        .unwrap_or((None, None))
}

/// The package's wire format: its `wire.format`, else
/// [`DEFAULT_FORMAT`](crate::schema::idl::annotations::DEFAULT_FORMAT).
pub fn wire_format(units: &[FrozenUnit]) -> &str {
    wire(units).0.unwrap_or(crate::schema::idl::annotations::DEFAULT_FORMAT)
}

/// The package's default envelope: its `wire.envelope`, else
/// [`DEFAULT_ENVELOPE`](crate::schema::idl::annotations::DEFAULT_ENVELOPE).
pub fn wire_envelope(units: &[FrozenUnit]) -> &str {
    wire(units).1.unwrap_or(crate::schema::idl::annotations::DEFAULT_ENVELOPE)
}
