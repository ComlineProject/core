//! The frozen IR's spellings: where the names of the envelope rename
//! (core#341, specification 0.17) and of the waiver rename (core#370, 0.31)
//! meet the bytes stored before them.
//!
//! **The boundary.** In memory everything uses today's names:
//! `comline.call@3`, `comline.handshake@2`, `comline.packed@1`, the
//! `@envelope` annotation, `settings.annotations.envelope`, a declaration of
//! kind `envelope`, the guarantees `wire_agreement` and `wire_conformance`,
//! and since 0.31 `@waives`, `package_waivers`, `all_waivers`,
//! `settings.annotations.waives` and the `waiver::*` codes. The
//! frozen IR (format 3, `.comline/`) keeps the spellings it was written with
//! before: `datagram@3`, `comline@2`, `packed@1`, `framing`,
//! `encoding_agreement`, `unverified`, `unverified_package`,
//! `unverified_scopes` and the rest. The live types' serde representation is
//! where one becomes the other, and nowhere else: serializing a unit writes
//! the stored spelling (`freeze_*` below) and deserializing one reads the
//! stored spelling back as the new name (`thaw_*`). So every reader of a
//! stored unit (generators, inspect, the comparison and diff, the handshake
//! facts, doc) sees the new names, and every byte core writes, and every hash
//! it takes of them (blob hashes, `ir_hash`, a dependency's manifest, a
//! history's `param_hash`), is what it was: no format bump and no migration.
//!
//! Where it's applied:
//! - config units (`package::config::ir::frozen::FrozenUnit`): `Handshake`,
//!   `Wire` (its `envelope` is stored as `framing`), `WireDeclaration`
//!   (stored as `Encoding`: its `name`, the replaced wire name for the
//!   official package's, its `kind` and `facts`' keys), `Settings` and
//!   `Waives` (stored as `Unverified`), by `#[serde(with)]` on those fields;
//! - schema units (`schema::ir::frozen::unit::FrozenUnit`): `Property` (the
//!   annotation's name and, for `@envelope`, `@handshake` and `@waives`,
//!   its value) through the unit's own `Serialize`/`Deserialize`, `GivenUp`
//!   (stored as `Unverified`) by `#[serde(rename)]`, and `Settings` by
//!   `#[serde(with)]`;
//! - [`Guarantee`](crate::schema::ir::frozen::unit::Guarantee)'s variants, by
//!   `#[serde(rename)]`;
//! - the facts blob (`compat::WireFacts`): `kind` and `name`, and the
//!   `param_hash` taken over them ([`compat::wire_facts`](crate::compat::wire_facts)).
//!
//! core#319's step from format 3 to 4 rewrites the stored spellings to the new
//! names; this module goes away with it.
//!
//! Two kinds of name are stored. A *canonical* one (`wire.envelope`,
//! `wire.handshake`, a declaration's name, a history's) was always the
//! catalog's `frozen_as`, so it freezes to that and thaws from it
//! (`comline_catalog::thaw`). A *written* one (an annotation's value, frozen
//! as the schema says it) kept the spelling written; so only the names 0.17
//! introduced swap with their `frozen_as`. A retired spelling other than
//! `frozen_as` (`datagram@1`, `comline.datagram`) reads as itself.
//!
//! Every mapping is a swap of the two spellings (see `swap`), so freezing and
//! thawing are the same function and any unit round-trips: one that holds an
//! old spelling in memory (a source that writes `encoding_agreement`) is stored
//! under the new one, which no store written before the rename holds.

// Standard Uses
use std::borrow::Cow;
use std::collections::BTreeMap;

// Crate Uses
use crate::schema::ir::frozen::unit::ConfigValue;
use crate::settings::keys::DeclPath;
use crate::settings::{SettingsDict, SettingsSpans, SettingsValue};

// External Uses
use comline_catalog::wire;


/// The names 0.17 introduced, each with the spelling stored for it.
const INTRODUCED: [(&str, &str); 6] = [
    (wire::COMLINE_PACKED_1, "packed@1"),
    (wire::COMLINE_CALL_1, "datagram"),
    (wire::COMLINE_CALL_2, "datagram@2"),
    (wire::COMLINE_CALL_3, "datagram@3"),
    (wire::COMLINE_HANDSHAKE_1, "comline@1"),
    (wire::COMLINE_HANDSHAKE_2, "comline@2"),
];

