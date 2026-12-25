// Two versions are compared by what their names stand for, not by how each is
// written (core#392). `references.rs` and `names.rs` hold what a name stands
// for in one version. These hold that the comparison reads it the same way:
// in each version, and in the schema that writes the name.

use super::names::{compile, constant_places, spellings, thrower, validator_places};
use comline_core::doc::frozen_schemas;
use comline_core::schema::ir::diff::{
    analyze_package_changes, analyze_schema_changes, BreakingChange, Modification, NewFeature,
    SchemaChanges,
};
use comline_core::schema::ir::frozen::unit::{schema_namespace, FrozenUnit};

/// A version of a package: its schemas, as a build freezes them.
type Version = Vec<Vec<FrozenUnit>>;

fn version(schemas: &[(&str, &str)]) -> Version {
    let project = compile(schemas).unwrap_or_else(|error| panic!("{schemas:#?}: {error}"));
    frozen_schemas(&project)
}

/// Each change `old` to `new` is, by its bump and its `kind`.
fn said(old: &Version, new: &Version) -> Vec<String> {
    kinds(&analyze_package_changes(old, new))
}

fn kinds(changes: &SchemaChanges) -> Vec<String> {
    fn each<C: serde::Serialize>(bump: &str, changes: &[C]) -> Vec<String> {
        let kind = |change| serde_json::to_value(change).unwrap()["kind"].as_str().unwrap().to_string();
        changes.iter().map(|change| format!("{bump} {}", kind(change))).collect()
    }
    let SchemaChanges { breaking_changes, new_features, modifications } = changes;
    [each("major", breaking_changes), each("minor", new_features), each("patch", modifications)].concat()
}

/// A schema with one of everything. `one` and `other` have the same names, and
/// not one thing in common.
fn one_of_everything(limit: u32, id: &str) -> String {
    format!(
        "const LIMIT: u32 = {limit}\n\ntype Id = {id}\n\nstruct Data {{\n    id: {id}\n}}\n\nstruct User {{\n    id: {id}\n}}\n\n\
         error Failed {{\n    message = \"failed\"\n    code: {id}\n}}\n\n\
         validator Short for string {{\n    most: u32 = {limit}\n    validate {{\n        assert(value.length <= params.most, \"too long\")\n    }}\n}}\n"
    )
}

/// `api` beside them.
fn with_both(api: &str) -> Version {
    version(&[("one", &one_of_everything(5, "u32")), ("other", &one_of_everything(9, "u64")), ("api", api)])
}

/// Each of `apis` beside `one` and `other`: all of them built at once, and then
/// each taken with those two alone.
fn each_beside(one: &str, other: &str, apis: impl Iterator<Item = String>) -> Vec<Version> {
    let apis: Vec<(String, String)> = apis.enumerate().map(|(n, api)| (format!("api{n}"), api)).collect();
    let mut schemas = vec![("one", one), ("other", other)];
    schemas.extend(apis.iter().map(|(name, api)| (name.as_str(), api.as_str())));
    let built = version(&schemas);
    let named = |name: &str| {
        let found = built.iter().find(|units| schema_namespace(units) == Some(name));
        found.expect("it was built").clone()
    };
    apis.iter().map(|(name, _)| vec![named("one"), named("other"), named(name)]).collect()
}

/// The items of `one` and `other` that `api` names below.
const ITEMS: [&str; 4] = ["User", "LIMIT", "Failed", "Short"];

