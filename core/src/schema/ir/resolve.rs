//! What a name written in a schema names: one rule for the validator, `compat`,
//! the sizer and the comparison of two versions, so they can't disagree about
//! it (core#289, core#392).
//!
//! A name is resolved in the schema it is written in, by what the schema
//! holds and nothing else:
//!
//! 1. a declaration of the schema itself, by its bare name;
//! 2. a `use` of the schema: the name it brings in (its alias, else the last
//!    segment of its path), or a qualified path that is its path exactly. Of
//!    several, the `use` of the item is the one ([`Import::in_order`]);
//! 3. a qualified name, which is a path from the package's root: the schema
//!    of that namespace, and its declaration.
//!
//! There is no suffix match and no taking the first schema that declares the
//! name: two schemas that declare `User` are told apart by which of them the
//! schema imports, or by the path it writes. A name that nothing in the
//! schema brings in is an [`Unresolved`], which a caller that already
//! validated the schema takes for an internal error.
//!
//! A qualified name is a path because the compiler froze it as one (core#290):
//! a qualified reference starts with a name a `use` brought into scope, or
//! with a root (`package`, `parent`, `self`, `std`, a dependency's name), and is
//! frozen as the path it resolved to, whichever it was written with. So
//! `api::Invoice` after `use package::billing::api`, an alias's `b::Invoice`
//! and a full `package::billing::api::Invoice` are all
//! `billing::api::Invoice` here. Which names a schema may write is the
//! compiler's rule, `compiler::references`, which refused the others before
//! anything was frozen. This module reads what was frozen, including what an
//! older compiler froze (a dependency's schemas, written when a whole-namespace
//! `use` brought in every name of the schema, are frozen with one import for
//! each), so it is the wider of the two: a name it takes is not always one the
//! compiler would let a schema write now.
//!
//! The frozen IR holds what this needs: a schema's units are its declarations
//! and its `Import`s, each import's path resolved to `namespace::Name` (and the
//! namespace of a whole-namespace `use`, a glob's `*`, and every name either
//! brings in, one import each).
//!
//! The validator sees one schema at a time, so it asks only what a `use` of
//! the schema brings in ([`Import::brings`]); [`Resolver`] goes on to the
//! declaration, among the schemas it is given: a type's ([`Resolver::resolve`])
//! or any other ([`Resolver::find`]).

use std::collections::{HashMap, HashSet};

use crate::schema::ir::frozen::unit::{schema_namespace, FrozenUnit, Span};
use crate::schema::ir::frozen::unit_items;

/// One `use` of a schema, as the IR freezes it: the path it resolved to and
/// the alias it was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Import<'a> {
    pub path: &'a str,
    pub alias: Option<&'a str>,
}

impl<'a> Import<'a> {
    /// The import `unit` is, if it is one.
    pub fn of(unit: &'a FrozenUnit) -> Option<Self> {
        match unit {
            FrozenUnit::Import(unit_items::Import { path, alias, .. }) => Some(Import {
                path,
                alias: alias.as_deref(),
            }),
            _ => None,
        }
    }

    /// The imports of the schema `units`, in the order a bare name is looked
    /// for among them: those a `use` writes out, then those of a `*`, then
    /// those of a whole-schema `use`.
    ///
    /// The last two are frozen as the `use` itself followed by one import for
    /// each name the schema has, all at the place of the `use`. A `use` of the
    /// item goes before a `*`, as in the compiler's rule, and a whole-schema
    /// `use` brings in no bare name: only a schema frozen before that rule
    /// (core#290) has one that needs it.
    pub fn in_order(units: &'a [FrozenUnit]) -> Vec<Self> {
        let mut order: [Vec<Self>; 3] = Default::default();
        // The last `use` whose names can follow: its schema, its place, and
        // where in the order they go.
        let mut listing: Option<(&str, Span, usize)> = None;
        for unit in units {
            let FrozenUnit::Import(unit_items::Import { path, alias, span }) = unit else {
                continue;
            };
            let listed = listing.filter(|(schema, place, _)| {
                let within = path.rsplit_once("::").map(|(namespace, _)| namespace);
                place == span && within == Some(*schema)
            });
            let at = match (listed, path.strip_suffix("::*")) {
                (Some((_, _, at)), _) => at,
                (None, Some(schema)) => {
                    listing = Some((schema, *span, 1));
                    1
                }
                (None, None) => {
                    listing = Some((path, *span, 2));
                    0
                }
            };
            order[at].push(Import {
                path,
                alias: alias.as_deref(),
            });
        }
        order.concat()
    }

