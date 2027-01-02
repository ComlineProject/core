//! What a package's `config.idp` says.
//!
//! [`Manifest`] is the file: a field for each key, whose type says what the key
//! accepts and whose doc comment is what an editor shows. Reading it, the errors
//! about it and its description ([`keys`](super::keys)) all come from here, so a
//! new key is a new field. What each becomes in a frozen version is
//! [`freezing`](super::ir::interpreter::freezing)'s.

//
pub mod cursor;
pub mod items;
pub mod read;

//
use std::collections::BTreeMap;

//
use crate::{
    config, config_names,
    config_value::{self, DictKey, ItemKind, StrVariant, ValueType}
};
use crate::diagnostics::{Diagnostic, DiagnosticCode};
use crate::edition::{self, Edition};
use crate::package::config::dependency::{reserved_dependency_name, DependencyEntry};
use crate::package::config::idl::grammar::{Assignment, BooleanLiteral, Congregation, Key, Value};
use crate::package::config::ir::frozen::{ProvenGenerator, PublishRegistry, RegistryKind};
use crate::schema::idl::annotations::{self, HANDSHAKE2_PARAMS};
use crate::schema::ir::frozen::unit::ConfigValue;
use crate::settings::{SettingsDict, SettingsValue};
use crate::wire::{ProfileKind, WireKind, WireMapping};
use read::{any_of, At, Entries, FromConfig, Map, Name, Read, Written};

//
use rust_sitter::Spanned;


