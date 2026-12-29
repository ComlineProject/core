//! Known `@key=value` annotations — metadata for consumers that need to
//! explain one, not an enforcement list. Same spirit as [`super::size`]
//! and [`super::vocabulary`]: core hosts this because it's a fact about
//! the language that would otherwise exist nowhere as structured data
//! (only as prose in `docs/docs/docs/design/core-target-contract.md`'s
//! "Per-call settings" section), not because core itself acts on every
//! entry.
//!
//! This is the whole list: core refuses a key that isn't here, and one
//! written where it doesn't go, when it compiles a schema
//! (`ir::compiler::annotation_forms`, core#171). An annotation can be a
//! promise, so a misspelled one that compiled would promise nothing. Only
//! compiling a source refuses it: a frozen schema that already holds another
//! key still reads.
//!
//! This is a static table, not a distributed registry `comline-rust`/
//! `comline-typescript` contribute their own entries into. Deliberate:
//! the language server and the playground editor need to show `@envelope`
//! help without linking any generator crate, and both a cross-crate
//! dependency and a `linkme`/`inventory`-style compile-time registry would
//! invert that — the latter also fights `wasm-opt`'s dead-code stripping
//! under the playground's release profile. [`AnnotationAuthority`] and
//! `consumed_by: &[&str]` already describe the distributed world on paper;
//! a future registry would only need to change how [`lookup`]/[`for_scope`]
//! are implemented, not [`AnnotationInfo`]'s shape.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use crate::config_value::{DictKey, StrVariant, ValueType};
use crate::wire::{official, WireKind};
use crate::schema::ir::frozen::unit::{property, ConfigValue, FrozenUnit};

/// Which declaration an `@key=value` annotation attaches to. The grammar
/// permits annotations on a `struct`, an `error`, a `Field`, a `protocol`,
/// a `Function` and a `type` alias (`grammar.rs`); `Leading` covers the
/// first three — a
/// struct's, an error's, and a protocol's own annotation sit in the same
/// "top level, right before the keyword" position, indistinguishable
/// without looking past the cursor at text that doesn't exist yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationScope {
    /// Top level, before `struct`, `error`, or `protocol`.
    Leading,
    /// Top level, before `type`. The same position as [`Self::Leading`];
    /// an editor that can see the keyword after it can tell them apart.
    TypeAlias,
    /// Inside a `struct`/`error` body, before a field.
    Field,
    /// Inside a `protocol` body, before a function.
    Function,
    /// Inside a function's parentheses, before an argument.
    Argument,
    /// Valid everywhere the grammar permits an annotation at all - matches
    /// every [`for_scope`] query regardless of which specific scope is
    /// asked for (`@settings` is the only entry using this today).
    Universal,
}

/// The declarations [`AnnotationScope::Leading`] covers. An editor can't tell
/// them apart before the keyword is written; a compiled schema can.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeadingKind {
    Struct,
    Error,
    Protocol,
}

/// Who actually reads an annotation. Distinct from `consumed_by` (the
/// *names* of consumers) — this is the coarser question of whether core
/// itself has an opinion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationAuthority {
    /// Core itself reads/validates it (`@validators`, via
    /// `ir::validation::validator`).
    Core,
    /// A target-language generator decides what it *means*; core checks
    /// only that the value has the declared shape (`@envelope`,
    /// `@timeout_ms`). Core used to have no opinion at all here and froze
    /// the value as opaque text - so `@timeout_ms = "abc"` and
    /// `@envelope = "nonsense"` both compiled clean and were silently
    /// dropped by whichever generator tried to read them.
    Target,
    /// Decided and documented (see `design/core-target-contract.md`); no
    /// consumer reads it yet.
    Advisory,
}

// The official formats, envelopes and handshakes, and their aliases, are
// declared by the embedded official wire entries package
// (`crate::wire::official`), not listed here. The constants below name
// the ones core and the generators act on, by the specification's catalog
// (`comline_catalog::wire`): its wire names, which is what a reader of the IR
// sees. The IR stores some under the spellings they had before (the
// catalog's `frozen_as`: `datagram@3`, `jsonrpc`), which
// `crate::wire::frozen` puts in and takes out.

/// The original comline.call envelope (`comline.call@1`): a request names its call
/// but not its protocol, so a transport carries one protocol, called one
/// way.
pub const ENVELOPE_CALL1: &str = comline_catalog::wire::COMLINE_CALL_1;

/// `comline.call@2`: the comline.call envelope whose frames say whether they're a
/// request or a reply, and which protocol they belong to - what calls in
/// both directions need.
pub const ENVELOPE_CALL2: &str = comline_catalog::wire::COMLINE_CALL_2;

/// `comline.call@3`: `comline.call@2`'s frames, with calls addressed by wire
/// number rather than position.
pub const ENVELOPE_CALL3: &str = comline_catalog::wire::COMLINE_CALL_3;

/// JSON-RPC 2.0, `jsonrpc@1`.
pub const ENVELOPE_JSONRPC: &str = comline_catalog::wire::JSONRPC_1;

/// The envelope a protocol gets when neither it (`@envelope`) nor its package
/// (`wire.envelope`) names one: a connection, so several protocols share a
/// transport and calls go both ways, addressed by wire number.
pub const DEFAULT_ENVELOPE: &str = ENVELOPE_CALL3;

/// What a protocol's frozen IR means when it carries no `@envelope`: core's
/// default before `comline.call@3`. A protocol that takes today's default has it
/// frozen in, so a version built before the flip reads as it was built, and
/// a package that states `comline.call@2` keeps the IR it had.
pub const IMPLICIT_ENVELOPE: &str = ENVELOPE_CALL2;

