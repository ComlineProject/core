//! The profile schema: what a wire entry's `profile` file says about how it
//! encodes, as facts the version comparison turns into bumps.
//!
//! A pinned copy of `Profile`, `ProfileKind`, `Fact` and the fact list from
//! ComlineProject/runtime `runtime/conformance/src/profile.rs`, at rev
//! `cf5e06780793d8e71b0ec1133da8fd6c0e42b8e9` (spec 0.10), which reads the
//! profile format ComlineProject/specification defines (`specs/profile.cue`).
//! The specification's vectors are where the profiles are proven; core only
//! checks that a declared profile is one. When the profile format moves, this
//! copy moves with it, and the rev above changes. The fact list isn't part of
//! that copy: it's the catalog's (`comline-catalog`), so a fact the
//! specification adds, like 0.11's envelope fact `protocol`, is known here once
//! the catalog is pinned at it.
//!
//! A handshake's facts, `schema_agreement` and `wire_agreement`, are
//! what it establishes; one it doesn't state as `true` is given up
//! ([`Profile::establishes`]).

// Standard Uses
use std::collections::BTreeMap;

// Crate Uses
use crate::schema::ir::frozen::unit::Guarantee;

// External Uses
use comline_catalog::fact;
use serde_derive::{Deserialize, Serialize};


/// A wire entry's profile (`profiles/<name>.json`): facts about how it
/// encodes, which the version comparison turns into bumps. Each fact names
/// the vector cases that prove it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// Where the file finds its schema, which a reader ignores.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub name: String,
    pub kind: ProfileKind,
    pub facts: BTreeMap<String, Fact>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileKind {
    Format,
    Envelope,
    /// A handshake: what it establishes between the two ends. A fact it
    /// leaves out, or states `false`, isn't established.
    Handshake,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fact {
    /// The fact's value. A handshake's facts are JSON booleans, read as
    /// `"true"` / `"false"`; every other fact is a string.
    #[serde(with = "fact_value")]
    pub value: String,
    /// The cases that prove it. A handshake fact stated `false` claims
    /// nothing, so it names none.
    #[serde(default)]
    pub proven_by: Vec<String>,
}

/// A fact's value: a string, or a JSON boolean (a handshake's facts), held
/// as `"true"` / `"false"` and written back as a boolean.
mod fact_value {
    use serde::{Deserialize, Deserializer, Serializer};

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Written {
        Bool(bool),
        Str(String),
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        Ok(match Written::deserialize(d)? {
            Written::Bool(b) => b.to_string(),
            Written::Str(s) => s,
        })
    }

    pub fn serialize<S: Serializer>(value: &str, s: S) -> Result<S::Ok, S::Error> {
        match value {
            "true" => s.serialize_bool(true),
            "false" => s.serialize_bool(false),
            other => s.serialize_str(other),
        }
    }
}

impl ProfileKind {
    /// Every fact a profile of this kind states, with the values it may
    /// take, in the order profiles list them: the specification's catalog.
    /// The set is fixed: a new fact is a change to the comparison too.
    pub fn facts(self) -> impl Iterator<Item = &'static comline_catalog::Fact> {
        comline_catalog::facts_of(self.catalog_kind())
    }

    /// The catalog's name for this kind.
    pub fn catalog_kind(self) -> comline_catalog::Kind {
        match self {
            ProfileKind::Format => comline_catalog::Kind::Format,
            ProfileKind::Envelope => comline_catalog::Kind::Envelope,
            ProfileKind::Handshake => comline_catalog::Kind::Handshake,
        }
    }

    /// Whether a profile of this kind must state every fact. A handshake's
    /// may leave one out, which reads as `false`: not established.
    pub fn states_every_fact(self) -> bool {
        !matches!(self, ProfileKind::Handshake)
    }

    /// `a` or `an`, as goes before its name.
    pub fn article(self) -> &'static str {
        match self {
            ProfileKind::Envelope => "an",
            ProfileKind::Format | ProfileKind::Handshake => "a",
        }
    }

    pub fn as_str(self) -> &'static str {
        self.catalog_kind().as_str()
    }
}

