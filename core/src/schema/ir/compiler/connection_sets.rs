//! Named connection sets: `@connection = admin`, or a list
//! (`@connection = [admin, public]`), puts a protocol in a set that runs on a
//! connection of its own (core#300, core#301). This reads the annotation from
//! the parsed schema and checks it, the package's `connections` table and the
//! wire entries of every set, collecting every error.
//!
//! **Not frozen.** `@connection` is read here, from the source, and
//! `annotation_units` leaves it out of the frozen IR, so a package hashes the
//! same with the annotation as without it. Set membership enters the IR, with
//! the version rules that go with it, in core#302. Until then [`resolve`]'s
//! sets are kept beside the compiled package
//! (`ProjectContext::connection_sets`), which a stored version doesn't have.
//! The permission to write it (`annotations.connection.allowed`) is still the
//! settings gate's: [`with_gate_units`] hands it the annotation without
//! freezing it.
//!
//! **What a set needs of its wire is read from its facts**, never from
//! their names. A handshake has to state `schema_comparison = per_protocol`
//! (a handshake that doesn't state it is `whole_schema`, the catalog's default
//! for the fact, and one with no profile at all, `none`, sends no Hello that
//! could enforce anything), and an envelope `protocol = named`,
//! `directions = both` and `calls = by_id`: its frames say which protocol a
//! call is for, and a protocol's number doesn't depend on its position. Today
//! that is `comline.handshake@2` with `comline.call@3`; a handshake or envelope that states
//! the same facts is as good, and one that doesn't isn't, whatever it is
//! called.
//!
//! **Which protocols run on a connection** is read the same way: one whose
//! envelope says whether a frame is a request or a reply (`directions = both`)
//! can share a transport with others; lockstep `comline.call@1` can't.

use std::collections::{BTreeMap, BTreeSet};

use comline_catalog::fact;

use crate::config_value;
use crate::diagnostics::{Diagnostic, DiagnosticCode};
use crate::wire::{official, WireKind};
use crate::package::config::ir::frozen::FrozenUnit as ConfigUnit;
use crate::package::config::ir::interpreter::freezing::SetWire;
use crate::schema::idl::annotations::{self, HandshakeValue, CONNECTION};
use crate::schema::idl::grammar::{Annotation, AnnotationValue, Expression};
use crate::schema::ir::compiler::interpreter::incremental::config_value_of;
use crate::schema::ir::frozen::unit::{property, ConfigValue, FrozenUnit};
use crate::schema::ir::frozen::unit_items;
use crate::schema::ir::package_wire::PackageWire;
use crate::schema::ir::unverified::{default_format, envelope_fact, WireEntries};

const UNASSIGNED: DiagnosticCode = DiagnosticCode::error("connection::unassigned");
const NOT_ON_A_CONNECTION: DiagnosticCode =
    DiagnosticCode::error("connection::not-on-a-connection");
const NAME_TAKEN: DiagnosticCode = DiagnosticCode::error("connection::name-taken");
const BAD_SET_NAME: DiagnosticCode = DiagnosticCode::error("connection::bad-set-name");
const UNSUPPORTED_WIRE: DiagnosticCode =
    DiagnosticCode::error("connection::unsupported-wire");
const WIRE_MISMATCH: DiagnosticCode = DiagnosticCode::error("connection::wire-mismatch");
const UNKNOWN_SET: DiagnosticCode = DiagnosticCode::error("connection::unknown-set");
const DUPLICATE_SET: DiagnosticCode = DiagnosticCode::error("connection::duplicate-set");
const EMPTY_LIST: DiagnosticCode = DiagnosticCode::error("connection::empty-list");
const ANNOTATION_VALUE_MISMATCH: DiagnosticCode =
    DiagnosticCode::error("validation::annotation-value-mismatch");

/// What an envelope has to state for a set's protocols to share a connection
/// and be numbered by what they are, not where they stand: the fact, the value
/// and why.
const ENVELOPE_NEEDS: &[(&str, &str, &str)] = &[
    (
        fact::PROTOCOL,
        "named",
        "a call has to say which protocol it is for",
    ),
    (
        fact::DIRECTIONS,
        "both",
        "a frame has to say whether it is a request or a reply",
    ),
    (
        fact::CALLS,
        "by_id",
        "a protocol's number must not depend on its position",
    ),
];