/// The wire names 0.17 replaced, each with the name it is now: what a
/// declaration (the official package's) was named before.
const REPLACED_PAIRS: [(&str, &str); 6] = [
    (wire::COMLINE_PACKED_1, "packed@1"),
    (wire::COMLINE_CALL_1, "datagram@1"),
    (wire::COMLINE_CALL_2, "datagram@2"),
    (wire::COMLINE_CALL_3, "datagram@3"),
    (wire::COMLINE_HANDSHAKE_1, "comline@1"),
    (wire::COMLINE_HANDSHAKE_2, "comline@2"),
];

/// Renamed words that are stored as keys or names. By 0.17: the annotation and
/// settings key `envelope` (stored `framing`), a declaration's kind, and the
/// guarantees as keys (`@waives`, `waives`, a profile's facts). By 0.31: the
/// annotation and settings key `waives`, and the two annotations core freezes
/// beside it.
const WORDS: [(&str, &str); 6] = [
    ("envelope", "framing"),
    ("wire_agreement", "encoding_agreement"),
    ("wire_conformance", "encoding_conformance"),
    WAIVES,
    ("package_waivers", "unverified_package"),
    ("all_waivers", "unverified_scopes"),
];

/// The marker's own pair.
const WAIVES: (&str, &str) = ("waives", "unverified");

/// What the codes of the waiver rules start with, and what they started with:
/// a code is stored where `settings` gives one a level
/// (`diagnostics."waiver::narrower-placement".level`).
const WAIVER_CODES: (&str, &str) = ("waiver::", "unverified::");

/// `word` with each pair's two spellings swapped: the new for the old and the
/// old for the new. Freezing and thawing are both this swap, so a unit
/// round-trips whatever it holds: a source that writes an old spelling
/// (`@framing`, `encoding_agreement`, which today's core doesn't know) keeps
/// it through the store, stored under the new spelling, which no store
/// written before the rename holds.
fn swap<'a>(pairs: &[(&'static str, &'static str)], word: &'a str) -> &'a str {
    for (new, old) in pairs {
        if *new == word {
            return old;
        }
        if *old == word {
            return new;
        }
    }
    word
}

fn word_frozen(word: &str) -> &str {
    swap(&WORDS, word)
}

fn word_thawed(word: &str) -> &str {
    swap(&WORDS, word)
}

/// The stored spelling of a canonical name: the catalog's `frozen_as`. And,
/// to keep the swap whole, a frozen spelling held in memory is stored as its
/// wire name.
pub fn freeze_name(name: &str) -> &str {
    match comline_catalog::wire(name) {
        Some(entry) if entry.frozen() != name => entry.frozen(),
        _ => match comline_catalog::thaw(name) {
            Some(entry) if entry.id != name => entry.id,
            _ => name,
        },
    }
}

/// The name a stored canonical spelling stands for: the same swap.
pub fn thaw_name(stored: &str) -> &str {
    freeze_name(stored)
}

/// The stored spelling of a name as written: the names 0.17 introduced swap
/// with their `frozen_as`. A retired spelling that isn't one (`datagram@1`,
/// `comline.datagram`) is stored and read as itself, a name today's core
/// doesn't know.
pub fn freeze_written(written: &str) -> &str {
    swap(&INTRODUCED, written)
}

/// The name a spelling stored as written stands for: the same swap.
pub fn thaw_written(stored: &str) -> &str {
    swap(&INTRODUCED, stored)
}

/// The stored spelling of a declared name: the wire name it replaced, for
/// the official package's declarations (`comline.call@1` was declared as
/// `datagram@1`); any other is its own.
pub fn freeze_declared(name: &str) -> &str {
    swap(&REPLACED_PAIRS, name)
}

/// The name a stored declaration's name stands for: the same swap.
pub fn thaw_declared(stored: &str) -> &str {
    swap(&REPLACED_PAIRS, stored)
}

/// The stored spelling of a kind (`envelope` is `framing`).
pub fn freeze_kind(kind: &str) -> &str {
    word_frozen(kind)
}

/// The kind a stored spelling stands for.
pub fn thaw_kind(stored: &str) -> &str {
    word_thawed(stored)
}

/// The stored spelling of a fact's or guarantee's name, as a key.
pub fn freeze_key(key: &str) -> &str {
    word_frozen(key)
}

/// The name a stored key stands for.
pub fn thaw_key(stored: &str) -> &str {
    word_thawed(stored)
}

// ---------- annotations (schema units' `Property`) ----------

