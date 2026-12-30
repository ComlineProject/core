//! The official wire entries package, `comline`: `comline.packed@1`, `json@1`,
//! `msgpack@1`, `comline.call@1`, `comline.call@2`, `comline.call@3`, `jsonrpc@1`,
//! `comline.handshake@1` and `comline.handshake@2`, declared under `wire.declares` in its `config.idp` with their profiles and the
//! official generators' mappings, the same way any package declares its own.
//!
//! It is embedded by `comline-core-stdlib` beside std
//! (`packages/comline`), so every consumer of core (the CLI, the language
//! server, the playground) has it with no files on disk. Every package sees
//! its declarations, as every package sees std, but they are never copied
//! into a package's frozen config: a package that declares nothing freezes
//! exactly as it did before.
//!
//! **The name:** `comline`. The package is never written anywhere (no
//! `use comline::...`, no dependency entry): it is identified by its origin,
//! [`Origin::Official`], not by its name, so a user package that happens to
//! be called `comline` doesn't collide with it and gets no privileges.
//!
//! **Spellings:** a declared name is one spelling. The names written before
//! the declarations existed come from the specification's catalog
//! (`comline_catalog`, see [`spellings`]): a declaration can't state aliases,
//! and only the official wire entries have any.

// Standard Uses
use std::sync::OnceLock;

// Crate Uses
use super::WireKind;
use crate::config_value::{canonicalize, StrVariant, ValueType};
use crate::package::config::ir::frozen::FrozenUnit;


/// The official package's name, as its `config.idp` declares it.
pub const PACKAGE: &str = "comline";

/// A declared official name's other spellings, from the catalog: `None` when
/// the declared name is its only one. The canonical spelling is the
/// declared one, the catalog's wire name, which the generators match on
/// (`ENVELOPE_JSONRPC`, `ENVELOPE_CALL3`); the catalog's aliases are accepted
/// besides. What the IR stores for it is [`crate::wire::frozen`]'s business,
/// not a spelling: a retired name (`datagram@3`) is refused like any unknown one.
fn spellings(declared: &'static str) -> Option<StrVariant> {
    let entry = comline_catalog::wire(declared)?;
    (!entry.aliases.is_empty()).then(|| StrVariant::with_aliases(entry.id, entry.aliases))
}

/// The official package's frozen declarations: one
/// [`FrozenUnit::WireDeclaration`] per official wire entry, in the order its
/// `config.idp` declares them.
///
/// With the `compiler` feature they're frozen from the embedded
/// `config.idp`, as any package's are. Without it (the IR-only build, which
/// has no parser) they're read from [`SNAPSHOT`], the same units committed as
/// JSON; a test proves the two are equal (`the_snapshot_is_what_freezes`).
///
/// Panics if the embedded package doesn't freeze, which a test proves it
/// does (`every_official_wire_freezes`).
pub fn units() -> &'static [FrozenUnit] {
    static UNITS: OnceLock<Vec<FrozenUnit>> = OnceLock::new();
    UNITS.get_or_init(freeze)
}

/// The official units as the IR-only build reads them: what [`units`]
/// freezes from the embedded `config.idp`, as JSON. Regenerate it after
/// changing that manifest or the config IR with
/// `COMLINE_BLESS=1 cargo test -p comline-core the_snapshot_is_what_freezes`.
pub const SNAPSHOT: &str = include_str!("official_units.json");

#[cfg(feature = "compiler")]
fn freeze() -> Vec<FrozenUnit> {
    use crate::package::config::ir::context::Origin;
    use crate::package::config::ir::interpreter::freezing;
    use crate::package::config::manifest::Manifest;

    let mut context = crate::package::config::ir::interpreter::ProjectInterpreter::from_config_source(
        comline_core_stdlib::OFFICIAL_MANIFEST,
    )
    .unwrap_or_else(|e| panic!("the official wire entries package doesn't parse: {e}"));
    context.origin = Origin::Official;
    // Only what it declares: the rest of the manifest names the package.
    let units = Manifest::of(&context.config)
        .and_then(|manifest| freezing::freeze(&context, manifest, None))
        .unwrap_or_else(|e| panic!("the official wire entries package doesn't freeze: {e}"));
    units.into_iter().filter(|unit| matches!(unit, FrozenUnit::WireDeclaration { .. })).collect()
}

#[cfg(not(feature = "compiler"))]
fn freeze() -> Vec<FrozenUnit> {
    serde_json::from_str(SNAPSHOT)
        .unwrap_or_else(|e| panic!("the official wire entries snapshot doesn't load: {e}"))
}

