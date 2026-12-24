//! Sizes written in types: `T[N]` and `T[max N]` (bounds on types, core#98).
//!
//! Checked on the parsed schema, before it's frozen: the frozen form holds
//! sizes resolved to numbers, and a size that doesn't resolve, or a
//! constant's name, is only known here.
//!
//! - A size is at least 1 and at most `u32::MAX`. A maximum of 0 holds
//!   nothing a reader could tell from absent, and an exact length of 0
//!   carries nothing.
//! - A size that names something names an unsigned integer constant.
//! - Where a type is used (a field, an argument, a return, a validator's
//!   property), an alias of a string or of a dynamic array takes no `[…]`
//!   of its own: its limit is changed in the alias, and a list of it is an
//!   alias of its own. `string`, the built-in name, is exempt.

use std::collections::{HashMap, HashSet};

mod coverage;
pub use coverage::{acknowledged_declarations, ChainsOutcome, Foreign};
pub use super::strict::Strict;

use crate::diagnostics::{Diagnostic, DiagnosticCode};
use crate::package::config::ir::context::ProjectContext;
use crate::schema::idl::grammar::{Declaration, SizeValue, Type};
use crate::schema::ir::compiler::import_resolver::size_constant;
use crate::schema::ir::compiler::references::Scope;
use crate::schema::ir::frozen::types::{PrimitiveType, TypeRef};
use crate::schema::ir::frozen::unit_items;
use crate::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};
pub use crate::schema::ir::unverified::chain::Tails;
use crate::settings::effective::{
    effective_declaration_settings, effective_schema_settings, schema_settings, settings_annotation_of,
};
use crate::settings::keys::{self, DeclPath};
use crate::settings::value::{SettingsDict, SettingsValue};

const SIZE_NOT_POSITIVE: DiagnosticCode = DiagnosticCode::error("bounds::size-not-positive");
const SIZE_TOO_LARGE: DiagnosticCode = DiagnosticCode::error("bounds::size-too-large");
const SIZE_NOT_A_CONSTANT: DiagnosticCode = DiagnosticCode::error("bounds::size-not-a-constant");
const ALIAS_SUFFIX: DiagnosticCode = DiagnosticCode::error("bounds::alias-suffix");

/// The largest size a type can declare.
pub const MAX_SIZE: u64 = u32::MAX as u64;

/// Check every size written in `declarations`' types, and the alias-suffix
/// rule where types are used.
pub fn check_bounds(
    declarations: &[rust_sitter::Spanned<Declaration>],
    use_context: Option<(&[String], &ProjectContext)>,
) -> Result<(), Vec<Diagnostic>> {
    let aliases: HashMap<String, &Type> = declarations
        .iter()
        .filter_map(|decl| match &decl.value {
            Declaration::TypeAlias(alias) => Some((alias.name(), alias.target_type())),
            _ => None,
        })
        .collect();
    let scope = use_context.map(|(namespace, project)| Scope::new(declarations, namespace, project));
    let mut check = Check { declarations, scope, aliases, errors: Vec::new() };

    for decl in declarations {
        match &decl.value {
            Declaration::Struct(s) => {
                for field in s.fields() {
                    let context = format!("Struct '{}', field '{}'", s.name(), field.value.name());
                    check.used(field.value.field_type(), field.value.field_type_span(), &context);
                }
            }
            Declaration::Error(e) => {
                for field in e.fields() {
                    let context = format!("Error '{}', field '{}'", e.name(), field.value.name());
                    check.used(field.value.field_type(), field.value.field_type_span(), &context);
                }
            }
            Declaration::Protocol(p) => {
                for function in p.functions() {
                    let context = format!("Protocol '{}', function '{}'", p.name(), function.value.name());
                    if let Some(args) = function.value.args() {
                        let first = std::iter::once(args.first());
                        for arg in first.chain(args.rest().iter().map(|a| a.arg_type())) {
                            check.used(&arg.arg_type.value, arg.arg_type.span, &context);
                        }
                    }
                    if let Some(ret) = function.value.return_type() {
                        check.used(&ret.return_type.value, ret.return_type.span, &context);
                    }
                }
            }
            Declaration::Validator(v) => {
                for property in v.properties() {
                    let context = format!("Validator '{}', property '{}'", v.name(), property.value.name());
                    check.used(property.value.property_type(), property.span, &context);
                }
                for target in v.targets() {
                    check.sizes(target, decl.span, &format!("Validator '{}'", v.name()));
                }
            }
            Declaration::TypeAlias(a) => {
                // An alias may wrap another in a list: that's its own alias.
                check.sizes(a.target_type(), a.target_type_span(), &format!("Type alias '{}'", a.name()));
            }
            Declaration::Const(c) => {
                check.sizes(c.type_def(), c.type_def_span(), &format!("Constant '{}'", c.name()));
            }
            _ => {}
        }
    }

    if check.errors.is_empty() { Ok(()) } else { Err(check.errors) }
}

