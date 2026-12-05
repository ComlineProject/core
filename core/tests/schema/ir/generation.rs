// Comprehensive IR generation tests

use comline_core::schema::idl::grammar;
use comline_core::schema::ir::frozen::unit_items;

#[cfg(test)]
mod ir_generation_tests {
    use super::*;
    use comline_core::schema::ir::compiler::interpreter::incremental::IncrementalInterpreter;
    use comline_core::schema::ir::compiler::Compile;

    #[test]
    fn test_simple_struct_ir() {
        let code = r#"
struct User {
    id: u64
    name: string
}
"#;
        // Should not panic - basic smoke test
        let result = grammar::parse(code);
        assert!(result.is_ok(), "Failed to parse simple struct");

        // Generate IR and validate content
        let ir_units = IncrementalInterpreter::from_source(code);

        // Should generate 1 IR unit (the struct)
        assert_eq!(ir_units.len(), 1, "Expected 1 IR unit");

        // Validate it's a Struct with correct structure
        match &ir_units[0] {
            comline_core::schema::ir::frozen::unit::FrozenUnit::Struct(unit_items::Struct { name, fields, .. }) => {
                assert_eq!(name, "User", "Struct name should be 'User'");
                assert_eq!(fields.len(), 2, "Should have 2 fields");
            }
            _ => panic!("Expected Struct IR unit, got {:?}", ir_units[0]),
        }
    }

    #[test]
    fn test_enum_ir() {
        let code = r#"
enum Status {
    Active
    Inactive
    Pending
}
"#;
        let result = grammar::parse(code);
        assert!(result.is_ok(), "Failed to parse enum");

        let ir_units = IncrementalInterpreter::from_source(code);

        assert_eq!(ir_units.len(), 1);

        match &ir_units[0] {
            comline_core::schema::ir::frozen::unit::FrozenUnit::Enum(unit_items::Enum { name, .. }) => {
                assert_eq!(name, "Status");
                // Note: We'd check variants here, but currently just validating name
            }
            _ => panic!("Expected Enum unit"),
        }
    }

    #[test]
    fn test_settings_ir() {
        use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};

        let code = r#"
/// Project-wide switches.
settings Project {
    forbid_indexing = true
    max_depth = 8
    label = "core"
}
"#;
        assert!(grammar::parse(code).is_ok(), "Failed to parse settings block");

        let ir_units = IncrementalInterpreter::from_source(code);
        assert_eq!(ir_units.len(), 1);

        match &ir_units[0] {
            FrozenUnit::Settings(unit_items::Settings { docstring, name, values, .. }) => {
                use comline_core::settings::value::SettingsValue;

                assert_eq!(name.as_deref(), Some("Project"));
                assert_eq!(docstring.as_deref(), Some("Project-wide switches."));

                assert_eq!(values.get("forbid_indexing"), Some(&SettingsValue::Bool(true)));
                assert_eq!(values.get("max_depth"), Some(&SettingsValue::Integer(8)));
                assert_eq!(values.get("label"), Some(&SettingsValue::Str("core".to_string())));
            }
            other => panic!("Expected Settings unit, got {other:?}"),
        }
    }

    #[test]
    fn test_annotations_are_captured() {
        use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};

        let code = r#"
@internal=true
struct Message {
    @min=3
    body: string

