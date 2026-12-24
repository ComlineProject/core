// Schema diffing and change analysis

use crate::schema::ir::frozen::identity::clear_spans;
use crate::schema::ir::frozen::types::{Literal, PrimitiveType, TypeRef};
use crate::schema::ir::frozen::unit_items;
use crate::schema::ir::frozen::unit::{
    schema_namespace, ConfigValue, DeprecatedValue, FrozenArgument, FrozenUnit, Guarantee,
};
use crate::schema::ir::resolve::{declared_name, is_type, Found, Import, Resolver, Unresolved};
use crate::schema::ir::unverified;
use crate::wire::{official, WireKind, Profile};
use crate::package::config::ir::frozen::FrozenUnit as ConfigUnit;
use crate::schema::idl::annotations::{DEFAULT_FORMAT, DEFAULT_ENVELOPE, IMPLICIT_ENVELOPE};
use crate::schema::ir::unverified::{default_format_known, WireEntries};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use comline_catalog::fact;
use schemars::JsonSchema;
use serde_derive::{Deserialize, Serialize};

/// Structured representation of schema changes between two versions
#[derive(Debug, Clone, Default)]
pub struct SchemaChanges {
    pub breaking_changes: Vec<BreakingChange>,
    pub new_features: Vec<NewFeature>,
    pub modifications: Vec<Modification>,
}

impl SchemaChanges {
    pub fn is_empty(&self) -> bool {
        self.breaking_changes.is_empty()
            && self.new_features.is_empty()
            && self.modifications.is_empty()
    }

    pub fn is_breaking(&self) -> bool {
        !self.breaking_changes.is_empty()
    }

    pub fn is_feature(&self) -> bool {
        !self.new_features.is_empty()
    }

    /// Append everything `other` found.
    pub fn extend(&mut self, other: SchemaChanges) {
        self.breaking_changes.extend(other.breaking_changes);
        self.new_features.extend(other.new_features);
        self.modifications.extend(other.modifications);
    }
}

/// The changes inside one dependency, between the version this package
/// built against last time and now.
#[derive(Debug, Clone)]
pub struct DependencyChanges {
    pub name: String,
    pub changes: SchemaChanges,
}

/// Breaking changes that require a major version bump
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BreakingChange {
    RemovedStruct {
        name: String,
    },
    RemovedEnum {
        name: String,
    },
    /// A field disappeared, optional or not: its name is gone for every
    /// consumer that reads it.
    RemovedField {
        type_name: String,
        field_name: String,
    },
    AddedRequiredField {
        type_name: String,
        field_name: String,
        field_type: String,
    },
    /// An optional field added where a format in play can't tolerate it: it
    /// keys fields by position, rejects an unknown field, or rejects a
    /// missing optional one (its profile's `struct_fields`,
    /// `unknown_field`, `missing_optional`).
    AddedOptionalField {
        type_name: String,
        field_name: String,
        field_type: String,
    },
    /// Fields kept their names but moved, where a format in play keys them
    /// by position (`struct_fields = by_position`).
    ReorderedFields {
        type_name: String,
    },
    ChangedFieldType {
        type_name: String,
        field_name: String,
        old_type: String,
        new_type: String,
    },
    /// `optional` flipped, either way. Made optional: old readers may now
    /// receive nothing where they expect a value. Made required: old writers
    /// may still leave it out.
    ChangedFieldOptionality {
        type_name: String,
        field_name: String,
        now_optional: bool,
    },
    RemovedEnumVariant {
        enum_name: String,
        variant: String,
    },
    /// One variant removed and one added at the same position: reported as
    /// the rename it most likely is, rather than a removal plus an addition.
    /// Still breaking, since variants travel by name.
    RenamedEnumVariant {
        enum_name: String,
        old_name: String,
        new_name: String,
    },
    /// Variants kept their names but moved (reordered, or one inserted
    /// before others), where a format in play encodes them by index
    /// (`enum_variants = by_index`).
    ReorderedEnumVariants {
        enum_name: String,
    },
    RemovedFunction {
        protocol_name: String,
        function_name: String,
    },
    /// Functions kept their names but moved (reordered, or one inserted
    /// before others), where the protocol's envelope calls them by index
    /// (`calls = by_index`).
    ReorderedFunctions {
        protocol_name: String,
    },
    /// A protocol renamed: one removed and one added with the same
    /// functions. Its name doesn't reach the wire, but consumers refer to it.
    RenamedProtocol {
        old_name: String,
        new_name: String,
    },
    /// A schema file's namespace renamed: one removed and one added with
    /// the same declarations. Consumers refer to it in paths.
    RenamedNamespace {
        old_name: String,
        new_name: String,
    },
    ChangedFunctionSignature {
        protocol_name: String,
        function_name: String,
        details: String,
    },
    /// A function no longer declares an error it used to (`! Name`): the
    /// generated error variant disappears for its callers.
    RemovedThrownError {
        protocol_name: String,
        function_name: String,
        error: String,
    },
    RemovedProtocol {
        name: String,
    },
    RemovedError {
        name: String,
    },
    /// The error's ordinal is what travels on the wire, and it shifts when a
    /// local error is inserted, removed or reordered before it.
    ChangedErrorOrdinal {
        name: String,
        old_ordinal: u16,
        new_ordinal: u16,
    },
    RemovedConstant {
        name: String,
    },
    ChangedConstantType {
        name: String,
        old_type: String,
        new_type: String,
    },
    RemovedTypeAlias {
        name: String,
    },
    ChangedTypeAliasTarget {
        name: String,
        old_target: String,
        new_target: String,
    },
    RemovedValidator {
        name: String,
    },
    /// A validator declaration's targets, properties or body changed. What
    /// it accepts can't be compared in general, so any change counts as
    /// narrowing.
    ChangedValidator {
        name: String,
    },
    /// The validators applied to a declaration changed other than by pure
    /// removal: what's accepted may have narrowed. The set compared is the
    /// effective one: a field's own validators plus those of the aliases
    /// its type goes through. `target` may also be a constant whose value
    /// changed while a validator argument uses it.
    ValidationTightened {
        target: String,
    },
    /// An annotation that changes what travels on the wire (`@envelope`,
    /// `@handshake`) or what a decoder accepts (`@max_depth`, set on the
    /// type or reaching it from a `bounds.depth.max` default).
    ChangedWireAnnotation {
        target: String,
        key: String,
        old_value: Option<String>,
        new_value: Option<String>,
    },
    /// A protocol gave up guarantees it used to keep (`@unverified`, or its
    /// set growing): peers relied on them.
    GaveUpGuarantees {
        target: String,
        #[serde(with = "guarantee_names")]
        #[schemars(with = "Vec<String>")]
        guarantees: Vec<Guarantee>,
    },
}

/// New features that require a minor version bump
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NewFeature {
    AddedStruct {
        name: String,
        field_count: usize,
    },
    AddedEnum {
        name: String,
        variant_count: usize,
    },
    AddedField {
        type_name: String,
        field_name: String,
        field_type: String,
        optional: bool,
    },
    AddedEnumVariant {
        enum_name: String,
        variant: String,
    },
    AddedFunction {
        protocol_name: String,
        function_name: String,
        signature: String,
    },
    /// A function declares a new error (`! Name`). Older callers see it as
    /// a remote error they don't know.
    AddedThrownError {
        protocol_name: String,
        function_name: String,
        error: String,
    },
    AddedProtocol {
        name: String,
        function_count: usize,
    },
    AddedError {
        name: String,
        field_count: usize,
    },
    AddedConstant {
        name: String,
        ty: String,
    },
    /// A constant's value changed, and nothing on the wire uses it: no
    /// validator argument and no field default. (One a validator uses is
    /// [`BreakingChange::ValidationTightened`]; one only a default uses is
    /// [`Modification::ChangedConstantValue`].)
    ChangedConstantValue {
        name: String,
        old_value: Option<String>,
        new_value: Option<String>,
    },
    AddedTypeAlias {
        name: String,
        target: String,
    },
    AddedValidator {
        name: String,
    },
    /// Validators were only removed from a declaration: what's accepted
    /// widens.
    ValidationLoosened {
        target: String,
    },
    /// `@deprecated` was added to a declaration.
    Deprecated {
        target: String,
    },
    /// A protocol keeps guarantees it used to give up.
    RestoredGuarantees {
        target: String,
        #[serde(with = "guarantee_names")]
        #[schemars(with = "Vec<String>")]
        guarantees: Vec<Guarantee>,
    },
}

/// [`Guarantee`]s by their written names (`schema_agreement`), as
/// `comline inspect --json` writes them.
mod guarantee_names {
    use crate::schema::ir::frozen::unit::Guarantee;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(guarantees: &[Guarantee], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(guarantees.iter().map(|g| g.name()))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Guarantee>, D::Error> {
        Vec::<String>::deserialize(d)?
            .into_iter()
            .map(|name| {
                Guarantee::from_name(&name)
                    .ok_or_else(|| serde::de::Error::custom(format!("`{name}` isn't a guarantee")))
            })
            .collect()
    }
}

/// Non-breaking modifications that may warrant a patch bump
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Modification {
    /// A docstring's text changed: a declaration's (`S`) or a member's
    /// (`S.field`, `P.function`). Documentation only: a patch.
    DocstringChanged {
        name: String,
    },
    /// A type respelled without changing what it is: swapped for an
    /// equivalent alias, either way, or one alias for another with the same
    /// target (compared after resolving aliases, core#110). `target` is the
    /// field (`S.f`), function (`P.f`), constant or alias.
    TypeRespelled {
        target: String,
        old_type: String,
        new_type: String,
    },
    /// A constant's value changed where only field defaults use it:
    /// defaults don't travel on the wire.
    ChangedConstantValue {
        name: String,
        old_value: Option<String>,
        new_value: Option<String>,
    },
    ChangedFieldDefault {
        type_name: String,
        field_name: String,
    },
    ChangedErrorMessage {
        name: String,
    },
    /// An annotation that doesn't change the wire changed: `@timeout_ms`,
    /// `@idempotent`, `@deprecated` removed or reworded, or one core doesn't
    /// know.
    ChangedAnnotation {
        target: String,
        key: String,
        old_value: Option<String>,
        new_value: Option<String>,
    },
}

/// What the wire entries in play say about how things travel, from their
/// profiles' facts (`core_stdlib/packages/comline/profiles/`). The rules
/// that depend on the format or envelope read these, never a list of
/// format names.
///
/// Each flag is the *lenient* reading and holds only when every wire entry
/// in play states it, so [`WireFacts::default`] is the strictest: what an
/// unknown wire entry (one with no profile the comparison can read) gets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WireFacts {
    /// Every format keys struct fields by name (`struct_fields = by_name`).
    pub fields_by_name: bool,
    /// Every format ignores an unknown field and accepts a missing optional
    /// one (`unknown_field = ignored`, `missing_optional = absent`).
    pub optional_fields_tolerated: bool,
    /// Every format encodes enum variants by name (`enum_variants = by_name`).
    pub variants_by_name: bool,
    /// Every envelope sends errors by name (`errors = by_name`), so an
    /// error's ordinal doesn't travel.
    pub errors_by_name: bool,
    /// Per protocol (`namespace::Protocol`): whether its envelope calls
    /// functions by something stable (`calls = by_name` or `by_id`) rather
    /// than by their index. A protocol not listed is called by index.
    pub calls_stable: BTreeMap<String, bool>,
    /// Per protocol: whether its envelope calls functions by their number
    /// (`calls = by_id`), so a protocol's or a function's number travels
    /// (`comline.handshake@2`, core#127). A protocol not listed isn't.
    pub calls_by_id: BTreeMap<String, bool>,
    /// The old version's wire numbers, from its facts
    /// (`comline_core::compat`): `namespace::Protocol` for a protocol,
    /// `namespace::Protocol.function` for a function. Empty when the
    /// caller has none; an `@id` written where none was then counts as a
    /// moved number.
    pub numbers: BTreeMap<String, u16>,
}

