//! Parsing a `config.idp` safely, as `schema::idl::parse` does a schema: the
//! checks that have to run before the syntax tree is turned into Rust types.
//!
//! [`grammar::parse`] builds the tree without recursing, then extracts the
//! typed [`Congregation`] from it, which recurses once per level, so a value
//! nested deep enough overflows the stack and aborts the process (about 300
//! dictionaries on a 1 MiB stack, one of several thousand on 8 MiB).
//! [`parse_config`] measures first, without recursing, and refuses with a
//! diagnostic a dictionary nested more than [`MAX_VALUE_DEPTH`] deep (which
//! the store could not read back either, core#268), and a tree deeper than
//! [`MAX_SYNTAX_DEPTH`].

use rust_sitter::tree_sitter::{Node, Parser};

use super::grammar::{self, Congregation};
use crate::config_value::MAX_VALUE_DEPTH;
use crate::diagnostics::{self, Diagnostic};
use crate::schema::idl::parse::{deeper_than, find};

/// The deepest a config's syntax tree may be. A dictionary adds five levels
/// (the dictionary, its assignments, one assignment, its value, and the
/// value's variant) and a list four, so it is room for a value
/// [`MAX_VALUE_DEPTH`] dictionaries deep with some lists in it and the key and
/// the assignment around it. It is also where extraction stays well within
/// a 1 MiB stack.
pub const MAX_SYNTAX_DEPTH: usize = 5 * MAX_VALUE_DEPTH + 80;

/// Parse `source` as a `config.idp`, or say what's wrong with it: a
/// dictionary nested deeper than [`MAX_VALUE_DEPTH`], a tree deeper than
/// [`MAX_SYNTAX_DEPTH`], or a syntax error. Never panics or overflows the
/// stack, whatever `source` holds.
pub fn parse_config(source: &str) -> Result<Congregation, Vec<Diagnostic>> {
    let mut parser = Parser::new();
    parser
        .set_language(&grammar::language())
        .expect("the config grammar's language loads");
    let tree = parser
        .parse(source, None)
        .expect("a parser with a language and no timeout always returns a tree");
    let root = tree.root_node();

    if let Some(node) = dictionaries_deeper_than(root, MAX_VALUE_DEPTH) {
        return Err(vec![diagnostics::value_too_deep(
            "dictionary",
            (node.start_byte(), node.end_byte()),
            MAX_VALUE_DEPTH,
        )]);
    }
    if let Some(node) = deeper_than(root, MAX_SYNTAX_DEPTH) {
        return Err(vec![diagnostics::config_nesting_too_deep(
            (node.start_byte(), node.end_byte()),
            MAX_SYNTAX_DEPTH,
        )]);
    }

    if root.has_error() {
        let mut errors = vec![];
        rust_sitter::errors::collect_parsing_errors(&root, source.as_bytes(), &mut errors);
        let diagnostic = diagnostics::find_unclosed_bracket(source)
            .unwrap_or_else(|| diagnostics::from_parse_errors(&errors));
        return Err(vec![diagnostic]);
    }

    // What `grammar::parse` does once the tree is known to be safe.
    Ok(<Congregation as rust_sitter::Extract<_>>::extract(
        Some(root),
        source.as_bytes(),
        0,
        None,
    ))
}

/// The first dictionary with more than `limit` of them around it (itself
/// included), found without recursing.
fn dictionaries_deeper_than(root: Node<'_>, limit: usize) -> Option<Node<'_>> {
    let mut depth = 0usize;
    find(root, |node, entering| {
        if node.kind() != "Dictionary" {
            return false;
        }
        if entering {
            depth += 1;
            depth > limit
        } else {
            depth -= 1;
            false
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dictionaries(levels: usize) -> String {
        let mut value = "1".to_string();
        for _ in 0..levels {
            value = format!("{{ a = {value} }}");
        }
        format!("congregation p\nspecification_version = 1\nsettings = {value}\n")
    }

    #[test]
    fn a_value_within_the_limit_parses() {
        let congregation = parse_config(&dictionaries(MAX_VALUE_DEPTH)).expect("parses");
        assert_eq!(congregation.assignments.len(), 2);
    }

    #[test]
    fn a_dictionary_past_the_limit_is_a_diagnostic_not_a_stack_overflow() {
        // 10,000 levels overflowed an 8 MiB stack before this check.
        for levels in [MAX_VALUE_DEPTH + 1, 300, 10_000] {
            let errors = parse_config(&dictionaries(levels))
                .map(|_| ())
                .expect_err("too deep");
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].code.id, "parse::value-too-deep");
            assert!(errors[0].span.is_some());
        }
    }

    #[test]
    fn lists_are_held_to_the_syntax_limit() {
        let lists = |levels: usize| {
            format!(
                "congregation p\nspecification_version = 1\nx = {}1{}\n",
                "[".repeat(levels),
                "]".repeat(levels)
            )
        };
        assert!(parse_config(&lists(50)).is_ok());
        let errors = parse_config(&lists(10_000))
            .map(|_| ())
            .expect_err("too deep");
        assert_eq!(errors[0].code.id, "parse::nesting-too-deep");
    }

    #[test]
    fn the_check_runs_on_a_small_stack() {
        // What a wasm build or an editor's worker thread has.
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(|| {
                assert!(parse_config(&dictionaries(5_000)).is_err());
                assert!(parse_config(&dictionaries(MAX_VALUE_DEPTH)).is_ok());
            })
            .unwrap()
            .join()
            .expect("no stack overflow on 1 MiB");
    }

    #[test]
    fn siblings_are_not_depth() {
        let flat: String = (0..500)
            .map(|i| format!("k{i} = {{ a = {{ b = 1 }} }}\n"))
            .collect();
        assert!(parse_config(&format!(
            "congregation p\nspecification_version = 1\n{flat}"
        ))
        .is_ok());
    }

    #[test]
    fn syntax_errors_still_report() {
        let errors = parse_config("congregation p\nspecification_version = \n")
            .map(|_| ())
            .expect_err("no value");
        assert_eq!(errors.len(), 1);
        let errors = parse_config("congregation p\nsettings = { a = { b = 1 }\n")
            .map(|_| ())
            .expect_err("unclosed");
        assert_eq!(errors[0].code.id, "parse::unclosed-bracket");
    }
}
