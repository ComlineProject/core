//! What a name written in a schema names: the Rust model (core#290, core#298).
//!
//! One rule for every kind of name ([`Role`]): a type, a constant (a size, a
//! value), an error after `!`, a validator. A name in scope in a schema is one
//! of
//!
//! - a declaration of the schema itself;
//! - what a `use` of the schema brings in: its alias, else the last segment of
//!   its path (an alias replaces the name, `use package::types as t` brings in
//!   `t` and not `types`), or every name of a `{...}` or `*`;
//! - a root: `package`, `parent`, `self`, `std`, or a dependency's name.
//!
//! A whole-namespace `use` (`use package::types`) brings in only its own name,
//! `types`, and nothing in it: `types::User` reaches the item, a bare `User`
//! needs `use package::types::User`. A qualified reference resolves its first
//! segment by that rule, then walks down: after `use package::billing`,
//! `billing::api::Invoice` is the schema `billing::api`'s `Invoice`. A full
//! path from a root needs no `use` (`package::types::User`,
//! `parent::common::Error`, `self::nested::Type`, `std::http::Request`, a
//! dependency's `greeting::hello::Greeting`).
//!
//! A qualified reference freezes as its resolved path, from the package's root
//! (`api::Invoice`, `billing::api::Invoice` and an alias's `b::Invoice` all
//! freeze as `billing::api::Invoice`), so the frozen IR and its hashes are the
//! same however the file spells it. A bare name freezes as written, but for a
//! constant or a validator a `use` renamed, which freezes as its path: what
//! reads those looks for a declaration's own name.
//!
//! [`Scope`] is that rule over a schema's declarations and the project;
//! [`check_references`] reports what it refuses, every error at once:
//!
//! - [`NOT_IN_SCOPE`]: a bare name nothing brought in, or a path that starts at
//!   a name in scope and ends at nothing;
//! - [`QUALIFIER_NOT_IN_SCOPE`]: a qualified name whose first segment is
//!   neither a name in scope nor a root;
//! - [`DEFINED_TWICE`]: a name a `use` brings in that the schema also declares,
//!   or that two `use`s bring in, or the own name of an error the schema throws
//!   that is something else in it;
//! - [`AMBIGUOUS`]: a name two `*`s bring in from different places, where it
//!   is used (core#179).
//!
//! A `use` that fails to resolve (`import::unresolved`, reported by
//! [`check_imports`](super::import_resolver::check_imports)) still brings its
//! name into scope, so it never causes a second error here.
//!
//! The resolvers over the frozen IR (`compat`, the sizer, the validator's
//! lookups) read a name that is already resolved: see `schema::ir::resolve`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::diagnostics::{Diagnostic, DiagnosticCode, Fix};
use crate::package::config::dependency::DependencyConfig;
use crate::package::config::ir::context::ProjectContext;
use crate::package::stdlib;
use crate::schema::idl::annotations;
use crate::schema::idl::grammar::{
    Annotation, AnnotationCall, AnnotationValue, Declaration, Expression, Field, SizeValue, Throws,
    Type, Use, UsePath,
};
use crate::schema::ir::compiler::import_resolver::{
    dependency_of, importable_names, is_namespace, resolve_use_to_schema, ImportResolver,
};
use crate::schema::ir::context::SchemaContext;
use crate::schema::ir::frozen::types::{Literal, PrimitiveType, TypeRef};
use crate::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};
use crate::schema::ir::frozen::unit_items;
use crate::schema::ir::validation::constants::{primitive_bound, DEFAULT};
use crate::utils::text::closest;

/// A bare name that no declaration of the schema and no `use` of it brought
/// in, or a path to nothing. The codes are in the specification's compiler
/// cases (`references`).
pub const NOT_IN_SCOPE: DiagnosticCode = DiagnosticCode::error("reference::not-in-scope");

/// A qualified name whose first segment is not a name in scope, nor a root.
pub const QUALIFIER_NOT_IN_SCOPE: DiagnosticCode =
    DiagnosticCode::error("reference::qualifier-not-in-scope");

/// A name defined twice in a schema: a `use`d item and a declaration of the
/// same name, two `use`s that bring the same name in, or an error it throws
/// beside something else of that name.
pub const DEFINED_TWICE: DiagnosticCode = DiagnosticCode::error("reference::defined-twice");

/// A bare name two `*`s bring in from different places, and nothing else
/// decides: no declaration of the schema and no other `use` of it. As in Rust,
/// only a name that is used.
pub const AMBIGUOUS: DiagnosticCode = DiagnosticCode::error("reference::ambiguous");

/// What a name is written for: what the declaration it names has to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Where a type is.
    Type,
    /// A size in a type (`char[max LIMIT]`), or a value: a constant's, a
    /// default, a validator call's argument.
    Constant,
    /// After a function's `!`.
    Error,
    /// In `@validators`.
    Validator,
}

impl Role {
    /// With its article, for a message.
    fn describe(self) -> &'static str {
        match self {
            Role::Type => "a type",
            Role::Constant => "a constant",
            Role::Error => "an error",
            Role::Validator => "a validator",
        }
    }

    /// What stands for the name of one in a message: `types::Type`.
    fn placeholder(self) -> &'static str {
        match self {
            Role::Type => "Type",
            Role::Constant => "CONSTANT",
            Role::Error => "Error",
            Role::Validator => "Validator",
        }
    }

    /// Whether `declaration` declares one.
    fn is(self, declaration: &Declaration) -> bool {
        match self {
            Role::Type => matches!(
                declaration,
                Declaration::Struct(_)
                    | Declaration::Enum(_)
                    | Declaration::TypeAlias(_)
                    | Declaration::Error(_)
            ),
            Role::Constant => matches!(declaration, Declaration::Const(_)),
            Role::Error => matches!(declaration, Declaration::Error(_)),
            Role::Validator => matches!(declaration, Declaration::Validator(_)),
        }
    }
}

/// A name as it is written in a schema, what for, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub name: String,
    pub role: Role,
    /// The name, or what it is in, where it has no span of its own (a name in
    /// an array or a union, a value): [`locate`] finds it in the source.
    pub within: (usize, usize),
}

/// Every type name written in `declarations`, in source order, as it is
/// written (`User`, `types::User`). Primitives, and `any`, are not names:
/// `any` is a keyword in a validator's `for`, and validation says where else
/// it may not stand.
pub fn named_types(declarations: &[rust_sitter::Spanned<Declaration>]) -> Vec<Written> {
    let mut names = names_written(declarations);
    names.retain(|written| written.role == Role::Type);
    names
}

/// Every name written in `declarations`, whatever it is written for, in source
/// order. Every word written as a value is one, an enum's variant too: the
/// schema on its own doesn't say what a value is of.
pub fn names_written(declarations: &[rust_sitter::Spanned<Declaration>]) -> Vec<Written> {
    let mut names = vec![];
    each_name(declarations, &mut |written, _| names.push(written));
    names
}

/// What a name stands as, where that says whether it is one to look for.
enum Place<'d> {
    /// Where nothing but a name can be.
    Name,
    /// The value of a type: an enum's is a variant of it.
    ValueOf(&'d Type),
    /// The value of a validator call's argument: the validator says what type
    /// it is of.
    Argument { call: &'d str, property: &'d str },
}

