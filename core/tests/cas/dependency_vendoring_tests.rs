// A dependency's frozen schema is vendored into the consumer's own CAS
// commit (a `dep_<name>` subtree), and a real content change in it bumps the
// consumer's version by the change's actual severity — not the blanket
// "Major" `analyze_config_changes` falls back to when it can't see schema
// content (core#6).

use std::fs;
use comline_core::schema::ir::frozen::unit_items;
use std::path::Path;

use comline_core::package::build::{build, BuildResult};
use comline_core::package::build::cas::objects::{Commit, EntryMode, Tree};
use comline_core::package::build::cas::{refs, ObjectStore};
use comline_core::package::build::VersionBump;
use comline_core::schema::ir::diff::{BreakingChange, NewFeature};
use tempfile::TempDir;

fn write_dependency(dir: &Path, schema: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("config.idp"),
        "congregation shared_types\nspecification_version = 1\n",
    )
    .unwrap();
    fs::write(dir.join("src/models.ids"), schema).unwrap();
}

fn write_consumer(dir: &Path, schema: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("config.idp"),
        "congregation consumer\n\
         specification_version = 1\n\
         \n\
         dependencies = {\n    \
             shared_types = {\n        \
                 path = \"../shared-types\"\n    \
             }\n\
         }\n",
    )
    .unwrap();
    fs::write(dir.join("src/api.ids"), schema).unwrap();
}

fn root_tree(root: &Path) -> (ObjectStore, Tree) {
    let store = ObjectStore::new(root);
    let head = refs::read_ref(root, refs::REF_HEAD_MAIN_FILENAME).unwrap();
    let commit = Commit::from_bytes(&store.read(&head).unwrap()).unwrap();
    let tree = Tree::from_bytes(&store.read(&commit.tree).unwrap()).unwrap();
    (store, tree)
}

const CONSUMER_SCHEMA: &str = "use shared_types::models::Thing\n\
    \n\
    struct Holder {\n    \
        thing: Thing\n\
    }\n";

#[test]
fn a_dependency_is_vendored_as_its_own_subtree() {
    let workspace = TempDir::new().unwrap();
    write_dependency(
        &workspace.path().join("shared-types"),
        "struct Thing {\n    id: u64\n}\n",
    );
    let consumer_dir = workspace.path().join("consumer");
    write_consumer(&consumer_dir, CONSUMER_SCHEMA);

    build(&consumer_dir).expect("build with a resolvable dependency");

    let (_store, tree) = root_tree(&consumer_dir);
    let dep_entry = tree
        .entries
        .iter()
        .find(|e| e.name == "dep_shared_types")
        .expect("root tree has a dep_shared_types entry");
    assert_eq!(dep_entry.mode, EntryMode::Tree);
}

/// What a version stores of a dependency is what the package was compiled
/// with, also where the dependency's files change while it is being built.
#[test]
fn a_dependency_is_stored_as_the_package_was_compiled_with_it() {
    let workspace = TempDir::new().unwrap();
    let dep_dir = workspace.path().join("shared-types");
    let consumer_dir = workspace.path().join("consumer");
    write_consumer(&consumer_dir, CONSUMER_SCHEMA);
    let mut stored = vec![];
    for then in ["struct Thing {\n    id: u64\n}\n", "struct Thing {\n    id: u64\n    more: u8\n}\n"] {
        write_dependency(&dep_dir, "struct Thing {\n    id: u64\n}\n");
        comline_core::package::build::build_with(&consumer_dir, |_| Ok(write_dependency(&dep_dir, then))).unwrap();
        let (_, tree) = root_tree(&consumer_dir);
        stored.push(tree.entries.into_iter().find(|e| e.name == "dep_shared_types").unwrap().hash);
        fs::remove_dir_all(consumer_dir.join(".comline")).unwrap();
    }
    assert_eq!(stored[0], stored[1]);
}

/// A package compiled from sources in memory has none of the dependencies it
/// declares: a version that says so by leaving them out isn't stored.
#[test]
fn dependencies_that_werent_compiled_arent_left_out() {
    let config = "congregation app\nspecification_version = 1\n\
        dependencies = {\n    shared_types = { path = \"../shared-types\" }\n}\n";
    let package = comline_core::package::build::PackageSources::new().config(config);
    let context = package.schema(["api"], "struct A {\n    id: u64\n}\n").compile().unwrap();
    let store = ObjectStore::scratch(Path::new("/nonexistent"));
    let refused = comline_core::package::build::cas::build::working_tree(&context, &store).unwrap_err();
    assert!(refused.to_string().contains("dependencies (shared_types) weren't compiled with it"), "{refused}");
}