config! {
    /// A package's `config.idp`.
    pub struct Manifest {
        /// The edition of the schema language this package is written in.
        ///
        /// An edition is a set of rules of a specific Comline specification version.
        /// Every package states one, and leaving it out is an error.
        ///
        /// A change that would break already written schemas ships in a new edition
        /// and a package keeps its behaviour until it moves to it.
        pub specification_version: At<Edition>,

        /// The package's identity, written by `comline package build`.
        ///
        /// 32 lowercase hex digits, for the compatibility check.
        /// `comline package new` and `comline package build` write one when it's
        /// missing. A rename keeps it, a copy must change it, and changing it is a
        /// major change.
        pub id: Option<At<PackageId>> = None,

        /// What this package can be compiled to.
        ///
        /// Its only key is `languages`. Per-target output (directory, layout, package
        /// versions) lives in `comline.toml`'s `[generate]` table, not here.
        pub code_generation: Option<At<CodeGeneration>> = None,

        /// The format, envelope and handshake both ends speak.
        ///
        /// Both ends of a connection must agree on them:
        /// `wire = { format = "comline.packed@1" envelope = "comline.call@3" }`.
        /// `declares` holds the formats, envelopes and handshakes the package
        /// declares. Leaving out a key gives its default. A protocol's own
        /// `@envelope` and `@handshake` win over the package's.
        pub wire: Option<At<Wire>> = None,

        /// The wire of each named connection set.
        ///
        /// What each set of protocols (`@connection = admin`) runs on, keyed by the
        /// set's name: `connections = { admin = { wire = { envelope = "comline.call@3" } } }`.
        /// What a set leaves out is the package's `wire`. A set needs a handshake that
        /// compares protocol by protocol and an envelope whose protocol numbers don't
        /// depend on position, today `comline.handshake@2` with `comline.call@3`. A set
        /// no protocol is in is an error.
        pub connections: Map<SetName, Connection> = Map::default(),

        /// Guarantees the package gives up, with a reason.
        ///
        /// Acknowledges, for the whole package, the guarantees its protocols give up
        /// through the package's handshake, wire or settings: one reason,
        /// `waives = "the gateway pins schemas by contract"`, or a reason for each
        /// guarantee, `waives = { schema_agreement = "..." }`. A protocol's own
        /// `@waives` wins where both say.
        pub waives: Option<At<Waives>> = None,

        /// Authoring policy for every schema in the package.
        ///
        /// Applies to every schema by default: which annotations and validators are
        /// allowed, bounds, and diagnostic levels. A dictionary of settings, or a
        /// reference to another package's named settings block
        /// (`acme::settings::Strict`).
        pub settings: Option<At<Settings>> = None,

        /// Where this package can be published, by a name you choose.
        pub publish_registries: Option<At<Map<RegistryName, Registry>>> = None,

        /// This package's dependencies, by a name you choose.
        ///
        /// The name can't be `self`, `parent`, `package` or `std`.
        pub dependencies: Option<At<Map<DependencyName, DependencyEntry>>> = None,
    }

    /// `code_generation`.
    pub struct CodeGeneration {
        /// Targets this package can generate, checked by the generators.
        ///
        /// Each entry's value is an empty dictionary (`rust#1.70.0 = {}`) or names the
        /// generator it was proven with. A target is checked against the generators
        /// the CLI has when the package is generated, not here.
        pub languages: Map<Target, TargetEntry> = Map::default(),
    }

    /// One target of `code_generation.languages`.
    pub struct TargetEntry {
        /// The exact generator this target was proven with.
        ///
        /// It is part of the package, so naming another is a patch change. It says
        /// what the author ran, and a consumer may use another one. Without it,
        /// nothing is said.
        pub generator: Option<ProvenGenerator> = None,
    }

    /// A [`ProvenGenerator`] as written.
    pub struct GeneratorKeys {
        /// The generator's name, `<owner>/<name>`, like `comline/rust`.
        pub name: String,

        /// The generator's exact version, like `0.3.0`.
        pub version: String,

        /// The hash of the generator's `.wasm` file: `blake3:` and 64 lowercase hex digits.
        pub hash: String,
    }

    /// The package's `wire`.
    pub struct Wire {
        /// How values are encoded.
        ///
        /// Fixed-width fields and no tags for `comline.packed@1`, UTF-8 JSON for
        /// `json@1`, MessagePack for `msgpack@1`, or a namespaced format the package or
        /// a dependency declares under `wire.declares`. JSON-RPC protocols always speak
        /// JSON.
        #[left_out(annotations::DEFAULT_FORMAT)]
        pub format: Option<At<Format>> = None,

        /// How calls are framed.
        ///
        /// For every protocol with no `@envelope` of its own. The `comline.call`
        /// envelopes are Comline's own binary one: `comline.call@3` and
        /// `comline.call@2` are a connection, where either end can call and several
        /// protocols share one transport (`comline.call@3` addresses a call by its wire
        /// number), `comline.call@1` is lockstep, one protocol per transport.
        /// `jsonrpc@1` is JSON-RPC 2.0. Or a namespaced envelope a package declares
        /// under `wire.declares`.
        #[left_out(annotations::DEFAULT_ENVELOPE)]
        pub envelope: Option<At<Envelope>> = None,

        /// The handshake the package's protocols run.
        ///
        /// For every protocol that names none in `@handshake`: a name,
        /// `handshake = "comline.handshake@2"`, or a dictionary when the handshake takes
        /// parameters, `handshake = { name = "comline.handshake@2" scope = "package" }`.
        /// Left out, it is `comline.handshake@2`, or `comline.handshake@1` in a package
        /// whose protocols can't all run that. A protocol's own `@handshake` replaces
        /// the package's whole. Only `comline.handshake@2` takes parameters.
        pub handshake: Option<At<Handshake>> = None,

        /// Formats, envelopes and handshakes the package declares.
        ///
        /// Beyond the official ones, keyed by a namespaced name (`com.acme.x@1`). Each
        /// has a profile, a file in the package that states what it establishes, and
        /// may suggest how each language implements it.
        pub declares: Option<At<Map<EntryName, At<Declaration>>>> = None,
    }

    /// One entry of `wire.declares`.
    pub struct Declaration {
        /// What the wire entry is: a format, an envelope or a handshake.
        pub kind: ProfileKind,

        /// The profile's path, inside the package.
        ///
        /// A JSON file, relative to the package. Its kind and name must be this
        /// entry's. Conformance vectors sit beside it: `profiles/x.json`'s are
        /// `profiles/x.vectors.json`, with every case the profile names.
        pub profile: String,

        /// Suggested implementations, by language.
        pub map: Map<Language, WireMapping> = Map::default(),
    }

    /// A [`WireMapping`] as written.
    pub struct MappingKeys {
        /// The type implementing the wire entry.
        pub r#type: String,

        /// The package the type comes from.
        pub package: Option<String> = None,

        /// The version of that package.
        pub version: Option<String> = None,
    }

    /// One set of `connections`.
    pub struct Connection {
        /// The set's wire.
        ///
        /// A key left out is the package's. Every protocol in the set speaks it; a
        /// member's own `@handshake` must agree with the set's in name and wire
        /// parameters.
        pub wire: Option<SetWireKeys> = None,

        /// Guarantees the set's wire gives up, with a reason.
        ///
        /// Acknowledges the guarantees the set's own `wire` gives up: one reason, or a
        /// reason for each guarantee, `waives = { version_honesty = "..." }`. What
        /// the set takes from the package's `wire` is the package's to acknowledge.
        pub waives: Option<Waives> = None,
    }

    /// A set's own `wire`: the package's, without `declares`.
    pub struct SetWireKeys {
        /// How the set's values are encoded.
        pub format: Option<Format> = None,

        /// How the set's calls are framed.
        pub envelope: Option<Envelope> = None,

        /// The handshake the set's protocols run.
        pub handshake: Option<Handshake> = None,
    }
}