/// One version of a package, for [`WireFacts::of`]: its schemas, its own
/// frozen config (its `wire` defaults; empty for none), and the wire entry
/// declarations it sees ([`WireEntries`]: its own and its dependencies', as
/// `comline_core::inspect` sees them).
pub type Version<'a> = (&'a [Vec<FrozenUnit>], &'a [ConfigUnit], &'a WireEntries<'a>);

impl WireFacts {
    /// The facts of both versions of a package. Each protocol's envelope is
    /// its frozen `@envelope`, else the package's, else core's; its format
    /// the package's, else its envelope's default (as `comline_core::inspect`
    /// resolves them). A package with no protocol has its default format and
    /// envelope in play. Facts come from the official profiles; any other
    /// wire entry reads as the strictest.
    ///
    /// An envelope that no official profile and none of the declarations seen
    /// states, in wire entries that aren't [`complete`](WireEntries::complete),
    /// leaves the format unknown, which is the strictest too: a dependency
    /// whose config wasn't kept may be the one declaring it, and what it
    /// writes can't be assumed.
    pub fn of(old: Version<'_>, new: Version<'_>) -> Self {
        let mut formats: Vec<Option<&Profile>> = vec![];
        let mut envelopes: Vec<Option<&Profile>> = vec![];
        let mut calls: BTreeMap<String, Vec<Option<&Profile>>> = BTreeMap::new();
        for (schemas, config, wire_entries) in [old, new] {
            let (wire_format, wire_envelope) = crate::package::config::ir::frozen::wire(config);
            let mut any = false;
            for units in schemas {
                let namespace = schema_namespace(units).unwrap_or("");
                for unit in units {
                    let FrozenUnit::Protocol(unit_items::Protocol { name, parameters, .. }) = unit else { continue };
                    any = true;
                    // Absent from a compiled protocol only where it's the
                    // implicit one: read as built, whatever today's default.
                    let envelope = written_envelope(parameters)
                        .or(wire_envelope)
                        .unwrap_or(IMPLICIT_ENVELOPE);
                    let envelope_profile = official::profile(WireKind::Envelope, envelope);
                    let format = wire_format.or_else(|| default_format_known(envelope, wire_entries));
                    formats.push(format.and_then(|f| official::profile(WireKind::Format, f)));
                    envelopes.push(envelope_profile);
                    calls.entry(protocol_key(namespace, name)).or_default().push(envelope_profile);
                }
            }
            if !any {
                formats.push(official::profile(WireKind::Format, wire_format.unwrap_or(DEFAULT_FORMAT)));
                envelopes.push(official::profile(WireKind::Envelope, wire_envelope.unwrap_or(DEFAULT_ENVELOPE)));
            }
        }
        let all = |profiles: &[Option<&Profile>], fact: &str, values: &[&str]| {
            !profiles.is_empty()
                && profiles.iter().all(|p| {
                    p.and_then(|p| p.facts.get(fact)).is_some_and(|f| values.contains(&f.value.as_str()))
                })
        };
        WireFacts {
            fields_by_name: all(&formats, fact::STRUCT_FIELDS, &["by_name"]),
            optional_fields_tolerated: all(&formats, fact::UNKNOWN_FIELD, &["ignored"])
                && all(&formats, fact::MISSING_OPTIONAL, &["absent"]),
            variants_by_name: all(&formats, fact::ENUM_VARIANTS, &["by_name"]),
            errors_by_name: all(&envelopes, fact::ERRORS, &["by_name"]),
            calls_by_id: calls
                .iter()
                .map(|(key, profiles)| (key.clone(), all(profiles, fact::CALLS, &["by_id"])))
                .collect(),
            calls_stable: calls
                .into_iter()
                .map(|(key, profiles)| {
                    let stable = all(&profiles, fact::CALLS, &["by_name", "by_id"]);
                    (key, stable)
                })
                .collect(),
            numbers: BTreeMap::new(),
        }
    }

    fn calls_stable(&self, namespace: &str, protocol: &str) -> bool {
        self.calls_stable.get(&protocol_key(namespace, protocol)).copied().unwrap_or(false)
    }

    /// Whether protocol `namespace::protocol`'s envelope calls by number.
    pub fn calls_by_id(&self, namespace: &str, protocol: &str) -> bool {
        self.calls_by_id.get(&protocol_key(namespace, protocol)).copied().unwrap_or(false)
    }
}

fn protocol_key(namespace: &str, protocol: &str) -> String {
    if namespace.is_empty() {
        protocol.to_string()
    } else {
        format!("{namespace}::{protocol}")
    }
}

/// A protocol's `@envelope` name as frozen, either form, unresolved.
fn written_envelope(parameters: &[FrozenUnit]) -> Option<&str> {
    parameters.iter().find_map(|p| match p {
        FrozenUnit::Property { name, value } if name == "envelope" => match value {
            ConfigValue::Str(v) => Some(v.as_str()),
            ConfigValue::Dict(_) => match value.entry("name") {
                Some(ConfigValue::Str(v)) => Some(v.as_str()),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    })
}

/// What the names written in two versions of a package stand for, for comparing
/// any of their schemas. Names are compared by the declaration they lead to,
/// never by how they are written: `Data` and `common::Data` can be one struct,
/// and `User` in two versions two of them.
pub struct Names<'a> {
    old: Resolver<'a>,
    new: Resolver<'a>,
    /// The names of the other packages' declarations this one reaches.
    reach: BTreeSet<String>,
    /// The namespaces the new version has under another name, and that name:
    /// of the package's own schemas, and of each dependency's.
    renamed: Vec<(String, String)>,
}

/// The schemas a version of a package was compiled with, for [`Names::of`]: its
/// own, and those of the packages it depends on, by the name each has in it.
pub type Schemas<'a> = (&'a [Vec<FrozenUnit>], &'a BTreeMap<String, Vec<Vec<FrozenUnit>>>);

impl<'a> Names<'a> {
    pub fn of(old: Schemas<'a>, new: Schemas<'a>) -> Self {
        let names = |(own, dependencies): Schemas<'a>| {
            let schemas = own.iter().chain(dependencies.values().flatten());
            Resolver::new(schemas.map(Vec::as_slice), dependencies.keys().cloned())
        };
        let others: Vec<_> = old.1.values().chain(new.1.values()).map(Vec::as_slice).collect();
        let reach = reached_by(&[old.0, new.0], &others);
        let mut renamed = vec![];
        renamed.extend(renamed_namespace(old.0, new.0, |_| true));
        for (package, before) in old.1 {
            let after = new.1.get(package).map_or(&[][..], Vec::as_slice);
            renamed.extend(renamed_namespace(before, after, |name| reach.contains(name)));
        }
        Names { old: names(old), new: names(new), reach, renamed }
    }

    /// The names of the other packages' declarations this one reaches in
    /// either version ([`reached_by`]).
    pub fn reach(&self) -> &BTreeSet<String> {
        &self.reach
    }

    /// The changes between `old_schemas` and `new_schemas`, some of the two
    /// versions' schemas: [`analyze_package_changes_with`], for a package with
    /// dependencies.
    ///
    /// A file whose namespace exists only in `old` is compared against nothing,
    /// so each of its declarations is a removal; one only in `new`, an addition.
    /// Pairing by namespace rather than by position means adding, renaming or
    /// reordering files doesn't pair the wrong schemas. One namespace gone and
    /// one new holding the same declarations is a rename: reported as one, and
    /// their contents compared.
    pub fn compare(
        &self,
        old_schemas: &[Vec<FrozenUnit>],
        new_schemas: &[Vec<FrozenUnit>],
        facts: &WireFacts,
    ) -> SchemaChanges {
        let old = by_namespace(old_schemas);
        let new = by_namespace(new_schemas);
        let (old_side, new_side) = (Side::old(self), Side::new(self));
        let compared = |old_units: &[FrozenUnit], new_units: &[FrozenUnit], namespace: &str| {
            let context = Context {
                old: old_side.place(old_units),
                new: new_side.place(new_units),
                facts,
                namespace,
                respelled: true,
            };
            analyze(old_units, new_units, &context)
        };

        // A rename has both here: with one of the two left out, what the other
        // has is removed or added.
        let renamed: Vec<&(String, String)> =
            self.renamed.iter().filter(|(from, to)| old.contains_key(from) && new.contains_key(to)).collect();

        let mut changes = SchemaChanges::default();
        for (namespace, old_units) in &old {
            if let Some((from, to)) = renamed.iter().find(|(from, _)| from == namespace) {
                changes.breaking_changes.push(BreakingChange::RenamedNamespace {
                    old_name: from.clone(),
                    new_name: to.clone(),
                });
                changes.extend(compared(old_units, new[to], to));
                continue;
            }
            let new_units = new.get(namespace).copied().unwrap_or(&[]);
            changes.extend(compared(old_units, new_units, namespace));
        }
        for (namespace, new_units) in &new {
            let is_rename_target = renamed.iter().any(|(_, to)| to == namespace);
            if !old.contains_key(namespace) && !is_rename_target {
                changes.extend(compared(&[], new_units, namespace));
            }
        }
        changes
    }
}

/// The namespace `new` has under another name, and that name: the one gone and
/// the one new, where they declare the same names of those that `count`.
fn renamed_namespace<'a>(
    old: &'a [Vec<FrozenUnit>],
    new: &'a [Vec<FrozenUnit>],
    count: impl Fn(&str) -> bool,
) -> Option<(String, String)> {
    let (old, new) = (by_namespace(old), by_namespace(new));
    let mut gone = old.iter().filter(|(namespace, _)| !new.contains_key(*namespace));
    let mut added = new.iter().filter(|(namespace, _)| !old.contains_key(*namespace));
    let (Some((from, before)), None) = (gone.next(), gone.next()) else { return None };
    let (Some((to, after)), None) = (added.next(), added.next()) else { return None };
    let names = |units: &'a [FrozenUnit]| -> BTreeSet<&'a str> {
        units.iter().filter_map(declared_name).filter(|name| count(name)).collect()
    };
    let (before, after) = (names(before), names(after));
    (!before.is_empty() && before == after).then(|| (from.clone(), to.clone()))
}