type Visit<'v, 'd> = dyn FnMut(Written, Place<'d>) + 'v;

fn each_name<'d>(declarations: &'d [rust_sitter::Spanned<Declaration>], visit: &mut Visit<'_, 'd>) {
    for decl in declarations {
        let end = decl.span.1;
        match &decl.value {
            Declaration::Const(c) => {
                let (ty, span) = (c.type_def(), c.type_def_span());
                names_in(ty, span, visit);
                name_in_value(c.value(), (span.1, end), Place::ValueOf(ty), visit);
            }
            Declaration::Struct(s) => {
                names_in_annotations(s.annotations(), end, visit);
                names_in_fields(s.fields(), visit);
            }
            Declaration::Error(e) => {
                names_in_annotations(e.annotations(), end, visit);
                names_in_fields(e.fields(), visit);
            }
            Declaration::Protocol(p) => {
                names_in_annotations(p.annotations(), end, visit);
                for function in p.functions() {
                    let (function, end) = (&function.value, function.span.1);
                    names_in_annotations(function.annotations(), end, visit);
                    if let Some(list) = function.args() {
                        let rest = list.rest().iter().map(|rest| rest.arg_type());
                        for argument in std::iter::once(list.first()).chain(rest) {
                            names_in_annotations(argument.annotations(), end, visit);
                            names_in(argument.arg_type(), argument.arg_type_span(), visit);
                        }
                    }
                    if let Some(returns) = function.return_type() {
                        names_in(returns.return_type(), returns.return_type_span(), visit);
                    }
                    for error in function.throws.iter().flat_map(Throws::iter) {
                        let name = written(&error.text, Role::Error, error.span);
                        visit(name, Place::Name);
                    }
                }
            }
            Declaration::TypeAlias(a) => {
                names_in_annotations(a.annotations(), end, visit);
                names_in(a.target_type(), a.target_type_span(), visit);
            }
            Declaration::Validator(v) => {
                if let Some(targets) = &v.targets {
                    names_in(&targets.first.value, targets.first.span, visit);
                    for rest in &targets.rest {
                        names_in(&rest.target.value, rest.target.span, visit);
                    }
                }
                for property in v.properties() {
                    let ty = &property.value.property_type;
                    names_in(&ty.value, ty.span, visit);
                    if let Some(default) = property.value.default_value() {
                        name_in_default(default, (ty.span.1, property.span.1), &ty.value, visit);
                    }
                }
            }
            _ => {}
        }
    }
}

fn written(name: &str, role: Role, within: (usize, usize)) -> Written {
    Written { name: name.to_string(), role, within }
}

fn names_in_fields<'d>(fields: &'d [rust_sitter::Spanned<Field>], visit: &mut Visit<'_, 'd>) {
    for field in fields {
        let (field, end) = (&field.value, field.span.1);
        names_in_annotations(field.annotations(), end, visit);
        let (ty, span) = (field.field_type(), field.field_type_span());
        names_in(ty, span, visit);
        if let Some(default) = field.default_value() {
            name_in_default(default, (span.1, end), ty, visit);
        }
    }
}

/// The validators `annotations` apply, and what their arguments name. `end` is
/// where the declaration they are on ends: an argument's value has no span.
fn names_in_annotations<'d>(
    annotations: Vec<&'d Annotation>,
    end: usize,
    visit: &mut Visit<'_, 'd>,
) {
    for call in annotations.into_iter().flat_map(validators_of) {
        visit(written(&call.name.text, Role::Validator, call.name.span), Place::Name);
        for argument in call.args() {
            if is_default(&argument.value) {
                continue;
            }
            let place = Place::Argument { call: &call.name.text, property: &argument.name.text };
            name_in_value(&argument.value, (argument.name.span.1, end), place, visit);
        }
    }
}

/// The validators `annotation` applies: the calls of its list, which freeze as
/// such. `@connection`'s list names sets.
fn validators_of(annotation: &Annotation) -> &[AnnotationCall] {
    match annotation.assignment.as_ref().map(|assignment| &assignment.value) {
        Some(AnnotationValue::List(list))
            if !matches!(annotation.key.text.as_str(), "deprecated" | annotations::CONNECTION) =>
        {
            &list.items
        }
        _ => &[],
    }
}

/// The names in `ty`, in the order they are written: its types, and the
/// constants its sizes name. `any` is a keyword in a validator's `for`
/// (core#290 leaves where it may stand to validation).
fn names_in(ty: &Type, within: (usize, usize), visit: &mut Visit<'_, '_>) {
    match ty {
        Type::Named(id) => {
            if PrimitiveType::from_name(&id.text).is_none() && id.text != "any" {
                visit(written(&id.text, Role::Type, within), Place::Name);
            }
        }
        Type::Array(array) => {
            names_in(array.elem_type(), within, visit);
            if let Some(SizeValue::Constant(size)) = array.exact().or(array.max()) {
                if primitive_bound(&size.text).is_none() {
                    visit(written(&size.text, Role::Constant, within), Place::Name);
                }
            }
        }
        Type::Union(union) => {
            for member in union.members() {
                names_in(member, within, visit);
            }
        }
        _ => {}
    }
}

/// The name `value` is, if it is one: not a literal, nor a primitive's bound
/// (`u32::MAX`).
fn name_in_value<'d>(
    value: &Expression,
    within: (usize, usize),
    place: Place<'d>,
    visit: &mut Visit<'_, 'd>,
) {
    let name = match value {
        Expression::Identifier(name) => &name.text,
        Expression::Path(path) => &path.text,
        _ => return,
    };
    if primitive_bound(name).is_none() {
        visit(written(name, Role::Constant, within), place);
    }
}

/// [`name_in_value`], of a default, which can also be the word `default`.
fn name_in_default<'d>(
    value: &Expression,
    within: (usize, usize),
    ty: &'d Type,
    visit: &mut Visit<'_, 'd>,
) {
    if !is_default(value) {
        name_in_value(value, within, Place::ValueOf(ty), visit);
    }
}

fn is_default(value: &Expression) -> bool {
    matches!(value, Expression::Identifier(word) if word.text == DEFAULT)
}

/// Whether `name`, frozen as a value, can be a constant's.
fn is_constant_name(name: &str) -> bool {
    name != DEFAULT && primitive_bound(name).is_none()
}

/// The name `declaration` is imported by.
fn name_of(declaration: &Declaration) -> Option<&str> {
    Some(match declaration {
        Declaration::Const(c) => &c.name.text,
        Declaration::Struct(s) => &s.name.text,
        Declaration::Enum(e) => &e.name.text,
        Declaration::Protocol(p) => &p.name.text,
        Declaration::Error(e) => &e.name.text,
        Declaration::Validator(v) => &v.name.text,
        Declaration::TypeAlias(a) => &a.name.text,
        Declaration::Settings(s) => &s.name.as_ref()?.text,
        _ => return None,
    })
}

/// The one of `declarations` called `name`.
pub(crate) fn declaration_of<'d>(
    declarations: &'d [rust_sitter::Spanned<Declaration>],
    name: &str,
) -> Option<&'d Declaration> {
    declarations
        .iter()
        .map(|decl| &decl.value)
        .find(|declaration| name_of(declaration) == Some(name))
}

/// Where each of `written` is in `source`: the name's own span, or the span of
/// what it is in (and `false`) where it can't be found.
pub fn locate(source: Option<&str>, written: &[Written]) -> Vec<((usize, usize), bool)> {
    let mut cursors: HashMap<(usize, usize), usize> = HashMap::new();
    written
        .iter()
        .map(|w| {
            let from = *cursors.get(&w.within).unwrap_or(&w.within.0);
            match source.and_then(|source| find_name(source, w.within, &w.name, from)) {
                Some(span) => {
                    cursors.insert(w.within, span.1);
                    (span, true)
                }
                None => (w.within, false),
            }
        })
        .collect()
}

/// `name` as a whole name in `source[within]`, from `from` on.
fn find_name(
    source: &str,
    within: (usize, usize),
    name: &str,
    from: usize,
) -> Option<(usize, usize)> {
    let text = source.get(within.0..within.1)?;
    let skip = from.saturating_sub(within.0);
    let part_of_name = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == ':';
    text.match_indices(name).find_map(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + name.len()..].chars().next();
        let whole = !before.is_some_and(part_of_name) && !after.is_some_and(part_of_name);
        (at >= skip && whole).then_some((within.0 + at, within.0 + at + name.len()))
    })
}

