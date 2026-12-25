// Standard Uses

// Crate Uses
#[cfg(feature = "compiler")]
use crate::schema::ir::context::SchemaContext;
use crate::schema::ir::frozen::types::TypeRef;

// External Uses
use serde_derive::{Serialize, Deserialize};


#[cfg(feature = "compiler")]
pub type FrozenContextWhole = (SchemaContext, Vec<FrozenUnit>);

/// A byte range `(start, end)` in a schema's source.
pub type Span = (usize, usize);


// TODO: A lot of string instances could be &'a str, boxes could also get ditched, etc
/// Persisted into `.comline/` as CBOR (`package::build::cas::storage::to_cbor`/
/// `from_cbor`), which tags both this enum's own variants and every nested
/// struct's fields by name, not declaration-order position - so *reordering*
/// a variant or field here is safe without touching anything else, and so is
/// adding one that carries `#[serde(default)]`.
///
/// Adding a field *without* a default is not free, despite what the name
/// tagging suggests: an old blob simply has no entry for it, and serde fails
/// the whole decode rather than skipping it. That case needs
/// `package::build::cas::object_store::CURRENT_IR_FORMAT_VERSION` bumped by
/// hand, same as *renaming* or *removing* an existing field - the bump makes
/// any `.comline/` built under the old shape get refused (and left as it
/// is) instead of misread.
///
/// Its `Serialize` and `Deserialize` are the derived ones (`remote = "Self"`)
/// with an annotation's stored spelling put in on the way out and taken out on
/// the way in ([`crate::wire::frozen`]): `@envelope = "comline.call@3"` is
/// stored as `@framing = "datagram@3"`, as before the rename.
#[derive(Deserialize, Serialize)]
#[serde(remote = "Self")]
#[derive(Debug, Eq, PartialEq, Clone)]
pub enum FrozenUnit {
    // TODO: Are Tags really necessary anymore since we hash Frozen Units by blob, trees and commits?
    //       Tag here means the same tag concept that CapNProto has
    // Tag(String),

    Namespace(String),

    Name(String),
    
    // Span is included in the hash/CAS identity deliberately: two schemas
    // that only differ in formatting/position should not be considered
    // content-identical.
    //
    // The alias is the `X` in `use ns::Name as X`; `None` for a plain `use`
    // (the bare name it binds is then the path's trailing segment).
    Import(super::unit_items::Import),
    
    Constant(super::unit_items::Constant),
    
    /// One `@key` / `@key = value` annotation. `value` keeps the shape the
    /// author wrote (see [`ConfigValue`]); it used to be a flat
    /// `Option<String>` of already-rendered text, which could not tell
    /// `@envelope = "comline.call@1"` from `@envelope = comline.call`.
    Property {
        name: String,
        value: ConfigValue,
    },
    
    /// A validator's `validate { ... }` block: the parsed asserts.
    ExpressionBlock {
        asserts: Vec<FrozenUnit>,
    },
    
    /// One `assert(condition, message)` from a `validate` block.
    Assert(super::unit_items::Assert),
    
    //
    Enum(super::unit_items::Enum),

    /// A variant's name and where it was written.
    EnumVariant(String, Span),
    
    /// `name: None` = an unnamed block, applying implicitly to the whole
    /// schema file; `Some(name)` = a reusable preset, opted into
    /// per-declaration via `@settings = name`. `values` is the dotted-key
    /// desugared tree (`crate::settings::desugar`). `spans` is a parallel,
    /// flat, dotted-path-keyed sidecar recording where each leaf was
    /// actually written - diagnostics-only, not part of `values`' own
    /// shape, so enforcement errors about a malformed leaf can point at its
    /// real origin instead of wherever it happened to be used.
    Settings(super::unit_items::Settings),
    
    Struct(super::unit_items::Struct),
    
    Protocol(super::unit_items::Protocol),
    
    Function(super::unit_items::Function),
    
    Error(super::unit_items::Error),

    Validator(super::unit_items::Validator),

