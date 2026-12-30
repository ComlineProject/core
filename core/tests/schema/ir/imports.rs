// Cross-file `use` resolution tests: exercise the real compile path
// (ProjectContext + interpret_context), not the single-file from_source path,
// since only that path is aware of other schemas in the project.

use comline_core::package::config::idl::grammar as config_grammar;
use comline_core::package::config::ir::compiler::interpret::interpret_context;
use comline_core::package::config::ir::context::ProjectContext;
use comline_core::schema::idl::grammar;
use comline_core::schema::ir::context::SchemaContext;
use comline_core::schema::ir::frozen::unit::FrozenUnit;
use comline_core::schema::ir::frozen::unit_items;
use comline_core::schema::ir::provenance::Provenance;
use comline_core::utils::codemap::CodeMap;

use std::cell::RefCell;
use std::rc::Rc;

fn build_project() -> ProjectContext {
    let congregation = config_grammar::parse("congregation test\nspecification_version = 1")
        .expect("congregation should parse");
    ProjectContext::with_config(congregation)
}

fn add_schema(project: &mut ProjectContext, namespace: &[&str], source: &str) {
    let document = grammar::parse(source).expect("schema should parse");

    let mut codemap = CodeMap::new();
    codemap.insert_file(namespace.join("/"), source.to_string());

    let namespace: Vec<String> = namespace.iter().map(|s| s.to_string()).collect();
    let context = SchemaContext::with_declarations(document.0, namespace, codemap);

    project.schema_contexts.push(Rc::new(RefCell::new(context)));
}

fn frozen_units_for<'a>(project: &'a ProjectContext, namespace: &str) -> Vec<FrozenUnit> {
    project
        .schema_contexts
        .iter()
        .find(|schema| schema.borrow().namespace_joined() == namespace)
        .expect("schema should exist")
        .borrow()
        .frozen_schema
        .borrow()
        .clone()
        .expect("schema should be frozen")
}

#[test]
fn test_whole_schema_use_resolves_across_files() {
    let mut project = build_project();
    add_schema(&mut project, &["types"], "struct User {\n    id: u64\n}\n");
    add_schema(
        &mut project,
        &["api"],
        "use package::types\n\nstruct Response {\n    id: u64\n}\n",
    );

    interpret_context(&project).expect("compilation should succeed");

    let frozen = frozen_units_for(&project, "api");
    assert!(
        frozen
            .iter()
            .any(|unit| matches!(unit, FrozenUnit::Import(unit_items::Import { path, .. }) if path == "types")),
        "Expected a resolved import of 'types', got {:?}",
        frozen
    );
}

#[test]
fn test_symbol_use_resolves_to_declaring_schema() {
    let mut project = build_project();
    add_schema(&mut project, &["types"], "struct User {\n    id: u64\n}\n");
    add_schema(
        &mut project,
        &["api"],
        "use package::types::User\n\nstruct Response {\n    id: u64\n}\n",
    );

    interpret_context(&project).expect("compilation should succeed");

    let frozen = frozen_units_for(&project, "api");
    assert!(
        frozen
            .iter()
            .any(|unit| matches!(unit, FrozenUnit::Import(unit_items::Import { path, .. }) if path == "types::User")),
        "Expected a resolved import of 'types::User', got {:?}",
        frozen
    );
}

#[test]
fn test_multi_item_use_resolves_each_symbol() {
    let mut project = build_project();
    add_schema(
        &mut project,
        &["types"],
        "struct User {\n    id: u64\n}\n\nstruct Post {\n    id: u64\n}\n",
    );
    add_schema(
        &mut project,
        &["api"],
        "use package::types::{User, Post}\n\nstruct Response {\n    id: u64\n}\n",
    );

    interpret_context(&project).expect("compilation should succeed");

    let frozen = frozen_units_for(&project, "api");
    for expected in ["types::User", "types::Post"] {
        assert!(
            frozen
                .iter()
                .any(|unit| matches!(unit, FrozenUnit::Import(unit_items::Import { path, .. }) if path == expected)),
            "Expected a resolved import of '{}', got {:?}",
            expected,
            frozen
        );
    }
}

#[test]
fn test_glob_use_resolves_namespace() {
    let mut project = build_project();
    add_schema(&mut project, &["types"], "struct User {\n    id: u64\n}\n");
    add_schema(
        &mut project,
        &["api"],
        "use package::types::*\n\nstruct Response {\n    id: u64\n}\n",
    );

    interpret_context(&project).expect("compilation should succeed");

    let frozen = frozen_units_for(&project, "api");
    assert!(
        frozen
            .iter()
            .any(|unit| matches!(unit, FrozenUnit::Import(unit_items::Import { path, .. }) if path == "types::*")),
        "Expected a resolved glob import of 'types::*', got {:?}",
        frozen
    );
}

#[test]
fn test_import_cycle_between_schemas_is_rejected() {
    let mut project = build_project();
    add_schema(&mut project, &["a"], "use package::b\n\nstruct A {\n    id: u64\n}\n");
    add_schema(&mut project, &["b"], "use package::a\n\nstruct B {\n    id: u64\n}\n");

    let result = interpret_context(&project);
    assert!(result.is_err(), "Expected a cycle error, got {:?}", result);
}

#[test]
fn test_std_import_without_std_merged_is_an_error_not_a_panic() {
    let mut project = build_project();
    add_schema(
        &mut project,
        &["api"],
        "use std::http::Request\n\nstruct Response {\n    id: u64\n}\n",
    );

    // A hand-built context has no std merged in (only `compile_package` and
    // `PackageSources` add the std schemas a package imports): the import
    // can't resolve, and that's reported, not a panic.
    let error = interpret_context(&project).expect_err("nothing here declares std::http").to_string();
    assert!(error.contains("std has no schema matching 'std::http::Request'"), "{error}");
}