/// A set's name as written in a `@connection`, where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetName {
    pub text: String,
    pub span: (usize, usize),
}

/// What a protocol's `@connection` says.
#[derive(Debug, Clone)]
pub enum Reading {
    /// The sets it names, in the order written.
    Sets(Vec<SetName>),
    /// `@connection = []`: it names no set, which is its own error. Neither
    /// a protocol left out nor in a set.
    Empty(Diagnostic),
    /// A value that isn't a name or a list of names. Its error is this; the
    /// protocol is neither left out nor in a set.
    Invalid(Diagnostic),
}

/// One protocol of the package, as the checks read it.
#[derive(Debug, Clone)]
pub struct Protocol {
    /// Which of the package's schemas it is in, for the caller to render a
    /// finding against.
    pub schema: usize,
    pub name: String,
    pub span: (usize, usize),
    /// `@connection`, where the protocol writes one.
    pub connection: Option<Reading>,
    /// What the protocol writes itself of its envelope and handshake: its
    /// frozen parameters before the package's are added.
    pub parameters: Vec<FrozenUnit>,
}

impl Protocol {
    /// A protocol with these `annotations`, in schema `schema`.
    pub fn read(
        schema: usize,
        name: &str,
        span: (usize, usize),
        annotations: &[&Annotation],
        parameters: Vec<FrozenUnit>,
    ) -> Protocol {
        let connection = annotations
            .iter()
            .find(|a| a.key() == CONNECTION)
            .map(|annotation| read_annotation(annotation, name, span));
        Protocol {
            schema,
            name: name.to_string(),
            span,
            connection,
            parameters,
        }
    }
}

/// A finding, with the schema it is about: `None` for one about `config.idp`.
#[derive(Debug, Clone)]
pub struct Finding {
    pub schema: Option<usize>,
    pub diagnostic: Diagnostic,
}

/// What the checks read of the package besides its protocols.
pub struct Package<'a> {
    /// The package's envelope and handshake, which a set takes where it states
    /// none.
    pub wire: &'a PackageWire,
    /// `connections` in `config.idp`: each set that states its own.
    pub table: &'a [(String, SetWire)],
    /// The namespaces of the package's own schemas (`src/shop_connection.ids`
    /// is `shop_connection`), which a set's generated name can't be.
    pub schemas: &'a [Vec<String>],
    /// The wire entries a name can be declared by.
    pub wire_entries: &'a WireEntries<'a>,
}

/// A set as a package that passed [`check`] has it: who is in it, and the wire
/// it runs on. What generated code needs to know of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionSet {
    pub name: String,
    /// Its protocols, in the package's schema and declaration order.
    pub members: Vec<Member>,
    /// Its format: its own, else the package's, else its envelope's default.
    pub format: String,
    /// Its envelope: its own, else the package's.
    pub envelope: String,
    /// Its handshake: its own, else the package's.
    pub handshake: HandshakeValue,
}

/// A protocol of a [`ConnectionSet`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The schema that declares it (`["shop", "admin"]`).
    pub namespace: Vec<String>,
    pub name: String,
    /// The handshake it runs in this set: the one it writes, else the set's.
    /// Its name and wire parameters are the set's; its policies may not be.
    pub handshake: HandshakeValue,
}