config_names! {
    /// A language and the oldest version of it the output supports.
    ///
    /// Written `rust#1.70.0`. The value is `{}`, or names the `generator` the package
    /// was proven with.
    pub struct Target = "<language>#<version>";

    /// A wire entry and its profile.
    pub struct EntryName = "<name>@<number>";

    /// How one language implements the wire entry.
    ///
    /// The type that implements it in this language, and optionally the package and
    /// version it comes from.
    pub struct Language = "<language>";

    /// One set's own wire.
    ///
    /// The set's `wire`, which replaces the package's for what it states, and why it
    /// gives up what that does.
    pub struct SetName = "<set name>";

    /// A registry: its address, or the name of one a package declares.
    ///
    /// An address is a string, or a dictionary with a `uri`: `https://...` for a server,
    /// `local://...` for a directory. `std::publish::MAINSTREAM_REGISTRY` is Comline's
    /// own.
    pub struct RegistryName = "<registry name>";
}

impl Manifest {
    pub fn of(config: &Congregation) -> Read<Self> {
        Self::read_entries(&Entries::root(config))
    }
}

impl FromConfig for Edition {
    fn accepts() -> ValueType {
        ValueType::IntegerOf(Edition::ALL.iter().map(|e| i64::from(e.number())).collect::<Vec<_>>().leak())
    }

    fn read(written: &Written) -> Read<Self> {
        edition::read(written)
    }
}

/// The package's `id`.
#[derive(Debug, Clone)]
pub struct PackageId(pub String);

impl FromConfig for PackageId {
    fn accepts() -> ValueType {
        ValueType::Str
    }

    fn read(written: &Written) -> Read<Self> {
        let id = String::read(written)?;
        crate::package::id::check(&id).map_err(|why| written.problem(why))?;
        Ok(PackageId(id))
    }
}

/// Only its form is checked: whether there is such a generator, and whether it can
/// generate the language, is for what runs it to say.
impl FromConfig for ProvenGenerator {
    fn accepts() -> ValueType {
        GeneratorKeys::value_type()
    }

    fn read(written: &Written) -> Read<Self> {
        let GeneratorKeys { name, version, hash } = GeneratorKeys::read(written)?;
        let generator = ProvenGenerator { name, version, hash };
        generator.check().map_err(|why| written.problem(why))?;
        Ok(generator)
    }
}

/// Declares the name of a wire entry of one kind, on its canonical spelling. A
/// namespaced name is checked once dependencies are known, since one of them may
/// declare it (`compiler::interpret`).
macro_rules! wire_names {
    ($($name:ident: $kind:ident, $check:ident;)*) => {$(
        #[derive(Debug, Clone)]
        pub struct $name(pub String);

        impl FromConfig for $name {
            fn accepts() -> ValueType {
                ValueType::WireEntry(WireKind::$kind)
            }

            fn read(written: &Written) -> Read<Self> {
                let name = written.string().ok_or_else(|| written.mismatch::<Self>())?;
                annotations::$check(&name).map($name).map_err(|why| written.problem(format!("can't be read: {why}")))
            }
        }
    )*};
}

wire_names! {
    Format: Format, check_format_or_namespaced;
    Envelope: Envelope, check_envelope_or_namespaced;
    HandshakeName: Handshake, check_handshake_or_namespaced;
}

/// A handshake by its name, or by a dictionary with its name and parameters.
#[derive(Debug, Clone)]
pub struct Handshake {
    pub name: String,

    /// The parameters, as written. Empty for the plain form, and for a dictionary
    /// with none, which means the same.
    pub params: BTreeMap<String, String>,
}

impl FromConfig for Handshake {
    fn accepts() -> ValueType {
        let mut keys = vec![DictKey {
            docs: "Which handshake the protocols run.",
            required: true,
            ..DictKey::new("name", HandshakeName::value_type())
        }];
        keys.extend(HANDSHAKE2_PARAMS.iter().map(annotations::handshake_param_key));

        any_of([HandshakeName::value_type(), ValueType::Dict(keys.leak())])
    }