/// `comline.packed@1`: fixed-width fields back to back, varint lengths, no tags.
pub const FORMAT_PACKED: &str = comline_catalog::wire::COMLINE_PACKED_1;
/// JSON, a struct as an object.
pub const FORMAT_JSON: &str = comline_catalog::wire::JSON_1;
/// MessagePack, a struct as an array.
pub const FORMAT_MSGPACK: &str = comline_catalog::wire::MSGPACK_1;

/// The format a package speaks when its `wire.format` doesn't say.
pub const DEFAULT_FORMAT: &str = FORMAT_PACKED;

/// The official names of `kind`, quoted and comma-separated, as the
/// official package declares them.
fn official_names(kind: WireKind) -> String {
    official::names(kind).iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ")
}

/// Check a written wire format name against the official ones, returning
/// its canonical spelling.
pub fn check_format(written: &str) -> Result<&'static str, String> {
    official::resolve(WireKind::Format, written).ok_or_else(|| {
        format!(
            "wire format `{written}` isn't known: expected one of {}, or a namespaced format \
             this package or a dependency declares under `wire.declares`",
            official_names(WireKind::Format)
        )
    })
}

/// Check a written envelope name against the official ones, returning its
/// canonical spelling.
pub fn check_envelope(written: &str) -> Result<&'static str, String> {
    official::resolve(WireKind::Envelope, written).ok_or_else(|| {
        format!(
            "envelope `{written}` isn't known: expected one of {}, or a namespaced envelope this \
             package or a dependency declares under `wire.declares`",
            official_names(WireKind::Envelope)
        )
    })
}

/// How an envelope that names its calls does on a connection, `@envelope`'s `method_names`:
/// the function alone (`send`), or with its protocol (`chat.Chat/send`).
pub const METHOD_NAMES: &[&str] = &["bare", "qualified"];
const METHOD_NAME_STRINGS: &[StrVariant] = &[StrVariant::new("bare"), StrVariant::new("qualified")];

/// `@envelope`'s value: an official envelope's name, or the dictionary form,
/// of which the bare name is shorthand for `{ name = ... }`.
fn envelope_value() -> ValueType {
    let envelopes = ValueType::StrEnum(official::variants(WireKind::Envelope));
    let keys: &'static [DictKey] = Box::leak(Box::new([
        DictKey { required: true, ..DictKey::new("name", envelopes) },
        DictKey::new(
            "method_names",
            ValueType::AnyOf(&[ValueType::Keyword(METHOD_NAMES), ValueType::StrEnum(METHOD_NAME_STRINGS)]),
        ),
    ]));
    ValueType::AnyOf(Box::leak(Box::new([envelopes, ValueType::Dict(keys)])))
}

/// How an envelope that names its calls names them (`@envelope`'s `method_names`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MethodNames {
    /// The function's name alone. The default.
    #[default]
    Bare,
    /// `namespace.Protocol/function`.
    Qualified,
}

impl MethodNames {
    /// What `@envelope`'s value says: its `method_names`, else the default.
    /// `None` for a value that isn't one, which validation reports.
    pub fn of(value: &ConfigValue) -> Option<MethodNames> {
        match value.entry("method_names") {
            None => Some(MethodNames::Bare),
            Some(ConfigValue::Str(m) | ConfigValue::Name(m)) => match m.as_str() {
                "bare" => Some(MethodNames::Bare),
                "qualified" => Some(MethodNames::Qualified),
                _ => None,
            },
            Some(_) => None,
        }
    }

    /// What a protocol's `@envelope` says, of any envelope: validation has
    /// already refused `method_names` on one that doesn't name its calls.
    pub fn of_protocol(parameters: &[FrozenUnit]) -> MethodNames {
        property(parameters, "envelope").and_then(MethodNames::of).unwrap_or_default()
    }
}

/// A protocol's envelope, read from either form of `@envelope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvelopeValue {
    /// The canonical name (`jsonrpc`, `comline.call`, `comline.call@2`).
    pub name: &'static str,
    /// Meaningful under an envelope that names its calls only.
    pub method_names: MethodNames,
}

impl EnvelopeValue {
    /// An envelope written by name: `"jsonrpc"`, or a package's
    /// `wire.envelope`. `None` for a name that isn't known.
    pub fn named(written: &str) -> Option<EnvelopeValue> {
        Some(EnvelopeValue { name: canonical_value("envelope", written)?, method_names: MethodNames::Bare })
    }

    /// `@envelope`'s value, `"name"` or `{ name = ..., method_names = ... }`.
    /// **Every consumer reads `@envelope` through this**, so the two forms
    /// can't be told apart anywhere they mean the same. `None` for a value
    /// that isn't a valid envelope, which validation reports.
    pub fn of(value: &ConfigValue) -> Option<EnvelopeValue> {
        Some(EnvelopeValue { method_names: MethodNames::of(value)?, ..EnvelopeValue::named(value.wire_name()?)? })
    }

    /// A protocol's own `@envelope`, from its parameters.
    pub fn of_protocol(parameters: &[FrozenUnit]) -> Option<EnvelopeValue> {
        property(parameters, "envelope").and_then(EnvelopeValue::of)
    }
}

/// One parameter a handshake takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeParam {
    pub key: &'static str,
    /// What it decides, in a few words.
    pub summary: &'static str,
    /// What each of its values does.
    pub doc: &'static str,
    /// Every value it can have, its default first.
    pub values: &'static [&'static str],
    /// A wire parameter changes what the two ends exchange, so both have to
    /// agree on it and it's part of the handshake's parameter hash. Any other
    /// is a policy, which each end applies on its own.
    pub wire: bool,
}