/// `@connection`'s value: a bare name, or a list of bare names.
fn read_annotation(annotation: &Annotation, protocol: &str, span: (usize, usize)) -> Reading {
    let context = format!("protocol '{protocol}'");
    let mismatch = |message: String, help: String| {
        Reading::Invalid(
            Diagnostic::new(ANNOTATION_VALUE_MISMATCH, message)
                .with_context(context.clone())
                .with_help(help)
                .with_span(span),
        )
    };
    let takes = annotations::lookup(CONNECTION)
        .map(|info| config_value::describe(&info.value))
        .unwrap_or_default();
    let wrong = |found: config_value::ValueForm<'_>| {
        format!("'@{CONNECTION}' must be {takes}, got {found}")
    };
    let help = format!(
        "a set is named by a bare identifier, never a string: `@{CONNECTION} = admin`, or \
         `@{CONNECTION} = [admin, public]` for a protocol in several sets"
    );

    let Some(assignment) = &annotation.assignment else {
        let found = if annotation.call.is_some() {
            config_value::ValueForm::Dict
        } else {
            config_value::ValueForm::Marker
        };
        return mismatch(wrong(found), help);
    };
    match &assignment.value {
        AnnotationValue::Scalar(Expression::Identifier(name)) => Reading::Sets(vec![SetName {
            text: name.text.clone(),
            span,
        }]),
        AnnotationValue::Scalar(expression) => {
            let value = config_value_of(expression);
            let help = match expression {
                // The one mistake worth a fix: the name, quoted.
                Expression::String(quoted) => format!(
                    "drop the quotes: `@{CONNECTION} = {}`. {help}",
                    quoted.value
                ),
                _ => help,
            };
            mismatch(wrong(value.form()), help)
        }
        AnnotationValue::Dict(_) => mismatch(wrong(config_value::ValueForm::Dict), help),
        AnnotationValue::List(list) if list.items.is_empty() => Reading::Empty(
            Diagnostic::new(EMPTY_LIST, format!("'@{CONNECTION} = []' names no set"))
                .with_context(context.clone())
                .with_help(format!(
                    "name at least one set, `@{CONNECTION} = admin`, or remove `@{CONNECTION}` \
                     to leave the protocol out of the sets, which a package with sets can't \
                     do for a protocol that runs on a connection"
                ))
                .with_span(span),
        ),
        AnnotationValue::List(list) => {
            let mut names = vec![];
            for call in &list.items {
                if call.call.is_some() {
                    return mismatch(
                        format!(
                            "'@{CONNECTION}' must be {takes}, got `{}(...)`, a call",
                            call.name.text
                        ),
                        help,
                    );
                }
                if call.name.text.contains("::") {
                    return mismatch(wrong(config_value::ValueForm::Path(&call.name.text)), help);
                }
                names.push(SetName {
                    text: call.name.text.clone(),
                    span: call.name.span,
                });
            }
            Reading::Sets(names)
        }
    }
}

/// `units`, the frozen units of schema number `schema`, with `@connection` put
/// back on the protocols that write it, for
/// the settings gate (`annotations.connection.allowed`) and nothing else: the
/// frozen schema never has it.
pub fn with_gate_units(
    units: &[FrozenUnit],
    protocols: &[Protocol],
    schema: usize,
) -> Vec<FrozenUnit> {
    let mut gated = units.to_vec();
    for unit in &mut gated {
        if let FrozenUnit::Protocol(unit_items::Protocol {
            name, parameters, ..
        }) = unit
        {
            if protocols
                .iter()
                .any(|p| p.schema == schema && p.name == *name && p.connection.is_some())
            {
                parameters.push(FrozenUnit::Property {
                    name: CONNECTION.to_string(),
                    value: ConfigValue::Marker,
                });
            }
        }
    }
    gated
}

/// One of the two wire entries a set has: its envelope, or its handshake.
enum Entry {
    Envelope(String),
    Handshake(HandshakeValue),
}

impl Entry {
    /// What it is, as a message, `connections` and an annotation name it.
    fn kind(&self) -> &'static str {
        match self {
            Entry::Envelope(_) => "envelope",
            Entry::Handshake(_) => "handshake",
        }
    }

    fn name(&self) -> &str {
        match self {
            Entry::Envelope(name) => name,
            Entry::Handshake(handshake) => &handshake.name,
        }
    }

    /// Why a set can't have it, or `None` if it can.
    fn problem(&self, wire_entries: &WireEntries) -> Option<String> {
        match self {
            Entry::Envelope(name) => envelope_problem(name, wire_entries),
            Entry::Handshake(handshake) => handshake_problem(&handshake.name, wire_entries),
        }
    }

    /// Whether a protocol's and its set's are one. A handshake's name and wire
    /// parameters have to be; policies are each end's own, and may differ.
    fn agrees(&self, other: &Entry) -> bool {
        match (self, other) {
            (Entry::Envelope(a), Entry::Envelope(b)) => a == b,
            (Entry::Handshake(a), Entry::Handshake(b)) => a.same_wire(b),
            _ => false,
        }
    }
}