    fn read(written: &Written) -> Read<Self> {
        let Some(entries) = written.dictionary() else {
            if written.string().is_none() {
                return Err(written.mismatch::<Self>());
            }
            let HandshakeName(name) = HandshakeName::read(written)?;
            return Ok(Handshake { name, params: BTreeMap::new() });
        };

        let (mut name, mut params) = (None, vec![]);
        for (key, written) in entries.iter() {
            let key = key.text();
            if key == "name" {
                if name.replace(HandshakeName::read(&written)?).is_some() {
                    return Err(entries.repeated("name", &written));
                }
                continue;
            }

            let value = match written.value {
                Value::Identifier(word) => word.value.clone(),
                _ => String::read(&written)?,
            };
            params.push((key, value));
        }

        // Which parameters a handshake takes depends on its name, which can be
        // written after them.
        let HandshakeName(name) = name.ok_or_else(|| entries.missing("name"))?;
        annotations::check_handshake_params(&name, params.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .map_err(|why| written.problem(format!("can't be read: {why}")))?;
        Ok(Handshake { name, params: params.into_iter().collect() })
    }
}

impl FromConfig for ProfileKind {
    fn accepts() -> ValueType {
        const KINDS: &[StrVariant] =
            &[StrVariant::new("format"), StrVariant::new("envelope"), StrVariant::new("handshake")];
        ValueType::StrEnum(KINDS)
    }

    fn read(written: &Written) -> Read<Self> {
        [ProfileKind::Format, ProfileKind::Envelope, ProfileKind::Handshake]
            .into_iter()
            .find(|kind| written.string().as_deref() == Some(kind.as_str()))
            .ok_or_else(|| written.mismatch::<Self>())
    }
}

impl FromConfig for WireMapping {
    fn accepts() -> ValueType {
        MappingKeys::value_type()
    }