/// `comline.handshake@2`'s parameters (runtime#15).
pub const HANDSHAKE2_PARAMS: &[HandshakeParam] = &[
    HandshakeParam {
        key: "scope",
        summary: "Whether a refusal reaches the protocol or the connection",
        doc: "Whether a protocol's refusal refuses that protocol alone (`protocol`) or the whole connection (`package`).",
        values: &["protocol", "package"],
        wire: false,
    },
    HandshakeParam {
        key: "newer_consumer",
        summary: "What a consumer with more functions gets",
        doc: "When the consumer has functions the provider lacks: `degrade` connects, and calls to them fail locally; `refuse` refuses the protocol.",
        values: &["degrade", "refuse"],
        wire: false,
    },
    HandshakeParam {
        key: "same_version_differs",
        summary: "What equal versions with different shapes get",
        doc: "When two versions are equal but their shapes differ: `refuse` refuses the protocol, `warn` connects and reports a warning, which gives up version honesty.",
        values: &["refuse", "warn"],
        wire: false,
    },
    HandshakeParam {
        key: "exchange",
        summary: "Who sends what in the handshake",
        doc: "Who sends what: `offer` is a hello, an answer and a verdict, `symmetric` has each end send a hello and a verdict.",
        values: &["offer", "symmetric"],
        wire: true,
    },
];

/// The parameters the handshake `name` takes. Only `comline.handshake@2` takes any: a
/// third party's profile can't declare parameters, as it can't for an envelope.
pub fn handshake_params(name: &str) -> &'static [HandshakeParam] {
    match name {
        "comline.handshake@2" => HANDSHAKE2_PARAMS,
        _ => &[],
    }
}

/// Check the parameters written for the handshake `name`. The error is a
/// sentence, for `config.idp`'s `handshake` and `@handshake` alike.
pub fn check_handshake_params<'a>(
    name: &str,
    written: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<(), String> {
    let params = handshake_params(name);
    let mut seen: Vec<&str> = vec![];
    for (key, value) in written {
        if seen.contains(&key) {
            return Err(format!("handshake parameter `{key}` is set twice"));
        }
        seen.push(key);
        if params.is_empty() {
            return Err(format!("handshake `{name}` takes no parameters, so `{key}` can't be set"));
        }
        let Some(param) = params.iter().find(|p| p.key == key) else {
            let expected: Vec<String> = params.iter().map(|p| format!("`{}`", p.key)).collect();
            return Err(format!(
                "`{key}` isn't a parameter of handshake `{name}`: expected {}",
                expected.join(", ")
            ));
        };
        if !param.values.contains(&value) {
            let expected: Vec<String> = param.values.iter().map(|v| format!("`{v}`")).collect();
            return Err(format!(
                "handshake `{name}`'s `{key}` can't be `{value}`: expected {}",
                expected.join(" or ")
            ));
        }
    }
    Ok(())
}

/// `@handshake`'s value: an official handshake's name, or the dictionary form,
/// of which the bare name is shorthand for `{ name = ... }`. The dictionary's
/// keys are `comline.handshake@2`'s; which handshake takes what is
/// [`check_handshake_params`]'s.
fn handshake_value() -> ValueType {
    let handshakes = ValueType::StrEnum(official::variants(WireKind::Handshake));
    let mut keys = vec![DictKey { required: true, ..DictKey::new("name", handshakes) }];
    for param in HANDSHAKE2_PARAMS {
        keys.push(handshake_param_key(param));
    }
    let keys: &'static [DictKey] = Box::leak(keys.into_boxed_slice());
    ValueType::AnyOf(Box::leak(Box::new([handshakes, ValueType::Dict(keys)])))
}

/// A handshake's parameter as a key: one of its values, bare or quoted.
pub(crate) fn handshake_param_key(param: &'static HandshakeParam) -> DictKey {
    let strings: Vec<StrVariant> = param.values.iter().map(|v| StrVariant::new(v)).collect();
    let alternatives = [ValueType::Keyword(param.values), ValueType::StrEnum(Box::leak(strings.into_boxed_slice()))];
    let sides = if param.wire { "Both ends must agree on it." } else { "Each end applies it on its own." };
    DictKey {
        docs: format!("{}.\n\n{} {sides}", param.summary, param.doc).leak(),
        default: Some(param.values[0]),
        ..DictKey::new(param.key, ValueType::AnyOf(Box::leak(Box::new(alternatives))))
    }
}

/// `@unverified`'s value: one reason, or a dictionary with a reason for each
/// guarantee given up, keyed by its catalog id. Which keys a protocol has to
/// write is [`crate::schema::ir::unverified`]'s to say, with its own
/// diagnostics, so the dictionary's entries aren't checked here.
pub(crate) fn unverified_value() -> ValueType {
    let keys: Vec<DictKey> = comline_catalog::sets::GUARANTEES
        .iter()
        .map(|id| DictKey {
            docs: "Why this guarantee is given up.",
            ..DictKey::new(id, ValueType::Str)
        })
        .collect();
    let keys: &'static [DictKey] = Box::leak(keys.into_boxed_slice());
    ValueType::AnyOf(Box::leak(Box::new([ValueType::Str, ValueType::Dict(keys)])))
}

/// A protocol's handshake, read from either form of `@handshake`. A parameter
/// written as its default is the same as one left out, so **the two forms, and
/// a default written out, can't be told apart anywhere they mean the same.**
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeValue {
    /// The canonical name, or a namespaced one as written.
    pub name: String,
    /// Those set to something other than their default.
    pub params: BTreeMap<String, String>,
}

impl HandshakeValue {
    /// `name`, with its parameters at their defaults.
    pub fn named(name: &str) -> HandshakeValue {
        HandshakeValue { name: canonical_value("handshake", name).unwrap_or(name).to_string(), params: BTreeMap::new() }
    }