/// The stored annotation name and value of `@name = value`; `None` where
/// nothing changes.
pub fn freeze_property(name: &str, value: &ConfigValue) -> Option<(String, ConfigValue)> {
    let stored_name = word_frozen(name);
    let stored_value = map_property_value(name, value, freeze_written, freeze_key);
    (stored_name != name || stored_value.is_some())
        .then(|| (stored_name.to_string(), stored_value.unwrap_or_else(|| value.clone())))
}

/// [`freeze_property`]'s inverse, in place.
pub fn thaw_property(name: &mut String, value: &mut ConfigValue) {
    let thawed = word_thawed(name);
    if thawed != name {
        *name = thawed.to_string();
    }
    if let Some(changed) = map_property_value(name, value, thaw_written, thaw_key) {
        *value = changed;
    }
}

/// `value` of the annotation `name` (in memory's spelling) with its names
/// mapped: `@envelope`'s and `@handshake`'s name, bare or as `name` in the
/// dictionary form, and `@waives`'s keys (and `package_waivers`' and
/// `all_waivers`').
fn map_property_value(
    name: &str,
    value: &ConfigValue,
    names: fn(&str) -> &str,
    keys: fn(&str) -> &str,
) -> Option<ConfigValue> {
    let names_a_wire = matches!(name, "envelope" | "handshake" | "format");
    let map_str = |s: &String| -> Option<String> { (names(s) != s).then(|| names(s).to_string()) };
    match value {
        ConfigValue::Str(s) if names_a_wire => map_str(s).map(ConfigValue::Str),
        ConfigValue::Name(s) if names_a_wire => map_str(s).map(ConfigValue::Name),
        ConfigValue::Dict(entries) if names_a_wire => {
            let mut changed = false;
            let mapped = entries
                .iter()
                .map(|(key, entry)| match entry {
                    ConfigValue::Str(s) if key == "name" => match map_str(s) {
                        Some(s) => {
                            changed = true;
                            (key.clone(), ConfigValue::Str(s))
                        }
                        None => (key.clone(), entry.clone()),
                    },
                    _ => (key.clone(), entry.clone()),
                })
                .collect();
            changed.then_some(ConfigValue::Dict(mapped))
        }
        // `@waives`'s keys, and those of what core freezes beside it: the
        // package's reasons (`waiver::PACKAGE_KEY`) and every reason by
        // where it was given (`waiver::ALL_KEY`).
        ConfigValue::Dict(entries)
            if [
                crate::schema::ir::waiver::KEY,
                crate::schema::ir::waiver::PACKAGE_KEY,
                crate::schema::ir::waiver::ALL_KEY,
            ]
            .contains(&name) =>
        {
            map_dict_keys(entries, keys)
        }
        _ => None,
    }
}

fn map_dict_keys(entries: &[(String, ConfigValue)], keys: fn(&str) -> &str) -> Option<ConfigValue> {
    entries
        .iter()
        .any(|(key, _)| keys(key) != key)
        .then(|| ConfigValue::Dict(entries.iter().map(|(k, v)| (keys(k).to_string(), v.clone())).collect()))
}

// ---------- serde adapters for fields ----------

/// A canonical name (`#[serde(with)]`).
pub mod name {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(name: &str, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(super::freeze_name(name))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        let stored = String::deserialize(d)?;
        Ok(super::thaw_name(&stored).to_string())
    }
}

/// A declaration's name (`#[serde(with)]`).
pub mod declared_name {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(name: &str, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(super::freeze_declared(name))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        let stored = String::deserialize(d)?;
        Ok(super::thaw_declared(&stored).to_string())
    }
}

/// An optional canonical name (`#[serde(with)]`).
pub mod option_name {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(name: &Option<String>, s: S) -> Result<S::Ok, S::Error> {
        name.as_deref().map(super::freeze_name).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
        let stored = Option::<String>::deserialize(d)?;
        Ok(stored.map(|s| super::thaw_name(&s).to_string()))
    }
}

/// A kind as a string, `format`, `envelope` or `handshake` (`#[serde(with)]`).
pub mod kind_str {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(kind: &str, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(super::freeze_kind(kind))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        let stored = String::deserialize(d)?;
        Ok(super::thaw_kind(&stored).to_string())
    }
}

/// A declaration's [`WireKind`](crate::wire::WireKind), stored as the unit
/// variant of its stored spelling (`#[serde(with)]`).
pub mod kind {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::wire::WireKind;

