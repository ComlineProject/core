// Import resolution for use statements
// Handles resolving imports from same package, stdlib, and external dependencies

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;

use crate::package::config::dependency::DependencyConfig;
use crate::package::config::ir::context::ProjectContext;
use crate::package::stdlib;
use crate::schema::idl::grammar::{Const, Declaration, Type, UsePath};
use crate::schema::ir::compiler::references::{declaration_of, Scope};
use crate::schema::ir::context::SchemaContext;
use crate::utils::text::closest;
use crate::diagnostics::{Diagnostic, DiagnosticCode, Fix};
use crate::schema::ir::frozen::types::{Literal, TypeRef};
use crate::schema::ir::validation::constants::{fits, literal_value, primitive_bound, ResolvedConstant};
use crate::schema::ir::frozen::unit::FrozenUnit;
use crate::schema::ir::compiler::interpreter::incremental::freeze_validator_properties_sized;
use crate::schema::ir::validation::ImportLookup;
use crate::schema::ir::validation::data::{carries_data, Answers};
use crate::schema::ir::validation::symbols::SymbolType;

const UNRESOLVED: DiagnosticCode = DiagnosticCode::error("import::unresolved");

/// A `use` path that reaches one of the package's own schemas without
/// `package::`, `parent::` or `self::`. An absolute first segment means `std`
/// or a dependency, so the path is an error where it reaches one. The code is
/// in the specification's compiler cases (`imports`).
pub const BARE_OWN_SCHEMA_PATH: DiagnosticCode =
    DiagnosticCode::error("import::bare-own-schema-path");

/// What a `use` path points at.
#[derive(Debug, Clone)]
pub struct ResolvedImport {
    /// Its path from the root: a schema's namespace, and what it names there
    /// after it, if anything. In a project, one from `package`, `parent` or
    /// `self` that leads out of the package still starts with `package`, and
    /// names nothing.
    pub absolute_namespace: Vec<String>,

    /// The names it lists there, `*` for all of them. Empty for a path on its
    /// own.
    pub symbols: Vec<String>,
}

/// What `use_path` points at, written in the schema `current_namespace`: of
/// `dependency`, or of the project's own.
pub fn resolve_path(
    use_path: &UsePath,
    current_namespace: &[String],
    dependency: Option<&str>,
) -> ResolvedImport {
    let (written, names) = use_path.split();
    let owned = |parts: Vec<&str>| parts.into_iter().map(String::from).collect::<Vec<_>>();
    ResolvedImport {
        absolute_namespace: from_root(&owned(written), current_namespace, dependency),
        symbols: owned(names.unwrap_or_default()),
    }
}

/// The root of the package a schema is in.
pub(crate) const PACKAGE: &str = "package";

/// Whether `segment` starts a path that is relative to the schema that writes
/// it. The first of any other is `std` or a dependency.
pub(crate) fn is_prefix(segment: &str) -> bool {
    matches!(segment, "self" | "parent" | "package")
}

/// The path `written` in the schema `namespace`, from the root of the project.
/// A `dependency`'s schemas sit under its name there, so what `package::s0` is
/// in `p0::s1` is `p0::s0`.
pub(crate) fn from_root(
    written: &[String],
    namespace: &[String],
    dependency: Option<&str>,
) -> Vec<String> {
    let package: Vec<String> = dependency.into_iter().map(String::from).collect();
    let start = match (written[0].as_str(), namespace) {
        ("self", _) => namespace,
        ("parent", [above @ .., _]) => above,
        ("package", _) => &package,
        _ => return written.to_vec(),
    };
    [start, &written[1..]].concat()
}

/// `path` from the root, which the package's own schema `namespace` wrote from
/// `package`, `parent` or `self`. Those reach the package's own schemas only,
/// but the project holds its dependencies' beside them, by the same kind of
/// path: with no `shared` of the package's own, `package::shared::users` comes
/// out as the `users` of the dependency `shared`. A path that leads to another
/// package's keeps `package` in front, which makes it the path of nothing: no
/// schema can be called that ([`reserved_segment`](crate::package::layout::reserved_segment)).
pub(crate) fn own_path(
    project_context: &ProjectContext,
    namespace: &[String],
    path: Vec<String>,
) -> Vec<String> {
    let in_std = |path: &[String]| path.first().is_some_and(|first| first == stdlib::NAMESPACE);
    let leads_to = |schema: &[String]| path.starts_with(schema) || schema.starts_with(&path);
    let leads_to_one = |another: bool| {
        project_context.schema_contexts.iter().any(|schema| {
            let schema = schema.borrow();
            schema.provenance.is_other_package() == another && leads_to(&schema.namespace)
        })
    };
    // `std`'s schemas are written against `std`.
    if path.is_empty() || in_std(namespace) || leads_to(namespace) || leads_to_one(false) {
        return path;
    }
    // A dependency the project holds no schemas of is one by its name.
    let named = || {
        DependencyConfig::parse_dependencies(&project_context.config.assignments)
            .is_ok_and(|dependencies| dependencies.contains_key(&path[0]))
    };
    if in_std(&path) || leads_to_one(true) || named() {
        return [vec![PACKAGE.to_string()], path].concat();
    }
    path
}