    /// `name`, with the parameters written.
    pub fn with<'a>(name: &str, written: impl IntoIterator<Item = (&'a str, &'a str)>) -> HandshakeValue {
        let mut value = HandshakeValue::named(name);
        let known = handshake_params(&value.name);
        for (key, written) in written {
            let default = known.iter().find(|p| p.key == key).and_then(|p| p.values.first());
            if default != Some(&written) {
                value.params.insert(key.to_string(), written.to_string());
            }
        }
        value
    }

    /// `@handshake`'s value, `"name"` or `{ name = ..., k = v }`. `None` for a
    /// value that isn't a handshake, which validation reports.
    pub fn of(value: &ConfigValue) -> Option<HandshakeValue> {
        let entries = match value {
            ConfigValue::Dict(entries) => entries.as_slice(),
            _ => &[],
        };
        let params = entries.iter().filter(|(k, _)| k != "name").filter_map(|(k, v)| match v {
            ConfigValue::Str(v) | ConfigValue::Name(v) => Some((k.as_str(), v.as_str())),
            _ => None,
        });
        Some(HandshakeValue::with(value.wire_name()?, params))
    }

    /// The handshake a protocol's parameters select: its `@handshake`, which
    /// holds the package's or core's default where that isn't
    /// [`IMPLICIT_HANDSHAKE`], else that.
    pub fn of_protocol(parameters: &[FrozenUnit]) -> HandshakeValue {
        property(parameters, "handshake")
            .and_then(HandshakeValue::of)
            .unwrap_or_else(|| HandshakeValue::named(IMPLICIT_HANDSHAKE))
    }

    /// The value of `key`, its default if left out. `None` if this handshake
    /// doesn't take it.
    pub fn param(&self, key: &str) -> Option<&str> {
        let param = handshake_params(&self.name).iter().find(|p| p.key == key)?;
        Some(self.params.get(key).map_or(param.values[0], String::as_str))
    }

    /// What both ends must agree on: the non-default wire parameters. This,
    /// with the name, is what the parameter hash covers.
    pub fn wire_params(&self) -> BTreeMap<String, String> {
        let known = handshake_params(&self.name);
        self.params
            .iter()
            .filter(|(k, _)| known.iter().find(|p| p.key == k.as_str()).is_none_or(|p| p.wire))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Whether the two exchange the same bytes, whatever each end's policies.
    pub fn same_wire(&self, other: &HandshakeValue) -> bool {
        self.name == other.name && self.wire_params() == other.wire_params()
    }
}

/// Which side implements a protocol (`@provider`), or calls it
/// (`@consumer`): the side that dialled (`Client`), the side that accepted
/// (`Server`), or both (`Multiple`).
pub const SIDES: &[&str] = &["Server", "Client", "Multiple"];

/// The handshake a protocol runs when neither it nor its package names one,
/// and the package's protocols are all on [`DEFAULT_ENVELOPE`]: `comline.handshake@2`
/// needs a connection and the wire numbers `comline.call@3` carries. Any other
/// package gets [`IMPLICIT_HANDSHAKE`] instead: see
/// [`package_default_handshake`].
pub const DEFAULT_HANDSHAKE: &str = comline_catalog::wire::COMLINE_HANDSHAKE_2;

/// What a protocol's frozen IR means when it carries no `@handshake`: core's
/// default before `comline.handshake@2`, and still the default for a protocol on any
/// envelope but `comline.call@3`, which may not run on a connection.
pub const IMPLICIT_HANDSHAKE: &str = comline_catalog::wire::COMLINE_HANDSHAKE_1;

/// The handshake a protocol on `envelope` (canonical) gets when neither it
/// nor its package names one: [`DEFAULT_HANDSHAKE`] on [`DEFAULT_ENVELOPE`],
/// else [`IMPLICIT_HANDSHAKE`]. So writing the default envelope out changes
/// nothing, a package stating `comline.call@2` keeps the handshake it had, and
/// a lockstep envelope never gets a handshake that needs a connection.
pub fn default_handshake(envelope: &str) -> &'static str {
    if envelope == DEFAULT_ENVELOPE { DEFAULT_HANDSHAKE } else { IMPLICIT_HANDSHAKE }
}

/// The handshake a package's protocols get when neither they nor the
/// package name one, given each protocol's written annotations and the
/// package's envelope (its `wire.envelope`, else [`DEFAULT_ENVELOPE`]).
/// [`DEFAULT_HANDSHAKE`] only when every protocol is on `comline.call@3` and
/// names no other handshake: `comline.handshake@2` runs one handshake per connection,
/// so a package whose protocols can't share one keeps
/// [`IMPLICIT_HANDSHAKE`] for all of them, as before the defaults moved, and
/// is never refused for taking the defaults.
pub fn package_default_handshake<'a>(
    protocols: impl IntoIterator<Item = &'a [FrozenUnit]>,
    package_envelope: &str,
) -> &'static str {
    let all = protocols.into_iter().all(|parameters| {
        let envelope = match property(parameters, "envelope") {
            Some(value) => EnvelopeValue::of(value).map(|f| f.name),
            None => canonical_value("envelope", package_envelope),
        };
        let handshake = property(parameters, "handshake").map(HandshakeValue::of);
        envelope == Some(DEFAULT_ENVELOPE)
            && handshake.is_none_or(|h| h == Some(HandshakeValue::named(DEFAULT_HANDSHAKE)))
    });
    if all { DEFAULT_HANDSHAKE } else { IMPLICIT_HANDSHAKE }
}
/// The annotation that puts a protocol in a named set of protocols
/// (`@connection`). Read from the parsed schema and checked there, and never
/// frozen into the IR: set membership is recorded with core#302.
pub const CONNECTION: &str = "connection";

/// The official "no handshake": nothing sent, nothing checked.
pub const HANDSHAKE_NONE: &str = comline_catalog::wire::NONE;

/// Check a written handshake name against the official ones, returning
/// its canonical spelling. A namespaced name (`com.acme.hello@1`) is a
/// declared one, which [`check_handshake_or_namespaced`] lets through.
pub fn check_handshake(written: &str) -> Result<&'static str, String> {
    official::resolve(WireKind::Handshake, written).ok_or_else(|| {
        format!(
            "handshake `{written}` isn't known: expected {}, or a namespaced handshake this \
             package or a dependency declares under `wire.declares`",
            official_names(WireKind::Handshake)
        )
    })
}

