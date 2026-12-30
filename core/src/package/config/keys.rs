//! What `config.idp` accepts, for what isn't Rust: every key, with its type,
//! its allowed values, its default and its docs.
//!
//! [`json`] writes [`Manifest`]'s own description of itself as the committed
//! `schemas/config-idp.json`, which the editor extension generates its completion
//! and hover from (comline-vscode#31). Nothing is stated here: a key is a field of
//! the manifest, so what reads it and what describes it are one thing.
//!
//! `settings` is described only as a dictionary of settings: its keys are the
//! settings registry's ([`crate::settings`]), and the language server serves
//! inside it.

use serde_json::{json, Value};

use crate::config_value::{DictKey, ItemKind, StrVariant, ValueType};
use crate::package::config::manifest::read::FromConfig;
use crate::package::config::manifest::Manifest;
use crate::wire::official;

/// The version of the JSON this module writes ([`json`]), for a reader to
/// refuse a shape it doesn't know.
pub const SCHEMA_VERSION: u32 = 2;

/// The keys `config.idp` takes at its root.
pub fn keys() -> &'static [DictKey] {
    crate::config_value::dict_keys(&Manifest::value_type()).expect("a manifest is a dictionary")
}

/// [`keys`] as the JSON committed in `schemas/config-idp.json`.
pub fn json() -> Value {
    json!({
        "$comment": "Generated from comline_core::package::config::manifest; regenerate with \
                     `COMLINE_BLESS=1 cargo test -p comline-core --lib config::keys`.",
        "version": SCHEMA_VERSION,
        "keys": keys().iter().map(key_json).collect::<Vec<_>>(),
    })
}

fn key_json(key: &DictKey) -> Value {
    let mut json = json!({
        "key": key.key,
        "summary": key.summary(),
        "description": key.description(),
        "value": value_json(&key.value),
    });
    if key.required {
        json["required"] = true.into();
    }
    if let Some(default) = key.default {
        json["default"] = default.into();
    }
    json
}

fn value_json(value: &ValueType) -> Value {
    let canonical = |variants: &[StrVariant]| variants.iter().map(|v| v.canonical).collect::<Vec<_>>();
    match value {
        ValueType::IntegerOf(values) => json!({ "kind": "integer", "values": values }),
        ValueType::Str => json!({ "kind": "string" }),
        ValueType::Address(schemes) => json!({ "kind": "string", "schemes": schemes }),
        ValueType::StrEnum(variants) => json!({ "kind": "choice", "values": canonical(variants) }),
        // A name a package declares under `wire.declares` is allowed too.
        ValueType::WireEntry(kind) => {
            json!({ "kind": "choice", "values": official::names(*kind), "namespaced": true })
        }
        ValueType::Keyword(words) => json!({ "kind": "keyword", "values": words }),
        ValueType::Ref(ItemKind::Registry) => json!({ "kind": "reference", "to": "registry" }),
        ValueType::Ref(ItemKind::Settings) => json!({ "kind": "reference", "to": "settings" }),
        ValueType::List(item) => json!({ "kind": "list", "item": value_json(item) }),
        ValueType::Dict(keys) => {
            json!({ "kind": "dictionary", "fields": keys.iter().map(key_json).collect::<Vec<_>>() })
        }
        ValueType::Map(entry) => json!({ "kind": "map", "entry": key_json(entry) }),
        ValueType::AnyOf(types) => {
            json!({ "kind": "oneOf", "alternatives": types.iter().map(value_json).collect::<Vec<_>>() })
        }
        ValueType::Settings => json!({ "kind": "settings" }),
        other => unreachable!("only an annotation or a setting takes {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    fn schema_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../schemas/config-idp.json")
    }

    /// `schemas/config-idp.json` is generated from [`keys`]. Regenerate it
    /// with `COMLINE_BLESS=1 cargo test -p comline-core --lib config::keys`.
    #[test]
    fn the_committed_schema_matches_the_table() {
        let generated = serde_json::to_string_pretty(&json()).unwrap() + "\n";
        let path = schema_path();
        if std::env::var_os("COMLINE_BLESS").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &generated).unwrap();
            return;
        }
        let committed = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            committed == generated,
            "{} is out of date with comline_core::package::config::manifest - regenerate it with \
             `COMLINE_BLESS=1 cargo test -p comline-core --lib config::keys`",
            path.display()
        );
    }

    #[test]
    fn every_key_has_prose() {
        fn check(key: &DictKey) {
            assert!(!key.summary().is_empty(), "{} has no docs", key.key);
            check_value(&key.value);
        }
        fn check_value(value: &ValueType) {
            match value {
                ValueType::Dict(keys) => keys.iter().for_each(check),
                ValueType::Map(entry) => check(entry),
                ValueType::AnyOf(types) => types.iter().for_each(check_value),
                ValueType::List(item) => check_value(item),
                _ => {}
            }
        }
        keys().iter().for_each(check);
    }
}