/// Result of resolving a `use` declaration against a [`ProjectContext`].
pub struct ResolvedUseTarget {
    /// The schema that declares the imported namespace/symbol, if it's part of
    /// the same project (as opposed to an external dependency or stdlib).
    pub schema: Option<Rc<RefCell<SchemaContext>>>,
    /// Remaining path segments after the matched schema's namespace - empty for
    /// a whole-schema import, or the imported symbol's name/path otherwise.
    pub remaining: Vec<String>,
    /// The path itself, and the names it lists.
    pub resolved: ResolvedImport,
}

/// Resolve a single `use` path against a project: locate the schema it points to
/// (if it's part of the same project) and figure out what's left over (a symbol
/// name, for item imports).
///
/// Shared by cross-file import-cycle detection and by the IR compiler so both
/// use the exact same resolution logic.
pub fn resolve_use_to_schema(
    project_context: &ProjectContext,
    current_namespace: &[String],
    use_path: &UsePath,
) -> ResolvedUseTarget {
    let dependency = dependency_of(project_context, current_namespace);
    let mut resolved = resolve_path(use_path, current_namespace, dependency.as_deref());
    if dependency.is_none() && absolute_first_segment(use_path).is_none() {
        resolved.absolute_namespace = own_path(
            project_context,
            current_namespace,
            resolved.absolute_namespace,
        );
    }

    // Longest-prefix match against known schema namespaces: this naturally
    // handles both whole-schema imports (`use pkg::types;`) and single-symbol
    // imports (`use pkg::types::User;`), leaving `User` as the remainder.
    let (schema, remaining) = match project_context
        .find_schema_by_import_namespace_parts(&resolved.absolute_namespace)
    {
        Some((schema, remaining)) => (Some(schema), remaining),
        None => (None, vec![]),
    };

    ResolvedUseTarget { schema, remaining, resolved }
}

/// The dependency a schema of `namespace` belongs to (its first segment, as
/// `interpret_schemas` namespaces them), or `None` for the project's own
/// schemas. By the schema's provenance, which also names a package one of
/// the dependencies depends on (core#345); by the declared dependencies for
/// a namespace no schema has.
pub(crate) fn dependency_of(
    project_context: &ProjectContext,
    namespace: &[String],
) -> Option<String> {
    let first = namespace.first()?;
    let schema = project_context
        .schema_contexts
        .iter()
        .find(|schema| schema.borrow().namespace == namespace);
    if let Some(schema) = schema {
        return match &schema.borrow().provenance {
            crate::schema::ir::provenance::Provenance::Dependency(package) => Some(package.clone()),
            _ => None,
        };
    }
    let dependencies =
        DependencyConfig::parse_dependencies(&project_context.config.assignments).ok()?;
    dependencies.contains_key(first).then(|| first.clone())
}

/// What a size that names a constant comes to ([`size_constant`]), for the
/// types a schema writes.
type Size<'s> = &'s dyn Fn(&str) -> Option<u64>;

/// Reads what the schema `scope` is of declares, for another schema. `read` is
/// given what a size that names a constant comes to there, and a function that
/// resolves that schema's own aliases in a type, which the other can't see.
/// `None` where a size can't be told (the schema's own build says why): it
/// would be read as a size of 0.
fn read_in<T>(scope: &Scope, read: impl FnOnce(Size, &dyn Fn(&TypeRef) -> TypeRef) -> T) -> Option<T> {
    let told = Cell::new(true);
    let size = |name: &str| {
        let size = size_constant(scope.declarations, Some(scope), name);
        told.set(told.get() && size.is_some());
        size
    };
    let answer = read(&size, &|ty| resolve_local_aliases(scope.declarations, ty, &size, 32));
    told.get().then_some(answer)
}

/// `ty` with each alias `declarations` declares replaced by its target, all
/// the way down. Bounded, by `left`: an alias cycle is reported elsewhere.
fn resolve_local_aliases(
    declarations: &[rust_sitter::Spanned<Declaration>],
    ty: &TypeRef,
    size: Size,
    left: usize,
) -> TypeRef {
    ty.map_named(&mut |name| match declaration_of(declarations, name)? {
        Declaration::TypeAlias(alias) if left > 0 => {
            let target = TypeRef::from_grammar_sized(alias.target_type(), size);
            Some(resolve_local_aliases(declarations, &target, size, left - 1))
        }
        _ => None,
    })
}

