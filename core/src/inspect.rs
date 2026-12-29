//! What a package's protocols resolve to on the wire, and what they keep:
//! the model behind `comline inspect` and the language server's hover on a
//! protocol (cli#83).
//!
//! For each protocol, [`protocols`] reports the format, envelope and
//! handshake it uses, their parameters and where each came from
//! ([`Source`]), then every [`Guarantee`]: held or given up, why
//! ([`unverified::causes`]), the `@unverified` reason, and whether it's
//! been accepted ([`Acceptance`]).
//!
//! It reads only what compiling already produced; nothing is written.
//!
//! **Provenance** isn't in the frozen IR: compiling applies the package's
//! `wire.envelope` and `handshake` to every protocol that names none, so a
//! frozen `envelope` property doesn't say who wrote it. It's read from the
//! protocol's declaration instead (the schema's syntax tree, which a
//! compiled context keeps, a dependency's included): an `@envelope` or
//! `@handshake` written there is the protocol's own; anything else is the
//! package's, if its config names one, and core's otherwise.
//!
//! **Acceptance** is knowable one way only. A package lists, under each
//! dependency in its `config.idp`, what it accepts of that dependency's
//! `@unverified` protocols (`accept_unverified`), so for a dependency's
//! protocol the inspected package is the consumer, and it either accepts
//! it or doesn't. A package can't see its own consumers, so for its own
//! protocols acceptance is [`Acceptance::Unknown`].
//!
//! Compatibility facts (a protocol's line, wire number or shape hash)
//! aren't here: they need history, and `crate::compat` has them.

// Standard Uses
use std::collections::BTreeMap;

// Crate Uses
use crate::package::config::dependency::Acceptance as Entry;
use crate::package::config::ir::context::ProjectContext;
use crate::package::config::ir::frozen::FrozenUnit as ConfigUnit;
use crate::schema::ir::frozen::unit_items;
use crate::schema::idl::annotations::{DEFAULT_FORMAT, IMPLICIT_ENVELOPE};
#[cfg(test)]
use crate::schema::idl::annotations::{DEFAULT_ENVELOPE, DEFAULT_HANDSHAKE};
use crate::schema::idl::grammar::Declaration;
use crate::schema::ir::frozen::unit::{property, ConfigValue, FrozenUnit, Guarantee};
use crate::schema::ir::unverified::chain::{text, Chain, Chains};
use crate::schema::ir::unverified::{self, WireEntries};
use crate::schema::ir::provenance::Provenance;

// External Uses
use schemars::JsonSchema;
use serde_derive::{Deserialize, Serialize};


/// One protocol, as [`protocols`] reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProtocolSummary {
    /// The package that declares it: the inspected package's name, or the
    /// dependency's, as the inspected package names it.
    pub package: String,
    /// Whether it's a dependency's protocol rather than the package's own.
    pub dependency: bool,
    /// The schema it's in (`api`, or `billing::api` for a dependency's).
    pub schema: String,
    pub name: String,
    pub format: Choice,
    pub envelope: Choice,
    pub handshake: Choice,
    /// Whether it gives something up: some guarantee isn't held, whether the
    /// protocol's own `@unverified` or the package's `unverified` says why.
    pub unverified: bool,
    /// Every guarantee, in [`Guarantee::ALL`] order.
    pub guarantees: Vec<GuaranteeRow>,
}

/// A resolved wire entry: its name, its parameters and where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Choice {
    /// The name, canonical (`comline.call@2`, `jsonrpc`, `comline.handshake@1`).
    pub value: String,
    /// Its parameters (`@envelope`'s or `@handshake`'s dictionary form, less
    /// `name`), each
    /// value as written.
    pub params: BTreeMap<String, String>,
    pub source: Source,
}

/// Where a [`Choice`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The protocol's own `@envelope` or `@handshake`.
    Annotation,
    /// The package's `wire` or `handshake` in its `config.idp`.
    PackageDefault,
    /// Core's default (`comline.packed@1`, `comline.call@3`, `comline.handshake@2`; `comline.handshake@1`
    /// with a stated envelope; `comline.call@2` and `comline.handshake@1` for a version
    /// built before they moved).
    CoreDefault,
    /// The format JSON-RPC implies: JSON, when the package names no
    /// format.
    Envelope,
}

impl Source {
    /// In prose: `@envelope`, `config.idp`, `default`, `envelope`.
    pub fn describe(self, key: &str) -> String {
        match self {
            Source::Annotation => format!("@{key}"),
            Source::PackageDefault => "config.idp".to_string(),
            Source::CoreDefault => "default".to_string(),
            Source::Envelope => "implied by the envelope".to_string(),
        }
    }
}