#[test]
fn a_breaking_change_in_the_dependency_bumps_the_consumer_major() {
    let workspace = TempDir::new().unwrap();
    let dep_dir = workspace.path().join("shared-types");
    write_dependency(&dep_dir, "struct Thing {\n    id: u64\n}\n");
    let consumer_dir = workspace.path().join("consumer");
    write_consumer(&consumer_dir, CONSUMER_SCHEMA);

    let v1 = build(&consumer_dir).unwrap().current_version;
    assert_eq!(v1, "0.1.0-dev.1");
    comline_core::package::build::release(&consumer_dir, &Default::default()).unwrap();

    // Remove `id` from the dependency's struct — breaking.
    write_dependency(&dep_dir, "struct Thing {\n    name: char[max 64]\n}\n");
    let res = build(&consumer_dir).unwrap();

    assert_eq!(
        res.version_bump,
        VersionBump::Major,
        "a real breaking change in the dependency's schema, diffed for real, \
         not the config-level blanket Major"
    );
    assert_eq!(res.current_version, "0.2.0-dev.1");
}

#[test]
fn an_additive_change_in_the_dependency_bumps_the_consumer_minor_not_major() {
    let workspace = TempDir::new().unwrap();
    let dep_dir = workspace.path().join("shared-types");
    let kinds = |variants: &str| {
        format!("enum Kind {{\n{variants}}}\nstruct Thing {{\n    id: u64\n    kind: Kind\n}}\n")
    };
    write_dependency(&dep_dir, &kinds("    A\n"));
    let consumer_dir = workspace.path().join("consumer");
    write_consumer(&consumer_dir, CONSUMER_SCHEMA);

    build(&consumer_dir).unwrap();
    comline_core::package::build::release(&consumer_dir, &Default::default()).unwrap();

    // A variant appended to an enum the consumer reaches (through `Thing`):
    // additive, not breaking. This is the exact case the old blanket "any
    // dependency change = Major" got wrong.
    write_dependency(&dep_dir, &kinds("    A\n    B\n"));
    let res = build(&consumer_dir).unwrap();

    assert_eq!(
        res.version_bump,
        VersionBump::Minor,
        "an additive dependency change should bump minor, not the old blanket major"
    );
    assert_eq!(res.current_version, "0.1.1-dev.1");
    assert_eq!(res.dependency_changes.len(), 1, "listed under the dependency");
    assert!(res.schema_changes.as_ref().is_none_or(|c| c.is_empty()), "{:?}", res.schema_changes);
}

/// A package whose `shared/models.ids` moves into a dependency called
/// `shared`, or back: `own` says where it is.
fn write_shared(workspace: &Path, own: bool) -> std::path::PathBuf {
    let (package, dependency) = (workspace.join("package"), workspace.join("shared"));
    let thing = "struct Thing {\n    id: u64\n}\n";
    fs::create_dir_all(package.join("src")).unwrap();
    fs::write(package.join("src/api.ids"), "struct Ping {\n    n: u8\n}\n").unwrap();
    let mut config = "congregation package\nspecification_version = 1\n".to_string();
    if own {
        fs::create_dir_all(package.join("src/shared")).unwrap();
        fs::write(package.join("src/shared/models.ids"), thing).unwrap();
    } else {
        let _ = fs::remove_dir_all(package.join("src/shared"));
        fs::create_dir_all(dependency.join("src")).unwrap();
        fs::write(
            dependency.join("config.idp"),
            "congregation shared\nspecification_version = 1\n",
        )
        .unwrap();
        fs::write(dependency.join("src/models.ids"), thing).unwrap();
        config += "dependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n";
    }
    fs::write(package.join("config.idp"), config).unwrap();
    package
}

#[test]
fn a_schema_that_moves_into_a_dependency_of_its_name_is_removed() {
    // `use package::shared::models::Thing` has nothing to find any more,
    // though the dependency's schema is compiled as `shared::models` too.
    let workspace = TempDir::new().unwrap();
    build(&write_shared(workspace.path(), true)).unwrap();
    let res = build(&write_shared(workspace.path(), false)).unwrap();

    assert_eq!(res.version_bump, VersionBump::Major);
    assert_eq!(
        res.schema_changes.unwrap().breaking_changes,
        [BreakingChange::RemovedStruct {
            name: "Thing".into()
        }]
    );
}