/// How it reads in a message: its name, and a handshake's parameters that
/// aren't their defaults.
impl std::fmt::Display for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "`{}`", self.name())?;
        match self {
            Entry::Handshake(handshake) if !handshake.params.is_empty() => {
                let params: Vec<String> = handshake.params.iter().map(|(k, v)| format!("{k} = {v}")).collect();
                write!(f, " ({})", params.join(", "))
            }
            _ => Ok(()),
        }
    }
}

const OWN: &str = "the set's own, in `connections`";
const PACKAGE: &str = "the package's";

/// What `connections` states for `set`, if it has an entry.
fn stated<'a>(set: &str, package: &Package<'a>) -> Option<&'a SetWire> {
    package.table.iter().find(|(name, _)| name == set).map(|(_, wire)| wire)
}

/// The envelope of `set`, and whose it is: the set's own, or the package's.
fn effective_envelope<'a>(set: &str, package: &Package<'a>) -> (&'a str, &'static str) {
    match stated(set, package).and_then(|s| s.envelope.as_deref()) {
        Some(envelope) => (envelope, OWN),
        None => (&package.wire.envelope, PACKAGE),
    }
}

/// The handshake of `set`, and whose it is: the set's own, or the package's.
fn effective_handshake(set: &str, package: &Package) -> (HandshakeValue, &'static str) {
    let (name, params, whose) = match stated(set, package).and_then(|s| s.handshake.as_ref()) {
        Some((name, params)) => (name, params, OWN),
        None => (&package.wire.handshake, &package.wire.handshake_params, PACKAGE),
    };
    (HandshakeValue::with(name, params.iter().map(|(k, v)| (k.as_str(), v.as_str()))), whose)
}

/// The wire entries of `set` that are checked, each with whose it is.
fn effective(set: &str, package: &Package) -> [(Entry, &'static str); 2] {
    let (envelope, envelope_whose) = effective_envelope(set, package);
    let (handshake, handshake_whose) = effective_handshake(set, package);
    [(Entry::Envelope(envelope.to_string()), envelope_whose), (Entry::Handshake(handshake), handshake_whose)]
}

/// Why `name` can't be a set's envelope, from its facts, or `None` if it can.
fn envelope_problem(name: &str, wire_entries: &WireEntries) -> Option<String> {
    let mut reasons = vec![];
    for (id, wanted, why) in ENVELOPE_NEEDS {
        match envelope_fact(name, id, wire_entries) {
            Some(value) if value == *wanted => {}
            Some(value) => reasons.push(format!(
                "its `{id}` is `{value}`, and a set needs `{wanted}`: {why}"
            )),
            None => reasons.push(format!(
                "core can't read its `{id}`, which a set needs to be `{wanted}`: {why}"
            )),
        }
    }
    (!reasons.is_empty()).then(|| reasons.join("; "))
}

/// What the handshake `name`, official or declared, states as its
/// `schema_comparison`, else the fact's default. `None` for one with no profile.
fn schema_comparison<'a>(name: &str, wire_entries: &WireEntries<'a>) -> Option<&'a str> {
    let ConfigUnit::WireDeclaration { facts, .. } = wire_entries.find(WireKind::Handshake, name)? else { return None };
    let default = || comline_catalog::fact(fact::SCHEMA_COMPARISON)?.default;
    facts.get(fact::SCHEMA_COMPARISON).map(String::as_str).or_else(default)
}

/// Why `name` can't be a set's handshake, from its facts, or `None` if it can.
fn handshake_problem(name: &str, wire_entries: &WireEntries) -> Option<String> {
    match schema_comparison(name, wire_entries) {
        Some("per_protocol") => None,
        Some(other) => Some(format!(
            "its `schema_comparison` is `{other}`, so it judges the whole schema at once and a change in \
             one set would refuse every set; a set needs `per_protocol`"
        )),
        None => Some(
            "it has no profile and sends no Hello, so nothing would enforce the set; a set needs a handshake \
             whose `schema_comparison` is `per_protocol`"
                .to_string(),
        ),
    }
}

