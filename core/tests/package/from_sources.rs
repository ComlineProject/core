//! `PackageSources` — compiling a package from in-memory strings, no filesystem.

use comline_core::package::build::PackageSources;
use comline_core::schema::ir::frozen::unit_items;

#[test]
fn compiles_a_single_schema_with_a_synthesised_congregation() {
    let ctx = PackageSources::new()
        .schema(
            ["chat"],
            "struct Message {\n    body: char[max 64]\n}\n",
        )
        .compile()
        .expect("should compile");

    assert!(ctx.config_frozen.is_some(), "config_frozen must be set");
    assert_eq!(ctx.schema_contexts.len(), 1);

    let schema = ctx.schema_contexts[0].borrow();
    assert_eq!(schema.namespace, vec!["chat".to_string()]);
    let frozen = schema.frozen_schema.borrow();
    assert!(frozen.is_some(), "schema should have been interpreted");
}

#[test]
fn honours_an_explicit_congregation() {
    let config = "congregation my_app\nspecification_version = 1\n\n\
                  code_generation = {\n    languages = {\n        rust#1.70.0 = {}\n    }\n}\n";

    let ctx = PackageSources::new()
        .config(config)
        .schema(["ping"], "struct Ping {\n    seq: u32\n}\n")
        .compile()
        .expect("should compile");

    assert_eq!(ctx.config.name.value, "my_app");
}

#[test]
fn multiple_schemas_are_all_interpreted() {
    let ctx = PackageSources::new()
        .schema(["types"], "struct User {\n    id: u64\n}\n")
        .schema(["ping"], "struct Ping {\n    seq: u32\n}\n")
        .schema(["chat"], "struct Message {\n    body: char[max 64]\n}\n")
        .compile()
        .expect("should compile");

    assert_eq!(ctx.schema_contexts.len(), 3);
    for sc in &ctx.schema_contexts {
        assert!(sc.borrow().frozen_schema.borrow().is_some());
    }
}

#[test]
fn cross_schema_use_resolves_across_the_added_schemas() {
    // The bare name (`use ns::Name` -> `Name`), the qualified form (`ns::Name`
    // after `use ns`, which brings in `ns`; core#290), and an alias
    // (`use ns::Name as X` -> `X`) all resolve.
    let cases = [
        ("use package::types::User", "User"),
        ("use package::types", "types::User"),
        ("use package::types::User as Account", "Account"),
    ];
    for (import, reference) in cases {
        let ctx = PackageSources::new()
            .schema(["types"], "struct User {\n    id: u64\n}\n")
            .schema(
                ["api"],
                &format!("{import}\n\nstruct Session {{\n    user: {reference}\n}}\n"),
            )
            .compile()
            .unwrap_or_else(|e| panic!("`{import}` / `{reference}` should resolve: {e}"));

        assert_eq!(ctx.schema_contexts.len(), 2);
        for sc in &ctx.schema_contexts {
            assert!(sc.borrow().frozen_schema.borrow().is_some());
        }
    }
}

#[test]
fn nested_namespace_segments_are_kept() {
    let ctx = PackageSources::new()
        .schema(["chat", "admin"], "struct Ban {\n    who: char[max 64]\n}\n")
        .compile()
        .expect("should compile");

    assert_eq!(
        ctx.schema_contexts[0].borrow().namespace,
        vec!["chat".to_string(), "admin".to_string()]
    );
}

#[test]
fn a_parse_error_is_returned_not_panicked() {
    let err = PackageSources::new()
        .schema(["bad"], "struct {{{ not valid")
        .compile()
        .expect_err("should be an error");

    assert!(err.to_string().contains("bad"), "error names the schema: {err}");
}

#[test]
fn a_deprecated_struct_usage_compiles_successfully_and_is_a_warning() {
    let ctx = PackageSources::new()
        .schema(
            ["chat"],
            "@deprecated = \"use Message2 instead\"\n\
             struct Message {\n    body: char[max 64]\n}\n\n\
             struct Envelope {\n    inner: Message\n}\n",
        )
        .compile()
        .expect("deprecation is a warning, not a build failure");

    let rendered = ctx.rendered_warnings();
    assert_eq!(rendered.len(), 1);
    assert!(rendered[0].contains("'Message' is deprecated"), "got: {}", rendered[0]);
    assert!(rendered[0].contains("use Message2 instead"), "got: {}", rendered[0]);

    let raw = ctx.warnings();
    assert_eq!(raw.len(), 1);
    assert_eq!(raw[0].code.id, "validation::deprecated-type-usage");
}