#[test]
fn a_schema_that_moves_out_of_a_dependency_of_its_name_is_added() {
    let workspace = TempDir::new().unwrap();
    build(&write_shared(workspace.path(), false)).unwrap();
    let res = build(&write_shared(workspace.path(), true)).unwrap();

    let changes = res.schema_changes.unwrap();
    assert!(
        matches!(&changes.new_features[..], [NewFeature::AddedStruct { name, .. }] if name == "Thing"),
        "{changes:?}"
    );
}

#[test]
fn a_change_outside_the_consumers_reach_does_not_move_the_version() {
    let workspace = TempDir::new().unwrap();
    let dep_dir = workspace.path().join("shared-types");
    write_dependency(&dep_dir, "struct Thing {\n    id: u64\n}\nstruct Other {\n    id: u64\n}\n");
    let consumer_dir = workspace.path().join("consumer");
    write_consumer(&consumer_dir, CONSUMER_SCHEMA);

    build(&consumer_dir).unwrap();
    comline_core::package::build::release(&consumer_dir, &Default::default()).unwrap();

    // `Other` is never used: removing it, or adding another, is nothing to
    // the consumer.
    write_dependency(&dep_dir, "struct Thing {\n    id: u64\n}\nstruct Another {\n    id: u64\n}\n");
    let res = build(&consumer_dir).unwrap();
    assert_eq!(res.version_bump, VersionBump::None, "{:?}", res.dependency_changes);
    assert!(res.dependency_changes.is_empty());
}

#[test]
fn an_unchanged_dependency_contributes_no_bump() {
    let workspace = TempDir::new().unwrap();
    let dep_dir = workspace.path().join("shared-types");
    write_dependency(&dep_dir, "struct Thing {\n    id: u64\n}\n");
    let consumer_dir = workspace.path().join("consumer");
    write_consumer(&consumer_dir, CONSUMER_SCHEMA);

    build(&consumer_dir).unwrap();

    // Touch only the consumer's own schema (a docstring-only, patch-level
    // change) — the dependency itself hasn't moved.
    write_consumer(
        &consumer_dir,
        &format!("// just a comment\n{CONSUMER_SCHEMA}"),
    );
    let res = build(&consumer_dir).unwrap();

    // No structural change anywhere (a comment isn't a frozen unit), so nothing
    // new to commit at all.
    assert_eq!(res.version_bump, VersionBump::None);
}

/// A build of a consumer with the schema `api` against the dependency's schema
/// `after`, on top of a release against `before`.
fn rebuilt(before: &str, after: &str, api: &str) -> BuildResult {
    let workspace = TempDir::new().unwrap();
    let dep_dir = workspace.path().join("shared-types");
    write_dependency(&dep_dir, before);
    let consumer_dir = workspace.path().join("consumer");
    write_consumer(&consumer_dir, api);
    build(&consumer_dir).unwrap_or_else(|error| panic!("{api}\n{error}"));
    comline_core::package::build::release(&consumer_dir, &Default::default()).unwrap();
    write_dependency(&dep_dir, after);
    build(&consumer_dir).unwrap_or_else(|error| panic!("{api}\n{error}"))
}

/// A constant of the dependency's counts by what the consumer does with it,
/// however it names it.
#[test]
fn a_dependencys_constant_counts_by_the_consumers_use_of_it() {
    let short = "validator Short for string {\n    most: u32 = 1\n    validate {\n        assert(value.length <= params.most, \"too long\")\n    }\n}\n";
    for (uses, name) in [
        ("", "shared_types::models::MAX"),
        ("use shared_types::models", "models::MAX"),
        ("use shared_types::models as limits", "limits::MAX"),
        ("use shared_types::models::MAX", "MAX"),
        ("use shared_types::models::MAX as MOST", "MOST"),
    ] {
        let bump = |doc: &str| {
            let api = format!("{uses}\n\n{short}\nstruct Doc {{\n    {doc}\n}}\n");
            rebuilt("const MAX: u32 = 8\n", "const MAX: u32 = 4\n", &api).release_bump
        };
        // A text of 6 characters was accepted, and no longer is.
        let argument = format!("@validators = [Short(most = {name})]\n    text: char[max 9]");
        assert_eq!(bump(&argument), VersionBump::Major, "`{name}`, a validator's argument");
        let default = format!("size: u32 = {name}");
        assert_eq!(bump(&default), VersionBump::Patch, "`{name}`, a default");
    }
}