impl Profile {
    /// Parse a profile and check it states exactly its kind's facts, each
    /// with a value that fact may take. The error is a sentence.
    pub fn parse(bytes: &[u8]) -> Result<Profile, String> {
        let profile: Profile =
            serde_json::from_slice(bytes).map_err(|e| format!("it isn't a profile: {e}"))?;
        for (fact, stated) in &profile.facts {
            let Some(known) = profile.kind.facts().find(|known| known.id == fact) else {
                let kind = profile.kind.as_str();
                let article = if kind.starts_with(['a', 'e', 'i', 'o', 'u']) { "an" } else { "a" };
                return Err(format!("it states `{fact}`, which isn't a fact of {article} {kind} profile"));
            };
            if !known.allows(&stated.value) {
                return Err(format!(
                    "its `{fact}` is `{}`: expected one of {}",
                    stated.value,
                    known.values.iter().map(|v| format!("`{}`", v.id)).collect::<Vec<_>>().join(", ")
                ));
            }
        }
        if profile.kind.states_every_fact() {
            if let Some(missing) = profile.kind.facts().find(|known| !profile.facts.contains_key(known.id)) {
                return Err(format!("it doesn't state `{}`", missing.id));
            }
        }
        Ok(profile)
    }

    /// The grammar an envelope writes a payload into (`payload`) or a format
    /// writes in (`output`), if any: `None` for an envelope that carries a
    /// payload as bytes, and for a format that writes bytes.
    pub fn grammar(&self) -> Option<String> {
        let (fact, none) = match self.kind {
            ProfileKind::Format => (fact::OUTPUT, "bytes"),
            ProfileKind::Envelope => (fact::PAYLOAD, "opaque"),
            ProfileKind::Handshake => return None,
        };
        self.facts.get(fact).map(|f| f.value.clone()).filter(|value| value != none)
    }

    /// Whether an envelope's request frame names the protocol it calls into
    /// (`protocol`): `Some(true)` for `named`, `Some(false)` for `unnamed`,
    /// and `None` for a profile that isn't an envelope's, or states some other
    /// value. A connection may carry several protocols only where it does.
    pub fn names_protocol(&self) -> Option<bool> {
        self.envelope_fact_is(fact::PROTOCOL, "named", "unnamed")
    }

    /// Whether an envelope carries calls both ways on one transport
    /// (`directions`): `Some(true)` for `both`, `Some(false)` for `one`, and
    /// `None` for a profile that isn't an envelope's, or states some other value.
    pub fn both_directions(&self) -> Option<bool> {
        self.envelope_fact_is(fact::DIRECTIONS, "both", "one")
    }

    /// What a handshake compares to judge two ends' schemas
    /// (`schema_comparison`): `per_protocol` or `whole_schema`, as the profile
    /// states it, else the catalog's default for a profile that leaves it out
    /// (`whole_schema`, the safe reading). `None` for a profile that isn't a
    /// handshake's.
    pub fn schema_comparison(&self) -> Option<String> {
        if self.kind != ProfileKind::Handshake {
            return None;
        }
        self.facts
            .get(fact::SCHEMA_COMPARISON)
            .map(|f| f.value.clone())
            .or_else(|| comline_catalog::fact(fact::SCHEMA_COMPARISON)?.default.map(String::from))
    }

    /// Whether a handshake judges each protocol on its own, by its line and
    /// shape (`schema_comparison = per_protocol`), so a change in one
    /// protocol refuses that protocol and not the rest. Sets of protocols on
    /// connections of their own need it. `None` for a profile that isn't a
    /// handshake's.
    pub fn compares_per_protocol(&self) -> Option<bool> {
        self.schema_comparison().map(|value| value == "per_protocol")
    }

    /// An envelope's two-valued `fact`: `Some(true)` when it states `yes`,
    /// `Some(false)` when it states `no`, else `None`.
    fn envelope_fact_is(&self, fact: &str, yes: &str, no: &str) -> Option<bool> {
        if self.kind != ProfileKind::Envelope {
            return None;
        }
        match self.facts.get(fact)?.value.as_str() {
            value if value == yes => Some(true),
            value if value == no => Some(false),
            _ => None,
        }
    }