    /// The name it brings into scope on its own, Rust-style: its alias, else
    /// the last segment of its path. A path of one segment (a whole
    /// namespace) has none.
    pub fn bare(&self) -> Option<&'a str> {
        match self.alias {
            Some(alias) => Some(alias),
            None => self
                .path
                .rsplit("::")
                .next()
                .filter(|last| *last != self.path),
        }
    }

    /// Whether a name written in the schema is this import's: the name it
    /// brings in, or its path written out. Reading the frozen IR, so it takes
    /// what any compiler froze; the Rust model's rule for what a schema may
    /// write is `compiler::references`'s.
    pub fn brings(&self, name: &str) -> bool {
        self.bare() == Some(name) || self.path == name
    }
}

/// The name a declaration of a schema holds in its symbol table: any kind of
/// declaration, a re-export slot of another schema's error not being one.
pub fn declared_name(unit: &FrozenUnit) -> Option<&str> {
    match unit {
        FrozenUnit::Struct(unit_items::Struct { name, .. })
        | FrozenUnit::Enum(unit_items::Enum { name, .. })
        | FrozenUnit::Protocol(unit_items::Protocol { name, .. })
        | FrozenUnit::Constant(unit_items::Constant { name, .. })
        | FrozenUnit::Validator(unit_items::Validator { name, .. })
        | FrozenUnit::TypeAlias(unit_items::TypeAlias { name, .. })
        | FrozenUnit::Error(unit_items::Error {
            name,
            imported_from: None,
            ..
        }) => Some(name),
        _ => None,
    }
}

/// Whether a declaration can stand where a type is written.
pub fn is_type(unit: &FrozenUnit) -> bool {
    matches!(
        unit,
        FrozenUnit::Struct(_)
            | FrozenUnit::Enum(_)
            | FrozenUnit::TypeAlias(_)
            | FrozenUnit::Error(_)
    )
}

/// A declaration a name resolved to, and the schema it is declared in: where
/// the names in it are written.
#[derive(Debug, Clone, Copy)]
pub struct Found<'a> {
    /// The schema, as [`Resolver::scope_of`] numbers them.
    pub schema: usize,
    pub unit: &'a FrozenUnit,
}

/// Why a name resolved to no declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unresolved {
    /// Nothing the schema declares and no `use` of it brings the name in, and
    /// it is no path.
    NotInScope,
    /// The name is a path (a `use`'s, or a qualified name's) into a schema
    /// that wasn't given: a dependency's own dependency, which what a
    /// dependency publishes doesn't hold.
    NotLoaded(String),
    /// It is declared (or brought in), but isn't of the kind looked for: for a
    /// type, a protocol, a constant, a validator, a namespace.
    WrongKind,
    /// The path is into a schema that declares nothing of the name.
    NotDeclared(String),
}

/// The schemas a name can be resolved among, each as its units: the
/// declarations and the `use`s of each, and where each begins.
pub struct Resolver<'a> {
    schemas: Vec<Schema<'a>>,
    by_namespace: HashMap<&'a str, usize>,
    roots: HashSet<String>,
}