/// What the manifest says it accepts, held to what it reads.
#[cfg(test)]
mod reader_tests {
    use super::*;
    use crate::package::config::ir::context::Origin;
    use crate::package::config::ir::interpreter::{interpret, ProjectInterpreter};

    /// A name for an entry the user names, from what names it.
    fn example_name(placeholder: &str) -> String {
        match placeholder {
            "<language>#<version>" => "rust#1.70.0".into(),
            // The official package declares bare names, and has these profiles.
            "<name>@<number>" => "\"comline.packed@1\"".into(),
            other => other
                .trim_matches(|c| c == '<' || c == '>')
                .replace(' ', "_"),
        }
    }

    /// A value of `shape` the reader takes, written at `path`; every
    /// alternative of a `OneOf` at the top, the first one anywhere deeper.
    /// `poisoned` is the path of a dictionary to give a key that isn't one.
    fn samples(path: &str, shape: &ValueType, poisoned: Option<&str>) -> Vec<String> {
        match shape {
            ValueType::AnyOf(alternatives) => alternatives
                .iter()
                .flat_map(|a| samples(path, a, poisoned))
                .collect(),
            ValueType::IntegerOf(values) => vec![values[0].to_string()],
            ValueType::Address(schemes) => vec![format!("\"{}example.com/registry\"", schemes[0])],
            ValueType::Keyword(words) => vec![words[0].to_string()],
            ValueType::Ref(ItemKind::Registry) => vec!["std::publish::MAINSTREAM_REGISTRY".into()],
            // Needs the package it names, which `resolve_cross_package_settings` finds.
            ValueType::Ref(ItemKind::Settings) => vec![],
            ValueType::Str => vec![match path {
                "id" => format!("\"{}\"", "0123456789abcdef".repeat(2)),
                "wire.declares.<name>@<number>.profile" => "\"profiles/comline.packed@1.json\"".into(),
                "code_generation.languages.<language>#<version>.generator.name" => "\"comline/rust\"".into(),
                "code_generation.languages.<language>#<version>.generator.version" => "\"0.3.0\"".into(),
                "code_generation.languages.<language>#<version>.generator.hash" => {
                    format!("\"blake3:{}\"", "0123456789abcdef".repeat(4))
                }
                _ => "\"text\"".into(),
            }],
            // `comline.handshake@1` takes no parameters, which the dictionary writes.
            ValueType::WireEntry(_) if path.ends_with("handshake.name") => vec!["\"comline.handshake@2\"".into()],
            ValueType::WireEntry(kind) => vec![format!("\"{}\"", official::names(*kind)[0])],
            ValueType::StrEnum(variants) => vec![format!("\"{}\"", variants[0].canonical)],
            ValueType::List(item) => {
                vec![format!("[{}]", samples(path, item, poisoned).remove(0))]
            }
            // A dependency takes the keys of one source, which the table
            // says in prose: a sample for each.
            ValueType::Dict(keys) if path == "dependencies.<dependency name>" => [
                &["path", "hash", "accept_unverified"][..],
                &["version", "uri", "commit", "hash", "accept_unverified"],
                &["version", "uri", "hash", "signature", "accept_unverified"],
            ]
            .iter()
            .map(|source| {
                let keys: Vec<&DictKey> =
                    keys.iter().filter(|k| source.contains(&k.key)).collect();
                dictionary(path, &keys, poisoned)
            })
            .collect(),
            ValueType::Dict(keys) => {
                vec![dictionary(path, &keys.iter().collect::<Vec<_>>(), poisoned)]
            }
            ValueType::Map(entry) => {
                samples(&format!("{path}.{}", entry.key), &entry.value, poisoned)
                    .into_iter()
                    .map(|value| format!("{{ {} = {value} }}", example_name(entry.key)))
                    .collect()
            }
            ValueType::Settings => vec!["{ mode = replace }".into()],
            other => unreachable!("{other:?}"),
        }
    }