#[test]
fn what_config_idp_names_is_not_for_schemas() {
    use comline_core::package::build::PackageSources;

    let error = |schema: &str| {
        let Err(error) = PackageSources::new().schema(["api"], schema).compile() else { panic!("{schema} compiles") };
        error.to_string()
    };

    let imported = error("use std::publish::MAINSTREAM_REGISTRY\n\nstruct A {\n    id: u64\n}\n");
    assert!(imported.contains("'std::publish::MAINSTREAM_REGISTRY' is for `config.idp` to name"), "{imported}");

    let a_field = error("struct A {\n    registry: std::config::Registry\n}\n");
    assert!(a_field.contains("std::config::Registry"), "{a_field}");

    // A package can't declare one yet.
    let declared = error("const INTERNAL: Registry = { uri = \"https://r.test\" }\n");
    assert!(declared.contains("constant::item-outside-std"), "{declared}");
}

#[test]
fn test_same_package_symbol_not_found_is_rejected() {
    let mut project = build_project();
    add_schema(&mut project, &["types"], "struct User {\n    id: u64\n}\n");
    add_schema(
        &mut project,
        &["api"],
        "use package::types::Missing\n\nstruct Response {\n    id: u64\n}\n",
    );

    // Builds used to trust this; an import of something that doesn't exist
    // is now an error.
    let error = interpret_context(&project).expect_err("an unresolved import should fail").to_string();
    assert!(error.contains("Unresolved import"), "{error}");
    assert!(error.contains("schema 'types' doesn't declare 'Missing'"), "{error}");
}

#[test]
fn test_unknown_namespace_is_rejected_with_a_suggestion() {
    let mut project = build_project();
    add_schema(&mut project, &["types"], "struct User {\n    id: u64\n}\n");
    add_schema(&mut project, &["api"], "use typse::User\n\nstruct R {\n    u: User\n}\n");

    let error = interpret_context(&project).expect_err("an unresolved import should fail").to_string();
    assert!(error.contains("no schema in this package or its dependencies matches 'typse::User'"), "{error}");
    // One of the package's own schemas, so the path that reaches it (core#286).
    assert!(error.contains("did you mean 'package::types::User'?"), "{error}");
}

#[test]
fn test_multi_item_use_rejects_only_the_undeclared_item() {
    let mut project = build_project();
    add_schema(&mut project, &["types"], "struct User {\n    id: u64\n}\n");
    add_schema(&mut project, &["api"], "use package::types::{User, Nope}\n\nstruct R {\n    u: User\n}\n");

    let error = interpret_context(&project).expect_err("an unresolved import should fail").to_string();
    assert!(error.contains("doesn't declare 'Nope'"), "{error}");
    assert!(!error.contains("doesn't declare 'User'"), "{error}");
}

#[test]
fn test_glob_of_a_missing_schema_is_rejected() {
    let mut project = build_project();
    add_schema(&mut project, &["api"], "use nothing::*\n\nstruct R {\n    id: u64\n}\n");

    let error = interpret_context(&project).expect_err("an unresolved import should fail").to_string();
    assert!(error.contains("matches 'nothing'"), "{error}");
}

const COMMON: &str = "struct Error {\n    code: u32\n}\n\nstruct Other {\n    code: u32\n}\n";

#[test]
fn test_relative_glob_and_multi_imports_resolve() {
    let mut project = build_project();
    add_schema(&mut project, &["api", "common"], COMMON);
    add_schema(&mut project, &["api", "glob"], "use parent::common::*\n\nstruct G {\n    o: Other\n}\n");
    add_schema(
        &mut project,
        &["api", "multi"],
        "use parent::common::{Error, Other}\n\nstruct M {\n    e: Error\n    o: Other\n}\n",
    );

    // Both used to resolve to a schema literally named `parent::common`.
    interpret_context(&project).expect("relative glob and multi imports should resolve");

    let imports = |namespace| -> Vec<String> {
        frozen_units_for(&project, namespace)
            .into_iter()
            .filter_map(|unit| match unit {
                FrozenUnit::Import(unit_items::Import { path, .. }) => Some(path),
                _ => None,
            })
            .collect()
    };
    assert!(imports("api::glob").iter().any(|path| path == "api::common::*"), "{:?}", imports("api::glob"));
    for expected in ["api::common::Error", "api::common::Other"] {
        assert!(imports("api::multi").iter().any(|path| path == expected), "{:?}", imports("api::multi"));
    }
}

#[test]
fn test_relative_multi_import_rejects_an_undeclared_item_by_its_resolved_schema() {
    let mut project = build_project();
    add_schema(&mut project, &["api", "common"], COMMON);
    add_schema(&mut project, &["api", "multi"], "use parent::common::{Error, Nope}\n\nstruct M {\n    e: Error\n}\n");

    let error = interpret_context(&project).expect_err("an unresolved import should fail").to_string();
    assert!(error.contains("schema 'api::common' doesn't declare 'Nope'"), "{error}");
    assert!(!error.contains("doesn't declare 'Error'"), "{error}");
}

