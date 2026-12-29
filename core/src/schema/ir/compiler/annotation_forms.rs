//! Which annotations there are, where each goes, and how one is written.
//!
//! A key core doesn't know is refused, and so is one written where it doesn't
//! go: either would do nothing, whoever wrote it expects something of it, and
//! nobody would be told (core#171).
//!
//! It is written `@key = value` or `@key(name = value, ...)`, never both, and
//! once. The keyed form is the same as `= { name = value, ... }`,
//! so an annotation that writes both says two things and nothing a reader could
//! trust. One written twice does too: only one of its values would count.
//!
//! Checked on the parsed schema, where it's still known which was written.

use crate::diagnostics::{Diagnostic, DiagnosticCode};
use crate::schema::idl::annotations::{self, AnnotationInfo, AnnotationScope, LeadingKind, KNOWN_ANNOTATIONS};
use crate::schema::idl::grammar::{Annotation, Declaration};
use crate::utils::text::{closest, levenshtein_distance};

const BOTH_FORMS: DiagnosticCode = DiagnosticCode::error("annotations::both-forms");
const WRITTEN_TWICE: DiagnosticCode = DiagnosticCode::error("annotations::written-twice");

const UNKNOWN: DiagnosticCode = DiagnosticCode::error("annotations::unknown");
const MISPLACED: DiagnosticCode = DiagnosticCode::error("annotations::misplaced");

/// What an annotation is written on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Struct,
    Error,
    Protocol,
    TypeAlias,
    Field,
    Function,
    Argument,
}

impl Place {
    const ALL: [Place; 7] = [
        Place::Struct,
        Place::Error,
        Place::Protocol,
        Place::TypeAlias,
        Place::Field,
        Place::Function,
        Place::Argument,
    ];

    fn describe(self) -> &'static str {
        match self {
            Place::Struct => "a struct",
            Place::Error => "an error",
            Place::Protocol => "a protocol",
            Place::TypeAlias => "a `type` alias",
            Place::Field => "a field",
            Place::Function => "a function",
            Place::Argument => "an argument",
        }
    }

    /// Whether `info`'s annotation goes here.
    fn takes(self, info: &AnnotationInfo) -> bool {
        let scope = match self {
            Place::Struct => return info.leading.contains(&LeadingKind::Struct),
            Place::Error => return info.leading.contains(&LeadingKind::Error),
            Place::Protocol => return info.leading.contains(&LeadingKind::Protocol),
            Place::TypeAlias => AnnotationScope::TypeAlias,
            Place::Field => AnnotationScope::Field,
            Place::Function => AnnotationScope::Function,
            Place::Argument => AnnotationScope::Argument,
        };
        info.scopes.iter().any(|&s| s == scope || s == AnnotationScope::Universal)
    }
}