    /// A dictionary of `keys` written at `path`, as [`samples`] writes one.
    fn dictionary(path: &str, keys: &[&DictKey], poisoned: Option<&str>) -> String {
        let mut entries: Vec<String> = keys
            .iter()
            .map(|k| {
                // The first alternative, but where the poisoned
                // dictionary is one of them (a set's `handshake`
                // is a name or a dictionary), that one.
                let mut options = samples(&format!("{path}.{}", k.key), &k.value, poisoned);
                let at = options
                    .iter()
                    .position(|v| poisoned.is_some() && v.contains("zz_not_a_key"))
                    .unwrap_or(0);
                format!("{} = {}", k.key, options.swap_remove(at))
            })
            .collect();
        if poisoned == Some(path) {
            entries.push("zz_not_a_key = \"text\"".into());
        }
        format!("{{ {} }}", entries.join("\n"))
    }

    /// What the reader makes of `key = value`, in the official package, which has
    /// the profiles `wire.declares` reads.
    fn read(key: &str, value: &str) -> Result<(), String> {
        let edition = if key == "specification_version" { "" } else { "specification_version = 1\n" };
        let source = format!("congregation sample\n{edition}{key} = {value}\n");
        let mut context =
            ProjectInterpreter::from_config_source(&source).map_err(|e| e.to_string())?;
        context.origin = Origin::Official;
        interpret::interpret_context(&context, None).map(|_| ()).map_err(|e| e.to_string())
    }

    #[test]
    fn the_reader_takes_every_key_the_table_lists() {
        for key in keys() {
            for value in samples(key.key, &key.value, None) {
                if let Err(error) = read(key.key, &value) {
                    panic!(
                        "the table says `{} = {value}` is valid, the reader says: {error}",
                        key.key
                    );
                }
            }
        }
    }

    /// Every dictionary the table closes: a key it doesn't list is refused.
    /// Not `unverified`, whose entries are judged where the guarantees are
    /// known; the reader's keys are held to the table below instead.
    #[test]
    fn the_reader_refuses_a_key_the_table_does_not_list() {
        fn dictionaries(path: &str, shape: &ValueType, found: &mut Vec<String>) {
            match shape {
                ValueType::Dict(keys) => {
                    found.push(path.to_string());
                    for key in *keys {
                        dictionaries(&format!("{path}.{}", key.key), &key.value, found);
                    }
                }
                ValueType::Map(entry) => {
                    dictionaries(&format!("{path}.{}", entry.key), &entry.value, found)
                }
                ValueType::AnyOf(alternatives) => alternatives
                    .iter()
                    .for_each(|a| dictionaries(path, a, found)),
                ValueType::List(item) => dictionaries(path, item, found),
                _ => {}
            }
        }

        let mut closed = 0;
        for key in keys() {
            let mut found = vec![];
            dictionaries(key.key, &key.value, &mut found);
            for path in found {
                if path.rsplit('.').next() == Some("unverified") {
                    continue;
                }
                closed += 1;
                let value = samples(key.key, &key.value, Some(&path))
                    .into_iter()
                    .find(|v| v.contains("zz_not_a_key"))
                    .unwrap_or_else(|| panic!("no sample reaches `{path}`"));
                assert!(
                    read(key.key, &value).is_err(),
                    "the reader takes a key the table doesn't list in `{path}`:\n{} = {value}",
                    key.key
                );
            }
        }
        assert!(closed >= 7, "only {closed} dictionaries were checked");
    }
}