struct Check<'a> {
    declarations: &'a [rust_sitter::Spanned<Declaration>],
    scope: Option<Scope<'a>>,
    aliases: HashMap<String, &'a Type>,
    errors: Vec<Diagnostic>,
}

impl Check<'_> {
    /// A type where it's used: its sizes, and no `[…]` on an alias of a
    /// string or a dynamic array.
    fn used(&mut self, ty: &Type, span: (usize, usize), context: &str) {
        self.sizes(ty, span, context);
        self.suffixes(ty, span, context);
    }

    fn suffixes(&mut self, ty: &Type, span: (usize, usize), context: &str) {
        match ty {
            Type::Array(array) => {
                if let Type::Named(name) = array.elem_type() {
                    if let Some(kind) = self.sized_alias(&name.text) {
                        self.errors.push(
                            Diagnostic::new(
                                ALIAS_SUFFIX,
                                format!("`{}` is an alias of {kind}, which takes no `[…]` where it's used", name.text),
                            )
                            .with_context(context.to_string())
                            .with_help(format!(
                                "change the limit in the alias, or declare a list of it as an alias of its own: \
                                 `type {}s = {}`",
                                name.text,
                                // The suffix as written, for the suggestion.
                                Self::written(ty)
                            ))
                            .with_span(span),
                        );
                    }
                }
                self.suffixes(array.elem_type(), span, context);
            }
            Type::Union(union) => {
                for member in union.members() {
                    self.suffixes(member, span, context);
                }
            }
            _ => {}
        }
    }

    /// What a local alias stands for, when it's a string or a dynamic
    /// array, followed through other aliases: `a string`, `a list`.
    fn sized_alias(&self, name: &str) -> Option<&'static str> {
        let mut target = *self.aliases.get(name)?;
        for _ in 0..32 {
            match target {
                Type::String(_) => return Some("a string"),
                Type::Array(array) if matches!(array.elem_type(), Type::Char(_)) => return Some("a string"),
                Type::Array(array) if array.exact().is_none() => return Some("a list"),
                Type::Named(next) => target = self.aliases.get(&next.text)?,
                _ => return None,
            }
        }
        None
    }

    /// `ty` as the schema spells it, for a message.
    fn written(ty: &Type) -> String {
        match ty {
            Type::Array(array) => {
                let inner = Self::written(array.elem_type());
                match (array.exact(), array.max()) {
                    (Some(n), _) => format!("{inner}[{}]", n.text()),
                    (_, Some(n)) => format!("{inner}[max {}]", n.text()),
                    _ => format!("{inner}[]"),
                }
            }
            Type::Named(name) => name.text.clone(),
            other => crate::schema::idl::vocabulary::primitive_name_of(other).unwrap_or("…").to_string(),
        }
    }

    /// Every size written in `ty`.
    fn sizes(&mut self, ty: &Type, span: (usize, usize), context: &str) {
        match ty {
            Type::Array(array) => {
                if let Some(n) = array.exact() {
                    self.size(n, "length", span, context);
                }
                if let Some(n) = array.max() {
                    self.size(n, "maximum", span, context);
                }
                self.sizes(array.elem_type(), span, context);
            }
            Type::Union(union) => {
                for member in union.members() {
                    self.sizes(member, span, context);
                }
            }
            _ => {}
        }
    }

    fn size(&mut self, value: &SizeValue, what: &str, span: (usize, usize), context: &str) {
        let n = match value {
            SizeValue::Integer(i) => i.value().into(),
            SizeValue::Constant(c) => match size_constant(self.declarations, self.scope.as_ref(), &c.text) {
                Some(n) => i128::from(n),
                None => {
                    self.errors.push(
                        Diagnostic::new(
                            SIZE_NOT_A_CONSTANT,
                            format!("the {what} `{}` isn't an unsigned integer constant", c.text),
                        )
                        .with_context(context.to_string())
                        .with_help("name a `u8`, `u16`, `u32` or `u64` constant, or write the number")
                        .with_span(span),
                    );
                    return;
                }
            },
        };
        let named = match value {
            SizeValue::Constant(c) => format!(" (`{}`)", c.text),
            SizeValue::Integer(_) => String::new(),
        };
        if n < 1 {
            self.errors.push(
                Diagnostic::new(SIZE_NOT_POSITIVE, format!("a {what} of {n}{named}: a size is at least 1"))
                    .with_context(context.to_string())
                    .with_help(if what == "maximum" {
                        "a maximum of 0 holds only an empty value; leave the field out, or allow at least 1"
                    } else {
                        "an exact length of 0 carries nothing; leave the field out"
                    })
                    .with_span(span),
            );
        } else if n > i128::from(MAX_SIZE) {
            self.errors.push(
                Diagnostic::new(SIZE_TOO_LARGE, format!("a {what} of {n}{named} is over {MAX_SIZE}"))
                    .with_context(context.to_string())
                    .with_help(format!("a size is at most {MAX_SIZE} (`u32::MAX`)"))
                    .with_span(span),
            );
        }
    }
}