#[test]
fn no_deprecation_means_no_warnings() {
    let ctx = PackageSources::new()
        .schema(["chat"], "struct Message {\n    body: char[max 64]\n}\n")
        .compile()
        .expect("should compile");

    assert!(ctx.warnings().is_empty());
    assert!(ctx.rendered_warnings().is_empty());
}

#[test]
fn settings_can_allow_away_a_deprecation_warning() {
    let ctx = PackageSources::new()
        .schema(
            ["chat"],
            "@deprecated\n\
             struct Message {\n    body: char[max 64]\n}\n\n\
             struct Envelope {\n    inner: Message\n}\n\n\
             settings {\n    diagnostics.\"validation::deprecated-type-usage\".level = \"allow\"\n}\n",
        )
        .compile()
        .expect("should compile - allow just silences the warning, it isn't a build failure");

    assert!(ctx.warnings().is_empty(), "the allow-overridden warning should vanish entirely");
}

#[test]
fn settings_can_escalate_a_deprecation_warning_to_a_build_failure() {
    let err = PackageSources::new()
        .schema(
            ["chat"],
            "@deprecated\n\
             struct Message {\n    body: char[max 64]\n}\n\n\
             struct Envelope {\n    inner: Message\n}\n\n\
             settings {\n    diagnostics.\"validation::deprecated-type-usage\".level = \"error\"\n}\n",
        )
        .compile()
        .expect_err("escalating to 'error' must fail the build - that's the whole point");

    assert!(err.to_string().contains("Message"), "error names the escalated diagnostic: {err}");
}

#[test]
fn a_wrongly_typed_annotation_value_fails_the_build() {
    // Core had no opinion on these at all before: both of these compiled
    // clean and were then silently dropped by whichever generator read
    // them.
    for (source, expected) in [
        ("@envelope = \"nonsense\"\nprotocol P {\n    function f();\n}\n", "jsonrpc"),
        (
            "protocol P {\n    @timeout_ms = \"abc\"\n    function f();\n}\n",
            "an integer",
        ),
    ] {
        let err = PackageSources::new()
            .schema(["chat"], source)
            .compile()
            .expect_err("a wrongly-typed annotation value is a hard error");
        let text = err.to_string();
        assert!(text.contains("annotation-value-mismatch"), "got: {text}");
        assert!(text.contains(expected), "expected {expected:?} in: {text}");
    }
}

#[test]
fn a_number_an_annotation_cannot_mean_fails_the_build() {
    // A negative `@timeout_ms` built as no timeout, and a negative `@max_depth`
    // satisfied the rule that a struct containing itself has a limit, then
    // read as none (core#171).
    let function = |a: &str| format!("protocol P {{\n    {a}\n    function f() -> u32;\n}}\n");
    let protocol = |a: &str| format!("{a}\nprotocol P {{\n    function f() -> u32;\n}}\n");
    let recursive = |a: &str| format!("{a}\nstruct C {{\n    n: u32\n    inner: C[max 2]\n}}\n");
    let alias = |a: &str| format!("{a}\ntype T = u32\n");
    let from_one = "an integer of at least 1";
    let depth = "an integer from 1 to 4294967295";
    let id = "an integer from 0 to 65535";
    for (key, place, refused, taken, expected) in [
        ("timeout_ms", &function as &dyn Fn(&str) -> String, &[i64::MIN + 1, -5, 0][..], &[1, i64::MAX][..], from_one),
        ("max_depth", &recursive, &[-5, 0, 1 << 32], &[1, (1 << 32) - 1], depth),
        ("max_depth", &alias, &[-5, 0, 1 << 32], &[1, (1 << 32) - 1], depth),
        ("id", &function, &[-1, 65536], &[0, 65535], id),
        ("id", &protocol, &[-1, 65536], &[0, 65535], id),
    ] {
        let compile = |n: i64| {
            let source = place(&format!("@{key} = {n}"));
            PackageSources::new().schema(["chat"], &source).compile().map(|_| ()).map_err(|e| e.to_string())
        };
        for n in refused {
            let err = compile(*n).expect_err(&format!("@{key} = {n}"));
            assert!(err.contains("annotation-value-mismatch"), "@{key} = {n}: {err}");
            assert!(err.contains(&format!("'@{key}' must be {expected}, got")), "@{key} = {n}: {err}");
        }
        for n in taken {
            compile(*n).unwrap_or_else(|e| panic!("@{key} = {n}: {e}"));
        }
    }
}