/// And by what the dependency's own schemas do with it, where the consumer
/// reaches those.
#[test]
fn a_dependencys_constant_counts_by_its_own_use_of_it() {
    let models = |max: u32| {
        format!(
            "const MAX: u32 = {max}\n\nstruct Thing {{\n    @validators = [Short()]\n    text: char[max 9]\n}}\n\nstruct Sized {{\n    size: u32 = MAX\n}}\n\n\
             validator Short for string {{\n    most: u32 = MAX\n    validate {{\n        assert(value.length <= params.most, \"too long\")\n    }}\n}}\n"
        )
    };
    let bump = |api: &str| rebuilt(&models(8), &models(4), api).release_bump;
    assert_eq!(bump(CONSUMER_SCHEMA), VersionBump::Major);
    // Nothing of the consumer's is checked by it.
    assert_eq!(bump(&CONSUMER_SCHEMA.replace("Thing", "Sized")), VersionBump::Patch);
    assert_eq!(bump("struct Doc {\n    id: u64\n}\n"), VersionBump::None);
}

/// What the consumer reaches of one dependency can be another's: `base`'s
/// `Data`, which only `shared_types` names, and `base`'s `MAX`, which only its
/// validator checks.
#[test]
fn a_dependency_is_reached_through_another() {
    let workspace = TempDir::new().unwrap();
    let write = |path: &str, text: &str| {
        let path = workspace.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    let base = |id: &str, max: u32| {
        write("base/src/models.ids", &format!("const MAX: u32 = {max}\n\nstruct Data {{\n    id: {id}\n}}\n"));
    };
    let depends = |package: &str, on: &[(&str, &str)]| {
        let on = on.iter().map(|(name, path)| format!("    {name} = {{ path = \"{path}\" }}\n")).collect::<String>();
        write(
            &format!("{package}/config.idp"),
            &format!("congregation {}\nspecification_version = 1\ndependencies = {{\n{on}}}\n", package.replace('-', "_")),
        );
    };
    write("base/config.idp", "congregation base\nspecification_version = 1\n");
    depends("shared-types", &[("base", "../base")]);
    write(
        "shared-types/src/models.ids",
        "use base::models\n\nstruct Thing {\n    data: models::Data\n}\n\nstruct Text {\n    @validators = [Short()]\n    text: char[max 9]\n}\n\n\
         validator Short for string {\n    most: u32 = models::MAX\n    validate {\n        assert(value.length <= params.most, \"too long\")\n    }\n}\n",
    );
    depends("consumer", &[("shared_types", "../shared-types"), ("base", "../base")]);
    let consumer = workspace.path().join("consumer");

    for (reaches, changed) in [("Thing", ("bool", 8)), ("Text", ("u64", 4))] {
        base("u64", 8);
        write("consumer/src/api.ids", &CONSUMER_SCHEMA.replace("Thing", reaches));
        build(&consumer).unwrap();
        comline_core::package::build::release(&consumer, &Default::default()).unwrap();
        base(changed.0, changed.1);
        let built = build(&consumer).unwrap();
        let names: Vec<&str> = built.dependency_changes.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["base"], "`{reaches}`");
        assert_eq!(built.release_bump, VersionBump::Major, "`{reaches}`");
    }
}