/// Fill in the default bounds of `units`, a schema of a package whose
/// settings are `package_settings` (core#98): every string or dynamic array
/// a type leaves without a maximum takes the `bounds.string.max` or
/// `bounds.array.max` in effect where it's written, and a struct that can
/// contain itself, written without `@max_depth`, takes `bounds.depth.max`.
/// Each is stored resolved, so the frozen schema says what every position
/// holds and a change to a default is a change wherever it lands.
///
/// Settings layer as everywhere else: the package's, the schema's own
/// block, then a declaration's `@settings` preset, a key scoped to the
/// position (`struct.field.bounds.string.max`) before a global one. A
/// maximum written in the type always wins. Another package's types are
/// named, not rewritten here: they keep the maxima their own package gave
/// them.
pub fn apply_default_bounds(units: &mut [FrozenUnit], package_settings: &SettingsDict) {
    let schema = schema_settings(units);
    let schema_effective = effective_schema_settings(package_settings, &schema);
    let effective = |parameters: &[FrozenUnit]| {
        effective_declaration_settings(&schema_effective, &schema, settings_annotation_of(parameters))
    };
    let recursive = self_containing_structs(units);

    for unit in units.iter_mut() {
        match unit {
            FrozenUnit::Struct(unit_items::Struct { name, parameters, fields, .. }) => {
                let decl = effective(parameters);
                if recursive.contains(name.as_str()) && !has_max_depth(parameters) {
                    if let Some(depth) = default_for(&decl, DeclPath::Struct, keys::BOUND_DEPTH) {
                        parameters.push(FrozenUnit::Property {
                            name: "max_depth".to_string(),
                            value: ConfigValue::Integer(depth as i64),
                        });
                    }
                }
                fill_fields(fields, DeclPath::StructField, &effective);
            }
            FrozenUnit::Error(unit_items::Error { fields, imported_from: None, .. }) => {
                fill_fields(fields, DeclPath::ErrorField, &effective);
            }
            FrozenUnit::Protocol(unit_items::Protocol { functions, .. }) => {
                for function in functions {
                    if let FrozenUnit::Function(unit_items::Function { parameters, arguments, _return, .. }) = function {
                        let decl = effective(parameters);
                        let defaults = Defaults::of(&decl, DeclPath::ProtocolFunction);
                        for argument in arguments {
                            defaults.fill(&mut argument.ty);
                        }
                        if let Some(ret) = _return {
                            defaults.fill(ret);
                        }
                    }
                }
            }
            // An alias is filled where it's declared, so wherever it's used
            // holds the same type. A validator's properties are its call's
            // arguments, bounded like any other value.
            FrozenUnit::TypeAlias(unit_items::TypeAlias { parameters, target, .. }) => {
                Defaults::global(&effective(parameters)).fill(target);
            }
            FrozenUnit::Validator(unit_items::Validator { properties, .. }) => {
                let defaults = Defaults::global(&schema_effective);
                for property in properties {
                    if let FrozenUnit::Field(unit_items::Field { ty, .. }) = property {
                        defaults.fill(ty);
                    }
                }
            }
            _ => {}
        }
    }
}