/// What the `type` alias `name` stands for, declared in the schema `scope` is
/// of. `None` when it declares no such alias. This and the two below are shared
/// by the build's [`ProjectImports`] and the language server, which differ only
/// in how they find the declaring schema.
pub fn declared_alias_target(scope: &Scope, name: &str) -> Option<TypeRef> {
    let Declaration::TypeAlias(alias) = declaration_of(scope.declarations, name)? else { return None };
    read_in(scope, |size, resolved| resolved(&TypeRef::from_grammar_sized(alias.target_type(), size)))
}

/// The `for` targets of the validator `name`, declared in the schema `scope` is
/// of. `None` when it declares no such validator.
pub fn declared_validator_targets(scope: &Scope, name: &str) -> Option<Vec<TypeRef>> {
    let Declaration::Validator(validator) = declaration_of(scope.declarations, name)? else { return None };
    read_in(scope, |size, resolved| {
        validator.targets().into_iter().map(|ty| resolved(&TypeRef::from_grammar_sized(ty, size))).collect()
    })
}

/// The properties of the validator `name`, declared in the schema `scope` is of
/// and frozen as that schema freezes them. `None` when it declares no such
/// validator.
pub fn declared_validator_properties(scope: &Scope, name: &str) -> Option<Vec<FrozenUnit>> {
    let Declaration::Validator(validator) = declaration_of(scope.declarations, name)? else { return None };
    read_in(scope, |size, resolved| {
        let mut properties = freeze_validator_properties_sized(validator, size);
        for property in &mut properties {
            property.for_each_type_mut(&mut |ty| *ty = resolved(ty));
        }
        properties
    })
}

/// [`ImportLookup`] for a build: what a schema's names mean in its
/// [`ProjectContext`] (std included), by the schema's [`Scope`].
pub struct ProjectImports<'a> {
    scope: Scope<'a>,
    namespace: &'a [String],
    project: &'a ProjectContext,
}

impl<'a> ProjectImports<'a> {
    /// The lookup for the schema `namespace` with these `declarations`.
    pub fn new(
        declarations: &'a [rust_sitter::Spanned<Declaration>],
        namespace: &'a [String],
        project: &'a ProjectContext,
    ) -> Self {
        Self { scope: Scope::new(declarations, namespace, project), namespace, project }
    }

    /// `read` of the scope of the other schema that declares what `name`, as this
    /// one's units hold it, names, with the name it has there.
    fn declaring<T>(&self, name: &str, read: impl FnOnce(&Scope, &str) -> Option<T>) -> Option<T> {
        let (schema, declared) = self.scope.frozen_elsewhere(name)?;
        let schema = schema.borrow();
        read(&Scope::new(&schema.declarations, &schema.namespace, self.project), &declared)
    }
}

impl ImportLookup for ProjectImports<'_> {
    fn wire_declared(&self, kind: crate::wire::WireKind, name: &str) -> bool {
        crate::wire::is_declared(self.project, kind, name)
    }
    fn wire_entries(&self) -> crate::schema::ir::unverified::WireEntries<'_> {
        crate::schema::ir::unverified::WireEntries::of(self.project)
    }
    fn protocol_chains(&self, protocol: &str) -> Option<crate::schema::ir::unverified::chain::Chains> {
        self.project.protocol_chains(self.namespace, protocol)
    }
    fn reaches(&self, name: &str) -> bool {
        name.contains("::") && self.scope.frozen_elsewhere(name).is_some()
    }

    fn kind(&self, name: &str) -> Option<SymbolType> {
        self.declaring(name, |scope, name| {
            Some(match declaration_of(scope.declarations, name)? {
                Declaration::Const(_) => SymbolType::Constant,
                Declaration::Struct(_) => SymbolType::Struct,
                Declaration::Enum(_) => SymbolType::Enum,
                Declaration::Protocol(_) => SymbolType::Protocol,
                Declaration::Error(_) => SymbolType::Error,
                Declaration::Validator(_) => SymbolType::Validator,
                Declaration::TypeAlias(_) => SymbolType::TypeAlias,
                _ => return None,
            })
        })
    }

    fn validator_targets(&self, name: &str) -> Option<Vec<TypeRef>> {
        self.declaring(name, declared_validator_targets)
    }

    fn alias_target(&self, name: &str) -> Option<TypeRef> {
        self.declaring(name, declared_alias_target)
    }

    fn validator_properties(&self, name: &str) -> Option<Vec<FrozenUnit>> {
        self.declaring(name, declared_validator_properties)
    }

    fn carries_data(&self, name: &str) -> Option<bool> {
        self.declaring(name, |scope, name| {
            Some(DeclaredData { answers: Answers::new() }.named(scope, name))
        })
    }

    fn constant(&self, name: &str) -> Option<ResolvedConstant> {
        self.declaring(name, |scope, name| constant_in(scope.declarations, Some(scope), name, 0))
    }
}