#[test]
fn an_envelope_alias_is_accepted_everywhere_the_generators_accept_one() {
    // The alias set lives in core now, so every consumer agrees. The
    // playground's own copy was missing `json-rpc`.
    for spelling in ["jsonrpc", "json-rpc", "jsonrpc-2.0", "comline.call@1"] {
        PackageSources::new()
            .schema(
                ["chat"],
                &format!(
                    "@envelope = \"{spelling}\"\nprotocol P {{\n    function f();\n}}\n\
                     settings {{\n    annotations.envelope.allowed = true\n}}\n"
                ),
            )
            .compile()
            .unwrap_or_else(|e| panic!("{spelling} should be accepted: {e}"));
    }
}

#[test]
fn an_unknown_or_misplaced_annotation_fails_the_build() {
    // Both used to compile clean and do nothing (core#171).
    for (source, code, help) in [
        (
            "protocol P {\n    @timout_ms = 5\n    function f() -> u32;\n}\n",
            "annotations::unknown",
            "did you mean `@timeout_ms`?",
        ),
        (
            "@confidential\nprotocol P {\n    function f();\n}\n",
            "annotations::unknown",
            "a protocol takes",
        ),
        (
            "@timeout_ms = 5\nstruct S {\n    id: u64\n}\n",
            "annotations::misplaced",
            "it goes on a function",
        ),
    ] {
        let err = PackageSources::new().schema(["chat"], source).compile().expect_err(source).to_string();
        assert!(err.contains(code), "{source}: {err}");
        assert!(err.contains(help), "{source}: {err}");
    }
}

#[test]
fn a_misspelled_settings_key_fails_the_build_with_a_suggestion() {
    // Used to compile clean and do nothing at all.
    let err = PackageSources::new()
        .schema(
            ["chat"],
            "struct Message {\n    body: char[max 64]\n}\n\n\
             settings {\n    annotations.envelope.alowed = true\n}\n",
        )
        .compile()
        .expect_err("an unrecognised settings key is a hard error");

    let text = err.to_string();
    assert!(text.contains("settings::unknown-key"), "got: {text}");
    assert!(text.contains("annotations.envelope.allowed"), "should suggest the fix: {text}");
}

#[test]
fn an_unknown_top_level_settings_key_still_builds() {
    // `settings` stays an open namespace outside the groups core owns.
    PackageSources::new()
        .schema(
            ["chat"],
            "struct Message {\n    body: char[max 64]\n}\n\n\
             settings {\n    forbid_indexing = true\n    max_depth = 8\n}\n",
        )
        .compile()
        .expect("an open-namespace key must not fail the build");
}

#[test]
fn a_wrongly_typed_settings_value_fails_even_when_nothing_uses_it() {
    // No validator is referenced anywhere, so `enforcement` never looks at
    // this key - it used to build clean.
    let err = PackageSources::new()
        .schema(
            ["chat"],
            "struct Message {\n    body: char[max 64]\n}\n\n\
             settings {\n    validators.allowed = Tru\n}\n",
        )
        .compile()
        .expect_err("a wrongly-typed settings value is a hard error");

    let text = err.to_string();
    assert!(text.contains("must be a boolean"), "got: {text}");
    assert!(!text.contains("Identifier("), "no Debug dump in user text: {text}");
}

#[test]
fn a_malformed_diagnostic_level_is_its_own_build_failure() {
    let err = PackageSources::new()
        .schema(
            ["chat"],
            "@deprecated\n\
             struct Message {\n    body: char[max 64]\n}\n\n\
             struct Envelope {\n    inner: Message\n}\n\n\
             settings {\n    diagnostics.\"validation::deprecated-type-usage\".level = \"nope\"\n}\n",
        )
        .compile()
        .expect_err("a malformed level value is a hard error, not silently ignored");

    assert!(err.to_string().contains("invalid-diagnostic-level"), "got: {err}");
}