/// The official wire entries of `kind` a set can have, by the same facts, for a
/// fix to name.
fn supported(kind: WireKind, wire_entries: &WireEntries) -> Vec<&'static str> {
    official::names(kind)
        .into_iter()
        .filter(|name| match kind {
            WireKind::Envelope => envelope_problem(name, wire_entries).is_none(),
            WireKind::Handshake => handshake_problem(name, wire_entries).is_none(),
            WireKind::Format => false,
        })
        .collect()
}

fn fix_with_supported(wire_entries: &WireEntries) -> String {
    let join = |names: Vec<&str>| {
        names
            .iter()
            .map(|n| format!("`{n}`"))
            .collect::<Vec<_>>()
            .join(" or ")
    };
    format!(
        "give the set a handshake that compares protocol by protocol ({}) and an envelope whose protocol \
         numbers don't depend on position ({}) in `connections`, or in the package's `handshake` and \
         `wire`",
        join(supported(WireKind::Handshake, wire_entries)),
        join(supported(WireKind::Envelope, wire_entries)),
    )
}

/// Why `name` can't name a set, or `None` if it can: lowercase `snake_case`,
/// which is all. A keyword of a target, or an item of the connection module,
/// is fine: generated code names a set `<set>` + "connection" in the target's
/// casing (`public_connection`, `PublicConnection`), never escaped, so there
/// is nothing for a set to collide with but what the package itself names
/// that ([`taken_by`]).
fn bad_name(name: &str) -> Option<String> {
    let snake_case = name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !name.ends_with('_')
        && !name.contains("__");
    (!snake_case).then(|| {
        format!(
            "`{name}` isn't lowercase snake_case: lowercase letters, digits and single underscores, \
             starting with a letter"
        )
    })
}

/// `snake_case` as `PascalCase`: `public_api` is `PublicApi`.
fn pascal_case(name: &str) -> String {
    name.split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars.next().map_or(String::new(), |first| {
                first.to_ascii_uppercase().to_string() + chars.as_str()
            })
        })
        .collect()
}

/// What the package already names what a set generates, or `None`: a schema
/// whose namespace ends in `<set>_connection` (the module the Rust target
/// writes, the file the TypeScript one does), or a protocol named
/// `<Set>Connection` (the type).
fn taken_by(set: &str, protocols: &[Protocol], package: &Package) -> Option<String> {
    let module = format!("{set}_connection");
    if let Some(namespace) = package.schemas.iter().find(|ns| ns.last() == Some(&module)) {
        return Some(format!("the schema `{}`", namespace.join("::")));
    }
    let ty = format!("{}Connection", pascal_case(set));
    protocols
        .iter()
        .find(|p| p.name == ty)
        .map(|p| format!("the protocol `{}`", p.name))
}

/// Whether `protocol` runs on a connection: its envelope, its own or the
/// package's, says whether a frame is a request or a reply, so it can share
/// a transport. Lockstep `comline.call@1` doesn't (`directions = one`).
fn runs_on_a_connection(protocol: &Protocol, package: &Package) -> bool {
    let envelope = own_envelope(protocol, package).unwrap_or_else(|| package.wire.envelope.clone());
    envelope_fact(&envelope, fact::DIRECTIONS, package.wire_entries).as_deref() != Some("one")
}

/// The envelope `protocol` writes itself, official or declared. A name that is
/// neither is validation's to report, and counts as none here.
fn own_envelope(protocol: &Protocol, package: &Package) -> Option<String> {
    let written = property(&protocol.parameters, "envelope")?.wire_name()?;
    let name = annotations::canonical_value("envelope", written).unwrap_or(written);
    package.wire_entries.find(WireKind::Envelope, name).map(|_| name.to_string())
}

fn own_handshake(protocol: &Protocol) -> Option<HandshakeValue> {
    property(&protocol.parameters, "handshake").and_then(HandshakeValue::of)
}