/// `parent::*` and `parent::{...}` - the prefix straight before the glob or
/// the braces - have their own grammar productions: the keyword is all the
/// lexer can match there.
#[test]
fn test_bare_prefix_glob_and_multi_imports_resolve() {
    let mut project = build_project();
    add_schema(&mut project, &["api"], "struct Shared {\n    id: u64\n}\n\nstruct Extra {\n    id: u64\n}\n");
    add_schema(&mut project, &["api", "glob"], "use parent::*\n\nstruct G {\n    s: Shared\n    e: Extra\n}\n");
    add_schema(&mut project, &["api", "multi"], "use parent::{Shared, Extra}\n\nstruct M {\n    s: Shared\n    e: Extra\n}\n");

    interpret_context(&project).expect("bare-prefix glob and multi imports should resolve");

    let imports = |namespace| -> Vec<String> {
        frozen_units_for(&project, namespace)
            .into_iter()
            .filter_map(|unit| match unit {
                FrozenUnit::Import(unit_items::Import { path, .. }) => Some(path),
                _ => None,
            })
            .collect()
    };
    assert!(imports("api::glob").iter().any(|path| path == "api::*"), "{:?}", imports("api::glob"));
    for expected in ["api::Shared", "api::Extra"] {
        assert!(imports("api::multi").iter().any(|path| path == expected), "{:?}", imports("api::multi"));
    }
}

#[test]
fn test_bare_prefix_multi_import_rejects_an_undeclared_item() {
    let mut project = build_project();
    add_schema(&mut project, &["api"], "struct Shared {\n    id: u64\n}\n");
    add_schema(&mut project, &["api", "multi"], "use parent::{Shared, Nope}\n\nstruct M {\n    s: Shared\n}\n");

    let error = interpret_context(&project).expect_err("an unresolved import should fail").to_string();
    assert!(error.contains("schema 'api' doesn't declare 'Nope'"), "{error}");
    assert!(!error.contains("doesn't declare 'Shared'"), "{error}");
}

#[test]
fn test_bare_prefix_glob_of_a_missing_schema_is_rejected() {
    let mut project = build_project();
    // Nothing is declared at `api`, so `parent::*` from `api::child` names no schema.
    add_schema(&mut project, &["api", "child"], "use parent::*\n\nstruct C {\n    id: u64\n}\n");

    let error = interpret_context(&project).expect_err("an unresolved import should fail").to_string();
    assert!(error.contains("Unresolved import"), "{error}");
}

#[test]
fn test_importing_an_error_resolves() {
    let mut project = build_project();
    add_schema(&mut project, &["errs"], "error Gone {\n    message = \"gone\"\n}\n");
    add_schema(&mut project, &["api"], "use package::errs::Gone\n\nstruct R {\n    id: u64\n}\n");

    interpret_context(&project).expect("an error is importable");
}

fn build_project_with_dependency() -> ProjectContext {
    let congregation = config_grammar::parse(
        "congregation test\nspecification_version = 1\n\n\
         dependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n",
    )
    .expect("congregation should parse");
    ProjectContext::with_config(congregation)
}

#[cfg(not(feature = "deps"))]
#[test]
fn test_a_declared_dependency_without_merged_schemas_is_not_checked() {
    // A build without the `deps` feature never merges a dependency's schemas,
    // so there's nothing to check its imports against. (`compile_package`
    // refuses such a package before it gets here.)
    let mut project = build_project_with_dependency();
    add_schema(&mut project, &["api"], "use shared::models::Thing\n\nstruct R {\n    t: Thing\n}\n");

    interpret_context(&project).expect("a declared dependency's import passes");
}

#[cfg(feature = "deps")]
#[test]
fn test_a_declared_dependency_without_merged_schemas_is_unresolved() {
    // With `deps` a dependency's schemas are merged, so one that isn't there
    // is an import with nothing behind it, not one that can't be checked.
    let mut project = build_project_with_dependency();
    add_schema(&mut project, &["api"], "use shared::models::Thing\n\nstruct R {\n    t: Thing\n}\n");

    let error = interpret_context(&project).expect_err("an unresolved import should fail").to_string();
    assert!(error.contains("Unresolved import"), "{error}");
}

#[test]
fn test_a_typo_in_an_own_schemas_name_suggests_the_path_that_reaches_it() {
    // core#286: one of the package's own schemas is reached through `package::`,
    // so the suggestion, and its fix, say so and don't lead to the next error.
    let cases = [
        ("use typse::User\n\nstruct R {\n    u: User\n}\n", "package::types::User", "use package::types::User\n\nstruct R {\n    u: User\n}\n"),
        ("use typse::*\n\nstruct R {\n    u: User\n}\n", "package::types::*", "use package::types::*\n\nstruct R {\n    u: User\n}\n"),
        (
            "use typse::{User, Post}\n\nstruct R {\n    u: User\n}\n",
            "package::types::{User, Post}",
            "use package::types::{User, Post}\n\nstruct R {\n    u: User\n}\n",
        ),
        (
            "use typse::User as Account\n\nstruct R {\n    u: Account\n}\n",
            "package::types::User",
            "use package::types::User as Account\n\nstruct R {\n    u: Account\n}\n",
        ),
        ("use typse\n\nstruct R {\n    u: types::User\n}\n", "package::types", "use package::types\n\nstruct R {\n    u: types::User\n}\n"),
    ];
    for (source, suggested, fixed) in cases {
        let mut project = build_project();
        add_schema(&mut project, &["types"], TYPES);
        add_schema(&mut project, &["api"], source);

        let errors = bare_path_errors(&project, &["api"]);
        assert_eq!(errors.len(), 1, "{source}: {errors:?}");
        assert!(errors[0].context.contains(&format!("did you mean '{suggested}'?")), "{source}: {}", errors[0].context);
        let fix = errors[0].fix.as_ref().unwrap_or_else(|| panic!("{source}: no fix"));
        assert_eq!(fix.title, format!("Write `{suggested}`"), "{source}");
        assert_eq!(fix.apply(source), fixed, "{source}");

        // What the fix writes builds.
        let mut project = build_project();
        add_schema(&mut project, &["types"], TYPES);
        add_schema(&mut project, &["api"], fixed);
        assert!(bare_path_errors(&project, &["api"]).is_empty(), "{fixed}");
        interpret_context(&project).unwrap_or_else(|e| panic!("{fixed}: {e}"));
    }
}