/// One schema, as far as a name in it goes.
struct Schema<'a> {
    namespace: &'a str,
    /// The package whose schema this is, where it isn't the one being
    /// compiled: its `use`s name the schemas of its own package without it.
    package: Option<&'a str>,
    /// Its `use`s, by precedence ([`Import::in_order`]).
    imports: Vec<Import<'a>>,
    /// The same, by each name one [brings in](Import::brings).
    brought: HashMap<&'a str, Vec<Import<'a>>>,
    declared: HashMap<&'a str, &'a FrozenUnit>,
}

impl<'a> Schema<'a> {
    /// What the name `name`, written in this schema, points at on its own:
    /// one of its declarations, the path a `use` of it brings in, or, for a
    /// qualified name no `use` is the path of, the path it is. `None` for a
    /// bare name that none of those is.
    fn reach(&self, name: &str) -> Option<Reach<'a, '_>> {
        if let Some(unit) = self.declared.get(name) {
            return Some(Reach::Declared(unit));
        }
        if let Some(imports) = self.brought.get(name) {
            return Some(Reach::Imported(imports));
        }
        name.contains("::").then_some(Reach::Path)
    }
}

/// What a name points at, before the declaration is found.
enum Reach<'a, 's> {
    Declared(&'a FrozenUnit),
    /// Each `use` that brings it in, by precedence.
    Imported(&'s [Import<'a>]),
    /// A qualified name, which is the path of its declaration from the
    /// package's root.
    Path,
}

impl<'a> Resolver<'a> {
    /// The resolver among `schemas` (each starting with its `Namespace` unit,
    /// as the frozen IR keeps them). `packages` are the names the schemas of
    /// other packages begin with (a dependency's, `std`): what the `use`s of
    /// one of those schemas mean is in its own package.
    pub fn new(
        schemas: impl IntoIterator<Item = &'a [FrozenUnit]>,
        packages: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        let roots: HashSet<String> = packages.into_iter().map(Into::into).collect();
        let schemas: Vec<Schema<'a>> = schemas
            .into_iter()
            .map(|units| {
                let namespace = schema_namespace(units).unwrap_or("");
                // As in `Provenance::of_namespace`: of at least two segments.
                let package = namespace
                    .split_once("::")
                    .map(|(first, _)| first)
                    .filter(|first| roots.contains(*first));
                let mut declared = HashMap::new();
                for unit in units {
                    if let Some(name) = declared_name(unit) {
                        declared.entry(name).or_insert(unit);
                    }
                }
                let imports = Import::in_order(units);
                let mut brought: HashMap<&str, Vec<Import>> = HashMap::new();
                for import in &imports {
                    let bare = import.bare().filter(|bare| *bare != import.path);
                    for name in bare.into_iter().chain([import.path]) {
                        brought.entry(name).or_default().push(*import);
                    }
                }
                Schema {
                    namespace,
                    package,
                    imports,
                    brought,
                    declared,
                }
            })
            .collect();
        let mut by_namespace = HashMap::new();
        for (at, schema) in schemas.iter().enumerate() {
            by_namespace.entry(schema.namespace).or_insert(at);
        }
        Resolver {
            schemas,
            by_namespace,
            roots,
        }
    }

    /// The schema whose namespace is `namespace` (`api`, `billing::api`).
    pub fn scope_of(&self, namespace: &str) -> Option<usize> {
        self.by_namespace.get(namespace).copied()
    }