    /// A validator applied to a field via `@validators = [Name(k = v, ...)]`.
    /// One per call in the list; `args` holds a `Property { name, value }`
    /// per keyword argument.
    ValidatorRef(super::unit_items::ValidatorRef),

    Field(super::unit_items::Field),
    
    /// A `type NAME = TARGET` declaration - transparent like Rust's own
    /// `type` (not a newtype): `target` is frozen exactly as written (by
    /// name, one level - an alias-of-alias's own target stays a `Named`
    /// reference, not flattened), the same way a struct/enum reference
    /// freezes. A reference to this alias elsewhere (a field, an argument,
    /// ...) freezes to the *same* `TypeRef::Named(name)` a struct/enum
    /// reference would, so generators need only one new case - emitting the
    /// alias declaration itself (`pub type NAME = ...;`,
    /// `export type NAME = ...;`) - to pick it up correctly; no other
    /// codegen path changes.
    TypeAlias(super::unit_items::TypeAlias),

    /// `@deprecated`, frozen with its *semantics* rather than its syntax -
    /// is-deprecated plus an optional message, which is what
    /// `deprecation_of`'s consumers want. [`ConfigValue`] now carries
    /// every annotation's written shape faithfully, so this variant is no
    /// longer the only typed one; it stays because the semantic view is a
    /// different thing from the syntactic one.
    Deprecated(DeprecatedValue),

    /// The guarantees a protocol marked `@unverified` gives up, worked out
    /// by core when it was built (see [`crate::schema::ir::unverified`]).
    /// Sits in the protocol's `parameters` beside the `@unverified` reason.
    /// Frozen rather than recomputed so a consumer's acceptance and the
    /// version comparison see exactly what was given up at the time.
    Unverified(Vec<Guarantee>),
}

use super::unit_items;

impl serde::Serialize for FrozenUnit {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            FrozenUnit::Property { name, value } => match crate::wire::frozen::freeze_property(name, value) {
                Some((name, value)) => FrozenUnit::serialize(&FrozenUnit::Property { name, value }, serializer),
                None => FrozenUnit::serialize(self, serializer),
            },
            _ => FrozenUnit::serialize(self, serializer),
        }
    }
}

impl<'de> serde::Deserialize<'de> for FrozenUnit {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut unit = FrozenUnit::deserialize(deserializer)?;
        if let FrozenUnit::Property { name, value } = &mut unit {
            crate::wire::frozen::thaw_property(name, value);
        }
        Ok(unit)
    }
}

impl FrozenUnit {
    /// Every type this unit holds, and the units under it: a field's, a
    /// function's arguments and return, an alias's target, a validator's
    /// targets and properties, a constant's.
    pub fn for_each_type<'a>(&'a self, f: &mut dyn FnMut(&'a TypeRef)) {
        match self {
            FrozenUnit::Constant(unit_items::Constant { ty, .. })
            | FrozenUnit::Field(unit_items::Field { ty, .. }) => f(ty),
            FrozenUnit::TypeAlias(unit_items::TypeAlias { target, .. }) => f(target),
            FrozenUnit::Struct(unit_items::Struct { fields, .. })
            | FrozenUnit::Error(unit_items::Error { fields, .. }) => {
                for field in fields {
                    field.for_each_type(f);
                }
            }
            FrozenUnit::Protocol(unit_items::Protocol { functions, .. }) => {
                for function in functions {
                    function.for_each_type(f);
                }
            }
            FrozenUnit::Function(unit_items::Function { arguments, _return, .. }) => {
                for argument in arguments {
                    f(&argument.ty);
                }
                if let Some(ty) = _return {
                    f(ty);
                }
            }
            FrozenUnit::Validator(unit_items::Validator { properties, targets, .. }) => {
                for property in properties {
                    property.for_each_type(f);
                }
                for target in targets {
                    f(target);
                }
            }
            _ => {}
        }
    }