    @validators=[StringBounds(min_chars=3, max_chars=12)]
    recipient: string
}
"#;
        let ir_units = IncrementalInterpreter::from_source(code);
        assert_eq!(ir_units.len(), 1);

        let FrozenUnit::Struct(unit_items::Struct { parameters, fields, .. }) = &ir_units[0] else {
            panic!("expected Struct, got {:?}", ir_units[0]);
        };

        // struct-level @internal=true
        assert_eq!(parameters.len(), 1);
        // A real typed bool now, not the text "true".
        assert!(matches!(
            &parameters[0],
            FrozenUnit::Property { name, value }
                if name == "internal" && *value == ConfigValue::Bool(true)
        ));

        // field-level @min=3
        let FrozenUnit::Field(unit_items::Field { parameters: field_params, .. }) = &fields[0] else {
            panic!("expected Field, got {:?}", fields[0]);
        };
        assert!(matches!(
            &field_params[0],
            FrozenUnit::Property { name, value }
                if name == "min" && *value == ConfigValue::Integer(3)
        ));

        // field-level @validators=[Call(kwargs)] — one ValidatorRef per call,
        // name + kwargs kept structured.
        let FrozenUnit::Field(unit_items::Field { parameters: rcpt_params, .. }) = &fields[1] else {
            panic!("expected Field, got {:?}", fields[1]);
        };
        let FrozenUnit::ValidatorRef(unit_items::ValidatorRef { name, args, .. }) = &rcpt_params[0] else {
            panic!("expected ValidatorRef, got {:?}", rcpt_params[0]);
        };
        assert_eq!(name, "StringBounds");
        let kwargs: Vec<(&str, &ConfigValue)> = args
            .iter()
            .map(|p| match p {
                FrozenUnit::Property { name, value } => (name.as_str(), value),
                other => panic!("expected Property, got {other:?}"),
            })
            .collect();
        // Validator arguments keep their types too, so argument checking
        // no longer has to re-parse rendered text to guess one.
        assert_eq!(
            kwargs,
            vec![
                ("min_chars", &ConfigValue::Integer(3)),
                ("max_chars", &ConfigValue::Integer(12)),
            ]
        );
    }

    #[test]
    fn a_quoted_annotation_value_is_distinguishable_from_a_bare_one() {
        use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};

        // The point of typing the IR: these two used to freeze
        // identically, because the value was rendered to text with its
        // quotes stripped.
        let quoted = IncrementalInterpreter::from_source(
            "@framing = \"datagram\"\nprotocol P {\n    function f();\n}\n",
        );
        let bare = IncrementalInterpreter::from_source(
            "@framing = datagram\nprotocol P {\n    function f();\n}\n",
        );

        let value_of = |units: &[FrozenUnit]| -> ConfigValue {
            let FrozenUnit::Protocol(unit_items::Protocol { parameters, .. }) = &units[0] else {
                panic!("expected Protocol, got {:?}", units[0]);
            };
            match &parameters[0] {
                FrozenUnit::Property { value, .. } => value.clone(),
                other => panic!("expected Property, got {other:?}"),
            }
        };

        assert_eq!(value_of(&quoted), ConfigValue::Str("datagram".to_string()));
        assert_eq!(value_of(&bare), ConfigValue::Name("datagram".to_string()));
        assert_ne!(value_of(&quoted), value_of(&bare));

        // Both still render to the same flat text, so a consumer that only
        // wants the text is unaffected.
        assert_eq!(value_of(&quoted).as_text().as_deref(), Some("datagram"));
        assert_eq!(value_of(&bare).as_text().as_deref(), Some("datagram"));
    }

    #[test]
    fn test_bare_annotation_marker_freezes_with_no_expression() {
        use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};

        let code = r#"
protocol P {
    @idempotent
    @timeout_ms = 100
    function f();
}
"#;
        let ir_units = IncrementalInterpreter::from_source(code);
        let FrozenUnit::Protocol(unit_items::Protocol { functions, .. }) = &ir_units[0] else {
            panic!("expected Protocol, got {:?}", ir_units[0]);
        };
        let FrozenUnit::Function(unit_items::Function { parameters, .. }) = &functions[0] else {
            panic!("expected Function, got {:?}", functions[0]);
        };

        assert!(matches!(
            &parameters[0],
            FrozenUnit::Property { name, value }
                if name == "idempotent" && value.is_marker()
        ));
        assert!(matches!(
            &parameters[1],
            FrozenUnit::Property { name, value }
                if name == "timeout_ms" && *value == ConfigValue::Integer(100)
        ));
    }

    #[test]
    fn test_validator_declaration_ir() {
        use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};

        let code = r#"
