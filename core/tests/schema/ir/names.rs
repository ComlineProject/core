// What a constant, an error after `!` or a validator written in a schema names:
// the rule `references.rs` holds for types, for every kind of name (core#298).
// The specification's `references` cases hold which spellings build; these hold
// each place a name can be written, what it freezes as, what a refusal says and
// its fix, and what the checks that read those names make of them.

use super::references::{add_schema, build_project, reference_errors};
use comline_core::diagnostics::Diagnostic;
use comline_core::package::build::PackageSources;
use comline_core::package::config::ir::context::ProjectContext;
use comline_core::schema::ir::frozen::types::Literal;
use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};
use comline_core::schema::ir::frozen::unit_items;

const CONFIG: &str = "congregation app\nspecification_version = 1\n";
const LIMITS: &str =
    "const LIMIT: u32 = 8\nconst WORD: string = \"word\"\n\nstruct Data {\n    id: u64\n}\n";
/// Another `LIMIT`, `Failed` and `Short`: what a name must not be taken for.
const OTHER: &str = "const LIMIT: u32 = 99\n\nerror Failed {\n    message = \"other\"\n}\n\nvalidator Short for string {\n    validate {\n        assert(value.length > 0, \"empty\")\n    }\n}\n";
const COMMON: &str = "error Failed {\n    message = \"failed\"\n    code: u32\n}\n\nvalidator Short for string {\n    most: u32 = 5\n    validate {\n        assert(value.length <= params.most, \"too long\")\n    }\n}\n\nstruct Data {\n    id: u64\n}\n";

fn compile_with(config: &str, schemas: &[(&str, &str)]) -> Result<ProjectContext, String> {
    let mut sources = PackageSources::new().config(config);
    for (namespace, source) in schemas {
        sources = sources.schema(namespace.split("::"), source.to_string());
    }
    sources.compile().map_err(|e| e.to_string())
}

pub(super) fn compile(schemas: &[(&str, &str)]) -> Result<ProjectContext, String> {
    compile_with(CONFIG, schemas)
}

/// `api` beside the schemas its names are in.
fn build(api: &str) -> Result<ProjectContext, String> {
    compile(&[("limits", LIMITS), ("common", COMMON), ("other", OTHER), ("api", api)])
}

/// The codes of the errors `result` is, in order.
fn codes(result: Result<ProjectContext, String>) -> Vec<String> {
    let Err(error) = result else { return vec![] };
    let codes = error.lines().filter_map(|line| line.trim().strip_prefix('[')?.split_once("] Error"));
    codes.map(|(code, _)| code.to_string()).collect()
}

/// What the schema `namespace` froze as.
fn units(project: &ProjectContext, namespace: &str) -> Vec<FrozenUnit> {
    let schemas = &project.schema_contexts;
    let schema = schemas.iter().find(|s| s.borrow().namespace_joined() == namespace);
    let schema = schema.expect("the schema").borrow();
    let units = schema.frozen_schema.borrow().clone();
    units.expect("frozen")
}

/// The constants and the validators `units` name, as they are frozen.
fn named(units: &[FrozenUnit]) -> Vec<String> {
    let mut names = vec![];
    for unit in units {
        match unit {
            FrozenUnit::Constant(unit_items::Constant { value: Some(Literal::Reference(name)), .. }) => {
                names.push(name.clone())
            }
            FrozenUnit::Field(unit_items::Field { default, parameters, .. }) => {
                names.extend(named(parameters));
                if let Some(Literal::Reference(name)) = default {
                    names.push(name.clone());
                }
            }
            FrozenUnit::Struct(unit_items::Struct { fields, .. })
            | FrozenUnit::Error(unit_items::Error { fields, .. }) => names.extend(named(fields)),
            FrozenUnit::TypeAlias(alias) => names.extend(named(&alias.parameters)),
            FrozenUnit::Validator(validator) => names.extend(named(&validator.properties)),
            FrozenUnit::Protocol(protocol) => names.extend(named(&protocol.functions)),
            FrozenUnit::Function(function) => {
                names.extend(function.arguments.iter().flat_map(|a| named(&a.parameters)))
            }
            FrozenUnit::ValidatorRef(call) => {
                names.push(call.name.clone());
                for argument in &call.args {
                    if let FrozenUnit::Property {
                        value: ConfigValue::Name(name) | ConfigValue::Path(name),
                        ..
                    } = argument
                    {
                        names.push(name.clone());
                    }
                }
            }
            _ => {}
        }
    }
    names
}

/// The error slots of a schema: each one's name, where it is from, and its
/// ordinal.
fn slots(units: &[FrozenUnit]) -> Vec<(String, Option<String>, u16)> {
    let errors = units.iter().filter_map(|unit| match unit {
        FrozenUnit::Error(e) => Some((e.name.clone(), e.imported_from.clone(), e.ordinal)),
        _ => None,
    });
    errors.collect()
}

/// The ways to write the item `$name` of the schema `$from`, by what the schema
/// `use`s: the `use`, what is written, and what it freezes as.
pub(super) fn spellings(from: &str, name: &str) -> Vec<(String, String, String)> {
    let path = format!("{from}::{name}");
    let spelling = |uses: &str, written: &str, frozen: &str| {
        (uses.to_string(), written.to_string(), frozen.to_string())
    };
    vec![
        spelling(&format!("use package::{path}"), name, name),
        spelling(&format!("use package::{from}::{{{name}, Data}}"), name, name),
        spelling(&format!("use package::{from}::*"), name, name),
        spelling(&format!("use package::{path} as Renamed"), "Renamed", &path),
        spelling(&format!("use package::{from}"), &path, &path),
        spelling(&format!("use package::{from} as o"), &format!("o::{name}"), &path),
        spelling("", &format!("package::{path}"), &path),
        spelling("", &format!("parent::{path}"), &path),
        // Another of the name in scope as a `*`'s, or by a path: not this one.
        spelling(&format!("use package::other::*\nuse package::{path}"), name, name),
        spelling("use package::other", &format!("package::{path}"), &path),
    ]
}

