//! Which `@unverified` markers cover which unbounded values (core#222).
//!
//! A value without a maximum is a *cause* of giving up `bounded_size`, found
//! by walking what a protocol reaches: its functions, their arguments and
//! return, and through the named types, their fields. A marker
//! acknowledges the causes reached *through the element it sits on*:
//!
//! - **the protocol** covers everything its functions reach (the form that
//!   always existed);
//! - **a function** its arguments, return and thrown errors, and what they
//!   reach;
//! - **an argument** or **a field** its own type, and what that reaches;
//! - **a struct, an error or a type alias** the type itself, wherever it's
//!   used in this package: whichever way it's reached, the walk passes
//!   through it.
//!
//! A marker never subtracts from the computed set. Every path from a protocol
//! to a cause is judged on its own: one that passes through no marker leaves
//! the cause uncovered, and the build refuses it, naming the path. Of the
//! markers a path passes through, the innermost is the one it is credited to
//! (and what is frozen, [`Acknowledgement`]).
//!
//! Which scopes a marker may sit at is the catalog's: a marker covers
//! `bounded_size` only where `Guarantee::entry().scopes` allows that scope,
//! which is checked by the validator.
//!
//! Chains across packages are not here: a type another package declares is a
//! cause in this one, and its own package's marker satisfies only that package.
//! A type another *schema of this package* declares is [`Foreign::Acknowledged`]
//! where its marker covers all it holds.

mod chains;

use std::collections::{HashMap, HashSet};

use comline_catalog::Scope;

use super::{
    first_unbounded, has_max_depth, imported_errors, local_names, named, self_containing_structs,
};
use super::{UNBOUNDED, UNBOUNDED_DEPTH};
use crate::diagnostics::{Diagnostic, DiagnosticCode};
use crate::schema::ir::compiler::strict::{Strict, STRICT_SCOPE};
use crate::schema::ir::frozen::types::TypeRef;
use crate::schema::ir::frozen::unit_items;
use crate::schema::ir::frozen::unit::{ConfigValue, FrozenUnit, Guarantee};
use crate::schema::ir::unverified::chain::{text, Chain, Chains, Tails};
use crate::schema::ir::unverified::{self, Acknowledgement};
use crate::settings::keys::DeclPath;

const NOTHING_GIVEN_UP: DiagnosticCode = DiagnosticCode::warning("unverified::nothing-given-up");
/// Advice, never a failure: an outer marker that could sit narrower. Strict
/// mode makes the same finding an error ([`STRICT_SCOPE`]).
const NARROWER_PLACEMENT: DiagnosticCode = DiagnosticCode::hint("unverified::narrower-placement");

/// What a schema says of a name it uses that another schema declares.
pub enum Foreign {
    /// Not another schema's type, or bounded where it's declared.
    Bounded,
    /// It holds a value without a maximum, which only a marker at the use (or
    /// above it) can acknowledge.
    Unbounded,
    /// It holds one, and a schema of this package acknowledged all it holds
    /// with markers on the type and what's under it: these, at their paths.
    Acknowledged(Vec<Acknowledgement>),
}

/// What gives up `bounded_size` for one protocol, once judged.
#[derive(Debug, Default)]
pub struct Given {
    /// Where its causes were acknowledged, by the innermost marker on each
    /// path. Empty if some cause was covered only by a protocol marker that
    /// doesn't list `bounded_size`: the validator says that is missing.
    pub acknowledgements: Vec<Acknowledgement>,
}

/// The outcome of [`analyze`].
#[derive(Debug, Default)]
pub struct Outcome {
    pub errors: Vec<Diagnostic>,
    pub warnings: Vec<Diagnostic>,
    /// Strict mode's: a marker wider than the innermost scope its cause allows
    /// (`unverified::strict-scope`).
    pub strict: Vec<Diagnostic>,
    /// A marker where strict isn't in force that could sit narrower
    /// (`unverified::narrower-placement`).
    pub hints: Vec<Diagnostic>,
    /// The protocols that give up bounded size: every one with a cause some
    /// marker covers.
    pub protocols: HashMap<String, Given>,
}

/// The chains [`analyze_with_chains`] found, in what a schema's package saw:
/// "this package" is [`PackageRef::own`](crate::schema::ir::unverified::chain::PackageRef::own).
#[derive(Debug, Default)]
pub struct ChainsOutcome {
    /// Each protocol that gives up `bounded_size`: the chain to each cause.
    pub protocols: HashMap<String, Chains>,
    /// Each declaration that holds a value without a maximum: each path from
    /// it to a cause, with the markers of this package that acknowledge it
    /// (its own, and those of the protocols that reach it).
    pub declarations: HashMap<String, Chains>,
}