fn fill_fields(fields: &mut [FrozenUnit], decl: DeclPath, effective: &dyn Fn(&[FrozenUnit]) -> SettingsDict) {
    for field in fields {
        if let FrozenUnit::Field(unit_items::Field { parameters, ty, .. }) = field {
            Defaults::of(&effective(parameters), decl).fill(ty);
        }
    }
}

/// The default maxima in effect at one position.
struct Defaults {
    string: Option<u64>,
    array: Option<u64>,
}

impl Defaults {
    fn of(settings: &SettingsDict, decl: DeclPath) -> Self {
        Defaults {
            string: default_for(settings, decl, keys::BOUND_STRING),
            array: default_for(settings, decl, keys::BOUND_ARRAY),
        }
    }

    /// Where no key can be scoped to a declaration: the global form only.
    fn global(settings: &SettingsDict) -> Self {
        let get = |kind| positive(settings.get_path(&keys::bounds_max().key(None, Some(kind))));
        Defaults { string: get(keys::BOUND_STRING), array: get(keys::BOUND_ARRAY) }
    }

    fn fill(&self, ty: &mut TypeRef) {
        match ty {
            TypeRef::Primitive(PrimitiveType::String) => {
                if let Some(max) = self.string {
                    *ty = TypeRef::Array {
                        element: Box::new(TypeRef::Primitive(PrimitiveType::Char)),
                        length: None,
                        max: Some(max),
                    };
                }
            }
            // A string already bounded, or fixed: nothing to fill.
            TypeRef::Array { element, .. } if **element == TypeRef::Primitive(PrimitiveType::Char) => {}
            TypeRef::Array { element, length, max } => {
                if length.is_none() && max.is_none() {
                    *max = self.array;
                }
                self.fill(element);
            }
            TypeRef::Union(members) => members.iter_mut().for_each(|m| self.fill(m)),
            _ => {}
        }
    }
}

/// The `bounds.<kind>.max` in effect for `decl`, its scoped key first.
fn default_for(settings: &SettingsDict, decl: DeclPath, kind: &str) -> Option<u64> {
    keys::bounds_max()
        .candidates(decl, kind)
        .iter()
        .find_map(|key| positive(settings.get_path(key)))
}

fn positive(value: Option<&SettingsValue>) -> Option<u64> {
    match value {
        Some(SettingsValue::Integer(n)) if *n >= 1 => u64::try_from(*n).ok(),
        _ => None,
    }
}

fn has_max_depth(parameters: &[FrozenUnit]) -> bool {
    parameters.iter().any(|p| matches!(p, FrozenUnit::Property { name, .. } if name == "max_depth"))
}