/// An official name's canonical spelling, or a namespaced name as written:
/// whether a namespaced one is declared is checked once the package's
/// dependencies are known (see [`crate::wire::is_declared`]).
fn official_or_namespaced(
    official: Result<&'static str, String>,
    written: &str,
) -> Result<String, String> {
    match official {
        Ok(name) => Ok(name.to_string()),
        Err(_) if crate::wire::is_namespaced(written) && !crate::wire::is_official_namespace(written) => {
            Ok(written.to_string())
        }
        Err(message) => Err(message),
    }
}

/// [`check_format`], letting a namespaced name through.
pub fn check_format_or_namespaced(written: &str) -> Result<String, String> {
    official_or_namespaced(check_format(written), written)
}

/// [`check_envelope`], letting a namespaced name through.
pub fn check_envelope_or_namespaced(written: &str) -> Result<String, String> {
    official_or_namespaced(check_envelope(written), written)
}

/// [`check_handshake`], letting a namespaced name through.
pub fn check_handshake_or_namespaced(written: &str) -> Result<String, String> {
    official_or_namespaced(check_handshake(written), written)
}

/// Everything known about one `@key`.
pub struct AnnotationInfo {
    pub key: &'static str,
    /// Every scope it's valid in.
    pub scopes: &'static [AnnotationScope],
    /// Which declarations it goes on, of those [`AnnotationScope::Leading`]
    /// covers. Empty when `scopes` doesn't hold it.
    pub leading: &'static [LeadingKind],
    pub authority: AnnotationAuthority,
    /// One-line summary of what it does.
    pub description: &'static str,
    /// Plain-text behavior when the annotation is absent.
    pub default: &'static str,
    /// What this annotation's value must be. Machine-readable, so core
    /// can validate it, a generator can canonicalise it, and the editor
    /// can offer its real values - previously a prose string that only a
    /// human could read, which is why each consumer kept its own copy of
    /// e.g. `@envelope`'s accepted set.
    pub value: ValueType,
    /// Named consumers, as data rather than prose. Empty — not
    /// necessarily only for `authority: Advisory` — means nothing reads
    /// it yet.
    pub consumed_by: &'static [&'static str],
}

/// Every known annotation. Built once, on first use: `@envelope`'s and
/// `@handshake`'s accepted names come from the official wire entries package.
pub static KNOWN_ANNOTATIONS: LazyLock<Vec<AnnotationInfo>> = LazyLock::new(known_annotations);