#[test]
fn an_error_colliding_with_a_type_is_a_duplicate_declaration() {
    // Both generate a type named after themselves - `export interface Test`
    // in TypeScript, `pub struct Test` in Rust - so this emitted two
    // definitions of `Test` and the generated code did not compile. Core
    // excluded errors from the duplicate check outright, so nothing said so.
    for (label, source) in [
        ("struct", "struct Test {\n    a: char[max 64]\n}\n\nerror Test {\n    message = \"\"\n}\n"),
        ("enum", "enum Test {\n    A\n}\n\nerror Test {\n    message = \"\"\n}\n"),
        (
            "protocol",
            "protocol Test {\n    function f();\n}\n\nerror Test {\n    message = \"\"\n}\n",
        ),
        // Two errors were not caught either.
        (
            "another error",
            "error Test {\n    message = \"\"\n}\n\nerror Test {\n    message = \"\"\n}\n",
        ),
    ] {
        let err = PackageSources::new()
            .schema(["chat"], source)
            .compile()
            .err()
            .unwrap_or_else(|| panic!("{label} + error Test should be rejected"));
        let text = err.to_string();
        assert!(text.contains("Duplicate definition"), "{label}: {text}");
        assert!(text.contains("Test"), "{label}: {text}");
    }
}

#[test]
fn a_settings_preset_may_share_a_name_with_a_declaration() {
    // A `settings` block generates no type, so it cannot collide in codegen
    // and stays in its own namespace. This is the case the editor has to
    // disambiguate rather than the one core should reject.
    PackageSources::new()
        .schema(
            ["chat"],
            "struct Test {\n    a: char[max 64]\n}\n\n\
             settings Test {\n    validators.allowed = true\n}\n",
        )
        .compile()
        .expect("a settings preset is a separate namespace");
}

#[test]
fn a_name_that_is_not_a_type_is_rejected_in_a_type_position() {
    // Resolution was presence-only, so anything in the symbol table passed
    // as a field's type. Each of these compiled clean.
    for (source, expected) in [
        (
            "error Boom {\n    message = \"\"\n}\n\nstruct S {\n    f: Boom\n}\n",
            "an error",
        ),
        (
            "protocol P {\n    function f();\n}\n\nstruct S {\n    f: P\n}\n",
            "a protocol",
        ),
        ("const LIMIT: u16 = 20\n\nstruct S {\n    f: LIMIT\n}\n", "a constant"),
    ] {
        let err = PackageSources::new()
            .schema(["chat"], source)
            .compile()
            .expect_err("a non-type in a type position is an error");
        let text = err.to_string();
        assert!(text.contains("not a type"), "got: {text}");
        assert!(text.contains(expected), "expected {expected:?} in: {text}");
    }
}

#[test]
fn an_error_is_still_usable_where_an_error_belongs() {
    // The flip side of the two tests above: folding errors into the
    // declaration namespace must not disturb `! Name` throws, which is the
    // one place an error is meant to be named.
    PackageSources::new()
        .schema(
            ["chat"],
            "error Rejected {\n    message = \"\"\n}\n\n\
             protocol Chat {\n    function send(text: char[max 64]) ! Rejected;\n}\n",
        )
        .compile()
        .expect("a throws clause must still resolve its error");
}

#[test]
fn a_duplicate_settings_block_is_reported_rather_than_silently_dropped() {
    // `effective::schema_settings` keys named blocks by name and keeps a
    // single unnamed slot, so a second block with the same name replaced
    // the first outright - everything written in the first was discarded
    // with no diagnostic anywhere.
    for (label, source) in [
        (
            "named",
            "struct S {\n    a: char[max 64]\n}\n\n\
             settings Strict {\n    validators.allowed = true\n}\n\n\
             settings Strict {\n    annotations.envelope.allowed = true\n}\n",
        ),
        (
            "unnamed",
            "struct S {\n    a: char[max 64]\n}\n\n\
             settings {\n    validators.allowed = true\n}\n\n\
             settings {\n    annotations.envelope.allowed = true\n}\n",
        ),
    ] {
        let err = PackageSources::new()
            .schema(["chat"], source)
            .compile()
            .err()
            .unwrap_or_else(|| panic!("a duplicate {label} block should be reported"));
        let text = err.to_string();
        assert!(text.contains("settings::duplicate-block"), "{label}: {text}");
        assert!(text.contains("only the last one"), "{label}: {text}");
    }
}