/// One version in a comparison.
struct Side<'a> {
    names: &'a Resolver<'a>,
    /// The names of the other packages' declarations this one reaches.
    reach: &'a BTreeSet<String>,
    /// The namespaces the new version has under another name, and that name
    /// (the old version's side only): what is declared there is the same.
    renamed: &'a [(String, String)],
    /// Worked out when a constant turns out to have changed: [`Self::uses`].
    uses: OnceCell<Uses>,
}

/// What a version uses its constants for: the paths of those it does.
#[derive(Default)]
struct Uses {
    /// As an argument of a validator, or the default of one's parameter.
    validators: HashSet<String>,
    /// As the default of a field.
    defaults: HashSet<String>,
}

impl<'a> Side<'a> {
    fn old(names: &'a Names<'a>) -> Self {
        Side { names: &names.old, reach: &names.reach, renamed: &names.renamed, uses: OnceCell::new() }
    }

    fn new(names: &'a Names<'a>) -> Self {
        Side { names: &names.new, reach: &names.reach, renamed: &[], uses: OnceCell::new() }
    }

    /// What the version's constants are used for, by the package's own schemas
    /// and by all it reaches of the others: a dependency's constant can be what
    /// the package's own validator checks, and what a validator the package
    /// has nothing to do with checks is no use of it.
    fn uses(&self) -> &Uses {
        self.uses.get_or_init(|| {
            let mut uses = Uses::default();
            // A constant another constant names (`const B: u32 = A`, core#168)
            // is used wherever that one is: changing `A` changes `B`.
            let mut named: Vec<(String, String)> = vec![];
            for Found { schema, unit } in self.names.declarations() {
                let reached = || declared_name(unit).is_some_and(|name| self.reach.contains(name));
                if self.names.is_other_package(schema) && !reached() {
                    continue;
                }
                let place = Place { side: self, schema: Some(schema) };
                place.constants_used(unit, &mut uses);
                if let FrozenUnit::Constant(unit_items::Constant { name, ty, value, .. }) = unit {
                    named.extend(place.constant_in(ty, value).map(|target| (place.path_here(name), target)));
                }
            }
            for used in [&mut uses.validators, &mut uses.defaults] {
                loop {
                    let more: Vec<String> = named
                        .iter()
                        .filter(|(name, target)| used.contains(name) && !used.contains(target))
                        .map(|(_, target)| target.clone())
                        .collect();
                    if more.is_empty() {
                        break;
                    }
                    used.extend(more);
                }
            }
            uses
        })
    }

    /// Where the names in the schema `units` are written.
    fn place(&self, units: &[FrozenUnit]) -> Place<'_> {
        Place { side: self, schema: self.names.scope_of(schema_namespace(units).unwrap_or("")) }
    }

    /// The path of what the schema `namespace` declares as `name`, as the new
    /// version has it.
    fn path(&self, namespace: &str, name: &str) -> String {
        let renamed = self.renamed.iter().find(|(from, _)| from == namespace);
        protocol_key(renamed.map_or(namespace, |(_, to)| to), name)
    }
}

/// A schema of one version: where a name is written, which decides what it
/// stands for. `schema` is `None` for one the version doesn't have.
#[derive(Clone, Copy)]
struct Place<'c> {
    side: &'c Side<'c>,
    schema: Option<usize>,
}

/// A validator applied to something, by what it checks: the path of its
/// declaration, and each of its arguments.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Applied {
    validator: String,
    arguments: BTreeMap<String, Argument>,
}

/// What a parameter of a validator is: a constant, by its path, or a value, as
/// text.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Argument {
    Constant(String),
    Value(String),
}

/// An error a function throws: which one it is, by the path of its
/// declaration, and the name it goes by.
#[derive(Debug, Clone)]
struct Thrown {
    path: String,
    name: String,
}

impl<'c> Place<'c> {
    fn at(&self, schema: usize) -> Self {
        Place { side: self.side, schema: Some(schema) }
    }

    /// Where the names in `unit`, one of this schema's, are written: for
    /// another schema's error, which this one throws, in that one.
    fn within(&self, unit: &FrozenUnit) -> Self {
        Place { schema: self.schema.map(|schema| self.side.names.scope_within(schema, unit)), ..*self }
    }

    /// The declaration `name` leads to, of a kind `wanted` takes; or, where
    /// it isn't among the schemas given, the path it would have.
    fn find(&self, name: &str, wanted: fn(&FrozenUnit) -> bool) -> Result<Found<'c>, String> {
        let Some(schema) = self.schema else { return Err(name.to_string()) };
        self.side.names.find(schema, name, wanted).map_err(|why| match why {
            Unresolved::NotLoaded(path) | Unresolved::NotDeclared(path) => path,
            Unresolved::NotInScope | Unresolved::WrongKind => name.to_string(),
        })
    }

    fn path_of(&self, found: &Found) -> String {
        let name = declared_name(found.unit).unwrap_or_default();
        self.side.path(self.side.names.namespace(found.schema), name)
    }

    /// The path of what this schema declares as `name`.
    fn path_here(&self, name: &str) -> String {
        self.side.path(self.schema.map_or("", |schema| self.side.names.namespace(schema)), name)
    }

    /// The path of the constant `name` leads to, if it leads to one.
    fn constant(&self, name: &str) -> Option<String> {
        let found = self.find(name, |unit| matches!(unit, FrozenUnit::Constant(_))).ok()?;
        Some(self.path_of(&found))
    }

    /// `ty` by what it means: every alias replaced by what it stands for, read
    /// in the schema that declares it, and every other name by its path.
    fn meaning(&self, ty: &TypeRef) -> TypeRef {
        self.meaning_through(ty, 0)
    }

    fn meaning_through(&self, ty: &TypeRef, aliases: usize) -> TypeRef {
        // Bounded: a cycle of aliases was refused before it could be frozen.
        if aliases > 32 {
            return ty.clone();
        }
        ty.map_named(&mut |name| {
            Some(match self.find(name, is_type) {
                Ok(Found { schema, unit: FrozenUnit::TypeAlias(alias) }) => {
                    self.at(schema).meaning_through(&alias.target, aliases + 1)
                }
                Ok(found) => TypeRef::Named(self.path_of(&found)),
                Err(path) => TypeRef::Named(path),
            })
        })
    }

    /// `ty` for a message: as written, and what it stands for if that is
    /// through an alias (`Id (u64)`).
    fn shown(&self, ty: &TypeRef) -> String {
        let mut aliased = false;
        ty.map_named(&mut |name| {
            aliased |= matches!(self.find(name, is_type), Ok(Found { unit: FrozenUnit::TypeAlias(_), .. }));
            None
        });
        if aliased { self.shown_by_path(ty) } else { ty.to_string() }
    }

    fn shown_by_path(&self, ty: &TypeRef) -> String {
        format!("{ty} ({})", self.meaning(ty))
    }

    /// Whether a name written as a value of type `ty` is a constant's: for a
    /// number, a boolean or text. An enum's is one of its variants.
    fn takes_constant(&self, ty: &TypeRef) -> bool {
        match self.meaning(ty) {
            TypeRef::Primitive(_) => true,
            TypeRef::Array { element, .. } => *element == TypeRef::Primitive(PrimitiveType::Char),
            _ => false,
        }
    }

    /// The path of the constant that is the value `value` of something of type
    /// `ty`, if it is one.
    fn constant_in(&self, ty: &TypeRef, value: &Option<Literal>) -> Option<String> {
        match value {
            Some(Literal::Reference(name)) if self.takes_constant(ty) => self.constant(name),
            _ => None,
        }
    }

    /// `value`, of type `ty`, with a constant by its path.
    fn value(&self, ty: &TypeRef, value: &Option<Literal>) -> Option<Literal> {
        self.constant_in(ty, value).map(Literal::Reference).or_else(|| value.clone())
    }

    /// The error `unit` is, if it is one, and its ordinal in this schema.
    fn error(&self, unit: &FrozenUnit) -> Option<(u16, Thrown)> {
        let FrozenUnit::Error(unit_items::Error { ordinal, name, imported_from, .. }) = unit else { return None };
        let declaring = self.within(unit);
        let path = match imported_from {
            // Its schema isn't among those given: a package this one doesn't hold.
            Some(namespace) if declaring.schema == self.schema => self.side.path(namespace, name),
            _ => declaring.path_here(name),
        };
        Some((*ordinal, Thrown { path, name: name.clone() }))
    }

    /// The validators among `parameters`, by what they check. An argument a
    /// call leaves out is the validator's own default (core#156), so a changed
    /// default changes each call that relies on it, and writing one out is no
    /// change.
    fn validators(&self, parameters: &[FrozenUnit]) -> BTreeSet<Applied> {
        parameters
            .iter()
            .filter_map(|parameter| match parameter {
                FrozenUnit::ValidatorRef(call) => Some(self.applied(call)),
                _ => None,
            })
            .collect()
    }

    fn applied(&self, call: &unit_items::ValidatorRef) -> Applied {
        let found = self.find(&call.name, |unit| matches!(unit, FrozenUnit::Validator(_)));
        let mut arguments = BTreeMap::new();
        // Parameters whose value is no constant: an enum's is a variant.
        let mut no_constant: Vec<&str> = vec![];
        if let Ok(Found { schema, unit: FrozenUnit::Validator(validator) }) = &found {
            let there = self.at(*schema);
            for property in &validator.properties {
                let FrozenUnit::Field(unit_items::Field { name, ty, default, .. }) = property else { continue };
                if !there.takes_constant(ty) {
                    no_constant.push(name);
                }
                let argument = match (there.constant_in(ty, default), default) {
                    (Some(constant), _) => Argument::Constant(constant),
                    (None, Some(Literal::String(text))) => Argument::Value(text.clone()),
                    (None, Some(other)) => Argument::Value(other.to_string()),
                    (None, None) => continue,
                };
                arguments.insert(name.clone(), argument);
            }
        }
        for argument in &call.args {
            let FrozenUnit::Property { name, value } = argument else { continue };
            let constant = match value {
                ConfigValue::Name(constant) | ConfigValue::Path(constant)
                    if !no_constant.contains(&name.as_str()) => self.constant(constant),
                _ => None,
            };
            let argument = constant.map_or_else(|| Argument::Value(render_value(value)), Argument::Constant);
            arguments.insert(name.clone(), argument);
        }
        let validator = match found {
            Ok(found) => self.path_of(&found),
            Err(path) => path,
        };
        Applied { validator, arguments }
    }

    /// The validators the aliases `ty` goes through apply.
    fn alias_validators(&self, ty: &TypeRef) -> BTreeSet<Applied> {
        let mut applied = BTreeSet::new();
        let (mut place, mut ty) = (*self, ty);
        for _ in 0..32 {
            let TypeRef::Named(name) = ty else { break };
            let Ok(Found { schema, unit: FrozenUnit::TypeAlias(alias) }) = place.find(name, is_type) else { break };
            place = place.at(schema);
            applied.extend(place.validators(&alias.parameters));
            ty = &alias.target;
        }
        applied
    }

    /// What a validator's declaration checks: its parameters, what it is for
    /// and its asserts, without its docstring or where it is written.
    fn validator_shape(&self, unit: &FrozenUnit) -> Option<FrozenUnit> {
        let FrozenUnit::Validator(validator) = unit else { return None };
        let mut shape = validator.clone();
        shape.docstring = None;
        shape.targets.iter_mut().for_each(|target| *target = self.meaning(target));
        for property in &mut shape.properties {
            if let FrozenUnit::Field(field) = property {
                field.default = self.value(&field.ty, &field.default);
                field.ty = self.meaning(&field.ty);
            }
        }
        let mut shape = FrozenUnit::Validator(shape);
        clear_spans(&mut shape);
        Some(shape)
    }

    /// Adds what the declaration `unit` of this schema uses constants for.
    fn constants_used(&self, unit: &FrozenUnit, uses: &mut Uses) {
        let mut all = |units: &[FrozenUnit]| units.iter().for_each(|unit| self.constants_used(unit, uses));
        match unit {
            FrozenUnit::Struct(unit_items::Struct { parameters, fields, .. })
            | FrozenUnit::Error(unit_items::Error { parameters, fields, .. }) => {
                all(parameters);
                all(fields);
            }
            FrozenUnit::TypeAlias(unit_items::TypeAlias { parameters, .. })
            | FrozenUnit::Protocol(unit_items::Protocol { parameters, .. }) => all(parameters),
            FrozenUnit::Field(unit_items::Field { ty, parameters, default, .. }) => {
                all(parameters);
                uses.defaults.extend(self.constant_in(ty, default));
            }
            FrozenUnit::Validator(unit_items::Validator { properties, .. }) => {
                for property in properties {
                    if let FrozenUnit::Field(unit_items::Field { ty, default, .. }) = property {
                        uses.validators.extend(self.constant_in(ty, default));
                    }
                }
            }
            FrozenUnit::ValidatorRef(call) => {
                let arguments = self.applied(call).arguments.into_values();
                uses.validators.extend(arguments.filter_map(|argument| match argument {
                    Argument::Constant(constant) => Some(constant),
                    Argument::Value(_) => None,
                }));
            }
            _ => {}
        }
    }
}