/// The ways to write it that name nothing, or not one thing: with the code.
fn refused(from: &str, name: &str) -> Vec<(String, String, &'static str)> {
    let refusal = |uses: &str, written: &str, code| (uses.to_string(), written.to_string(), code);
    vec![
        // A whole-namespace `use` brings in its own name and no other.
        refusal(&format!("use package::{from}"), name, "reference::not-in-scope"),
        refusal("", name, "reference::not-in-scope"),
        // An alias replaces the name.
        refusal(&format!("use package::{from}::{name} as Renamed"), name, "reference::not-in-scope"),
        refusal(&format!("use package::{from}"), &format!("{from}::Nope"), "reference::not-in-scope"),
        refusal("", &format!("package::nowhere::{name}"), "reference::not-in-scope"),
        refusal(&format!("use package::{from}"), from, "reference::not-in-scope"),
        refusal(
            &format!("use package::{from}::{name}"),
            &format!("{from}::{name}"),
            "reference::qualifier-not-in-scope",
        ),
        refusal(
            &format!("use package::{from}::*\nuse package::other::*"),
            name,
            "reference::ambiguous",
        ),
    ]
}

/// A schema that writes the constant `name` in each place one can be, after
/// `uses`.
pub(super) fn constant_places(uses: &str, name: &str) -> Vec<(&'static str, String)> {
    vec![
        ("a maximum", format!("{uses}\n\nstruct Doc {{\n    data: char[max {name}]\n}}\n")),
        ("a length", format!("{uses}\n\nstruct Doc {{\n    data: u8[{name}]\n}}\n")),
        ("a default", format!("{uses}\n\nstruct Doc {{\n    size: u32 = {name}\n}}\n")),
        (
            "an error's default",
            format!("{uses}\n\nerror Bad {{\n    message = \"bad\"\n    size: u32 = {name}\n}}\n"),
        ),
        ("a constant's value", format!("{uses}\n\nconst OURS: u32 = {name}\n")),
        (
            "a validator's argument",
            format!("{uses}\n\nstruct Doc {{\n    @validators = [Ours(most = {name})]\n    data: char[max 9]\n}}\n\nvalidator Ours for string {{\n    most: u32\n    validate {{\n        assert(value.length <= params.most, \"x\")\n    }}\n}}\n"),
        ),
        (
            "an alias's validator",
            format!("{uses}\n\n@validators = [Ours(most = {name})]\ntype Text = char[max 9]\n\nvalidator Ours for string {{\n    most: u32\n    validate {{\n        assert(value.length <= params.most, \"x\")\n    }}\n}}\n"),
        ),
        (
            "a parameter's default",
            format!("{uses}\n\nvalidator Ours for string {{\n    most: u32 = {name}\n    validate {{\n        assert(value.length <= params.most, \"x\")\n    }}\n}}\n"),
        ),
    ]
}

/// The same, of a validator.
pub(super) fn validator_places(uses: &str, name: &str) -> Vec<(&'static str, String)> {
    vec![
        (
            "a field",
            format!("{uses}\n\nstruct Doc {{\n    @validators = [{name}(most = 3)]\n    data: char[max 9]\n}}\n"),
        ),
        (
            "an error's field",
            format!("{uses}\n\nerror Bad {{\n    message = \"bad\"\n    @validators = [{name}(most = 3)]\n    data: char[max 9]\n}}\n"),
        ),
        ("an alias", format!("{uses}\n\n@validators = [{name}(most = 3)]\ntype Text = char[max 9]\n")),
        (
            "an argument",
            format!("{uses}\n\nprotocol P {{\n    function f(@validators = [{name}(most = 3)] data: char[max 9]) -> u64;\n}}\n"),
        ),
    ]
}

pub(super) fn thrower(uses: &str, thrown: &str) -> String {
    format!("{uses}\n\nprotocol P {{\n    function f(id: u64) -> u64 ! {thrown};\n}}\n")
}

// ---- Every spelling, in every place.