/// The local structs that can contain themselves: one reaches itself
/// through its fields, however they nest (arrays, unions, optionals,
/// aliases, other structs).
fn self_containing_structs(units: &[FrozenUnit]) -> HashSet<String> {
    let aliases: HashMap<&str, &TypeRef> = units
        .iter()
        .filter_map(|u| match u {
            FrozenUnit::TypeAlias(unit_items::TypeAlias { name, target, .. }) => Some((name.as_str(), target)),
            _ => None,
        })
        .collect();
    let edges: HashMap<&str, HashSet<&str>> = units
        .iter()
        .filter_map(|u| match u {
            FrozenUnit::Struct(unit_items::Struct { name, fields, .. }) => {
                let mut reached = HashSet::new();
                for field in fields {
                    if let FrozenUnit::Field(unit_items::Field { ty, .. }) = field {
                        named(ty, &aliases, &mut reached, 0);
                    }
                }
                Some((name.as_str(), reached))
            }
            _ => None,
        })
        .collect();
    let mut recursive = HashSet::new();
    for &start in edges.keys() {
        let mut seen = HashSet::new();
        let mut work: Vec<&str> = edges[start].iter().copied().collect();
        while let Some(next) = work.pop() {
            if next == start {
                recursive.insert(start.to_string());
                break;
            }
            if seen.insert(next) {
                work.extend(edges.get(next).into_iter().flatten().copied());
            }
        }
    }
    recursive
}

/// Every name `ty` refers to, through local aliases.
fn named<'a>(ty: &'a TypeRef, aliases: &HashMap<&str, &'a TypeRef>, out: &mut HashSet<&'a str>, depth: usize) {
    if depth > 32 {
        return;
    }
    match ty {
        TypeRef::Named(name) => match aliases.get(name.as_str()) {
            Some(target) => named(target, aliases, out, depth + 1),
            None => {
                out.insert(name.as_str());
            }
        },
        TypeRef::Array { element, .. } => named(element, aliases, out, depth + 1),
        TypeRef::Union(members) => members.iter().for_each(|m| named(m, aliases, out, depth + 1)),
        _ => {}
    }
}

const UNBOUNDED: DiagnosticCode = DiagnosticCode::error("bounds::unbounded");
const UNBOUNDED_DEPTH: DiagnosticCode = DiagnosticCode::error("bounds::unbounded-depth");

/// No unbounded value (core#98): every string and dynamic array, at every
/// position, has a maximum, and every struct that can contain itself has a
/// depth limit, so every message has a worst-case size. Run on a schema's
/// frozen units once their default bounds are filled in
/// ([`apply_default_bounds`]).
///
/// The one way past it is giving up bounded size, per protocol: a position
/// may go without a maximum when every protocol that reaches it is marked
/// `@unverified`, and each of those then gives up `bounded_size`, frozen
/// beside what else it gives up, for its consumers to accept. A position
/// no protocol reaches is a type another package can use, and has to be
/// bounded.
///
/// A type another schema declares is checked there, under its own
/// package's settings, and may itself hold a value without a maximum that
/// only its own marked protocols reach. `imported` says whether a name
/// this schema uses is such a type ([`unbounded_declarations`] of the
/// schema declaring it); naming one is a position without a maximum here,
/// held to the same rule.
pub fn check_bounded(units: &mut [FrozenUnit], imported: &dyn Fn(&str) -> bool) -> Vec<Diagnostic> {
    check_bounded_in(units, &|name| if imported(name) { Foreign::Unbounded } else { Foreign::Bounded }).errors
}

/// What [`check_bounded_in`] found.
pub struct Bounded {
    /// Each value without a maximum no marker covers, naming the path to it.
    pub errors: Vec<Diagnostic>,
    /// A marker below the protocol that covers nothing.
    pub warnings: Vec<Diagnostic>,
    /// Strict mode: a `bounded_size` acknowledgement wider than the innermost
    /// scope its cause allows (`unverified::strict-scope`).
    pub strict: Vec<Diagnostic>,
    /// Where strict isn't in force, the same finding as advice
    /// (`unverified::narrower-placement`): it never fails a build.
    pub hints: Vec<Diagnostic>,
    /// The chains to each cause of `bounded_size`, where they were asked for
    /// ([`check_bounded_chained`]); empty otherwise. Never frozen.
    pub chains: ChainsOutcome,
}

