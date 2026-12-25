//! How an annotation is written: `@key = value` or `@key(name = value, ...)`,
//! never both, and once. The keyed form is the same as `= { name = value, ... }`,
//! so an annotation that writes both says two things and nothing a reader could
//! trust. One written twice does too: only one of its values would count.
//!
//! Checked on the parsed schema, where it's still known which was written.

use crate::diagnostics::{Diagnostic, DiagnosticCode};
use crate::schema::idl::annotations;
use crate::schema::idl::grammar::{Annotation, Declaration};

const BOTH_FORMS: DiagnosticCode = DiagnosticCode::error("annotations::both-forms");
const WRITTEN_TWICE: DiagnosticCode = DiagnosticCode::error("annotations::written-twice");

/// Whether `@key` has one value, so it is written once. `@validators` may be
/// repeated: every list applies. So may an annotation core doesn't know, whose
/// reader says what that means.
fn has_one_value(key: &str) -> bool {
    key != "validators" && annotations::lookup(key).is_some()
}

/// Every annotation of `declarations` (declarations, fields, functions and
/// their arguments) that writes both `= value` and `(...)`, or is written twice.
pub fn check_annotation_forms(
    declarations: &[rust_sitter::Spanned<Declaration>],
) -> Result<(), Vec<Diagnostic>> {
    let mut errors = Vec::new();
    let mut check = |annotations: Vec<&Annotation>, span: (usize, usize)| {
        for (at, annotation) in annotations.iter().enumerate() {
            let key = annotation.key();
            // Said of the second, so once however often it is written.
            if has_one_value(&key) && annotations[..at].iter().filter(|a| a.key() == key).count() == 1 {
                errors.push(
                    Diagnostic::new(WRITTEN_TWICE, format!("`@{key}` is written twice"))
                        .with_help(format!("keep one `@{key}`: it has one value"))
                        .with_span(span),
                );
            }
        }
        for annotation in annotations.into_iter().filter(|a| a.both_forms()) {
            let key = annotation.key();
            errors.push(
                Diagnostic::new(
                    BOTH_FORMS,
                    format!("`@{key}` is written with both `= value` and `(name = value, ...)`"),
                )
                .with_help(format!(
                    "write `@{key} = {{ name = value }}` or `@{key}(name = value)`, not both"
                ))
                .with_span(span),
            );
        }
    };
    for declaration in declarations {
        let span = declaration.span;
        match &declaration.value {
            Declaration::Struct(s) => {
                check(s.annotations(), span);
                for field in s.fields() {
                    check(field.value.annotations(), field.span);
                }
            }
            Declaration::Error(e) => {
                check(e.annotations(), span);
                for field in e.fields() {
                    check(field.value.annotations(), field.span);
                }
            }
            Declaration::TypeAlias(t) => check(t.annotations(), span),
            Declaration::Protocol(p) => {
                check(p.annotations(), span);
                for function in p.functions() {
                    check(function.value.annotations(), function.span);
                    if let Some(list) = function.value.args() {
                        check(list.first().annotations(), function.span);
                        for comma in list.rest() {
                            check(comma.arg_type().annotations(), function.span);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::idl::grammar;

    /// The code and message of each error in `source`.
    fn errors(source: &str) -> Vec<String> {
        let declarations = grammar::parse(source).unwrap_or_else(|e| panic!("{source}: {e:?}")).0;
        let errors = check_annotation_forms(&declarations).err().unwrap_or_default();
        errors.iter().map(|e| format!("{}: {}", e.code.id, e.message)).collect()
    }

    #[test]
    fn an_annotation_with_one_value_is_written_once_wherever_it_is() {
        for (key, source) in [
            ("deprecated", "@deprecated\n@deprecated = \"why\"\nstruct S {\n    id: u64\n}\n"),
            ("settings", "struct S {\n    @settings = A\n    @settings = B\n    id: u64\n}\n"),
            ("deprecated", "@deprecated\n@deprecated\nerror E {\n    message = \"e\"\n    id: u64\n}\n"),
            ("settings", "error E {\n    message = \"e\"\n    @settings = A\n    @settings = B\n    id: u64\n}\n"),
            ("max_depth", "@max_depth = 4\n@max_depth = 9\ntype T = u64\n"),
            ("envelope", "@envelope = \"jsonrpc\"\n@id = 1\n@envelope(name = \"jsonrpc\")\nprotocol P {\n    function f();\n}\n"),
            ("timeout_ms", "protocol P {\n    @timeout_ms = 1\n    @timeout_ms = 2\n    @timeout_ms = 3\n    function f();\n}\n"),
            ("unverified", "protocol P {\n    function f(a: u64, @unverified = \"a\" @unverified = \"b\" b: string);\n}\n"),
        ] {
            assert_eq!(errors(source), [format!("annotations::written-twice: `@{key}` is written twice")], "{source}");
        }
    }

    #[test]
    fn validators_and_an_unknown_annotation_may_be_repeated() {
        let fields = "    @validators = [A]\n    @validators = [B]\n    @label = one\n    @label = two\n    id: u64\n";
        assert!(errors(&format!("struct S {{\n{fields}}}\n")).is_empty());
        // Each on its own declaration is written once.
        assert!(errors("@id = 1\nprotocol P {\n    @id = 1\n    function f();\n    @id = 2\n    function g();\n}\n").is_empty());
    }
}