fn last_segment(path: &str) -> &str {
    path.rsplit_once("::").map_or(path, |(_, last)| last)
}

/// Everything a comparison of one schema needs beyond its two versions.
struct Context<'c> {
    old: Place<'c>,
    new: Place<'c>,
    facts: &'c WireFacts,
    namespace: &'c str,
    /// Whether a type written another way is worth reporting: not in a copy
    /// of another schema's error, where the compiler chose how to write it.
    respelled: bool,
}

/// The declarations of several schemas, by name, and what each uses. All by
/// the last segment of a path, which can only reach too far, never too little.
struct Declarations<'a> {
    by_name: HashMap<String, Vec<(&'a FrozenUnit, usize)>>,
    schemas: Vec<Shorthands<'a>>,
}

impl<'a> Declarations<'a> {
    fn of(schemas: impl IntoIterator<Item = &'a [FrozenUnit]>) -> Self {
        let mut declarations = Declarations { by_name: HashMap::new(), schemas: vec![] };
        for units in schemas {
            for (name, unit) in build_index(units) {
                declarations.by_name.entry(name).or_default().push((unit, declarations.schemas.len()));
            }
            declarations.schemas.push(Shorthands::of(units));
        }
        declarations
    }

    /// What the declarations of `name` use.
    fn used_by(&self, name: &str) -> BTreeSet<String> {
        let named = self.by_name.get(name).into_iter().flatten();
        named.flat_map(|(unit, schema)| self.schemas[*schema].used_by(unit)).collect()
    }
}

/// What stands, in one schema, for the name a thing is declared by.
struct Shorthands<'a> {
    /// The `use`s that give what they bring in another name.
    renames: Vec<Import<'a>>,
    /// The errors its functions throw, its own and other schemas', by ordinal.
    errors: HashMap<u16, &'a str>,
}

impl<'a> Shorthands<'a> {
    fn of(units: &'a [FrozenUnit]) -> Self {
        let renames = units.iter().filter_map(Import::of).filter(|import| import.alias.is_some());
        let errors = units.iter().filter_map(|unit| match unit {
            FrozenUnit::Error(unit_items::Error { name, ordinal, .. }) => Some((*ordinal, name.as_str())),
            _ => None,
        });
        Shorthands { renames: renames.collect(), errors: errors.collect() }
    }

    /// The names (last segments) of what `unit`, a declaration of the schema,
    /// uses: types, validators, constants, and the errors a protocol throws.
    fn used_by(&self, unit: &FrozenUnit) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        uses(unit, &mut names);
        constants_named(unit, &mut names);
        if let FrozenUnit::Protocol(unit_items::Protocol { functions, .. }) = unit {
            for function in functions {
                if let FrozenUnit::Function(unit_items::Function { throws, .. }) = function {
                    names.extend(throws.iter().filter_map(|o| self.errors.get(o)).map(ToString::to_string));
                }
            }
        }
        for import in &self.renames {
            if import.alias.is_some_and(|alias| names.contains(alias)) {
                names.insert(last_segment(import.path).to_string());
            }
        }
        names
    }
}

/// The names of the other packages' declarations this package reaches: those
/// its own declarations (`own`, every version compared) import or use, and
/// everything those use in turn, which can be another package's (`others`, all
/// of them, in every version). Matched by last path segment, which can only
/// reach too far, never too little.
pub fn reached_by(own: &[&[Vec<FrozenUnit>]], others: &[&[Vec<FrozenUnit>]]) -> BTreeSet<String> {
    let mut seeds = BTreeSet::new();
    for units in own.iter().copied().flatten() {
        for unit in units {
            // An item a `use` renames is among them, by its path.
            if let FrozenUnit::Import(unit_items::Import { path, .. }) = unit {
                seeds.insert(last_segment(path).to_string());
            }
            if let FrozenUnit::Error(unit_items::Error { name, imported_from: Some(_), .. }) = unit {
                seeds.insert(name.clone());
            }
            uses(unit, &mut seeds);
            constants_named(unit, &mut seeds);
        }
    }
    let declarations = Declarations::of(others.iter().copied().flatten().map(Vec::as_slice));
    let mut reached = BTreeSet::new();
    let mut work: Vec<String> = seeds.into_iter().collect();
    while let Some(name) = work.pop() {
        if !declarations.by_name.contains_key(&name) || reached.contains(&name) {
            continue;
        }
        work.extend(declarations.used_by(&name));
        reached.insert(name);
    }
    reached
}

/// `schemas` with only the declarations in `reach` (and each schema's
/// namespace), for comparing what a package reaches of a dependency.
pub fn within_reach(schemas: &[Vec<FrozenUnit>], reach: &BTreeSet<String>) -> Vec<Vec<FrozenUnit>> {
    schemas
        .iter()
        .map(|units| {
            units
                .iter()
                .filter(|unit| match unit {
                    FrozenUnit::Namespace(_) => true,
                    _ => build_index(std::slice::from_ref(*unit)).keys().any(|n| reach.contains(n)),
                })
                .cloned()
                .collect()
        })
        .collect()
}

/// The names (last segments) of the types and validators `unit` uses.
fn uses(unit: &FrozenUnit, names: &mut BTreeSet<String>) {
    fn type_names(ty: &TypeRef, names: &mut BTreeSet<String>) {
        match ty {
            TypeRef::Named(n) => {
                names.insert(last_segment(n).to_string());
            }
            TypeRef::Array { element, .. } => type_names(element, names),
            TypeRef::Union(types) => types.iter().for_each(|t| type_names(t, names)),
            _ => {}
        }
    }
    let all = |units: &[FrozenUnit], names: &mut BTreeSet<String>| units.iter().for_each(|u| uses(u, names));
    match unit {
        FrozenUnit::Struct(unit_items::Struct { parameters, fields, .. }) | FrozenUnit::Error(unit_items::Error { parameters, fields, .. }) => {
            all(parameters, names);
            all(fields, names);
        }
        FrozenUnit::Field(unit_items::Field { ty, parameters, .. }) => {
            type_names(ty, names);
            all(parameters, names);
        }
        FrozenUnit::TypeAlias(unit_items::TypeAlias { target, parameters, .. }) => {
            type_names(target, names);
            all(parameters, names);
        }
        FrozenUnit::Constant(unit_items::Constant { ty, .. }) => type_names(ty, names),
        FrozenUnit::Protocol(unit_items::Protocol { parameters, functions, .. }) => {
            all(parameters, names);
            all(functions, names);
        }
        FrozenUnit::Function(unit_items::Function { arguments, _return, parameters, .. }) => {
            arguments.iter().for_each(|a| type_names(&a.ty, names));
            if let Some(ty) = _return {
                type_names(ty, names);
            }
            all(parameters, names);
        }
        FrozenUnit::ValidatorRef(unit_items::ValidatorRef { name, .. }) => {
            names.insert(last_segment(name).to_string());
        }
        _ => {}
    }
}

/// Analyze changes between two versions of a package: its schema files,
/// paired by namespace, under the wire entries their own protocols name (and
/// core's defaults). [`analyze_package_changes_with`] takes the facts of a
/// package's declared defaults too.
pub fn analyze_package_changes(
    old_schemas: &[Vec<FrozenUnit>],
    new_schemas: &[Vec<FrozenUnit>],
) -> SchemaChanges {
    // No config to read: the wire entries are the ones the protocols name, and
    // what an envelope nothing here declares writes isn't known.
    let unseen = WireEntries::default();
    let facts = WireFacts::of((old_schemas, &[], &unseen), (new_schemas, &[], &unseen));
    analyze_package_changes_with(old_schemas, new_schemas, &facts)
}

/// Analyze changes between two versions of a package, with the wire entries'
/// facts given ([`WireFacts::of`]), and what a name stands for read among the
/// schemas compared. A package with dependencies has names that lead out of
/// them: [`Names`].
pub fn analyze_package_changes_with(
    old_schemas: &[Vec<FrozenUnit>],
    new_schemas: &[Vec<FrozenUnit>],
    facts: &WireFacts,
) -> SchemaChanges {
    let none = BTreeMap::new();
    Names::of((old_schemas, &none), (new_schemas, &none)).compare(old_schemas, new_schemas, facts)
}

/// Each schema keyed by its namespace. One without a namespace keeps its
/// position, the best there is.
fn by_namespace(schemas: &[Vec<FrozenUnit>]) -> BTreeMap<String, &[FrozenUnit]> {
    schemas
        .iter()
        .enumerate()
        .map(|(i, units)| {
            let key = schema_namespace(units)
                .map(str::to_string)
                .unwrap_or_else(|| format!("#{i}"));
            (key, units.as_slice())
        })
        .collect()
}

/// Analyze changes between two versions of one schema, under the
/// wire entries its own protocols name (and core's defaults).
pub fn analyze_schema_changes(
    old_schema: &[FrozenUnit],
    new_schema: &[FrozenUnit],
) -> SchemaChanges {
    let unseen = WireEntries::default();
    let facts = WireFacts::of(
        (std::slice::from_ref(&old_schema.to_vec()), &[], &unseen),
        (std::slice::from_ref(&new_schema.to_vec()), &[], &unseen),
    );
    let names = |schema| Resolver::new([schema], std::iter::empty::<String>());
    // Two versions of one schema, whatever each calls its namespace.
    let renamed = schema_namespace(old_schema).zip(schema_namespace(new_schema));
    let names = Names {
        old: names(old_schema),
        new: names(new_schema),
        reach: BTreeSet::new(),
        renamed: renamed.map(|(from, to)| (from.to_string(), to.to_string())).into_iter().collect(),
    };
    let (old_side, new_side) = (Side::old(&names), Side::new(&names));
    let context = Context {
        old: old_side.place(old_schema),
        new: new_side.place(new_schema),
        facts: &facts,
        namespace: schema_namespace(new_schema).or(schema_namespace(old_schema)).unwrap_or(""),
        respelled: true,
    };
    analyze(old_schema, new_schema, &context)
}