fn known_annotations() -> Vec<AnnotationInfo> {
    vec![
    AnnotationInfo {
        key: "validators",
        scopes: &[AnnotationScope::Field, AnnotationScope::TypeAlias],
        leading: &[],
        authority: AnnotationAuthority::Core,
        description: "Attaches one or more named validators to this field, or to this \
                       type alias (checked wherever the alias is used).",
        default: "no validators run",
        value: ValueType::ValidatorList,
        consumed_by: &["`comline package build`'s validation pass"],
    },
    AnnotationInfo {
        key: "max_depth",
        scopes: &[AnnotationScope::Leading, AnnotationScope::TypeAlias],
        leading: &[LeadingKind::Struct],
        authority: AnnotationAuthority::Core,
        description: "How deeply a type that can contain itself nests: a decoder refuses a \
                       value nested deeper (core#98). Overrides `bounds.depth.max`.",
        default: "the `bounds.depth.max` setting, where one is set",
        value: ValueType::IntegerIn { min: 1, max: u32::MAX as i64 },
        consumed_by: &["`comline package build`'s bounds pass"],
    },
    AnnotationInfo {
        key: "id",
        scopes: &[AnnotationScope::Leading, AnnotationScope::Function],
        leading: &[LeadingKind::Protocol],
        authority: AnnotationAuthority::Core,
        description: "This protocol's or function's wire number, written out (a `u16`, unique \
                       among the package's protocols or the protocol's functions). Optional: \
                       every protocol and function gets a number in the version's facts, bound \
                       at `comline package release`. An id that history shows belonged to another item \
                       is refused.",
        default: "the number assigned in the version's facts",
        value: ValueType::IntegerIn { min: 0, max: u16::MAX as i64 },
        consumed_by: &["`comline package build`'s numbering (`comline_core::compat`)"],
    },
    AnnotationInfo {
        key: "timeout_ms",
        scopes: &[AnnotationScope::Function],
        leading: &[],
        authority: AnnotationAuthority::Target,
        description: "How long, in milliseconds, the client waits for the response before \
                       timing out. Request/response calls only — a one-way call has nothing \
                       to wait for.",
        default: "no timeout — waits indefinitely",
        value: ValueType::IntegerIn { min: 1, max: i64::MAX },
        consumed_by: &["the generated Rust client (`comline-rust`)"],
    },
    AnnotationInfo {
        key: "idempotent",
        scopes: &[AnnotationScope::Function],
        leading: &[],
        authority: AnnotationAuthority::Advisory,
        description: "Marks that calling this function twice has the same effect as calling \
                       it once — safe to retry.",
        default: "not idempotent",
        value: ValueType::Marker,
        consumed_by: &[],
    },
    AnnotationInfo {
        key: "envelope",
        scopes: &[AnnotationScope::Leading],
        leading: &[LeadingKind::Protocol],
        authority: AnnotationAuthority::Target,
        description: "The wire envelope the generated client/server use for this protocol: \
                       its name, or `{ name = \"jsonrpc\", method_names = qualified }` to set \
                       how JSON-RPC names calls (`bare`, the default: `send`; `qualified`: \
                       `chat.Chat/send`, which several protocols on one connection may need).",
        default: "the package's `wire.envelope`, else `comline.call@3` — Comline's compact binary \
                  envelope on a connection, calls addressed by wire number (`comline.call@2`: by \
                  position, the default before; `comline.call@1`: one protocol per transport)",
        value: envelope_value(),
        consumed_by: &["comline-rust's generator", "comline-typescript's generator"],
    },
    AnnotationInfo {
        key: "provider",
        scopes: &[AnnotationScope::Leading],
        leading: &[LeadingKind::Protocol],
        authority: AnnotationAuthority::Core,
        description: "Which side implements this protocol: `Server` (the side that accepted the \
                       connection), `Client` (the side that dialled; the server calls it) or \
                       `Multiple` (both, so calls go either way). Calls to a `Client` or \
                       `Multiple` protocol need an envelope that tells requests from replies \
                       (`@envelope = \"comline.call@3\"`, the default, or `\"jsonrpc\"`).",
        default: "Server",
        value: ValueType::Keyword(SIDES),
        consumed_by: &["core's validation pass", "comline-rust's generator", "comline-typescript's generator"],
    },
    AnnotationInfo {
        key: "consumer",
        scopes: &[AnnotationScope::Leading],
        leading: &[LeadingKind::Protocol],
        authority: AnnotationAuthority::Core,
        description: "Which side calls this protocol: the counterpart of `@provider`, which it \
                       follows from. Writing both is allowed, but they have to agree.",
        default: "the counterpart of `@provider`",
        value: ValueType::Keyword(SIDES),
        consumed_by: &["core's validation pass"],
    },
    AnnotationInfo {
        key: "handshake",
        scopes: &[AnnotationScope::Leading],
        leading: &[LeadingKind::Protocol],
        authority: AnnotationAuthority::Target,
        description: "What runs on a connection before the first call: `comline.handshake@1` checks that \
                       both ends share the schema, format and envelope; `comline.handshake@2` checks \
                       compatibility by each protocol's line, and takes parameters: \
                       `{ name = \"comline.handshake@2\", scope = package }` (`scope`, `newer_consumer`, \
                       `same_version_differs`, `exchange`); `none` sends and checks nothing. \
                       Overrides the package's `handshake` in `config.idp`.",
        default: "the package's `handshake`, else `comline.handshake@2` when all the package's protocols \
                  are on `comline.call@3`, and `comline.handshake@1` otherwise",
        value: handshake_value(),
        consumed_by: &["comline-rust's generator", "comline-typescript's generator"],
    },
    AnnotationInfo {
        key: CONNECTION,
        scopes: &[AnnotationScope::Leading],
        leading: &[LeadingKind::Protocol],
        authority: AnnotationAuthority::Core,
        description: "Puts this protocol in a named set of protocols that runs on a connection of \
                       its own, with its own `Services`, `connect` and `serve` and a Hello that \
                       lists only the set's members: a bare name, `@connection = admin`, or a \
                       list for a protocol in several sets, `@connection = [admin, public]`. A \
                       set is named by a bare identifier, never a string: lowercase \
                       `snake_case`, and not the name of a schema or protocol the generated \
                       `<set>_connection` would collide with. All or nothing: once one protocol is in a set, \
                       every protocol that runs on a connection must be, and one that runs on \
                       none can't be. A set needs a handshake that compares protocol by protocol \
                       and an envelope whose protocol numbers don't depend on position, read from \
                       the wire entries' facts (today `comline.handshake@2` with `comline.call@3`); its \
                       wire_entries are the package's `wire` and `handshake`, or the set's own in \
                       `config.idp`'s `connections`. A member's own `@envelope` and `@handshake` \
                       must agree with its set's. Forbidden with \
                       `annotations.connection.allowed = false`. Not part of the frozen schema \
                       (core#302).",
        default: "no sets: every protocol that runs on a connection is on the package's one \
                  connection",
        value: ValueType::AnyOf(&[ValueType::Name, ValueType::NameList]),
        consumed_by: &["core's connection-set checks (`schema::ir::compiler::connection_sets`)"],
    },
    AnnotationInfo {
        key: "unverified",
        scopes: &[
            AnnotationScope::Leading,
            AnnotationScope::TypeAlias,
            AnnotationScope::Field,
            AnnotationScope::Function,
            AnnotationScope::Argument,
        ],
        leading: &[LeadingKind::Struct, LeadingKind::Error, LeadingKind::Protocol],
        authority: AnnotationAuthority::Core,
        description: "Gives up guarantees Comline otherwise gives this protocol's peers, with \
                       the reason why. Core works out which (a `none` handshake gives up schema \
                       and wire agreement), and every consumer has to accept them. Required \
                       where something is given up; off by default \
                       (`annotations.unverified.allowed`). One reason for all of it, or a \
                       dictionary with a reason for each guarantee given up, by its id: \
                       `{ bounded_size = \"the uploader streams whatever it's given\" }`, \
                       written `@unverified(bounded_size = \"...\")` as well. Where it's \
                       written is its scope, and each guarantee allows the scopes the \
                       specification's catalog gives it: `bounded_size` down to a function, \
                       argument, field or type, where the marker acknowledges only what is \
                       reached through that element. An outer marker covers what is inside \
                       it, and core hints at the narrower placement \
                       (`unverified::narrower-placement`); `annotations.unverified.strict = \
                       true` requires the keyed form and each guarantee at the innermost scope \
                       its cause allows.",
        default: "nothing given up",
        value: unverified_value(),
        consumed_by: &["core's validation pass", "the consumer's `accept_unverified`"],
    },
    AnnotationInfo {
        key: "settings",
        scopes: &[AnnotationScope::Universal],
        leading: &[LeadingKind::Struct, LeadingKind::Error, LeadingKind::Protocol],
        authority: AnnotationAuthority::Core,
        description: "Opts a declaration into a named `settings NAME { ... }` preset declared \
                       in this schema, merged onto whatever settings already apply to it.",
        default: "no preset applied — only the package/schema-level settings apply",
        value: ValueType::Name,
        consumed_by: &[],
    },
    AnnotationInfo {
        key: "deprecated",
        scopes: &[
            AnnotationScope::Leading,
            AnnotationScope::TypeAlias,
            AnnotationScope::Field,
            AnnotationScope::Function,
        ],
        leading: &[LeadingKind::Struct, LeadingKind::Error, LeadingKind::Protocol],
        authority: AnnotationAuthority::Core,
        description: "Marks what it is written on as deprecated, in the generated documentation. \
                       Referencing a deprecated struct or type alias from a field, a function \
                       argument/return, or a type alias target is a warning too, naming this \
                       declaration and (if given) the message. Nothing warns on the use of a \
                       deprecated error, protocol, field or function yet.",
        default: "not deprecated",
        value: ValueType::BoolOrStr,
        consumed_by: &["core's own validation pass (`ir::validation::validator`)"],
    },
    ]
}