/// Bounds a string's length.
validator StringBounds for string {
    min_chars: u32 = 0
    max_chars: u32 = 1024

    validate {
        assert(value.length >= params.min_chars,
               f"{value.name} must be at least {params.min_chars} characters")
        assert(value.length <= params.max_chars or value.name == "root",
               f"{value.name} is too long")
    }
}
"#;
        assert!(grammar::parse(code).is_ok(), "validator should parse");

        let ir_units = IncrementalInterpreter::from_source(code);
        assert_eq!(ir_units.len(), 1);

        let FrozenUnit::Validator(unit_items::Validator { docstring, name, properties, expression_block, .. }) = &ir_units[0]
        else {
            panic!("expected Validator, got {:?}", ir_units[0]);
        };
        assert_eq!(name, "StringBounds");
        assert_eq!(docstring.as_deref(), Some("Bounds a string's length."));
        assert_eq!(properties.len(), 2);
        assert!(matches!(
            &properties[0],
            FrozenUnit::Field(unit_items::Field { name, .. }) if name == "min_chars"
        ));

        // the validate block is captured as structured asserts
        let FrozenUnit::ExpressionBlock { asserts } = &**expression_block else {
            panic!("expected ExpressionBlock, got {:?}", expression_block);
        };
        assert_eq!(asserts.len(), 2);

        let FrozenUnit::Assert(unit_items::Assert { condition, message, references, .. }) = &asserts[0] else {
            panic!("expected Assert, got {:?}", asserts[0]);
        };
        assert_eq!(condition, "value.length >= params.min_chars");
        assert_eq!(
            message,
            "{value.name} must be at least {params.min_chars} characters"
        );
        assert_eq!(references, &["value.length", "params.min_chars"]);

        let FrozenUnit::Assert(unit_items::Assert { condition, references, .. }) = &asserts[1] else {
            panic!("expected Assert, got {:?}", asserts[1]);
        };
        assert_eq!(
            condition,
            r#"value.length <= params.max_chars or value.name == "root""#
        );
        // string operand is not a member path -> not listed
        assert_eq!(
            references,
            &["value.length", "params.max_chars", "value.name"]
        );
    }

    #[test]
    fn test_protocol_with_functions_ir() {
        let code = r#"
protocol UserService {
    function getUser(u64) -> string;
    function createUser(string, string) -> u64;
    function deleteUser(u64) -> bool;
}
"#;
        let result = grammar::parse(code);
        assert!(result.is_ok(), "Failed to parse protocol");

        let ir_units = IncrementalInterpreter::from_source(code);

        assert_eq!(ir_units.len(), 1);
        match &ir_units[0] {
            comline_core::schema::ir::frozen::unit::FrozenUnit::Protocol(unit_items::Protocol {
                name,
                functions,
                ..
            }) => {
                assert_eq!(name, "UserService");
                assert_eq!(functions.len(), 3);
            }
            _ => panic!("Expected Protocol unit"),
        }
    }

    #[test]
    fn test_const_ir() {
        let code = r#"
const MAX_USERS: u32 = 1000
const API_VERSION: string = "v1.0"
const ENABLED: bool = true
const MIN_VALUE: s8 = -128
"#;
        let result = grammar::parse(code);
        assert!(result.is_ok(), "Failed to parse constants");

        let ir_units = IncrementalInterpreter::from_source(code);

        assert_eq!(ir_units.len(), 4); // 4 constants

        // Just verify types
        match &ir_units[0] {
            comline_core::schema::ir::frozen::unit::FrozenUnit::Constant(unit_items::Constant { name, .. }) => {
                assert_eq!(name, "MAX_USERS");
            }
            _ => panic!("Expected Constant unit"),
        }
    }

    #[test]
    fn test_import_ir() {
        let code = "import std";
        let result = grammar::parse(code);
        assert!(result.is_ok(), "Failed to parse import");

        let ir_units = IncrementalInterpreter::from_source(code);
        assert_eq!(ir_units.len(), 1);
        match &ir_units[0] {
            comline_core::schema::ir::frozen::unit::FrozenUnit::Import(unit_items::Import { path, .. }) => {
                assert_eq!(path, "std");
            }
            _ => panic!("Expected Import unit"),
        }
    }

    #[test]
    fn test_struct_with_arrays_ir() {
        let code = r#"
struct Container {
    items: string[]
    buffer: u8[256]
    matrix: u32[][]
}
"#;
        let result = grammar::parse(code);
        assert!(result.is_ok(), "Failed to parse struct with arrays");

        let ir_units = IncrementalInterpreter::from_source(code);
        assert_eq!(ir_units.len(), 1);
        match &ir_units[0] {
            comline_core::schema::ir::frozen::unit::FrozenUnit::Struct(unit_items::Struct { name, fields, .. }) => {
                assert_eq!(name, "Container");
                assert_eq!(fields.len(), 3);
            }
            _ => panic!("Expected Struct unit"),
        }
    }

    #[test]
    fn test_complete_idl_ir() {
        let code = r#"
import std

const MAX_USERS: u32 = 100

enum Status {
    Active
    Inactive
}

struct User {
    id: u64
    name: string
    status: Status
    tags: string[]
}

protocol API {
    function get(u64) -> User;
    function list() -> User[];
    function delete(u64) -> bool;
}
"#;
        let result = grammar::parse(code);
        assert!(result.is_ok(), "Failed to parse complete IDL");

        let ir_units = IncrementalInterpreter::from_source(code);
        // Expecting: 1 import, 1 const, 1 enum, 1 struct, 1 protocol = 5 units
        assert_eq!(ir_units.len(), 5);
    }

    #[test]
    fn test_protocol_no_args_ir() {
        let code = r#"
protocol Service {
    function reset() -> bool;
    function status() -> string;
}
"#;
        let result = grammar::parse(code);
        assert!(
            result.is_ok(),
            "Failed to parse protocol with no-arg functions"
        );

        let ir_units = IncrementalInterpreter::from_source(code);
        assert_eq!(ir_units.len(), 1);
        match &ir_units[0] {
            comline_core::schema::ir::frozen::unit::FrozenUnit::Protocol(unit_items::Protocol { functions, .. }) => {
                assert_eq!(functions.len(), 2);
            }
            _ => panic!("Expected Protocol"),
        }
    }

    #[test]
    fn test_protocol_no_return_ir() {
        let code = r#"
protocol EventService {
    function notify(string);
    function log(string, u32);
}
"#;
        let result = grammar::parse(code);
        assert!(
            result.is_ok(),
            "Failed to parse protocol with no-return functions"
        );

        let ir_units = IncrementalInterpreter::from_source(code);
        assert_eq!(ir_units.len(), 1);
        match &ir_units[0] {
            comline_core::schema::ir::frozen::unit::FrozenUnit::Protocol(unit_items::Protocol { functions, .. }) => {
                assert_eq!(functions.len(), 2);
            }
            _ => panic!("Expected Protocol"),
        }
    }

    #[test]
    fn test_protocol_unit_return_ir() {
        // `-> ()` freezes as `_return: Some(TypeRef::Unit)` - an empty
        // reply - where a function with no `->` freezes as `_return: None`.
        use comline_core::schema::ir::frozen::types::TypeRef;

        let code = r#"
protocol TxService {
    function commit() -> ();
    function log(string);
}
"#;
        let ir_units = IncrementalInterpreter::from_source(code);
        match &ir_units[0] {
            comline_core::schema::ir::frozen::unit::FrozenUnit::Protocol(unit_items::Protocol { functions, .. }) => {
                match &functions[0] {
                    comline_core::schema::ir::frozen::unit::FrozenUnit::Function(unit_items::Function {
                        name,
                        _return,
                        ..
                    }) => {
                        assert_eq!(name, "commit");
                        assert_eq!(_return, &Some(TypeRef::Unit));
                    }
                    _ => panic!("Expected Function"),
                }
                match &functions[1] {
                    comline_core::schema::ir::frozen::unit::FrozenUnit::Function(unit_items::Function {
                        name,
                        _return,
                        ..
                    }) => {
                        assert_eq!(name, "log");
                        assert_eq!(_return, &None);
                    }
                    _ => panic!("Expected Function"),
                }
            }
            _ => panic!("Expected Protocol"),
        }
    }

    #[test]
    fn test_struct_and_field_spans_are_populated() {
        let code = "struct User {\n    id: u64\n    name: string\n}\n";

        let ir_units = IncrementalInterpreter::from_source(code);
        assert_eq!(ir_units.len(), 1);

        match &ir_units[0] {
            comline_core::schema::ir::frozen::unit::FrozenUnit::Struct(unit_items::Struct { span, fields, .. }) => {
                // The struct's span should cover the whole declaration.
                assert_eq!(&code[span.0..span.1], "struct User {\n    id: u64\n    name: string\n}");

                assert_eq!(fields.len(), 2);
                let field_spans: Vec<(usize, usize)> = fields
                    .iter()
                    .map(|f| match f {
                        comline_core::schema::ir::frozen::unit::FrozenUnit::Field(unit_items::Field { span, .. }) => *span,
                        _ => panic!("Expected Field"),
                    })
                    .collect();

                assert_eq!(&code[field_spans[0].0..field_spans[0].1], "id: u64");
                assert_eq!(&code[field_spans[1].0..field_spans[1].1], "name: string");
                // Fields should appear in source order.
                assert!(field_spans[0].0 < field_spans[1].0);
            }
            _ => panic!("Expected Struct"),
        }
    }

    #[test]
    fn test_union_field_ir() {
        let code = r#"
struct Response {
    status: union(string u32)
}
"#;
        let result = grammar::parse(code);
        assert!(result.is_ok(), "Failed to parse union field");

        let ir_units = IncrementalInterpreter::from_source(code);
        assert_eq!(ir_units.len(), 1);

        match &ir_units[0] {
            comline_core::schema::ir::frozen::unit::FrozenUnit::Struct(unit_items::Struct { fields, .. }) => {
                assert_eq!(fields.len(), 1);
                match &fields[0] {
                    comline_core::schema::ir::frozen::unit::FrozenUnit::Field(unit_items::Field { ty, .. }) => {
                        match ty {
                            comline_core::schema::ir::frozen::types::TypeRef::Union(members) => {
                                assert_eq!(members.len(), 2);
                            }
                            other => panic!("Expected KindValue::Union, got {:?}", other),
                        }
                    }
                    _ => panic!("Expected Field"),
                }
            }
            _ => panic!("Expected Struct"),
        }
    }

    #[test]
    fn test_multiple_structs_ir() {
        let code = r#"
struct Address {
    street: string
    city: string
}

struct User {
    id: u64
    address: Address
}

struct Company {
    name: string
    employees: User[]
}
"#;
        let result = grammar::parse(code);
        assert!(result.is_ok(), "Failed to parse multiple structs");

        let ir_units = IncrementalInterpreter::from_source(code);
        assert_eq!(ir_units.len(), 3);
        match &ir_units[2] {
            comline_core::schema::ir::frozen::unit::FrozenUnit::Struct(unit_items::Struct { name, .. }) => {
                assert_eq!(name, "Company");
            }
            _ => panic!("Expected Struct"),
        }
    }

    // ===== TYPE ALIAS TESTS =====
    //
    // A `type` alias freezes to its own `FrozenUnit::TypeAlias` - exactly
    // like a struct/enum declaration freezes to its own named unit - and
    // every `Type::Named` reference to it freezes to an ordinary
    // `KindValue::Namespaced(name, _)`, exactly like a struct/enum
    // reference does. Nothing is substituted/inlined anywhere; a generator
    // needs only one new case (emit the alias declaration itself) to
    // support it, since every *use* of the alias already goes through the
    // same string-keyed type mapping any other named type does.

    fn find_alias<'a>(
        ir_units: &'a [comline_core::schema::ir::frozen::unit::FrozenUnit],
        name: &str,
    ) -> &'a comline_core::schema::ir::frozen::types::TypeRef {
        use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};
        ir_units
            .iter()
            .find_map(|u| match u {
                FrozenUnit::TypeAlias(unit_items::TypeAlias { name: n, target, .. }) if n == name => Some(target),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no TypeAlias named {name:?} in {ir_units:?}"))
    }

    fn field_kind_value(
        ir_units: &[comline_core::schema::ir::frozen::unit::FrozenUnit],
    ) -> &comline_core::schema::ir::frozen::types::TypeRef {
        use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};
        ir_units
            .iter()
            .find_map(|u| match u {
                FrozenUnit::Struct(unit_items::Struct { fields, .. }) => match &fields[0] {
                    FrozenUnit::Field(unit_items::Field { ty, .. }) => Some(ty),
                    _ => None,
                },
                _ => None,
            })
            .expect("a struct with at least one field")
    }

    #[test]
    fn test_type_alias_freezes_as_its_own_unit() {
        use comline_core::schema::ir::frozen::types::TypeRef;

        let code = "type UserId = u64\nstruct X {\n    id: UserId\n}\n";
        let ir_units = IncrementalInterpreter::from_source(code);

        assert_eq!(ir_units.len(), 2, "the alias freezes to its own unit, alongside the struct");
        assert_eq!(
            find_alias(&ir_units, "UserId"),
            &TypeRef::Primitive(comline_core::schema::ir::frozen::types::PrimitiveType::U64)
        );
        // The field keeps the alias's *name* - not resolved/inlined to
        // "u64" - exactly like a struct/enum reference would.
        assert_eq!(
            field_kind_value(&ir_units),
            &TypeRef::Named("UserId".to_string())
        );
    }

    #[test]
    fn test_type_alias_chain_keeps_each_link_by_name() {
        use comline_core::schema::ir::frozen::types::TypeRef;

        let code = "type A = B\ntype B = u32\nstruct X {\n    id: A\n}\n";
        let ir_units = IncrementalInterpreter::from_source(code);

        assert_eq!(ir_units.len(), 3);
        // `A`'s own declaration names `B` as written - not flattened
        // through to `u32`.
        assert_eq!(find_alias(&ir_units, "A"), &TypeRef::Named("B".to_string()));
        assert_eq!(find_alias(&ir_units, "B"), &TypeRef::Primitive(comline_core::schema::ir::frozen::types::PrimitiveType::U32));
        assert_eq!(field_kind_value(&ir_units), &TypeRef::Named("A".to_string()));
    }

    #[test]
    fn test_type_alias_inside_array_keeps_the_name() {
        use comline_core::schema::ir::frozen::types::TypeRef;

        let code = "type Id = u64\nstruct X {\n    ids: Id[]\n}\n";
        let ir_units = IncrementalInterpreter::from_source(code);

        assert_eq!(ir_units.len(), 2);
        assert_eq!(
            field_kind_value(&ir_units),
            &TypeRef::Array { element: Box::new(TypeRef::Named("Id".to_string())), length: None, max: None }
        );
    }

    #[test]
    fn test_type_alias_inside_union_keeps_the_name() {
        use comline_core::schema::ir::frozen::types::TypeRef;

        let code = "type Id = u64\nstruct X {\n    v: union(Id string)\n}\n";
        let ir_units = IncrementalInterpreter::from_source(code);

        assert_eq!(ir_units.len(), 2);
        match field_kind_value(&ir_units) {
            TypeRef::Union(members) => {
                assert_eq!(members[0], TypeRef::Named("Id".to_string()));
            }
            other => panic!("Expected KindValue::Union, got {:?}", other),
        }
    }

    #[test]
    fn test_type_alias_used_as_const_type_keeps_the_literal_default() {
        use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};

        let code = "type UserId = u64\nconst ROOT_ID: UserId = 0\n";
        let ir_units = IncrementalInterpreter::from_source(code);

        assert_eq!(ir_units.len(), 2);
        let constant = ir_units
            .iter()
            .find_map(|u| match u {
                FrozenUnit::Constant(unit_items::Constant { ty, .. }) => Some(ty),
                _ => None,
            })
            .expect("a Constant unit");
        // A const's own type keeps the alias name verbatim (same as a
        // field would) - literal-default capture only ever keys off a
        // *primitive* type name (see `build_kind_value`), and "UserId"
        // isn't one, so this is a `Namespaced`, not a captured `u64(0)`.
        use comline_core::schema::ir::frozen::types::TypeRef;
        assert_eq!(constant, &TypeRef::Named("UserId".to_string()));
    }

    #[test]
    fn test_type_alias_used_as_fn_arg_and_return_keeps_the_name() {
        use comline_core::schema::ir::frozen::types::TypeRef;
        use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};

        let code =
            "type UserId = u64\nprotocol Store {\n    function get(UserId) -> UserId;\n}\n";
        let ir_units = IncrementalInterpreter::from_source(code);

        assert_eq!(ir_units.len(), 2);
        let protocol = ir_units
            .iter()
            .find_map(|u| match u {
                FrozenUnit::Protocol(unit_items::Protocol { functions, .. }) => Some(functions),
                _ => None,
            })
            .expect("a Protocol unit");
        match &protocol[0] {
            FrozenUnit::Function(unit_items::Function { arguments, _return, .. }) => {
                assert_eq!(arguments[0].ty, TypeRef::Named("UserId".to_string()));
                assert_eq!(_return, &Some(TypeRef::Named("UserId".to_string())));
            }
            other => panic!("Expected Function, got {:?}", other),
        }
    }

    #[test]
    fn test_type_alias_used_as_validator_property_keeps_the_name() {
        use comline_core::schema::ir::frozen::types::TypeRef;
        use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};

        let code = "type Count = u32\nvalidator Bounded for string {\n    max: Count\n}\n";
        let ir_units = IncrementalInterpreter::from_source(code);

        assert_eq!(ir_units.len(), 2);
        let validator = ir_units
            .iter()
            .find_map(|u| match u {
                FrozenUnit::Validator(unit_items::Validator { properties, .. }) => Some(properties),
                _ => None,
            })
            .expect("a Validator unit");
        match &validator[0] {
            FrozenUnit::Field(unit_items::Field { ty, .. }) => {
                assert_eq!(ty, &TypeRef::Named("Count".to_string()));
            }
            other => panic!("Expected Field, got {:?}", other),
        }
    }

    #[test]
    fn test_type_alias_used_as_error_field_keeps_the_name() {
        use comline_core::schema::ir::frozen::types::TypeRef;
        use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};

        let code =
            "type UserId = u64\nerror NotFound {\n    message = \"gone\"\n    id: UserId\n}\n";
        let ir_units = IncrementalInterpreter::from_source(code);

        assert_eq!(ir_units.len(), 2);
        let error = ir_units
            .iter()
            .find_map(|u| match u {
                FrozenUnit::Error(unit_items::Error { fields, .. }) => Some(fields),
                _ => None,
            })
            .expect("an Error unit");
        match &error[0] {
            FrozenUnit::Field(unit_items::Field { ty, .. }) => {
                assert_eq!(ty, &TypeRef::Named("UserId".to_string()));
            }
            other => panic!("Expected Field, got {:?}", other),
        }
    }
}