fn analyze(old_schema: &[FrozenUnit], new_schema: &[FrozenUnit], cx: &Context) -> SchemaChanges {
    let mut changes = SchemaChanges::default();

    // Build indices for efficient lookup
    let old_index = build_index(old_schema);
    let new_index = build_index(new_schema);

    // One protocol gone and one new with the same functions: a rename.
    let functions_of = |unit: &FrozenUnit| match unit {
        FrozenUnit::Protocol(unit_items::Protocol { functions, .. }) => Some(
            functions
                .iter()
                .filter_map(|f| match f {
                    FrozenUnit::Function(unit_items::Function { name, .. }) => Some(name.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>(),
        ),
        _ => None,
    };
    let gone: Vec<&String> = old_index
        .iter()
        .filter(|(n, u)| matches!(u, FrozenUnit::Protocol(_)) && !new_index.contains_key(*n))
        .map(|(n, _)| n)
        .collect();
    let added: Vec<&String> = new_index
        .iter()
        .filter(|(n, u)| matches!(u, FrozenUnit::Protocol(_)) && !old_index.contains_key(*n))
        .map(|(n, _)| n)
        .collect();
    let renamed_protocol: Option<(String, String)> = match (gone.as_slice(), added.as_slice()) {
        ([from], [to]) if functions_of(old_index[*from]) == functions_of(new_index[*to]) => {
            Some(((*from).clone(), (*to).clone()))
        }
        _ => None,
    };
    if let Some((from, to)) = &renamed_protocol {
        changes.breaking_changes.push(BreakingChange::RenamedProtocol {
            old_name: from.clone(),
            new_name: to.clone(),
        });
    }
    let renamed_from = |name: &str| renamed_protocol.as_ref().filter(|(_, to)| to == name).map(|(from, _)| from.as_str());
    let renamed_to = |name: &str| renamed_protocol.as_ref().is_some_and(|(from, _)| from == name);

    // An error the schema declares and another schema's of that name, which
    // it throws, are two: one of them is gone, the other is new.
    let own = |unit: &FrozenUnit| !matches!(unit, FrozenUnit::Error(unit_items::Error { imported_from: Some(_), .. }));
    let replaced = |name: &str| match (old_index.get(name), new_index.get(name)) {
        (Some(old), Some(new)) => own(old) != own(new),
        _ => false,
    };

    // Check for removed declarations (breaking)
    for (name, old_unit) in &old_index {
        if (!new_index.contains_key(name) && !renamed_to(name)) || (replaced(name) && own(old_unit)) {
            let name = name.clone();
            let removed = match old_unit {
                FrozenUnit::Struct(_) => Some(BreakingChange::RemovedStruct { name }),
                FrozenUnit::Enum(_) => Some(BreakingChange::RemovedEnum { name }),
                FrozenUnit::Protocol(_) => Some(BreakingChange::RemovedProtocol { name }),
                FrozenUnit::Error(_) => Some(BreakingChange::RemovedError { name }),
                FrozenUnit::Constant(_) => Some(BreakingChange::RemovedConstant { name }),
                FrozenUnit::TypeAlias(_) => Some(BreakingChange::RemovedTypeAlias { name }),
                FrozenUnit::Validator(_) => Some(BreakingChange::RemovedValidator { name }),
                _ => None,
            };
            changes.breaking_changes.extend(removed);
        }
    }

    // Check for added declarations (features)
    for (name, new_unit) in &new_index {
        if (!old_index.contains_key(name) && renamed_from(name).is_none()) || (replaced(name) && own(new_unit)) {
            let name = name.clone();
            let added = match new_unit {
                FrozenUnit::Struct(unit_items::Struct { fields, .. }) => Some(NewFeature::AddedStruct {
                    name,
                    field_count: fields.len(),
                }),
                FrozenUnit::Enum(unit_items::Enum { variants, .. }) => Some(NewFeature::AddedEnum {
                    name,
                    variant_count: variants.len(),
                }),
                FrozenUnit::Protocol(unit_items::Protocol { functions, .. }) => Some(NewFeature::AddedProtocol {
                    name,
                    function_count: functions.len(),
                }),
                FrozenUnit::Error(unit_items::Error { fields, .. }) => Some(NewFeature::AddedError {
                    name,
                    field_count: fields.len(),
                }),
                FrozenUnit::Constant(unit_items::Constant { ty, .. }) => Some(NewFeature::AddedConstant {
                    name,
                    ty: ty.to_string(),
                }),
                FrozenUnit::TypeAlias(unit_items::TypeAlias { target, .. }) => Some(NewFeature::AddedTypeAlias {
                    name,
                    target: target.to_string(),
                }),
                FrozenUnit::Validator(_) => Some(NewFeature::AddedValidator { name }),
                _ => None,
            };
            changes.new_features.extend(added);
        }
    }

    // Which error each ordinal is, per side, so a function's `! Name` list
    // (which holds ordinals) is compared by them, not by numbers that shift.
    let old_errors: HashMap<u16, Thrown> = old_schema.iter().filter_map(|u| cx.old.error(u)).collect();
    let new_errors: HashMap<u16, Thrown> = new_schema.iter().filter_map(|u| cx.new.error(u)).collect();

    // Check for modifications to existing declarations
    for (name, new_unit) in &new_index {
        let Some(old_unit) = old_index.get(renamed_from(name).unwrap_or(name)) else {
            continue;
        };
        match (old_unit, new_unit) {
            (
                FrozenUnit::Struct(unit_items::Struct {
                    docstring: old_docstring,
                    parameters: old_params,
                    fields: old_fields,
                    ..
                }),
                FrozenUnit::Struct(unit_items::Struct {
                    docstring: new_docstring,
                    parameters: new_params,
                    fields: new_fields,
                    ..
                }),
            ) => {
                compare_struct_fields(name, old_fields, new_fields, cx, &mut changes);
                compare_parameters(name, old_params, new_params, cx, &mut changes);
                push_docstring_change(name, old_docstring, new_docstring, &mut changes);
            }
            (
                FrozenUnit::Enum(unit_items::Enum {
                    docstring: old_docstring,
                    variants: old_variants,
                    ..
                }),
                FrozenUnit::Enum(unit_items::Enum {
                    docstring: new_docstring,
                    variants: new_variants,
                    ..
                }),
            ) => {
                compare_enum_variants(name, old_variants, new_variants, cx, &mut changes);
                push_docstring_change(name, old_docstring, new_docstring, &mut changes);
            }
            (
                FrozenUnit::Protocol(unit_items::Protocol {
                    docstring: old_docstring,
                    parameters: old_params,
                    functions: old_funcs,
                    ..
                }),
                FrozenUnit::Protocol(unit_items::Protocol {
                    docstring: new_docstring,
                    parameters: new_params,
                    functions: new_funcs,
                    ..
                }),
            ) => {
                compare_protocol_functions(
                    name,
                    (old_funcs, &old_errors),
                    (new_funcs, &new_errors),
                    cx,
                    &mut changes,
                );
                compare_id(name, None, old_params, new_params, cx, &mut changes);
                compare_parameters(name, old_params, new_params, cx, &mut changes);
                // Protocol.docstring is a plain String (not Option<String>
                // like the others) - wrap for a uniform comparison helper.
                push_docstring_change(
                    name,
                    &Some(old_docstring.clone()),
                    &Some(new_docstring.clone()),
                    &mut changes,
                );
            }
            (
                FrozenUnit::Constant(unit_items::Constant {
                    docstring: old_docstring,
                    ty: old_ty,
                    value: old_value,
                    ..
                }),
                FrozenUnit::Constant(unit_items::Constant {
                    docstring: new_docstring,
                    ty: new_ty,
                    value: new_value,
                    ..
                }),
            ) => {
                if !compare_types(name, old_ty, new_ty, cx, &mut changes) {
                    let (old_type, new_type) = told_apart(old_ty, new_ty, cx);
                    changes
                        .breaking_changes
                        .push(BreakingChange::ChangedConstantType { name: name.clone(), old_type, new_type });
                } else if cx.old.value(old_ty, old_value) != cx.new.value(new_ty, new_value) {
                    // Counted by what it reaches: a validator argument is the
                    // validator rules (a changed argument narrows), a field
                    // default a patch, nothing on the wire a minor.
                    let (old_value, new_value) = (
                        old_value.as_ref().map(Literal::to_string),
                        new_value.as_ref().map(Literal::to_string),
                    );
                    let sides = [&cx.old, &cx.new];
                    if sides.iter().any(|place| place.side.uses().validators.contains(&place.path_here(name))) {
                        changes
                            .breaking_changes
                            .push(BreakingChange::ValidationTightened { target: name.clone() });
                    } else if sides.iter().any(|place| place.side.uses().defaults.contains(&place.path_here(name))) {
                        changes.modifications.push(Modification::ChangedConstantValue {
                            name: name.clone(),
                            old_value,
                            new_value,
                        });
                    } else {
                        changes.new_features.push(NewFeature::ChangedConstantValue {
                            name: name.clone(),
                            old_value,
                            new_value,
                        });
                    }
                }
                push_docstring_change(name, old_docstring, new_docstring, &mut changes);
            }
            (
                FrozenUnit::Error(unit_items::Error {
                    docstring: old_docstring,
                    parameters: old_params,
                    ordinal: old_ordinal,
                    message: old_message,
                    fields: old_fields,
                    ..
                }),
                FrozenUnit::Error(unit_items::Error {
                    docstring: new_docstring,
                    parameters: new_params,
                    ordinal: new_ordinal,
                    message: new_message,
                    fields: new_fields,
                    ..
                }),
            ) => {
                // Another error of the same name: what the functions that
                // throw it say below.
                let which = |place: &Place, unit| place.error(unit).map(|(_, error)| error.path);
                if which(&cx.old, old_unit) != which(&cx.new, new_unit) {
                    continue;
                }
                let cx = &Context {
                    old: cx.old.within(old_unit),
                    new: cx.new.within(new_unit),
                    respelled: cx.respelled && own(new_unit),
                    ..*cx
                };
                // The ordinal travels where an envelope sends errors by it.
                if old_ordinal != new_ordinal && !cx.facts.errors_by_name {
                    changes
                        .breaking_changes
                        .push(BreakingChange::ChangedErrorOrdinal {
                            name: name.clone(),
                            old_ordinal: *old_ordinal,
                            new_ordinal: *new_ordinal,
                        });
                }
                // An error's fields travel like a struct's, so the same
                // rules apply.
                compare_struct_fields(name, old_fields, new_fields, cx, &mut changes);
                if old_message != new_message {
                    changes
                        .modifications
                        .push(Modification::ChangedErrorMessage { name: name.clone() });
                }
                compare_parameters(name, old_params, new_params, cx, &mut changes);
                push_docstring_change(name, old_docstring, new_docstring, &mut changes);
            }
            (
                FrozenUnit::TypeAlias(unit_items::TypeAlias {
                    docstring: old_docstring,
                    parameters: old_params,
                    target: old_target,
                    ..
                }),
                FrozenUnit::TypeAlias(unit_items::TypeAlias {
                    docstring: new_docstring,
                    parameters: new_params,
                    target: new_target,
                    ..
                }),
            ) => {
                // What it resolves to changing is major (and shows again at
                // every use); a respelled target is a patch.
                if !compare_types(name, old_target, new_target, cx, &mut changes) {
                    let (old_target, new_target) = told_apart(old_target, new_target, cx);
                    changes
                        .breaking_changes
                        .push(BreakingChange::ChangedTypeAliasTarget { name: name.clone(), old_target, new_target });
                }
                compare_parameters(name, old_params, new_params, cx, &mut changes);
                push_docstring_change(name, old_docstring, new_docstring, &mut changes);
            }
            (
                FrozenUnit::Validator(unit_items::Validator {
                    docstring: old_docstring,
                    ..
                }),
                FrozenUnit::Validator(unit_items::Validator {
                    docstring: new_docstring,
                    ..
                }),
            ) => {
                if cx.old.validator_shape(old_unit) != cx.new.validator_shape(new_unit) {
                    changes
                        .breaking_changes
                        .push(BreakingChange::ChangedValidator { name: name.clone() });
                }
                push_docstring_change(name, old_docstring, new_docstring, &mut changes);
            }
            _ => {}
        }
    }

    changes
}

/// Compare two spellings of a type by what each means (core#110). `true`
/// when they're the same type: a respelling is recorded as
/// [`Modification::TypeRespelled`] for `target`. `false` when they
/// differ, for the caller to report as it sees fit.
fn compare_types(
    target: &str,
    old: &TypeRef,
    new: &TypeRef,
    cx: &Context,
    changes: &mut SchemaChanges,
) -> bool {
    if cx.old.meaning(old) != cx.new.meaning(new) {
        return false;
    }
    if old != new && cx.respelled {
        changes.modifications.push(Modification::TypeRespelled {
            target: target.to_string(),
            old_type: old.to_string(),
            new_type: new.to_string(),
        });
    }
    true
}

/// Two types for a message that says one became the other. Two of the same
/// name (`User`, after the `use` of another one) are told apart by path.
fn told_apart(old: &TypeRef, new: &TypeRef, cx: &Context) -> (String, String) {
    let (was, is) = (cx.old.shown(old), cx.new.shown(new));
    if was == is {
        return (cx.old.shown_by_path(old), cx.new.shown_by_path(new));
    }
    (was, is)
}

/// Record a `Modification::DocstringChanged` when a docstring differs
/// between versions - a documentation-only change warrants a patch bump,
/// not silence.
fn push_docstring_change(
    name: &str,
    old_docstring: &Option<String>,
    new_docstring: &Option<String>,
    changes: &mut SchemaChanges,
) {
    if old_docstring != new_docstring {
        changes.modifications.push(Modification::DocstringChanged {
            name: name.to_string(),
        });
    }
}

/// Declarations by name, sorted, so changes come out in a stable order.
fn build_index(schema: &[FrozenUnit]) -> BTreeMap<String, &FrozenUnit> {
    let mut index = BTreeMap::new();
    for unit in schema {
        let name = match unit {
            FrozenUnit::Struct(unit_items::Struct { name, .. })
            | FrozenUnit::Enum(unit_items::Enum { name, .. })
            | FrozenUnit::Protocol(unit_items::Protocol { name, .. })
            | FrozenUnit::Constant(unit_items::Constant { name, .. })
            | FrozenUnit::Error(unit_items::Error { name, .. })
            | FrozenUnit::TypeAlias(unit_items::TypeAlias { name, .. })
            | FrozenUnit::Validator(unit_items::Validator { name, .. }) => Some(name.clone()),
            _ => None,
        };
        if let Some(n) = name {
            index.insert(n, unit);
        }
    }
    index
}

struct FieldInfo<'a> {
    position: usize,
    ty: &'a TypeRef,
    optional: bool,
    default: &'a Option<Literal>,
    docstring: &'a Option<String>,
    parameters: &'a [FrozenUnit],
}

/// Whether the names both versions share kept their relative positions:
/// each one's index in `old` and `new`, among the shared names only.
fn shared_order_kept<'a>(old: &[&'a str], new: &[&'a str]) -> bool {
    let shared_old: Vec<&str> = old.iter().copied().filter(|n| new.contains(n)).collect();
    let shared_new: Vec<&str> = new.iter().copied().filter(|n| old.contains(n)).collect();
    shared_old == shared_new
}

/// Whether every name `old` has is at the same index in `new`: nothing
/// moved, and nothing was inserted before an old one.
fn positions_kept(old: &[&str], new: &[&str]) -> bool {
    old.iter()
        .enumerate()
        .all(|(i, name)| !new.contains(name) || new.get(i) == Some(name))
}

fn compare_struct_fields(
    struct_name: &str,
    old_fields: &[FrozenUnit],
    new_fields: &[FrozenUnit],
    cx: &Context,
    changes: &mut SchemaChanges,
) {
    let old_field_map = build_field_map(old_fields);
    let new_field_map = build_field_map(new_fields);
    let order = |map: &HashMap<String, FieldInfo>| {
        let mut names: Vec<(usize, String)> = map.iter().map(|(n, f)| (f.position, n.clone())).collect();
        names.sort();
        names.into_iter().map(|(_, n)| n).collect::<Vec<_>>()
    };
    let (old_order, new_order) = (order(&old_field_map), order(&new_field_map));
    let old_order: Vec<&str> = old_order.iter().map(String::as_str).collect();
    let new_order: Vec<&str> = new_order.iter().map(String::as_str).collect();

    // Removed fields (breaking), optional ones included: the name is gone.
    for field_name in &old_order {
        if !new_field_map.contains_key(*field_name) {
            changes.breaking_changes.push(BreakingChange::RemovedField {
                type_name: struct_name.to_string(),
                field_name: field_name.to_string(),
            });
        }
    }

    // Where fields travel by position, moving one breaks every peer.
    if !cx.facts.fields_by_name && !shared_order_kept(&old_order, &new_order) {
        changes.breaking_changes.push(BreakingChange::ReorderedFields {
            type_name: struct_name.to_string(),
        });
    }

    for field_name in &new_order {
        let new = &new_field_map[*field_name];
        let field_name = field_name.to_string();
        let Some(old) = old_field_map.get(&field_name) else {
            // A required field is always breaking. An optional one is a
            // feature where every format tolerates an unknown field and a
            // missing optional one, and either keys fields by name or gets
            // it after every old field.
            let appended = new.position >= old_order.len();
            if new.optional
                && cx.facts.optional_fields_tolerated
                && (cx.facts.fields_by_name || appended)
            {
                changes.new_features.push(NewFeature::AddedField {
                    type_name: struct_name.to_string(),
                    field_name,
                    field_type: new.ty.to_string(),
                    optional: true,
                });
            } else if new.optional {
                changes.breaking_changes.push(BreakingChange::AddedOptionalField {
                    type_name: struct_name.to_string(),
                    field_name,
                    field_type: new.ty.to_string(),
                });
            } else {
                changes
                    .breaking_changes
                    .push(BreakingChange::AddedRequiredField {
                        type_name: struct_name.to_string(),
                        field_name,
                        field_type: new.ty.to_string(),
                    });
            }
            continue;
        };
        let target = format!("{struct_name}.{field_name}");

        // Exact match by what they mean, so `f32` -> `f64` and `u8[4]` ->
        // `u8[8]` count, and an alias swap doesn't.
        if !compare_types(&target, old.ty, new.ty, cx, changes) {
            let (old_type, new_type) = told_apart(old.ty, new.ty, cx);
            changes
                .breaking_changes
                .push(BreakingChange::ChangedFieldType {
                    type_name: struct_name.to_string(),
                    field_name: field_name.clone(),
                    old_type,
                    new_type,
                });
        }
        if old.optional != new.optional {
            changes
                .breaking_changes
                .push(BreakingChange::ChangedFieldOptionality {
                    type_name: struct_name.to_string(),
                    field_name: field_name.clone(),
                    now_optional: new.optional,
                });
        }
        if cx.old.value(old.ty, old.default) != cx.new.value(new.ty, new.default) {
            changes.modifications.push(Modification::ChangedFieldDefault {
                type_name: struct_name.to_string(),
                field_name: field_name.clone(),
            });
        }
        compare_annotations(&target, old.parameters, new.parameters, changes);
        // The effective validators: those of the aliases its type goes
        // through, and its own.
        let effective = |place: &Place, field: &FieldInfo| {
            let mut applied = place.alias_validators(field.ty);
            applied.extend(place.validators(field.parameters));
            applied
        };
        compare_validators(&target, effective(&cx.old, old), effective(&cx.new, new), changes);
        push_docstring_change(&target, old.docstring, new.docstring, changes);
    }
}

fn build_field_map(fields: &[FrozenUnit]) -> HashMap<String, FieldInfo<'_>> {
    fields
        .iter()
        .filter(|f| matches!(f, FrozenUnit::Field(_)))
        .enumerate()
        .filter_map(|(position, field)| match field {
            FrozenUnit::Field(unit_items::Field {
                name,
                ty,
                optional,
                default,
                docstring,
                parameters,
                ..
            }) => Some((
                name.clone(),
                FieldInfo {
                    position,
                    ty,
                    optional: *optional,
                    default,
                    docstring,
                    parameters,
                },
            )),
            _ => None,
        })
        .collect()
}