/// The human sentence describing what `@key`'s value must be - generated
/// from [`AnnotationInfo::value`] rather than written out, so the prose and
/// the check can never disagree.
pub fn describe_value(info: &AnnotationInfo) -> String {
    crate::config_value::describe(&info.value)
}

/// Fold a written value onto the canonical spelling its annotation
/// declares, e.g. `@envelope = "json-rpc"` to `jsonrpc`. `None` for a key
/// with no closed value set, or a value that isn't an accepted spelling.
///
/// **Every consumer that acts on a closed-set annotation should call
/// this** rather than matching the spellings itself. Each generator used
/// to keep its own copy of `@envelope`'s aliases, and they had already
/// drifted: the playground's omitted `json-rpc`, so a protocol the real
/// generators emitted as JSON-RPC rendered as comline.call there.
pub fn canonical_value(key: &str, written: &str) -> Option<&'static str> {
    let info = lookup(key)?;
    crate::config_value::canonicalize(&info.value, written)
}

/// Every spelling `@key` offers for completion - canonical forms only.
/// Empty for a key with no closed set.
pub fn value_spellings(key: &str) -> Vec<&'static str> {
    lookup(key).map(|i| crate::config_value::spellings(&i.value)).unwrap_or_default()
}

/// Look up a known annotation by its key (the part right after `@`, no
/// `=value`). `None` for anything not in [`KNOWN_ANNOTATIONS`], which a schema
/// can't be compiled with (see the module doc).
pub fn lookup(key: &str) -> Option<&'static AnnotationInfo> {
    KNOWN_ANNOTATIONS.iter().find(|a| a.key == key)
}