/// A schema the dependency renamed, with the consumer following it, is the
/// dependency's change: what the consumer uses of it is what it was.
#[test]
fn a_schema_a_dependency_renamed_has_what_it_had() {
    use comline_core::compat;

    let workspace = TempDir::new().unwrap();
    let dep_dir = workspace.path().join("shared-types");
    let consumer_dir = workspace.path().join("consumer");
    write_dependency(&dep_dir, "struct Thing {\n    id: u64\n}\n\nerror Failed {\n    message = \"failed\"\n    thing: Thing\n}\n\nstruct Unused {\n    id: u64\n}\n");
    let api = |schema: &str| {
        format!(
            "use shared_types::{schema}::{{Thing, Failed}}\n\nstruct Doc {{\n    thing: Thing\n}}\n\nprotocol Api {{\n    function get(id: u64) -> Doc ! Failed;\n}}\n"
        )
    };
    write_consumer(&consumer_dir, &api("models"));
    build(&consumer_dir).unwrap();
    comline_core::package::build::release(&consumer_dir, &Default::default()).unwrap();

    // What the consumer doesn't reach can change with it.
    let models = fs::read_to_string(dep_dir.join("src/models.ids")).unwrap();
    fs::write(dep_dir.join("src/things.ids"), models.replace("Unused", "Another")).unwrap();
    fs::remove_file(dep_dir.join("src/models.ids")).unwrap();
    write_consumer(&consumer_dir, &api("things"));
    let built = build(&consumer_dir).unwrap();

    let own = built.schema_changes.unwrap_or_default();
    assert!(own.is_empty(), "{own:?}");
    let [dependency] = built.dependency_changes.as_slice() else { panic!("{:?}", built.dependency_changes) };
    assert!(
        matches!(
            dependency.changes.breaking_changes.as_slice(),
            [BreakingChange::RenamedNamespace { old_name, new_name }]
                if old_name == "shared_types::models" && new_name == "shared_types::things"
        ) && dependency.changes.new_features.is_empty(),
        "{dependency:?}"
    );
    // Its name isn't on the wire.
    let facts = compat::facts(&consumer_dir, None).unwrap();
    assert_eq!(facts.protocols[0].line, "0.1.0");
}

/// A dependency's schemas can be named like its package. What the consumer's
/// copy of its error names is the package's `words` then too, not the `words`
/// in the folder of its name.
#[test]
fn a_change_to_a_dependencys_error_is_seen_whatever_its_schemas_are_called() {
    for folder in ["other", "shared_types"] {
        let workspace = TempDir::new().unwrap();
        let dep_dir = workspace.path().join("shared-types");
        let consumer_dir = workspace.path().join("consumer");
        let words = |of: &str, target: &str| {
            fs::create_dir_all(dep_dir.join("src").join(of)).unwrap();
            fs::write(dep_dir.join("src").join(of).join("words.ids"), format!("type Word = {target}\n")).unwrap();
        };
        write_dependency(&dep_dir, "use package::words\n\nerror Failed {\n    message = \"failed\"\n    word: words::Word\n}\n");
        words("", "char[max 8]");
        words(folder, "u64");
        write_consumer(&consumer_dir, "protocol Api {\n    function get(id: u64) -> u64 ! shared_types::models::Failed;\n}\n");
        build(&consumer_dir).unwrap();
        comline_core::package::build::release(&consumer_dir, &Default::default()).unwrap();

        words("", "char[max 9]");
        let own = build(&consumer_dir).unwrap().schema_changes.unwrap_or_default();
        assert!(
            matches!(own.breaking_changes.as_slice(), [BreakingChange::ChangedFieldType { .. }]),
            "beside `{folder}`: {own:?}"
        );
    }
}

/// One the consumer reaches nothing of can be called anything.
#[test]
fn a_schema_out_of_reach_can_be_renamed() {
    let workspace = TempDir::new().unwrap();
    let dep_dir = workspace.path().join("shared-types");
    let consumer_dir = workspace.path().join("consumer");
    write_dependency(&dep_dir, "struct Thing {\n    id: u64\n}\n");
    fs::write(dep_dir.join("src/internal.ids"), "struct Hidden {\n    id: u64\n}\n").unwrap();
    write_consumer(&consumer_dir, CONSUMER_SCHEMA);
    build(&consumer_dir).unwrap();
    comline_core::package::build::release(&consumer_dir, &Default::default()).unwrap();

    fs::rename(dep_dir.join("src/internal.ids"), dep_dir.join("src/hidden.ids")).unwrap();
    let built = build(&consumer_dir).unwrap();
    assert!(built.dependency_changes.is_empty(), "{:?}", built.dependency_changes);
    assert_eq!(built.release_bump, VersionBump::None);
}

/// The type a dependency's alias stands for is the same written either way.
#[test]
fn a_dependencys_alias_for_a_type_is_that_type() {
    let thing = |id: &str| format!("type Id = u64\n\nstruct Thing {{\n    id: {id}\n}}\n");
    for (before, after) in [("u64", "Id"), ("Id", "u64"), ("Id", "package::models::Id")] {
        let built = rebuilt(&thing(before), &thing(after), CONSUMER_SCHEMA);
        assert!(built.release_bump <= VersionBump::Patch, "`{before}` to `{after}`: {:?}", built.dependency_changes);
    }
}