/// How many constants in a row are followed: a cycle, reported where it is
/// declared, ends here.
const MAX_CONSTANTS: usize = 32;

/// The constant `name` names in a schema with these `declarations`: what its
/// `scope` says the name is, or for a schema on its own, one it declares. Its
/// value is followed through further constants the same way, each in the schema
/// that declares it. `None` when there's no such constant, or its value doesn't
/// come to one its type holds: that schema's own build says why.
fn constant_in(
    declarations: &[rust_sitter::Spanned<Declaration>],
    scope: Option<&Scope>,
    name: &str,
    depth: usize,
) -> Option<ResolvedConstant> {
    let value = |scope: Option<&Scope>, declaration: &Declaration| match declaration {
        Declaration::Const(constant) if depth < MAX_CONSTANTS => {
            constant_value(constant, |next| constant_in(declarations, scope, next, depth + 1))
        }
        _ => None,
    };
    match scope {
        Some(scope) => scope.declared(name, |scope, declaration| value(Some(scope), declaration))?,
        None => value(None, declaration_of(declarations, name)?),
    }
}

/// The value of `constant`, `follow` answering for a constant it names.
fn constant_value(
    constant: &Const,
    follow: impl FnOnce(&str) -> Option<ResolvedConstant>,
) -> Option<ResolvedConstant> {
    let ty = TypeRef::from_grammar(constant.type_def()).as_primitive()?;
    let value = match Literal::from_grammar(constant.value()?)? {
        Literal::Reference(reference) => match primitive_bound(&reference) {
            Some(bound) => bound.ok()?,
            None => follow(&reference)?,
        },
        literal => ResolvedConstant { ty, value: literal_value(ty, &literal)? },
    };
    fits(ty, &value).then_some(ResolvedConstant { ty, value: value.value })
}

/// The size a constant named as an array's length or maximum stands for
/// (`char[max MAX_NAME]`, core#98), written in a schema with these
/// `declarations`: what `scope` says the name is, or for a schema on its own,
/// one it declares. `None` unless it's an unsigned integer constant whose
/// value comes to a size; the build says why.
pub fn size_constant(
    declarations: &[rust_sitter::Spanned<Declaration>],
    scope: Option<&Scope>,
    name: &str,
) -> Option<u64> {
    use crate::schema::ir::frozen::types::PrimitiveType as P;
    use crate::schema::ir::validation::constants::ConstantValue;
    let resolved = match primitive_bound(name) {
        // An integer type's bound: `char[max u16::MAX]`.
        Some(bound) => bound.ok()?,
        None => constant_in(declarations, scope, name, 0)?,
    };
    match (resolved.ty, resolved.value) {
        (P::U8 | P::U16 | P::U32 | P::U64, ConstantValue::Integer(n)) => u64::try_from(n).ok(),
        _ => None,
    }
}

/// [`carries_data`] for a type declared in another schema, read from its
/// declarations and on through what they name in further schemas. Answers are
/// keyed by `namespace::Name`, so a cycle through several schemas ends the
/// same way one inside a schema does.
struct DeclaredData {
    answers: Answers,
}

impl DeclaredData {
    /// Whether the type `name`, written in the schema `scope` is of, carries
    /// data. One that nothing declares does.
    fn named(&mut self, scope: &Scope, name: &str) -> bool {
        let Some((namespace, declared)) = scope.resolve(name).ok().and_then(|found| found.target) else {
            return true;
        };
        let key = format!("{}::{declared}", namespace.join("::"));
        match self.answers.get(&key) {
            Some(Some(known)) => return *known,
            Some(None) => return true,
            None => {}
        }
        self.answers.insert(key.clone(), None);
        let answer = scope
            .declared(name, |scope, declaration| {
                // A size is at least 1, whichever constant it names.
                let mut carries = |ty: &Type| {
                    let ty = TypeRef::from_grammar_sized(ty, &|_| Some(1));
                    carries_data(&ty, &mut |name| self.named(scope, name))
                };
                match declaration {
                    Declaration::Struct(s) => s
                        .fields()
                        .iter()
                        .any(|field| field.value.optional() || carries(field.value.field_type())),
                    Declaration::TypeAlias(alias) => carries(alias.target_type()),
                    _ => true,
                }
            })
            .unwrap_or(true);
        self.answers.insert(key, Some(answer));
        answer
    }
}