    fn read(written: &Written) -> Read<Self> {
        let MappingKeys { r#type, package, version } = MappingKeys::read(written)?;
        Ok(WireMapping { ty: r#type, package, version })
    }
}

/// `waives`, frozen as `@waives` is. What the keys and reasons say is judged
/// where the guarantees are known, so an entry that isn't a string is kept for that
/// to report, not refused here.
#[derive(Debug, Clone)]
pub struct Waives(pub ConfigValue);

impl FromConfig for Waives {
    fn accepts() -> ValueType {
        annotations::waives_value()
    }

    fn read(written: &Written) -> Read<Self> {
        if let Some(reason) = written.string() {
            return Ok(Waives(ConfigValue::Str(reason)));
        }
        let entries = written.dictionary().ok_or_else(|| {
            written.problem(
                "should be a reason, like \"the gateway pins schemas by contract\", or a \
                 dictionary with one for each guarantee, like { schema_agreement = \"...\" }",
            )
        })?;

        let reasons = entries.iter().map(|(guarantee, reason)| {
            let reason = match reason.value {
                Value::String(_) => ConfigValue::Str(reason.string().unwrap_or_default()),
                Value::Boolean(b) => ConfigValue::Bool(matches!(b, BooleanLiteral::True)),
                Value::Number(n) => n.value.parse().map_or(ConfigValue::Marker, ConfigValue::Integer),
                Value::Identifier(name) => ConfigValue::Name(name.value.clone()),
                _ => ConfigValue::Marker,
            };
            (guarantee.text(), reason)
        });
        Ok(Waives(ConfigValue::Dict(reasons.collect())))
    }
}

/// `settings`: the package's own, or another package's by name.
#[derive(Debug, Clone)]
pub enum Settings {
    Own(SettingsDict),
    Named(String),
}

impl FromConfig for Settings {
    fn accepts() -> ValueType {
        any_of([ValueType::Settings, ValueType::Ref(ItemKind::Settings)])
    }

    fn read(written: &Written) -> Read<Self> {
        if let Value::Namespaced(path) = written.value {
            return Ok(Settings::Named(path.value.clone()));
        }
        let entries = written.dictionary().ok_or_else(|| written.mismatch::<Self>())?;
        settings_dict(&entries).map(Settings::Own)
    }
}

/// A `settings` dictionary's own nesting is meaningful content, so it's read into the
/// tree a schema's dotted settings keys desugar into. Which keys there are is the
/// settings registry's to say.
fn settings_dict(entries: &Entries) -> Read<SettingsDict> {
    let mut settings = SettingsDict::new();
    for (key, written) in entries.iter() {
        settings.0.insert(key.text(), settings_value(&written)?);
    }

    Ok(settings)
}

fn settings_value(written: &Written) -> Read<SettingsValue> {
    Ok(match written.value {
        Value::Boolean(b) => SettingsValue::Bool(matches!(b, BooleanLiteral::True)),
        Value::Number(n) => SettingsValue::Integer(
            n.value.parse().map_err(|_| written.problem(format!("can't be {}: it's too large", n.value)))?,
        ),
        Value::String(_) => SettingsValue::Str(written.string().unwrap_or_default()),
        Value::Identifier(word) => SettingsValue::Identifier(word.value.clone()),
        Value::Dictionary(_) => SettingsValue::Dict(settings_dict(&written.dictionary().expect("it is one"))?),
        _ => {
            return Err(written.problem(format!(
                "should be a boolean, a number, a string, a bare keyword or a nested dictionary, got {}",
                written.form()
            )))
        }
    })
}

/// A registry in `publish_registries`, or where another package declares one.
#[derive(Debug, Clone)]
pub struct Registry(pub PublishRegistry);

config! {
    /// A registry written as a dictionary.
    pub struct RegistryKeys {
        /// The registry's address: `https://...` for a server, `local://...` for a directory.
        pub uri: Address,
    }
}

impl FromConfig for Registry {
    fn accepts() -> ValueType {
        any_of([Address::value_type(), RegistryKeys::value_type(), ValueType::Ref(ItemKind::Registry)])
    }

    fn read(written: &Written) -> Read<Self> {
        let address = match written.value {
            Value::Dictionary(_) => RegistryKeys::read(written)?.uri,
            Value::Identifier(name) => return Err(unknown_registry(written, &name.value)),
            Value::Namespaced(path) => return named_registry(written, &path.value),
            Value::String(_) => Address::read(written)?,
            _ => return Err(written.mismatch::<Self>()),
        };

        Ok(Registry(PublishRegistry { kind: address.kind, uri: address.uri }))
    }
}

/// Its `uri` is the path itself, for what publishes to look up: the address is the
/// toolchain's to know and to change, not a frozen version's.
fn named_registry(written: &Written, path: &str) -> Read<Registry> {
    if !items::of_kind(ItemKind::Registry).any(|item| item.path == path) {
        return Err(unknown_registry(written, path));
    }

    Ok(Registry(PublishRegistry { kind: RegistryKind::RegistryServer, uri: path.to_string() }))
}

fn unknown_registry(written: &Written, name: &str) -> Diagnostic {
    let known: Vec<String> = items::of_kind(ItemKind::Registry).map(|item| format!("`{}`", item.path)).collect();
    written.problem(format!(
        "is `{name}`, which names no registry: write one std has ({}), or an address, \
         \"https://...\" or \"local://...\"",
        known.join(", ")
    ))
}

/// Where a registry is. The scheme says which kind it is; the rest is kept as written,
/// for the registry client to read.
#[derive(Debug, Clone)]
pub struct Address {
    pub kind: RegistryKind,
    pub uri: String,
}

impl FromConfig for Address {
    fn accepts() -> ValueType {
        ValueType::Address(&["https://", "local://"])
    }

    fn read(written: &Written) -> Read<Self> {
        let uri = String::read(written).map_err(|_| written.mismatch::<Self>())?;
        let kind = if config_value::has_scheme(&["local://"], &uri) {
            RegistryKind::LocalStorage
        } else if config_value::has_scheme(&["https://"], &uri) {
            RegistryKind::RegistryServer
        } else {
            return Err(written.mismatch::<Self>());
        };

        Ok(Address { kind, uri })
    }
}

/// The name a package gives a dependency.
#[derive(Debug, Clone)]
pub struct DependencyName;

pub const RESERVED_DEPENDENCY_NAME: DiagnosticCode =
    DiagnosticCode::error("config::reserved-dependency-name");

impl Name for DependencyName {
    const PLACEHOLDER: &'static str = "<dependency name>";
    const DOCS: &'static str = "A path, git or registry dependency.\n\n\
        A path dependency (`path`), a git dependency (`version` + `uri` + `commit`), or a \
        registry dependency (`version` + `uri`): which keys are there says which. A \
        dependency has one source, so a key of another kind is an error.";

    fn check(key: &Key, written: &Written) -> Read<()> {
        let Key::Identifier(name) = key else {
            return Err(written.problem("can't name a dependency: its name must be a plain identifier"));
        };
        let Some(reason) = reserved_dependency_name(&name.value) else {
            return Ok(());
        };
        let message = format!("`{}` can't name a dependency: it's reserved, {reason}", name.value);
        Err(Diagnostic::new(RESERVED_DEPENDENCY_NAME, message).with_span(written.span))
    }
}

/// `connections`, from its entries alone.
pub fn connections(items: &[Spanned<Assignment>]) -> Read<Map<SetName, Connection>> {
    Map::read_entries(&Entries { path: "connections".into(), span: None, items })
}