/// The package's sets, by name, whatever order its schemas mention them in.
/// None without `@connection`. For a package [`check`] finds nothing wrong
/// with: of one it does, this says what it can. `format` is the package's
/// `wire.format`, where it states one.
pub fn resolve(protocols: &[Protocol], package: &Package, format: Option<&str>) -> Vec<ConnectionSet> {
    let mut sets: BTreeMap<&str, Vec<&Protocol>> = BTreeMap::new();
    for protocol in protocols {
        let Some(Reading::Sets(names)) = &protocol.connection else { continue };
        for name in names.iter().map(|n| n.text.as_str()).collect::<BTreeSet<_>>() {
            sets.entry(name).or_default().push(protocol);
        }
    }
    sets.into_iter()
        .map(|(set, protocols)| {
            let (envelope, _) = effective_envelope(set, package);
            let (handshake, _) = effective_handshake(set, package);
            let format = stated(set, package)
                .and_then(|s| s.format.as_deref())
                .or(format)
                .unwrap_or_else(|| default_format(envelope, package.wire_entries));
            ConnectionSet {
                name: set.to_string(),
                members: protocols
                    .into_iter()
                    .map(|p| Member {
                        namespace: package.schemas[p.schema].clone(),
                        name: p.name.clone(),
                        handshake: own_handshake(p).unwrap_or_else(|| handshake.clone()),
                    })
                    .collect(),
                format: format.to_string(),
                envelope: envelope.to_string(),
                handshake,
            }
        })
        .collect()
}