/// Every spelling of the official wire entries of `kind`, as a closed set:
/// what `@envelope`, `@handshake`, `wire` and `handshake` accept without a
/// declaration of their own. Handshakes add `none`, which isn't declared
/// because it is the absence of a handshake.
pub fn variants(kind: WireKind) -> &'static [StrVariant] {
    static VARIANTS: OnceLock<[&'static [StrVariant]; 3]> = OnceLock::new();
    let all = VARIANTS.get_or_init(|| {
        [WireKind::Format, WireKind::Envelope, WireKind::Handshake].map(|kind| {
            let mut variants: Vec<StrVariant> = super::declared(units())
                .filter(|(_, k)| *k == kind)
                .map(|(name, _)| spellings(name).unwrap_or_else(|| StrVariant::new(name)))
                .collect();
            if kind == WireKind::Handshake {
                variants.push(StrVariant::new(crate::schema::idl::annotations::HANDSHAKE_NONE));
            }
            &*Box::leak(variants.into_boxed_slice())
        })
    });
    match kind {
        WireKind::Format => all[0],
        WireKind::Envelope => all[1],
        WireKind::Handshake => all[2],
    }
}

/// The canonical spelling of an official wire entry of `kind` written as
/// `written` (`json-rpc` -> `jsonrpc`), or `None` if it isn't one.
pub fn resolve(kind: WireKind, written: &str) -> Option<&'static str> {
    canonicalize(&ValueType::StrEnum(variants(kind)), written)
}

/// The official wire entries of `kind`, by canonical spelling, in declaration
/// order: what an error lists as the expected names.
pub fn names(kind: WireKind) -> Vec<&'static str> {
    variants(kind).iter().map(|v| v.canonical).collect()
}

/// The profile of the official wire entry of `kind` written as `written`
/// (any spelling: `jsonrpc`, `jsonrpc@1`), parsed from the embedded
/// `profiles/` files. `None` for a name that isn't an official one: the
/// version comparison then reads it as the strictest wire entry.
pub fn profile(kind: WireKind, written: &str) -> Option<&'static super::Profile> {
    static PROFILES: OnceLock<Vec<(WireKind, &'static str, super::Profile)>> = OnceLock::new();
    let profiles = PROFILES.get_or_init(|| {
        super::declared(units())
            .map(|(name, kind)| {
                let path = format!("profiles/{name}.json");
                let (_, contents) = comline_core_stdlib::OFFICIAL_PROFILES
                    .iter()
                    .find(|(p, _)| *p == path)
                    .unwrap_or_else(|| panic!("no embedded profile for `{name}`"));
                let profile = super::Profile::parse(contents.as_bytes())
                    .unwrap_or_else(|e| panic!("`{name}`'s profile doesn't load: {e}"));
                (kind, &*Box::leak(name.to_string().into_boxed_str()), profile)
            })
            .collect()
    });
    let canonical = resolve(kind, written)?;
    profiles
        .iter()
        .find(|(k, name, _)| *k == kind && resolve(kind, name) == Some(canonical))
        .map(|(_, _, profile)| profile)
}

