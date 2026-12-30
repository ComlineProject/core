// The standard library: `use std::…` in any package.
//
// The `std` package embedded by `comline-core-stdlib`, versioned with the
// toolchain, is a dependency every package has: its own package compiles it, and
// its schemas come in under `std`, as a dependency's do under its declared name.
// Only those a package reaches do, so one that doesn't use std compiles, freezes
// and generates exactly as it would without it. No filesystem and no network: the
// playground and the language server get the same std as the CLI.

// Standard Uses
use std::collections::HashSet;
use std::sync::OnceLock;

// Crate Uses
use crate::config_value::ItemKind;
use crate::package::build::add_schema_sources;
use crate::package::config::ir::compiler::interpret::interpret_context;
use crate::package::config::ir::context::ProjectContext;
use crate::package::config::ir::interpreter::ProjectInterpreter;
use crate::schema::idl::grammar::{self, Declaration, Type};
use crate::schema::ir::compiler::import_resolver::{dependency_of, resolve_path};
use crate::schema::ir::compiler::references::{names_written, Scope};
use crate::schema::ir::context::SchemaContext;
use crate::schema::ir::provenance::Provenance;

// External Uses
use eyre::Result;

/// The namespace every std schema lives under.
pub const NAMESPACE: &str = "std";

/// std's `config.idp`: its `//!` header documents the package itself.
pub fn manifest() -> &'static str {
    comline_core_stdlib::MANIFEST
}

/// Every std schema: its namespace (`std` first) and its source.
pub fn schemas() -> impl Iterator<Item = (Vec<String>, &'static str)> {
    comline_core_stdlib::SCHEMAS.iter().map(|(path, source)| {
        let mut namespace = vec![NAMESPACE.to_string()];
        namespace.extend(path.split('/').map(String::from));
        (namespace, *source)
    })
}

/// Every std schema that `config.idp` names things from, as [`schemas`]. None can
/// be imported.
pub fn config_schemas() -> impl Iterator<Item = (Vec<String>, &'static str)> {
    comline_core_stdlib::CONFIG_SCHEMAS
        .iter()
        .map(|(path, source)| (vec![NAMESPACE.to_string(), path.to_string()], *source))
}

/// Something std declares for `config.idp` to name: a constant of one of
/// `std::config`'s types.
#[derive(Debug, Clone)]
pub struct Item {
    /// As it's named: `std::publish::MAINSTREAM_REGISTRY`.
    pub path: String,

    pub kind: ItemKind,

    /// Its doc comment, in Markdown.
    pub docs: String,

    /// The schema that declares it, and where in its source.
    pub namespace: Vec<String>,
    pub span: (usize, usize),
}

/// The items of `kind`, in the order std declares them.
pub fn items(kind: ItemKind) -> impl Iterator<Item = &'static Item> {
    static ITEMS: OnceLock<Vec<Item>> = OnceLock::new();
    ITEMS.get_or_init(|| config_schemas().flat_map(declared_items).collect()).iter().filter(move |i| i.kind == kind)
}