    /// The namespace of the schema `at`.
    pub fn namespace(&self, at: usize) -> &'a str {
        self.schemas[at].namespace
    }

    /// Whether the schema `at` is another package's, a dependency's or
    /// `std`'s.
    pub fn is_other_package(&self, at: usize) -> bool {
        self.schemas[at].package.is_some()
    }

    /// Every declaration of every schema.
    pub fn declarations(&self) -> impl Iterator<Item = Found<'a>> + '_ {
        self.schemas.iter().enumerate().flat_map(|(schema, units)| {
            units.declared.values().map(move |unit| Found { schema, unit: *unit })
        })
    }

    /// The type `name` names, written in the schema `from`: the one the
    /// validator accepted it for.
    pub fn resolve(&self, from: usize, name: &str) -> Result<Found<'a>, Unresolved> {
        self.look_up(&self.schemas[from], from, name, is_type)
    }

    /// The declaration `name` names, written in the schema `from`, of a kind
    /// `wanted` takes: [`Self::resolve`] for any kind, and in any form a
    /// compiler has frozen a name in. A version is read long after the
    /// compiler that froze it, and before core#391 one froze a constant's and
    /// a validator's qualified name as written: `nested::DEEP` after `use
    /// package::far::nested`.
    pub fn find(
        &self,
        from: usize,
        name: &str,
        wanted: fn(&FrozenUnit) -> bool,
    ) -> Result<Found<'a>, Unresolved> {
        let schema = &self.schemas[from];
        self.look_up(schema, from, name, wanted).or_else(|why| {
            let located = |path: String| self.locate(schema, &path, wanted).ok();
            let imports = || schema.imports.iter();
            let found = match name.split_once("::") {
                Some((first, rest)) => imports()
                    .filter(|import| import.bare() == Some(first))
                    .find_map(|import| located(format!("{}::{rest}", import.path))),
                // The names a `*` and a whole-schema `use` are frozen with
                // leave out errors and validators.
                None => imports()
                    .filter_map(|import| import.path.strip_suffix("::*"))
                    .chain(imports().map(|import| import.path))
                    .find_map(|namespace| located(format!("{namespace}::{name}"))),
            };
            found.ok_or(why)
        })
    }

    /// The error `error`, which the schema `from` holds, as it is declared, and
    /// the schema that declares it. Of another schema's error that it throws,
    /// `from` holds a copy: its names are written for `from`, or before core#391
    /// for the declaring schema, and nothing says which. The copy itself where
    /// that schema isn't given.
    pub fn declared_error<'e>(
        &self,
        from: usize,
        error: &'e unit_items::Error,
    ) -> (usize, &'e unit_items::Error)
    where
        'a: 'e,
    {
        let declared = error.imported_from.as_ref().and_then(|namespace| {
            let schema = self.schema_at(&self.schemas[from], namespace)?;
            match self.schemas[schema].declared.get(error.name.as_str())? {
                FrozenUnit::Error(declared) => Some((schema, declared)),
                _ => None,
            }
        });
        declared.unwrap_or((from, error))
    }

    fn look_up(
        &self,
        schema: &Schema<'a>,
        from: usize,
        name: &str,
        wanted: fn(&FrozenUnit) -> bool,
    ) -> Result<Found<'a>, Unresolved> {
        match schema.reach(name).ok_or(Unresolved::NotInScope)? {
            Reach::Declared(unit) if wanted(unit) => Ok(Found { schema: from, unit }),
            Reach::Declared(_) => Err(Unresolved::WrongKind),
            Reach::Path => self.locate(schema, name, wanted),
            // The first of the `use`s that brings the name in and leads to a
            // declaration; where none does, why the first didn't.
            Reach::Imported(imports) => {
                let mut first = None;
                for import in imports {
                    match self.locate(schema, import.path, wanted) {
                        Ok(found) => return Ok(found),
                        Err(why) => {
                            first.get_or_insert(why);
                        }
                    }
                }
                Err(first.unwrap_or(Unresolved::NotInScope))
            }
        }
    }

    /// The declaration the path `namespace::Name` of a `use` in `schema`
    /// names, of a kind `wanted` takes.
    fn locate(
        &self,
        schema: &Schema<'a>,
        path: &str,
        wanted: fn(&FrozenUnit) -> bool,
    ) -> Result<Found<'a>, Unresolved> {
        let Some((namespace, name)) = path.rsplit_once("::") else {
            return Err(Unresolved::WrongKind);
        };
        let at = self
            .schema_at(schema, namespace)
            .ok_or_else(|| Unresolved::NotLoaded(path.to_string()))?;
        match self.schemas[at].declared.get(name) {
            Some(unit) if wanted(unit) => Ok(Found { schema: at, unit }),
            Some(_) => Err(Unresolved::WrongKind),
            None => Err(Unresolved::NotDeclared(path.to_string())),
        }
    }

    /// The schema `schema` means by the path `namespace`.
    fn schema_at(&self, schema: &Schema<'a>, namespace: &str) -> Option<usize> {
        let Some(package) = schema.package else {
            return self.scope_of(namespace);
        };
        // A path in another package is written as that package does: its own
        // schemas' first, then std and the other packages'.
        self.scope_of(&format!("{package}::{namespace}")).or_else(|| {
            let first = namespace.split("::").next().unwrap_or(namespace);
            self.roots.contains(first).then(|| self.scope_of(namespace)).flatten()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(name: &str) -> FrozenUnit {
        FrozenUnit::Struct(unit_items::Struct {
            docstring: None,
            parameters: vec![],
            name: name.to_string(),
            fields: vec![],
            span: (0, 0),
        })
    }

    fn constant(name: &str) -> FrozenUnit {
        FrozenUnit::Constant(unit_items::Constant {
            docstring: None,
            name: name.to_string(),
            ty: crate::schema::ir::frozen::types::TypeRef::Unit,
            value: None,
            span: (0, 0),
        })
    }

    /// An error of the schema, or the copy of the one the schema `from` declares.
    fn error(name: &str, from: Option<&str>) -> FrozenUnit {
        FrozenUnit::Error(unit_items::Error {
            docstring: None,
            parameters: vec![],
            ordinal: 0,
            imported_from: from.map(str::to_string),
            name: name.to_string(),
            message: String::new(),
            fields: vec![],
            span: None,
            message_span: None,
            uninterpolated: vec![],
        })
    }

    fn import(path: &str, alias: Option<&str>) -> FrozenUnit {
        import_at(0, path, alias)
    }

    /// An import of the `use` at `at`.
    fn import_at(at: usize, path: &str, alias: Option<&str>) -> FrozenUnit {
        FrozenUnit::Import(unit_items::Import { path: path.to_string(), alias: alias.map(str::to_string), span: (at, at + 1) })
    }

    fn schema(namespace: &str, mut units: Vec<FrozenUnit>) -> Vec<FrozenUnit> {
        units.insert(0, FrozenUnit::Namespace(namespace.to_string()));
        units
    }

    /// The namespace of the schema a name resolves to, or why it doesn't.
    fn namespace_of<'a>(
        resolver: &Resolver<'a>,
        schemas: &'a [Vec<FrozenUnit>],
        from: &str,
        name: &str,
    ) -> Result<&'a str, Unresolved> {
        let from = resolver.scope_of(from).unwrap();
        let found = resolver.resolve(from, name)?;
        Ok(schema_namespace(&schemas[found.schema]).unwrap())
    }

    #[test]
    fn a_name_is_what_the_schema_declares_or_imports() {
        let schemas = vec![
            schema("v1::api", vec![unit("User")]),
            schema("v2::api", vec![unit("User")]),
            schema(
                "app",
                vec![
                    import("v2::api::User", None),
                    import("v1::api::User", Some("Old")),
                    unit("Own"),
                ],
            ),
        ];
        let resolver = Resolver::new(schemas.iter().map(Vec::as_slice), Vec::<String>::new());
        let at = |name| namespace_of(&resolver, &schemas, "app", name);
        assert_eq!(at("User"), Ok("v2::api"), "bare");
        assert_eq!(at("Old"), Ok("v1::api"), "aliased");
        assert_eq!(at("v2::api::User"), Ok("v2::api"), "qualified");
        assert_eq!(
            at("v1::api::User"),
            Ok("v1::api"),
            "qualified, the path of an aliased import"
        );
        assert_eq!(at("Own"), Ok("app"), "its own");
    }

    #[test]
    fn nothing_is_matched_by_suffix_or_taken_first() {
        let schemas = vec![
            schema("rapi", vec![unit("User")]),
            schema("v1::api", vec![unit("User")]),
            schema(
                "app",
                vec![import("api::User", None), import("v1::other::Item", None)],
            ),
        ];
        let resolver = Resolver::new(schemas.iter().map(Vec::as_slice), Vec::<String>::new());
        let at = |name| namespace_of(&resolver, &schemas, "app", name);
        // `api::User` is a path no schema has: not `rapi`'s, not `v1::api`'s.
        assert_eq!(at("User"), Err(Unresolved::NotLoaded("api::User".into())));
        assert_eq!(
            at("api::User"),
            Err(Unresolved::NotLoaded("api::User".into()))
        );
        // A full path is the schema of that namespace, which an import of
        // the schema isn't needed for: `v1::api`, not `rapi` or `api`.
        assert_eq!(at("v1::api::User"), Ok("v1::api"));
        assert_eq!(at("rapi::User"), Ok("rapi"));
        // A bare name that nothing brings in is not in scope, whatever
        // declares it.
        assert_eq!(at("Other"), Err(Unresolved::NotInScope));
        assert_eq!(at("api"), Err(Unresolved::NotInScope));
    }

    /// A schema that declares what a `use` of it brings in is one the compiler
    /// refuses (`reference::defined-twice`, core#290), so it is never frozen.
    /// A resolver handed one anyway (a dependency's IR from before the rule)
    /// reads the declaration: the name is the schema's own.
    #[test]
    fn a_declaration_is_preferred_to_an_import_of_its_name() {
        let schemas = vec![
            schema("other", vec![unit("User")]),
            schema("app", vec![import("other::User", None), unit("User")]),
        ];
        let resolver = Resolver::new(schemas.iter().map(Vec::as_slice), Vec::<String>::new());
        assert_eq!(namespace_of(&resolver, &schemas, "app", "User"), Ok("app"));
    }

    #[test]
    fn a_qualified_name_is_the_path_it_is() {
        let schemas = vec![
            schema("billing::api", vec![unit("Invoice")]),
            schema("archive", vec![unit("Invoice")]),
            // Frozen as `billing::api::Invoice` whichever way it was written:
            // after `use package::billing::api` as `api::Invoice`, after
            // `use package::billing` as `billing::api::Invoice`, as
            // `package::billing::api::Invoice` with no `use`, or `b::Invoice`.
            schema("app", vec![import("billing::api", None), unit("Own")]),
        ];
        let resolver = Resolver::new(schemas.iter().map(Vec::as_slice), Vec::<String>::new());
        let at = |name| namespace_of(&resolver, &schemas, "app", name);
        assert_eq!(at("billing::api::Invoice"), Ok("billing::api"));
        assert_eq!(at("archive::Invoice"), Ok("archive"), "no import of it");
        assert_eq!(
            at("billing::api::Gone"),
            Err(Unresolved::NotDeclared("billing::api::Gone".into()))
        );
        assert_eq!(
            at("billing::nowhere::Invoice"),
            Err(Unresolved::NotLoaded("billing::nowhere::Invoice".into()))
        );
        // A bare name is still what the schema declares or imports, nothing else.
        assert_eq!(at("Invoice"), Err(Unresolved::NotInScope));
    }

    #[test]
    fn what_is_no_type_is_said_so() {
        let schemas = vec![
            schema("limits", vec![constant("LIMIT")]),
            schema(
                "app",
                vec![
                    import("limits::LIMIT", None),
                    import("limits", None),
                    import("limits::Gone", None),
                ],
            ),
        ];
        let resolver = Resolver::new(schemas.iter().map(Vec::as_slice), Vec::<String>::new());
        let at = |name| namespace_of(&resolver, &schemas, "app", name);
        assert_eq!(at("LIMIT"), Err(Unresolved::WrongKind));
        assert_eq!(
            at("Gone"),
            Err(Unresolved::NotDeclared("limits::Gone".into()))
        );
        assert_eq!(at("limits"), Err(Unresolved::WrongKind));
    }

    #[test]
    fn another_schemas_error_is_read_where_it_is_declared() {
        let copy = || error("Failed", Some("common"));
        let schemas = vec![
            schema("common", vec![error("Failed", None)]),
            schema("api", vec![copy(), error("Gone", Some("nowhere")), error("Own", None)]),
            // A dependency's says what the schema is called in its own package.
            schema("p0::common", vec![error("Failed", None)]),
            schema("p0::api", vec![copy()]),
        ];
        let resolver = Resolver::new(schemas.iter().map(Vec::as_slice), ["p0"]);
        let declared = |schema: &str, at: usize| {
            let from = resolver.scope_of(schema).unwrap();
            let FrozenUnit::Error(error) = &schemas[from][at] else { panic!("an error") };
            let (schema, error) = resolver.declared_error(from, error);
            (resolver.namespace(schema), error.imported_from.is_some())
        };
        assert_eq!(declared("api", 1), ("common", false));
        assert_eq!(declared("api", 2), ("api", true), "a schema that isn't given");
        assert_eq!(declared("api", 3), ("api", false), "its own");
        assert_eq!(declared("p0::api", 1), ("p0::common", false));

        // A copy is no declaration of the schema.
        let mut declared: Vec<(&str, &str)> = resolver
            .declarations()
            .map(|found| (resolver.namespace(found.schema), declared_name(found.unit).unwrap()))
            .collect();
        declared.sort();
        assert_eq!(declared, [("api", "Own"), ("common", "Failed"), ("p0::common", "Failed")]);
    }

    #[test]
    fn a_dependencys_paths_are_its_packages() {
        let schemas = vec![
            // The consumer's own `s0`, with an `A` of its own.
            schema("s0", vec![unit("A")]),
            schema("p0::s0", vec![unit("A")]),
            schema(
                "p0::s1",
                vec![
                    import("s0::A", None),
                    import("std::http::Request", None),
                    import("base::Gone", None),
                ],
            ),
            schema("std::http", vec![unit("Request")]),
            // Named like the package, which a build refuses since core#256.
            schema("p0", vec![]),
        ];
        let resolver = Resolver::new(schemas.iter().map(Vec::as_slice), ["p0", "std"]);
        let at = |name| namespace_of(&resolver, &schemas, "p0::s1", name);
        assert_eq!(
            at("A"),
            Ok("p0::s0"),
            "its sibling, not the consumer's schema of the name"
        );
        assert_eq!(at("s0::A"), Ok("p0::s0"));
        assert_eq!(at("Request"), Ok("std::http"), "std, as written");
        // A package of its own that the consumer doesn't hold isn't guessed at.
        assert_eq!(at("Gone"), Err(Unresolved::NotLoaded("base::Gone".into())));
        assert!(resolver.is_other_package(resolver.scope_of("p0::s1").unwrap()));
        assert!(!resolver.is_other_package(resolver.scope_of("s0").unwrap()));
        assert!(!resolver.is_other_package(resolver.scope_of("p0").unwrap()));
    }

    #[test]
    fn an_item_its_use_names_goes_before_what_a_whole_schemas_lists() {
        let units = [
            // `use package::one`
            import_at(0, "one", None),
            import_at(0, "one::User", None),
            import_at(0, "one::Item", None),
            // `use package::two::*`
            import_at(1, "two::*", None),
            import_at(1, "two::User", None),
            import_at(1, "two::Item", None),
            // `use package::three::{User, Data}`
            import_at(2, "three::User", None),
            import_at(2, "three::Data", None),
            // `use package::four as f`, then `use package::four::Item`
            import_at(3, "four", Some("f")),
            import_at(3, "four::User", None),
            import_at(4, "four::Item", None),
            // `use package::one::User as Person`
            import_at(5, "one::User", Some("Person")),
        ];
        let written_out = ["one", "three::User", "three::Data", "four", "four::Item", "one::User"];
        let globs = ["two::*", "two::User", "two::Item"];
        let whole_schemas = ["one::User", "one::Item", "four::User"];
        let order = Import::in_order(&units);
        let paths: Vec<&str> = order.iter().map(|import| import.path).collect();
        assert_eq!(paths, [&written_out[..], &globs, &whole_schemas].concat());

        let schemas = ["one", "two", "three", "four"].map(|name| schema(name, vec![unit("User"), unit("Item")]));
        let schemas = [&schemas[..], &[schema("app", units.to_vec())]].concat();
        let resolver = Resolver::new(schemas.iter().map(Vec::as_slice), Vec::<String>::new());
        let at = |name| namespace_of(&resolver, &schemas, "app", name);
        assert_eq!(at("User"), Ok("three"));
        assert_eq!(at("Item"), Ok("four"));
        assert_eq!(at("Person"), Ok("one"));
    }

    #[test]
    fn a_name_of_any_kind_is_found_in_any_form_a_compiler_froze() {
        let schemas = vec![
            schema("far::nested", vec![constant("DEEP"), error("Failed", None)]),
            schema("whole", vec![import("far::nested", None), import("far::nested::DEEP", None)]),
            schema("directory", vec![import("far", None)]),
            schema("star", vec![import("far::nested::*", None), import("far::nested::DEEP", None)]),
            schema("other", vec![constant("OWN")]),
        ];
        let resolver = Resolver::new(schemas.iter().map(Vec::as_slice), Vec::<String>::new());
        let find = |from: &str, name: &str| {
            let found = resolver.find(resolver.scope_of(from).unwrap(), name, |_| true)?;
            Ok(resolver.namespace(found.schema))
        };
        // As it is frozen now: a path from the package's root, whatever the
        // `use`s are.
        for from in ["whole", "directory", "star", "other"] {
            assert_eq!(find(from, "far::nested::DEEP"), Ok("far::nested"), "{from}");
        }
        // As it was written, by a compiler before core#391.
        assert_eq!(find("whole", "nested::DEEP"), Ok("far::nested"));
        assert_eq!(find("directory", "far::nested::DEEP"), Ok("far::nested"));
        // What a `*` and a whole-schema `use` bring in and don't list.
        assert_eq!(find("star", "Failed"), Ok("far::nested"));
        assert_eq!(find("whole", "Failed"), Ok("far::nested"));

        assert_eq!(find("other", "DEEP"), Err(Unresolved::NotInScope));
        assert_eq!(find("other", "nested::DEEP"), Err(Unresolved::NotLoaded("nested::DEEP".into())));
        // Of the wanted kind only.
        let deep = resolver.find(resolver.scope_of("star").unwrap(), "DEEP", is_type);
        assert_eq!(deep.err(), Some(Unresolved::WrongKind));
    }

    #[test]
    fn what_an_import_brings_in() {
        let plain = Import {
            path: "a::b::Name",
            alias: None,
        };
        assert_eq!(plain.bare(), Some("Name"));
        assert!(plain.brings("Name") && plain.brings("a::b::Name"));
        assert!(!plain.brings("b::Name") && !plain.brings("Other"));
        let aliased = Import {
            path: "a::b::Name",
            alias: Some("X"),
        };
        assert!(aliased.brings("X") && aliased.brings("a::b::Name") && !aliased.brings("Name"));
        // A whole namespace has no bare name, and is no more than its path.
        let namespace = Import {
            path: "types",
            alias: None,
        };
        assert_eq!(namespace.bare(), None);
        assert!(namespace.brings("types"));
    }
}