/// Each place `item` can go, in a schema that writes it `name` after `uses`,
/// and what it is for the name to stand for the other schema's there.
fn places(item: &str, uses: &str, name: &str) -> Vec<(&'static str, String, &'static [&'static str])> {
    let schema = |rest: &str| format!("{uses}\n\n{rest}\n");
    match item {
        "User" => vec![
            ("a field", schema(&format!("struct Doc {{\n    user: {name}\n}}")), &["major changed_field_type"]),
            ("an array", schema(&format!("struct Doc {{\n    users: {name}[max 4]\n}}")), &["major changed_field_type"]),
            ("a union", schema(&format!("struct Doc {{\n    who: union(bool {name})\n}}")), &["major changed_field_type"]),
            (
                "an error's field",
                schema(&format!("error Bad {{\n    message = \"bad\"\n    user: {name}\n}}")),
                &["major changed_field_type"],
            ),
            ("an alias", schema(&format!("type Person = {name}")), &["major changed_type_alias_target"]),
            (
                "an argument",
                schema(&format!("protocol P {{\n    function f(user: {name});\n}}")),
                &["major changed_function_signature"],
            ),
            (
                "a return",
                schema(&format!("protocol P {{\n    function f() -> {name};\n}}")),
                &["major changed_function_signature"],
            ),
        ],
        "LIMIT" => {
            let change = |place| -> &'static [&'static str] {
                match place {
                    // A size is stored as the number it comes to.
                    "a maximum" | "a length" => &["major changed_field_type"],
                    "a default" | "an error's default" => &["patch changed_field_default"],
                    "a constant's value" => &["minor changed_constant_value"],
                    "a validator's argument" | "an alias's validator" => &["major validation_tightened"],
                    "a parameter's default" => &["major changed_validator"],
                    other => panic!("what is it for {other} to change?"),
                }
            };
            constant_places(uses, name).into_iter().map(|(place, api)| (place, api, change(place))).collect()
        }
        "Failed" => vec![(
            "a thrown error",
            thrower(uses, name),
            &["major removed_thrown_error", "minor added_thrown_error"],
        )],
        "Short" => {
            let change = |place| -> &'static [&'static str] {
                // What an argument is given isn't checked yet (core#379), so
                // it isn't compared either.
                if place == "an argument" { &[] } else { &["major validation_tightened"] }
            };
            validator_places(uses, name).into_iter().map(|(place, api)| (place, api, change(place))).collect()
        }
        other => panic!("no places for {other}"),
    }
}

/// A package that writes a name in `place`, and what it is for the name to
/// stand for the other schema's there.
struct Placed {
    place: &'static str,
    change: &'static [&'static str],
    version: Version,
}

/// One for each of [`places`].
fn placed(item: &str, uses: &str, name: &str) -> Vec<Placed> {
    let places = places(item, uses, name);
    let (one, other) = (one_of_everything(5, "u32"), one_of_everything(9, "u64"));
    let versions = each_beside(&one, &other, places.iter().map(|(_, api, _)| api.clone()));
    let placed = places.into_iter().zip(versions);
    placed.map(|((place, _, change), version)| Placed { place, change, version }).collect()
}

// ---- One thing, by any name.