    /// [`for_each_type`](Self::for_each_type), to change them.
    pub fn for_each_type_mut(&mut self, f: &mut dyn FnMut(&mut TypeRef)) {
        match self {
            FrozenUnit::Constant(unit_items::Constant { ty, .. })
            | FrozenUnit::Field(unit_items::Field { ty, .. }) => f(ty),
            FrozenUnit::TypeAlias(unit_items::TypeAlias { target, .. }) => f(target),
            FrozenUnit::Struct(unit_items::Struct { fields, .. })
            | FrozenUnit::Error(unit_items::Error { fields, .. }) => {
                for field in fields {
                    field.for_each_type_mut(f);
                }
            }
            FrozenUnit::Protocol(unit_items::Protocol { functions, .. }) => {
                for function in functions {
                    function.for_each_type_mut(f);
                }
            }
            FrozenUnit::Function(unit_items::Function { arguments, _return, .. }) => {
                for argument in arguments {
                    f(&mut argument.ty);
                }
                if let Some(ty) = _return {
                    f(ty);
                }
            }
            FrozenUnit::Validator(unit_items::Validator { properties, targets, .. }) => {
                for property in properties {
                    property.for_each_type_mut(f);
                }
                for target in targets {
                    f(target);
                }
            }
            _ => {}
        }
    }
}

/// The value of the property `name` among `units`: an annotation, of the
/// `parameters` of what it's written on, or an argument of a validator's.
pub fn property<'a>(units: &'a [FrozenUnit], name: &str) -> Option<&'a ConfigValue> {
    units.iter().find_map(|unit| match unit {
        FrozenUnit::Property { name: key, value } if key == name => Some(value),
        _ => None,
    })
}

/// A declaration's `@max_depth`, as written or filled in from settings.
pub fn max_depth(parameters: &[FrozenUnit]) -> Option<u64> {
    match property(parameters, "max_depth")? {
        ConfigValue::Integer(n) => u64::try_from(*n).ok(),
        _ => None,
    }
}

/// What an `@key = value` annotation was written as, preserved rather than
/// rendered to text.
///
/// `Property` used to carry `Option<String>` produced by
/// `AnnotationValue::render`, which strips quotes - so a frozen schema
/// could not distinguish `@envelope = "comline.call@1"` from
/// `@envelope = comline.call`. That is why validator-argument checking had to
/// re-parse text to guess a type, and why it only ever recognised three
/// categories.
///
/// Keeping the written form means typing is a *validation* question
/// answered against a registry, not a representation question - which is
/// what lets `@key` stay an open namespace (an unrecognised annotation
/// freezes in whatever shape it was written, with no registry entry
/// needed).
///
/// One variant per [`crate::schema::idl::grammar::Expression`] arm, plus
/// [`ConfigValue::Marker`] for a bare `@key` with no `= value` and
/// [`ConfigValue::Dict`] for `@key = { k = v, ... }`. A list
/// (`@validators = [...]`) is not here: it freezes as sibling
/// [`FrozenUnit::ValidatorRef`] units, unchanged.
#[derive(Deserialize, Serialize)]
#[derive(Debug, Eq, PartialEq, Clone)]
pub enum ConfigValue {
    /// A bare `@key`, no `= value`.
    Marker,
    Bool(bool),
    Integer(i64),
    /// A quoted string, quotes stripped.
    Str(String),
    /// A bare identifier - the distinction from [`ConfigValue::Str`] that
    /// the old flat text could not represent.
    Name(String),
    /// A `::`-separated path.
    Path(String),
    /// An f-string, with its `{...}` placeholders intact.
    FString(String),
    /// `{ key = value, ... }`, its entries in the order written.
    Dict(Vec<(String, ConfigValue)>),
}