/// [`check_bounded`], with what another schema's types hold said as
/// [`Foreign`]: one a schema of this package acknowledged is covered by that.
///
/// A marker covers what's reached through the element it sits on: the
/// protocol's, everything it reaches; a function's, an argument's or a
/// field's, its own type and what that reaches; a type's, the type wherever
/// the package uses it (`coverage`). A cause no marker covers is an error
/// that names the path from the protocol, and a marker never takes one out of
/// the set. Each protocol that gives up bounded size is frozen as such, with
/// where each cause was acknowledged
/// ([`unverified::SCOPES_KEY`]).
pub fn check_bounded_in(units: &mut [FrozenUnit], foreign: &dyn Fn(&str) -> Foreign) -> Bounded {
    check_bounded_with(units, foreign, &Strict::default())
}

/// [`check_bounded_in`], with where strict mode is in force
/// (`annotations.unverified.strict`, [`Strict::of`]): there a `bounded_size`
/// marker has to sit at the innermost scope the catalog allows on the path to
/// its cause, and one that doesn't is `unverified::strict-scope`. Where it
/// isn't, the same marker only draws the hint `unverified::narrower-placement`.
pub fn check_bounded_with(units: &mut [FrozenUnit], foreign: &dyn Fn(&str) -> Foreign, strict: &Strict) -> Bounded {
    let outcome = coverage::analyze(units, foreign, strict);
    freeze_bounded(units, outcome, ChainsOutcome::default())
}

/// [`check_bounded_with`], and the chain to each cause of `bounded_size`
/// ([`Bounded::chains`], core#314): of each protocol that gives it up, and of
/// each declaration that holds a value without a maximum, for a schema that
/// uses it. `tails` says what the chain behind a name another schema declares
/// continues with ([`Tails`]); a name it can't say anything of is a part of the
/// chain the build can't see, which counts as given up.
///
/// The judgement is [`check_bounded_with`]'s, whatever the chains are:
/// they're found beside it, kept in memory and never frozen.
pub fn check_bounded_chained(
    units: &mut [FrozenUnit],
    foreign: &dyn Fn(&str) -> Foreign,
    tails: &dyn Fn(&str) -> Tails,
    strict: &Strict,
) -> Bounded {
    check_bounded_chained_in(units, foreign, tails, strict, "")
}

/// [`check_bounded_chained`], with the name of the package being built: an
/// error for a value without a maximum shows the chains behind it, and says
/// in which package a marker acknowledges it (`own`).
pub fn check_bounded_chained_in(
    units: &mut [FrozenUnit],
    foreign: &dyn Fn(&str) -> Foreign,
    tails: &dyn Fn(&str) -> Tails,
    strict: &Strict,
    own: &str,
) -> Bounded {
    let (outcome, chains) = coverage::analyze_with_chains(units, foreign, tails, strict, own);
    freeze_bounded(units, outcome, chains)
}

fn freeze_bounded(units: &mut [FrozenUnit], outcome: coverage::Outcome, chains: ChainsOutcome) -> Bounded {
    use crate::schema::ir::frozen::unit::Guarantee;
    use crate::schema::ir::unverified;

    // Each protocol giving up bounded size says so, beside the rest.
    for unit in units.iter_mut() {
        let FrozenUnit::Protocol(unit_items::Protocol { name, parameters, .. }) = unit else { continue };
        let Some(given) = outcome.protocols.get(name.as_str()) else { continue };
        match parameters.iter_mut().find_map(|p| match p {
            FrozenUnit::Unverified(set) => Some(set),
            _ => None,
        }) {
            Some(set) if !set.contains(&Guarantee::BoundedSize) => set.push(Guarantee::BoundedSize),
            Some(_) => {}
            None => parameters.push(FrozenUnit::Unverified(vec![Guarantee::BoundedSize])),
        }
        unverified::acknowledge(parameters, given.acknowledgements.iter().cloned());
    }
    Bounded { errors: outcome.errors, warnings: outcome.warnings, strict: outcome.strict, hints: outcome.hints, chains }
}

/// The first string or dynamic array in `ty` without a maximum, as it's
/// written, or the first name of another schema's type that holds one
/// (`foreign`). A local named type is its own declaration's position,
/// checked there.
fn first_unbounded<'a>(ty: &'a TypeRef, foreign: &dyn Fn(&str) -> bool) -> Option<&'a TypeRef> {
    match ty {
        TypeRef::Primitive(PrimitiveType::String) => Some(ty),
        TypeRef::Array { length: None, max: None, .. } => Some(ty),
        TypeRef::Array { element, .. } => first_unbounded(element, foreign),
        TypeRef::Union(members) => members.iter().find_map(|m| first_unbounded(m, foreign)),
        TypeRef::Named(name) if foreign(name) => Some(ty),
        _ => None,
    }
}