    pub fn serialize<S: Serializer>(kind: &WireKind, s: S) -> Result<S::Ok, S::Error> {
        let (index, stored) = match kind {
            WireKind::Format => (0, "format"),
            WireKind::Envelope => (1, "framing"),
            WireKind::Handshake => (2, "handshake"),
        };
        s.serialize_unit_variant("WireKind", index, stored)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<WireKind, D::Error> {
        #[derive(serde_derive::Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum Stored {
            Format,
            Framing,
            Handshake,
        }
        Ok(match Stored::deserialize(d)? {
            Stored::Format => WireKind::Format,
            Stored::Framing => WireKind::Envelope,
            Stored::Handshake => WireKind::Handshake,
        })
    }
}

/// A map keyed by fact name (`#[serde(with)]`).
pub mod fact_keys {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(facts: &BTreeMap<String, String>, s: S) -> Result<S::Ok, S::Error> {
        let stored: BTreeMap<&str, &String> = facts.iter().map(|(k, v)| (super::freeze_key(k), v)).collect();
        stored.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, String>, D::Error> {
        let stored = BTreeMap::<String, String>::deserialize(d)?;
        Ok(stored.into_iter().map(|(k, v)| (super::thaw_key(&k).to_string(), v)).collect())
    }
}

/// The package's `waives`: a reason, or one per guarantee (`#[serde(with)]`).
pub mod waives {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::ConfigValue;

    pub fn serialize<S: Serializer>(value: &ConfigValue, s: S) -> Result<S::Ok, S::Error> {
        match value {
            ConfigValue::Dict(entries) => match super::map_dict_keys(entries, super::freeze_key) {
                Some(stored) => stored.serialize(s),
                None => value.serialize(s),
            },
            _ => value.serialize(s),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<ConfigValue, D::Error> {
        let stored = ConfigValue::deserialize(d)?;
        Ok(match &stored {
            ConfigValue::Dict(entries) => super::map_dict_keys(entries, super::thaw_key).unwrap_or(stored),
            _ => stored,
        })
    }
}

/// `key`, in the settings dictionary at `path`, in its other spelling:
///
/// - an annotation's name under `annotations`. Under a declaration's
///   (`struct.field.annotations`) only `waives` has one: the envelope rename
///   left `protocol.annotations.envelope` as it is written, and so it is
///   stored;
/// - a waiver rule's code under `diagnostics`.
///
/// Each is a swap too, so freezing and thawing are the same function.
fn swap_settings_key<'a>(path: &[&str], key: &'a str) -> Cow<'a, str> {
    match path {
        ["annotations"] => Cow::Borrowed(swap(&WORDS, key)),
        ["diagnostics"] => {
            let (new, old) = WAIVER_CODES;
            match (key.strip_prefix(new), key.strip_prefix(old)) {
                (Some(rule), _) => Cow::Owned(format!("{old}{rule}")),
                (_, Some(rule)) => Cow::Owned(format!("{new}{rule}")),
                _ => Cow::Borrowed(key),
            }
        }
        [decl @ .., "annotations"] if DeclPath::ALL.iter().any(|d| d.segments() == decl) => {
            Cow::Borrowed(swap(&[WAIVES], key))
        }
        _ => Cow::Borrowed(key),
    }
}

/// The settings dictionary at `path` with its keys in their other spelling,
/// at every depth that has one; `None` where nothing changes.
fn map_settings_at(path: &mut Vec<String>, dict: &SettingsDict) -> Option<SettingsDict> {
    let mut changed = false;
    let mut mapped = BTreeMap::new();
    for (key, value) in &dict.0 {
        let at: Vec<&str> = path.iter().map(String::as_str).collect();
        let renamed = swap_settings_key(&at, key);
        changed |= renamed != key.as_str();
        let value = match value {
            SettingsValue::Dict(inner) => {
                path.push(key.clone());
                let inner_mapped = map_settings_at(path, inner);
                path.pop();
                changed |= inner_mapped.is_some();
                SettingsValue::Dict(inner_mapped.unwrap_or_else(|| inner.clone()))
            }
            other => other.clone(),
        };
        mapped.insert(renamed.into_owned(), value);
    }
    changed.then_some(SettingsDict(mapped))
}

fn map_settings(dict: &SettingsDict) -> Option<SettingsDict> {
    map_settings_at(&mut vec![], dict)
}

/// A settings dictionary (`#[serde(with)]`): `annotations.envelope` is stored
/// as `annotations.framing`, and `annotations.waives` as
/// `annotations.unverified`.
pub mod settings {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::SettingsDict;