fn compare_enum_variants(
    enum_name: &str,
    old_variants: &[FrozenUnit],
    new_variants: &[FrozenUnit],
    cx: &Context,
    changes: &mut SchemaChanges,
) {
    let old_names = variant_names(old_variants);
    let new_names = variant_names(new_variants);
    let removed: Vec<&str> = old_names
        .iter()
        .copied()
        .filter(|v| !new_names.contains(v))
        .collect();
    let added: Vec<&str> = new_names
        .iter()
        .copied()
        .filter(|v| !old_names.contains(v))
        .collect();

    // Exactly one variant gone and one new in its place: a rename.
    if let ([old], [new]) = (removed.as_slice(), added.as_slice()) {
        let same_place = old_names.iter().position(|v| v == old)
            == new_names.iter().position(|v| v == new);
        if same_place {
            changes
                .breaking_changes
                .push(BreakingChange::RenamedEnumVariant {
                    enum_name: enum_name.to_string(),
                    old_name: old.to_string(),
                    new_name: new.to_string(),
                });
            return;
        }
    }

    // Where variants travel by index, one that moved, or an insertion
    // before an old one, breaks every peer.
    if !cx.facts.variants_by_name && removed.is_empty() && !positions_kept(&old_names, &new_names) {
        changes.breaking_changes.push(BreakingChange::ReorderedEnumVariants {
            enum_name: enum_name.to_string(),
        });
    }

    // Removed variants (breaking)
    for variant in removed {
        changes
            .breaking_changes
            .push(BreakingChange::RemovedEnumVariant {
                enum_name: enum_name.to_string(),
                variant: variant.to_string(),
            });
    }

    // Added variants (feature)
    for variant in added {
        changes.new_features.push(NewFeature::AddedEnumVariant {
            enum_name: enum_name.to_string(),
            variant: variant.to_string(),
        });
    }
}