#[test]
fn test_a_typo_in_a_dependency_name_stays_absolute_and_has_no_package_fix() {
    let mut project = build_project_with_dependency();
    add_schema(&mut project, &["api"], "use shard::models::Thing\n\nstruct R {\n    t: Thing\n}\n");
    let errors = bare_path_errors(&project, &["api"]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].context.contains("did you mean 'shared'?"), "{}", errors[0].context);
    assert!(!errors[0].context.contains("package::"), "{}", errors[0].context);
    assert!(errors[0].fix.is_none());
}

#[test]
fn test_a_typo_in_a_dependency_name_is_rejected_with_a_suggestion() {
    let mut project = build_project_with_dependency();
    add_schema(&mut project, &["api"], "use shard::models::Thing\n\nstruct R {\n    t: Thing\n}\n");

    let error = interpret_context(&project).expect_err("an unresolved import should fail").to_string();
    assert!(error.contains("did you mean 'shared'?"), "{error}");
}

#[test]
fn test_a_dependency_schemas_own_imports_are_not_checked_in_the_consumer() {
    // Merged under its name, a dependency's own `use package::foo::X` (relative
    // to the dependency) doesn't line up with the consumer's namespaces; it was
    // checked when the dependency was compiled on its own.
    let mut project = build_project_with_dependency();
    add_schema(&mut project, &["shared", "bar"], "use package::foo::X\n\nstruct B {\n    x: X\n}\n");

    interpret_context(&project).expect("a dependency's own imports pass");
}

#[test]
fn test_whole_namespace_import_allows_qualified_field_reference() {
    let mut project = build_project();
    add_schema(&mut project, &["types"], "struct User {\n    id: u64\n}\n");
    add_schema(
        &mut project,
        &["api"],
        "use package::types\n\nstruct Response {\n    user: types::User\n}\n",
    );

    interpret_context(&project).expect(
        "a field qualified with an imported namespace should resolve, now that whole-namespace \
         imports expand into per-symbol Import units",
    );
}

#[test]
fn test_glob_import_allows_the_bare_field_reference() {
    // A glob brings in the names of the namespace, not the namespace (core#290):
    // this was `user: types::User`, which is `reference::qualifier-not-in-scope`.
    let mut project = build_project();
    add_schema(&mut project, &["types"], "struct User {\n    id: u64\n}\n");
    add_schema(
        &mut project,
        &["api"],
        "use package::types::*\n\nstruct Response {\n    user: User\n}\n",
    );

    interpret_context(&project).expect(
        "a field named by a glob-imported name should resolve, now that glob \
         imports expand into per-symbol Import units",
    );
}

#[test]
fn test_unknown_field_type_fails_compilation() {
    let mut project = build_project();
    add_schema(
        &mut project,
        &["api"],
        "struct Response {\n    id: Bogus\n}\n",
    );

    let result = interpret_context(&project);
    assert!(
        result.is_err(),
        "A field referencing a type that's never declared or imported should now fail \
         compilation instead of silently compiling, got {:?}",
        result
    );
}

#[test]
fn test_duplicate_struct_name_fails_compilation() {
    let mut project = build_project();
    add_schema(
        &mut project,
        &["api"],
        "struct User {\n    id: u64\n}\n\nstruct User {\n    id: u64\n}\n",
    );

    let result = interpret_context(&project);
    assert!(
        result.is_err(),
        "Two structs with the same name in one schema should fail compilation, got {:?}",
        result
    );
}

#[test]
fn test_use_binds_the_bare_name() {
    let mut project = build_project();
    add_schema(&mut project, &["types"], "struct User {\n    id: u64\n}\n");
    add_schema(
        &mut project,
        &["api"],
        // bare `User`, not `types::User`
        "use package::types::User\n\nstruct Session {\n    user: User\n}\n",
    );

    interpret_context(&project).expect("a bare reference after `use` should resolve");
}

#[test]
fn test_use_as_binds_the_alias() {
    let mut project = build_project();
    add_schema(&mut project, &["types"], "struct User {\n    id: u64\n}\n");
    add_schema(
        &mut project,
        &["api"],
        "use package::types::User as Account\n\nstruct Session {\n    who: Account\n}\n",
    );

    interpret_context(&project).expect("the alias should resolve as a type");

    let frozen = frozen_units_for(&project, "api");
    assert!(
        frozen.iter().any(|unit| matches!(
            unit,
            FrozenUnit::Import(unit_items::Import { path, alias, .. })
                if path == "types::User" && alias.as_deref() == Some("Account")
        )),
        "import should carry the alias, got {:?}",
        frozen
    );
}

#[test]
fn test_use_as_does_not_bind_the_original_bare_name() {
    let mut project = build_project();
    add_schema(&mut project, &["types"], "struct User {\n    id: u64\n}\n");
    add_schema(
        &mut project,
        &["api"],
        // aliased, so bare `User` is NOT in scope — only `Account` (or `types::User`)
        "use package::types::User as Account\n\nstruct Session {\n    who: User\n}\n",
    );

    assert!(
        interpret_context(&project).is_err(),
        "a bare `User` after `use ... as Account` should not resolve"
    );
}