impl ConfigValue {
    /// This value's syntactic form, for [`crate::config_value::check`].
    pub fn form(&self) -> crate::config_value::ValueForm<'_> {
        use crate::config_value::ValueForm;
        match self {
            ConfigValue::Marker => ValueForm::Marker,
            ConfigValue::Bool(b) => ValueForm::Bool(*b),
            ConfigValue::Integer(i) => ValueForm::Integer(*i),
            ConfigValue::Str(s) => ValueForm::Str(s),
            ConfigValue::Name(n) => ValueForm::Name(n),
            ConfigValue::Path(p) => ValueForm::Path(p),
            ConfigValue::FString(s) => ValueForm::FString(s),
            ConfigValue::Dict(_) => ValueForm::Dict,
        }
    }

    /// A dictionary's entry `key`, if this is a dictionary that has one.
    pub fn entry(&self, key: &str) -> Option<&ConfigValue> {
        match self {
            ConfigValue::Dict(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The name `@envelope` or `@handshake` gives, in either form: `"name"`,
    /// or `{ name = "name", ... }`.
    pub fn wire_name(&self) -> Option<&str> {
        match self.entry("name").unwrap_or(self) {
            ConfigValue::Str(name) => Some(name),
            _ => None,
        }
    }

    /// The value as it would be written in source: a string quoted, a
    /// dictionary as `{ key = value, ... }`.
    pub fn source_text(&self) -> String {
        match self {
            ConfigValue::Str(s) => format!("{s:?}"),
            ConfigValue::Dict(entries) => {
                let entries: Vec<String> =
                    entries.iter().map(|(k, v)| format!("{k} = {}", v.source_text())).collect();
                format!("{{ {} }}", entries.join(", "))
            }
            other => other.as_text().map(|t| t.into_owned()).unwrap_or_default(),
        }
    }

    /// The flat text this value used to freeze as - `None` for a bare
    /// marker, and quotes already stripped for a string, byte-for-byte
    /// what `AnnotationValue::render` produced for a scalar.
    ///
    /// Kept so a consumer that genuinely only wants the text (a generator
    /// interpolating it into output, or `@timeout_ms`'s `parse::<u64>()`)
    /// needs no change. A consumer that cares *which kind* of value it got
    /// should match the variants instead - that distinction is the whole
    /// point of this type.
    ///
    /// `Cow` because a numeric or boolean value has no stored text to
    /// borrow: it is rendered here rather than stored twice.
    pub fn as_text(&self) -> Option<std::borrow::Cow<'_, str>> {
        use std::borrow::Cow;
        match self {
            ConfigValue::Marker => None,
            ConfigValue::Str(s)
            | ConfigValue::Name(s)
            | ConfigValue::Path(s)
            | ConfigValue::FString(s) => Some(Cow::Borrowed(s)),
            ConfigValue::Bool(b) => Some(Cow::Owned(b.to_string())),
            ConfigValue::Integer(i) => Some(Cow::Owned(i.to_string())),
            ConfigValue::Dict(_) => Some(Cow::Owned(self.source_text())),
        }
    }

    /// Whether this is a bare marker with no value.
    pub fn is_marker(&self) -> bool {
        matches!(self, ConfigValue::Marker)
    }
}

#[derive(Deserialize, Serialize)]
#[derive(Debug, Eq, PartialEq, Clone)]
pub enum DeprecatedValue {
    False,
    True,
    Message(String),
    /// Not a bool literal or a plain string - a bare identifier (any
    /// casing, including a mistyped `True`/`False`), a `::`-path, an
    /// f-string, an integer, or a list. Carries the rendered text purely
    /// for the diagnostic `deprecation_of` (`validator.rs`) raises for
    /// it.
    Malformed(String),
}

#[derive(Deserialize, Serialize)]
#[derive(Debug, Eq, PartialEq, Clone)]
pub struct  FrozenArgument {
    pub name: String,
    pub ty: TypeRef,
    pub span: (usize, usize),
    /// The argument's annotations (`@unverified`), frozen as a field's
    /// are. Left out when there are none, so an argument without any freezes
    /// to the same bytes as before they could be written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<FrozenUnit>,
}


pub fn schema_namespace(frozen: &[FrozenUnit]) -> Option<&str> {
    for unit in frozen {
        if let FrozenUnit::Namespace(name) = unit {
            return Some(name)
        }
    }

    None
}

pub fn schema_namespace_as_path(frozen: &[FrozenUnit]) -> Option<String> {
    let Some(namespace) = schema_namespace(frozen) else {
        return None
    };

    // TODO: Since the variant FrozenUnit::Name was added, a split is not necessary anymore
    Some(namespace.split("::").collect::<Vec<_>>().join("/"))
}

/// A guarantee Comline gives between peers, which a protocol can give up with
/// `@unverified`. The `snake_case` names are fixed vocabulary: diagnostics,
/// a consumer's `accept_unverified` lists and generated docs use them.
///
/// The names and their descriptions are the specification's catalog
/// (`comline_catalog`). The enum stays written by hand: it's frozen into the
/// IR, and each guarantee needs core's own logic for when it's given up. A
/// test holds it to the catalog exactly, so a guarantee the spec adds stops
/// the build until core implements it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[derive(Serialize, Deserialize)]
pub enum Guarantee {
    /// Both ends were built from compatible schemas (the handshake).
    SchemaAgreement,
    /// Both ends use the same format and envelope (the handshake).
    /// Stored under its name before the rename ([`crate::wire::frozen`]).
    #[serde(rename = "EncodingAgreement")]
    WireAgreement,
    /// An implementation encodes what its name promises (conformance vectors).
    #[serde(rename = "EncodingConformance")]
    WireConformance,
    /// A version bump says what the change breaks (the version comparison).
    VersionHonesty,
    /// Every value has a maximum size, so a decoder refuses an oversized
    /// one before allocating it (bounds on types, core#98).
    BoundedSize,
}

impl Guarantee {
    pub const ALL: [Guarantee; 5] = [
        Guarantee::SchemaAgreement,
        Guarantee::WireAgreement,
        Guarantee::WireConformance,
        Guarantee::VersionHonesty,
        Guarantee::BoundedSize,
    ];

    /// The written name: `schema_agreement`, ...
    pub fn name(self) -> &'static str {
        use comline_catalog::guarantee;
        match self {
            Guarantee::SchemaAgreement => guarantee::SCHEMA_AGREEMENT,
            Guarantee::WireAgreement => guarantee::WIRE_AGREEMENT,
            Guarantee::WireConformance => guarantee::WIRE_CONFORMANCE,
            Guarantee::VersionHonesty => guarantee::VERSION_HONESTY,
            Guarantee::BoundedSize => guarantee::BOUNDED_SIZE,
        }
    }

    /// Its entry in the specification's catalog.
    pub fn entry(self) -> &'static comline_catalog::Guarantee {
        comline_catalog::guarantee(self.name())
            .unwrap_or_else(|| unreachable!("`{}` is in the catalog, as a test proves", self.name()))
    }

    /// The name in prose: `schema agreement`, ...
    pub fn describe(self) -> &'static str {
        self.entry().title
    }

    /// What it promises, in a sentence.
    pub fn description(self) -> &'static str {
        self.entry().description
    }

    pub fn from_name(name: &str) -> Option<Guarantee> {
        Guarantee::ALL.into_iter().find(|g| g.name() == name)
    }
}