#[test]
fn distinct_settings_blocks_are_still_fine() {
    PackageSources::new()
        .schema(
            ["chat"],
            "struct S {\n    a: char[max 64]\n}\n\n\
             settings {\n    validators.allowed = true\n}\n\n\
             settings Strict {\n    annotations.envelope.allowed = true\n}\n\n\
             settings Lax {\n    validators.allowed = false\n}\n",
        )
        .compile()
        .expect("one unnamed block plus distinct named blocks is the normal case");
}

/// A schema's filename becomes its namespace, and that namespace becomes a
/// module name in every generated language. Some names don't survive the
/// trip - `lib.ids` generated `src/lib.rs` straight over the Rust crate
/// root, losing the whole module tree with no diagnostic anywhere.
#[test]
fn a_schema_named_after_a_target_module_is_rejected() {
    for name in ["main", "lib", "mod", "index"] {
        let err = PackageSources::new()
            .schema([name], "struct Thing {\n    id: u64\n}\n")
            .compile()
            .err()
            .unwrap_or_else(|| panic!("'{name}.ids' should be rejected"));
        let text = err.to_string();
        assert!(text.contains(&format!("schema '{name}.ids'")), "{name}: {text}");
        assert!(text.contains("reserved name"), "{name}: {text}");
        assert!(text.contains("module name in generated code"), "{name}: {text}");
    }
}

/// The other half: a name the schema language itself has spoken for. No
/// `use` could ever address `self.ids` - `use self::Thing` already means
/// something else - so it gets its own explanation.
#[test]
fn a_schema_named_after_a_keyword_is_rejected() {
    for name in ["self", "struct", "use", "string"] {
        let err = PackageSources::new()
            .schema([name], "struct Thing {\n    id: u64\n}\n")
            .compile()
            .err()
            .unwrap_or_else(|| panic!("'{name}.ids' should be rejected"));
        let text = err.to_string();
        assert!(text.contains("keyword of the schema language"), "{name}: {text}");
    }
}

/// A directory is as much a module as a file is: `main/foo.ids` needs a
/// `src/main.rs` beside `src/main/foo.rs` in the generated crate.
#[test]
fn a_reserved_directory_segment_is_rejected_too() {
    let err = PackageSources::new()
        .schema(["main", "foo"], "struct Thing {\n    id: u64\n}\n")
        .compile()
        .err()
        .expect("'main/foo.ids' should be rejected");
    assert!(err.to_string().contains("reserved name 'main'"), "{err}");
}

#[test]
fn an_ordinary_schema_name_still_builds() {
    PackageSources::new()
        .schema(["greeting"], "struct Thing {\n    id: u64\n}\n")
        .compile()
        .expect("'greeting.ids' is a perfectly good name");
}

/// An imported validator's targets are checked too - `std`'s `StringBounds`
/// is the case that matters most, and it used to be skipped entirely
/// because its declaration isn't among the importing schema's own units.
#[test]
fn an_imported_validator_is_checked_against_the_field_type() {
    let err = PackageSources::new()
        .schema(
            ["api"],
            "use std::validators::StringBounds\n\nstruct S {\n    @validators = [StringBounds(min_chars = 1)]\n    n: s32\n}\n",
        )
        .compile()
        .err()
        .expect("StringBounds on an s32 field must not build");
    let text = err.to_string();
    assert!(text.contains("validator 'StringBounds' applies to `string`, not `s32`"), "{text}");

    PackageSources::new()
        .schema(
            ["api"],
            "use std::validators::StringBounds\n\nstruct S {\n    @validators = [StringBounds(min_chars = 1)]\n    n: char[max 64]\n}\n",
        )
        .compile()
        .expect("StringBounds on a string field builds");
}