/// The errors a dependency's protocol throws are in reach with it, so a change
/// to what it throws names them.
#[test]
fn what_a_dependencys_protocol_throws_is_reached_with_it() {
    let models = |thrown: &str| {
        let errors = ["Missing", "Refused"].map(|name| format!("error {name} {{\n    message = \"no\"\n}}\n"));
        format!("{}\nprotocol Things {{\n    function get(id: u64) -> u64 ! {thrown};\n}}\n", errors.join("\n"))
    };
    let built = rebuilt(&models("Missing"), &models("Refused"), "use shared_types::models\n");
    let [dependency] = built.dependency_changes.as_slice() else {
        panic!("{:?}", built.dependency_changes);
    };
    assert!(
        matches!(
            (dependency.changes.breaking_changes.as_slice(), dependency.changes.new_features.as_slice()),
            (
                [BreakingChange::RemovedThrownError { error: removed, .. }],
                [NewFeature::AddedThrownError { error: added, .. }],
            ) if removed == "Missing" && added == "Refused"
        ),
        "{dependency:?}"
    );
}

#[test]
fn a_dependency_whose_schemas_import_each_other_still_builds() {
    let workspace = TempDir::new().unwrap();
    let dependency = workspace.path().join("shared-types");
    write_dependency(&dependency, "use package::common::Base\n\nstruct Thing {\n    base: Base\n}\n");
    fs::write(dependency.join("src/common.ids"), "struct Base {\n    id: u64\n}\n").unwrap();
    let consumer_dir = workspace.path().join("consumer");
    write_consumer(&consumer_dir, CONSUMER_SCHEMA);

    build(&consumer_dir).expect("the dependency's own imports resolve against the dependency");
}

#[test]
fn an_import_the_dependency_does_not_declare_fails_the_build() {
    let workspace = TempDir::new().unwrap();
    write_dependency(&workspace.path().join("shared-types"), "struct Thing {\n    id: u64\n}\n");
    let consumer_dir = workspace.path().join("consumer");
    write_consumer(&consumer_dir, "use shared_types::models::Thign\n\nstruct Holder {\n    id: u64\n}\n");

    let error = build(&consumer_dir).expect_err("an unresolved import should fail the build").to_string();
    assert!(error.contains("schema 'shared_types::models' doesn't declare 'Thign'"), "{error}");
    assert!(error.contains("did you mean 'Thing'?"), "{error}");
}

#[test]
fn a_typo_in_the_dependency_name_fails_the_build() {
    let workspace = TempDir::new().unwrap();
    write_dependency(&workspace.path().join("shared-types"), "struct Thing {\n    id: u64\n}\n");
    let consumer_dir = workspace.path().join("consumer");
    write_consumer(&consumer_dir, "use shared_typse::models::Thing\n\nstruct Holder {\n    id: u64\n}\n");

    let error = build(&consumer_dir).expect_err("an unresolved import should fail the build").to_string();
    assert!(error.contains("did you mean 'shared_types'?"), "{error}");
}


/// Every schema in `context` with its frozen units, by namespace.
fn frozen_by_namespace(
    context: &comline_core::package::config::ir::context::ProjectContext,
) -> Vec<(String, Vec<comline_core::schema::ir::frozen::unit::FrozenUnit>)> {
    context
        .schema_contexts
        .iter()
        .map(|schema| {
            let schema = schema.borrow();
            let frozen = schema.frozen_schema.borrow().clone().unwrap();
            (schema.namespace_joined(), frozen)
        })
        .collect()
}