/// A marker that covers `bounded_size` where it sits.
struct Mark {
    scope: Scope,
    path: String,
    reason: String,
    span: Option<(usize, usize)>,
    /// What it reads as in a diagnostic: `argument `data` of `P.f``.
    label: String,
    /// Whether strict mode is in force at its site.
    strict: bool,
}

/// Somewhere a marker covering `bounded_size` may sit, by the catalog's
/// scopes: the elements a path passes through, which the innermost of is where
/// strict mode wants the marker.
struct Slot {
    /// `argument `data` of `P.f``.
    label: String,
    /// The marker on it that covers `bounded_size`, if there is one.
    mark: Option<usize>,
}

/// Stands in a cover for a protocol marker that doesn't list `bounded_size`:
/// it covers, as such a marker always did, and the validator reports it.
const LEGACY: usize = usize::MAX;

/// Why a position has no maximum.
enum Cause {
    Value(String),
    Foreign(String),
    Depth,
}

/// One position that may be without a maximum: an argument, a return, an error
/// a function throws, a field, an alias's target, a struct's depth.
struct Elem {
    at: String,
    /// What it reads as in a path.
    segment: String,
    /// How a marker would be written for it.
    marker_on: String,
    mark: Option<usize>,
    /// Where a marker for it sits, if the catalog gives its scope
    /// `bounded_size` (an argument, a field).
    slot: Option<usize>,
    cause: Option<Cause>,
    /// The names it refers to.
    names: Vec<String>,
    span: Option<(usize, usize)>,
    /// The declaration a chain passes through at this position: the type, and
    /// the field it leaves through (core#314). None for a function's argument,
    /// return or error, which a chain starts at.
    hop: Option<(String, Option<String>)>,
    /// Where a protocol reaches the position from, for a function's argument,
    /// return or error: what [`Self::segment`] says.
    entry: Option<String>,
}

struct Decl {
    mark: Option<usize>,
    /// Where a type marker sits.
    slot: Option<usize>,
    elems: Vec<usize>,
}

struct Func {
    mark: Option<usize>,
    slot: Option<usize>,
    elems: Vec<usize>,
}

struct Protocol {
    name: String,
    mark: Option<usize>,
    slot: Option<usize>,
    /// Whether strict mode is in force on it.
    strict: bool,
    /// Marked, but not for `bounded_size`.
    legacy: bool,
    functions: Vec<Func>,
}

#[derive(Default)]
struct Model {
    strict: Strict,
    marks: Vec<Mark>,
    slots: Vec<Slot>,
    elems: Vec<Elem>,
    decls: Vec<Decl>,
    index: HashMap<String, usize>,
    protocols: Vec<Protocol>,
    /// Elements by the declaration they belong to.
    owner: HashMap<usize, usize>,
    /// The schema's namespace, which its chains' hops name.
    namespace: String,
}

/// The marker's reason if it covers `bounded_size` at `scope`: a plain
/// reason, or the keyed form's entry for it, and only where the catalog
/// gives the guarantee that scope.
fn covers(parameters: &[FrozenUnit], scope: Scope) -> Option<String> {
    if !Guarantee::BoundedSize.entry().allows_scope(scope) {
        return None;
    }
    match unverified::marker(parameters)? {
        ConfigValue::Str(reason) => Some(reason.clone()),
        ConfigValue::Dict(entries) => entries.iter().find_map(|(key, value)| match value {
            ConfigValue::Str(reason) if key == Guarantee::BoundedSize.name() => {
                Some(reason.clone())
            }
            _ => None,
        }),
        _ => None,
    }
}

impl Model {
    /// The marker among `parameters`, at `scope` and held to strict as the
    /// `decl` site says, if it covers `bounded_size` there.
    fn mark(
        &mut self,
        parameters: &[FrozenUnit],
        scope: Scope,
        decl: DeclPath,
        path: String,
        label: &str,
        span: Option<(usize, usize)>,
    ) -> Option<usize> {
        let reason = covers(parameters, scope)?;
        let strict = self.strict.at(parameters, decl);
        self.marks.push(Mark {
            scope,
            path,
            reason,
            span,
            label: label.to_string(),
            strict,
        });
        Some(self.marks.len() - 1)
    }

    /// The place for a marker at `scope`, where the catalog allows `bounded_size`
    /// there, holding `mark`.
    fn slot(&mut self, scope: Scope, label: &str, mark: Option<usize>) -> Option<usize> {
        if !Guarantee::BoundedSize.entry().allows_scope(scope) {
            return None;
        }
        self.slots.push(Slot {
            label: label.to_string(),
            mark,
        });
        Some(self.slots.len() - 1)
    }