#[test]
fn a_constant_is_named_by_the_rule_for_types() {
    let mut wrong = vec![];
    for (uses, name, frozen) in spellings("limits", "LIMIT") {
        for (place, api) in constant_places(&uses, &name) {
            let project = match build(&api) {
                Ok(project) => project,
                Err(error) => {
                    wrong.push(format!("{place}, `{uses}`, `{name}`: {error}"));
                    continue;
                }
            };
            // A size is stored as the number it comes to.
            let units = units(&project, "api");
            let held = match place {
                "a maximum" | "a length" => {
                    let size = if place == "a maximum" { "[max 8]" } else { "[8]" };
                    let FrozenUnit::Struct(doc) = units.last().unwrap() else { panic!("{units:?}") };
                    let FrozenUnit::Field(field) = &doc.fields[0] else { panic!("{doc:?}") };
                    field.ty.to_string().ends_with(size)
                }
                _ => named(&units).contains(&frozen),
            };
            if !held {
                wrong.push(format!("{place}, `{uses}`, `{name}`: froze as {units:?}"));
            }
        }
    }
    for (uses, name, code) in refused("limits", "LIMIT") {
        for (place, api) in constant_places(&uses, &name) {
            let found = codes(build(&api));
            if found != [code] {
                wrong.push(format!("{place}, `{uses}`, `{name}`: {found:?}, not {code}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_validator_is_named_by_the_rule_for_types() {
    let mut wrong = vec![];
    for (uses, name, frozen) in spellings("common", "Short") {
        for (place, api) in validator_places(&uses, &name) {
            match build(&api).map(|project| named(&units(&project, "api"))) {
                Ok(names) if names == [frozen.as_str()] => {}
                other => wrong.push(format!("{place}, `{uses}`, `{name}`: {other:?}")),
            }
        }
    }
    for (uses, name, code) in refused("common", "Short") {
        for (place, api) in validator_places(&uses, &name) {
            let found = codes(build(&api));
            if found != [code] {
                wrong.push(format!("{place}, `{uses}`, `{name}`: {found:?}, not {code}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_thrown_error_is_named_by_the_rule_for_types() {
    let mut wrong = vec![];
    for (uses, name, _) in spellings("common", "Failed") {
        // Whatever it is written as, the schema has it by its own name, with
        // the schema that declares it.
        match build(&thrower(&uses, &name)).map(|project| slots(&units(&project, "api"))) {
            Ok(slots) if slots == [("Failed".into(), Some("common".into()), 0)] => {}
            other => wrong.push(format!("`{uses}`, `{name}`: {other:?}")),
        }
    }
    for (uses, name, code) in refused("common", "Failed") {
        let found = codes(build(&thrower(&uses, &name)));
        if found != [code] {
            wrong.push(format!("`{uses}`, `{name}`: {found:?}, not {code}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_schemas_own_names_are_bare_or_by_a_root() {
    let api = |constant: &str, error: &str, validator: &str| {
        format!("const MINE: u32 = 3\n\nerror Bad {{\n    message = \"bad\"\n    size: u32 = {constant}\n}}\n\nvalidator Ours for string {{\n    most: u32\n    validate {{\n        assert(value.length <= params.most, \"x\")\n    }}\n}}\n\nstruct Doc {{\n    @validators = [{validator}(most = {constant})]\n    data: char[max {constant}]\n}}\n\nprotocol P {{\n    function f(id: u64) -> u64 ! {error};\n}}\n")
    };
    for root in ["", "self::", "package::api::", "parent::api::"] {
        let name = |name: &str| format!("{root}{name}");
        let project = build(&api(&name("MINE"), &name("Bad"), &name("Ours")))
            .unwrap_or_else(|error| panic!("{root}: {error}"));
        let units = units(&project, "api");
        assert_eq!(named(&units), ["MINE", "Ours", "MINE"], "{root}: its own, by its name");
        assert_eq!(slots(&units), [("Bad".into(), None, 0)], "{root}: no slot beside its own");
    }
    // Its own namespace is no name in scope in it, for a type either. (What an
    // argument is of is the validator's to say, so that one waits for it.)
    let own = api("api::MINE", "api::Bad", "api::Ours");
    assert_eq!(codes(build(&own)), ["reference::qualifier-not-in-scope"; 4]);
}

#[test]
fn a_constant_in_a_nested_namespace_freezes_as_its_path_from_the_root() {
    let deep = "const DEEP: u32 = 9\n";
    for (uses, name) in [
        ("use package::far::nested", "nested::DEEP"),
        ("use package::far", "far::nested::DEEP"),
        ("use package::far::nested as n", "n::DEEP"),
        ("", "package::far::nested::DEEP"),
    ] {
        let api = format!("{uses}\n\nconst OURS: u32 = {name}\n");
        let project = compile(&[("far::nested", deep), ("api", &api)])
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(named(&units(&project, "api")), ["far::nested::DEEP"], "{name}");
    }
}

// ---- What is written as a value and names no constant.

#[test]
fn a_variant_a_bound_and_default_are_not_constants() {
    let roles = "enum Role {\n    Admin\n    Guest\n}\n";
    // `Admin` is also a constant in scope: the field's type says which it is.
    let api = "use package::roles\nuse package::roles::Role\nuse package::other::LIMIT as Admin\n\ntype Mine = roles::Role\n\nstruct Doc {\n    role: Role = Guest\n    by_path: roles::Role = Admin\n    by_alias: Mine = Admin\n    count: u32 = default\n    most: u64 = u32::MAX\n    size: u32 = Admin\n    data: char[max u8::MAX]\n}\n";
    let project = compile(&[("roles", roles), ("other", OTHER), ("api", api)]).expect("builds");
    assert_eq!(
        named(&units(&project, "api")),
        ["Guest", "Admin", "Admin", "default", "u32::MAX", "other::LIMIT"]
    );
}

#[test]
fn a_name_of_another_kind_is_refused_wherever_it_is_declared() {
    // The name is in scope, so what refuses it is the check for its kind.
    for (uses, data) in [
        ("use package::common::Data", "Data"),
        ("use package::common", "common::Data"),
        ("", "Data"),
    ] {
        let own = if uses.is_empty() { "\n\nstruct Data {\n    id: u64\n}\n" } else { "" };
        let doc = |field: &str| format!("{uses}{own}\n\nstruct Doc {{\n    {field}\n}}\n");
        assert_eq!(
            codes(build(&doc(&format!("size: u32 = {data}")))),
            ["validation::not-a-constant"],
            "{data}"
        );
        assert_eq!(
            codes(build(&doc(&format!("text: char[max {data}]")))),
            ["bounds::size-not-a-constant"],
            "{data}"
        );
        assert_eq!(
            codes(build(&doc(&format!("@validators = [{data}()]\n    text: char[max 9]")))),
            ["validation::not-a-validator"],
            "{data}"
        );
        assert_eq!(
            codes(build(&thrower(&format!("{uses}{own}"), data))),
            ["validation::throw-not-an-error"],
            "{data}"
        );
    }
}

// ---- What a refusal says, and its fix.

/// What the reference check says of the schema `api`, beside `limits` and
/// `common`.
fn errors_in(api: &str) -> Vec<Diagnostic> {
    let mut project = build_project();
    for (namespace, source) in [("limits", LIMITS), ("common", COMMON), ("api", api)] {
        add_schema(&mut project, &[namespace], source);
    }
    reference_errors(&project, &["api"])
}

/// `api` after the one fix of the one error it has, which has to make it build.
fn fixed(api: &str) -> (Diagnostic, String) {
    let errors = errors_in(api);
    let [error] = errors.as_slice() else { panic!("{api}: {errors:?}") };
    let fix = error.fix.as_ref().unwrap_or_else(|| panic!("{api}: no fix, {error:?}"));
    let fixed = fix.apply(api);
    compile(&[("limits", LIMITS), ("common", COMMON), ("api", &fixed)])
        .unwrap_or_else(|error| panic!("what the fix writes builds:\n{fixed}\n{error}"));
    (error.clone(), fixed)
}

#[test]
fn a_bare_name_nothing_brought_in_is_fixed_with_a_use_of_it() {
    let field = |line: &str| format!("use package::limits\n\nstruct Doc {{\n    {line}\n}}\n");
    for (api, item, qualified) in [
        (field("size: u32 = LIMIT"), "package::limits::LIMIT", "limits::LIMIT"),
        (field("text: char[max LIMIT]"), "package::limits::LIMIT", "limits::LIMIT"),
        (
            field("@validators = [Short(most = 3)]\n    text: char[max 9]"),
            "package::common::Short",
            "package::common::Short",
        ),
        (thrower("use package::limits", "Failed"), "package::common::Failed", "package::common::Failed"),
        // std's schemas needn't be named anywhere for one to be suggested.
        (
            field("@validators = [StringBounds(min_chars = 1)]\n    text: char[max 9]"),
            "std::validators::StringBounds",
            "std::validators::StringBounds",
        ),
    ] {
        let (error, fixed) = fixed(&api);
        assert_eq!(error.code.id, "reference::not-in-scope");
        let help = error.help.as_deref().unwrap();
        assert!(help.contains(&format!("add `use {item}`, or write `{qualified}`")), "{help}");
        assert!(fixed.starts_with(&format!("use package::limits\nuse {item}\n\n")), "{fixed}");
    }
}

#[test]
fn a_path_to_nothing_is_fixed_with_the_path_to_what_has_the_name() {
    let field = |line: &str| format!("use package::common\n\nstruct Doc {{\n    {line}\n}}\n");
    for (api, writes) in [
        (field("size: u32 = common::LIMIT"), "size: u32 = package::limits::LIMIT"),
        (field("text: char[max package::LIMIT]"), "text: char[max package::limits::LIMIT]"),
        (field("size: u32 = self::LIMIT"), "size: u32 = package::limits::LIMIT"),
        // For a type too: the same rule, the same code.
        (field("data: package::limits::nested::Data[max 2]"), ""),
    ] {
        if writes.is_empty() {
            // Declared in two schemas: which is meant is the author's to say.
            let errors = errors_in(&api);
            let help = errors[0].help.as_deref().unwrap();
            assert_eq!(errors[0].code.id, "reference::not-in-scope");
            assert!(help.contains("`package::common`, `package::limits`"), "{help}");
            assert!(errors[0].fix.is_none());
            continue;
        }
        let (error, fixed) = fixed(&api);
        assert_eq!(error.code.id, "reference::not-in-scope");
        assert!(error.message.starts_with("nothing declares `"), "{}", error.message);
        assert!(fixed.contains(writes), "{fixed}");
    }
}

#[test]
fn a_schemas_own_name_by_its_namespace_is_fixed_with_the_name() {
    let api = "const MINE: u32 = 3\n\nstruct Doc {\n    size: u32 = api::MINE\n}\n";
    let (error, fixed) = fixed(api);
    assert_eq!(error.code.id, "reference::qualifier-not-in-scope");
    assert_eq!(error.help.as_deref(), Some("this schema declares 'MINE': write `MINE`"));
    assert_eq!(fixed, api.replace("api::MINE", "MINE"));
}

#[test]
fn a_typo_is_told_what_is_like_it_and_of_its_kind() {
    let help = |api: &str| {
        let errors = errors_in(api);
        assert_eq!(errors.len(), 1, "{errors:?}");
        (errors[0].help.clone().unwrap_or_default(), errors[0].fix.is_some())
    };
    let own = "const LIMIT: u32 = 3\n\nstruct Limit {\n    size: u32 = LIMTI\n}\n";
    let (text, fix) = help(own);
    assert!(text.ends_with("did you mean 'LIMIT'?") && !fix, "{text}");
    let path = "use package::common\n\nstruct Doc {\n    @validators = [common::Shart()]\n    data: char[max 9]\n}\n";
    let (text, fix) = help(path);
    assert!(text == "did you mean `common::Short`?" && !fix, "{text}");
    // `Data` is no error, so it isn't what `Dat` was meant to be.
    let errors = errors_in(&thrower("use package::common", "common::Dat"));
    assert_eq!(errors[0].help, None);
}

#[test]
fn a_refusal_points_at_the_name_and_every_one_is_reported() {
    let api = "use package::common\n\nstruct Doc {\n    size: u32 = NOPE\n    @validators = [common::Short(most = common::NOPE)]\n    text: char[max NOPE]\n}\n\nprotocol P {\n    function f(id: u64) -> u64 ! common::Failed, common::Late;\n}\n";
    let errors = errors_in(api);
    let at: Vec<&str> = errors
        .iter()
        .map(|error| {
            let (start, end) = error.span.expect("a span");
            &api[start..end]
        })
        .collect();
    assert_eq!(at, ["NOPE", "common::NOPE", "NOPE", "common::Late"]);
}

// ---- One name for one error.

#[test]
fn two_names_of_one_error_are_one_slot() {
    let api = "use package::common\nuse package::common::Failed\n\nprotocol P {\n    function f(id: u64) -> u64 ! Failed;\n    function g(id: u64) -> u64 ! common::Failed;\n    function h(id: u64) -> u64 ! package::common::Failed;\n}\n";
    let project = build(api).expect("builds");
    let units = units(&project, "api");
    assert_eq!(slots(&units), [("Failed".into(), Some("common".into()), 0)]);
    let throws: Vec<Vec<u16>> = units
        .iter()
        .filter_map(|unit| match unit {
            FrozenUnit::Protocol(protocol) => Some(&protocol.functions),
            _ => None,
        })
        .flatten()
        .filter_map(|function| match function {
            FrozenUnit::Function(function) => Some(function.throws.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(throws, [[0], [0], [0]]);

    // So listing it by both is listing it twice.
    let twice = thrower("use package::common\nuse package::common::Failed", "Failed, common::Failed");
    assert_eq!(codes(build(&twice)), ["validation::duplicate-throw"]);
}

#[test]
fn a_thrown_errors_own_name_is_one_thing_in_the_schema() {
    // The schema has the error by its own name, whatever the function writes.
    let conflicts = [
        ("two errors of the name", thrower("use package::common\nuse package::other", "common::Failed, other::Failed")),
        (
            "a declaration of the name",
            thrower("use package::common\n\nstruct Failed {\n    id: u64\n}", "common::Failed"),
        ),
        ("another by a `use`", thrower("use package::common\nuse package::other::Failed", "common::Failed")),
        (
            "another by a `*`, where it is written",
            format!("{}\nstruct Doc {{\n    why: Failed\n}}\n", thrower("use package::common\nuse package::other::*", "common::Failed")),
        ),
        (
            "another, thrown by its alias",
            thrower("use package::common::Failed\nuse package::other::Failed as Late", "Failed, Late"),
        ),
    ];
    for (what, api) in conflicts {
        assert_eq!(codes(build(&api)), ["reference::defined-twice"], "{what}");
    }
    // A `*`'s name that is written nowhere names nothing.
    let unused = thrower("use package::common\nuse package::other::*", "common::Failed");
    build(&unused).expect("only one `Failed` is written");
}

// ---- An error another schema declares, in the schema that throws it.

const BASE: &str = "const LIMIT: u32 = 8\nconst WORD: string = \"word\"\n\nstruct Data {\n    id: u64\n}\n\nvalidator Short for string {\n    most: u32\n    validate {\n        assert(value.length <= params.most, \"x\")\n    }\n}\n";
const ERRORS: &str = "use package::base::{LIMIT, WORD, Data, Short}\n\nerror Failed {\n    message = \"failed\"\n    @validators = [Short(most = LIMIT)]\n    why: char[max LIMIT] = WORD\n    data: Data\n    own: Own\n}\n\nstruct Own {\n    id: u64\n}\n";

/// The names in the slot `api` has for the one error it throws: of its fields'
/// types, and of the constants and the validators.
fn names_in_slot(api: &str) -> (Vec<String>, Vec<String>) {
    let project = compile(&[("base", BASE), ("errors", ERRORS), ("api", api)])
        .unwrap_or_else(|error| panic!("{api}\n{error}"));
    names_in_last(&units(&project, "api"))
}

/// The types, then the constants and the validators, that the last of `units`
/// names: the slot of the error a schema throws.
fn names_in_last(units: &[FrozenUnit]) -> (Vec<String>, Vec<String>) {
    let slot = units.last().expect("the slot is last");
    let mut types = vec![];
    slot.for_each_type(&mut |ty| ty.for_each_name(&mut |name| types.push(name.to_string())));
    (types, named(std::slice::from_ref(slot)))
}

#[test]
fn what_a_thrown_error_names_is_what_its_own_schema_names() {
    // Nothing of the error's names is in scope in `api`, or something else is.
    let paths = (vec!["base::Data", "errors::Own"], vec!["base::Short", "base::LIMIT", "base::WORD"]);
    let strings = |names: Vec<&str>| names.into_iter().map(String::from).collect::<Vec<_>>();
    let paths = (strings(paths.0), strings(paths.1));
    for api in [
        thrower("", "package::errors::Failed"),
        thrower("use package::errors::Failed", "Failed"),
        thrower("use package::errors::Failed as Late", "Late"),
        thrower(
            "use package::errors::Failed\n\nconst LIMIT: u32 = 1\nconst WORD: u32 = 1\n\nstruct Data {\n    other: bool\n}\n\nstruct Own {\n    other: bool\n}\n\nvalidator Short for u32 {\n    validate {\n        assert(value > 0, \"x\")\n    }\n}",
            "Failed",
        ),
    ] {
        assert_eq!(names_in_slot(&api), paths, "{api}");
    }

    // A name `api` has for the same thing stays as it is written: what an
    // existing package froze.
    let api = thrower(
        "use package::errors::{Failed, Own}\nuse package::base::{LIMIT, Short}\nuse package::base::Data as D",
        "Failed",
    );
    let (types, others) = names_in_slot(&api);
    assert_eq!(types, ["base::Data", "Own"]);
    assert_eq!(others, ["Short", "LIMIT", "base::WORD"]);
}

#[test]
fn a_thrown_error_with_no_maximum_gives_up_bounded_size_however_it_is_named() {
    let errors = "@unverified(bounded_size = \"free text\")\nerror Failed {\n    message = \"failed\"\n    why: string\n}\n";
    // `common`'s own marker covers it, for this package.
    for (uses, name, _) in spellings("common", "Failed") {
        let api = thrower(&uses, &name);
        let config = format!("{CONFIG}settings = {{ annotations = {{ unverified = {{ allowed = true }} }} }}\n");
        let common = format!("{errors}\nstruct Data {{\n    id: u64\n}}\n");
        let schemas = [("common", common.as_str()), ("other", OTHER), ("api", &api)];
        let project = compile_with(&config, &schemas).unwrap_or_else(|error| panic!("{name}: {error}"));
        let given_up = project.warnings().iter().filter(|w| w.code.id == "unverified::bounded-size").count();
        assert_eq!(given_up, 1, "`{uses}`, `{name}`: `P` gives it up");

        // With no marker, it is the build's error in both.
        let plain = common.replace("@unverified(bounded_size = \"free text\")\n", "");
        let schemas = [("common", plain.as_str()), ("other", OTHER), ("api", &api)];
        assert_eq!(codes(compile_with(&config, &schemas)), ["bounds::unbounded"; 2], "`{uses}`, `{name}`");
    }
}

// ---- What reads a constant, a type or a validator of another schema.

#[test]
fn a_size_another_schema_writes_is_read_with_its_names() {
    // Each was refused as if the size were 0.
    let keys = "use package::base::LIMIT\n\nconst OURS: u32 = 8\n\ntype Name = char[max LIMIT]\n\nstruct Own {\n    data: u8[OURS]\n}\n\nstruct Imported {\n    data: u8[LIMIT]\n}\n\ntype Alias = u8[LIMIT]\n";
    let build = |api: &str| compile(&[("base", BASE), ("keys", keys), ("api", api)]);
    let doc = |field: &str| format!("use package::keys\nuse std::validators::StringBounds\n\nstruct Doc {{\n    {field}\n}}\n");
    for field in [
        "name: keys::Name = \"abc\"",
        "@validators = [StringBounds(min_chars = 1)]\n    name: keys::Name",
        "keys: keys::Own[max 4]",
        "keys: keys::Imported[max 4]",
        "keys: keys::Alias[max 4]",
    ] {
        build(&doc(field)).unwrap_or_else(|error| panic!("{field}: {error}"));
    }
    // And is still read: 8 characters at most.
    let long = build(&doc("name: keys::Name = \"abcdefghi\"")).err().expect("too long");
    assert!(long.contains("the type holds at most 8"), "{long}");
    let above = build(&doc("@validators = [StringBounds(min_chars = 9)]\n    name: keys::Name")).err();
    assert!(above.expect("above").contains("holds at most 8 characters"));
}

#[test]
fn a_constant_is_followed_by_the_names_of_the_schema_that_declares_each() {
    let first = "const ONE: u32 = package::second::TWO\n";
    let second = "use package::third as t\n\nconst TWO: u32 = t::THREE\n\nconst THREE: u32 = 1\n";
    let third = "const THREE: u32 = 300\n";
    let api = "use package::first\n\nstruct Doc {\n    size: u8 = first::ONE\n}\n";
    let schemas = [("first", first), ("second", second), ("third", third), ("api", api)];
    let error = compile(&schemas).err().expect("300 is no u8");
    assert!(error.contains("`first::ONE` is 300, which does not fit in `u8`"), "{error}");
}

#[test]
fn schemas_that_only_write_paths_compile_in_order_and_are_no_cycle() {
    let error = "error Failed {\n    message = \"failed\"\n    @validators = [package::y::Short(most = package::y::LIMIT)]\n    why: char[max package::y::LIMIT]\n}\n";
    let rules = "const LIMIT: u32 = 8\n\nvalidator Short for string {\n    most: u32\n    validate {\n        assert(value.length <= params.most, \"x\")\n    }\n}\n";
    // Each needs one that is compiled later by its name.
    compile(&[("a", &thrower("", "package::z::Failed")), ("y", rules), ("z", error)]).expect("builds");

    let a = "error Failed {\n    message = \"a\"\n}\n\nconst ONE: u32 = package::b::TWO\n";
    let b = format!("const TWO: u32 = 2\n{}", thrower("", "package::a::Failed"));
    let cycle = compile(&[("a", a), ("b", &b)]).err().expect("each needs the other");
    assert!(cycle.contains("Import cycle detected between schemas"), "{cycle}");
}

#[test]
fn an_alias_can_have_the_name_of_what_it_stands_for() {
    // A path to another schema's `User` is no mention of the alias `User`.
    for alias in [
        "use package::common\n\ntype Data = common::Data\n",
        "type Data = package::common::Data[max 4]\n",
        "use package::common::Data as D\n\ntype Data = D\n",
    ] {
        build(&format!("{alias}\nstruct Doc {{\n    data: Data\n}}\n"))
            .unwrap_or_else(|error| panic!("{alias}: {error}"));
    }
    // One that comes back to itself is still a cycle, by whatever path.
    for alias in ["type A = B\ntype B = A\n", "type A = self::B\ntype B = package::api::A\n"] {
        assert_eq!(codes(build(alias)), ["alias::cycle"], "{alias}");
    }
}

#[test]
fn a_type_renamed_by_its_use_is_checked_as_it_is_by_its_name() {
    let types = "type Count = u32\n";
    for (uses, name) in [("use package::types::Count", "Count"), ("use package::types::Count as C", "C")] {
        let api = format!("{uses}\nuse package::common::Short\n\nstruct Doc {{\n    a: {name} = \"text\"\n    @validators = [Short()]\n    b: {name}\n}}\n");
        assert_eq!(
            codes(compile(&[("types", types), ("common", COMMON), ("api", &api)])),
            ["validation::literal-type-mismatch", "validation::validator-target-mismatch"],
            "{name}"
        );
    }
}

#[test]
fn a_validator_is_stds_by_where_it_is_from_not_by_its_name() {
    let std_min = |uses: &str, name: &str| {
        format!("{uses}\n\nstruct Doc {{\n    @validators = [{name}(min = 40)]\n    data: char[max 9]\n}}\n")
    };
    // A minimum over the type's maximum: what only std's `MinChars` means.
    for (uses, name) in [
        ("use std::validators::MinChars", "MinChars"),
        ("use std::validators::MinChars as Least", "Least"),
        ("use std::validators::*", "MinChars"),
        ("use std::validators", "validators::MinChars"),
        ("use std::validators as v", "v::MinChars"),
        ("", "std::validators::MinChars"),
    ] {
        assert_eq!(
            codes(compile(&[("api", &std_min(uses, name))])),
            ["bounds::validator-minimum-above-maximum"],
            "{name}"
        );
    }
    let rules = "validator MinChars for string {\n    min: u32\n    validate {\n        assert(value.length > params.min, \"x\")\n    }\n}\n";
    for (uses, name) in [
        ("use package::rules::MinChars\nuse std::validators", "MinChars"),
        ("use package::rules::MinChars\nuse std::validators::*", "MinChars"),
        ("use package::rules\nuse std::validators::MinChars", "rules::MinChars"),
        ("use package::rules::MinChars as Least\nuse std::validators::MinChars", "Least"),
    ] {
        compile(&[("rules", rules), ("api", &std_min(uses, name))])
            .unwrap_or_else(|error| panic!("{name}: ours, which means what it says: {error}"));
    }
}

#[test]
fn a_setting_for_a_validator_reads_the_name_it_is_declared_by() {
    let config = format!("{CONFIG}settings = {{ validators = {{ Short = {{ allowed = false }} }} }}\n");
    for (uses, name, _) in spellings("common", "Short") {
        let (_, api) = validator_places(&uses, &name).remove(0);
        let schemas = [("common", COMMON), ("other", OTHER), ("api", &api)];
        assert_eq!(codes(compile_with(&config, &schemas)), ["settings::forbidden"], "`{uses}`, `{name}`");
    }
    // `Short` here is a name for another.
    let api = "use package::common\n\nvalidator Long for string {\n    validate {\n        assert(value.length > 3, \"x\")\n    }\n}\n\nstruct Doc {\n    @validators = [Long()]\n    data: char[max 9]\n}\n";
    compile_with(&config, &[("common", COMMON), ("api", api)]).expect("`Long` isn't forbidden");
}

#[test]
fn a_connection_set_is_a_name_and_no_path() {
    for value in ["a::b", "[a::b]", "[admin, a::b]"] {
        let api = format!("@connection = {value}\nprotocol P {{\n    function f(id: u64) -> u64;\n}}\n");
        assert_eq!(codes(build(&api)), ["validation::annotation-value-mismatch"], "{value}");
    }
}

// ---- Across packages.

#[cfg(feature = "deps")]
mod across {
    use super::*;
    use comline_core::package::build::compile_package;
    use std::path::Path;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// `app`, whose schema `api` is `api`, depending on `rules`, whose schemas
    /// name each other from `rules`' own root.
    fn app(api: &str) -> Result<ProjectContext, String> {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        write(&root.join("rules/config.idp"), "congregation rules\nspecification_version = 1\n");
        write(&root.join("rules/src/limits.ids"), "const LIMIT: u32 = 8\n");
        write(
            &root.join("rules/src/text.ids"),
            "use package::limits\n\nconst MOST: u32 = package::limits::LIMIT\n\ntype Name = char[max limits::LIMIT]\n\nerror Failed {\n    message = \"failed\"\n    @validators = [self::Short()]\n    why: Name\n    size: u32 = limits::LIMIT\n}\n\nvalidator Short for Name {\n    most: u32 = MOST\n    validate {\n        assert(value.length <= params.most, \"x\")\n    }\n}\n",
        );
        write(
            &root.join("app/config.idp"),
            "congregation app\nspecification_version = 1\ndependencies = {\n    rules = { path = \"../rules\" }\n}\n",
        );
        // `package::units` is a directory of schemas, with none of its own.
        write(&root.join("rules/src/units/size.ids"), "const MAX: u32 = 8\n\ntype Size = u32\n");
        write(
            &root.join("rules/src/boxes.ids"),
            "use package::units\n\ntype Label = char[max units::size::MAX]\n\nerror Full {\n    message = \"full\"\n    size: units::size::Size = units::size::MAX\n}\n",
        );
        // One is named like its package.
        write(&root.join("rules/src/rules.ids"), "use package::words\n\nstruct Rule {\n    word: words::Word\n}\n");
        write(
            &root.join("rules/src/words.ids"),
            "use parent::limits\n\ntype Word = char[max limits::LIMIT]\n\nerror Unknown {\n    message = \"unknown\"\n    most: u32 = limits::LIMIT\n}\n",
        );
        // What `rules`' `package::limits` and `package::units` are not.
        write(&root.join("app/src/limits.ids"), "const LIMIT: u32 = 400\n");
        write(&root.join("app/src/units/size.ids"), "const MAX: u32 = 400\n\ntype Size = bool\n");
        write(&root.join("app/src/api.ids"), api);
        compile_package(&root.join("app")).map_err(|e| e.to_string())
    }

    #[test]
    fn a_dependencys_constants_errors_and_validators_are_named_from_its_name() {
        let api = "use rules::text\nuse rules::text::Short as Brief\n\nstruct Doc {\n    size: u32 = text::MOST\n    @validators = [text::Short(most = rules::limits::LIMIT)]\n    a: char[max 9]\n    @validators = [Brief()]\n    b: char[max text::MOST]\n}\n\nprotocol P {\n    function f(id: u64) -> u64 ! text::Failed;\n}\n";
        let project = app(api).unwrap_or_else(|error| panic!("{error}"));
        let units = units(&project, "api");
        assert_eq!(
            named(&units),
            [
                "rules::text::MOST",
                "rules::text::Short",
                "rules::limits::LIMIT",
                "rules::text::Short",
                // The slot of the error it throws.
                "rules::text::Short",
                "rules::limits::LIMIT",
            ]
        );
        assert_eq!(slots(&units), [("Failed".into(), Some("rules::text".into()), 0)]);
    }

    #[test]
    fn what_a_dependency_writes_is_read_from_its_own_root() {
        // `rules`' `package::limits::LIMIT` is 8, whatever `app`'s is.
        let doc = |field: &str| format!("use rules::text\n\nstruct Doc {{\n    {field}\n}}\n");
        let error = app(&doc("name: text::Name = \"abcdefghi\"")).err().expect("9 characters");
        assert!(error.contains("the type holds at most 8"), "{error}");
        app(&doc("size: u8 = text::MOST")).unwrap_or_else(|error| panic!("8 is a u8: {error}"));
    }

    #[test]
    fn a_directory_of_schemas_a_dependency_uses_is_its_own() {
        let api = "use rules::boxes\n\nstruct Doc {\n    label: boxes::Label = \"abcdefgh\"\n}\n\nprotocol P {\n    function f(id: u64) -> u64 ! boxes::Full;\n}\n";
        let project = app(api).unwrap_or_else(|error| panic!("{error}"));
        let (types, others) = names_in_last(&units(&project, "api"));
        assert_eq!(types, ["rules::units::size::Size"]);
        assert_eq!(others, ["rules::units::size::MAX"]);
        let error = app(&api.replace("abcdefgh", "abcdefghi")).err().expect("9 characters");
        assert!(error.contains("the type holds at most 8"), "{error}");
    }

    /// `parent::limits` in `rules::words` is `rules::limits`, and nothing of
    /// `rules::rules`.
    #[test]
    fn a_dependency_may_have_a_schema_of_its_own_name() {
        let api = "use rules::words\n\nstruct Doc {\n    word: words::Word = \"abcdefgh\"\n}\n\nprotocol P {\n    function f(id: u64) -> u64 ! words::Unknown;\n}\n";
        let project = app(api).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(names_in_last(&units(&project, "api")).1, ["rules::limits::LIMIT"]);
        let error = app(&api.replace("abcdefgh", "abcdefghi")).err().expect("9 characters");
        assert!(error.contains("the type holds at most 8"), "{error}");
    }

    #[test]
    fn a_dependencys_name_not_in_scope_is_found_in_it() {
        let error = app("use rules::text\n\nstruct Doc {\n    size: u32 = MOST\n}\n").err().unwrap();
        assert!(error.contains("add `use rules::text::MOST`, or write `text::MOST`"), "{error}");
    }

    /// `package::` and `parent::` in `app` start at `app`'s own schemas, which
    /// `rules` isn't one of, wherever a name is written.
    #[test]
    fn a_path_from_the_packages_own_root_does_not_name_a_dependencys() {
        let cases = [
            ("struct Doc {\n    name: PATH\n}\n", "text::Name"),
            // `app` has a `limits` with a `LIMIT` too, which isn't meant.
            (
                "struct Doc {\n    name: char[max PATH]\n}\n",
                "limits::LIMIT",
            ),
            ("const MOST: u32 = PATH\n", "limits::LIMIT"),
            (
                "protocol P {\n    function f(id: u64) -> u64 ! PATH;\n}\n",
                "text::Failed",
            ),
            (
                "struct Doc {\n    @validators = [PATH()]\n    name: char[max 9]\n}\n",
                "text::Short",
            ),
        ];
        for (api, name) in cases {
            let api = |root: &str| api.replace("PATH", &format!("{root}rules::{name}"));
            app(&api("")).unwrap_or_else(|error| panic!("{name}: {error}"));
            for root in ["package::", "parent::"] {
                let error = app(&api(root))
                    .err()
                    .unwrap_or_else(|| panic!("{root}rules::{name} builds"));
                assert!(
                    error.contains(&format!("nothing declares `{root}rules::{name}`")),
                    "{error}"
                );
                assert!(
                    error.contains(&format!("fix: Write `rules::{name}`")),
                    "{error}"
                );
            }
        }
    }
}
