use comline_core::package::config::idl::grammar;

#[test]
fn test_parse_simple_congregation() {
    let code = r#"
congregation MyProject

version = "1.0.0"
active = true
count = 42
"#;
    let result = grammar::parse(code);
    assert!(result.is_ok(), "Failed to parse simple congregation: {:?}", result.err());
    
    let congregation = result.unwrap();
    assert_eq!(congregation.name.value, "MyProject");
    assert_eq!(congregation.assignments.len(), 3);
}

#[test]
fn test_parse_list() {
    let code = r#"
congregation Lists

items = ["a", "b", "c"]
numbers = [1, 2, 3]
mixed = ["a", 1, true]
"#;
    let result = grammar::parse(code);
    assert!(result.is_ok());
    let congregation = result.unwrap();
    assert_eq!(congregation.assignments.len(), 3);
}

#[test]
fn test_parse_dictionary() {
    let code = r#"
congregation Config

database = {
    host = "localhost"
    port = 5432
    enabled = true
}
"#;
    let result = grammar::parse(code);
    assert!(result.is_ok());
    
    let congregation = result.unwrap();
    // Verify structure deep access later with helpers
    assert_eq!(congregation.assignments.len(), 1);
}

#[test]
fn test_parse_comments() {
    let code = r#"
// This is a comment
congregation WithComments

/* Block comment */
key = "value" // Inline comment
"#;
    let result = grammar::parse(code);
    assert!(result.is_ok());
}

#[test]
fn test_nested_complex() {
    let code = r#"
congregation Complex

servers = [
    {
        name = "primary"
        ip = "10.0.0.1"
    },
    {
        name = "backup"
        ip = "10.0.0.2"
    }
]
"#;
    let result = grammar::parse(code);
    assert!(result.is_ok());
}

#[test]
fn test_complex_keys() {
    let code = r#"
congregation KeysTest

// Namespaced
std::publish::REGISTRY = "main"

// Item Version Meta
python#3.12.0 = { path = "/usr/bin/python" }
lib::foo#1.0 = true

// Dependency Address
std@latest = "std"
foo::bar@1.0.0 = "bar"
"#;
    let result = grammar::parse(code);
    assert!(result.is_ok(), "Failed to parse complex keys: {:?}", result.err());
    let config = result.unwrap();
    assert_eq!(config.assignments.len(), 5);
}

#[test]
fn test_hyphenated_namespaced_key() {
    // A diagnostic code id (`validation::deprecated-type-usage`) needs a
    // hyphen inside a `::`-namespaced key - as a bare top-level key, nested
    // inside a dictionary (the `settings.diagnostics.<code>.level` shape),
    // and as a `Value::Namespaced` (the cross-package `settings =
    // <dep>::settings::<name>` reference shape, unaffected by this widened
    // regex since it requires no hyphen but shouldn't reject one either).
    let code = r#"
congregation HyphenTest

validation::deprecated-type-usage = "warn"

diagnostics = {
    validation::deprecated-type-usage = "warn"
}

settings = my-dep::settings::Strict
"#;
    let result = grammar::parse(code);
    assert!(result.is_ok(), "Failed to parse hyphenated namespaced key: {:?}", result.err());
    let config = result.unwrap();
    assert_eq!(config.assignments.len(), 3);
}

#[test]
fn test_unquoted_identifiers() {
    let code = r#"
congregation Identifiers

mode = all
status = active
list = [ one, two, three ]
"#;
    let result = grammar::parse(code);
    assert!(result.is_ok(), "Failed to parse unquoted identifiers: {:?}", result.err());
    let config = result.unwrap();
    
    // Check values
    // mode = all -> Identifier(all)
    // list -> List([Identifier(one), ...])
}

#[test]
fn test_real_world_structure() {
    let code = r#"
congregation TestProject
specification_version = 1

code_generation = {
    languages = {
        python#3.11 = {}
        rust#1.70 = {}
    }
}

publish_registries = {
    mainstream = std::publish::MAINSTREAM_REGISTRY
    local = { uri = "local://tmp" }
}
"#;
    let result = grammar::parse(code);
    assert!(result.is_ok(), "Failed to parse real world structure: {:?}", result.err());
}

#[test]
fn test_invalid_syntax() {
    let code = r#"
congregation Invalid
key without equals
"#;
    let result = grammar::parse(code);
    assert!(result.is_err());
}

#[test]
fn assignments_carry_real_spans_at_every_nesting_depth() {
    // Needed for position-based hover: every `Assignment`, top-level and
    // nested inside a `Dictionary`, must carry a byte span that actually
    // covers its own `key = value` text and nests correctly inside its
    // parent's.
    let code = "congregation Spans\nsettings = {\n    validators = {\n        allowed = false\n    }\n}\n";
    let congregation = grammar::parse(code).expect("should parse");

    let settings = &congregation.assignments[0];
    assert_eq!(&code[settings.span.0..settings.span.1], "settings = {\n    validators = {\n        allowed = false\n    }\n}");

    let grammar::Value::Dictionary(settings_dict) = &settings.value.value else {
        panic!("settings should be a dictionary");
    };
    let validators = &settings_dict.assignments[0];
    assert_eq!(&code[validators.span.0..validators.span.1], "validators = {\n        allowed = false\n    }");
    assert!(validators.span.0 > settings.span.0, "nested span should start after its parent's");
    assert!(validators.span.1 < settings.span.1, "nested span should end before its parent's");

    let grammar::Value::Dictionary(validators_dict) = &validators.value.value else {
        panic!("validators should be a dictionary");
    };
    let allowed = &validators_dict.assignments[0];
    assert_eq!(&code[allowed.span.0..allowed.span.1], "allowed = false");
    assert!(allowed.span.0 > validators.span.0 && allowed.span.1 < validators.span.1);
}

