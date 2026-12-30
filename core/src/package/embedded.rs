// The packages embedded in the toolchain (`comline-core-stdlib`), compiled.
//
// Each is a dependency every package has: its own package compiles it, and its schemas
// come in under its name, as a dependency's do under its declared one. Only those a
// package reaches do, so one that doesn't use std compiles, freezes and generates
// exactly as it would without it. No filesystem and no network: the playground and the
// language server get the same std as the CLI.
//
// The official wire entries package is embedded too, but isn't compiled here: it has no
// schema, and compiling any package needs its declarations (`crate::wire::official`).

// Standard Uses
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

// Crate Uses
use crate::package::build::add_schema_sources;
use crate::package::config::ir::compiler::interpret::interpret_context;
use crate::package::config::ir::context::ProjectContext;
use crate::package::config::ir::interpreter::ProjectInterpreter;
use crate::schema::idl::grammar::Declaration;
use crate::schema::ir::compiler::import_resolver::{dependency_of, resolve_path};
use crate::schema::ir::compiler::references::{names_written, Scope};
use crate::schema::ir::context::SchemaContext;
use crate::schema::ir::provenance::Provenance;

// External Uses
pub use comline_core_stdlib::{Package, STD};
use eyre::Result;

/// `package`, compiled as any is: under its own settings and edition, with its schemas
/// under the names they have there (std's `http`).
pub fn compile(package: &Package) -> Result<ProjectContext> {
    let sources: Vec<(Vec<String>, String)> =
        package.schemas().map(|(namespace, source)| (namespace[1..].to_vec(), source.to_string())).collect();

    let mut context = ProjectInterpreter::from_config_source(package.manifest)?;
    ProjectInterpreter::freeze(package.manifest, &mut context, None)?;
    add_schema_sources(&mut context, &sources)?;
    interpret_context(&context)?;

    Ok(context)
}

/// [`compile`], once a thread. Panics if `package` doesn't compile, which a test proves
/// it does.
fn compiled(package: &Package) -> Rc<ProjectContext> {
    thread_local!(static COMPILED: RefCell<HashMap<&'static str, Rc<ProjectContext>>> = RefCell::default());

    let compile = || Rc::new(compile(package).unwrap_or_else(|e| panic!("`{}` should compile: {e}", package.name)));
    COMPILED.with_borrow_mut(|compiled| compiled.entry(package.name).or_insert_with(compile).clone())
}

/// The schemas of `package` that `project`'s reach, directly or through each other, as
/// its own package compiled them. `provenance` is what they have in `project`.
pub(crate) fn used_by(project: &ProjectContext, package: &Package, provenance: Provenance) -> Vec<SchemaContext> {
    // From the package's own root: `std::http::Request` is `http::Request` in std.
    let in_package = |path: Vec<String>| match path.as_slice() {
        [first, path @ ..] if first == package.name => Some(path.to_vec()),
        _ => None,
    };
    let schemas = project.schema_contexts.iter();
    let paths = schemas.flat_map(|schema| paths_in(project, &schema.borrow()));
    let paths: Vec<_> = paths.filter_map(in_package).collect();
    if paths.is_empty() { return vec![]; }

    reached(&compiled(package), paths, provenance)
}

/// The schemas of the compiled `package` that `paths` lead to, and those they reach in
/// turn, in the order it has them.
fn reached(package: &ProjectContext, mut paths: Vec<Vec<String>>, provenance: Provenance) -> Vec<SchemaContext> {
    let mut namespaces = HashSet::new();
    while let Some(path) = paths.pop() {
        let Some((schema, _)) = package.find_schema_by_import_namespace_parts(&path) else { continue };

        let schema = schema.borrow();
        if namespaces.insert(schema.namespace.clone()) {
            paths.extend(paths_in(package, &schema));
        }
    }

    let schemas = package.schema_contexts.iter().map(|schema| schema.borrow());
    let used = schemas.filter(|schema| namespaces.contains(&schema.namespace));
    used.map(|schema| schema.rehomed(provenance.clone())).collect()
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
        names(&used_by(&package(CONFIG, schemas), &STD, Provenance::Std))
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
        let schemas = reached(&stand_in(), vec![path], Provenance::Std);
        assert_eq!(names(&schemas), ["std::imported", "std::named", "std::using"]);
    }

    /// As with a dependency: the settings of the package that uses it don't reach it.
    #[test]
    fn std_is_compiled_under_its_own_settings() {
        let config = format!("{CONFIG}settings = {{ bounds = {{ string = {{ max = 5 }} }} }}\n");
        let own = "struct Own {\n    text: string\n    std: std::imported::Imported\n}\n";
        let mut project = package(&config, &[schema(&["api"], own)]);
        for schema in reached(&stand_in(), vec![vec!["imported".to_string()]], Provenance::Std) {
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
        use crate::schema::idl::grammar;

        for (namespace, source) in STD.schemas().chain(STD.config_schemas()) {
            assert!(grammar::parse(source).is_ok(), "std schema `{}` doesn't parse", namespace.join("::"));
        }
    }

    #[test]
    fn a_schema_cannot_import_an_item() {
        assert!(namespaces(&[schema(&["api"], "use std::publish::MAINSTREAM_REGISTRY\n")]).is_empty());
        assert!(namespaces(&[schema(&["api"], "struct A {\n    r: std::config::Registry\n}\n")]).is_empty());
    }
}