/// Pull the `(ordinal, imported_from)` of every frozen `Error` unit.
fn error_slots(frozen: &[FrozenUnit]) -> Vec<(u16, String, Option<String>)> {
    frozen
        .iter()
        .filter_map(|u| match u {
            FrozenUnit::Error(unit_items::Error { name, ordinal, imported_from, .. }) => {
                Some((*ordinal, name.clone(), imported_from.clone()))
            }
            _ => None,
        })
        .collect()
}

fn only_function_throws(frozen: &[FrozenUnit]) -> Vec<u16> {
    frozen
        .iter()
        .find_map(|u| match u {
            FrozenUnit::Protocol(unit_items::Protocol { functions, .. }) => Some(functions),
            _ => None,
        })
        .and_then(|fns| {
            fns.iter().find_map(|f| match f {
                FrozenUnit::Function(unit_items::Function { throws, .. }) => Some(throws.clone()),
                _ => None,
            })
        })
        .expect("a protocol with one function")
}

#[test]
fn test_thrown_foreign_error_gets_a_reexport_slot() {
    let mut project = build_project();
    add_schema(
        &mut project,
        &["errs"],
        "error NotFound {\n    message = f\"{self.id} is gone\"\n    id: u64\n}\n",
    );
    add_schema(
        &mut project,
        &["api"],
        "use package::errs::NotFound\n\nprotocol Store {\n    function get(u64) -> char[max 64] ! NotFound;\n}\n",
    );

    interpret_context(&project).expect("compilation should succeed");
    let frozen = frozen_units_for(&project, "api");

    // The foreign error is re-exported into `api`'s ordinal space at 0 (no
    // local errors), with its fields/message carried over from `errs`.
    let slots = error_slots(&frozen);
    assert_eq!(
        slots,
        vec![(0u16, "NotFound".to_string(), Some("errs".to_string()))],
        "got {frozen:?}"
    );
    let reexport = frozen
        .iter()
        .find_map(|u| match u {
            FrozenUnit::Error(unit_items::Error { name, fields, message, .. }) if name == "NotFound" => {
                Some((fields.len(), message.clone()))
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(reexport, (1, "{self.id} is gone".to_string()));

    // ...and the function points at that ordinal.
    assert_eq!(only_function_throws(&frozen), vec![0u16]);
}

#[test]
fn test_local_errors_keep_low_ordinals_foreign_reexports_come_after() {
    let mut project = build_project();
    add_schema(
        &mut project,
        &["errs"],
        "error Denied {\n    message = \"no\"\n}\n",
    );
    add_schema(
        &mut project,
        &["api"],
        "use package::errs::Denied\n\n\
         error Local {\n    message = \"local\"\n}\n\
         protocol Store {\n    function act(u64) -> char[max 64] ! Denied;\n}\n",
    );

    interpret_context(&project).expect("compilation should succeed");
    let frozen = frozen_units_for(&project, "api");

    let slots = error_slots(&frozen);
    assert_eq!(
        slots,
        vec![
            (0u16, "Local".to_string(), None),
            (1u16, "Denied".to_string(), Some("errs".to_string())),
        ],
        "local error takes ordinal 0, the re-exported foreign one comes after"
    );
    assert_eq!(only_function_throws(&frozen), vec![1u16]);
}

// ===== CROSS-FILE TYPE ALIAS TESTS =====

/// The `KindValue` of `api::Response`'s first (only) field, for the tests
/// below - all exercise a `type` alias imported from another schema.
fn response_field_kind_value(
    frozen: &[FrozenUnit],
) -> &comline_core::schema::ir::frozen::types::TypeRef {
    frozen
        .iter()
        .find_map(|u| match u {
            FrozenUnit::Struct(unit_items::Struct { name, fields, .. }) if name == "Response" => match &fields[0] {
                FrozenUnit::Field(unit_items::Field { ty, .. }) => Some(ty),
                _ => None,
            },
            _ => None,
        })
        .expect("Response struct with one field")
}

#[test]
fn test_cross_file_type_alias_keeps_its_name_via_single_symbol_use() {
    use comline_core::schema::ir::frozen::types::TypeRef;

    let mut project = build_project();
    add_schema(&mut project, &["types"], "type UserId = u64\n");
    add_schema(
        &mut project,
        &["api"],
        "use package::types::UserId\n\nstruct Response {\n    id: UserId\n}\n",
    );

    interpret_context(&project).expect("compilation should succeed");

    let frozen = frozen_units_for(&project, "api");
    assert_eq!(
        response_field_kind_value(&frozen),
        &TypeRef::Named("UserId".to_string()),
        "a use-imported alias is a by-name reference, same as a struct/enum would be - the \
         import only needs to prove 'UserId' is a real, known symbol"
    );
}

#[test]
fn test_cross_file_type_alias_keeps_its_name_via_the_use_of_it() {
    use comline_core::schema::ir::frozen::types::TypeRef;

    let mut project = build_project();
    add_schema(&mut project, &["types"], "type UserId = u64\n");
    add_schema(
        &mut project,
        &["api"],
        // Was `use package::types` with a bare `id: UserId`, which brings in
        // only `types` now (core#290): the `use` names the alias.
        "use package::types::UserId\n\nstruct Response {\n    id: UserId\n}\n",
    );

    interpret_context(&project).expect("compilation should succeed");

    let frozen = frozen_units_for(&project, "api");
    assert_eq!(
        response_field_kind_value(&frozen),
        &TypeRef::Named("UserId".to_string())
    );
}

#[test]
fn test_cross_file_alias_chain_through_two_files_keeps_the_written_name() {
    use comline_core::schema::ir::frozen::types::TypeRef;

    let mut project = build_project();
    add_schema(&mut project, &["a"], "type Id = u64\n");
    add_schema(&mut project, &["b"], "use package::a::Id\n\ntype ForeignId = Id\n");
    add_schema(
        &mut project,
        &["c"],
        "use package::b::ForeignId\n\nstruct Response {\n    id: ForeignId\n}\n",
    );

    interpret_context(&project).expect("compilation should succeed");

    let frozen = frozen_units_for(&project, "c");
    assert_eq!(
        response_field_kind_value(&frozen),
        &TypeRef::Named("ForeignId".to_string()),
        "the field keeps exactly what was written, regardless of how many files/aliases the \
         chain behind that name spans - validity of the whole chain is `check_aliases`'s job, \
         not freezing's"
    );
}

#[test]
fn test_cross_file_alias_target_that_is_a_real_struct_is_not_inlined() {
    use comline_core::schema::ir::frozen::types::TypeRef;

    let mut project = build_project();
    add_schema(&mut project, &["types"], "struct User {\n    id: u64\n}\n");
    add_schema(
        &mut project,
        &["api"],
        // `User` is a real struct, not a `type` alias - must be left as a
        // by-name reference, not inlined into its field list.
        "use package::types::User\n\nstruct Response {\n    id: User\n}\n",
    );

    interpret_context(&project).expect("compilation should succeed");

    let frozen = frozen_units_for(&project, "api");
    assert_eq!(
        response_field_kind_value(&frozen),
        &TypeRef::Named("User".to_string()),
        "a real cross-file struct reference must stay a by-name reference, not be inlined"
    );
}

#[test]
fn test_type_alias_colliding_with_struct_name_fails_compilation() {
    let mut project = build_project();
    add_schema(
        &mut project,
        &["api"],
        "struct User {\n    id: u64\n}\ntype User = u64\n",
    );

    let result = interpret_context(&project);
    assert!(
        result.is_err(),
        "a type alias with the same name as a local struct should fail compilation, got {:?}",
        result
    );
}

#[test]
fn test_type_alias_cycle_fails_compilation() {
    let mut project = build_project();
    add_schema(&mut project, &["api"], "type A = B\ntype B = A\n");

    let result = interpret_context(&project);
    assert!(
        result.is_err(),
        "a cyclic type alias should fail compilation, got {:?}",
        result
    );
}

// A constant another schema declares is read for its value (core#168),
// followed through that schema's own constants.
#[test]
fn an_imported_constant_is_checked_where_it_is_named() {
    let mut project = build_project();
    add_schema(&mut project, &["limits"], "const BASE: u32 = 500\nconst MAX: u32 = BASE\nconst SMALL: u8 = 7\n");
    add_schema(
        &mut project,
        &["api"],
        "use package::limits::MAX\nuse package::limits::SMALL\n\nconst OWN: u32 = MAX\n\nstruct R {\n    a: u32 = MAX\n    b: u8 = SMALL\n}\n",
    );
    interpret_context(&project).expect("values that fit should build");

    let mut project = build_project();
    add_schema(&mut project, &["limits"], "const BASE: u32 = 500\nconst MAX: u32 = BASE\n");
    add_schema(&mut project, &["api"], "use package::limits::MAX\n\nstruct R {\n    a: u8 = MAX\n}\n");
    let error = interpret_context(&project).expect_err("500 doesn't fit a u8").to_string();
    assert!(error.contains("`MAX` is 500, which does not fit in `u8`"), "{error}");

    let mut project = build_project();
    add_schema(&mut project, &["limits"], "const MAX: u32 = 500\n");
    add_schema(&mut project, &["api"], "use package::limits\n\nconst OWN: u8 = limits::MAX\n");
    let error = interpret_context(&project).expect_err("500 doesn't fit a u8").to_string();
    assert!(error.contains("`limits::MAX` is 500, which does not fit in `u8`"), "{error}");
}

// A size can name a constant another schema declares (core#98).
#[test]
fn an_imported_constant_sizes_an_array() {
    let mut project = build_project();
    add_schema(&mut project, &["limits"], "const NAME: u32 = 24\n");
    add_schema(&mut project, &["api"], "use package::limits::NAME\n\nstruct R {\n    name: char[max NAME]\n}\n");
    interpret_context(&project).expect("an imported size should build");
    let frozen = frozen_units_for(&project, "api");
    let ty = frozen.iter().find_map(|u| match u {
        FrozenUnit::Struct(unit_items::Struct { fields, .. }) => match &fields[0] {
            FrozenUnit::Field(unit_items::Field { ty, .. }) => Some(ty.to_string()),
            _ => None,
        },
        _ => None,
    });
    assert_eq!(ty.as_deref(), Some("char[max 24]"));

    let mut project = build_project();
    add_schema(&mut project, &["limits"], "const NAME: s32 = 24\n");
    add_schema(&mut project, &["api"], "use package::limits::NAME\n\nstruct R {\n    name: char[max NAME]\n}\n");
    let error = interpret_context(&project).expect_err("a signed size is refused").to_string();
    assert!(error.contains("the maximum `NAME` isn't an unsigned integer constant"), "{error}");
}


// ---- Own schemas are reached only through `package::`, `parent::` or `self::`.

fn bare_path_errors(project: &ProjectContext, namespace: &[&str]) -> Vec<comline_core::diagnostics::Diagnostic> {
    use comline_core::schema::ir::compiler::import_resolver::check_imports;

    let namespace: Vec<String> = namespace.iter().map(|s| s.to_string()).collect();
    let schema = project
        .schema_contexts
        .iter()
        .find(|schema| schema.borrow().namespace == namespace)
        .expect("schema should exist");
    let declarations = schema.borrow().declarations.clone();
    check_imports(&declarations, &namespace, project).err().unwrap_or_default()
}

const TYPES: &str = "struct User {\n    id: u64\n}\n\nstruct Post {\n    id: u64\n}\n";

#[test]
fn test_a_bare_path_to_an_own_schema_is_an_error_with_a_fix_that_writes_package() {
    use comline_core::schema::ir::compiler::import_resolver::BARE_OWN_SCHEMA_PATH;

    // Each form of a `use`, and what the fix makes of it.
    let cases = [
        ("use types::User\n\nstruct R {\n    u: User\n}\n", "use package::types::User\n\nstruct R {\n    u: User\n}\n"),
        ("use types\n\nstruct R {\n    u: types::User\n}\n", "use package::types\n\nstruct R {\n    u: types::User\n}\n"),
        ("use types::*\n\nstruct R {\n    u: User\n}\n", "use package::types::*\n\nstruct R {\n    u: User\n}\n"),
        (
            "use types::{User, Post}\n\nstruct R {\n    u: User\n    p: Post\n}\n",
            "use package::types::{User, Post}\n\nstruct R {\n    u: User\n    p: Post\n}\n",
        ),
        ("use types::User as Account\n\nstruct R {\n    u: Account\n}\n", "use package::types::User as Account\n\nstruct R {\n    u: Account\n}\n"),
        // Where the path sits in the file doesn't matter.
        (
            "// the users\n\nuse   types::User\n\nstruct R {\n    u: User\n}\n",
            "// the users\n\nuse   package::types::User\n\nstruct R {\n    u: User\n}\n",
        ),
    ];
    for (source, fixed) in cases {
        let mut project = build_project();
        add_schema(&mut project, &["types"], TYPES);
        add_schema(&mut project, &["api"], source);

        let errors = bare_path_errors(&project, &["api"]);
        assert_eq!(errors.len(), 1, "{source}: {errors:?}");
        assert_eq!(errors[0].code, BARE_OWN_SCHEMA_PATH, "{source}");
        assert_eq!(errors[0].code.id, "import::bare-own-schema-path");
        let fix = errors[0].fix.as_ref().unwrap_or_else(|| panic!("{source}: no fix"));
        assert_eq!(fix.apply(source), fixed, "{source}");

        // The error stops the build, and what the fix writes builds, with the
        // references the import brought in (`types::User`) as they were.
        let error = interpret_context(&project).expect_err("a bare path to an own schema is refused").to_string();
        assert!(error.contains("import::bare-own-schema-path"), "{source}: {error}");
        let mut project = build_project();
        add_schema(&mut project, &["types"], TYPES);
        add_schema(&mut project, &["api"], fixed);
        assert!(bare_path_errors(&project, &["api"]).is_empty(), "{fixed}");
        interpret_context(&project).unwrap_or_else(|e| panic!("{fixed}: {e}"));
    }
}

#[test]
fn test_the_error_for_a_bare_path_says_what_to_write() {
    let mut project = build_project();
    add_schema(&mut project, &["types"], TYPES);
    add_schema(&mut project, &["api"], "use types::{User, Post}\n\nstruct R {\n    u: User\n}\n");

    let errors = bare_path_errors(&project, &["api"]);
    assert_eq!(errors[0].message, "'types::{User, Post}' is one of this package's own schemas, reached by a bare path");
    assert!(errors[0].help.as_deref().unwrap().contains("write `package::types::{User, Post}`"), "{:?}", errors[0].help);
    assert_eq!(errors[0].fix.as_ref().unwrap().title, "Write `package::types::{User, Post}`");
}

#[test]
fn test_a_bare_path_into_a_directory_of_the_package_gets_package_in_front() {
    let mut project = build_project();
    add_schema(&mut project, &["shapes", "models"], TYPES);
    add_schema(&mut project, &["shapes", "api"], "use shapes::models::User\n\nstruct R {\n    u: User\n}\n");

    let errors = bare_path_errors(&project, &["shapes", "api"]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    let source = "use shapes::models::User\n\nstruct R {\n    u: User\n}\n";
    assert_eq!(
        errors[0].fix.as_ref().unwrap().apply(source),
        "use package::shapes::models::User\n\nstruct R {\n    u: User\n}\n"
    );
}

#[test]
fn test_relative_paths_to_own_schemas_are_not_errors() {
    let mut project = build_project();
    add_schema(&mut project, &["shapes", "models"], TYPES);
    add_schema(&mut project, &["shapes", "package_path"], "use package::shapes::models::User\n\nstruct A {\n    u: User\n}\n");
    add_schema(&mut project, &["shapes", "parent_path"], "use parent::models::User\n\nstruct B {\n    u: User\n}\n");
    add_schema(&mut project, &["shapes", "self_path", "models"], TYPES);
    add_schema(&mut project, &["shapes", "self_path"], "use self::models::User\n\nstruct C {\n    u: User\n}\n");
    add_schema(&mut project, &["shapes", "models", "glob"], "use parent::*\n\nstruct D {\n    u: User\n}\n");

    for namespace in ["package_path", "parent_path", "self_path"] {
        let errors = bare_path_errors(&project, &["shapes", namespace]);
        assert!(errors.is_empty(), "{namespace}: {errors:?}");
    }
    let errors = bare_path_errors(&project, &["shapes", "models", "glob"]);
    assert!(errors.is_empty(), "{errors:?}");
}

#[cfg(feature = "deps")]
#[test]
fn test_a_bare_path_to_a_dependency_or_std_is_not_this_error() {
    let mut project = build_project_with_dependency();
    add_schema(&mut project, &["shared", "models"], "struct Thing {\n    id: u64\n}\n");
    add_schema(
        &mut project,
        &["api"],
        "use shared::models::Thing\nuse std::http::Request\n\nstruct R {\n    t: Thing\n    r: Request\n}\n",
    );

    let errors = bare_path_errors(&project, &["api"]);
    assert!(errors.iter().all(|e| e.code.id != "import::bare-own-schema-path"), "{errors:?}");
}

#[test]
fn test_a_path_that_matches_nothing_is_unresolved_not_a_bare_own_path() {
    let mut project = build_project();
    add_schema(&mut project, &["types"], TYPES);
    add_schema(&mut project, &["api"], "use typse::User\n\nstruct R {\n    u: User\n}\n");

    let errors = bare_path_errors(&project, &["api"]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].code.id, "import::unresolved");
    // Its fix is the typo's (core#286), not the bare path's: it writes the
    // schema it was close to, with `package::`.
    let fix = errors[0].fix.as_ref().expect("the typo's fix");
    assert_eq!(fix.title, "Write `package::types::User`");
}

// ---- `package::`, `parent::` and `self::` reach the package's own schemas only.

/// A schema of the dependency its namespace starts with, as a build brings it in.
fn add_dependency_schema(project: &mut ProjectContext, namespace: &[&str], source: &str) {
    add_schema(project, namespace, source);
    let schema = project.schema_contexts.last().expect("just added");
    schema.borrow_mut().provenance = Provenance::Dependency(namespace[0].to_string());
}

const MODELS: &str = "struct Thing {\n    id: u64\n}\n\nstruct Other {\n    id: u64\n}\n";

/// `api`, which `use`s `path`.
fn using(path: &str) -> String {
    format!("use {path}\n\nstruct R {{\n    id: u64\n}}\n")
}

/// `api` in a package that depends on `shared`, which depends on `base`.
fn beside_a_dependency(api: &str) -> ProjectContext {
    let mut project = build_project_with_dependency();
    add_schema(&mut project, &["api"], api);
    add_dependency_schema(&mut project, &["shared", "models"], MODELS);
    add_dependency_schema(&mut project, &["base", "units"], "type Id = u64\n");
    project
}

#[test]
fn test_a_path_from_the_packages_own_root_does_not_reach_a_dependency() {
    // It took the dependency's schema for one of the package's own, as both are
    // `shared::models` from the root of the project.
    let cases = [
        ("package::shared::models::Thing", "shared::models::Thing"),
        (
            "package::shared::models::{Thing, Other}",
            "shared::models::{Thing, Other}",
        ),
        ("package::shared::models::*", "shared::models::*"),
        ("package::shared::models", "shared::models"),
        ("package::shared::models as them", "shared::models as them"),
        ("package::shared", "shared"),
        ("parent::shared::models::Thing", "shared::models::Thing"),
    ];
    for (path, dependencys) in cases {
        let api = using(path);
        let errors = bare_path_errors(&beside_a_dependency(&api), &["api"]);
        assert_eq!(errors.len(), 1, "{path}: {errors:?}");
        assert_eq!(errors[0].code.id, "import::unresolved");
        let context = &errors[0].context;
        assert!(
            context.starts_with("no schema in this package matches 'package::shared"),
            "{path}: {context}"
        );

        // The fix writes the dependency's path, and that builds.
        let fixed = errors[0]
            .fix
            .as_ref()
            .unwrap_or_else(|| panic!("{path}: no fix"))
            .apply(&api);
        assert_eq!(fixed, using(dependencys));
        interpret_context(&beside_a_dependency(&fixed)).unwrap_or_else(|e| panic!("{fixed}: {e}"));
    }
}

#[test]
fn test_a_path_out_of_the_package_to_nothing_it_can_name_has_no_fix() {
    // The dependency has no such schema; only the dependency depends on `base`.
    for path in [
        "package::shared::nothing::Thing",
        "package::base::units::Id",
    ] {
        let errors = bare_path_errors(&beside_a_dependency(&using(path)), &["api"]);
        assert_eq!(errors.len(), 1, "{path}: {errors:?}");
        assert_eq!(
            errors[0].context,
            format!("no schema in this package matches '{path}'")
        );
        assert!(
            errors[0].help.is_none() && errors[0].fix.is_none(),
            "{:?}",
            errors[0]
        );
    }
}

#[test]
fn test_an_own_schema_beside_a_dependency_of_its_name_is_reached_from_the_own_root() {
    // A build refuses the folder; an editor reads it all the same.
    let project = |path: &str| {
        let mut project = beside_a_dependency(&using(path));
        add_schema(
            &mut project,
            &["shared", "mine"],
            "struct Mine {\n    id: u64\n}\n",
        );
        project
    };
    for path in [
        "package::shared::mine::Mine",
        "package::shared::mine",
        "package::shared",
    ] {
        let errors = bare_path_errors(&project(path), &["api"]);
        assert!(errors.is_empty(), "{path}: {errors:?}");
    }
    assert_eq!(
        bare_path_errors(&project("package::shared::models::Thing"), &["api"]).len(),
        1
    );
}

#[test]
fn test_std_is_not_reached_from_the_packages_own_root() {
    use comline_core::package::build::PackageSources;

    let build = |path: &str| PackageSources::new().schema(["api"], using(path)).compile();
    for path in ["std::http::Request", "std::http", "std"] {
        build(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let error = build(&format!("package::{path}"))
            .expect_err("not the package's")
            .to_string();
        assert!(
            error.contains(&format!(
                "no schema in this package matches 'package::{path}'"
            )),
            "{error}"
        );
        assert!(error.contains(&format!("write `{path}`")), "{error}");
    }
}