    /// What an envelope states as `fact`; `None` for one this kind doesn't state.
    pub fn stated(&self, fact: &str) -> Option<String> {
        self.facts.get(fact).map(|f| f.value.clone())
    }

    /// The guarantees a handshake's profile states as established (its
    /// facts that are `true`, each establishing the guarantee the catalog
    /// names), sorted. Empty for a format or envelope.
    pub fn establishes(&self) -> Vec<Guarantee> {
        if self.kind != ProfileKind::Handshake {
            return vec![];
        }
        let mut set: Vec<Guarantee> = self
            .kind
            .facts()
            .filter(|known| self.facts.get(known.id).is_some_and(|f| f.value == "true"))
            // One core doesn't know isn't established: the protocol gives it
            // up, which fails closed. A test keeps core and the catalog
            // agreeing on every guarantee.
            .filter_map(|known| known.establishes.and_then(Guarantee::from_name))
            .collect();
        set.sort();
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every value core's logic compares a fact with (`diff`, `compat`,
    /// `unverified`, [`Profile::grammar`], [`Profile::establishes`]) is one
    /// the catalog lets that fact take, so none can silently never match.
    #[test]
    fn the_values_core_acts_on_are_the_catalogs() {
        let relied_on = [
            (fact::STRUCT_FIELDS, "by_name"),
            (fact::UNKNOWN_FIELD, "ignored"),
            (fact::MISSING_OPTIONAL, "absent"),
            (fact::ENUM_VARIANTS, "by_name"),
            (fact::OUTPUT, "bytes"),
            (fact::OUTPUT, "json"),
            (fact::CALLS, "by_name"),
            (fact::CALLS, "by_id"),
            (fact::DIRECTIONS, "one"),
            (fact::DIRECTIONS, "both"),
            (fact::PROTOCOL, "named"),
            (fact::PROTOCOL, "unnamed"),
            (fact::ERRORS, "by_name"),
            (fact::PAYLOAD, "opaque"),
            (fact::PAYLOAD, "json"),
            (fact::SCHEMA_AGREEMENT, "true"),
            (fact::WIRE_AGREEMENT, "true"),
            (fact::SCHEMA_COMPARISON, "per_protocol"),
            (fact::SCHEMA_COMPARISON, "whole_schema"),
        ];
        for (name, value) in relied_on {
            let known = comline_catalog::fact(name).unwrap();
            assert!(known.allows(value), "`{name}` can't be `{value}`");
        }
    }

    #[test]
    fn a_profile_is_held_to_the_catalogs_facts() {
        let profile = |facts: &str| format!(r#"{{ "name": "x@1", "kind": "envelope", "facts": {{ {facts} }} }}"#);
        let fact = |name: &str, value: &str| format!(r#""{name}": {{ "value": "{value}", "proven_by": ["x/a"] }}"#);
        let all = [
            fact("calls", "by_name"),
            fact("directions", "both"),
            fact("errors", "by_name"),
            fact("payload", "opaque"),
            fact("protocol", "named"),
        ];
        assert!(Profile::parse(profile(&all.join(", ")).as_bytes()).is_ok());

        let wrong = [fact("calls", "by_guess"), all[1].clone(), all[2].clone(), all[3].clone(), all[4].clone()];
        let error = Profile::parse(profile(&wrong.join(", ")).as_bytes()).unwrap_err();
        assert_eq!(error, "its `calls` is `by_guess`: expected one of `by_index`, `by_name`, `by_id`");

        let error = Profile::parse(profile(&all[1..].join(", ")).as_bytes()).unwrap_err();
        assert_eq!(error, "it doesn't state `calls`");

        let error = Profile::parse(profile(&all[..4].join(", ")).as_bytes()).unwrap_err();
        assert_eq!(error, "it doesn't state `protocol`");

        let extra = [all.join(", "), fact("struct_fields", "by_name")];
        let error = Profile::parse(profile(&extra.join(", ")).as_bytes()).unwrap_err();
        assert_eq!(error, "it states `struct_fields`, which isn't a fact of an envelope profile");
    }
}