/// An imported validator's arguments are checked against its declaration,
/// the same as a local one's.
#[test]
fn an_imported_validators_arguments_are_checked() {
    let fails = |field: &str| {
        PackageSources::new()
            .schema(["api"], &format!("use std::validators::StringBounds\n\nstruct S {{\n    {field}\n    n: char[max 64]\n}}\n"))
            .compile()
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };

    let text = fails("@validators = [StringBounds(max_char = 3)]");
    assert!(text.contains("validator 'StringBounds' has no argument 'max_char' - did you mean 'max_chars'?"), "{text}");

    let text = fails("@validators = [StringBounds(min_chars = \"3\")]");
    assert!(text.contains("validator 'StringBounds': argument 'min_chars' expects"), "{text}");

    let text = fails("@validators = [StringBounds(min_chars = 1, min_chars = 2)]");
    assert!(text.contains("duplicate argument 'min_chars' to validator 'StringBounds'"), "{text}");

    // Both of std's properties have defaults: bare is fine.
    assert_eq!(fails("@validators = [StringBounds]"), "");
}

#[test]
fn an_imported_validator_without_a_default_needs_its_argument() {
    let rules = "validator AtLeast for u32 {\n    min: u32\n    validate {\n        \
                 assert(value >= params.min, f\"{value.name} is too small\")\n    }\n}\n";
    let build = |call: &str| {
        PackageSources::new()
            .schema(["rules"], rules)
            .schema(["api"], &format!("use package::rules::AtLeast\n\nstruct S {{\n    @validators = [{call}]\n    n: u32\n}}\n"))
            .compile()
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    let text = build("AtLeast");
    assert!(text.contains("validator 'AtLeast' is missing argument 'min'"), "{text}");
    assert_eq!(build("AtLeast(min = 1)"), "");

    // Misspelled, it's reported once: as the misspelling.
    let text = build("AtLeast(mni = 1)");
    assert!(text.contains("did you mean 'min'?"), "{text}");
    assert!(!text.contains("missing argument"), "{text}");
}

/// Both the validator and the alias a field uses can come from another
/// schema of the same package.
#[test]
fn an_imported_alias_resolves_before_matching() {
    let types = "type AccountName = char[max 64]\ntype Count = u32\n\n\
                 validator NonEmpty for string {\n    validate {\n        assert(value.length > 0, f\"{value.name} is empty\")\n    }\n}\n";
    PackageSources::new()
        .schema(["types"], types)
        .schema(
            ["api"],
            "use package::types::{AccountName, NonEmpty}\n\nstruct S {\n    @validators = [NonEmpty()]\n    name: AccountName\n}\n",
        )
        .compile()
        .expect("an alias of string matches `for string`");

    let err = PackageSources::new()
        .schema(["types"], types)
        .schema(
            ["api"],
            "use package::types::{Count, NonEmpty}\n\nstruct S {\n    @validators = [NonEmpty()]\n    n: Count\n}\n",
        )
        .compile()
        .err()
        .expect("an alias of u32 does not match `for string`");
    let text = err.to_string();
    assert!(text.contains("applies to `string`, not `Count` (`u32`)"), "{text}");
}

// A package's default bound reaches its own schemas' positions (core#98).
#[test]
fn a_package_default_bound_reaches_its_schemas() {
    let config = "congregation app\nspecification_version = 1\n\n\
                  settings = {\n    bounds = {\n        string = {\n            max = 48\n        }\n    }\n}\n";
    let ctx = PackageSources::new()
        .config(config)
        .schema(["api"], "struct R {\n    name: string\n}\n")
        .compile()
        .expect("should compile");
    let schema = ctx.schema_contexts[0].borrow();
    let frozen = schema.frozen_schema.borrow();
    let ty = frozen.as_ref().unwrap().iter().find_map(|u| match u {
        comline_core::schema::ir::frozen::unit::FrozenUnit::Struct(unit_items::Struct { fields, .. }) => match &fields[0] {
            comline_core::schema::ir::frozen::unit::FrozenUnit::Field(unit_items::Field { ty, .. }) => Some(ty.to_string()),
            _ => None,
        },
        _ => None,
    });
    assert_eq!(ty.as_deref(), Some("char[max 48]"));
}
