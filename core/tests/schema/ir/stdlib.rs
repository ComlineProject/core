// `use std::…`: the embedded standard library, through the real compile path
// (`PackageSources`, which merges the std schemas a package imports).

use std::path::Path;

use comline_core::package::build::{compile_package, PackageSources};
use comline_core::package::config::ir::context::ProjectContext;
use comline_core::package::embedded::{self, STD};

fn namespaces(context: &ProjectContext) -> Vec<String> {
    context.schema_contexts.iter().map(|schema| schema.borrow().namespace_joined()).collect()
}

fn compile(schemas: &[(&[&str], &str)]) -> eyre::Result<ProjectContext> {
    let mut sources = PackageSources::new();
    for (namespace, source) in schemas {
        sources = sources.schema(namespace.iter().copied(), *source);
    }
    sources.compile()
}

#[test]
fn a_std_type_is_usable() {
    let context = compile(&[(
        &["api"],
        "use std::http::{Request, Response}\n\nstruct Exchange {\n    request: Request\n    response: Response\n}\n",
    )])
    .expect("std types should resolve");

    assert_eq!(namespaces(&context), ["api", "std::http"], "only the std schema it imports");
}

#[test]
fn a_std_validator_is_usable() {
    compile(&[(
        &["users"],
        "use std::validators::StringBounds\n\nstruct User {\n    @validators = [StringBounds(min_chars = 3, max_chars = 32)]\n    name: char[max 32]\n}\n",
    )])
    .expect("a std validator should resolve");
}

#[test]
fn a_package_without_std_gets_none_of_it() {
    let context = compile(&[(&["api"], "struct A {\n    id: u64\n}\n")]).unwrap();
    assert_eq!(namespaces(&context), ["api"]);
}

#[test]
fn std_can_go_by_another_name() {
    let source = "use std as s\n\nstruct A {\n    @validators = [s::validators::MinChars(min = 1)]\n    uri: char[max 8]\n    r: s::http::Request\n}\n";
    let context = compile(&[(&["api"], source)]).expect("`s` is `std`");
    assert_eq!(namespaces(&context), ["api", "std::http", "std::validators"]);
}

/// A package has std as its own package compiled it, but for where it is.
#[test]
fn std_is_what_its_own_package_compiled() {
    use comline_core::schema::ir::frozen::unit::FrozenUnit;

    let own = embedded::compile(&STD).expect("std should compile");
    let using = compile(&[(&["api"], "use std::http\nuse std::validators\n")]).unwrap();
    let units = |context: &ProjectContext| -> Vec<Vec<FrozenUnit>> {
        let of = |unit: &FrozenUnit| !matches!(unit, FrozenUnit::Namespace(_));
        let schemas = context.schema_contexts.iter().map(|schema| schema.borrow().frozen_schema.borrow().clone().unwrap());
        schemas.map(|units| units.into_iter().filter(of).collect()).collect()
    };
    assert_eq!(namespaces(&own), ["http", "validators"]);
    assert_eq!(namespaces(&using), ["api", "std::http", "std::validators"]);
    assert_eq!(units(&own), units(&using)[1..]);
}

/// Its schemas can't be given to a build under std's name: they'd be a second std.
#[test]
fn a_schema_in_memory_cannot_be_named_like_std() {
    let error = compile(&[(&["std", "http"], "struct Request {\n    id: u64\n}\n")])
        .expect_err("`std` is taken")
        .to_string();
    assert!(error.contains("schema 'std/http.ids' is named like the standard library"), "{error}");
}

/// What the package's own config gives rise to is said on a schema of its own.
#[test]
fn a_warning_about_the_config_is_not_on_std() {
    let context = PackageSources::new()
        .config(
            "congregation test\nspecification_version = 1\nunverified = { version_honesty = \"none does\" }\n\
             settings = { annotations = { unverified = { allowed = true } } }\n",
        )
        .schema(["api"], "use std::http::Request\n\nstruct A {\n    r: Request\n}\n")
        .compile()
        .unwrap();
    let warned: Vec<String> = context
        .schema_contexts
        .iter()
        .filter(|schema| !schema.borrow().warnings.borrow().is_empty())
        .map(|schema| schema.borrow().namespace_joined())
        .collect();
    assert_eq!(warned, ["api"]);
}

#[test]
fn a_typo_in_a_std_path_is_rejected_with_a_suggestion() {
    let error = compile(&[(&["api"], "use std::htp::Request\n\nstruct A {\n    r: Request\n}\n")])
        .expect_err("an unknown std path should fail")
        .to_string();
    assert!(error.contains("std has no schema matching 'std::htp::Request' - did you mean 'std::http'?"), "{error}");

    let error = compile(&[(&["api"], "use std::http::Reqest\n\nstruct A {\n    id: u64\n}\n")])
        .expect_err("an undeclared std item should fail")
        .to_string();
    assert!(error.contains("schema 'std::http' doesn't declare 'Reqest' - did you mean 'Request'?"), "{error}");
}

/// Whether or not the package uses std elsewhere.
#[test]
fn a_typo_of_std_itself_is_rejected_with_a_suggestion() {
    for other in ["", "use std::validators\n"] {
        let error = compile(&[(&["api"], &format!("{other}use sdt::http::Request\n\nstruct A {{\n    id: u64\n}}\n"))])
            .expect_err("nothing is called `sdt`")
            .to_string();
        assert!(error.contains("matches 'sdt::http::Request' - did you mean 'std'?"), "{other:?}: {error}");
    }
}

/// Its directory is a package like any other: the docs site renders std's pages by
/// running `comline doc` on it.
#[test]
fn stds_directory_compiles_as_any_package_does() {
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../core_stdlib/packages/std");
    let context = compile_package(&std).expect("std's directory should compile from disk");

    let mut on_disk = namespaces(&context);
    on_disk.sort();
    let mut embedded: Vec<String> = STD.schemas().map(|(namespace, _)| namespace[1..].join("::")).collect();
    embedded.sort();
    assert_eq!(on_disk, embedded);
}

#[test]
fn std_and_each_of_its_modules_document_themselves() {
    use comline_core::schema::idl::module_docs::module_docs;

    assert!(module_docs(STD.manifest).is_some(), "std's config.idp needs a `//!` header");
    for (namespace, source) in STD.schemas() {
        assert!(
            module_docs(source).is_some(),
            "std::{} needs a `//!` module docstring",
            namespace[1..].join("::")
        );
    }
}