/// One guarantee of one protocol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuaranteeRow {
    #[serde(with = "guarantee_name")]
    #[schemars(with = "String")]
    pub guarantee: Guarantee,
    pub held: bool,
    /// Why it's given up, one entry per cause ([`unverified::causes`]).
    /// Empty when held.
    pub causes: Vec<String>,

    /// What it's held on trust for, one entry each ([`unverified::unproven`]):
    /// a custom format or envelope ships vectors, and no run of an
    /// implementation against them is recorded. Absent when there's nothing,
    /// and when it's given up.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unproven: Vec<String>,

    /// The `@unverified` reason, when it's given up and the marker carries
    /// one: the plain form's, or the keyed form's for this guarantee. The
    /// package's, where it acknowledges the guarantee and the marker has none.
    pub reason: Option<String>,
    pub acceptance: Acceptance,
    /// The path to each cause of it, package by package, as this build
    /// computed them (core#314): one chain for each distinct path. Absent
    /// where they weren't computed (a version read back from the store, which
    /// keeps the set a protocol gives up and not the path to its causes) or
    /// where nothing is given up; never an empty list, which would read as
    /// "no chain".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chains: Option<Vec<ChainRow>>,
}

/// One chain: the path from a protocol to a cause of a guarantee it gives up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChainRow {
    /// Where the protocol reaches the first hop from (`Orders.send(o)`, one
    /// for each argument that reaches the same path). Metadata, not part of
    /// the chain's identity.
    pub from: Vec<String>,
    /// The declarations the path passes through, outward from the consumer,
    /// in the full namespace with `.` before a member: `c::api::Order.blob`.
    pub hops: Vec<String>,
    pub cause: CauseRow,
    /// Each package on the chain, consumer first.
    pub packages: Vec<ChainPackage>,
}

/// Where a chain ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CauseRow {
    /// `unbounded`, `unbounded_depth`, `wire`, `package_setting`,
    /// `protocol_setting` or `unseen` (a part of the chain the build couldn't
    /// see, which counts as given up).
    pub kind: String,
    /// The type, for a value without a maximum or a depth, as the schema
    /// writes it.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub ty: Option<String>,
    /// What the cause is, in words, for the kinds with no type: the wire entry
    /// and where it was declared, the setting, or what couldn't be seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// What one package on a chain says about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChainPackage {
    /// As its dependant names it.
    pub package: String,
    /// Whether the package is asked about the chain: a protocol of its own
    /// reaches the cause. A package whose types lie on the path and none of
    /// whose protocols reaches it is not asked.
    pub asked: bool,
    /// Whether the cause is in this package, whose reason travels with it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub origin: bool,
    /// The markers of the package that acknowledge the chain: on its part of
    /// the path, or on a protocol of its own that reaches the cause. Empty
    /// when none does.
    pub acknowledged_by: Vec<ChainMarker>,
}

/// A marker that acknowledges a chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChainMarker {
    /// `package`, `protocol`, `function`, `argument`, `field` or `type`.
    pub scope: String,
    /// Where it sits: `Orders`, `Order.blob`, `Orders.send(o)`.
    pub path: String,
    pub reason: String,
}