/// What a `use` brought into scope a name for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A declaration of a schema.
    Item,
    /// A schema, a directory of schemas, `std` or a dependency: something to
    /// qualify with.
    Namespace,
    /// A path that didn't resolve. It stands for whatever it needs to, so the
    /// error it already is is the only one.
    Unknown,
}

/// A name a `use` brought into scope.
#[derive(Debug, Clone)]
struct Binding {
    name: String,
    kind: Kind,
    /// What it is: the path from the package's root (or a root's), the name
    /// of the item last.
    path: Vec<String>,
    /// From a `*`: a declaration, or any other `use`, takes precedence.
    weak: bool,
    /// The `use` declaration.
    span: (usize, usize),
    /// A `use path` or `use path as alias`, which `as` can rename.
    single: bool,
    /// Written with an `as`.
    aliased: bool,
}

/// What a written name resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// What a type's name freezes as: a bare name as written, a qualified one
    /// as its path from the package's root.
    pub frozen: String,
    /// The schema (its namespace) and the declaration it names, when the
    /// project holds them. `None` where that can't be told: what a `use` that
    /// doesn't resolve brings in, a schema whose text isn't known.
    pub target: Option<(Vec<String>, String)>,
}

/// Why a written name resolved to nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// A bare name nothing brought in. `namespace` where a `use` did bring
    /// the name in, but as a namespace, which is no declaration.
    NotInScope { namespace: bool },
    /// A qualified name whose first segment is not in scope.
    QualifierNotInScope,
    /// A qualified name whose first segment is in scope, and which nothing is
    /// declared as: its schema declares no such name, or there is no schema.
    Undeclared,
    /// A bare name only `*`s brought in, and from different places.
    Ambiguous,
}

/// The names in scope in one schema.
pub struct Scope<'p> {
    pub(crate) declarations: &'p [rust_sitter::Spanned<Declaration>],
    pub(crate) namespace: Vec<String>,
    project: &'p ProjectContext,
    /// The dependency the schema is one of, where it is one: what it writes is
    /// against its own package, which is this name here.
    dependency: Option<String>,
    /// `std` and the dependencies' names.
    roots: HashSet<String>,
    /// What the schema declares, with where.
    locals: Vec<(String, (usize, usize))>,
    bindings: Vec<Binding>,
    /// A `*` of a path that didn't resolve: it may bring in any name.
    opaque_glob: bool,
    /// Where the `use`s are, and where the first declaration starts, for the
    /// fix that adds one.
    uses: Vec<(usize, usize)>,
    first_declaration: Option<usize>,
}

impl<'p> Scope<'p> {
    /// The scope of the schema `namespace` with these `declarations`.
    pub fn new(
        declarations: &'p [rust_sitter::Spanned<Declaration>],
        namespace: &[String],
        project: &'p ProjectContext,
    ) -> Self {
        let mut roots: HashSet<String> =
            DependencyConfig::parse_dependencies(&project.config.assignments)
                .map(|deps| deps.into_keys().collect())
                .unwrap_or_default();
        roots.insert(stdlib::NAMESPACE.to_string());
        let mut scope = Scope {
            declarations,
            namespace: namespace.to_vec(),
            project,
            dependency: dependency_of(project, namespace),
            roots,
            locals: vec![],
            bindings: vec![],
            opaque_glob: false,
            uses: vec![],
            first_declaration: None,
        };
        let resolver = ImportResolver::new(vec![], Default::default(), None);
        for decl in declarations {
            let declared = match &decl.value {
                Declaration::Use(stmt) => {
                    scope.uses.push(decl.span);
                    scope.add_use(&resolver, stmt, decl.span);
                    continue;
                }
                // The legacy `import path`: its last segment, as it always was.
                Declaration::Import(import) => {
                    scope.add_legacy_import(&import.path(), decl.span);
                    continue;
                }
                Declaration::Const(c) => c.name(),
                Declaration::Struct(s) => s.name(),
                Declaration::Enum(e) => e.name(),
                Declaration::Protocol(p) => p.name(),
                Declaration::Error(e) => e.name(),
                Declaration::Validator(v) => v.name(),
                Declaration::TypeAlias(a) => a.name(),
                Declaration::Settings(_) => continue,
            };
            scope.first_declaration.get_or_insert(decl.span.0);
            scope.locals.push((declared, decl.span));
        }
        scope
    }

    fn bind(&mut self, binding: Binding) {
        self.bindings.push(binding);
    }

    fn add_legacy_import(&mut self, path: &str, span: (usize, usize)) {
        let path: Vec<String> = path.split("::").map(str::to_string).collect();
        if let Some(name) = path.last().cloned() {
            self.bind(Binding {
                name,
                kind: Kind::Unknown,
                path,
                weak: false,
                span,
                single: false,
                aliased: false,
            });
        }
    }

    fn add_use(&mut self, resolver: &ImportResolver, stmt: &Use, span: (usize, usize)) {
        let alias = stmt.alias.as_ref().map(|a| a.name.text.clone());
        let target =
            match resolve_use_to_schema(self.project, resolver, &self.namespace, &stmt.path) {
                Ok(target) => target,
                Err(_) => return self.add_unresolved(stmt, alias, span),
            };
        let parts = target.resolved.absolute_namespace.clone();
        let symbols = &target.resolved.symbols;
        let item = |name: &str, weak: bool| {
            let mut path = parts.clone();
            path.push(name.to_string());
            Binding {
                name: name.to_string(),
                kind: Kind::Item,
                path,
                weak,
                span,
                single: false,
                aliased: false,
            }
        };

        // `use ns::*`: every name `ns` has, which a declaration or another
        // `use` of the name takes precedence over, as in Rust.
        if symbols.len() == 1 && symbols[0] == "*" {
            match &target.schema {
                Some(schema) => {
                    for name in importable_names(&schema.borrow()) {
                        let binding = item(&name, true);
                        self.bind(binding);
                    }
                }
                None => self.opaque_glob = true,
            }
            return;
        }
        // `use ns::{A, B}`.
        if !symbols.is_empty() {
            for name in symbols {
                let binding = item(name, false);
                self.bind(binding);
            }
            return;
        }

        // `use ns`, `use ns::Name`, either `as` an alias, which replaces the
        // name.
        let Some(last) = parts.last().cloned() else {
            return;
        };
        let kind = match (&target.schema, target.remaining.is_empty()) {
            (Some(_), true) => Kind::Namespace,
            (Some(_), false) => Kind::Item,
            (None, _) if self.is_namespace(&parts) => Kind::Namespace,
            (None, _) => Kind::Unknown,
        };
        self.bind(Binding {
            name: alias.clone().unwrap_or(last),
            kind,
            path: parts,
            weak: false,
            span,
            single: true,
            aliased: alias.is_some(),
        });
    }