/// All top-level symbol (struct/enum/protocol/const/type-alias) names a
/// schema declares. Used to expand whole-namespace/glob `use` imports into
/// per-symbol `FrozenUnit::Import`s, so field types written as `ns::Symbol`
/// after such an import can actually be found by validation.
pub fn declared_symbol_names(schema_context: &SchemaContext) -> Vec<String> {
    schema_context
        .declarations
        .iter()
        .filter_map(|decl| match &decl.value {
            Declaration::Struct(s) => Some(s.name.text.clone()),
            Declaration::Enum(e) => Some(e.name.text.clone()),
            Declaration::Protocol(p) => Some(p.name.text.clone()),
            Declaration::Const(c) => Some(c.name.text.clone()),
            Declaration::TypeAlias(t) => Some(t.name.text.clone()),
            _ => None,
        })
        .collect()
}

/// The error for a `std::` path no std schema matches, with the closest std
/// namespace when there's one (`std::htp::Request` → `std::http`).
fn unknown_std_path(path: &[String]) -> String {
    if stdlib::config_schemas().any(|(namespace, _)| path.starts_with(&namespace)) {
        return format!("'{}' is for `config.idp` to name: it's never sent, so a schema can't use it", path.join("::"));
    }

    let mut context = format!("std has no schema matching '{}'", path.join("::"));
    let written = path.iter().take(2).cloned().collect::<Vec<_>>().join("::");
    let namespaces: BTreeSet<String> = stdlib::schemas()
        .map(|(namespace, _)| namespace.iter().take(2).cloned().collect::<Vec<_>>().join("::"))
        .collect();
    if let Some(suggestion) = closest(&written, namespaces.iter().map(String::as_str)) {
        context.push_str(&format!(" - did you mean '{suggestion}'?"));
    }
    context
}

/// Every name a `use` can import from a schema: the type-level symbols
/// ([`declared_symbol_names`]) plus errors (`! Name` throws), validators and
/// settings.
pub(crate) fn importable_names(schema_context: &SchemaContext) -> Vec<String> {
    let mut names = declared_symbol_names(schema_context);
    names.extend(schema_context.declarations.iter().filter_map(|decl| match &decl.value {
        Declaration::Error(e) => Some(e.name.text.clone()),
        Declaration::Validator(v) => Some(v.name.text.clone()),
        // An unnamed settings block (`name: None`) applies implicitly to
        // its own file and isn't importable by name - `filter_map` drops
        // it naturally.
        Declaration::Settings(s) => s.name.as_ref().map(|n| n.text.clone()),
        _ => None,
    }));
    names
}

/// The first segment of a `use` path as written, when it is an absolute one:
/// `None` for a path that starts with `self`, `parent` or `package`, which is
/// relative. A bare path's first segment is `std`, a dependency's name, or
/// (the error [`BARE_OWN_SCHEMA_PATH`]) one of the package's own schemas.
pub fn absolute_first_segment(use_path: &UsePath) -> Option<&str> {
    let first = use_path.split().0[0];
    (!is_prefix(first)).then_some(first)
}

/// Whether `parts` is a namespace that has no schema of its own: a
/// dependency's name or `std` on its own, or a directory of the project's
/// schemas (`billing`, with `billing::api` a schema).
pub(crate) fn is_namespace(
    project_context: &ProjectContext,
    dependencies: &HashSet<String>,
    parts: &[String],
) -> bool {
    if let [only] = parts {
        if only == stdlib::NAMESPACE || dependencies.contains(only) {
            return true;
        }
    }
    !parts.is_empty()
        && project_context.schema_contexts.iter().any(|schema| {
            let schema = schema.borrow();
            schema.namespace.len() > parts.len() && schema.namespace.starts_with(parts)
        })
}

/// A `use` path as it is written, without its alias.
fn written_path(use_path: &UsePath) -> String {
    let (path, names) = use_path.split();
    let path = path.join("::");
    match names.as_deref() {
        None => path,
        Some(["*"]) => format!("{path}::*"),
        Some(names) => format!("{path}::{{{}}}", names.join(", ")),
    }
}