/// Every known annotation valid in `scope`, in table order. A
/// [`AnnotationScope::Universal`] entry (e.g. `@settings`) matches every
/// scope, not just a literal equal one.
pub fn for_scope(scope: AnnotationScope) -> impl Iterator<Item = &'static AnnotationInfo> {
    KNOWN_ANNOTATIONS
        .iter()
        .filter(move |a| a.scopes.iter().any(|&s| s == scope || s == AnnotationScope::Universal))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_names_are_the_catalogs_and_freeze_as_before() {
        use crate::wire::frozen::freeze_name;
        assert_eq!(freeze_name(ENVELOPE_CALL1), "datagram");
        assert_eq!(freeze_name(ENVELOPE_JSONRPC), "jsonrpc");
        assert_eq!(freeze_name(DEFAULT_ENVELOPE), "datagram@3");
        assert_eq!(freeze_name(DEFAULT_HANDSHAKE), "comline@2");
        assert_eq!(freeze_name(FORMAT_PACKED), "packed@1");
    }

    #[test]
    fn no_duplicate_keys() {
        let mut seen = std::collections::BTreeSet::new();
        for a in KNOWN_ANNOTATIONS.iter() {
            assert!(seen.insert(a.key), "duplicate annotation key: {}", a.key);
        }
    }

    #[test]
    fn an_annotation_names_its_declarations_exactly_when_it_goes_on_one() {
        for a in KNOWN_ANNOTATIONS.iter() {
            let leads = a.scopes.iter().any(|s| matches!(s, AnnotationScope::Leading | AnnotationScope::Universal));
            assert_eq!(leads, !a.leading.is_empty(), "{}", a.key);
        }
    }

    #[test]
    fn lookup_and_for_scope_agree_with_the_table() {
        assert!(lookup("validators").is_some());
        assert!(lookup("deprecated").is_some());
        assert!(lookup("nope").is_none());
        // id, timeout_ms, idempotent, unverified, deprecated (all Function), plus
        // settings (Universal).
        assert_eq!(for_scope(AnnotationScope::Function).count(), 6);
        // unverified, plus settings (Universal).
        let mut argument: Vec<_> = for_scope(AnnotationScope::Argument).map(|a| a.key).collect();
        argument.sort();
        assert_eq!(argument, ["settings", "unverified"]);
        // id, max_depth, envelope, provider, consumer, handshake, connection,
        // unverified, deprecated (all Leading), plus settings (Universal).
        assert_eq!(for_scope(AnnotationScope::Leading).count(), 10);
        // validators, deprecated, max_depth, plus settings (Universal).
        let mut alias: Vec<_> = for_scope(AnnotationScope::TypeAlias).map(|a| a.key).collect();
        alias.sort();
        assert_eq!(alias, ["deprecated", "max_depth", "settings", "unverified", "validators"]);
    }

    #[test]
    fn envelope_accepts_every_spelling_its_consumers_relied_on() {
        // The union of what the two generators and the playground each
        // matched on their own, before this became one table. The
        // playground's copy was missing `json-rpc` entirely.
        for spelling in ["jsonrpc", "json-rpc", "jsonrpc-2.0"] {
            assert_eq!(canonical_value("envelope", spelling), Some("jsonrpc@1"), "{spelling}");
        }
        assert_eq!(canonical_value("envelope", "comline.call@1"), Some("comline.call@1"));
        assert_eq!(canonical_value("envelope", "nonsense"), None);
        // The names before 0.17 are refused like any unknown name (core#341).
        for retired in ["datagram", "datagram@1", "comline.datagram", "datagram@3"] {
            assert_eq!(canonical_value("envelope", retired), None, "{retired}");
        }
    }

    #[test]
    fn an_envelope_reads_the_same_in_either_form() {
        let dict = |entries: &[(&str, ConfigValue)]| {
            ConfigValue::Dict(entries.iter().map(|(k, v)| (k.to_string(), v.clone())).collect())
        };
        let str = |s: &str| ConfigValue::Str(s.to_string());
        let jsonrpc = EnvelopeValue { name: "jsonrpc@1", method_names: MethodNames::Bare };
        assert_eq!(EnvelopeValue::of(&str("json-rpc")), Some(jsonrpc));
        assert_eq!(EnvelopeValue::of(&dict(&[("name", str("jsonrpc"))])), Some(jsonrpc));
        let qualified = EnvelopeValue { method_names: MethodNames::Qualified, ..jsonrpc };
        for written in [ConfigValue::Name("qualified".into()), str("qualified")] {
            assert_eq!(
                EnvelopeValue::of(&dict(&[("name", str("jsonrpc")), ("method_names", written)])),
                Some(qualified)
            );
        }
        assert_eq!(EnvelopeValue::of(&dict(&[("method_names", str("bare"))])), None, "no name");
        assert_eq!(EnvelopeValue::of(&dict(&[("name", str("jsonrpc")), ("method_names", str("loud"))])), None);
        assert_eq!(EnvelopeValue::of(&ConfigValue::Name("jsonrpc".into())), None, "unquoted");
    }

    #[test]
    fn wire_names_are_checked_and_canonical() {
        assert_eq!(check_format("comline.packed@1"), Ok("comline.packed@1"));
        assert_eq!(check_format("msgpack@1"), Ok("msgpack@1"));
        let err = check_format("packed").unwrap_err();
        assert!(err.contains("`comline.packed@1`, `json@1`, `msgpack@1`"), "{err}");
        assert_eq!(check_envelope("comline.call@1"), Ok("comline.call@1"));
        assert_eq!(check_envelope("json-rpc"), Ok("jsonrpc@1"));
        assert!(check_envelope("datagram@3").is_err());
        assert!(check_format("packed@1").is_err());
        assert!(check_handshake("comline@2").is_err());
        assert_eq!(check_envelope("comline.call@3"), Ok("comline.call@3"));
        assert!(check_envelope("comline.call@4").unwrap_err().contains("`comline.call@2`, `comline.call@3`"));
        assert_eq!(DEFAULT_ENVELOPE, ENVELOPE_CALL3);
        assert_eq!(IMPLICIT_ENVELOPE, ENVELOPE_CALL2);
        assert_eq!(DEFAULT_FORMAT, FORMAT_PACKED);
    }

    #[test]
    fn completion_offers_only_the_canonical_envelopes() {
        assert_eq!(value_spellings("envelope"), vec!["jsonrpc@1", "comline.call@1", "comline.call@2", "comline.call@3"]);
        // A key with no closed set has nothing to offer, rather than
        // the editor inventing something.
        assert!(value_spellings("timeout_ms").is_empty());
        assert!(value_spellings("nope").is_empty());
    }

    #[test]
    fn canonical_value_is_none_for_a_key_without_a_closed_set() {
        assert_eq!(canonical_value("timeout_ms", "100"), None);
        assert_eq!(canonical_value("nope", "whatever"), None);
    }

    #[test]
    fn every_entrys_prose_is_generated_from_its_declared_type() {
        for info in KNOWN_ANNOTATIONS.iter() {
            let described = describe_value(info);
            assert!(!described.is_empty(), "{}", info.key);
        }
        // Spot-check that the generated prose actually reflects the type.
        let envelope = lookup("envelope").unwrap();
        assert!(describe_value(envelope).contains("jsonrpc"));
        assert_eq!(describe_value(lookup("timeout_ms").unwrap()), "an integer of at least 1");
        assert_eq!(describe_value(lookup("id").unwrap()), "an integer from 0 to 65535");
    }

    #[test]
    fn handshake_names_are_checked_and_canonical() {
        assert_eq!(check_handshake("comline.handshake@1"), Ok("comline.handshake@1"));
        assert_eq!(check_handshake("comline.handshake@2"), Ok("comline.handshake@2"));
        assert_eq!(check_handshake("none"), Ok("none"));
        assert_eq!(value_spellings("handshake"), vec!["comline.handshake@1", "comline.handshake@2", "none"]);

        // A namespaced one isn't official; whether it's declared is checked
        // later, so the namespaced variant lets it through as written.
        assert!(check_handshake("com.acme.hello@1").is_err());
        assert_eq!(check_handshake_or_namespaced("com.acme.hello@1"), Ok("com.acme.hello@1".to_string()));

        for typo in ["comline", "comline@3", "None", "hello@1", "com.acme.hello"] {
            let err = check_handshake_or_namespaced(typo).unwrap_err();
            assert!(err.contains("`comline.handshake@1`, `comline.handshake@2`, `none`"), "{typo}: {err}");
        }
    }

    #[test]
    fn universal_scope_matches_every_scope() {
        for scope in [
            AnnotationScope::Leading,
            AnnotationScope::TypeAlias,
            AnnotationScope::Field,
            AnnotationScope::Function,
            AnnotationScope::Argument,
        ] {
            assert!(for_scope(scope).any(|a| a.key == "settings"));
        }
    }
}