#[test]
fn a_name_written_another_way_is_no_change_and_a_types_a_patch() {
    let mut wrong = vec![];
    for item in ITEMS {
        let spellings = spellings("one", item);
        let (uses, name, _) = &spellings[0];
        let plain = placed(item, uses, name);
        for (uses, name, frozen) in &spellings[1..] {
            // The reader of the generated code sees another type name.
            let respelled = item == "User" && frozen != item;
            let expected: &[&str] = if respelled { &["patch type_respelled"] } else { &[] };
            for (plain, spelled) in plain.iter().zip(&placed(item, uses, name)) {
                for (old, new) in [(plain, spelled), (spelled, plain)] {
                    let changes = said(&old.version, &new.version);
                    if changes != expected {
                        wrong.push(format!("{}, `{uses}`, `{name}`: {changes:?}, not {expected:?}", old.place));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_renamed_schema_has_what_it_had() {
    let everything = one_of_everything(5, "u32");
    let api = |uses: &str, of: &str| {
        format!(
            "{uses}\n\nstruct Doc {{\n    user: {of}User\n    size: u32 = {of}LIMIT\n    @validators = [{of}Short(most = {of}LIMIT)]\n    title: char[max 40]\n}}\n\n\
             protocol P {{\n    function f(user: {of}User) -> {of}User ! {of}Failed;\n}}\n"
        )
    };
    let named = |schema: &str, uses: &str, of: &str| {
        version(&[(schema, everything.as_str()), ("api", &api(&uses.replace("$", schema), &of.replace("$", schema)))])
    };
    let items = "use package::$::{User, LIMIT, Short, Failed}";
    let old = named("one", items, "");
    assert_eq!(said(&old, &named("first", items, "")), ["major renamed_namespace"]);
    // By path, a type is written another way; the rest of it isn't reported.
    let old = named("one", "", "package::$::");
    let changes = said(&old, &named("first", "", "package::$::"));
    assert_eq!(changes, ["major renamed_namespace", "patch type_respelled", "patch type_respelled"]);

    // The copy of an error it throws is no declaration of its own.
    let api = |name: &str, throws: &str| {
        let api = format!("struct Doc {{\n    id: u64\n}}\n\nprotocol P {{\n    function f() -> u64{throws};\n}}\n");
        version(&[("one", everything.as_str()), (name, &api)])
    };
    let changes = said(&api("api", " ! package::one::Failed"), &api("web", ""));
    assert_eq!(changes, ["major renamed_namespace", "major removed_error", "major removed_thrown_error"]);

    // One that has other things is another schema.
    let user = version(&[("one", "struct User {\n    id: u64\n}\n")]);
    let data = version(&[("first", "struct Data {\n    id: u64\n}\n")]);
    assert_eq!(said(&user, &data), ["major removed_struct", "minor added_struct"]);
}

// ---- One name, for another thing.

#[test]
fn a_name_that_leads_to_another_item_is_a_change() {
    let mut wrong = vec![];
    for item in ITEMS {
        for (one, other) in spellings("one", item).iter().zip(&spellings("other", item)) {
            let [(uses, name, _), (other_uses, other_name, _)] = [one, other];
            for (old, new) in placed(item, uses, name).iter().zip(&placed(item, other_uses, other_name)) {
                let (changes, expected) = (said(&old.version, &new.version), old.change);
                if changes != expected {
                    wrong.push(format!(
                        "{}, `{uses}`, `{name}` to `{other_uses}`, `{other_name}`: {changes:?}, not {expected:?}",
                        old.place
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn two_of_one_name_are_told_apart_by_path() {
    let api = |schema: &str| {
        format!(
            "use package::{schema}::{{User, Failed}}\n\ntype Person = User\n\nstruct Doc {{\n    users: User[max 4]\n}}\n\n\
             protocol P {{\n    function f(user: User) -> u64 ! Failed;\n}}\n"
        )
    };
    let changes = analyze_package_changes(&with_both(&api("one")), &with_both(&api("other")));
    let named = |kind: &dyn Fn(&BreakingChange) -> Option<String>| {
        changes.breaking_changes.iter().find_map(kind).unwrap_or_else(|| panic!("{changes:?}"))
    };
    let field = named(&|change| match change {
        BreakingChange::ChangedFieldType { old_type, new_type, .. } => Some(format!("{old_type} → {new_type}")),
        _ => None,
    });
    assert_eq!(field, "User[max 4] (one::User[max 4]) → User[max 4] (other::User[max 4])");
    let alias = named(&|change| match change {
        BreakingChange::ChangedTypeAliasTarget { old_target, new_target, .. } => {
            Some(format!("{old_target} → {new_target}"))
        }
        _ => None,
    });
    assert_eq!(alias, "User (one::User) → User (other::User)");
    let function = named(&|change| match change {
        BreakingChange::ChangedFunctionSignature { details, .. } => Some(details.clone()),
        _ => None,
    });
    assert_eq!(function, "(user: one::User) -> u64 → (user: other::User) -> u64");
    let thrown = named(&|change| match change {
        BreakingChange::RemovedThrownError { error, .. } => Some(error.clone()),
        _ => None,
    });
    assert_eq!(thrown, "one::Failed");
    assert!(
        matches!(changes.new_features.as_slice(), [NewFeature::AddedThrownError { error, .. }] if error == "other::Failed"),
        "{changes:?}"
    );
}

/// What changed is what the alias stands for, so a message says that too.
#[test]
fn an_alias_is_shown_with_what_it_stands_for() {
    let with = |id: &str| version(&[("api", &format!("type Id = u64\n\nstruct Doc {{\n    id: {id}\n}}\n"))]);
    let changes = analyze_package_changes(&with("Id"), &with("u32"));
    let [BreakingChange::ChangedFieldType { old_type, new_type, .. }] = changes.breaking_changes.as_slice() else {
        panic!("{changes:?}");
    };
    assert_eq!((old_type.as_str(), new_type.as_str()), ("Id (u64)", "u32"));
}

/// `one` and `other` each have an `Id`, a `LIMIT` and a `Short`. What either
/// writes is its own, whichever is read last.
#[test]
fn a_name_is_read_in_the_schema_that_writes_it() {
    let (one, other) = (one_of_everything(5, "u32"), one_of_everything(9, "u64"));
    for (writer, limit, id) in [("one", 5, "u32"), ("other", 9, "u64")] {
        let (others_limit, others_id) = if limit == 5 { (9, "u64") } else { (5, "u32") };
        let package = |doc: String| {
            let of = |schema: &str, own: &str| if schema == writer { format!("{own}\n{doc}") } else { own.to_string() };
            version(&[("one", &of("one", &one)), ("other", &of("other", &other))])
        };
        let field = |ty: &str| package(format!("struct Doc {{\n    id: {ty}\n}}\n"));
        let title = |call: String| package(format!("struct Doc {{\n    @validators = [{call}]\n    title: char[max 40]\n}}\n"));

        let alias = field("Id");
        assert_eq!(said(&alias, &field(id)), ["patch type_respelled"], "{writer}'s `Id` is `{id}`");
        assert_eq!(said(&alias, &field(others_id)), ["major changed_field_type"], "{writer}'s `Id` isn't `{others_id}`");

        let left_out = title("Short()".to_string());
        let written = |most: u32| title(format!("Short(most = {most})"));
        assert!(said(&left_out, &written(limit)).is_empty(), "{writer}'s `Short` takes {limit}");
        assert_eq!(said(&left_out, &written(others_limit)), ["major validation_tightened"], "{writer}'s takes {limit}");
    }
}

/// What an alias stands for, the validators it has and what one takes where a
/// call leaves it out are written in the schema that declares each, with its
/// names.
#[test]
fn what_is_behind_a_name_is_read_where_it_is_declared() {
    let schema = |id: &str, limit: u32| {
        format!(
            "const LIMIT: u32 = {limit}\n\nstruct User {{\n    id: {id}\n}}\n\ntype Person = User\n\n\
             @validators = [Short()]\ntype Title = char[max 40]\n\ntype Heading = Title\n\n\
             validator Short for string {{\n    most: u32 = LIMIT\n    validate {{\n        assert(value.length <= params.most, \"too long\")\n    }}\n}}\n"
        )
    };
    let (one, other) = (schema("u32", 5), schema("u64", 9));
    let doc = |field: &str| {
        version(&[("one", &one), ("other", &other), ("api", &format!("struct Doc {{\n    {field}\n}}\n"))])
    };

    let person = doc("who: package::one::Person");
    assert_eq!(said(&person, &doc("who: package::one::User")), ["patch type_respelled"]);
    assert_eq!(said(&person, &doc("who: package::other::Person")), ["major changed_field_type"]);

    let heading = doc("text: package::one::Heading");
    for call in ["Short()", "Short(most = package::one::LIMIT)"] {
        let written = doc(&format!("@validators = [package::one::{call}]\n    text: char[max 40]"));
        assert_eq!(said(&heading, &written), ["patch type_respelled"], "{call}");
    }
    let tightened = ["major validation_tightened", "patch type_respelled"];
    assert_eq!(said(&heading, &doc("text: package::other::Heading")), tightened);
    assert_eq!(said(&heading, &doc("text: package::one::Title")), ["patch type_respelled"]);
}

/// A name for a text is a constant's, as it is for a number.
#[test]
fn a_constant_can_be_a_text() {
    let words = |word: &str| {
        format!(
            "const WORD: string = \"{word}\"\n\ntype Word = char[max 9]\n\n\
             validator Not for string {{\n    label: string = \"x\"\n    validate {{\n        assert(value.length > 0, \"no\")\n    }}\n}}\n"
        )
    };
    let with = |word: &str, uses: &str, doc: &str| {
        let api = format!("{uses}\n\nstruct Doc {{\n    {doc}\n}}\n");
        version(&[("one", &words(word)), ("other", &words("other")), ("api", &api)])
    };
    for (field, changed, counts) in [
        ("word: char[max 9] = $", "patch changed_field_default", "patch changed_constant_value"),
        ("word: package::one::Word = $", "patch changed_field_default", "patch changed_constant_value"),
        (
            "@validators = [package::one::Not(label = $)]\n    word: char[max 9]",
            "major validation_tightened",
            "major validation_tightened",
        ),
    ] {
        let doc = |name: &str| field.replace('$', name);
        let old = with("one", "use package::one::WORD", &doc("WORD"));
        assert!(said(&old, &with("one", "", &doc("package::one::WORD"))).is_empty(), "{field}");
        assert_eq!(said(&old, &with("one", "use package::other::WORD", &doc("WORD"))), [changed], "{field}");
        // Its own value, for the use this is of it.
        assert_eq!(said(&old, &with("two", "use package::one::WORD", &doc("WORD"))), [counts], "{field}");
    }
}

/// A constant's new value counts by what uses that constant (core#119), not by
/// what uses another of its name.
#[test]
fn a_constant_counts_by_its_own_uses() {
    let mut wrong = vec![];
    let with = |limit: u32, places: &[(&'static str, String)]| {
        let (one, other) = (one_of_everything(limit, "u32"), one_of_everything(9, "u64"));
        each_beside(&one, &other, places.iter().map(|(_, api)| api.clone()))
    };
    // `one`'s `Short` changes with it here: its own default is the number.
    let short = "major changed_validator";
    for (schema, its_own) in [("one", true), ("other", false)] {
        for (uses, name, _) in spellings(schema, "LIMIT") {
            let places = constant_places(&uses, &name);
            let versions = with(5, &places).into_iter().zip(with(6, &places));
            for ((place, _), (old, new)) in places.iter().zip(versions) {
                let expected: &[&str] = match *place {
                    _ if !its_own => &[short, "minor changed_constant_value"],
                    "a maximum" | "a length" => {
                        &["major changed_field_type", short, "minor changed_constant_value"]
                    }
                    "a default" | "an error's default" => &[short, "patch changed_constant_value"],
                    "a constant's value" => &[short, "minor changed_constant_value"],
                    _ => &["major validation_tightened", short],
                };
                let changes = said(&old, &new);
                if changes != expected {
                    wrong.push(format!("{place}, `{uses}`, `{name}`: {changes:?}, not {expected:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A use in either version counts: the new one can have written the number out.
#[test]
fn a_constant_counts_by_a_use_in_either_version() {
    let with = |limit: u32, size: &str| {
        version(&[("api", &format!("const LIMIT: u32 = {limit}\n\nstruct Doc {{\n    size: u32 = {size}\n}}\n"))])
    };
    for (old, new) in [("LIMIT", "1"), ("1", "LIMIT")] {
        let changes = said(&with(5, old), &with(6, new));
        assert_eq!(changes, ["patch changed_field_default", "patch changed_constant_value"], "`{old}` to `{new}`");
    }
}

/// The value of a field whose type is an enum is one of its variants, whatever
/// constant has the name. So is what a validator takes for one.
#[test]
fn a_variant_is_no_constant_of_its_name() {
    let roles = "enum Role {\n    Admin\n    Guest\n}\n";
    let api = |uses: &str, default: &str| {
        format!("use package::roles::Role\n{uses}\n\nstruct Doc {{\n    role: Role = {default}\n}}\n")
    };
    let with = |uses: &str, default: &str| {
        version(&[("roles", roles), ("one", "const Admin: u32 = 1\n"), ("api", &api(uses, default))])
    };
    let plain = with("", "Admin");
    assert!(said(&plain, &with("use package::one::Admin", "Admin")).is_empty());
    assert_eq!(said(&plain, &with("", "Guest")), ["patch changed_field_default"]);

    let api = |uses: &str, role: &str| {
        format!(
            "use package::roles::Role\n{uses}\n\nvalidator By for string {{\n    role: Role = Guest\n    validate {{\n        assert(value.length > 0, \"no\")\n    }}\n}}\n\n\
             struct Doc {{\n    @validators = [By(role = {role})]\n    title: char[max 40]\n}}\n"
        )
    };
    let with = |uses: &str, role: &str| {
        version(&[("roles", roles), ("one", "const Admin: u32 = 1\n"), ("api", &api(uses, role))])
    };
    let plain = with("", "Admin");
    assert!(said(&plain, &with("use package::one::Admin", "Admin")).is_empty());
    assert_eq!(said(&plain, &with("", "Guest")), ["major validation_tightened"]);
}

// ---- Validators.

/// A call says what the validator checks, so writing out what it would take
/// anyway is no change: for text as for a number.
#[test]
fn an_argument_written_as_its_default_is_no_change() {
    let api = |call: &str| {
        format!(
            "validator Named for string {{\n    label: string = \"x\"\n    most: u32 = 4\n    strict: bool = true\n    validate {{\n        assert(value.length <= params.most, \"too long\")\n    }}\n}}\n\n\
             struct Doc {{\n    @validators = [{call}]\n    title: char[max 40]\n}}\n"
        )
    };
    let with = |call: &str| version(&[("api", &api(call))]);
    let plain = with("Named()");
    for same in ["Named(label = \"x\")", "Named(most = 4)", "Named(strict = true)", "Named(strict = true, label = \"x\", most = 4)"] {
        assert!(said(&plain, &with(same)).is_empty(), "{same}");
        assert!(said(&with(same), &plain).is_empty(), "{same}");
    }
    for another in ["Named(label = \"y\")", "Named(most = 3)", "Named(strict = false)"] {
        assert_eq!(said(&plain, &with(another)), ["major validation_tightened"], "{another}");
    }
}

/// What it is for and the types of its parameters are types like any other.
#[test]
fn a_validators_declaration_is_what_it_checks() {
    let schemas = [("one", "type Title = char[max 40]\n\ntype Size = u32\n"), ("other", "type Title = char[max 9]\n\ntype Size = u64\n")];
    let with = |uses: &str, title: &str, size: &str| {
        let api = format!(
            "{uses}\n\nvalidator Ours for {title} {{\n    most: {size} = 3\n    validate {{\n        assert(value.length <= params.most, \"too long\")\n    }}\n}}\n"
        );
        version(&[schemas[0], schemas[1], ("api", &api)])
    };
    let imported = with("use package::one::{Title, Size}", "Title", "Size");
    for (title, size) in [("package::one::Title", "package::one::Size"), ("char[max 40]", "u32")] {
        assert!(said(&imported, &with("", title, size)).is_empty(), "{title}, {size}");
    }
    for (title, size) in [("package::other::Title", "package::one::Size"), ("package::one::Title", "package::other::Size")] {
        assert_eq!(said(&imported, &with("", title, size)), ["major changed_validator"], "{title}, {size}");
    }
}

// ---- One schema, with nothing else known.

#[test]
fn two_versions_of_one_schema_are_compared_whatever_each_is_called() {
    let schema = |name: &str| {
        let doc = "struct Doc {\n    user: User\n    size: u32 = LIMIT\n    @validators = [Short(most = LIMIT)]\n    title: char[max 40]\n}\n\nprotocol P {\n    function f(user: User) -> User ! Failed;\n}\n";
        version(&[(name, &format!("{}\n{doc}", one_of_everything(5, "u32")))]).remove(0)
    };
    let changes = analyze_schema_changes(&schema("one"), &schema("first"));
    assert!(changes.is_empty(), "{changes:?}");
}

/// What another schema declares is known by its path alone.
#[test]
fn one_schema_says_which_of_two_it_names() {
    let api = |uses: &str| {
        let api = format!("{uses}\n\nstruct Doc {{\n    user: User\n}}\n\nprotocol P {{\n    function f() -> u64 ! Failed;\n}}\n");
        with_both(&api).into_iter().find(|units| schema_namespace(units) == Some("api")).unwrap()
    };
    let one = api("use package::one::{User, Failed}");
    let by_glob = analyze_schema_changes(&one, &api("use package::one::*"));
    assert!(by_glob.is_empty(), "{by_glob:?}");
    let other = analyze_schema_changes(&one, &api("use package::other::{User, Failed}"));
    assert_eq!(kinds(&other), ["major changed_field_type", "major removed_thrown_error", "minor added_thrown_error"]);
}

// ---- Another schema's error, which the schema that throws it has a copy of.

const FAILED: &str = "struct Data {\n    id: u64\n}\n\nstruct Detail {\n    id: u64\n}\n\nerror Failed {\n    message = \"failed\"\n    data: Data\n}\n";

/// `api` throws it, after `uses`.
fn throwing(common: &str, uses: &str) -> Version {
    let api = thrower(&format!("use package::common::Failed\n{uses}"), "Failed");
    version(&[("common", common), ("api", &api)])
}

/// `version` with the path `now` as `then`: how a compiler before core#391
/// froze it.
fn frozen_before(version: &Version, now: &str, then: &str) -> Version {
    let units = serde_json::to_string(version).unwrap();
    let before = units.replace(&format!("\"{now}\""), &format!("\"{then}\""));
    assert_ne!(units, before, "`{now}` isn't in it");
    serde_json::from_str(&before).unwrap()
}

/// The copy has the types of the error's fields as the throwing schema names
/// them, so a `use` it adds or drops changes the text of a field and nothing
/// else.
#[test]
fn a_use_in_the_throwing_schema_changes_no_error() {
    let by_path = throwing(FAILED, "");
    let imported = throwing(FAILED, "use package::common::Data");
    let before = frozen_before(&by_path, "common::Data", "Data");
    for (old, new) in [
        (&by_path, &imported),
        (&imported, &by_path),
        // A build of the same package with a core from before #391.
        (&before, &by_path),
        (&before, &imported),
        (&by_path, &before),
    ] {
        let changes = said(old, new);
        assert!(changes.is_empty(), "{changes:?}");
    }
}

#[test]
fn a_change_to_a_thrown_error_is_seen_in_the_copy() {
    let detail = FAILED.replace("data: Data", "data: Detail");
    // Where the error is declared, and in the copy.
    let twice = ["major changed_field_type", "major changed_field_type"];
    assert_eq!(said(&throwing(FAILED, ""), &throwing(&detail, "")), twice);
    // `Data` in the copy a compiler before core#391 froze is `common`'s.
    let before = frozen_before(&throwing(FAILED, ""), "common::Data", "Data");
    assert_eq!(said(&before, &throwing(&detail, "")), twice);

    // The same type by an alias: a patch, and said once. How the copy writes
    // it isn't the author's.
    let alias = format!("type Payload = Data\n\n{FAILED}");
    let by_alias = alias.replace("data: Data", "data: Payload");
    assert_eq!(said(&throwing(&alias, ""), &throwing(&by_alias, "")), ["patch type_respelled"]);
}

/// An error travels by its number in the schema that throws it, not by the one
/// it has where it is declared.
#[test]
fn a_thrown_errors_number_is_the_throwing_schemas() {
    let error = |name: &str| format!("error {name} {{\n    message = \"{name}\"\n}}\n\n");
    let throwing = |declared: [&str; 2], thrown: &str| {
        let api = format!("use package::common::{{First, Second}}\n\nprotocol P {{\n    function f(id: u64) -> u64 ! {thrown};\n}}\n");
        version(&[("common", &declared.map(error).concat()), ("api", &api)])
    };
    let both = ["major changed_error_ordinal", "major changed_error_ordinal"];
    let now = throwing(["First", "Second"], "First, Second");
    // In the copies alone, and in the declarations alone.
    assert_eq!(said(&now, &throwing(["First", "Second"], "Second, First")), both);
    assert_eq!(said(&now, &throwing(["Second", "First"], "First, Second")), both);
}

#[test]
fn an_error_of_ones_own_is_not_the_one_of_another_schema() {
    let protocol = "protocol P {\n    function f(id: u64) -> u64 ! Failed;\n}\n";
    let own = with_both(&format!("error Failed {{\n    message = \"failed\"\n    code: u32\n}}\n\n{protocol}"));
    let ones = with_both(&format!("use package::one::Failed\n\n{protocol}"));
    let replaced = analyze_package_changes(&own, &ones);
    assert!(
        matches!(
            replaced.breaking_changes.as_slice(),
            [BreakingChange::RemovedError { name }, BreakingChange::RemovedThrownError { error, .. }]
                if name == "Failed" && error == "api::Failed"
        ) && matches!(
            replaced.new_features.as_slice(),
            [NewFeature::AddedThrownError { error, .. }] if error == "one::Failed"
        ),
        "{replaced:?}"
    );
    let back = ["major removed_thrown_error", "minor added_error", "minor added_thrown_error"];
    assert_eq!(said(&ones, &own), back);
}

// ---- What an older compiler froze.

/// Before core#391 a constant's qualified name was frozen as it was written.
#[test]
fn a_qualified_constant_frozen_as_written_is_the_one_it_was() {
    let deep = |value: u32| format!("const DEEP: u32 = {value}\n");
    let api = "use package::far::nested\n\nstruct Doc {\n    size: u32 = nested::DEEP\n}\n";
    let with = |value: u32| version(&[("far::nested", &deep(value)), ("api", api)]);
    let before = frozen_before(&with(9), "far::nested::DEEP", "nested::DEEP");
    assert!(said(&before, &with(9)).is_empty());
    // And it still counts as used by a default.
    let changes = analyze_package_changes(&before, &with(8));
    assert!(
        changes.breaking_changes.is_empty()
            && changes.new_features.is_empty()
            && matches!(changes.modifications.as_slice(), [Modification::ChangedConstantValue { name, .. }] if name == "DEEP"),
        "{changes:?}"
    );
}