    #[allow(clippy::too_many_arguments)]
    fn elem(
        &mut self,
        is_foreign: &dyn Fn(&str) -> bool,
        at: String,
        segment: String,
        marker_on: String,
        mark: Option<usize>,
        ty: &TypeRef,
        span: Option<(usize, usize)>,
    ) -> usize {
        let cause = first_unbounded(ty, is_foreign).map(|unbounded| match unbounded {
            TypeRef::Named(name) => Cause::Foreign(name.clone()),
            other => Cause::Value(other.to_string()),
        });
        let mut names = HashSet::new();
        named(ty, &HashMap::new(), &mut names, 0);
        let mut names: Vec<String> = names.into_iter().map(str::to_string).collect();
        names.sort();
        self.elems.push(Elem {
            at,
            segment,
            marker_on,
            mark,
            slot: None,
            cause,
            names,
            span,
            hop: None,
            entry: None,
        });
        self.elems.len() - 1
    }

    fn build(units: &[FrozenUnit], foreign: &dyn Fn(&str) -> Foreign, strict: &Strict) -> Model {
        let mut model = Model { strict: strict.clone(), ..Model::default() };
        model.namespace = units
            .iter()
            .find_map(|unit| match unit {
                FrozenUnit::Namespace(namespace) => Some(namespace.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let recursive = self_containing_structs(units);
        let local = local_names(units);
        let is_foreign =
            |name: &str| !local.contains(name) && !matches!(foreign(name), Foreign::Bounded);

        // Declarations first, in order, so an index exists for every name.
        for unit in units {
            let name = match unit {
                FrozenUnit::Struct(unit_items::Struct { name, .. })
                | FrozenUnit::Error(unit_items::Error {
                    name,
                    imported_from: None,
                    ..
                })
                | FrozenUnit::TypeAlias(unit_items::TypeAlias { name, .. }) => name,
                _ => continue,
            };
            model.index.insert(name.clone(), model.decls.len());
            model.decls.push(Decl {
                mark: None,
                slot: None,
                elems: vec![],
            });
        }

        for unit in units {
            match unit {
                FrozenUnit::Struct(unit_items::Struct {
                    name,
                    fields,
                    parameters,
                    span,
                    ..
                }) => {
                    let decl = model.index[name];
                    let label = format!("struct `{name}`");
                    let mark = model.mark(parameters, Scope::Type, DeclPath::Struct, name.clone(), &label, Some(*span));
                    model.decls[decl].mark = mark;
                    model.decls[decl].slot = model.slot(Scope::Type, &label, mark);
                    model.fields(&is_foreign, decl, "struct", name, fields);
                    if recursive.contains(name.as_str()) && !has_max_depth(parameters) {
                        let at = format!("struct `{name}`");
                        let id = model.elems.len();
                        model.elems.push(Elem {
                            at,
                            segment: name.clone(),
                            marker_on: format!("struct `{name}`"),
                            mark: None,
                            slot: None,
                            cause: Some(Cause::Depth),
                            names: vec![],
                            span: Some(*span),
                            hop: Some((name.clone(), None)),
                            entry: None,
                        });
                        model.decls[decl].elems.push(id);
                        model.owner.insert(id, decl);
                    }
                }
                FrozenUnit::Error(unit_items::Error {
                    name,
                    fields,
                    parameters,
                    span,
                    imported_from: None,
                    ..
                }) => {
                    let decl = model.index[name];
                    let label = format!("error `{name}`");
                    let mark = model.mark(parameters, Scope::Type, DeclPath::Error, name.clone(), &label, *span);
                    model.decls[decl].mark = mark;
                    model.decls[decl].slot = model.slot(Scope::Type, &label, mark);
                    model.fields(&is_foreign, decl, "error", name, fields);
                }
                FrozenUnit::TypeAlias(unit_items::TypeAlias {
                    name,
                    target,
                    parameters,
                    span,
                    ..
                }) => {
                    let decl = model.index[name];
                    let label = format!("type `{name}`");
                    let mark = model.mark(parameters, Scope::Type, DeclPath::Struct, name.clone(), &label, Some(*span));
                    model.decls[decl].mark = mark;
                    model.decls[decl].slot = model.slot(Scope::Type, &label, mark);
                    let id = model.elem(
                        &is_foreign,
                        format!("type `{name}`"),
                        name.clone(),
                        format!("type `{name}`"),
                        None,
                        target,
                        Some(*span),
                    );
                    model.elems[id].hop = Some((name.clone(), None));
                    model.decls[decl].elems.push(id);
                    model.owner.insert(id, decl);
                }
                FrozenUnit::Protocol(unit_items::Protocol {
                    name,
                    functions,
                    parameters,
                    span: protocol_span,
                    ..
                }) => {
                    let label = format!("protocol `{name}`");
                    let mark = model.mark(parameters, Scope::Protocol, DeclPath::Protocol, name.clone(), &label, Some(*protocol_span));
                    let slot = model.slot(Scope::Protocol, &label, mark);
                    let legacy = mark.is_none() && unverified::marker(parameters).is_some();
                    let strict = model.strict.at(parameters, DeclPath::Protocol);
                    let mut protocol = Protocol {
                        name: name.clone(),
                        mark,
                        slot,
                        strict,
                        legacy,
                        functions: vec![],
                    };
                    for function in functions {
                        let FrozenUnit::Function(unit_items::Function {
                            name: f,
                            parameters,
                            arguments,
                            _return,
                            throws,
                            span,
                            ..
                        }) = function
                        else {
                            continue;
                        };
                        let path = format!("{name}.{f}");
                        let label = format!("function `{path}`");
                        let mark = model.mark(
                            parameters,
                            Scope::Function,
                            DeclPath::ProtocolFunction,
                            path.clone(),
                            &label,
                            Some(*span),
                        );
                        let slot = model.slot(Scope::Function, &label, mark);
                        let mut elems = vec![];
                        for argument in arguments {
                            let segment = format!("{path}({})", argument.name);
                            let label = format!("argument `{}` of `{path}`", argument.name);
                            let mark = model.mark(
                                &argument.parameters,
                                Scope::Argument,
                                DeclPath::ProtocolFunction,
                                segment.clone(),
                                &label,
                                Some(argument.span),
                            );
                            let slot = model.slot(Scope::Argument, &label, mark);
                            let id = model.elem(
                                &is_foreign,
                                format!(
                                    "protocol `{name}`, function `{f}`, argument `{}`",
                                    argument.name
                                ),
                                segment,
                                format!("argument `{}` of `{path}`", argument.name),
                                mark,
                                &argument.ty,
                                Some(argument.span),
                            );
                            model.elems[id].slot = slot;
                            elems.push(id);
                        }
                        if let Some(ret) = _return {
                            elems.push(model.elem(
                                &is_foreign,
                                format!("protocol `{name}`, function `{f}`'s return"),
                                format!("{path} return"),
                                format!("function `{path}`"),
                                None,
                                ret,
                                Some(*span),
                            ));
                        }
                        // An error another schema declares travels in the
                        // reply like a return.
                        for error in imported_errors(units, throws) {
                            let ty = TypeRef::Named(error.to_string());
                            elems.push(model.elem(
                                &is_foreign,
                                format!("protocol `{name}`, function `{f}`, error `{error}`"),
                                format!("{path} throws {error}"),
                                format!("function `{path}`"),
                                None,
                                &ty,
                                Some(*span),
                            ));
                        }
                        for &id in &elems {
                            model.elems[id].entry = Some(model.elems[id].segment.clone());
                        }
                        protocol.functions.push(Func { mark, slot, elems });
                    }
                    model.protocols.push(protocol);
                }
                _ => {}
            }
        }
        model
    }

    fn fields(
        &mut self,
        is_foreign: &dyn Fn(&str) -> bool,
        decl: usize,
        kind: &str,
        name: &str,
        fields: &[FrozenUnit],
    ) {
        for field in fields {
            let FrozenUnit::Field(unit_items::Field {
                name: f,
                ty,
                parameters,
                span,
                ..
            }) = field
            else {
                continue;
            };
            let path = format!("{name}.{f}");
            let label = format!("field `{f}` of `{name}`");
            let decl_path = if kind == "error" { DeclPath::ErrorField } else { DeclPath::StructField };
            let mark = self.mark(parameters, Scope::Field, decl_path, path.clone(), &label, Some(*span));
            let slot = self.slot(Scope::Field, &label, mark);
            let id = self.elem(
                is_foreign,
                format!("{kind} `{name}`, field `{f}`"),
                path,
                format!("field `{f}` of `{name}`"),
                mark,
                ty,
                Some(*span),
            );
            self.elems[id].slot = slot;
            self.elems[id].hop = Some((name.to_string(), Some(f.clone())));
            self.decls[decl].elems.push(id);
            self.owner.insert(id, decl);
        }
    }
}

/// One cause reached, by one path.
struct Found {
    elem: usize,
    path: String,
    /// The markers the path passes through, outermost first.
    cover: Vec<usize>,
    /// The innermost place on the path a marker covering `bounded_size` could
    /// sit, whether or not one does: the narrowest scope that covers the cause
    /// itself.
    innermost: Option<usize>,
}

struct Walk<'m> {
    model: &'m Model,
    visited: HashSet<(usize, Vec<usize>)>,
    /// The declarations the walk is inside of, so that one it comes back to
    /// isn't walked again (core#321).
    on_path: Vec<usize>,
    found: Vec<Found>,
}

impl<'m> Walk<'m> {
    fn new(model: &'m Model) -> Self {
        Walk {
            model,
            visited: HashSet::new(),
            on_path: vec![],
            found: vec![],
        }
    }

    fn decl(&mut self, decl: usize, path: &mut Vec<String>, cover: &[usize], innermost: Option<usize>) {
        // A declaration that reaches itself is walked once. Coming back to
        // it is the same positions again, whatever the markers on the way
        // round: `visited` can't say so, since each lap adds the cycle's
        // markers to the cover and no two laps would match (core#321).
        if self.on_path.contains(&decl) {
            return;
        }
        let mut cover = cover.to_vec();
        cover.extend(self.model.decls[decl].mark);
        if !self.visited.insert((decl, cover.clone())) {
            return;
        }
        let innermost = self.model.decls[decl].slot.or(innermost);
        let elems = self.model.decls[decl].elems.clone();
        self.on_path.push(decl);
        for elem in elems {
            self.elem(elem, path, &cover, innermost);
        }
        self.on_path.pop();
    }

    fn elem(&mut self, elem: usize, path: &mut Vec<String>, cover: &[usize], innermost: Option<usize>) {
        let model: &'m Model = self.model;
        let e = &model.elems[elem];
        let mut cover = cover.to_vec();
        cover.extend(e.mark);
        let innermost = e.slot.or(innermost);
        path.push(e.segment.clone());
        if e.cause.is_some() {
            self.found.push(Found {
                elem,
                path: path.join(" -> "),
                cover: cover.clone(),
                innermost,
            });
        }
        for name in &e.names {
            if let Some(&decl) = model.index.get(name) {
                self.decl(decl, path, &cover, innermost);
            }
        }
        path.pop();
    }

    fn protocol(&mut self, protocol: &Protocol) {
        let mut cover: Vec<usize> = vec![];
        if protocol.legacy {
            cover.push(LEGACY);
        }
        cover.extend(protocol.mark);
        for function in &protocol.functions {
            let mut cover = cover.clone();
            cover.extend(function.mark);
            let innermost = function.slot.or(protocol.slot);
            for &elem in &function.elems {
                self.elem(elem, &mut vec![], &cover, innermost);
            }
        }
    }
}

/// How a cause is covered.
enum Class {
    Uncovered,
    /// Only by a protocol marker that doesn't list `bounded_size`.
    Legacy,
    /// By the innermost of the markers on its path, or by what the schema it
    /// comes from acknowledged.
    Covered(Vec<Acknowledgement>),
}

fn acknowledgement(mark: &Mark) -> Acknowledgement {
    Acknowledgement {
        guarantee: Guarantee::BoundedSize,
        scope: mark.scope,
        path: mark.path.clone(),
        reason: mark.reason.clone(),
    }
}

fn classify(model: &Model, found: &Found, foreign: &dyn Fn(&str) -> Foreign) -> Class {
    if let Some(Cause::Foreign(name)) = &model.elems[found.elem].cause {
        if let Foreign::Acknowledged(acks) = foreign(name) {
            return Class::Covered(acks);
        }
    }
    match found.cover.last() {
        None => Class::Uncovered,
        Some(&LEGACY) => Class::Legacy,
        Some(&mark) => Class::Covered(vec![acknowledgement(&model.marks[mark])]),
    }
}

/// The marker a cause is credited to, where that is a marker on its path
/// rather than what another schema acknowledged, or a protocol marker that
/// doesn't list `bounded_size`: the innermost of the markers it passes through.
fn credited(model: &Model, found: &Found, foreign: &dyn Fn(&str) -> Foreign) -> Option<usize> {
    if let Some(Cause::Foreign(name)) = &model.elems[found.elem].cause {
        if let Foreign::Acknowledged(_) = foreign(name) {
            return None;
        }
    }
    found.cover.last().copied().filter(|&mark| mark != LEGACY)
}

/// The causes some marker covers from further out than the narrowest place
/// one could sit: by marker, the places it could move to (each once) with the
/// path to the cause there.
#[derive(Default)]
struct Wide(std::collections::BTreeMap<usize, Vec<(usize, String)>>);

impl Wide {
    fn note(&mut self, model: &Model, found: &Found, foreign: &dyn Fn(&str) -> Foreign) {
        let (Some(mark), Some(slot)) = (credited(model, found, foreign), found.innermost) else { return };
        if model.slots[slot].mark == Some(mark) {
            return;
        }
        let moves = self.0.entry(mark).or_default();
        if !moves.iter().any(|(s, _)| *s == slot) {
            moves.push((slot, found.path.clone()));
        }
    }
}

fn push_unique(acks: &mut Vec<Acknowledgement>, more: Vec<Acknowledgement>) {
    for ack in more {
        if !acks.contains(&ack) {
            acks.push(ack);
        }
    }
}

/// Judge every unbounded position of `units`: which protocols give up
/// bounded size and where it's acknowledged, what no marker covers (errors),
/// and the markers that cover nothing (warnings). `foreign` says what another
/// schema's types hold.
pub fn analyze(units: &[FrozenUnit], foreign: &dyn Fn(&str) -> Foreign, strict: &Strict) -> Outcome {
    judge(&Model::build(units, foreign, strict), foreign, None, "")
}

/// [`analyze`], and the chains to each cause (core#314): of each protocol,
/// and of each declaration, for a schema that uses it. `tails` says what the
/// chain behind another schema's declaration is. The judgement is the same as
/// [`analyze`]'s: chains are found beside it and change nothing in it.
/// `own` is the name of the package being built, which the errors' notes call
/// it by: the chains of a build's own schemas don't name it, and an error says
/// which package a marker has to be in.
pub fn analyze_with_chains(
    units: &[FrozenUnit],
    foreign: &dyn Fn(&str) -> Foreign,
    tails: &dyn Fn(&str) -> Tails,
    strict: &Strict,
    own: &str,
) -> (Outcome, ChainsOutcome) {
    let model = Model::build(units, foreign, strict);
    let chains = chains::compute(&model, tails);
    (judge(&model, foreign, Some(&chains), own), chains)
}

/// Whether `chain` passes through `elem`: through the declaration it is a hop
/// of, or, for an argument, a return or an error, from where the protocol
/// reaches it.
fn passes(model: &Model, elem: &Elem, chain: &Chain) -> bool {
    match &elem.hop {
        Some((ty, member)) => chain.hops.iter().any(|hop| {
            hop.package.is_own() && hop.namespace == model.namespace && hop.ty == *ty && hop.member == *member
        }),
        None => chain.entries.iter().any(|entry| *entry == elem.segment),
    }
}

/// `` `b` ``, `` `b` and `a` ``, `` `b`, `a` and `x` ``.
fn names_of(names: &[String]) -> String {
    let quoted: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    match quoted.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

fn judge(model: &Model, foreign: &dyn Fn(&str) -> Foreign, chains: Option<&ChainsOutcome>, own: &str) -> Outcome {
    let mut outcome = Outcome::default();
    let mut touched: HashSet<usize> = HashSet::new();
    let mut wide = Wide::default();

    // Per position: the protocols that reach it by a path no marker covers
    // (with that path), and whether any protocol reaches it at all.
    let mut uncovered: HashMap<usize, Vec<(String, String)>> = HashMap::new();
    let mut reached: HashSet<usize> = HashSet::new();

    for protocol in &model.protocols {
        let mut walk = Walk::new(&model);
        walk.protocol(protocol);
        let mut acks: Vec<Acknowledgement> = vec![];
        let (mut gives_up, mut legacy) = (false, false);
        for found in &walk.found {
            reached.insert(found.elem);
            touched.extend(found.cover.iter().copied().filter(|m| *m != LEGACY));
            wide.note(&model, found, foreign);
            match classify(&model, found, foreign) {
                Class::Uncovered => {
                    let at = uncovered.entry(found.elem).or_default();
                    if !at.iter().any(|(p, _)| *p == protocol.name) {
                        at.push((protocol.name.clone(), found.path.clone()));
                    }
                }
                Class::Legacy => {
                    gives_up = true;
                    legacy = true;
                }
                Class::Covered(more) => {
                    gives_up = true;
                    push_unique(&mut acks, more);
                }
            }
        }
        if gives_up {
            let acknowledgements = if legacy { vec![] } else { acks };
            outcome
                .protocols
                .insert(protocol.name.clone(), Given { acknowledgements });
        }
    }

    // A declaration no protocol reaches is a type another package can use:
    // what it holds has to be bounded, unless a marker on it or what's under
    // it acknowledges it where it is.
    let mut unreached: HashMap<usize, String> = HashMap::new();
    for decl in 0..model.decls.len() {
        let mut walk = Walk::new(&model);
        walk.decl(decl, &mut vec![], &[], None);
        for found in &walk.found {
            touched.extend(found.cover.iter().copied());
            let own = model.owner.get(&found.elem) == Some(&decl);
            if own {
                wide.note(&model, found, foreign);
            }
            if own
                && !reached.contains(&found.elem)
                && matches!(classify(&model, found, foreign), Class::Uncovered)
            {
                unreached
                    .entry(found.elem)
                    .or_insert_with(|| found.path.clone());
            }
        }
    }

    // Report in source order.
    for (id, elem) in model.elems.iter().enumerate() {
        let Some(cause) = &elem.cause else { continue };
        let by = uncovered.get(&id);
        let alone = unreached.get(&id);
        if by.is_none() && alone.is_none() {
            continue;
        }
        let path = by
            .and_then(|by| by.first())
            .map(|(_, path)| path.clone())
            .or_else(|| alone.cloned())
            .unwrap_or_default();
        let protocols: Vec<String> = by
            .into_iter()
            .flatten()
            .map(|(p, _)| format!("`{p}`"))
            .collect();
        // The chains through this position, of the first protocol that reaches
        // it by a path no marker covers (core#314).
        let first_protocol = by.and_then(|by| by.first()).map(|(protocol, _)| protocol.as_str());
        // Only the path the judgement refused: where the protocol reaches it
        // from. Chains that differ by their entries alone are one chain, with
        // the markers of every entry's path on it; of those, only this
        // entry's matters here, and none of the markers on it is on this path.
        let entry: Option<String> = by
            .and_then(|by| by.first())
            .and_then(|(_, path)| path.split(" -> ").next())
            .map(str::to_string);
        let through_chains: Vec<Chain> = match (chains, first_protocol) {
            (Some(chains), Some(protocol)) => chains
                .protocols
                .get(protocol)
                .map(|held| {
                    held.of(Guarantee::BoundedSize)
                        .filter(|chain| passes(model, elem, chain))
                        .filter(|chain| entry.as_ref().is_none_or(|entry| chain.entries.contains(entry)))
                        .map(|chain| {
                            let mut chain = chain.clone();
                            if let (Some(entry), true) = (&entry, chain.entries.len() > 1) {
                                chain.entries = vec![entry.clone()];
                                if let Some(link) = chain.links.first_mut() {
                                    link.acknowledged_by.clear();
                                }
                            }
                            chain
                        })
                        .collect()
                })
                .unwrap_or_default(),
            _ => vec![],
        };
        let through: Vec<&Chain> = through_chains.iter().collect();
        // The package a type another schema declares is in, when it isn't
        // this one.
        let elsewhere: Option<String> = match cause {
            Cause::Foreign(_) => through.iter().find_map(|chain| {
                chain
                    .hops
                    .iter()
                    .find(|hop| !hop.package.is_own())
                    .map(|hop| text::package(chain, &hop.package, own))
            }),
            _ => None,
        };
        let (code, message, help) = match cause {
            Cause::Depth => (
                UNBOUNDED_DEPTH,
                format!("{} can contain itself, and has no depth limit", elem.at),
                "write `@max_depth = N` on it, or set `bounds.depth.max` in settings".to_string(),
            ),
            Cause::Foreign(ty) => (
                UNBOUNDED,
                format!(
                    "{}: `{ty}` holds a value without a maximum, {}",
                    elem.at,
                    match &elsewhere {
                        Some(package) => format!("in `{package}`"),
                        None => "where it's declared".to_string(),
                    }
                ),
                format!("bound it where `{ty}` is declared"),
            ),
            Cause::Value(ty) => {
                let kind = if ty == "string" || ty.starts_with("char") {
                    "string"
                } else {
                    "array"
                };
                let written = if kind == "string" {
                    "char[max N]".to_string()
                } else {
                    format!("{}[max N]", ty.trim_end_matches("[]"))
                };
                (
                    UNBOUNDED,
                    format!("{}: `{ty}` has no maximum", elem.at),
                    format!("write `{written}`, or set `bounds.{kind}.max` in settings"),
                )
            }
        };
        let message = format!("{message} (reached through `{path}`)");
        // Where it's reached, bounded size could be given up: by the
        // protocol, or only where it's given up.
        let strict_here = by.into_iter().flatten().any(|(p, _)| {
            model.protocols.iter().any(|protocol| protocol.name == *p && protocol.strict)
        });
        let help = if protocols.is_empty() {
            help
        } else if strict_here {
            // The plain form is an error under strict.
            format!("{help}; or give up bounded size with `@unverified(bounded_size = \"…\")` on {}", elem.marker_on)
        } else {
            format!(
                "{help}; or give up bounded size with `@unverified = \"…\"` on {}, or \
                 `@unverified(bounded_size = \"…\")` on {}",
                protocols.join(", "),
                elem.marker_on
            )
        };
        let help = match (&elsewhere, cause) {
            (Some(package), Cause::Foreign(ty)) => {
                let built = if own.is_empty() { "this package".to_string() } else { format!("`{own}`") };
                let upstream = text::upstream(&through, own);
                let doesnt_count = match upstream.len() {
                    0 => String::new(),
                    1 => format!(
                        " The marker in {} doesn't count here: each package on the chain acknowledges for itself",
                        names_of(&upstream)
                    ),
                    _ => format!(
                        " The markers in {} don't count here: each package on the chain acknowledges for itself",
                        names_of(&upstream)
                    ),
                };
                if protocols.is_empty() {
                    format!(
                        "bound it where `{ty}` is declared, in `{package}`, or acknowledge it in {built}: \
                         `@unverified(bounded_size = \"…\")` on {}.{doesnt_count}",
                        elem.marker_on
                    )
                } else if strict_here {
                    format!(
                        "acknowledge it in {built}: `@unverified(bounded_size = \"…\")` on {}.{doesnt_count}",
                        elem.marker_on
                    )
                } else {
                    format!(
                        "acknowledge it in {built}: `@unverified(bounded_size = \"…\")` on {}, or \
                         `@unverified = \"…\"` on {}.{doesnt_count}",
                        elem.marker_on,
                        protocols.join(", ")
                    )
                }
            }
            _ => help,
        };
        let mut error = Diagnostic::new(code, message).with_help(help).maybe_span(elem.span);
        if code.id == UNBOUNDED.id {
            if let Some(protocol) = first_protocol.filter(|_| !through.is_empty()) {
                error = error.with_notes(text::note(protocol, Guarantee::BoundedSize.name(), &through, own));
            }
        }
        outcome.errors.push(error);
    }

    // A marker wider than where its cause sits: an error under strict, a hint
    // otherwise.
    for (&id, moves) in &wide.0 {
        let mark = &model.marks[id];
        let to: Vec<String> = moves.iter().map(|(slot, _)| model.slots[*slot].label.clone()).collect();
        let reached: Vec<String> = moves.iter().map(|(slot, path)| {
            format!("{} (reached through `{path}`)", model.slots[*slot].label)
        }).collect();
        if mark.strict {
            outcome.strict.push(
                Diagnostic::new(
                    STRICT_SCOPE,
                    format!(
                        "`bounded_size` is acknowledged on {}, wider than `annotations.unverified.strict` allows: the value without a maximum is held by {}",
                        mark.label,
                        reached.join(", ")
                    ),
                )
                .with_help(format!("move it to {}: `@unverified(bounded_size = \"…\")`", to.join(", ")))
                .maybe_span(mark.span),
            );
        } else {
            outcome.hints.push(
                Diagnostic::new(
                    NARROWER_PLACEMENT,
                    format!(
                        "`bounded_size` is acknowledged on {}, and could be narrower: the value without a maximum is held by {}",
                        mark.label,
                        reached.join(", ")
                    ),
                )
                .with_help(format!(
                    "move it to {} to say where the size is given up; `annotations.unverified.strict = true` requires it",
                    to.join(", ")
                ))
                .maybe_span(mark.span),
            );
        }
    }

    // A marker below the protocol that no cause is reached through.
    for (id, mark) in model.marks.iter().enumerate() {
        if mark.scope != Scope::Protocol && !touched.contains(&id) {
            outcome.warnings.push(
                Diagnostic::new(
                    NOTHING_GIVEN_UP,
                    format!(
                        "`@unverified` on {} `{}` gives nothing up: nothing reached through it is without a maximum",
                        mark.scope.as_str(),
                        mark.path
                    ),
                )
                .with_help("remove the marker")
                .maybe_span(mark.span),
            );
        }
    }
    outcome
}

/// The declarations of `units` that hold a value without a maximum and
/// whose every such value a marker on the declaration, or under it,
/// acknowledges, each with where ([`Foreign::Acknowledged`]).
pub fn acknowledged_declarations(
    units: &[FrozenUnit],
    foreign: &dyn Fn(&str) -> Foreign,
) -> HashMap<String, Vec<Acknowledgement>> {
    let model = Model::build(units, foreign, &Strict::default());
    let mut acknowledged = HashMap::new();
    for (name, &decl) in &model.index {
        let mut walk = Walk::new(&model);
        walk.decl(decl, &mut vec![], &[], None);
        let mut acks = vec![];
        let mut all = !walk.found.is_empty();
        for found in &walk.found {
            match classify(&model, found, foreign) {
                Class::Covered(more) => push_unique(&mut acks, more),
                _ => all = false,
            }
        }
        if all {
            acknowledged.insert(name.clone(), acks);
        }
    }
    acknowledged
}