#[test]
fn a_dependency_is_taken_as_its_own_compile_froze_it() {
    use comline_core::package::build::compile_package;
    use comline_core::schema::ir::frozen::unit::FrozenUnit;

    let workspace = TempDir::new().unwrap();
    let dependency = workspace.path().join("shared-types");
    write_dependency(&dependency, "struct Thing {\n    id: u64\n}\n");
    fs::write(
        dependency.join("src/api.ids"),
        "use package::models::Thing\n\nprotocol Things {\n    function get(id: u64) -> Thing;\n}\n",
    )
    .unwrap();
    let consumer = workspace.path().join("consumer");
    write_consumer(&consumer, CONSUMER_SCHEMA);

    let alone = frozen_by_namespace(&compile_package(&dependency).unwrap());
    let in_consumer = frozen_by_namespace(&compile_package(&consumer).unwrap());

    assert_eq!(alone.len(), 2);
    for (namespace, units) in alone {
        let prefixed = format!("shared_types::{namespace}");
        let expected: Vec<FrozenUnit> = units
            .into_iter()
            .map(|unit| match unit {
                FrozenUnit::Namespace(_) => FrozenUnit::Namespace(prefixed.clone()),
                other => other,
            })
            .collect();
        let found = in_consumer
            .iter()
            .find(|(n, _)| *n == prefixed)
            .unwrap_or_else(|| panic!("no `{prefixed}` in the consumer"));
        assert_eq!(found.1, expected, "`{prefixed}`");
    }
}

#[test]
fn a_dependency_keeps_its_own_settings_and_default_handshake() {
    use comline_core::package::build::compile_package;
    use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};

    let workspace = TempDir::new().unwrap();
    let dependency = workspace.path().join("shared-types");
    write_dependency(&dependency, "struct Thing {\n    id: u64\n}\n");
    // `@unverified` is off by default; this package allows it, and its
    // protocols run no handshake unless they say otherwise.
    fs::write(
        dependency.join("config.idp"),
        "congregation shared_types\nspecification_version = 1\nwire = { handshake = \"none\" }\n\
         settings = { annotations = { unverified = { allowed = true } } }\n",
    )
    .unwrap();
    fs::write(
        dependency.join("src/api.ids"),
        "@unverified = \"the 2009 gateway\"\nprotocol Legacy {\n    function ping();\n}\n",
    )
    .unwrap();
    let consumer = workspace.path().join("consumer");
    write_consumer(&consumer, CONSUMER_SCHEMA);
    // The consumer allows neither, and accepts what `Legacy` gives up.
    let manifest = fs::read_to_string(consumer.join("config.idp")).unwrap().replace(
        "path = \"../shared-types\"",
        "path = \"../shared-types\"\n        accept_unverified = { Legacy = [\"schema_agreement\", \"wire_agreement\"] }",
    );
    fs::write(consumer.join("config.idp"), manifest).unwrap();

    let context = compile_package(&consumer).unwrap();
    let frozen = frozen_by_namespace(&context);
    let (_, api) = frozen.iter().find(|(n, _)| n == "shared_types::api").unwrap();
    let parameters = api
        .iter()
        .find_map(|unit| match unit {
            FrozenUnit::Protocol(unit_items::Protocol { name, parameters, .. }) if name == "Legacy" => Some(parameters),
            _ => None,
        })
        .unwrap();
    assert!(parameters.contains(&FrozenUnit::Property {
        name: "handshake".to_string(),
        value: ConfigValue::Str("none".to_string()),
    }));
}

/// What a dependency declares about itself, its `code_generation.languages`
/// say, reaches the consumer's context under the dependency's name, even
/// though only its schemas are merged.
#[test]
fn a_dependencys_config_reaches_the_consumers_context() {
    use comline_core::package::config::ir::frozen::FrozenUnit as ConfigUnit;

    let workspace = TempDir::new().unwrap();
    let dependency = workspace.path().join("shared-types");
    write_dependency(&dependency, "struct Thing {\n    id: u64\n}\n");
    fs::write(
        dependency.join("config.idp"),
        "congregation shared_types\nspecification_version = 1\n\n\
         code_generation = {\n    languages = {\n        rust#1.90.0 = {}\n    }\n}\n",
    )
    .unwrap();
    let consumer_dir = workspace.path().join("consumer");
    write_consumer(&consumer_dir, CONSUMER_SCHEMA);

    let context = comline_core::package::build::compile_package(&consumer_dir).unwrap();
    let [(name, config)] = context.dependency_configs.as_slice() else {
        panic!("one dependency, got {:?}", context.dependency_configs.iter().map(|(n, _)| n).collect::<Vec<_>>());
    };
    assert_eq!(name, "shared_types");
    assert!(
        config.iter().any(|u| matches!(u, ConfigUnit::CodeGeneration(g) if g.name == "rust#1.90.0")),
        "{config:?}"
    );
}