/// The error for a bare path to one of the package's own schemas, with the
/// fix that writes `package::` in front of it. `span` is the `use`
/// declaration's, and `source` the schema's text: without it the error stands
/// without a fix. The fix is the whole of the rewrite: what the import brings
/// in is the schema's namespace, whichever path reached it, so a reference
/// written `models::Blob` after `use models` stays right after
/// `use package::models`.
fn bare_own_schema_path(
    use_path: &UsePath,
    first: &str,
    span: (usize, usize),
    source: Option<&str>,
) -> Diagnostic {
    let written = written_path(use_path);
    let write = format!("package::{written}");
    let diagnostic = Diagnostic::new(
        BARE_OWN_SCHEMA_PATH,
        format!("'{written}' is one of this package's own schemas, reached by a bare path"),
    )
    .with_context(format!(
        "an absolute path starts with `std` or a dependency's name; '{first}' is neither"
    ))
    .with_span(span)
    .with_help(format!(
        "write `{write}`: a package's own schemas are reached as `package::...`, `parent::...` or `self::...`"
    ));
    match own_path_fix(source, span, first, &format!("Write `{write}`"), "package::", 0) {
        Some(fix) => diagnostic.with_fix(fix),
        None => diagnostic,
    }
}

/// The error for a `use` path from `package`, `parent` or `self` that leads out
/// of the package ([`own_path`]), to what is `there` from the root. Where that
/// is something of `std`'s or a dependency's, it says to write the path without
/// its first word, with the fix that does. `span` and `source` are as in
/// [`bare_own_schema_path`].
fn path_out_of_the_package(
    project_context: &ProjectContext,
    dependencies: &HashSet<String>,
    use_path: &UsePath,
    there: &[String],
    span: (usize, usize),
    source: Option<&str>,
) -> Diagnostic {
    let path = there.join("::");
    let diagnostic = Diagnostic::new(UNRESOLVED, "Unresolved import")
        .with_context(format!(
            "no schema in this package matches '{PACKAGE}::{path}'"
        ))
        .with_span(span);
    let named = there[0] == stdlib::NAMESPACE || dependencies.contains(&there[0]);
    let found = is_namespace(project_context, dependencies, there)
        || project_context
            .find_schema_by_import_namespace_parts(there)
            .is_some();
    let written = written_path(use_path);
    let Some((root, write)) = written.split_once("::").filter(|_| named && found) else {
        return diagnostic;
    };
    let diagnostic = diagnostic.with_help(format!(
        "write `{write}`: `package::...`, `parent::...` and `self::...` reach only this package's own schemas"
    ));
    let root = format!("{root}::");
    match own_path_fix(
        source,
        span,
        &root,
        &format!("Write `{write}`"),
        "",
        root.len(),
    ) {
        Some(fix) => diagnostic.with_fix(fix),
        None => diagnostic,
    }
}

/// Replacing the `replaced` bytes where the path of the `use` declaration at
/// `span` starts with `first` with `text` (inserting, for 0, as `package::` is
/// put in front of a bare path); `None` when `source` isn't there, or the
/// declaration isn't `use`, whitespace, and then `first`.
fn own_path_fix(
    source: Option<&str>,
    span: (usize, usize),
    first: &str,
    title: &str,
    text: &str,
    replaced: usize,
) -> Option<Fix> {
    let source = source?;
    let after_use = source.get(span.0..span.1)?.strip_prefix("use")?;
    let at = span.1 - after_use.trim_start().len();
    source
        .get(at..)?
        .starts_with(first)
        .then(|| Fix::replace(title, (at, at + replaced), text))
}