    /// A `use` whose path doesn't resolve at all (`parent` from the root):
    /// what it names is still brought in, as written.
    fn add_unresolved(&mut self, stmt: &Use, alias: Option<String>, span: (usize, usize)) {
        let (path, items): (String, Vec<String>) = match &stmt.path {
            UsePath::Absolute(path) => (path.text.clone(), vec![]),
            UsePath::Relative(rel) => (rel.path.to_string(), vec![]),
            UsePath::Multi(multi) => (
                multi.path.to_string(),
                multi.items.iter().map(|i| i.text.clone()).collect(),
            ),
            UsePath::RelativeMulti(multi) => (
                String::new(),
                multi.items.iter().map(|i| i.text.clone()).collect(),
            ),
            UsePath::Glob(_) | UsePath::RelativeGlob(_) => {
                self.opaque_glob = true;
                return;
            }
        };
        let parts: Vec<String> = path
            .split("::")
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        if items.is_empty() {
            if let Some(last) = parts.last().cloned() {
                self.bind(Binding {
                    name: alias.clone().unwrap_or(last),
                    kind: Kind::Unknown,
                    path: parts.clone(),
                    weak: false,
                    span,
                    single: true,
                    aliased: alias.is_some(),
                });
            }
        }
        for name in items {
            self.bind(Binding {
                name,
                kind: Kind::Unknown,
                path: parts.clone(),
                weak: false,
                span,
                single: false,
                aliased: false,
            });
        }
    }

    /// Whether `parts` is a namespace without a schema of its own: a
    /// directory of schemas, `std` or a dependency's name.
    fn is_namespace(&self, parts: &[String]) -> bool {
        is_namespace(self.project, &self.roots, parts)
    }