    pub fn serialize<S: Serializer>(dict: &SettingsDict, s: S) -> Result<S::Ok, S::Error> {
        match super::map_settings(dict) {
            Some(stored) => stored.serialize(s),
            None => dict.serialize(s),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<SettingsDict, D::Error> {
        let stored = SettingsDict::deserialize(d)?;
        Ok(super::map_settings(&stored).unwrap_or(stored))
    }
}

/// A settings leaf's dotted path with each segment in its other spelling
/// ([`swap_settings_key`]).
fn map_span_path(path: &str) -> Cow<'_, str> {
    let segments: Vec<&str> = path.split('.').collect();
    let mapped: Vec<Cow<str>> =
        segments.iter().enumerate().map(|(i, segment)| swap_settings_key(&segments[..i], segment)).collect();
    if mapped.iter().zip(&segments).all(|(new, old)| new == old) {
        return Cow::Borrowed(path);
    }
    Cow::Owned(mapped.join("."))
}

/// Where each settings leaf was written, by dotted path (`#[serde(with)]`).
pub mod settings_spans {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::SettingsSpans;

    pub fn serialize<S: Serializer>(spans: &SettingsSpans, s: S) -> Result<S::Ok, S::Error> {
        if !spans.0.keys().any(|k| matches!(super::map_span_path(k), std::borrow::Cow::Owned(_))) {
            return spans.serialize(s);
        }
        let stored: BTreeMap<String, (usize, usize)> =
            spans.0.iter().map(|(k, v)| (super::map_span_path(k).into_owned(), *v)).collect();
        SettingsSpans(stored).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<SettingsSpans, D::Error> {
        let stored = SettingsSpans::deserialize(d)?;
        Ok(SettingsSpans(
            stored.0.into_iter().map(|(k, v)| (super::map_span_path(&k).into_owned(), v)).collect(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every renamed official name freezes to the catalog's `frozen_as` and
    /// thaws back, and the catalog's frozen spellings are exactly those.
    #[test]
    fn canonical_names_freeze_to_the_catalogs_frozen_spellings() {
        for (frozen, id) in comline_catalog::sets::FROZEN {
            assert_eq!(freeze_name(id), *frozen, "{id}");
            assert_eq!(thaw_name(frozen), *id, "{frozen}");
        }
        assert_eq!(freeze_name("json@1"), "json@1");
        assert_eq!(freeze_name("com.acme.lines@1"), "com.acme.lines@1");
        assert_eq!(thaw_name("com.acme.lines@1"), "com.acme.lines@1");
    }

    /// A name as written keeps its spelling unless 0.17 introduced it.
    #[test]
    fn written_names_change_only_where_the_rename_did() {
        for (new, old) in INTRODUCED {
            assert_eq!(freeze_written(new), old);
            assert_eq!(thaw_written(old), new);
            assert_eq!(comline_catalog::wire(new).unwrap().frozen(), old);
        }
        for written in ["jsonrpc", "json-rpc", "jsonrpc@1", "json@1", "none", "com.acme.x@1"] {
            assert_eq!(freeze_written(written), written);
            assert_eq!(thaw_written(written), written);
        }
        assert_eq!(thaw_written("datagram@1"), "datagram@1");
        assert_eq!(thaw_written("comline.datagram"), "comline.datagram");
    }

    #[test]
    fn an_annotation_freezes_with_its_stored_name_and_value() {
        let (name, value) =
            freeze_property("envelope", &ConfigValue::Str(wire::COMLINE_CALL_3.into())).unwrap();
        assert_eq!((name.as_str(), &value), ("framing", &ConfigValue::Str("datagram@3".into())));
        let (mut name, mut value) = (name, value);
        thaw_property(&mut name, &mut value);
        assert_eq!((name.as_str(), value), ("envelope", ConfigValue::Str(wire::COMLINE_CALL_3.into())));

        let dict = ConfigValue::Dict(vec![
            ("name".into(), ConfigValue::Str(wire::COMLINE_HANDSHAKE_2.into())),
            ("scope".into(), ConfigValue::Str("package".into())),
        ]);
        let (_, stored) = freeze_property("handshake", &dict).unwrap();
        assert_eq!(
            stored,
            ConfigValue::Dict(vec![
                ("name".into(), ConfigValue::Str("comline@2".into())),
                ("scope".into(), ConfigValue::Str("package".into())),
            ])
        );
        for (new, old) in [
            ("waives", "unverified"),
            ("package_waivers", "unverified_package"),
            ("all_waivers", "unverified_scopes"),
        ] {
            let reasons = ConfigValue::Dict(vec![("wire_agreement".into(), ConfigValue::Str("why".into()))]);
            let (mut name, mut value) = freeze_property(new, &reasons).unwrap();
            assert_eq!(name, old);
            assert_eq!(value, ConfigValue::Dict(vec![("encoding_agreement".into(), ConfigValue::Str("why".into()))]));
            thaw_property(&mut name, &mut value);
            assert_eq!((name.as_str(), value), (new, reasons));
        }
        // Nothing renamed: nothing to do.
        assert!(freeze_property("handshake", &ConfigValue::Str("none".into())).is_none());
        assert!(freeze_property("doc", &ConfigValue::Str(wire::COMLINE_CALL_3.into())).is_none());
    }

    /// Every settings key that names the annotation or one of its codes, and
    /// what it's stored as: the same for the value and for where it was written.
    #[test]
    fn a_settings_key_is_stored_in_its_old_spelling() {
        let paths = [
            ("annotations.envelope.allowed", "annotations.framing.allowed"),
            ("annotations.waives.allowed", "annotations.unverified.allowed"),
            ("annotations.waives.strict", "annotations.unverified.strict"),
            ("struct.annotations.waives.allowed", "struct.annotations.unverified.allowed"),
            ("struct.field.annotations.waives.allowed", "struct.field.annotations.unverified.allowed"),
            ("error.annotations.waives.allowed", "error.annotations.unverified.allowed"),
            ("error.field.annotations.waives.strict", "error.field.annotations.unverified.strict"),
            ("protocol.annotations.waives.allowed", "protocol.annotations.unverified.allowed"),
            ("protocol.function.annotations.waives.strict", "protocol.function.annotations.unverified.strict"),
            ("diagnostics.waiver::bounded-size.level", "diagnostics.unverified::bounded-size.level"),
            // The envelope rename didn't reach a declaration's settings.
            ("protocol.annotations.envelope.allowed", "protocol.annotations.envelope.allowed"),
            // No key of the annotation's: nothing to rename.
            ("waives.allowed", "waives.allowed"),
            ("bounds.waives.max", "bounds.waives.max"),
            ("nowhere.annotations.waives.allowed", "nowhere.annotations.waives.allowed"),
            ("diagnostics.validation::deprecated-type-usage.level", "diagnostics.validation::deprecated-type-usage.level"),
        ];
        let dict = |path: &str| {
            let mut segments = path.split('.').rev();
            let leaf = (segments.next().unwrap().to_string(), SettingsValue::Bool(true));
            SettingsDict(segments.fold(BTreeMap::from([leaf]), |inner, segment| {
                BTreeMap::from([(segment.to_string(), SettingsValue::Dict(SettingsDict(inner)))])
            }))
        };
        for (new, old) in paths {
            assert_eq!(map_span_path(new), old);
            assert_eq!(map_span_path(old), new);
            assert_eq!(map_settings(&dict(new)).unwrap_or_else(|| dict(new)), dict(old), "{new}");
            assert_eq!(map_settings(&dict(old)).unwrap_or_else(|| dict(old)), dict(new), "{old}");
        }
    }

    /// A dictionary that holds several of them has each renamed in place, and
    /// the rest untouched.
    #[test]
    fn a_settings_dictionary_keeps_what_has_no_other_spelling() {
        let allowed = || SettingsValue::Dict(SettingsDict(BTreeMap::from([("allowed".to_string(), SettingsValue::Bool(true))])));
        let annotations = |names: &[&str]| {
            SettingsValue::Dict(SettingsDict(names.iter().map(|n| (n.to_string(), allowed())).collect()))
        };
        let settings = |names: &[&str]| SettingsDict(BTreeMap::from([("annotations".to_string(), annotations(names))]));
        let stored = map_settings(&settings(&["deprecated", "envelope", "waives"])).unwrap();
        assert_eq!(stored, settings(&["deprecated", "framing", "unverified"]));
        assert_eq!(map_settings(&stored).unwrap(), settings(&["deprecated", "envelope", "waives"]));
        assert!(map_settings(&settings(&["deprecated"])).is_none());
    }
}
