// Comprehensive test suite for rust-sitter IDL parser
// Covers edge cases, error handling, and all grammar features

#[cfg(test)]
mod parser_tests {
    use comline_core::schema::idl::grammar;

    // ===== STRUCT TESTS =====

    #[test]
    fn test_simple_struct() {
        let code = "struct User { name: string }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_struct_multiple_fields() {
        let code = r#"
struct Person {
    name: string
    age: u8
    email: string
    active: bool
}
"#;
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_struct_all_primitive_types() {
        let code = r#"
struct AllTypes {
    s8_field: s8
    s16_field: s16
    s32_field: s32
    s64_field: s64
    u8_field: u8
    u16_field: u16
    u32_field: u32
    u64_field: u64
    f32_field: f32
    f64_field: f64
    bool_field: bool
    str_field: string
    string_field: string
}
"#;
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_struct_with_custom_type() {
        let code = "struct Container { data: CustomType }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_empty_struct() {
        let code = "struct Empty { }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_field_with_default_value() {
        let code = "struct Foo { count: u32 = 0 }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_optional_field_with_default_value() {
        let code = r#"struct Foo { optional name: string = "bee" }"#;
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_field_default_with_custom_type() {
        // A default value referencing an identifier (e.g. an enum
        // variant or another constant) should still parse even though
        // its value gets dropped downstream, same as `const` already
        // does for non-literal values.
        let code = "struct Foo { status: Status = Active }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_struct_mixed_default_and_plain_fields() {
        let code = "struct Foo {\n    a: u32 = 1\n    b: string\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_struct_with_annotation() {
        let code = "@indexed=true\nstruct Foo { id: u64 }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_struct_with_multiple_annotations() {
        let code = "@indexed=true\n@versioned=1\nstruct Foo { id: u64 }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_bare_annotation_marker_has_no_value() {
        // `@key` with no `=value` at all — a presence-only marker, e.g.
        // `@idempotent` on a protocol function.
        let code = "protocol P {\n    @idempotent\n    function f();\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_bare_annotation_marker_composes_with_a_valued_one() {
        let code = "protocol P {\n    @idempotent\n    @timeout_ms = 100\n    function f();\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_field_with_annotation() {
        let code = "struct Foo {\n    @deprecated=true\n    old: string\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_field_annotation_composes_with_optional_and_default() {
        let code = r#"struct Foo {
    @deprecated=true
    optional old: string = "x"
}"#;
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_annotated_struct_and_annotated_protocol_together() {
        // Regression check: Struct/Field annotations share a grammar rule
        // with Protocol/Function's pre-existing ones (to avoid a
        // tree-sitter parse-table conflict between structurally identical
        // repeats) - confirm adjacent declarations of different kinds,
        // each with their own annotations, still resolve independently.
        let code = "@provider=Server\nprotocol P { function f() -> u64; }\n@indexed=true\nstruct Foo { id: u64 }";
        assert!(grammar::parse(code).is_ok());
    }

    // ===== DOCSTRING TESTS =====

    #[test]
    fn test_docstring_on_struct() {
        let code = "/// A user.\nstruct User { id: u64 }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_docstring_on_field() {
        let code = "struct Foo {\n    /// The id.\n    id: u64\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_docstring_on_enum() {
        let code = "/// Status values.\nenum Status { Active }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_docstring_on_protocol() {
        let code = "/// A service.\nprotocol P { function f() -> u64; }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_docstring_on_function() {
        let code = "protocol P {\n    /// Get something.\n    function f() -> u64;\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn a_docstring_reads_the_same_with_crlf_line_endings() {
        let docstring = |code: &str| match &grammar::parse(code).unwrap().0[0].value {
            grammar::Declaration::Struct(s) => s.docstring(),
            other => panic!("not a struct: {other:?}"),
        };
        let code = "/// A user.\n/// Second line.  \nstruct User { id: u64 }\n";
        assert_eq!(docstring(code).as_deref(), Some("A user.\nSecond line.  "));
        assert_eq!(docstring(&code.replace('\n', "\r\n")), docstring(code));
    }

    #[test]
    fn test_docstring_on_const() {
        let code = "/// The max.\nconst MAX: u32 = 10";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_multi_line_docstring() {
        let code = "/// Line one.\n/// @foo: line two.\nstruct Foo { id: u64 }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_docstring_composes_with_annotation() {
        let code = "/// Docs.\n@indexed=true\nstruct Foo { id: u64 }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_docstring_composes_with_annotation_on_field() {
        let code = "struct Foo {\n    /// Docs.\n    @deprecated=true\n    id: u64\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_misplaced_docstring_is_a_parse_error() {
        // Deliberate: unlike a plain `//` comment, a `///` docstring is a
        // real grammar rule, not a discarded `extra` - it only parses
        // immediately before something that can carry one. A `///` line
        // with nothing valid following it (here: end of input) is a parse
        // error, not a silently-dropped comment.
        let code = "struct Foo { id: u64 }\n/// orphaned";
        assert!(grammar::parse(code).is_err());
    }

    #[test]
    fn test_misplaced_docstring_before_use_is_a_parse_error() {
        // `use` doesn't have a docstring slot (out of scope - it's not one
        // of the six declaration kinds FrozenUnit has a docstring field
        // for), so a `///` line before it is also a parse error.
        let code = "/// orphaned\nuse types";
        assert!(grammar::parse(code).is_err());
    }

    #[test]
    fn test_plain_comments_still_work_after_docstring_support() {
        // Regression guard for the Comment pattern restriction: every
        // pre-existing `//` comment shape must still parse exactly as
        // before - a comment with a space after `//`, no space, a bare
        // `//` alone, and one trailing after code on the same line.
        assert!(grammar::parse("// just a comment\nstruct Foo { id: u64 }").is_ok());
        assert!(grammar::parse("//nospace\nstruct Foo { id: u64 }").is_ok());
        assert!(grammar::parse("//\nstruct Foo { id: u64 }").is_ok());
        assert!(grammar::parse("struct Foo { id: u64 // trailing\n}").is_ok());
    }

    #[test]
    fn test_block_comment_on_one_line_is_discarded() {
        assert!(grammar::parse("/* a note */ struct Foo { id: u64 }").is_ok());
    }

    #[test]
    fn test_block_comment_spans_multiple_lines() {
        let code = "/*\nerror Test {\n    message = \"\"\n}\n*/\nstruct Foo { id: u64 }";
        let doc = grammar::parse(code).expect("a multi-line block comment must parse");
        // The commented-out `error Test` must not surface as a real
        // declaration - only `Foo` should exist.
        assert_eq!(doc.0.len(), 1);
    }

    #[test]
    fn test_block_comment_can_sit_between_struct_fields() {
        let code = "struct Foo {\n    id: u64\n    /* skip this one for now */\n    name: string\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_block_comment_without_a_closing_delimiter_is_a_parse_error() {
        assert!(grammar::parse("/* never closed\nstruct Foo { id: u64 }").is_err());
    }

    #[test]
    fn test_empty_block_comment_is_discarded() {
        assert!(grammar::parse("/**/ struct Foo { id: u64 }").is_ok());
    }

    #[test]
    fn test_block_comment_containing_stray_asterisks_still_closes() {
        assert!(grammar::parse("/* a * b * c */ struct Foo { id: u64 }").is_ok());
    }

    // ===== ERROR TESTS =====

    #[test]
    fn test_minimal_error() {
        let code = "error NotFoundError {\n    message = \"not found\"\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_error_with_fields() {
        let code = r#"error NotFoundError {
    message = f"{self.id} was not found"
    id: u64
}"#;
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_error_field_composes_with_annotation_optional_and_default() {
        // Error fields reuse Field as-is - everything that already works
        // on struct fields (annotations, optional, defaults) should just
        // work here too.
        let code = r#"error NotFoundError {
    message = "nope"
    @deprecated=true
    optional id: u64 = 0
}"#;
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_docstring_on_error() {
        let code = "/// Thrown when not found.\nerror NotFoundError {\n    message = \"nope\"\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_error_missing_message_is_a_parse_error() {
        // message = ... is mandatory - every real example has one.
        let code = "error Bad {\n    id: u64\n}";
        assert!(grammar::parse(code).is_err());
    }

    #[test]
    fn test_function_with_throws() {
        let code = "protocol P {\n    function get(u64) -> string ! NotFoundError;\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_function_with_several_throws() {
        let code = "protocol P {\n    function get(u64) -> string ! NotFound, Denied;\n}";
        assert!(grammar::parse(code).is_ok());

        let three = "protocol P {\n    function get(u64) -> string ! A, B, C;\n}";
        assert!(grammar::parse(three).is_ok());
    }

    #[test]
    fn test_throws_clause_needs_at_least_one_name() {
        // A bare `!` names nothing - `first` is not optional.
        let code = "protocol P {\n    function get(u64) -> string !;\n}";
        assert!(grammar::parse(code).is_err());
    }

    #[test]
    fn test_throws_clause_rejects_a_trailing_comma() {
        let code = "protocol P {\n    function get(u64) -> string ! A,;\n}";
        assert!(grammar::parse(code).is_err());
    }

    #[test]
    fn test_function_without_throws_still_parses() {
        // Regression: throws is optional, a plain function is unaffected.
        let code = "protocol P {\n    function get(u64) -> string;\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_interpolated_message_single_segment_path() {
        let code = "error E {\n    message = \"{self} bad\"\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_interpolated_message_multi_segment_path() {
        let code = "error E {\n    message = f\"{self.field.nested} bad\"\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_interpolated_message_escaped_braces() {
        let code = "error E {\n    message = f\"code: {{404}}\"\n}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_interpolated_message_unescaped_non_path_brace_is_a_parse_error() {
        // In an f-string escaping is required, not accidentally optional -
        // "404" isn't a valid placeholder path (identifiers can't start
        // with a digit), and a single brace is always a placeholder attempt.
        let code = "error E {\n    message = f\"code: {404}\"\n}";
        assert!(grammar::parse(code).is_err());
    }

    #[test]
    fn a_plain_message_takes_any_brace_as_text() {
        // Only an f-string interpolates; a plain string's braces are text.
        for message in ["\"code: {404}\"", "\"{value.name} is empty\"", "\"{\""] {
            let code = format!("error E {{\n    message = {message}\n}}");
            assert!(grammar::parse(&code).is_ok(), "{code}");
        }
    }

    #[test]
    fn test_message_field_name_regression() {
        // `message` becomes a keyword only inside `error { }` blocks - a
        // struct field literally named `message` (the exact shape used by
        // the live examples/imports package) must keep parsing fine.
        assert!(grammar::parse("struct Foo { message: string }").is_ok());
        assert!(grammar::parse("struct NotEdibleError {\n    message: string\n}").is_ok());
    }

    #[test]
    fn test_message_as_function_argument_name_regression() {
        let code = "protocol P {\n    function f(message: string) -> bool;\n}";
        assert!(grammar::parse(code).is_ok());
    }

    // ===== ENUM TESTS =====

    #[test]
    fn test_simple_enum() {
        let code = "enum Status { Active }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_enum_multiple_variants() {
        let code = r#"
enum Color {
    Red
    Green
    Blue
}
"#;
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_enum_many_variants() {
        let code = r#"
enum DayOfWeek {
    Monday
    Tuesday
    Wednesday
    Thursday
    Friday
    Saturday
    Sunday
}
"#;
        assert!(grammar::parse(code).is_ok());
    }

    // ===== PROTOCOL TESTS =====

    #[test]
    fn test_simple_protocol() {
        let code = "protocol API { function get() -> string; }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_protocol_no_return() {
        let code = "protocol API { function notify(string); }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_protocol_unit_return() {
        // `-> ()` is an explicit empty reply, distinct from no `->` at all.
        let code = "protocol API { function commit() -> (); }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_protocol_multiple_args() {
        let code = "protocol API { function process(string, u32, bool) -> s64; }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_protocol_named_args() {
        let code = "protocol API { function process(name: string, age: u32) -> bool; }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_protocol_mixed_named_and_bare_args() {
        let code = "protocol API { function process(string, count: u32, bool) -> i64; }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_protocol_named_arg_with_custom_type() {
        // A named argument's type can itself be a custom (non-primitive)
        // type, which shares its lexical shape with a bare-type argument -
        // this specifically exercises that the two don't get confused.
        let code = "protocol API { function process(user: User) -> bool; }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_protocol_multiple_functions() {
        let code = r#"
protocol UserService {
    function create(string) -> u64;
    function read(u64) -> string;
    function update(u64, string) -> bool;
    function delete(u64) -> bool;
}
"#;
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_empty_protocol() {
        let code = "protocol Empty { }";
        assert!(grammar::parse(code).is_ok());
    }

    // ===== CONST TESTS =====

    #[test]
    fn test_const_integer() {
        let code = "const MAX: u32 = 100";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_const_string() {
        let code = r#"const NAME: string = "hello""#;
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_const_identifier_value() {
        let code = "const DEFAULT: string = OTHER_CONST";
        assert!(grammar::parse(code).is_ok());
    }

    // ===== TYPE ALIAS TESTS =====

    #[test]
    fn test_type_alias_primitive() {
        let code = "type UserId = u64";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_type_alias_array() {
        let code = "type Ids = u64[]";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_type_alias_union() {
        let code = "type Mixed = union(u32 string)";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_type_alias_named_target_forward_reference() {
        // The target may name a struct declared later in the file - parsing
        // doesn't resolve names, only the later IR/validation stage does.
        let code = "type UserAlias = User\nstruct User {\n    id: u64\n}\n";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_type_alias_docstring() {
        let code = "/// A user's unique id.\ntype UserId = u64";
        let document = grammar::parse(code).expect("should parse");
        match &document.0[0].value {
            grammar::Declaration::TypeAlias(alias) => {
                assert_eq!(alias.docstring(), Some("A user's unique id.".to_string()));
            }
            other => panic!("Expected TypeAlias, got {:?}", other),
        }
    }

    // ===== IMPORT TESTS =====

    #[test]
    fn test_simple_use() {
        let code = "use std";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_use_complex_name() {
        let code = "use my_module_123";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_import_is_no_declaration_and_the_fix_writes_use() {
        use comline_core::schema::idl::parse::parse_schema;

        for (source, fixed) in [
            ("import std\n", "use std\n"),
            (
                "struct A {\n    a: u8\n}\nimport package::types::User\n",
                "struct A {\n    a: u8\n}\nuse package::types::User\n",
            ),
        ] {
            let errors = parse_schema(source).map(|_| ()).expect_err("`import` is not a declaration");
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(errors[0].code.id, "parse::unexpected-token");
            assert_eq!(errors[0].message, "`import` is not a declaration");
            let (start, end) = errors[0].span.expect("points at the word");
            assert_eq!(&source[start..end], "import");
            let written = errors[0].fix.as_ref().expect("a fix").apply(source);
            assert_eq!(written, fixed);
            assert!(parse_schema(&written).is_ok());
        }
        // A name is still free to use the word, or to start with it.
        assert!(parse_schema("struct A {\n    import: u8\n}\n").is_ok());
        let errors = parse_schema("imports std\n").map(|_| ()).expect_err("no such declaration");
        assert!(errors[0].fix.is_none(), "{errors:?}");
    }

    // ===== WHITESPACE TESTS =====

    #[test]
    fn test_extra_whitespace() {
        let code = "   struct   User   {   name  :  string   }   ";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_tabs() {
        let code = "struct\tUser\t{\tname:\tstr\t}";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_multiple_newlines() {
        let code = "\n\n\nstruct User {\n\n\nname: string\n\n\n}\n\n\n";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_mixed_whitespace() {
        let code = "\t  \n  struct User {\n\t  name: string\n  \t}\n  ";
        assert!(grammar::parse(code).is_ok());
    }

    // ===== COMMENT TESTS =====

    #[test]
    fn test_comment_before_struct() {
        let code = r#"
// This is a comment
struct User { name: string }
"#;
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_comment_after_field() {
        let code = r#"
struct User {
    name: string  // user's name
}
"#;
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_multiple_comments() {
        let code = r#"
// Comment 1
// Comment 2
struct User { // inline comment
    name: string // field comment
} // end comment
"#;
        assert!(grammar::parse(code).is_ok());
    }

    // ===== IDENTIFIER TESTS =====

    #[test]
    fn test_identifier_with_numbers() {
        let code = "struct User123 { field456: string }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_identifier_with_underscores() {
        let code = "struct My_User_Type { my_field_name: string }";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_identifier_starts_with_underscore() {
        let code = "struct _Private { _field: string }";
        assert!(grammar::parse(code).is_ok());
    }

    // ===== NEGATIVE TESTS (should fail) =====

    #[test]
    fn test_invalid_empty_input() {
        let code = "";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_invalid_just_whitespace() {
        let code = "   \n\t  \n  ";
        assert!(grammar::parse(code).is_ok());
    }

    #[test]
    fn test_invalid_incomplete_struct() {
        let code = "struct User {";
        assert!(grammar::parse(code).is_err());
    }

    #[test]
    fn test_invalid_missing_field_type() {
        let code = "struct User { name }";
        assert!(grammar::parse(code).is_err());
    }

    #[test]
    fn test_invalid_identifier_starts_with_number() {
        let code = "struct 123User { field: string }";
        assert!(grammar::parse(code).is_err());
    }
}