/// Every `use` in `declarations` that doesn't resolve, as validation
/// errors: a path no schema of the project matches (its own, or a
/// dependency's, merged under the dependency's name), or a named item the
/// matched schema doesn't declare. Run by the real build (`interpret_context`)
/// before a schema is compiled, so `comline package build` / `check` reject the import
/// instead of trusting it.
///
/// A path that starts with neither `self`, `parent`, `package`, `std` nor a
/// dependency's name, and reaches one of the package's own schemas, is the
/// error [`BARE_OWN_SCHEMA_PATH`], with a fix that writes `package::` in front
/// of it. A path that reaches nothing is `import::unresolved`, as it was, and
/// so is one from `package`, `parent` or `self` that would reach a schema of
/// another package: those reach the package's own.
///
/// A `std::` path is checked like any other: the build merges the std
/// schemas a package imports (see `package::stdlib`), and one that no std
/// schema matches gets a suggestion from std's namespaces.
///
/// A declared dependency with no schemas in this project is an unresolved
/// import too, but only with the `deps` feature. Without it nothing merges a
/// dependency, and the build refuses a package that declares one before it
/// gets here (see `package::build`); a caller that gets here some other way
/// has nothing to check the import against.
///
/// Passes, because there is nothing to check it against: every `use` in a
/// dependency's own schemas (`current_namespace` under a dependency's name).
/// Those resolve against the dependency itself, and were checked when it was
/// compiled on its own during resolution. The same goes for std's own
/// schemas, which core's tests compile. A package's own schema can't be named
/// like a dependency or `std`, so this namespace is never one of its own (the
/// build rejects that before it gets here).
pub fn check_imports(
    declarations: &[rust_sitter::Spanned<Declaration>],
    current_namespace: &[String],
    project_context: &ProjectContext,
) -> Result<(), Vec<Diagnostic>> {
    let dependencies: HashSet<String> =
        DependencyConfig::parse_dependencies(&project_context.config.assignments)
            .map(|deps| deps.into_keys().collect())
            .unwrap_or_default();

    if current_namespace
        .first()
        .is_some_and(|first| dependencies.contains(first) || first == stdlib::NAMESPACE)
    {
        return Ok(());
    }

    // The first namespace segment of every schema in the project.
    let top_level: BTreeSet<String> = project_context
        .schema_contexts
        .iter()
        .filter_map(|schema| schema.borrow().namespace.first().cloned())
        .collect();

    let mut errors = Vec::new();

    // The schema's text, for the fix a bare path to an own schema carries.
    let source: Option<String> = project_context
        .schema_contexts
        .iter()
        .find(|schema| schema.borrow().namespace == current_namespace)
        .and_then(|schema| {
            schema.borrow().codemap.files().first().map(|file| file.contents().to_string())
        });

    for decl in declarations {
        let Declaration::Use(use_stmt) = &decl.value else {
            continue;
        };
        let unresolved = |context: String| Diagnostic { code: UNRESOLVED, help: None, secondary: None, severity_override: None, fix: None, unit: None, notes: vec![],
            message: "Unresolved import".to_string(),
            context,
            span: Some(decl.span),
        };

        let target = resolve_use_to_schema(project_context, current_namespace, &use_stmt.path);
        let first = target.resolved.absolute_namespace.first().map(String::as_str).unwrap_or_default();

        let Some(schema) = &target.schema else {
            // From `package`, `parent` or `self`, and out of the package.
            if first == PACKAGE {
                errors.push(path_out_of_the_package(
                    project_context,
                    &dependencies,
                    &use_stmt.path,
                    &target.resolved.absolute_namespace[1..],
                    decl.span,
                    source.as_deref(),
                ));
                continue;
            }

            // Only a build that can't merge dependencies at all has nothing
            // to check this against; with `deps`, a dependency with no
            // schemas here is an unresolved import like any other.
            if !cfg!(feature = "deps") && dependencies.contains(first) && !top_level.contains(first) {
                continue;
            }

            // A namespace with no schema of its own brings its name into
            // scope, to qualify with (core#290): a dependency's name or `std`
            // on its own, or a directory of schemas (`use package::billing`).
            // A directory reached by a bare path is the same error as a schema.
            if target.resolved.symbols.is_empty()
                && is_namespace(project_context, &dependencies, &target.resolved.absolute_namespace)
            {
                if let Some(written) = absolute_first_segment(&use_stmt.path) {
                    if written != stdlib::NAMESPACE && !dependencies.contains(written) {
                        errors.push(bare_own_schema_path(&use_stmt.path, written, decl.span, source.as_deref()));
                    }
                }
                continue;
            }

            if first == stdlib::NAMESPACE {
                errors.push(unresolved(unknown_std_path(&target.resolved.absolute_namespace)));
                continue;
            }

            let mut context = format!(
                "no schema in this package or its dependencies matches '{}'",
                target.resolved.absolute_namespace.join("::")
            );
            let mut fix = None;
            if !top_level.contains(first) && !dependencies.contains(first) {
                let known = top_level.iter().chain(&dependencies).map(String::as_str);
                if let Some(suggestion) = closest(first, known) {
                    // One of the package's own schemas is reached through
                    // `package::`, so that is what is suggested (core#286); a
                    // dependency's name and `std` are absolute as they are.
                    let own = top_level.contains(&suggestion)
                        && !dependencies.contains(&suggestion)
                        && suggestion != stdlib::NAMESPACE
                        && absolute_first_segment(&use_stmt.path) == Some(first);
                    if own {
                        let written = written_path(&use_stmt.path);
                        let corrected = format!("package::{suggestion}{}", &written[first.len()..]);
                        context.push_str(&format!(" - did you mean '{corrected}'?"));
                        fix = own_path_fix(
                            source.as_deref(),
                            decl.span,
                            first,
                            &format!("Write `{corrected}`"),
                            &format!("package::{suggestion}"),
                            first.len(),
                        );
                    } else {
                        context.push_str(&format!(" - did you mean '{suggestion}'?"));
                    }
                }
            }
            let mut diagnostic = unresolved(context);
            diagnostic.fix = fix;
            errors.push(diagnostic);
            continue;
        };

        // A package one of the dependencies depends on, which this package
        // doesn't declare (core#345): its schemas are here for theirs.
        let transitive = match &schema.borrow().provenance {
            crate::schema::ir::provenance::Provenance::Dependency(package) if !dependencies.contains(package) => {
                Some(package.clone())
            }
            _ => None,
        };
        if let Some(package) = transitive {
            let mut diagnostic = unresolved(format!(
                "`{package}` isn't a dependency of this package, only of one of its dependencies"
            ));
            diagnostic.help = Some(format!("declare `{package}` in config.idp to use it here"));
            errors.push(diagnostic);
            continue;
        }

        // A path that starts with neither `std` nor a dependency's name, and
        // reaches one of the package's own schemas: those are only reached
        // through `package::`, `parent::` or `self::`.
        if let Some(written) = absolute_first_segment(&use_stmt.path) {
            if written != stdlib::NAMESPACE && !dependencies.contains(written) {
                errors.push(bare_own_schema_path(&use_stmt.path, written, decl.span, source.as_deref()));
                continue;
            }
        }

        let schema = schema.borrow();
        let named: Vec<String> = if target.resolved.symbols == ["*"] {
            vec![]
        } else if !target.resolved.symbols.is_empty() {
            target.resolved.symbols.clone()
        } else if target.remaining.is_empty() {
            vec![]
        } else {
            vec![target.remaining.join("::")]
        };

        let declared = importable_names(&schema);
        for name in named.iter().filter(|name| !declared.contains(name)) {
            let mut context = format!("schema '{}' doesn't declare '{name}'", schema.namespace_joined());
            if let Some(suggestion) = closest(name, declared.iter().map(String::as_str)) {
                context.push_str(&format!(" - did you mean '{suggestion}'?"));
            }
            errors.push(unresolved(context));
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::idl::grammar;

    fn parse_use_path(source: &str) -> UsePath {
        let document = grammar::parse(source).expect("use statement should parse");
        let Declaration::Use(use_stmt) = &document.0[0].value else {
            panic!("expected a Use declaration, got {:?}", document.0[0]);
        };
        use_stmt.path.clone()
    }

    #[test]
    fn a_path_is_read_from_the_schema_that_writes_it() {
        let here = ["app", "users", "models"].map(String::from);
        let cases = [
            ("types::User", "types::User", ""),
            ("types::*", "types", "*"),
            ("types::{User, Post}", "types", "User Post"),
            // `std`'s schemas are merged in under `std`, so it is as any other.
            ("std::http::Request", "std::http::Request", ""),
            ("self::Profile", "app::users::models::Profile", ""),
            ("self::nested::{Profile, Avatar}", "app::users::models::nested", "Profile Avatar"),
            ("self::*", "app::users::models", "*"),
            ("self::{A}", "app::users::models", "A"),
            ("parent::common", "app::users::common", ""),
            ("parent::common::*", "app::users::common", "*"),
            ("parent::common::{Error, Other}", "app::users::common", "Error Other"),
            ("parent::*", "app::users", "*"),
            ("parent::{Error, Page}", "app::users", "Error Page"),
            ("package::types::User", "types::User", ""),
            ("package::types::*", "types", "*"),
            ("package::*", "", "*"),
            ("package::{A, B, C}", "", "A B C"),
        ];
        for (written, path, names) in cases {
            let use_path = parse_use_path(&format!("use {written}"));
            let resolved = resolve_path(&use_path, &here, None);
            assert_eq!(resolved.absolute_namespace.join("::"), path, "{written}");
            assert_eq!(resolved.symbols.join(" "), names, "{written}");
            assert_eq!(written_path(&use_path), written);
        }
        // A dependency's schemas are under its name, and so is what it writes.
        let there = resolve_path(&parse_use_path("use package::types::User"), &here, Some("app"));
        assert_eq!(there.absolute_namespace.join("::"), "app::types::User");
    }

    /// A prefix with a segment after it is still one path: `parent::Error`
    /// imports an item, only `parent::*` / `parent::{..}` use the new forms.
    #[test]
    fn a_prefix_followed_by_a_segment_still_parses_as_before() {
        assert!(matches!(parse_use_path("use parent::Error"), UsePath::Absolute(_)));
        assert!(matches!(parse_use_path("use parent::common::*"), UsePath::Glob(_)));
        assert!(matches!(parse_use_path("use parent::common::{Error}"), UsePath::Multi(_)));
        assert!(matches!(parse_use_path("use parent::*"), UsePath::RelativeGlob(_)));
        assert!(matches!(parse_use_path("use parent::{Error}"), UsePath::RelativeMulti(_)));
    }
}