/// Every name this schema declares itself.
fn local_names(units: &[FrozenUnit]) -> HashSet<&str> {
    units
        .iter()
        .filter_map(|u| match u {
            FrozenUnit::Struct(unit_items::Struct { name, .. })
            | FrozenUnit::Enum(unit_items::Enum { name, .. })
            | FrozenUnit::Error(unit_items::Error { name, imported_from: None, .. })
            | FrozenUnit::TypeAlias(unit_items::TypeAlias { name, .. })
            | FrozenUnit::Protocol(unit_items::Protocol { name, .. })
            | FrozenUnit::Constant(unit_items::Constant { name, .. }) => Some(name.as_str()),
            _ => None,
        })
        .collect()
}

/// The errors another schema declares among `throws`: the name of each, and
/// its path, which is what the schema they come from is asked by. The name on
/// its own needn't be in scope here (`! common::Failed`, or an alias).
fn imported_errors<'a>(units: &'a [FrozenUnit], throws: &[u16]) -> Vec<(&'a str, TypeRef)> {
    units
        .iter()
        .filter_map(|u| match u {
            FrozenUnit::Error(unit_items::Error { name, ordinal, imported_from: Some(from), .. }) if throws.contains(ordinal) => {
                Some((name.as_str(), TypeRef::Named(format!("{from}::{name}"))))
            }
            _ => None,
        })
        .collect()
}

/// The types a schema declares that hold a value without a maximum, for a
/// schema that uses them ([`check_bounded`]'s `imported`): one with a
/// string or dynamic array without a maximum, a struct that can contain
/// itself without a depth limit, one naming such a type from another
/// schema (`imported`), and one reaching any of these through its own
/// fields and aliases. Run on the units [`check_bounded`] passed: what's
/// left is what only marked protocols reach.
pub fn unbounded_declarations(units: &[FrozenUnit], imported: &dyn Fn(&str) -> bool) -> HashSet<String> {
    let recursive = self_containing_structs(units);
    let local = local_names(units);
    let foreign = |name: &str| !local.contains(name) && imported(name);

    let mut types: HashMap<&str, Vec<&TypeRef>> = HashMap::new();
    for unit in units {
        match unit {
            FrozenUnit::Struct(unit_items::Struct { name, fields, .. }) | FrozenUnit::Error(unit_items::Error { name, fields, imported_from: None, .. }) => {
                let fields = fields.iter().filter_map(|f| match f {
                    FrozenUnit::Field(unit_items::Field { ty, .. }) => Some(ty),
                    _ => None,
                });
                types.insert(name.as_str(), fields.collect());
            }
            FrozenUnit::TypeAlias(unit_items::TypeAlias { name, target, .. }) => {
                types.insert(name.as_str(), vec![target]);
            }
            _ => {}
        }
    }
    let mut unbounded: HashSet<&str> = types
        .iter()
        .filter(|(name, tys)| {
            tys.iter().any(|ty| first_unbounded(ty, &foreign).is_some())
                || recursive.contains(**name)
                    && !units.iter().any(|u| matches!(u, FrozenUnit::Struct(unit_items::Struct { name: n, parameters, .. }) if n == *name && has_max_depth(parameters)))
        })
        .map(|(name, _)| *name)
        .collect();
    // Whatever reaches one of them, through local names.
    loop {
        let before = unbounded.len();
        for (name, tys) in &types {
            if unbounded.contains(name) {
                continue;
            }
            let mut names = HashSet::new();
            for ty in tys {
                named(ty, &HashMap::new(), &mut names, 0);
            }
            if names.iter().any(|n| unbounded.contains(n)) {
                unbounded.insert(name);
            }
        }
        if unbounded.len() == before {
            break;
        }
    }
    unbounded.into_iter().map(str::to_string).collect()
}