/// Variant names in declaration order.
fn variant_names(variants: &[FrozenUnit]) -> Vec<&str> {
    variants
        .iter()
        .filter_map(|v| match v {
            FrozenUnit::EnumVariant(name, _) => Some(name.as_str()),
            _ => None,
        })
        .collect()
}

struct FunctionInfo<'a> {
    signature: String,
    arguments: &'a [FrozenArgument],
    ret: &'a Option<TypeRef>,
    throws: Vec<Thrown>,
    docstring: &'a str,
    parameters: &'a [FrozenUnit],
}

fn compare_protocol_functions(
    protocol_name: &str,
    (old_funcs, old_errors): (&[FrozenUnit], &HashMap<u16, Thrown>),
    (new_funcs, new_errors): (&[FrozenUnit], &HashMap<u16, Thrown>),
    cx: &Context,
    changes: &mut SchemaChanges,
) {
    let old_func_map = build_function_map(old_funcs, old_errors);
    let new_func_map = build_function_map(new_funcs, new_errors);
    let order = |funcs: &[FrozenUnit]| -> Vec<String> {
        funcs
            .iter()
            .filter_map(|f| match f {
                FrozenUnit::Function(unit_items::Function { name, .. }) => Some(name.clone()),
                _ => None,
            })
            .collect()
    };
    let (old_order, new_order) = (order(old_funcs), order(new_funcs));
    let old_order: Vec<&str> = old_order.iter().map(String::as_str).collect();
    let new_order: Vec<&str> = new_order.iter().map(String::as_str).collect();

    // Removed functions (breaking)
    for func_name in &old_order {
        if !new_func_map.contains_key(*func_name) {
            changes
                .breaking_changes
                .push(BreakingChange::RemovedFunction {
                    protocol_name: protocol_name.to_string(),
                    function_name: func_name.to_string(),
                });
        }
    }

    // Where the envelope calls by index, a function that moved, or one
    // inserted before an old one, breaks every peer.
    // (A removal shifts the rest too, but is already reported.)
    let removed_any = old_order.iter().any(|f| !new_func_map.contains_key(*f));
    if !cx.facts.calls_stable(cx.namespace, protocol_name)
        && !removed_any
        && !positions_kept(&old_order, &new_order)
    {
        changes.breaking_changes.push(BreakingChange::ReorderedFunctions {
            protocol_name: protocol_name.to_string(),
        });
    }

    for func_name in &new_order {
        let new = &new_func_map[*func_name];
        let func_name = func_name.to_string();
        let Some(old) = old_func_map.get(&func_name) else {
            // Added functions (feature)
            changes.new_features.push(NewFeature::AddedFunction {
                protocol_name: protocol_name.to_string(),
                function_name: func_name.clone(),
                signature: new.signature.clone(),
            });
            continue;
        };
        let target = format!("{protocol_name}.{func_name}");

        // Changed function signatures (breaking), compared by what their types
        // mean: a respelled argument or return type is a patch.
        let resolved = |place: &Place, f: &FunctionInfo| {
            let arguments: Vec<FrozenArgument> = f
                .arguments
                .iter()
                .map(|a| FrozenArgument { name: a.name.clone(), ty: place.meaning(&a.ty), span: (0, 0), parameters: vec![] })
                .collect();
            format_function_signature(&arguments, &f.ret.as_ref().map(|t| place.meaning(t)))
        };
        let (old_resolved, new_resolved) = (resolved(&cx.old, old), resolved(&cx.new, new));
        if old_resolved != new_resolved {
            let details = if old.signature != new.signature {
                format!("{} → {}", old.signature, new.signature)
            } else {
                format!("{old_resolved} → {new_resolved}")
            };
            changes
                .breaking_changes
                .push(BreakingChange::ChangedFunctionSignature {
                    protocol_name: protocol_name.to_string(),
                    function_name: func_name.clone(),
                    details,
                });
        } else if old.signature != new.signature {
            changes.modifications.push(Modification::TypeRespelled {
                target: target.clone(),
                old_type: old.signature.clone(),
                new_type: new.signature.clone(),
            });
        }

        // Two errors of one name are told apart by path.
        let name_of = |error: &Thrown, others: &[Thrown]| {
            let shared = others.iter().any(|other| other.name == error.name && other.path != error.path);
            if shared { error.path.clone() } else { error.name.clone() }
        };
        let missing = |from: &[Thrown], error: &Thrown| !from.iter().any(|other| other.path == error.path);
        for error in old.throws.iter().filter(|error| missing(&new.throws, error)) {
            changes
                .breaking_changes
                .push(BreakingChange::RemovedThrownError {
                    protocol_name: protocol_name.to_string(),
                    function_name: func_name.clone(),
                    error: name_of(error, &new.throws),
                });
        }
        for error in new.throws.iter().filter(|error| missing(&old.throws, error)) {
            changes.new_features.push(NewFeature::AddedThrownError {
                protocol_name: protocol_name.to_string(),
                function_name: func_name.clone(),
                error: name_of(error, &old.throws),
            });
        }

        compare_id(protocol_name, Some(&func_name), old.parameters, new.parameters, cx, changes);
        compare_parameters(&target, old.parameters, new.parameters, cx, changes);
        if old.docstring != new.docstring {
            changes.modifications.push(Modification::DocstringChanged { name: target });
        }
    }
}

fn build_function_map<'a>(
    functions: &'a [FrozenUnit],
    errors: &HashMap<u16, Thrown>,
) -> HashMap<String, FunctionInfo<'a>> {
    functions
        .iter()
        .filter_map(|func| match func {
            FrozenUnit::Function(unit_items::Function {
                name,
                arguments,
                _return,
                throws,
                docstring,
                parameters,
                ..
            }) => Some((
                name.clone(),
                FunctionInfo {
                    signature: format_function_signature(arguments, _return),
                    arguments,
                    ret: _return,
                    throws: throws
                        .iter()
                        .map(|o| {
                            let unknown = || Thrown { path: format!("#{o}"), name: format!("#{o}") };
                            errors.get(o).cloned().unwrap_or_else(unknown)
                        })
                        .collect(),
                    docstring,
                    parameters,
                },
            )),
            _ => None,
        })
        .collect()
}

/// Argument names are part of the signature: JSON keys parameters by name,
/// so renaming one breaks decoding there.
fn format_function_signature(args: &[FrozenArgument], ret: &Option<TypeRef>) -> String {
    let args: Vec<String> = args
        .iter()
        .map(|arg| format!("{}: {}", arg.name, arg.ty))
        .collect();

    let ret_type = ret
        .as_ref()
        .map(TypeRef::to_string)
        .unwrap_or_else(|| "void".to_string());

    format!("({}) -> {}", args.join(", "), ret_type)
}

/// An `@id` written, changed or dropped on protocol `protocol` or its
/// function `function` (`comline.handshake@2`, core#127). It's breaking only where
/// the number moved and the protocol's envelope calls by number
/// (`calls = by_id`); anywhere else it's an annotation like any other.
///
/// The number it had is its old `@id`, else what the old version's facts
/// assigned it ([`WireFacts::numbers`]). Dropping an `@id` keeps the
/// number: an item keeps what it was released with.
fn compare_id(
    protocol: &str,
    function: Option<&str>,
    old: &[FrozenUnit],
    new: &[FrozenUnit],
    cx: &Context,
    changes: &mut SchemaChanges,
) {
    let (old_props, new_props) = (property_map(old), property_map(new));
    let old_value = old_props.get("id").map(|v| render_value(v));
    let new_value = new_props.get("id").map(|v| render_value(v));
    if old_value == new_value {
        return;
    }
    let key = match function {
        Some(f) => format!("{}.{f}", protocol_key(cx.namespace, protocol)),
        None => protocol_key(cx.namespace, protocol),
    };
    let target = match function {
        Some(f) => format!("{protocol}.{f}"),
        None => protocol.to_string(),
    };
    let was = old_value.clone().or_else(|| cx.facts.numbers.get(&key).map(u16::to_string));
    let moved = new_value.as_ref().is_some_and(|new| was.as_ref() != Some(new));
    if moved && cx.facts.calls_by_id(cx.namespace, protocol) {
        changes.breaking_changes.push(BreakingChange::ChangedWireAnnotation {
            target,
            key: "id".to_string(),
            old_value,
            new_value,
        });
    } else {
        changes.modifications.push(Modification::ChangedAnnotation {
            target,
            key: "id".to_string(),
            old_value,
            new_value,
        });
    }
}

/// Compare a declaration's annotations: `@key = value` properties,
/// `@deprecated`, and the validators applied to it.
fn compare_parameters(
    target: &str,
    old: &[FrozenUnit],
    new: &[FrozenUnit],
    cx: &Context,
    changes: &mut SchemaChanges,
) {
    compare_annotations(target, old, new, changes);
    compare_validators(target, cx.old.validators(old), cx.new.validators(new), changes);
}

/// Compare the validators applied to a declaration, as a set: moving one
/// around isn't a change.
fn compare_validators(target: &str, old: BTreeSet<Applied>, new: BTreeSet<Applied>, changes: &mut SchemaChanges) {
    if old == new {
        return;
    }
    let target = target.to_string();
    if new.is_subset(&old) {
        changes.new_features.push(NewFeature::ValidationLoosened { target });
    } else {
        changes.breaking_changes.push(BreakingChange::ValidationTightened { target });
    }
}