/// The catalog's title of the official wire entry of `kind` written as
/// `written` (any spelling: `json-rpc` -> `JSON-RPC`), for a message to the
/// person who wrote it. `None` for a name that isn't an official one.
pub fn title(kind: WireKind, written: &str) -> Option<&'static str> {
    let canonical = resolve(kind, written)?;
    comline_catalog::resolve(canonical)
        .filter(|entry| entry.kind == kind.catalog_kind())
        .map(|entry| entry.title)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_official_profile_is_found_by_any_spelling() {
        let fact = |kind, name: &str, fact: &str| {
            profile(kind, name).map(|p| p.facts[fact].value.clone())
        };
        assert_eq!(fact(WireKind::Format, "comline.packed@1", "struct_fields").as_deref(), Some("by_position"));
        assert_eq!(fact(WireKind::Format, "json@1", "struct_fields").as_deref(), Some("by_name"));
        assert_eq!(fact(WireKind::Envelope, "jsonrpc", "calls").as_deref(), Some("by_name"));
        assert_eq!(fact(WireKind::Envelope, "json-rpc", "calls").as_deref(), Some("by_name"));
        assert_eq!(fact(WireKind::Envelope, "comline.call@1", "calls").as_deref(), Some("by_index"));
        assert_eq!(fact(WireKind::Envelope, "comline.call@2", "calls").as_deref(), Some("by_index"));
        assert!(profile(WireKind::Format, "com.acme.x@1").is_none());
    }

    /// An official wire entry's title is the catalog's, by any spelling and only
    /// under its own kind; anything else has none.
    #[test]
    fn an_official_wire_has_the_catalogs_title() {
        assert_eq!(title(WireKind::Envelope, "jsonrpc"), Some("JSON-RPC"));
        assert_eq!(title(WireKind::Envelope, "json-rpc"), Some("JSON-RPC"));
        assert_eq!(title(WireKind::Envelope, "comline.call@1"), Some("comline.call@1"));
        assert_eq!(title(WireKind::Envelope, "comline.call@3"), Some("comline.call@3"));
        assert_eq!(title(WireKind::Format, "msgpack@1"), Some("MessagePack"));
        assert_eq!(title(WireKind::Handshake, "none"), Some("no handshake"));
        assert_eq!(title(WireKind::Format, "jsonrpc"), None);
        assert_eq!(title(WireKind::Envelope, "com.acme.lines@1"), None);
    }

    /// What each official envelope states about its frames: `protocol` (named
    /// by `comline.call@2` and `comline.call@3`, not by `comline.call@1` or `jsonrpc@1`)
    /// and `directions` (both ways but for `comline.call@1`), and nothing for a
    /// format or a handshake.
    #[test]
    fn the_official_envelopes_state_their_protocol_and_directions() {
        let read = |written| {
            let profile = profile(WireKind::Envelope, written).unwrap();
            (profile.names_protocol(), profile.both_directions())
        };
        assert_eq!(read("comline.call@1"), (Some(false), Some(false)));
        assert_eq!(read("comline.call@2"), (Some(true), Some(true)));
        assert_eq!(read("comline.call@3"), (Some(true), Some(true)));
        assert_eq!(read("jsonrpc@1"), (Some(false), Some(true)));
        // Any spelling of an envelope reads the same.
        assert_eq!(read("jsonrpc"), read("jsonrpc@1"));
        assert_eq!(read("comline.call@1"), read("comline.call@1"));
        for (kind, written) in [
            (WireKind::Format, "json@1"),
            (WireKind::Format, "comline.packed@1"),
            (WireKind::Handshake, "comline.handshake@2"),
        ] {
            let profile = profile(kind, written).unwrap();
            assert_eq!((profile.names_protocol(), profile.both_directions()), (None, None), "{written}");
        }
    }

    /// What each official handshake states about how it compares schemas
    /// (`schema_comparison`): `comline.handshake@2` per protocol, `comline.handshake@1` the whole
    /// schema, and nothing for a format or an envelope, or for `none`, which has
    /// no profile.
    #[test]
    fn the_official_handshakes_state_how_they_compare_schemas() {
        let read = |kind, written| profile(kind, written).and_then(|p| p.compares_per_protocol());
        assert_eq!(read(WireKind::Handshake, "comline.handshake@1"), Some(false));
        assert_eq!(read(WireKind::Handshake, "comline.handshake@2"), Some(true));
        assert_eq!(read(WireKind::Handshake, "none"), None);
        assert_eq!(read(WireKind::Envelope, "comline.call@3"), None);
        assert_eq!(read(WireKind::Format, "comline.packed@1"), None);
    }

    #[test]
    fn the_snapshot_is_what_freezes() {
        let frozen = units();
        if std::env::var_os("COMLINE_BLESS").is_some() {
            let json = serde_json::to_string_pretty(frozen).unwrap() + "\n";
            let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/wire/official_units.json");
            std::fs::write(path, json).unwrap();
            return;
        }
        let snapshot: Vec<FrozenUnit> = serde_json::from_str(SNAPSHOT)
            .expect("official_units.json doesn't load; regenerate it (see SNAPSHOT)");
        assert_eq!(
            snapshot, frozen,
            "official_units.json is stale; regenerate it with \
             `COMLINE_BLESS=1 cargo test -p comline-core the_snapshot_is_what_freezes`"
        );
    }

    #[test]
    fn every_official_wire_freezes() {
        let declared: Vec<(&str, WireKind)> = super::super::declared(units()).collect();
        assert_eq!(
            declared,
            [
                ("comline.packed@1", WireKind::Format),
                ("json@1", WireKind::Format),
                ("msgpack@1", WireKind::Format),
                ("jsonrpc@1", WireKind::Envelope),
                ("comline.call@1", WireKind::Envelope),
                ("comline.call@2", WireKind::Envelope),
                ("comline.call@3", WireKind::Envelope),
                ("comline.handshake@1", WireKind::Handshake),
                ("comline.handshake@2", WireKind::Handshake),
            ]
        );
        // Each maps onto both official generators, but for MessagePack,
        // which TypeScript has no codec for.
        for unit in units() {
            let FrozenUnit::WireDeclaration { name, map, .. } = unit else { unreachable!() };
            assert!(map.contains_key("rust"), "{name}");
            assert_eq!(map.contains_key("typescript"), name != "msgpack@1", "{name}");
        }
    }

    /// The official package declares exactly the catalog's wire entries that
    /// have a profile, in its order and of its kinds, with vectors where the
    /// catalog names a feature proving them.
    #[test]
    fn the_declarations_are_the_catalogs() {
        let kind = |k| match k {
            comline_catalog::Kind::Format => WireKind::Format,
            comline_catalog::Kind::Envelope => WireKind::Envelope,
            comline_catalog::Kind::Handshake => WireKind::Handshake,
        };
        let declared: Vec<(&str, WireKind)> = super::super::declared(units()).collect();
        let catalog: Vec<(&str, WireKind)> = comline_catalog::WIRE
            .iter()
            .filter(|e| e.profile)
            .map(|e| (e.id, kind(e.kind)))
            .collect();
        assert_eq!(declared, catalog);
        for unit in units() {
            let FrozenUnit::WireDeclaration { name, has_vectors, .. } = unit else { unreachable!() };
            let entry = comline_catalog::wire(name).unwrap();
            assert_eq!(*has_vectors, entry.feature.is_some(), "{name}");
        }
        // What isn't declared: `none`, the absence of a handshake.
        let undeclared: Vec<&str> =
            comline_catalog::WIRE.iter().filter(|e| !e.profile).map(|e| e.id).collect();
        assert_eq!(undeclared, [crate::schema::idl::annotations::HANDSHAKE_NONE]);
    }

    #[test]
    fn every_name_and_alias_resolves_as_before() {
        let cases = [
            (WireKind::Format, "comline.packed@1", "comline.packed@1"),
            (WireKind::Format, "json@1", "json@1"),
            (WireKind::Format, "msgpack@1", "msgpack@1"),
            (WireKind::Envelope, "jsonrpc", "jsonrpc@1"),
            (WireKind::Envelope, "json-rpc", "jsonrpc@1"),
            (WireKind::Envelope, "jsonrpc-2.0", "jsonrpc@1"),
            (WireKind::Envelope, "jsonrpc@1", "jsonrpc@1"),
            (WireKind::Envelope, "comline.call@1", "comline.call@1"),
            (WireKind::Envelope, "comline.call@2", "comline.call@2"),
            (WireKind::Handshake, "comline.handshake@1", "comline.handshake@1"),
            (WireKind::Handshake, "none", "none"),
        ];
        for (kind, written, canonical) in cases {
            assert_eq!(resolve(kind, written), Some(canonical), "{written}");
        }
        for (kind, written) in [
            (WireKind::Format, "packed"),
            (WireKind::Format, "comline.call@2"),
            (WireKind::Envelope, "comline.packed@1"),
            (WireKind::Envelope, "comline.call@4"),
            // The names before 0.17, refused with no hint (core#341).
            (WireKind::Envelope, "datagram"),
            (WireKind::Envelope, "datagram@1"),
            (WireKind::Envelope, "comline.datagram"),
            (WireKind::Envelope, "datagram@3"),
            (WireKind::Format, "packed@1"),
            (WireKind::Handshake, "comline@2"),
            (WireKind::Handshake, "comline"),
            (WireKind::Handshake, "comline@3"),
            (WireKind::Handshake, "None"),
        ] {
            assert_eq!(resolve(kind, written), None, "{written}");
        }
        assert_eq!(names(WireKind::Envelope), ["jsonrpc@1", "comline.call@1", "comline.call@2", "comline.call@3"]);
        assert_eq!(names(WireKind::Handshake), ["comline.handshake@1", "comline.handshake@2", "none"]);
    }

    #[test]
    fn the_official_profiles_are_the_runtimes() {
        // Each profile names the wire entry that declares it, which freezing
        // checks; and the hash is of the embedded bytes.
        for unit in units() {
            let FrozenUnit::WireDeclaration { name, profile_hash, .. } = unit else { unreachable!() };
            let (_, contents) = comline_core_stdlib::OFFICIAL_PROFILES
                .iter()
                .find(|(path, _)| *path == format!("profiles/{name}.json"))
                .unwrap();
            assert_eq!(*profile_hash, blake3::hash(contents.as_bytes()).to_hex().to_string());
        }
    }
}