#[cfg(test)]
mod tests {
    use super::Guarantee;

    /// Core's guarantees are exactly the catalog's, in its order, and each
    /// variant's frozen spelling is its catalog name in CamelCase, but for
    /// the two the envelope rename renamed, which keep the spelling they were
    /// stored with (`crate::wire::frozen`): neither side can add, drop or
    /// reorder one alone.
    #[test]
    fn guarantees_are_the_catalogs() {
        let names: Vec<&str> = Guarantee::ALL.iter().map(|g| g.name()).collect();
        assert_eq!(names, comline_catalog::sets::GUARANTEES);
        for guarantee in Guarantee::ALL {
            let frozen = serde_json::to_value(guarantee).unwrap();
            let camel: String = guarantee
                .name()
                .split('_')
                .map(|word| word[..1].to_uppercase() + &word[1..])
                .collect();
            let stored = match guarantee {
                Guarantee::WireAgreement => "EncodingAgreement".to_string(),
                Guarantee::WireConformance => "EncodingConformance".to_string(),
                _ => camel,
            };
            assert_eq!(frozen, serde_json::Value::String(stored), "{guarantee:?}");
            assert_eq!(Guarantee::from_name(guarantee.name()), Some(guarantee));
            assert!(!guarantee.describe().is_empty() && !guarantee.description().is_empty());
        }
    }
}