/// Every error of the package's connection sets, none stopping the rest:
/// what its protocols write, what `connections` says, and the wire entries of
/// each set. A package with no `@connection` has no sets, so nothing is
/// checked but a `connections` table, whose every entry names a set no
/// protocol is in.
pub fn check(protocols: &[Protocol], package: &Package) -> Vec<Finding> {
    let mut findings = vec![];
    let mut push = |schema: Option<usize>, diagnostic: Diagnostic| {
        findings.push(Finding { schema, diagnostic })
    };
    let first_annotated = protocols.iter().find(|p| p.connection.is_some());

    // Each name once, though several protocols write it: what is wrong with a
    // set is wrong with it, not with its members.
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut named_badly: BTreeSet<String> = BTreeSet::new();
    let mut taken_checked: BTreeSet<String> = BTreeSet::new();
    let mut set_checked: BTreeSet<String> = BTreeSet::new();

    for protocol in protocols {
        let context = format!("protocol '{}'", protocol.name);
        let Some(reading) = &protocol.connection else {
            // All or nothing: with any protocol in a set, one that runs on a
            // connection and is in none is an error.
            if let Some(annotated) = first_annotated {
                if runs_on_a_connection(protocol, package) {
                    push(
                        Some(protocol.schema),
                        Diagnostic::new(
                            UNASSIGNED,
                            format!(
                                "protocol `{}` runs on a connection but is in no set, and `{}` is in one: \
                                 once a protocol has `@connection`, every protocol that runs on a \
                                 connection needs one",
                                protocol.name, annotated.name
                            ),
                        )
                        .with_context(context)
                        .with_help(format!(
                            "add `@{CONNECTION} = <set>` to `{}`, or remove `@{CONNECTION}` from the others",
                            protocol.name
                        ))
                        .with_span(protocol.span),
                    );
                }
            }
            continue;
        };
        let names = match reading {
            Reading::Sets(names) => names,
            Reading::Empty(diagnostic) | Reading::Invalid(diagnostic) => {
                push(Some(protocol.schema), diagnostic.clone());
                continue;
            }
        };

        // A protocol on no connection can't be in a set, and that is all that
        // is said of it.
        if !runs_on_a_connection(protocol, package) {
            used.extend(names.iter().map(|n| n.text.clone()));
            let envelope = own_envelope(protocol, package).unwrap_or_else(|| package.wire.envelope.clone());
            let title = official::title(WireKind::Envelope, &envelope)
                .unwrap_or(&envelope)
                .to_string();
            push(
                Some(protocol.schema),
                Diagnostic::new(
                    NOT_ON_A_CONNECTION,
                    format!(
                        "protocol `{}` runs on no connection (its envelope, {title}, carries one protocol \
                         per transport), so it can't be in a set",
                        protocol.name
                    ),
                )
                .with_context(context)
                .with_help(format!("remove `@{CONNECTION}` from `{}`", protocol.name))
                .with_span(protocol.span),
            );
            continue;
        }

        // The sets it names, each once.
        let mut sets: Vec<&SetName> = vec![];
        for name in names {
            if sets.iter().any(|s| s.text == name.text) {
                push(
                    Some(protocol.schema),
                    Diagnostic::new(
                        DUPLICATE_SET,
                        format!(
                            "`{}` is named twice in the `@{CONNECTION}` of protocol `{}`",
                            name.text, protocol.name
                        ),
                    )
                    .with_context(context.clone())
                    .with_help(format!("name `{}` once", name.text))
                    .with_span(name.span),
                );
                continue;
            }
            sets.push(name);
        }

        for set in &sets {
            used.insert(set.text.clone());
            if let Some(why) = bad_name(&set.text) {
                if named_badly.insert(set.text.clone()) {
                    push(
                        Some(protocol.schema),
                        Diagnostic::new(
                            BAD_SET_NAME,
                            format!("`{}` can't name a set: {why}", set.text),
                        )
                        .with_context(context.clone())
                        .with_help("rename the set to lowercase snake_case, such as `admin_api`")
                        .with_span(set.span),
                    );
                }
            }
            if taken_checked.insert(set.text.clone()) {
                if let Some(clash) = taken_by(&set.text, protocols, package) {
                    push(
                        Some(protocol.schema),
                        Diagnostic::new(
                            NAME_TAKEN,
                            format!(
                                "set `{}` would generate `{}_connection` (`{}Connection`), which is already the name of {clash}",
                                set.text,
                                set.text,
                                pascal_case(&set.text)
                            ),
                        )
                        .with_context(context.clone())
                        .with_help(format!(
                            "rename the set, or {clash}: generated code names a set `<set>_connection`"
                        ))
                        .with_span(set.span),
                    );
                }
            }
            // The wire entries are the set's, so each set is judged once.
            if set_checked.insert(set.text.clone()) {
                for (entry, whose) in effective(&set.text, package) {
                    let Some(why) = entry.problem(package.wire_entries) else { continue };
                    push(
                        Some(protocol.schema),
                        Diagnostic::new(
                            UNSUPPORTED_WIRE,
                            format!(
                                "set `{}` can't have the {} `{}` ({whose}): {why}",
                                set.text,
                                entry.kind(),
                                entry.name()
                            ),
                        )
                        .with_context(context.clone())
                        .with_help(fix_with_supported(package.wire_entries))
                        .with_span(set.span),
                    );
                }
            }
        }

        // What the protocol pins of its own has to be a set's too: a
        // envelope or handshake no set can have is refused as that, and one a
        // set can have has to be the set's.
        let effectives: Vec<(&SetName, _)> = sets.iter().map(|s| (*s, effective(&s.text, package))).collect();
        let envelope = own_envelope(protocol, package).map(Entry::Envelope);
        let handshake = own_handshake(protocol).map(Entry::Handshake);
        for own in envelope.into_iter().chain(handshake) {
            let kind = own.kind();
            if let Some(why) = own.problem(package.wire_entries) {
                let one = if kind == "envelope" { "an envelope" } else { "a handshake" };
                push(
                    Some(protocol.schema),
                    Diagnostic::new(
                        UNSUPPORTED_WIRE,
                        format!(
                            "protocol `{}` writes the {kind} {own} in `@{kind}`, which a set can't have: {why}",
                            protocol.name
                        ),
                    )
                    .with_context(context.clone())
                    .with_help(format!(
                        "remove `@{kind}` so the protocol takes its set's, or give it {one} a set can have. {}",
                        fix_with_supported(package.wire_entries)
                    ))
                    .with_span(protocol.span),
                );
                continue;
            }
            // The sets' that a set can have, which it is held to.
            let comparable: Vec<(&str, &Entry)> = effectives
                .iter()
                .flat_map(|(set, entries)| entries.iter().map(|(entry, _)| (set.text.as_str(), entry)))
                .filter(|(_, entry)| entry.kind() == kind && entry.problem(package.wire_entries).is_none())
                .collect();
            let differing: Vec<String> = comparable
                .iter()
                .filter(|(_, entry)| !entry.agrees(&own))
                .map(|(set, entry)| format!("set `{set}` has {entry}"))
                .collect();
            if differing.is_empty() {
                continue;
            }
            let message = if comparable.windows(2).any(|pair| !pair[0].1.agrees(pair[1].1)) {
                format!(
                    "protocol `{}` is in sets whose {kind}s differ, so it can't write its own `@{kind}`",
                    protocol.name
                )
            } else {
                format!(
                    "protocol `{}` writes the {kind} {own}, which isn't its set's: {}",
                    protocol.name,
                    differing.join(", ")
                )
            };
            push(
                Some(protocol.schema),
                Diagnostic::new(WIRE_MISMATCH, message)
                    .with_context(context.clone())
                    .with_help(format!(
                        "remove the protocol's own `@{kind}`, which its set's applies to it, or change the set's \
                         `{kind}` in `connections`"
                    ))
                    .with_span(protocol.span),
            );
        }
    }

    // The table names the sets that exist, which are the ones a protocol is in.
    for (set, _) in package.table {
        if !used.contains(set) {
            let reason = if first_annotated.is_none() {
                "no protocol has `@connection`"
            } else {
                "no protocol is in a set of that name"
            };
            push(
                None,
                Diagnostic::new(
                    UNKNOWN_SET,
                    format!("`connections` has an entry for `{set}`, but {reason}"),
                )
                .with_context("config.idp's `connections`")
                .with_help(format!(
                    "remove the entry, or put a protocol in the set with `@{CONNECTION} = {set}`"
                )),
            );
        }
    }

    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_is_named_in_lowercase_snake_case() {
        for good in ["admin", "admin_api2", "a", "v2", "public_health"] {
            assert!(bad_name(good).is_none(), "{good}");
        }
        for bad in [
            "Admin",
            "adminApi",
            "_admin",
            "2admin",
            "admin_",
            "admin__api",
            "admin-api",
            "",
        ] {
            let why = bad_name(bad).unwrap_or_default();
            assert!(why.contains("snake_case"), "{bad}: {why}");
        }
    }

    /// No keyword list: generated code names a set `<set>_connection`, so a
    /// keyword of a target or an item of the connection module is a fine name.
    #[test]
    fn a_keyword_or_a_module_item_is_a_fine_name() {
        for name in [
            "public",
            "loop",
            "interface",
            "default",
            "serve",
            "services",
            "connect",
            "client_services",
        ] {
            assert!(bad_name(name).is_none(), "{name}");
        }
    }

    #[test]
    fn a_set_becomes_a_pascal_case_type_name() {
        assert_eq!(pascal_case("public"), "Public");
        assert_eq!(pascal_case("admin_api2"), "AdminApi2");
    }

    /// The rule is the facts': it holds today's wire entries to what the
    /// specification's profiles state, and no name decides it.
    #[test]
    fn what_a_set_needs_is_read_from_the_facts_of_the_official_wire() {
        let wire_entries = WireEntries::default();
        assert_eq!(
            supported(WireKind::Handshake, &wire_entries),
            ["comline.handshake@2"]
        );
        assert_eq!(supported(WireKind::Envelope, &wire_entries), ["comline.call@3"]);
        assert!(handshake_problem("comline.handshake@1", &wire_entries)
            .unwrap()
            .contains("whole_schema"));
        assert!(handshake_problem("none", &wire_entries)
            .unwrap()
            .contains("no profile"));
        assert!(envelope_problem("comline.call@2", &wire_entries)
            .unwrap()
            .contains("`calls` is `by_index`"));
        assert!(envelope_problem("comline.call@1", &wire_entries)
            .unwrap()
            .contains("`directions` is `one`"));
        assert!(envelope_problem("jsonrpc", &wire_entries)
            .unwrap()
            .contains("`protocol` is `unnamed`"));
    }
}