fn chain_row(chain: &Chain) -> ChainRow {
    let (kind, ty) = text::cause_kind(&chain.cause);
    ChainRow {
        from: chain.entries.clone(),
        hops: text::hops(chain, ""),
        cause: CauseRow {
            kind: kind.to_string(),
            ty: ty.map(str::to_string),
            detail: ty.is_none().then(|| text::cause(&chain.cause)),
        },
        packages: chain
            .links
            .iter()
            .map(|link| ChainPackage {
                package: text::package(chain, &link.package, ""),
                asked: link.asked,
                origin: link.origin,
                acknowledged_by: link
                    .acknowledged_by
                    .iter()
                    .map(|ack| ChainMarker {
                        scope: ack.scope.as_str().to_string(),
                        path: ack.path.clone(),
                        reason: ack.reason.clone(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// Whether a given-up guarantee has been accepted by a consumer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", tag = "state", content = "by")]
pub enum Acceptance {
    /// It's held: there's nothing to accept.
    NotNeeded,
    /// The package's own protocol: its consumers accept it in their own
    /// `config.idp`, which a package can't see.
    Unknown,
    /// A dependency's protocol, accepted by the inspected package (named).
    Accepted(String),
    /// A dependency's protocol the inspected package doesn't accept (the
    /// build refuses it).
    NotAccepted,
}

impl Acceptance {
    /// In prose, short: `-`, `unknown`, `accepted by app`, `not accepted`.
    pub fn describe(&self) -> String {
        match self {
            Acceptance::NotNeeded => "-".to_string(),
            Acceptance::Unknown => "unknown".to_string(),
            Acceptance::Accepted(by) => format!("accepted by {by}"),
            Acceptance::NotAccepted => "not accepted".to_string(),
        }
    }
}

/// [`Guarantee`] as its written name (`schema_agreement`).
mod guarantee_name {
    use crate::schema::ir::frozen::unit::Guarantee;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(guarantee: &Guarantee, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(guarantee.name())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Guarantee, D::Error> {
        let name = String::deserialize(d)?;
        Guarantee::from_name(&name)
            .ok_or_else(|| serde::de::Error::custom(format!("`{name}` isn't a guarantee")))
    }
}

/// Every protocol `context` compiled, its own then its dependencies', each
/// in schema and declaration order. Std's schemas are skipped.
pub fn protocols(context: &ProjectContext) -> Vec<ProtocolSummary> {
    let own_config = context.config_frozen.as_deref().unwrap_or(&[]);
    let own_name = context.config.name.value.to_string();
    let accepts = accepted(context);
    let all = WireEntries::of(context);

    let mut own = vec![];
    let mut theirs = vec![];
    for schema in &context.schema_contexts {
        let schema = schema.borrow();
        let dependency = match &schema.provenance {
            Provenance::Std => continue,
            Provenance::Own => None,
            Provenance::Dependency(package) => context
                .dependency_configs
                .iter()
                .find(|(name, _)| name == package)
                .map(|(name, units)| (name.as_str(), units.as_slice())),
        };
        let config = dependency.map(|(_, units)| units).unwrap_or(own_config);
        let (format, envelope) = crate::package::config::ir::frozen::wire(config);
        let wire_entries = WireEntries { format, envelope, ..all.clone() };

        let frozen = schema.frozen_schema.borrow();
        let Some(units) = frozen.as_ref() else { continue };
        for unit in units {
            let FrozenUnit::Protocol(unit_items::Protocol { name, parameters, .. }) = unit else { continue };
            let written = written_keys(&schema.declarations, name);
            let summary = summarize(Protocol {
                chains: context.protocol_chains(&schema.namespace, name),
                package: dependency.map(|(n, _)| n).unwrap_or(&own_name),
                dependency: dependency.is_some(),
                schema: schema.namespace.join("::"),
                name,
                parameters,
                written: &written,
                config,
                wire_entries: &wire_entries,
                accepted: dependency.map(|(dep, _)| {
                    (own_name.as_str(), accepts.get(dep).and_then(|protocols| protocols.get(name)))
                }),
            });
            if dependency.is_some() {
                theirs.push(summary);
            } else {
                own.push(summary);
            }
        }
    }
    own.extend(theirs);
    own
}

/// The protocol `name` in the schema `schema` (`api`, `billing::api`), if
/// `context` compiled it.
pub fn protocol(context: &ProjectContext, schema: &str, name: &str) -> Option<ProtocolSummary> {
    protocols(context).into_iter().find(|p| p.schema == schema && p.name == name)
}

struct Protocol<'a> {
    package: &'a str,
    dependency: bool,
    schema: String,
    name: &'a str,
    parameters: &'a [FrozenUnit],
    /// The annotation keys its declaration writes.
    written: &'a [String],
    /// Its package's frozen config.
    config: &'a [ConfigUnit],
    wire_entries: &'a WireEntries<'a>,
    /// For a dependency's protocol: the consumer, and what it accepts.
    accepted: Option<(&'a str, Option<&'a Entry>)>,
    /// The chains this build computed behind what it gives up, if it did.
    chains: Option<Chains>,
}

fn summarize(p: Protocol) -> ProtocolSummary {
    let (wire_format, wire_envelope) = crate::package::config::ir::frozen::wire(p.config);
    let package_handshake = p.config.iter().any(|u| matches!(u, ConfigUnit::Handshake(_)));

    let envelope = match property(p.parameters, "envelope") {
        Some(value) => {
            let (name, params) = split(value);
            let name = crate::schema::idl::annotations::canonical_value("envelope", &name)
                .map(str::to_string)
                .unwrap_or(name);
            // Core freezes the package's envelope, or its own default, into
            // every protocol that doesn't write one.
            let source = if p.written.iter().any(|k| k == "envelope") {
                Source::Annotation
            } else if wire_envelope.is_some() {
                Source::PackageDefault
            } else {
                Source::CoreDefault
            };
            Choice { value: name, params, source }
        }
        // Absent only where it's the implicit one, `comline.call@2`: the
        // package's, or a version built before core's default moved.
        None => match wire_envelope {
            Some(envelope) => Choice { value: envelope.to_string(), params: BTreeMap::new(), source: Source::PackageDefault },
            None => Choice { value: IMPLICIT_ENVELOPE.to_string(), params: BTreeMap::new(), source: Source::CoreDefault },
        },
    };

    let format = match wire_format {
        Some(format) => Choice { value: format.to_string(), params: BTreeMap::new(), source: Source::PackageDefault },
        None => match unverified::default_format(&envelope.value, p.wire_entries) {
            DEFAULT_FORMAT => Choice { value: DEFAULT_FORMAT.to_string(), params: BTreeMap::new(), source: Source::CoreDefault },
            format => Choice { value: format.to_string(), params: BTreeMap::new(), source: Source::Envelope },
        },
    };

    let handshake = {
        let value = unverified::handshake(p.parameters).to_string();
        let source = if p.written.iter().any(|k| k == "handshake") {
            Source::Annotation
        } else if package_handshake {
            Source::PackageDefault
        } else {
            Source::CoreDefault
        };
        let params = property(p.parameters, "handshake").map(|v| split(v).1).unwrap_or_default();
        Choice { value, params, source }
    };

    let causes = unverified::causes(p.parameters, p.wire_entries);
    let unproven = unverified::unproven(p.parameters, p.wire_entries);
    let frozen = unverified::frozen_set(p.parameters);
    // What an acceptance pinned to chains is held against: this build's, with
    // the packages named as the inspected package names them.
    let live = p
        .chains
        .as_ref()
        .map(|chains| unverified::pin::live(chains, ""));
    let guarantees = Guarantee::ALL
        .into_iter()
        .map(|guarantee| {
            let mut why: Vec<String> =
                causes.iter().filter(|(g, _)| *g == guarantee).map(|(_, c)| c.clone()).collect();
            // The frozen set is what the protocol gave up, and the one place
            // `bounded_size` is: `causes` never says it.
            let given_up = frozen.contains(&guarantee);
            if let Some(cause) = unverified::unrecorded_cause(guarantee).filter(|_| given_up && why.is_empty()) {
                why.push(cause.to_string());
            }
            let held = !given_up && why.is_empty();
            let acceptance = if held {
                Acceptance::NotNeeded
            } else {
                match p.accepted {
                    None => Acceptance::Unknown,
                    Some((consumer, Some(entry))) if entry.covers(guarantee, live.as_ref()) => {
                        Acceptance::Accepted(consumer.to_string())
                    }
                    Some(_) => Acceptance::NotAccepted,
                }
            };
            GuaranteeRow {
                guarantee,
                held,
                causes: why,
                unproven: unproven
                    .iter()
                    .filter(|(g, _)| held && *g == guarantee)
                    .map(|(_, why)| why.clone())
                    .collect(),
                reason: if held { None } else { unverified::reason_of(p.parameters, guarantee) },
                acceptance,
                chains: p
                    .chains
                    .as_ref()
                    .filter(|_| !held)
                    .map(|chains| chains.of(guarantee).map(chain_row).collect::<Vec<_>>())
                    .filter(|rows| !rows.is_empty()),
            }
        })
        .collect();

    ProtocolSummary {
        package: p.package.to_string(),
        dependency: p.dependency,
        schema: p.schema,
        name: p.name.to_string(),
        format,
        envelope,
        handshake,
        // What's given up, not who says why: a protocol only the package's
        // `unverified` covers has no marker. `bounded_size` is in the frozen
        // set alone.
        unverified: !frozen.is_empty() || !causes.is_empty(),
        guarantees,
    }
}

/// An `@envelope` or `@handshake` value's name and its other entries, each as
/// written.
pub(crate) fn split(value: &ConfigValue) -> (String, BTreeMap<String, String>) {
    match value {
        ConfigValue::Dict(entries) => {
            let mut name = String::new();
            let mut params = BTreeMap::new();
            for (key, value) in entries {
                if key == "name" {
                    name = render(value);
                } else {
                    params.insert(key.clone(), render(value));
                }
            }
            (name, params)
        }
        other => (render(other), BTreeMap::new()),
    }
}

/// A parameter value, as written, less a string's quotes.
fn render(value: &ConfigValue) -> String {
    match value {
        ConfigValue::Marker => String::new(),
        ConfigValue::Bool(b) => b.to_string(),
        ConfigValue::Integer(i) => i.to_string(),
        ConfigValue::Str(s) | ConfigValue::Name(s) | ConfigValue::Path(s) | ConfigValue::FString(s) => s.clone(),
        ConfigValue::Dict(entries) => {
            let inner: Vec<String> = entries.iter().map(|(k, v)| format!("{k} = {}", render(v))).collect();
            format!("{{ {} }}", inner.join(", "))
        }
    }
}

/// The annotation keys the declaration of protocol `name` writes.
fn written_keys(declarations: &[rust_sitter::Spanned<Declaration>], name: &str) -> Vec<String> {
    declarations
        .iter()
        .find_map(|d| match &d.value {
            Declaration::Protocol(protocol) if protocol.name() == name => {
                Some(protocol.annotations().iter().map(|a| a.key.to_string()).collect())
            }
            _ => None,
        })
        .unwrap_or_default()
}

/// What the package accepts of each dependency's protocols:
/// dependency -> protocol -> the guarantees, or the chains to their causes.
fn accepted(context: &ProjectContext) -> BTreeMap<String, BTreeMap<String, Entry>> {
    crate::package::config::dependency::DependencyConfig::parse_dependencies(&context.config.assignments)
        .unwrap_or_default()
        .into_iter()
        .map(|(name, dep)| (name, dep.accept_unverified.into_iter().collect()))
        .collect()
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn package(dir: &Path, config: &str, schema: &str) {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let name = dir.file_name().unwrap().to_str().unwrap();
        std::fs::write(
            dir.join("config.idp"),
            format!("congregation {name}\nspecification_version = 1\n{config}"),
        )
        .unwrap();
        std::fs::write(dir.join("src/api.ids"), schema).unwrap();
    }

    fn row(summary: &ProtocolSummary, guarantee: Guarantee) -> &GuaranteeRow {
        summary.guarantees.iter().find(|r| r.guarantee == guarantee).unwrap()
    }

    #[test]
    fn a_handshakes_parameters_show_as_a_envelopes_do() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        package(
            &app,
            "wire = { handshake = { name = \"comline.handshake@2\" scope = \"package\" } }\n",
            "@handshake = { name = \"comline.handshake@2\", exchange = symmetric }\nprotocol Own {\n    function f();\n}\n\n\
             protocol Inherits {\n    function f();\n}\n",
        );
        let context = crate::package::build::compile_package(&app).unwrap();
        let protocols = protocols(&context);
        let own = protocols.iter().find(|p| p.name == "Own").unwrap();
        assert_eq!(own.handshake.value, "comline.handshake@2");
        assert_eq!(own.handshake.source, Source::Annotation);
        assert_eq!(own.handshake.params.get("exchange").map(String::as_str), Some("symmetric"));
        let inherits = protocols.iter().find(|p| p.name == "Inherits").unwrap();
        assert_eq!(inherits.handshake.source, Source::PackageDefault);
        assert_eq!(inherits.handshake.params.get("scope").map(String::as_str), Some("package"));
    }

    #[test]
    fn core_defaults_hold_everything() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        package(&app, "", "protocol Plain {\n    function ping();\n}\n");
        let context = crate::package::build::compile_package(&app).unwrap();

        let [plain] = protocols(&context).try_into().unwrap();
        assert_eq!((plain.package.as_str(), plain.schema.as_str(), plain.name.as_str()), ("app", "api", "Plain"));
        assert!(!plain.dependency && !plain.unverified);
        for (choice, value) in [(&plain.format, DEFAULT_FORMAT), (&plain.envelope, DEFAULT_ENVELOPE), (&plain.handshake, DEFAULT_HANDSHAKE)] {
            assert_eq!((choice.value.as_str(), choice.source), (value, Source::CoreDefault));
            assert!(choice.params.is_empty());
        }
        assert_eq!(plain.guarantees.len(), Guarantee::ALL.len());
        for row in &plain.guarantees {
            assert!(row.held && row.causes.is_empty() && row.reason.is_none(), "{row:?}");
            assert_eq!(row.acceptance, Acceptance::NotNeeded);
        }
    }

    #[test]
    fn each_choice_says_where_it_came_from() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        package(
            &app,
            "wire = { envelope = \"comline.call@1\" handshake = \"comline.handshake@1\" }\n\
             settings = { annotations = { unverified = { allowed = true } envelope = { allowed = true } } }\n",
            "protocol Defaults {\n    function ping();\n}\n\n\
             @envelope = { name = \"jsonrpc\", method_names = \"qualified\" }\n\
             @handshake = \"none\"\n@unverified = \"the 2009 gateway\"\n\
             protocol Own {\n    function ping();\n}\n",
        );
        let context = crate::package::build::compile_package(&app).unwrap();
        let [defaults, own] = protocols(&context).try_into().unwrap();

        assert_eq!((defaults.envelope.value.as_str(), defaults.envelope.source), ("comline.call@1", Source::PackageDefault));
        assert_eq!((defaults.handshake.value.as_str(), defaults.handshake.source), ("comline.handshake@1", Source::PackageDefault));
        assert_eq!((defaults.format.value.as_str(), defaults.format.source), (DEFAULT_FORMAT, Source::CoreDefault));
        assert!(defaults.guarantees.iter().all(|r| r.held));

        assert_eq!((own.envelope.value.as_str(), own.envelope.source), ("jsonrpc@1", Source::Annotation));
        assert_eq!(own.envelope.params, BTreeMap::from([("method_names".to_string(), "qualified".to_string())]));
        assert_eq!((own.handshake.value.as_str(), own.handshake.source), ("none", Source::Annotation));
        assert_eq!((own.format.value.as_str(), own.format.source), (crate::schema::idl::annotations::FORMAT_JSON, Source::Envelope));
        assert!(own.unverified);
        for guarantee in [Guarantee::SchemaAgreement, Guarantee::WireAgreement] {
            let row = row(&own, guarantee);
            assert!(!row.held);
            assert_eq!(row.causes, ["handshake `none`"]);
            assert_eq!(row.reason.as_deref(), Some("the 2009 gateway"));
            assert_eq!(row.acceptance, Acceptance::Unknown);
        }
        for guarantee in [Guarantee::WireConformance, Guarantee::VersionHonesty] {
            assert!(row(&own, guarantee).held);
            assert_eq!(row(&own, guarantee).reason, None);
        }

        // `--json`: guarantees by their written names, the rest snake_case.
        let json = serde_json::to_value(&own).unwrap();
        assert_eq!(json["guarantees"][0]["guarantee"], "schema_agreement");
        assert_eq!(json["guarantees"][0]["acceptance"], serde_json::json!({ "state": "unknown" }));
        assert_eq!(json["format"]["source"], "envelope");
        let back: ProtocolSummary = serde_json::from_value(json).unwrap();
        assert_eq!(back, own);
    }

    #[test]
    fn an_envelope_with_a_grammar_gets_the_format_that_writes_it() {
        for (payload, format, source) in [
            ("json", "json@1", Source::Envelope),
            ("opaque", "comline.packed@1", Source::CoreDefault),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let app = tmp.path().join("app");
            std::fs::create_dir_all(app.join("profiles")).unwrap();
            std::fs::write(
                app.join("profiles/f.json"),
                format!(
                    r#"{{ "name": "com.acme.f@1", "kind": "envelope",
                         "facts": {{ "calls": {{ "value": "by_name" }}, "directions": {{ "value": "both" }},
                                    "errors": {{ "value": "by_name" }}, "payload": {{ "value": "{payload}" }},
                                    "protocol": {{ "value": "named" }} }} }}"#
                ),
            )
            .unwrap();
            package(
                &app,
                "wire = { declares = {\n    \"com.acme.f@1\" = { kind = \"envelope\" profile = \"profiles/f.json\" }\n} }\n\
                 settings = { annotations = { unverified = { allowed = true } envelope = { allowed = true } } }\n",
                "@envelope = \"com.acme.f@1\"\n@unverified = \"no vectors yet\"\nprotocol P {\n    function ping();\n}\n",
            );
            let context = crate::package::build::compile_package(&app).unwrap();
            let [p] = protocols(&context).try_into().unwrap();
            assert_eq!((p.format.value.as_str(), p.format.source), (format, source), "{payload}");
        }
    }

    #[test]
    fn a_custom_wire_without_vectors_gives_up_conformance() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        std::fs::create_dir_all(app.join("profiles")).unwrap();
        std::fs::write(
            app.join("profiles/f.json"),
            r#"{ "name": "com.acme.f@1", "kind": "envelope",
                 "facts": { "calls": { "value": "by_name" }, "directions": { "value": "both" }, "errors": { "value": "by_name" },
                            "payload": { "value": "opaque" }, "protocol": { "value": "named" } } }"#,
        )
        .unwrap();
        package(
            &app,
            "wire = { declares = {\n    \"com.acme.f@1\" = { kind = \"envelope\" profile = \"profiles/f.json\" }\n} }\n\
             settings = { annotations = { unverified = { allowed = true } envelope = { allowed = true } } }\n",
            "@envelope = \"com.acme.f@1\"\n@unverified = \"no vectors yet\"\nprotocol P {\n    function ping();\n}\n",
        );
        let context = crate::package::build::compile_package(&app).unwrap();
        let [p] = protocols(&context).try_into().unwrap();
        let row = row(&p, Guarantee::WireConformance);
        assert!(!row.held);
        assert_eq!(row.causes, ["envelope `com.acme.f@1` ships no conformance vectors"]);
        assert_eq!(row.reason.as_deref(), Some("no vectors yet"));
        assert!(row.unproven.is_empty(), "it's given up: {row:?}");
        assert!(row_held(&p, Guarantee::SchemaAgreement));
    }

    /// Vectors keep the guarantee, and don't show that an implementation passes
    /// them (core#430).
    #[test]
    fn a_custom_wire_with_vectors_is_held_and_says_no_run_is_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        std::fs::create_dir_all(app.join("profiles")).unwrap();
        let by = r#""proven_by": ["f/a"]"#;
        std::fs::write(
            app.join("profiles/f.json"),
            format!(
                r#"{{ "name": "com.acme.f@1", "kind": "envelope", "facts": {{
                    "calls": {{ "value": "by_name", {by} }}, "directions": {{ "value": "both", {by} }},
                    "errors": {{ "value": "by_name", {by} }}, "payload": {{ "value": "opaque", {by} }},
                    "protocol": {{ "value": "named", {by} }} }} }}"#
            ),
        )
        .unwrap();
        std::fs::write(
            app.join("profiles/f.vectors.json"),
            r#"{ "feature": "f", "cases": [
                { "id": "f/a", "op": "request", "input": { "envelope": "com.acme.f@1" }, "bytes": "", "expect": "reject" }
            ] }"#,
        )
        .unwrap();
        package(
            &app,
            "wire = { declares = {\n    \"com.acme.f@1\" = { kind = \"envelope\" profile = \"profiles/f.json\" }\n} }\n\
             settings = { annotations = { envelope = { allowed = true } } }\n",
            "@envelope = \"com.acme.f@1\"\nprotocol Custom {\n    function ping();\n}\n\n\
             protocol Official {\n    function ping();\n}\n",
        );
        let context = crate::package::build::compile_package(&app).unwrap();
        let [custom, official] = protocols(&context).try_into().unwrap();

        let conformance = row(&custom, Guarantee::WireConformance);
        assert!(conformance.held && conformance.causes.is_empty(), "{conformance:?}");
        assert_eq!(
            conformance.unproven,
            ["envelope `com.acme.f@1` ships vectors, and no run of an implementation is recorded"]
        );
        let others = custom.guarantees.iter().filter(|r| r.guarantee != Guarantee::WireConformance);
        for row in others.chain(&official.guarantees) {
            assert!(row.unproven.is_empty(), "{row:?}");
        }
    }

    fn row_held(summary: &ProtocolSummary, guarantee: Guarantee) -> bool {
        row(summary, guarantee).held
    }

    #[cfg(feature = "deps")]
    #[test]
    fn a_dependencys_protocol_is_accepted_by_the_consumer() {
        let tmp = tempfile::tempdir().unwrap();
        let billing = tmp.path().join("billing");
        package(
            &billing,
            "wire = { handshake = \"none\" }\nsettings = { annotations = { unverified = { allowed = true } } }\n",
            "@unverified = \"checked out of band\"\nprotocol Billing {\n    function charge();\n}\n",
        );
        let app = tmp.path().join("app");
        package(
            &app,
            "dependencies = {\n    billing = {\n        path = \"../billing\"\n        \
             accept_unverified = { Billing = [\"schema_agreement\", \"wire_agreement\"] }\n    }\n}\n",
            "protocol Mine {\n    function ping();\n}\n",
        );
        let context = crate::package::build::compile_package(&app).unwrap();
        let [mine, billing] = protocols(&context).try_into().unwrap();
        assert!(!mine.dependency);
        assert_eq!((billing.package.as_str(), billing.schema.as_str()), ("billing", "billing::api"));
        assert!(billing.dependency);
        // The dependency's own default, not the consumer's.
        assert_eq!((billing.handshake.value.as_str(), billing.handshake.source), ("none", Source::PackageDefault));
        for guarantee in [Guarantee::SchemaAgreement, Guarantee::WireAgreement] {
            let row = row(&billing, guarantee);
            assert!(!row.held);
            assert_eq!(row.reason.as_deref(), Some("checked out of band"));
            assert_eq!(row.acceptance, Acceptance::Accepted("app".to_string()));
        }
        assert_eq!(protocol(&context, "billing::api", "Billing"), Some(billing));
        assert_eq!(protocol(&context, "api", "Billing"), None);
    }

    #[cfg(feature = "deps")]
    #[test]
    fn a_dependencys_protocol_accepted_by_its_chains_is_accepted_only_for_those() {
        let tmp = tempfile::tempdir().unwrap();
        let billing = tmp.path().join("billing");
        package(
            &billing,
            "wire = { handshake = \"none\" }\nsettings = { annotations = { unverified = { allowed = true } } }\n",
            "@unverified = \"checked out of band\"\nprotocol Billing {\n    function charge();\n}\n",
        );
        let app = tmp.path().join("app");
        // Both chains are the package's `handshake = "none"`; only one is pinned,
        // so building refuses, and the entry with both pins builds.
        let write = |pins: &str| {
            package(
                &app,
                &format!(
                    "dependencies = {{\n    billing = {{\n        path = \"../billing\"\n        \
                     accept_unverified = {{ Billing = {{ {pins} }} }}\n    }}\n}}\n"
                ),
                "protocol Mine {\n    function ping();\n}\n",
            );
        };
        write("schema_agreement = [[\"wire.handshake = none\"]]");
        let err = crate::package::build::compile_package(&app)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("`wire_agreement` through a cause that was not accepted"),
            "{err}"
        );

        write("schema_agreement = [[\"wire.handshake = none\"]] wire_agreement = [[\"wire.handshake = none\"]]");
        let context = crate::package::build::compile_package(&app).unwrap();
        let [_, billing] = protocols(&context).try_into().unwrap();
        for guarantee in [Guarantee::SchemaAgreement, Guarantee::WireAgreement] {
            assert_eq!(
                row(&billing, guarantee).acceptance,
                Acceptance::Accepted("app".to_string())
            );
        }
    }

    #[test]
    fn a_protocol_only_the_package_covers_is_unverified_with_the_packages_reasons() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        package(
            &app,
            "wire = { handshake = \"none\" }\nunverified = {\n    schema_agreement = \"pinned by contract\"\n    \
             wire_agreement = \"one wire entry only\"\n}\n\
             settings = { annotations = { unverified = { allowed = true } } }\n",
            "protocol Gateway {\n    function ping();\n}\n",
        );
        let context = crate::package::build::compile_package(&app).unwrap();
        let [gateway] = protocols(&context).try_into().unwrap();
        // No marker of its own, and still unverified.
        assert!(gateway.unverified);
        assert_eq!(row(&gateway, Guarantee::SchemaAgreement).reason.as_deref(), Some("pinned by contract"));
        assert_eq!(row(&gateway, Guarantee::WireAgreement).reason.as_deref(), Some("one wire entry only"));
        assert!(row(&gateway, Guarantee::VersionHonesty).held);
    }

    #[test]
    fn a_protocol_that_gave_up_bounded_size_doesnt_hold_it() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        package(
            &app,
            "settings = { annotations = { unverified = { allowed = true } } }\n",
            "struct Blob {\n    data: string\n}\n\n\
             @unverified = \"free-form upload\"\nprotocol Upload {\n    function put(b: Blob);\n}\n",
        );
        let context = crate::package::build::compile_package(&app).unwrap();
        let [upload] = protocols(&context).try_into().unwrap();
        assert!(upload.unverified);
        let size = row(&upload, Guarantee::BoundedSize);
        assert!(!size.held);
        assert_eq!(size.causes, [unverified::UNBOUNDED_CAUSE]);
        assert_eq!(size.reason.as_deref(), Some("free-form upload"));
        assert_eq!(size.acceptance, Acceptance::Unknown);
        // Only what the frozen set lists is given up.
        for row in upload.guarantees.iter().filter(|r| r.guarantee != Guarantee::BoundedSize) {
            assert!(row.held, "{row:?}");
        }
    }

    #[cfg(feature = "deps")]
    #[test]
    fn a_dependencys_given_up_bounded_size_is_accepted_not_unneeded() {
        let tmp = tempfile::tempdir().unwrap();
        let upload = tmp.path().join("upload");
        package(
            &upload,
            "settings = { annotations = { unverified = { allowed = true } } }\n",
            "struct Blob {\n    data: string\n}\n\n\
             @unverified = \"free-form upload\"\nprotocol Upload {\n    function put(b: Blob);\n}\n",
        );
        let app = tmp.path().join("app");
        package(
            &app,
            "dependencies = {\n    upload = {\n        path = \"../upload\"\n        \
             accept_unverified = { Upload = [\"bounded_size\"] }\n    }\n}\n",
            "protocol Mine {\n    function ping();\n}\n",
        );
        let context = crate::package::build::compile_package(&app).unwrap();
        let upload = protocol(&context, "upload::api", "Upload").unwrap();
        let size = row(&upload, Guarantee::BoundedSize);
        assert!(!size.held);
        assert_eq!(size.causes, [unverified::UNBOUNDED_CAUSE]);
        assert_eq!(size.acceptance, Acceptance::Accepted("app".to_string()));
    }
}