// ---- Hops in values (core#317): `Value::Hop` ----

/// How a value reads, by variant: `hop` for a `.member` or `#id` form,
/// `ns` for a plain `::` path, `str`, `list[..]`, `dict`, or `other`.
fn shape(value: &grammar::Value) -> String {
    match value {
        grammar::Value::Hop(h) => format!("hop:{}", h.value),
        grammar::Value::Namespaced(n) => format!("ns:{}", n.value),
        grammar::Value::String(s) => format!("str:{}", s.value),
        grammar::Value::List(l) => {
            format!(
                "list[{}]",
                l.items.iter().map(shape).collect::<Vec<_>>().join(", ")
            )
        }
        grammar::Value::Dictionary(_) => "dict".to_string(),
        _ => "other".to_string(),
    }
}

/// The shape of the value of the first assignment of `congregation T` + `body`.
fn first_value(body: &str) -> String {
    let code = format!("congregation T\n{body}\n");
    let congregation =
        grammar::parse(&code).unwrap_or_else(|e| panic!("{body:?} should parse: {e:?}"));
    shape(&congregation.assignments[0].value.value)
}

#[test]
fn a_hop_with_a_member_is_a_hop() {
    assert_eq!(
        first_value("x = shop::orders::Order.blob"),
        "hop:shop::orders::Order.blob"
    );
    // One schema segment, or none past the package.
    assert_eq!(first_value("x = shop::Order.blob"), "hop:shop::Order.blob");
    assert_eq!(first_value("x = a::b::c::D.e_1"), "hop:a::b::c::D.e_1");
}

#[test]
fn a_hop_with_an_id_is_a_hop_with_or_without_a_member() {
    assert_eq!(
        first_value("x = blobs#1a2b3c4d::api::Blob"),
        "hop:blobs#1a2b3c4d::api::Blob"
    );
    assert_eq!(
        first_value("x = blobs#1a2b3c4d::api::Upload.data"),
        "hop:blobs#1a2b3c4d::api::Upload.data"
    );
}

#[test]
fn a_hop_with_neither_stays_a_namespaced_value() {
    assert_eq!(first_value("x = blobs::api::Blob"), "ns:blobs::api::Blob");
    assert_eq!(
        first_value("x = my-dep::settings::Strict"),
        "ns:my-dep::settings::Strict"
    );
}

#[test]
fn a_pinned_acceptance_parses_as_lists_of_hops_and_cause_tokens() {
    let value = first_value(
        "accept_unverified = {\n    Orders = {\n        bounded_size = [\n            \
         [shop::orders::Order.blob, uploads::api::Upload.data, blobs::api::Blob],\n            \
         [\"Orders.send(note)\"]\n        ]\n    }\n}",
    );
    assert_eq!(value, "dict");

    let congregation = grammar::parse(
        "congregation T\nx = [[shop::orders::Order.blob, uploads::api::Upload.data, blobs::api::Blob], \
         [\"Orders.send(note)\"], [b#1a2b3c4d::api::B]]\n",
    )
    .unwrap();
    assert_eq!(
        shape(&congregation.assignments[0].value.value),
        "list[list[hop:shop::orders::Order.blob, hop:uploads::api::Upload.data, ns:blobs::api::Blob], \
         list[str:\"Orders.send(note)\"], list[hop:b#1a2b3c4d::api::B]]"
    );
}

#[test]
fn a_hop_nests_inside_a_dictionary_among_other_assignments() {
    let code = "congregation T\n\
                dependencies = {\n    shop = {\n        path = \"../shop\"\n        \
                accept_unverified = { Orders = { bounded_size = [[shop::orders::Order.blob]] } }\n    }\n}\n\
                wire = { handshake = \"none\" }\n";
    let congregation = grammar::parse(code).expect("should parse");
    assert_eq!(congregation.assignments.len(), 2);
}

#[test]
fn a_hop_is_a_value_never_a_key() {
    assert!(grammar::parse("congregation T\nshop::orders::Order.blob = 1\n").is_err());
    assert!(grammar::parse("congregation T\nblobs#1a2b3c4d::api::Blob = 1\n").is_err());
}

#[test]
fn a_hop_has_one_member_and_a_lowercase_eight_digit_id() {
    for bad in [
        "x = shop::orders::Order.blob.more",
        "x = shop::orders::Order.",
        "x = shop::orders::Order.1blob",
        "x = blobs#1a2b3c::api::Blob",
        "x = blobs#1A2B3C4D::api::Blob",
        "x = blobs#1a2b3c4d",
    ] {
        assert!(
            grammar::parse(&format!("congregation T\n{bad}\n")).is_err(),
            "{bad} should not parse"
        );
    }
}

#[test]
fn keys_and_values_that_parsed_before_parse_as_before() {
    // A variable (`a.b`) has no `::`, and a version meta key has no `::` after its `#`.
    assert_eq!(first_value("x = settings.diagnostics"), "other");
    let code = "congregation T\nvalidation::deprecated-type-usage = \"warn\"\n\
                diagnostics = { validation::deprecated-type-usage = \"warn\" }\n\
                code_generation = { languages = { python#3.11 = {} rust#1.70 = {} } }\n\
                settings = my-dep::settings::Strict\n";
    let congregation = grammar::parse(code).expect("should parse");
    assert_eq!(congregation.assignments.len(), 4);
    assert!(matches!(
        congregation.assignments[0].value.key,
        grammar::Key::Namespaced(_)
    ));
    assert!(matches!(
        congregation.assignments[3].value.value,
        grammar::Value::Namespaced(_)
    ));
}