    /// The project's schema `namespace`.
    fn schema(&self, namespace: &[String]) -> Option<&'p Rc<RefCell<SchemaContext>>> {
        self.project.find_schema_by_import(&namespace.join("::"))
    }

    /// This schema's own declaration `name`.
    fn own(&self, name: &str) -> Option<&'p Declaration> {
        declaration_of(self.declarations, name)
    }

    /// Whether the schema `namespace` declares `name`. `None` where that can't
    /// be told: a schema whose text isn't known (an editor's, of a file that
    /// doesn't parse), one of `std`'s that nothing merged in, a dependency the
    /// project holds nothing of.
    fn declares_at(&self, namespace: &[String], name: &str) -> Option<bool> {
        if namespace == self.namespace {
            // The project needn't hold the schema that is asking.
            return Some(self.own(name).is_some());
        }
        if let Some(schema) = self.schema(namespace) {
            let schema = schema.borrow();
            let unread = schema.declarations.is_empty() && schema.codemap.files().is_empty();
            return (!unread).then(|| declaration_of(&schema.declarations, name).is_some());
        }
        let unmerged = match namespace.first() {
            Some(root) if root == stdlib::NAMESPACE => {
                stdlib::schemas().any(|(std, _)| std == namespace)
            }
            Some(root) if self.roots.contains(root) => {
                let schemas = &self.project.schema_contexts;
                !schemas.iter().any(|schema| schema.borrow().namespace.first() == Some(root))
            }
            _ => false,
        };
        (!unmerged).then_some(false)
    }

    /// What the path `path` (a namespace, then a name) from the package's root
    /// names. One of this schema's own is a declaration here, by its name.
    fn at(&self, path: &[String]) -> Result<Resolved, Refusal> {
        let (name, namespace) = path.split_last().ok_or(Refusal::Undeclared)?;
        let declared = self.declares_at(namespace, name);
        if declared == Some(false) {
            return Err(Refusal::Undeclared);
        }
        Ok(Resolved {
            frozen: match namespace == self.namespace {
                true => name.clone(),
                false => path.join("::"),
            },
            target: declared.map(|_| (namespace.to_vec(), name.clone())),
        })
    }

    /// The path from the package's root that `written`, a qualified name, is.
    fn path_of(&self, written: &str) -> Result<Vec<String>, Refusal> {
        let (first, rest) = written.split_once("::").unwrap_or((written, ""));
        let rest = rest.split("::").map(str::to_string);
        if let Some(binding) = self.binding(first, |k| k != Kind::Item) {
            return Ok(binding.path.iter().cloned().chain(rest).collect());
        }
        if self.declares(first) || self.binding(first, |_| true).is_some() {
            // A declaration or an item is no qualifier.
            return Err(Refusal::QualifierNotInScope);
        }
        let root: Vec<String> = match first {
            "package" => self.dependency.iter().cloned().collect(),
            "self" => self.namespace.clone(),
            "parent" => {
                let mut up = self.namespace.clone();
                up.pop().ok_or(Refusal::QualifierNotInScope)?;
                up
            }
            // A dependency's schemas are read, not judged: what isn't under its
            // own package is a package it depends on, or `std`.
            _ if self.dependency.is_some() => {
                let path: Vec<String> = written.split("::").map(str::to_string).collect();
                let within: Vec<String> = self.dependency.iter().chain(&path).cloned().collect();
                let schema = self.project.find_schema_by_import_namespace_parts(&within);
                return Ok(if schema.is_some() { within } else { path });
            }
            root if self.roots.contains(root) => vec![root.to_string()],
            _ => return Err(Refusal::QualifierNotInScope),
        };
        Ok(root.into_iter().chain(rest).collect())
    }

    /// The binding of `name` that wins: a strong one before one from a `*`.
    fn binding(&self, name: &str, wanted: impl Fn(Kind) -> bool) -> Option<&Binding> {
        let mut named = self
            .bindings
            .iter()
            .filter(|b| b.name == name && wanted(b.kind));
        let first = named.next()?;
        if !first.weak {
            return Some(first);
        }
        std::iter::once(first)
            .chain(named)
            .find(|b| !b.weak)
            .or(Some(first))
    }

    /// The `*`s that bring `name` in, one per place it comes from, in order.
    fn globs_of(&self, name: &str) -> Vec<&Binding> {
        let mut globs: Vec<&Binding> = vec![];
        for binding in self.bindings.iter().filter(|b| b.weak && b.name == name) {
            if !globs.iter().any(|g| g.path == binding.path) {
                globs.push(binding);
            }
        }
        globs
    }

    fn declares(&self, name: &str) -> bool {
        self.locals.iter().any(|(declared, _)| declared == name)
    }

    /// What `written` names in this schema, or why nothing.
    pub fn resolve(&self, written: &str) -> Result<Resolved, Refusal> {
        let Some((first, _)) = written.split_once("::") else {
            return self.resolve_bare(written);
        };
        let path = self.path_of(written)?;
        let found = self.at(&path);
        let unknown = self.binding(first, |k| k != Kind::Item).is_some_and(|b| b.kind == Kind::Unknown);
        match found {
            // The `use` that doesn't resolve is the error.
            Err(_) if unknown => Ok(Resolved { frozen: path.join("::"), target: None }),
            found => found,
        }
    }

    fn resolve_bare(&self, name: &str) -> Result<Resolved, Refusal> {
        let bare = |target| Ok(Resolved { frozen: name.to_string(), target });
        if self.declares(name) {
            return bare(Some((self.namespace.clone(), name.to_string())));
        }
        if let Some(binding) = self.binding(name, |k| k != Kind::Namespace) {
            if binding.weak && self.globs_of(name).len() > 1 {
                return Err(Refusal::Ambiguous);
            }
            // An item its schema doesn't declare is the `use`'s error.
            return bare(match binding.kind {
                Kind::Item => self.at(&binding.path).ok().and_then(|found| found.target),
                _ => None,
            });
        }
        if self.binding(name, |_| true).is_some() {
            return Err(Refusal::NotInScope { namespace: true });
        }
        if self.opaque_glob {
            return bare(None);
        }
        Err(Refusal::NotInScope { namespace: false })
    }

    /// What the type `written` freezes as, where that is not as written: a
    /// qualified name that resolves, as its path.
    pub fn frozen(&self, written: &str) -> Option<String> {
        if !written.contains("::") {
            return None;
        }
        self.resolve(written)
            .ok()
            .map(|resolved| resolved.frozen)
            .filter(|frozen| frozen != written)
    }

    /// Whether `written` names a declaration the project holds.
    pub fn exists(&self, written: &str) -> bool {
        self.resolve(written).is_ok_and(|resolved| resolved.target.is_some())
    }

    /// The schema the name `written` is in scope as names, when it does and
    /// the project holds it: where the compile order and the import cycles
    /// look for what a schema uses.
    pub fn reaches(&self, written: &str) -> Option<Vec<String>> {
        self.resolve(written)
            .ok()?
            .target
            .map(|(namespace, _)| namespace)
    }

    /// The path from the package's root to the declaration `written` names.
    pub(crate) fn path_to(&self, written: &str) -> Option<String> {
        let (mut path, name) = self.resolve(written).ok()?.target?;
        path.push(name);
        Some(path.join("::"))
    }

    /// The other schema that declares what `written` names, and the name it
    /// has there: an alias's (`use ns::Name as X`) is `Name`.
    pub fn elsewhere(&self, written: &str) -> Option<(Rc<RefCell<SchemaContext>>, String)> {
        let (namespace, name) = self.resolve(written).ok()?.target?;
        if namespace == self.namespace {
            return None;
        }
        self.schema(&namespace).map(|schema| (Rc::clone(schema), name))
    }

    /// [`Self::elsewhere`], for `name` as this schema's units hold it: frozen,
    /// a qualified one is its path from the package's root.
    pub fn frozen_elsewhere(&self, name: &str) -> Option<(Rc<RefCell<SchemaContext>>, String)> {
        let Some((namespace, declared)) = name.rsplit_once("::") else {
            return self.elsewhere(name);
        };
        let schema = self.project.find_schema_by_import(namespace)?;
        let other = schema.borrow().namespace != self.namespace;
        let declares = declaration_of(&schema.borrow().declarations, declared).is_some();
        (other && declares).then(|| (Rc::clone(schema), declared.to_string()))
    }

    /// `read` of the declaration `written` names and the scope it is written
    /// in: this one, or that of the schema that declares it.
    pub(crate) fn declared<T>(
        &self,
        written: &str,
        read: impl FnOnce(&Scope, &Declaration) -> T,
    ) -> Option<T> {
        let (namespace, name) = self.resolve(written).ok()?.target?;
        if namespace == self.namespace {
            return self.own(&name).map(|declaration| read(self, declaration));
        }
        let schema = self.schema(&namespace)?.borrow();
        let scope = Scope::new(&schema.declarations, &schema.namespace, self.project);
        declaration_of(&schema.declarations, &name).map(|declaration| read(&scope, declaration))
    }

    // ---- What is written as a value.

    /// Whether a name written as a value of type `ty` is a constant's: where
    /// `ty` is a primitive or a text, through any aliases. An enum's is one of
    /// its variants, and no other type has a value to write.
    fn takes_constant(&self, ty: &TypeRef) -> bool {
        self.takes_constant_through(ty, 0)
    }

    fn takes_constant_through(&self, ty: &TypeRef, aliases: usize) -> bool {
        match ty {
            TypeRef::Primitive(_) => true,
            TypeRef::Array { element, .. } => **element == TypeRef::Primitive(PrimitiveType::Char),
            // Bounded: a cycle of aliases is reported elsewhere.
            TypeRef::Named(name) if aliases < 32 => self
                .declared(name, |scope, declaration| match declaration {
                    Declaration::TypeAlias(alias) => {
                        let target = TypeRef::from_grammar(alias.target_type());
                        scope.takes_constant_through(&target, aliases + 1)
                    }
                    _ => false,
                })
                .unwrap_or(false),
            _ => false,
        }
    }

    /// [`Self::takes_constant`], for the argument `property` of a call of the
    /// validator `call`. `false` where nothing says what the property is: the
    /// validator, or the argument, is the error.
    fn argument_takes_constant(&self, call: &str, property: &str) -> bool {
        self.declared(call, |scope, declaration| {
            let Declaration::Validator(validator) = declaration else {
                return false;
            };
            validator
                .properties()
                .iter()
                .find(|declared| declared.value.name() == property)
                .is_some_and(|declared| {
                    scope.takes_constant(&TypeRef::from_grammar(declared.value.property_type()))
                })
        })
        .unwrap_or(false)
    }

    /// Whether what is written at `place` is a name to look for.
    fn is_name(&self, place: Place) -> bool {
        match place {
            Place::Name => true,
            Place::ValueOf(ty) => self.takes_constant(&TypeRef::from_grammar(ty)),
            Place::Argument { call, property } => self.argument_takes_constant(call, property),
        }
    }

    // ---- What a name freezes as.

    /// `units`, this schema's as they were lowered, with each name in them as
    /// it is frozen: a qualified one as its path from the package's root. A
    /// constant or a validator a `use` renamed is its path too, so that its
    /// last segment is always the name it is declared by, which is what
    /// compat, the settings and the generators look for.
    pub fn freeze(&self, units: &mut [FrozenUnit]) {
        self.freeze_names(units, &|role, written| {
            if written.contains("::") || role == Role::Type || self.declares(written) {
                return self.frozen(written);
            }
            let item = self.binding(written, |k| k == Kind::Item)?;
            let renamed = item.path.last().is_some_and(|name| name != written);
            renamed.then(|| self.at(&item.path).ok()).flatten().map(|found| found.frozen)
        });
    }

    /// `error`, one this schema declares, as it is frozen in a schema that
    /// throws it: each name in it is this schema's, so it is the path to what
    /// it names, but for a bare name the other schema has for the same thing
    /// (`same_there`, asked of the name and the path).
    pub(crate) fn freeze_reexported(
        &self,
        error: &mut FrozenUnit,
        same_there: &dyn Fn(&str, &str) -> bool,
    ) {
        self.freeze_names(std::slice::from_mut(error), &|_, written| {
            let path = self.path_to(written)?;
            let stays = !written.contains("::") && same_there(written, &path);
            (!stays).then_some(path)
        });
    }

    /// Each name in `units`, this schema's, replaced by what `freeze` says of
    /// it. What a value is of is read from its type as it is written, so the
    /// types come last.
    fn freeze_names(
        &self,
        units: &mut [FrozenUnit],
        freeze: &dyn Fn(Role, &str) -> Option<String>,
    ) {
        for unit in units.iter_mut() {
            self.freeze_values(unit, freeze);
        }
        for unit in units {
            unit.for_each_type_mut(&mut |ty| {
                *ty = ty.map_named(&mut |name| freeze(Role::Type, name).map(TypeRef::Named));
            });
        }
    }

    /// [`Self::freeze_names`], of the constants and the validators in `unit`.
    /// Every unit is matched by name, so a new kind of unit has to say here
    /// what names it holds.
    fn freeze_values(&self, unit: &mut FrozenUnit, freeze: &dyn Fn(Role, &str) -> Option<String>) {
        let all = |units: &mut [FrozenUnit]| {
            units.iter_mut().for_each(|unit| self.freeze_values(unit, freeze));
        };
        let value = |ty: &TypeRef, literal: &mut Option<Literal>| {
            if let Some(Literal::Reference(name)) = literal {
                if is_constant_name(name) && self.takes_constant(ty) {
                    *name = freeze(Role::Constant, name).unwrap_or_else(|| name.clone());
                }
            }
        };
        match unit {
            FrozenUnit::Constant(constant) => value(&constant.ty, &mut constant.value),
            FrozenUnit::Field(field) => {
                value(&field.ty, &mut field.default);
                all(&mut field.parameters);
            }
            FrozenUnit::Struct(unit_items::Struct { parameters, fields, .. })
            | FrozenUnit::Error(unit_items::Error { parameters, fields, .. }) => {
                all(parameters);
                all(fields);
            }
            FrozenUnit::TypeAlias(alias) => all(&mut alias.parameters),
            FrozenUnit::Protocol(protocol) => {
                all(&mut protocol.parameters);
                all(&mut protocol.functions);
            }
            FrozenUnit::Function(function) => {
                all(&mut function.parameters);
                for argument in &mut function.arguments {
                    all(&mut argument.parameters);
                }
            }
            FrozenUnit::Validator(validator) => all(&mut validator.properties),
            FrozenUnit::ValidatorRef(call) => {
                for argument in &mut call.args {
                    let FrozenUnit::Property { name: property, value } = argument else {
                        continue;
                    };
                    let (ConfigValue::Name(name) | ConfigValue::Path(name)) = &*value else {
                        continue;
                    };
                    if !is_constant_name(name) || !self.argument_takes_constant(&call.name, property) {
                        continue;
                    }
                    if let Some(frozen) = freeze(Role::Constant, name) {
                        *value = match frozen.contains("::") {
                            true => ConfigValue::Path(frozen),
                            false => ConfigValue::Name(frozen),
                        };
                    }
                }
                if let Some(frozen) = freeze(Role::Validator, &call.name) {
                    call.name = frozen;
                }
            }
            FrozenUnit::Namespace(_)
            | FrozenUnit::Name(_)
            | FrozenUnit::Import(_)
            | FrozenUnit::Property { .. }
            | FrozenUnit::Enum(_)
            | FrozenUnit::EnumVariant(..)
            | FrozenUnit::Settings(_)
            | FrozenUnit::ExpressionBlock { .. }
            | FrozenUnit::Assert(_)
            | FrozenUnit::Deprecated(_)
            | FrozenUnit::Unverified(_) => {}
        }
    }

    // ---- What a refusal says, and its fix.

    /// How the namespace `namespace` of the project is written from anywhere:
    /// the package's own from `package`, `std`'s and a dependency's from their
    /// names.
    fn absolute(&self, namespace: &[String]) -> String {
        match namespace.first() {
            Some(first) if self.roots.contains(first) => namespace.join("::"),
            _ => std::iter::once("package")
                .chain(namespace.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join("::"),
        }
    }

    /// The namespaces of the project's schemas (not this one) that declare
    /// `name` as `role` and end with `qualifier`; where none does, `std`'s that
    /// nothing merged in.
    fn declaring(&self, name: &str, qualifier: &[&str], role: Role) -> Vec<Vec<String>> {
        let ends = |namespace: &[String]| {
            namespace.len() >= qualifier.len()
                && namespace[namespace.len() - qualifier.len()..]
                    .iter()
                    .zip(qualifier)
                    .all(|(a, b)| a.as_str() == *b)
        };
        let mut found: Vec<Vec<String>> = vec![];
        for schema in &self.project.schema_contexts {
            let schema = schema.borrow();
            let namespace = &schema.namespace;
            if *namespace != self.namespace
                && ends(namespace)
                && declares_as(&schema.declarations, name, role)
                && !found.contains(namespace)
            {
                found.push(namespace.clone());
            }
        }
        if found.is_empty() {
            found.extend(
                stdlib::schemas()
                    .filter(|(namespace, source)| ends(namespace) && source.contains(name))
                    .filter(|(_, source)| {
                        crate::schema::idl::grammar::parse(source)
                            .is_ok_and(|document| declares_as(&document.0, name, role))
                    })
                    .map(|(namespace, _)| namespace),
            );
        }
        found.sort();
        found
    }

    /// The names in scope that are `role`'s: what one that isn't may be a typo
    /// of.
    fn in_scope(&self, role: Role) -> Vec<&str> {
        let own = self.declarations.iter().map(|decl| &decl.value);
        let own = own.filter(|declaration| role.is(declaration)).filter_map(name_of);
        let items = self.bindings.iter().filter(|b| b.kind == Kind::Item);
        let items = items.filter(|item| {
            let Some((name, namespace)) = item.path.split_last() else {
                return false;
            };
            let schema = self.schema(namespace);
            schema.is_some_and(|schema| declares_as(&schema.borrow().declarations, name, role))
        });
        own.chain(items.map(|item| item.name.as_str())).collect()
    }

    /// How `namespace`'s `name` is written from what is in scope: through the
    /// namespace a `use` brought in that it is under, else from its root.
    fn written_from_scope(&self, namespace: &[String], name: &str) -> String {
        let under = self
            .bindings
            .iter()
            .filter(|b| b.kind == Kind::Namespace && namespace.starts_with(&b.path))
            .max_by_key(|b| b.path.len());
        match under {
            Some(binding) => {
                let mut parts = vec![binding.name.clone()];
                parts.extend(namespace[binding.path.len()..].iter().cloned());
                parts.push(name.to_string());
                parts.join("::")
            }
            None => format!("{}::{name}", self.absolute(namespace)),
        }
    }

    /// The diagnostic for the name `written`, at `span` (exactly where
    /// `exact`), that `refusal` says nothing resolved.
    pub fn diagnostic(
        &self,
        written: &Written,
        refusal: Refusal,
        span: (usize, usize),
        exact: bool,
        source: Option<&str>,
    ) -> Diagnostic {
        let Written { name, role, .. } = written;
        match refusal {
            Refusal::NotInScope { namespace: true } => self.is_a_namespace(name, *role, span),
            Refusal::NotInScope { namespace: false } => {
                self.not_in_scope(name, *role, span, source)
            }
            Refusal::QualifierNotInScope => self.qualifier_not_in_scope(name, *role, span, exact),
            Refusal::Undeclared => self.undeclared(name, *role, span, exact),
            Refusal::Ambiguous => self.ambiguous(name, span),
        }
    }

    /// The diagnostic for a name `*`s bring in from different places. No fix:
    /// which of them is meant is the author's to say.
    fn ambiguous(&self, name: &str, span: (usize, usize)) -> Diagnostic {
        let globs = self.globs_of(name);
        let items: Vec<String> = globs
            .iter()
            .map(|glob| {
                let (name, namespace) = glob.path.split_last().expect("an item has a name");
                format!("{}::{name}", self.absolute(namespace))
            })
            .collect();
        let mut diagnostic = Diagnostic::new(AMBIGUOUS, format!("'{name}' is ambiguous"))
            .with_context(format!(
                "'{name}' is brought in by more than one `*`: {}",
                items
                    .iter()
                    .map(|item| format!("`{item}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .with_span(span)
            .with_help(format!(
                "`use` the one you mean by its name (`use {}`), or write its path",
                items[0]
            ));
        if let Some(glob) = globs.first() {
            diagnostic = diagnostic.with_secondary_span(glob.span, "brought in here");
        }
        diagnostic
    }

    fn is_a_namespace(&self, name: &str, role: Role, span: (usize, usize)) -> Diagnostic {
        let placeholder = role.placeholder();
        Diagnostic::new(
            NOT_IN_SCOPE,
            format!("'{name}' is a namespace, not {}", role.describe()),
        )
        .with_context(format!(
            "a `use` brought '{name}' in as a name to qualify with: write `{name}::{placeholder}`"
        ))
        .with_span(span)
    }

    fn not_in_scope(
        &self,
        name: &str,
        role: Role,
        span: (usize, usize),
        source: Option<&str>,
    ) -> Diagnostic {
        let diagnostic = Diagnostic::new(NOT_IN_SCOPE, format!("'{name}' is not in scope"))
            .with_context(format!(
                "this schema doesn't declare '{name}', and no `use` of it brings '{name}' in"
            ))
            .with_span(span);
        let found = self.declaring(name, &[], role);
        match found.as_slice() {
            [] => {
                let mut help =
                    format!("no schema of this package or its dependencies declares '{name}'");
                if let Some(like) = closest(name, self.in_scope(role).into_iter()) {
                    help.push_str(&format!(" - did you mean '{like}'?"));
                }
                diagnostic.with_help(help)
            }
            [one] => {
                let item = format!("{}::{name}", self.absolute(one));
                let qualified = self.written_from_scope(one, name);
                let diagnostic = diagnostic.with_help(format!(
                    "'{name}' is declared in `{}`: add `use {item}`, or write `{qualified}`",
                    self.absolute(one)
                ));
                match self.insert_use(&format!("use {item}"), source) {
                    Some(edit) => diagnostic.with_fix(Fix {
                        title: format!("Add `use {item}`"),
                        edits: vec![edit],
                    }),
                    None => diagnostic,
                }
            }
            many => diagnostic.with_help(format!(
                "'{name}' is declared in {}: add a `use` of the one you mean",
                many.iter()
                    .map(|ns| format!("`{}`", self.absolute(ns)))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    /// The diagnostic for a path that starts at a name in scope and ends at
    /// nothing.
    fn undeclared(
        &self,
        written: &str,
        role: Role,
        span: (usize, usize),
        exact: bool,
    ) -> Diagnostic {
        let path = self.path_of(written).unwrap_or_default();
        let (name, namespace) = match path.split_last() {
            Some((name, namespace)) => (name.as_str(), namespace),
            None => (written, &[][..]),
        };
        let at = self.absolute(namespace);
        if self.schema(&path).is_some() || self.is_namespace(&path) {
            return Diagnostic::new(
                NOT_IN_SCOPE,
                format!("`{written}` is a namespace, not {}", role.describe()),
            )
            .with_context(format!("write `{written}::{}`", role.placeholder()))
            .with_span(span);
        }
        let schema = self.schema(namespace).map(|schema| schema.borrow());
        let own = namespace == self.namespace;
        let context = match &schema {
            _ if own => format!("this schema doesn't declare '{name}'"),
            Some(_) => format!("`{at}` doesn't declare '{name}'"),
            None if namespace.is_empty() || self.is_namespace(namespace) => {
                format!("`{at}` holds schemas, and declares nothing itself")
            }
            None => format!("there is no schema `{at}`"),
        };
        let diagnostic = Diagnostic::new(NOT_IN_SCOPE, format!("nothing declares `{written}`"))
            .with_context(context)
            .with_span(span);

        // What is called that is somewhere else: its path, or its name for one
        // of this schema's own.
        let found = self.declaring(name, &[], role);
        let here = self.own(name).is_some_and(|declaration| role.is(declaration));
        let (write, help) = match found.as_slice() {
            _ if here => {
                let help = format!("this schema declares '{name}': write `{name}`");
                (name.to_string(), help)
            }
            [one] => {
                let write = self.written_from_scope(one, name);
                let declaring = self.absolute(one);
                let help = format!("'{name}' is declared in `{declaring}`: write `{write}`");
                (write, help)
            }
            [] => {
                let declared = match &schema {
                    Some(schema) => &schema.declarations[..],
                    None if own => self.declarations,
                    None => &[],
                };
                let like = declared
                    .iter()
                    .map(|decl| &decl.value)
                    .filter(|declaration| role.is(declaration))
                    .filter_map(name_of);
                let qualifier = written.rsplit_once("::").map_or("", |(qualifier, _)| qualifier);
                return match closest(name, like) {
                    Some(like) => {
                        diagnostic.with_help(format!("did you mean `{qualifier}::{like}`?"))
                    }
                    None => diagnostic,
                };
            }
            many => {
                let declaring: Vec<String> =
                    many.iter().map(|ns| format!("`{}`", self.absolute(ns))).collect();
                return diagnostic.with_help(format!(
                    "'{name}' is declared in {}: write the path of the one you mean",
                    declaring.join(", ")
                ));
            }
        };
        let diagnostic = diagnostic.with_help(help);
        match exact {
            true => diagnostic.with_fix(Fix::replace(format!("Write `{write}`"), span, write)),
            false => diagnostic,
        }
    }

    fn qualifier_not_in_scope(
        &self,
        written: &str,
        role: Role,
        span: (usize, usize),
        exact: bool,
    ) -> Diagnostic {
        let segments: Vec<&str> = written.split("::").collect();
        let first = segments[0];
        let diagnostic = Diagnostic::new(
            QUALIFIER_NOT_IN_SCOPE,
            format!("'{first}' is not in scope, in `{written}`"),
        )
        .with_context(format!(
            "a qualified name starts with a name a `use` brought in, or with `package`, `parent`, `self`, `std` or a dependency's name; '{first}' is none of them"
        ))
        .with_span(span);
        let (name, qualifier) = (
            segments[segments.len() - 1],
            &segments[..segments.len() - 1],
        );
        // This schema's own, by its namespace: its name is enough.
        let here = self.namespace.ends_with(&to_strings(qualifier))
            && self.own(name).is_some_and(|declaration| role.is(declaration));
        if here {
            let diagnostic =
                diagnostic.with_help(format!("this schema declares '{name}': write `{name}`"));
            return match exact {
                true => diagnostic.with_fix(Fix::replace(format!("Write `{name}`"), span, name)),
                false => diagnostic,
            };
        }
        let found = self.declaring(name, qualifier, role);
        let [namespace] = found.as_slice() else {
            return match found.is_empty() {
                true => diagnostic.with_help(format!("nothing declares `{written}`: no schema of this package or its dependencies has a '{name}' under `{}`", qualifier.join("::"))),
                false => diagnostic.with_help(format!(
                    "`{written}` could be {}: write the path from `package` of the one you mean",
                    found.iter().map(|ns| format!("`{}::{name}`", self.absolute(ns))).collect::<Vec<_>>().join(", ")
                )),
            };
        };

        // The same item, if a `use` already brings it in by its name.
        let mut item = namespace.clone();
        item.push(name.to_string());
        let brought = self
            .binding(name, |k| k == Kind::Item)
            .filter(|b| b.path == item);
        let (write, help) = match brought {
            Some(_) => (
                name.to_string(),
                format!("`{name}` is in scope already: write `{name}`"),
            ),
            None => {
                let write = self.written_from_scope(namespace, name);
                (
                    write.clone(),
                    format!(
                        "write `{write}`, or add `use {}` to keep `{written}`",
                        self.absolute(namespace)
                    ),
                )
            }
        };
        let diagnostic = diagnostic.with_help(help);
        match exact {
            true => diagnostic.with_fix(Fix::replace(format!("Write `{write}`"), span, write)),
            false => diagnostic,
        }
    }

    /// The edit that adds the line `text` to the schema's `use`s: after the
    /// last of them, else before the first declaration.
    fn insert_use(&self, text: &str, source: Option<&str>) -> Option<((usize, usize), String)> {
        let source = source?;
        if let Some(last) = self.uses.iter().max_by_key(|span| span.1) {
            let end = last.0 + source.get(last.0..last.1)?.trim_end().len();
            return Some(((end, end), format!("\n{text}")));
        }
        let at = self.first_declaration?;
        source.get(..at)?;
        Some(((at, at), format!("{text}\n\n")))
    }

    /// Every name defined twice: a `use`d item and a declaration of the same
    /// name, or two `use`s of different things that bring in the same name.
    /// Two `use`s of the same thing are redundant, not an error, and a name
    /// from a `*` gives way to either.
    pub fn defined_twice(&self, source: Option<&str>) -> Vec<Diagnostic> {
        enum Site<'a> {
            Declaration,
            Use(&'a Binding),
        }
        let mut sites: Vec<(&str, (usize, usize), Site)> = vec![];
        for (name, span) in &self.locals {
            sites.push((name.as_str(), *span, Site::Declaration));
        }
        for binding in self.bindings.iter().filter(|b| !b.weak) {
            sites.push((binding.name.as_str(), binding.span, Site::Use(binding)));
        }
        sites.sort_by_key(|(_, span, _)| *span);

        let mut names: Vec<&str> = vec![];
        for (name, ..) in &sites {
            if !names.contains(name) {
                names.push(*name);
            }
        }
        let mut errors = vec![];
        for name in names {
            let mut here = sites.iter().filter(|(n, ..)| *n == name);
            let Some(first) = here.next() else { continue };
            // The first site that defines the name differently.
            let second = here.find(|(_, _, site)| match (&first.2, site) {
                (Site::Use(a), Site::Use(b)) => a.path != b.path || a.kind != b.kind,
                (Site::Declaration, Site::Declaration) => false,
                _ => true,
            });
            let Some(second) = second else { continue };
            let what = match (&first.2, &second.2) {
                (Site::Use(_), Site::Use(_)) => format!("two `use`s bring in '{name}'"),
                _ => format!("a `use` brings in '{name}' and this schema declares it too"),
            };
            let mut diagnostic = Diagnostic::new(
                DEFINED_TWICE,
                format!("'{name}' is defined twice in this schema"),
            )
            .with_context(what)
            .with_span(second.1)
            .with_secondary_span(first.1, "defined here too");

            // The `use` that can take an alias: the later one, else the other.
            let aliasable = [&second.2, &first.2]
                .into_iter()
                .find_map(|site| match site {
                    Site::Use(b) if b.single && !b.aliased && b.kind == Kind::Item => Some(*b),
                    _ => None,
                });
            match aliasable {
                Some(binding) => {
                    let alias = alias_for(&binding.path);
                    let written = format!(
                        "use {} as {alias}",
                        self.absolute(&binding.path[..binding.path.len() - 1])
                            + "::"
                            + &binding.path[binding.path.len() - 1]
                    );
                    diagnostic = diagnostic
                        .with_help(format!("rename one, or import with an alias: `{written}`"));
                    let taken = sites.iter().any(|(n, ..)| *n == alias);
                    let end = source
                        .and_then(|source| source.get(binding.span.0..binding.span.1))
                        .map(|text| binding.span.0 + text.trim_end().len());
                    if let (false, Some(end)) = (taken, end) {
                        diagnostic = diagnostic.with_fix(Fix {
                            title: format!("Import `{name}` as `{alias}`"),
                            edits: vec![((end, end), format!(" as {alias}"))],
                        });
                    }
                }
                None => {
                    diagnostic = diagnostic.with_help(
                        "rename one, or import with an alias: `use path::Name as OtherName`",
                    );
                }
            }
            errors.push(diagnostic);
        }
        errors
    }

    /// Every error the schema throws from another whose own name is something
    /// else here. An alias or a path names it after `!`, and the schema that
    /// throws it has it by its own name all the same: the generators write its
    /// type beside the schema's own. `names` are the names written in the
    /// schema, with where.
    fn thrown_twice(&self, names: &[(&Written, (usize, usize))]) -> Vec<Diagnostic> {
        let target = |written: &str| self.resolve(written).ok().and_then(|found| found.target);
        let path = |(namespace, name): &(Vec<String>, String)| {
            format!("{}::{name}", self.absolute(namespace))
        };
        let mut thrown: Vec<((Vec<String>, String), (usize, usize))> = vec![];
        let mut errors = vec![];
        for (written, span) in names {
            if written.role != Role::Error {
                continue;
            }
            let Some(error) = target(&written.name) else {
                continue;
            };
            if error.0 == self.namespace || thrown.iter().any(|(seen, _)| *seen == error) {
                continue;
            }
            let name = &error.1;
            let full: Vec<String> = error.0.iter().chain([name]).cloned().collect();
            let declared = self.locals.iter().find(|(local, _)| local == name);
            let brought = self
                .bindings
                .iter()
                .find(|b| !b.weak && b.name == *name && b.path != full);
            // A `*`'s name only means something where it is written.
            let used = names.iter().find(|(other, _)| {
                other.name == *name && target(&other.name).is_some_and(|other| other != error)
            });
            let other = thrown
                .iter()
                .find(|(seen, _)| seen.1 == *name)
                .map(|(seen, span)| (format!("this schema throws `{}` too", path(seen)), *span))
                .or(declared.map(|(_, span)| (format!("this schema declares '{name}' too"), *span)))
                .or(brought.map(|b| (format!("a `use` brings in another '{name}'"), b.span)))
                .or(used.map(|(_, span)| (format!("'{name}' is something else here"), *span)));
            if let Some((what, other)) = other {
                errors.push(
                    Diagnostic::new(
                        DEFINED_TWICE,
                        format!("'{name}' is defined twice in this schema"),
                    )
                    .with_context(format!(
                        "`! {}` throws `{}`, and {what}",
                        written.name,
                        path(&error)
                    ))
                    .with_span(*span)
                    .with_secondary_span(other, "defined here too")
                    .with_help(format!(
                        "rename one where it is declared: a schema has each error it throws by \
                         the error's own name, '{name}', however the function writes it"
                    )),
                );
            }
            thrown.push((error, *span));
        }
        errors
    }
}

fn to_strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

/// An alias for an imported item that tells it from another of its name: its
/// first namespace segment in PascalCase, then the name (`billing::api::Invoice`
/// is `BillingInvoice`).
fn alias_for(path: &[String]) -> String {
    let Some((name, namespace)) = path.split_last() else {
        return String::new();
    };
    let mut alias = String::new();
    if let Some(first) = namespace.first() {
        for word in first.split('_').filter(|w| !w.is_empty()) {
            let mut chars = word.chars();
            if let Some(c) = chars.next() {
                alias.extend(c.to_uppercase());
                alias.push_str(chars.as_str());
            }
        }
    }
    alias.push_str(name);
    alias
}

/// Whether one of `declarations` declares `name` as `role`.
fn declares_as(
    declarations: &[rust_sitter::Spanned<Declaration>],
    name: &str,
    role: Role,
) -> bool {
    declarations
        .iter()
        .any(|decl| role.is(&decl.value) && name_of(&decl.value) == Some(name))
}

/// The text of the schema `namespace`, for the fixes: where they edit.
pub fn source_of(project: &ProjectContext, namespace: &[String]) -> Option<String> {
    project
        .schema_contexts
        .iter()
        .find(|schema| schema.borrow().namespace == namespace)
        .and_then(|schema| {
            schema
                .borrow()
                .codemap
                .files()
                .first()
                .map(|file| file.contents().to_string())
        })
}

/// Every name in `declarations` that isn't in scope, and every name defined
/// twice, as errors: all of them, not the first. A dependency's schemas and
/// `std`'s are written against their own packages and were checked when those
/// compiled, so they pass.
pub fn check_references(
    declarations: &[rust_sitter::Spanned<Declaration>],
    namespace: &[String],
    project: &ProjectContext,
) -> Result<(), Vec<Diagnostic>> {
    let scope = Scope::new(declarations, namespace, project);
    if scope.dependency.is_some()
        || namespace
            .first()
            .is_some_and(|first| scope.roots.contains(first))
    {
        return Ok(());
    }
    let source = source_of(project, namespace);
    let source = source.as_deref();

    // What is written as a value names a constant only where one can stand.
    let mut written = vec![];
    each_name(declarations, &mut |name, place| {
        if scope.is_name(place) {
            written.push(name);
        }
    });
    let spans = locate(source, &written);
    let mut errors: Vec<Diagnostic> = written
        .iter()
        .zip(&spans)
        .filter_map(|(name, (span, exact))| {
            let refusal = scope.resolve(&name.name).err()?;
            Some(scope.diagnostic(name, refusal, *span, *exact, source))
        })
        .collect();
    errors.extend(scope.defined_twice(source));
    let names: Vec<_> = written.iter().zip(spans.iter().map(|(span, _)| *span)).collect();
    errors.extend(scope.thrown_twice(&names));
    errors.sort_by_key(|error| error.span);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}