/// [`compare_parameters`], the validators aside.
fn compare_annotations(target: &str, old: &[FrozenUnit], new: &[FrozenUnit], changes: &mut SchemaChanges) {
    let old_props = property_map(old);
    let new_props = property_map(new);
    let keys: std::collections::BTreeSet<&str> =
        old_props.keys().chain(new_props.keys()).copied().collect();
    for key in keys {
        let old_value = old_props.get(key).map(|v| render_value(v));
        let new_value = new_props.get(key).map(|v| render_value(v));
        if old_value == new_value {
            continue;
        }
        // An absent `@handshake` means `comline.handshake@1` (core freezes any other
        // default in), and a parameter left out its default; spelling either out changes nothing a peer sees. Only
        // the name and the wire parameters are the wire: a policy is each
        // end's own, so changing one is a patch, whatever the guarantee it
        // gives up says below.
        if key == "handshake" {
            use crate::schema::idl::annotations::{HandshakeValue, IMPLICIT_HANDSHAKE};
            let meaning = |props: &BTreeMap<&str, &ConfigValue>| match props.get(key) {
                Some(value) => HandshakeValue::of(value),
                None => Some(HandshakeValue::named(IMPLICIT_HANDSHAKE)),
            };
            if let (Some(old), Some(new)) = (meaning(&old_props), meaning(&new_props)) {
                if old == new {
                    continue;
                }
                if old.same_wire(&new) {
                    changes.modifications.push(Modification::ChangedAnnotation {
                        target: target.to_string(),
                        key: key.to_string(),
                        old_value,
                        new_value,
                    });
                    continue;
                }
            }
        }
        // `"jsonrpc"` is shorthand for `{ name = "jsonrpc" }`, and an alias
        // spells the same envelope: compared by what they mean. An absent
        // `@envelope` means `comline.call@2` (core freezes any other default in).
        if key == "envelope" {
            use crate::schema::idl::annotations::{EnvelopeValue, IMPLICIT_ENVELOPE};
            let meaning = |props: &BTreeMap<&str, &ConfigValue>| match props.get(key) {
                Some(value) => EnvelopeValue::of(value),
                None => EnvelopeValue::named(IMPLICIT_ENVELOPE),
            };
            if let (Some(old), Some(new)) = (meaning(&old_props), meaning(&new_props)) {
                if old == new {
                    continue;
                }
            }
        }
        match key {
            // Build-time only: it never reaches a peer or generated code.
            "settings" => {}
            // Where each guarantee was acknowledged, written by the compiler.
            // What's given up is judged below; comparing the scopes, so that
            // narrowing a marker is a patch and widening one is major, is
            // for the release that freezes chains (core#222).
            unverified::SCOPES_KEY => {}
            // A wire number: judged by `compare_id`, which knows the envelope.
            "id" => {}
            // Adding or removing the marker is judged by the set it freezes,
            // below; only a reworded reason is reported here. What the
            // package's `unverified` says for the protocol (`unverified_package`)
            // is reported whenever it changes, and as a patch: the reason
            // moving between the package and the marker, or being reworded,
            // changes nothing a peer sees, and what's given up is judged below.
            "unverified" if old_value.is_none() || new_value.is_none() => {}
            // A depth limit is a bound: raising it breaks old receivers,
            // lowering it old senders.
            "envelope" | "handshake" | "max_depth" => changes
                .breaking_changes
                .push(BreakingChange::ChangedWireAnnotation {
                    target: target.to_string(),
                    key: key.to_string(),
                    old_value,
                    new_value,
                }),
            _ => changes.modifications.push(Modification::ChangedAnnotation {
                target: target.to_string(),
                key: key.to_string(),
                old_value,
                new_value,
            }),
        }
    }

    let old_given_up = unverified::frozen_set(old);
    let new_given_up = unverified::frozen_set(new);
    let gave_up: Vec<Guarantee> =
        new_given_up.iter().filter(|g| !old_given_up.contains(g)).copied().collect();
    let restored: Vec<Guarantee> =
        old_given_up.iter().filter(|g| !new_given_up.contains(g)).copied().collect();
    if !gave_up.is_empty() {
        changes.breaking_changes.push(BreakingChange::GaveUpGuarantees {
            target: target.to_string(),
            guarantees: gave_up,
        });
    }
    // A stricter handshake policy is a patch, reported above: version honesty
    // only comes and goes with `same_version_differs`.
    let restored: Vec<Guarantee> = restored.into_iter().filter(|g| *g != Guarantee::VersionHonesty).collect();
    if !restored.is_empty() {
        changes.new_features.push(NewFeature::RestoredGuarantees {
            target: target.to_string(),
            guarantees: restored,
        });
    }

    let old_deprecated = deprecation(old);
    let new_deprecated = deprecation(new);
    if old_deprecated != new_deprecated {
        if old_deprecated.is_none() {
            changes.new_features.push(NewFeature::Deprecated {
                target: target.to_string(),
            });
        } else {
            changes.modifications.push(Modification::ChangedAnnotation {
                target: target.to_string(),
                key: "deprecated".to_string(),
                old_value: old_deprecated,
                new_value: new_deprecated,
            });
        }
    }

}

fn property_map(parameters: &[FrozenUnit]) -> BTreeMap<&str, &ConfigValue> {
    parameters
        .iter()
        .filter_map(|p| match p {
            FrozenUnit::Property { name, value } => Some((name.as_str(), value)),
            _ => None,
        })
        .collect()
}

fn render_value(value: &ConfigValue) -> String {
    value
        .as_text()
        .map(|t| t.into_owned())
        .unwrap_or_else(|| "(marker)".to_string())
}

/// `@deprecated`'s message, or `""` for a bare one. `None` when it's absent
/// or `false`.
fn deprecation(parameters: &[FrozenUnit]) -> Option<String> {
    parameters.iter().find_map(|p| match p {
        FrozenUnit::Deprecated(DeprecatedValue::False) => None,
        FrozenUnit::Deprecated(DeprecatedValue::Message(m)) => Some(m.clone()),
        FrozenUnit::Deprecated(other) => Some(format!("{other:?}")),
        _ => None,
    })
}

// ===== Backward Compatibility =====
// The Differ trait is used by the (incomplete) autodoc system
// We keep it here for compatibility, though it's not used by the new diff system

/// Legacy trait for diffing operations (used by autodoc)
#[allow(unused)]
pub trait Differ {
    fn on_namespace_changed(&mut self, old: &str, new: &str);
    fn on_const_name_changed(&mut self, old: &str, new: &str);
    fn on_const_kind_changed(&mut self, old: u8, new: u8);
    fn on_const_default_value_changed(
        &mut self,
        name: &str,
        left_value: Option<&Literal>,
        right_value: Option<&Literal>,
    );
}

/// The names (last segments) of everything protocol `protocol` reaches in
/// `schemas` (every version compared, the package's own and its
/// dependencies'): the types its functions take, return and throw, what
/// those use in turn, the validators applied on the way, and the constants
/// their arguments name. Matched by last path segment, which can only reach
/// too far, never too little. The protocol's own name is not included.
///
/// `namespaces` names the schemas the protocol is declared in (each version's,
/// so a renamed namespace counts too); `None` takes a protocol of that name
/// in any schema.
pub fn protocol_reach(
    protocol: &str,
    namespaces: Option<&[&str]>,
    schemas: &[&[Vec<FrozenUnit>]],
) -> BTreeSet<String> {
    let every = || schemas.iter().copied().flatten().map(Vec::as_slice);
    let mut reached = BTreeSet::new();
    let mut work: Vec<String> = vec![];
    for units in every() {
        let here = schema_namespace(units).unwrap_or("");
        if namespaces.is_some_and(|ns| !ns.contains(&here)) {
            continue;
        }
        for unit in units {
            if matches!(unit, FrozenUnit::Protocol(unit_items::Protocol { name, .. }) if name == protocol) {
                work.extend(Shorthands::of(units).used_by(unit));
            }
        }
    }
    let declarations = Declarations::of(every());
    while let Some(name) = work.pop() {
        if name == protocol || reached.contains(&name) {
            continue;
        }
        work.extend(declarations.used_by(&name));
        reached.insert(name);
    }
    reached
}

/// The constants (last segments) a unit's validator arguments, validator
/// properties and field defaults name.
fn constants_named(unit: &FrozenUnit, names: &mut BTreeSet<String>) {
    fn value(v: &ConfigValue, names: &mut BTreeSet<String>) {
        match v {
            ConfigValue::Name(n) | ConfigValue::Path(n) => {
                names.insert(last_segment(n).to_string());
            }
            ConfigValue::Dict(entries) => entries.iter().for_each(|(_, v)| value(v, names)),
            _ => {}
        }
    }
    let all = |units: &[FrozenUnit], names: &mut BTreeSet<String>| {
        units.iter().for_each(|u| constants_named(u, names))
    };
    match unit {
        FrozenUnit::Struct(unit_items::Struct { parameters, fields, .. }) | FrozenUnit::Error(unit_items::Error { parameters, fields, .. }) => {
            all(parameters, names);
            all(fields, names);
        }
        FrozenUnit::Field(unit_items::Field { parameters, default, .. }) => {
            if let Some(Literal::Reference(r)) = default {
                names.insert(last_segment(r).to_string());
            }
            all(parameters, names);
        }
        FrozenUnit::Constant(unit_items::Constant { value: Some(Literal::Reference(r)), .. }) => {
            names.insert(last_segment(r).to_string());
        }
        FrozenUnit::TypeAlias(unit_items::TypeAlias { parameters, .. }) => all(parameters, names),
        FrozenUnit::Protocol(unit_items::Protocol { parameters, functions, .. }) => {
            all(parameters, names);
            all(functions, names);
        }
        FrozenUnit::Function(unit_items::Function { parameters, .. }) => all(parameters, names),
        FrozenUnit::Validator(unit_items::Validator { properties, .. }) => all(properties, names),
        FrozenUnit::ValidatorRef(unit_items::ValidatorRef { args, .. }) => all(args, names),
        FrozenUnit::Property { value: v, .. } => value(v, names),
        _ => {}
    }
}

/// Whether a breaking change concerns protocol `protocol`, given what it
/// reaches ([`protocol_reach`]): a change to the protocol itself or one of
/// its functions, or to a declaration it reaches. Renames of a namespace or
/// a protocol never do: names don't reach the wire.
pub fn concerns_protocol(change: &BreakingChange, protocol: &str, reach: &BTreeSet<String>) -> bool {
    use BreakingChange::*;
    let subject = |target: &str| -> String {
        let first = target.split_once('.').map_or(target, |(first, _)| first);
        last_segment(first).to_string()
    };
    let reached = |name: &str| {
        let s = subject(name);
        s == protocol || reach.contains(&s)
    };
    match change {
        RenamedNamespace { .. } | RenamedProtocol { .. } => false,
        RemovedProtocol { name } => name == protocol,
        RemovedFunction { protocol_name, .. }
        | ReorderedFunctions { protocol_name }
        | ChangedFunctionSignature { protocol_name, .. }
        | RemovedThrownError { protocol_name, .. } => protocol_name == protocol,
        RemovedStruct { name }
        | RemovedEnum { name }
        | RemovedError { name }
        | ChangedErrorOrdinal { name, .. }
        | RemovedConstant { name }
        | ChangedConstantType { name, .. }
        | RemovedTypeAlias { name }
        | ChangedTypeAliasTarget { name, .. }
        | RemovedValidator { name }
        | ChangedValidator { name } => reached(name),
        RemovedField { type_name, .. }
        | AddedRequiredField { type_name, .. }
        | AddedOptionalField { type_name, .. }
        | ReorderedFields { type_name }
        | ChangedFieldType { type_name, .. }
        | ChangedFieldOptionality { type_name, .. } => reached(type_name),
        RemovedEnumVariant { enum_name, .. }
        | RenamedEnumVariant { enum_name, .. }
        | ReorderedEnumVariants { enum_name } => reached(enum_name),
        ValidationTightened { target }
        | ChangedWireAnnotation { target, .. } => reached(target),
        // Version honesty is given up by a policy (`same_version_differs =
        // warn`), not by the wire: the bump says so, and peers on this line
        // still understand each other.
        GaveUpGuarantees { target, guarantees } => {
            reached(target) && guarantees.iter().any(|g| *g != Guarantee::VersionHonesty)
        }
    }
}