/// Panics if the schema doesn't parse, which a test proves it does.
fn declared_items((namespace, source): (Vec<String>, &'static str)) -> Vec<Item> {
    let document = grammar::parse(source).unwrap_or_else(|_| panic!("std's `{}` doesn't parse", namespace.join("::")));

    let items = document.0.iter().filter_map(|declaration| {
        let Declaration::Const(constant) = &declaration.value else { return None };
        let Type::Named(ty) = constant.type_def() else { return None };
        let kind = [ItemKind::Registry, ItemKind::Settings].into_iter().find(|kind| kind.type_name() == ty.text)?;

        Some(Item {
            path: format!("{}::{}", namespace.join("::"), constant.name()),
            kind,
            docs: constant.docstring().unwrap_or_default(),
            namespace: namespace.clone(),
            span: declaration.span,
        })
    });
    items.collect()
}

/// std, compiled as the package it is: under its own settings and edition, with its
/// schemas under the names they have there (`http`).
pub fn compile() -> Result<ProjectContext> {
    let sources: Vec<(Vec<String>, String)> =
        schemas().map(|(namespace, source)| (namespace[1..].to_vec(), source.to_string())).collect();

    let mut package = ProjectInterpreter::from_config_source(manifest())?;
    ProjectInterpreter::freeze(manifest(), &mut package, None)?;
    add_schema_sources(&mut package, &sources)?;
    interpret_context(&package)?;

    Ok(package)
}

/// The schemas of std that `project`'s reach, directly or through each other, as
/// std's own package compiled them (once a thread). Panics if it doesn't compile,
/// which a test proves it does.
pub(crate) fn used_by(project: &ProjectContext) -> Vec<SchemaContext> {
    thread_local!(static COMPILED: ProjectContext = compile().expect("std should compile"));

    // From std's own root: `std::http::Request` is `http::Request` there.
    let in_std = |path: Vec<String>| match path.as_slice() {
        [first, path @ ..] if first == NAMESPACE => Some(path.to_vec()),
        _ => None,
    };
    let schemas = project.schema_contexts.iter();
    let paths: Vec<_> = schemas.flat_map(|schema| paths_in(project, &schema.borrow())).filter_map(in_std).collect();
    if paths.is_empty() { return vec![]; }

    COMPILED.with(|std| reached(std, paths))
}

/// The schemas of the compiled `std` that `paths` lead to, and those they reach in
/// turn, in the order std has them.
fn reached(std: &ProjectContext, mut paths: Vec<Vec<String>>) -> Vec<SchemaContext> {
    let mut namespaces = HashSet::new();
    while let Some(path) = paths.pop() {
        let Some((schema, _)) = std.find_schema_by_import_namespace_parts(&path) else { continue };

        let schema = schema.borrow();
        if namespaces.insert(schema.namespace.clone()) {
            paths.extend(paths_in(std, &schema));
        }
    }

    let schemas = std.schema_contexts.iter().map(|schema| schema.borrow());
    let used = schemas.filter(|schema| namespaces.contains(&schema.namespace));
    used.map(|schema| schema.rehomed(Provenance::Std)).collect()
}

/// Every path in `schema`, one of `project`'s, from the root: what it `use`s, and what
/// it names in full, which needs no `use` (core#290, core#298).
fn paths_in(project: &ProjectContext, schema: &SchemaContext) -> Vec<Vec<String>> {
    let package = dependency_of(project, &schema.namespace);
    let used = schema.declarations.iter().filter_map(|declaration| match &declaration.value {
        Declaration::Use(import) => {
            Some(resolve_path(&import.path, &schema.namespace, package.as_deref()).absolute_namespace)
        }
        _ => None,
    });

    let scope = Scope::new(&schema.declarations, &schema.namespace, project);
    let named = names_written(&schema.declarations).into_iter().filter_map(|written| {
        let resolved = scope.resolve(&written.name).ok()?;
        Some(resolved.frozen.split("::").map(String::from).collect())
    });

    used.chain(named).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "congregation test\nspecification_version = 1\n";

    /// A package of `schemas`, parsed and not compiled.
    fn package(config: &str, schemas: &[(Vec<String>, String)]) -> ProjectContext {
        let mut package = ProjectInterpreter::from_config_source(config).unwrap();
        ProjectInterpreter::freeze(config, &mut package, None).unwrap();
        add_schema_sources(&mut package, schemas).unwrap();
        package
    }

    fn names(schemas: &[SchemaContext]) -> Vec<String> {
        schemas.iter().map(SchemaContext::namespace_joined).collect()
    }

    fn namespaces(schemas: &[(Vec<String>, String)]) -> Vec<String> {
        names(&used_by(&package(CONFIG, schemas)))
    }

    fn schema(namespace: &[&str], source: &str) -> (Vec<String>, String) {
        (namespace.iter().map(|s| s.to_string()).collect(), source.to_string())
    }

    /// A package in std's place, whose schemas use one another in each way there is.
    fn stand_in() -> ProjectContext {
        let config = "congregation std\nspecification_version = 1\nsettings = { bounds = { string = { max = 900 } } }\n";
        let std = package(
            config,
            &[
                schema(&["alone"], "struct Alone {\n    id: u64\n}\n"),
                schema(&["imported"], "struct Imported {\n    text: string\n}\n"),
                schema(&["named"], "struct Named {\n    id: u64\n}\n"),
                schema(
                    &["using"],
                    "use package::imported::Imported\n\nstruct Using {\n    a: Imported\n    b: package::named::Named\n}\n",
                ),
            ],
        );
        interpret_context(&std).unwrap();
        std
    }

    #[test]
    fn what_a_std_schema_uses_of_std_comes_with_it() {
        let path = ["using", "Using"].map(String::from).to_vec();
        assert_eq!(names(&reached(&stand_in(), vec![path])), ["std::imported", "std::named", "std::using"]);
    }

    /// As with a dependency: the settings of the package that uses it don't reach it.
    #[test]
    fn std_is_compiled_under_its_own_settings() {
        use std::{cell::RefCell, rc::Rc};

        let config = format!("{CONFIG}settings = {{ bounds = {{ string = {{ max = 5 }} }} }}\n");
        let own = "struct Own {\n    text: string\n    std: std::imported::Imported\n}\n";
        let mut project = package(&config, &[schema(&["api"], own)]);
        for schema in reached(&stand_in(), vec![vec!["imported".to_string()]]) {
            project.add_schema_context(Rc::new(RefCell::new(schema)));
        }
        interpret_context(&project).unwrap();

        for (schema, max) in project.schema_contexts.iter().zip(["max: Some(5)", "max: Some(900)"]) {
            let units = format!("{:?}", schema.borrow().frozen_schema.borrow());
            assert!(units.contains(max), "{max}: {units}");
        }
    }

    #[test]
    fn only_what_is_imported_is_merged() {
        assert!(namespaces(&[schema(&["api"], "struct A {\n    id: u64\n}\n")]).is_empty());
        assert_eq!(namespaces(&[schema(&["api"], "use std::http::Request\n")]), ["std::http"]);
        assert_eq!(
            namespaces(&[
                schema(&["api"], "use std::http\n"),
                schema(&["auth"], "use std::validators::{StringBounds}\n"),
            ]),
            ["std::http", "std::validators"]
        );
    }

    #[test]
    fn a_std_path_in_a_type_merges_its_schema_with_no_use() {
        let sources = [schema(&["api"], "struct Call {\n    request: std::http::Request\n}\n")];
        assert_eq!(namespaces(&sources), ["std::http"]);
        // A name that only looks like one isn't.
        assert!(namespaces(&[schema(&["api"], "struct Call {\n    request: stdlib::http::Request\n}\n")]).is_empty());
        // One that starts with another name for std is.
        let sources = [schema(&["api"], "use std as s\n\nstruct Call {\n    request: s::http::Request\n}\n")];
        assert_eq!(namespaces(&sources), ["std::http"]);
    }

    #[test]
    fn an_unknown_std_path_merges_nothing() {
        // `check_imports` then reports it, with a suggestion from std.
        assert!(namespaces(&[schema(&["api"], "use std::htp::Request\n")]).is_empty());
        // The path of the package's own root is empty.
        assert!(namespaces(&[schema(&["api"], "use package::*\n")]).is_empty());
    }

    #[test]
    fn every_std_schema_parses() {
        for (namespace, source) in schemas().chain(config_schemas()) {
            assert!(grammar::parse(source).is_ok(), "std schema `{}` doesn't parse", namespace.join("::"));
        }
    }

    /// An item is a constant of a type `std::config` declares and its schema
    /// imports, with the keys `config.idp` takes for one written in place.
    #[test]
    fn every_item_is_of_a_config_type() {
        use crate::config_value::{check_entries, dict_keys, DictKey, ValueForm};
        use crate::package::config::manifest::{read::FromConfig, RegistryKeys};
        use crate::schema::idl::grammar::Expression;

        let keys: Vec<DictKey> = dict_keys(&RegistryKeys::value_type())
            .unwrap()
            .iter()
            .map(|key| DictKey { required: false, ..*key })
            .collect();

        let mut found = 0;
        for (namespace, source) in config_schemas() {
            let document = grammar::parse(source).unwrap();
            for declaration in &document.0 {
                match &declaration.value {
                    Declaration::Struct(ty) => {
                        assert_eq!((namespace[1].as_str(), ty.name().as_str()), ("config", "Registry"));
                        let fields: Vec<String> = ty.fields().iter().map(|f| f.value.name()).collect();
                        assert_eq!(fields, keys.iter().map(|k| k.key).collect::<Vec<_>>());
                    }
                    Declaration::Const(constant) => {
                        found += 1;
                        assert!(source.contains("use std::config::Registry\n"), "{namespace:?}");
                        let entries = constant.item().expect("an item").iter().map(|entry| {
                            let form = match &entry.value {
                                Expression::String(text) => ValueForm::Str(&text.value),
                                other => panic!("{other:?}"),
                            };
                            (entry.name.text.as_str(), form)
                        });
                        check_entries(&keys, entries).unwrap();
                    }
                    Declaration::Use(_) => {}
                    other => panic!("std's config schemas have no {other:?}"),
                }
            }
        }
        assert_eq!(found, items(ItemKind::Registry).count(), "a constant of a type that isn't one");
    }

    #[test]
    fn a_schema_cannot_import_an_item() {
        assert!(namespaces(&[schema(&["api"], "use std::publish::MAINSTREAM_REGISTRY\n")]).is_empty());
        assert!(namespaces(&[schema(&["api"], "struct A {\n    r: std::config::Registry\n}\n")]).is_empty());
    }
}