/// `items` as prose: "a, b or c".
fn one_of(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// `@key` on `place`, if core doesn't know it or it doesn't go there.
fn check_key(key: &str, place: Place) -> Option<Diagnostic> {
    let here = || KNOWN_ANNOTATIONS.iter().filter(move |a| place.takes(a)).map(|a| a.key);
    let Some(info) = annotations::lookup(key) else {
        // Nearer than `closest` asks: `@connection` is no guess at
        // `@confidential`. One that goes here is the better guess.
        let near = |guess: &String| levenshtein_distance(key, guess) <= (key.chars().count() / 3).max(1);
        let guess = closest(key, here())
            .filter(near)
            .or_else(|| closest(key, KNOWN_ANNOTATIONS.iter().map(|a| a.key)).filter(near));
        let help = match guess {
            Some(guess) => format!("did you mean `@{guess}`?"),
            None => {
                let known: Vec<String> = here().map(|k| format!("`@{k}`")).collect();
                format!("{} takes {}", place.describe(), one_of(&known))
            }
        };
        return Some(Diagnostic::new(UNKNOWN, format!("there is no annotation `@{key}`")).with_help(help));
    };
    // Validation says where these two go, with what to do instead. It lets
    // `@validators` on an argument through, which is to run there (core#379).
    let said_elsewhere = matches!(key, "validators" | "unverified");
    if place.takes(info) || said_elsewhere {
        return None;
    }
    let places: Vec<String> =
        Place::ALL.iter().filter(|p| p.takes(info)).map(|p| p.describe().to_string()).collect();
    Some(
        Diagnostic::new(MISPLACED, format!("`@{key}` doesn't go on {}", place.describe()))
            .with_help(format!("it goes on {}", one_of(&places))),
    )
}

/// Whether `@key` has one value, so it is written once. `@validators` may be
/// repeated: every list applies. A key core doesn't know is refused as that.
fn has_one_value(key: &str) -> bool {
    key != "validators" && annotations::lookup(key).is_some()
}

/// Every annotation of `declarations` (declarations, fields, functions and
/// their arguments) that core doesn't know, that doesn't go where it is, that
/// writes both `= value` and `(...)`, or that is written twice.
pub fn check_annotation_forms(
    declarations: &[rust_sitter::Spanned<Declaration>],
) -> Result<(), Vec<Diagnostic>> {
    let mut errors = Vec::new();
    let mut check = |annotations: Vec<&Annotation>, place: Place, span: (usize, usize)| {
        for (at, annotation) in annotations.iter().enumerate() {
            let key = annotation.key();
            if !annotations[..at].iter().any(|a| a.key() == key) {
                errors.extend(check_key(&key, place).map(|error| error.with_span(span)));
            }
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
                check(s.annotations(), Place::Struct, span);
                for field in s.fields() {
                    check(field.value.annotations(), Place::Field, field.span);
                }
            }
            Declaration::Error(e) => {
                check(e.annotations(), Place::Error, span);
                for field in e.fields() {
                    check(field.value.annotations(), Place::Field, field.span);
                }
            }
            Declaration::TypeAlias(t) => check(t.annotations(), Place::TypeAlias, span),
            Declaration::Protocol(p) => {
                check(p.annotations(), Place::Protocol, span);
                for function in p.functions() {
                    check(function.value.annotations(), Place::Function, function.span);
                    if let Some(list) = function.value.args() {
                        check(list.first().annotations(), Place::Argument, function.span);
                        for comma in list.rest() {
                            check(comma.arg_type().annotations(), Place::Argument, function.span);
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
    fn validators_may_be_repeated() {
        let fields = "    @validators = [A]\n    @validators = [B]\n    id: u64\n";
        assert!(errors(&format!("struct S {{\n{fields}}}\n")).is_empty());
        // Each on its own declaration is written once.
        assert!(errors("@id = 1\nprotocol P {\n    @id = 1\n    function f();\n    @id = 2\n    function g();\n}\n").is_empty());
    }

    /// `annotation` written on each place there is, one source each.
    fn everywhere(annotation: &str) -> [(Place, String); 7] {
        [
            (Place::Struct, format!("{annotation}\nstruct S {{\n    id: u64\n}}\n")),
            (Place::Error, format!("{annotation}\nerror E {{\n    message = \"e\"\n    id: u64\n}}\n")),
            (Place::Protocol, format!("{annotation}\nprotocol P {{\n    function f();\n}}\n")),
            (Place::TypeAlias, format!("{annotation}\ntype T = u64\n")),
            (Place::Field, format!("struct S {{\n    {annotation}\n    id: u64\n}}\n")),
            (Place::Function, format!("protocol P {{\n    {annotation}\n    function f();\n}}\n")),
            (Place::Argument, format!("protocol P {{\n    function f(a: u64, {annotation} b: u64);\n}}\n")),
        ]
    }

    fn found(source: &str) -> Vec<Diagnostic> {
        let declarations = grammar::parse(source).unwrap_or_else(|e| panic!("{source}: {e:?}")).0;
        check_annotation_forms(&declarations).err().unwrap_or_default()
    }

    #[test]
    fn an_unknown_annotation_is_refused_wherever_it_is() {
        for (place, source) in everywhere("@whatever = 42") {
            assert_eq!(errors(&source), ["annotations::unknown: there is no annotation `@whatever`"], "{place:?}");
        }
        // An error's own fields are fields too, and one written twice is said once.
        for source in [
            "error E {\n    message = \"e\"\n    @whatever\n    id: u64\n}\n",
            "@whatever = 1\n@whatever = 2\nstruct S {\n    id: u64\n}\n",
        ] {
            assert_eq!(errors(source), ["annotations::unknown: there is no annotation `@whatever`"], "{source}");
        }
    }

    #[test]
    fn an_unknown_annotation_suggests_what_was_likely_meant() {
        let help = |key: &str, place: Place| check_key(key, place).unwrap().help.unwrap();
        assert_eq!(help("timout_ms", Place::Function), "did you mean `@timeout_ms`?");
        assert_eq!(help("ids", Place::Protocol), "did you mean `@id`?");
        // Even where it doesn't go: that is said once the name is right.
        assert_eq!(help("timout_ms", Place::Struct), "did you mean `@timeout_ms`?");
        // Nothing near is no guess, and `@connection` isn't near this.
        assert_eq!(
            help("confidential", Place::Struct),
            "a struct takes `@max_depth`, `@unverified`, `@settings` or `@deprecated`"
        );
        assert!(help("confidential", Place::Protocol).starts_with("a protocol takes `@id`, "));
    }

    #[test]
    fn each_annotation_goes_where_the_guide_says() {
        use Place::*;
        for (annotation, places) in [
            ("@max_depth = 4", &[Struct, TypeAlias][..]),
            ("@id = 1", &[Protocol, Function]),
            ("@timeout_ms = 1", &[Function]),
            ("@idempotent", &[Function]),
            ("@envelope = \"jsonrpc\"", &[Protocol]),
            ("@handshake = \"none\"", &[Protocol]),
            ("@provider = Client", &[Protocol]),
            ("@consumer = Client", &[Protocol]),
            ("@connection = admin", &[Protocol]),
            ("@deprecated", &[Struct, Error, Protocol, TypeAlias, Field, Function]),
            ("@settings = Strict", &Place::ALL),
            // Validation says where these two go.
            ("@validators = [A]", &Place::ALL),
            ("@unverified = \"why\"", &Place::ALL),
        ] {
            for (place, source) in everywhere(annotation) {
                let codes: Vec<&str> = found(&source).iter().map(|e| e.code.id).collect();
                let expected: &[&str] = if places.contains(&place) { &[] } else { &["annotations::misplaced"] };
                assert_eq!(codes, expected, "{annotation} on {place:?}");
            }
        }
    }

    #[test]
    fn a_misplaced_annotation_says_where_it_goes() {
        let [error] = &found("@timeout_ms = 5\nstruct S {\n    id: u64\n}\n")[..] else { panic!() };
        assert_eq!(error.message, "`@timeout_ms` doesn't go on a struct");
        assert_eq!(error.help.as_deref(), Some("it goes on a function"));
        assert!(error.span.is_some());
        let [error] = &found("struct S {\n    @id = 5\n    id: u64\n}\n")[..] else { panic!() };
        assert_eq!(error.help.as_deref(), Some("it goes on a protocol or a function"));
    }
}
