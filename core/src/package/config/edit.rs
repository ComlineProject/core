//! Editing the `dependencies` of a `config.idp` as text: adding, removing and
//! pinning an entry, and writing what it accepts of a dependency's
//! `@unverified` protocols; and naming the generator a declared language was
//! proven with. What `comline deps add`, `remove`, `pin` and `accept` and
//! `comline generation pin` write, and the language server's quick fixes.
//!
//! Every edit leaves every other byte as written: comments, blank lines and
//! the file's own indentation stay. Where things are comes from the parse
//! tree ([`parse_config`]), each assignment's span, so a brace in a string or
//! a comment, or a `dependencies` key nested in another dictionary, is never
//! taken for the block. A source that doesn't parse has no block or entry to
//! edit.
//!
//! An edit doesn't check that the result reads back as intended: a caller
//! that writes it should parse it again and compare what it declares.

use std::collections::BTreeMap;

use rust_sitter::Spanned;

use super::idl::grammar::{Assignment, Key, Value};
use super::idl::parse::parse_config;
use super::ir::frozen::ProvenGenerator;
use crate::schema::ir::unverified::pin::{written_pins, Acceptance};

/// The key whose value an entry's fields carry rendered already, unquoted:
/// what [`acceptance`] renders.
pub const ACCEPT_UNVERIFIED: &str = "accept_unverified";

/// Where a dependency's `name = { ... }` entry is in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    /// The span of its name.
    pub name: (usize, usize),
    /// Its `{`.
    pub open: usize,
    /// Its matching `}`.
    pub close: usize,
}

/// The `{` and matching `}` of the top-level `dependencies = { ... }`.
pub fn dependencies_block(source: &str) -> Option<(usize, usize)> {
    let congregation = parse_config(source).ok()?;
    let block = congregation
        .assignments
        .iter()
        .find(|a| key_is(&a.value.key, "dependencies"))?;
    braces(source, block)
}

/// The entry of the dependency `name` in the top-level `dependencies`.
pub fn entry(source: &str, name: &str) -> Option<Entry> {
    let congregation = parse_config(source).ok()?;
    let block = congregation
        .assignments
        .iter()
        .find(|a| key_is(&a.value.key, "dependencies"))?;
    let entry = inside(block)?.iter().find(|a| key_is(&a.value.key, name))?;
    let (open, close) = braces(source, entry)?;
    let start = entry.span.0;
    Some(Entry {
        name: (start, start + key_len(&entry.value.key)),
        open,
        close,
    })
}

/// The field `key` directly inside the entry of the dependency `name`: its
/// assignment, with its span.
fn field(source: &str, name: &str, key: &str) -> Option<Spanned<Assignment>> {
    let congregation = parse_config(source).ok()?;
    let block = congregation
        .assignments
        .into_iter()
        .find(|a| key_is(&a.value.key, "dependencies"))?;
    let entry = into_inside(block)?
        .into_iter()
        .find(|a| key_is(&a.value.key, name))?;
    into_inside(entry)?
        .into_iter()
        .find(|a| key_is(&a.value.key, key))
}

/// `source` with the entry `name = { fields }` added to its top-level
/// `dependencies` block, or in a new block at the end. Every other line is
/// left as written; the entry follows the block's own indentation. A field
/// is `key = "value"`, except [`ACCEPT_UNVERIFIED`], whose value is written
/// as given ([`acceptance`]).
pub fn with_dependency(source: &str, name: &str, fields: &[(&str, String)]) -> String {
    let Some((open, close)) = dependencies_block(source) else {
        let entry = entry_lines(name, fields, "    ", "    ").join("\n");
        return format!("{}\n\ndependencies = {{\n{entry}\n}}\n", source.trim_end());
    };

    let block_indent = indent_of(source, open);
    let inner = &source[open + 1..close];
    // The first entry's line sets the indentation; an empty block gets one
    // level more than its own line.
    let first_entry = inner
        .find(|c: char| !c.is_whitespace())
        .map(|i| open + 1 + i);
    let entry_indent = match first_entry {
        Some(at) if source[open..at].contains('\n') => indent_of(source, at).to_string(),
        _ => format!("{block_indent}{}", unit(block_indent)),
    };
    let step = entry_indent
        .strip_prefix(block_indent)
        .filter(|s| !s.is_empty())
        .unwrap_or(unit(block_indent));
    let mut entry = entry_lines(name, fields, &entry_indent, step).join("\n");
    // Entries already separated by blank lines get one before this one too.
    if first_entry.is_some() && has_blank_line(inner.trim()) {
        entry.insert(0, '\n');
    }

    let line_start = source[..close].rfind('\n').map_or(0, |i| i + 1);
    if source[line_start..close].trim().is_empty() {
        // `}` on its own line: the entry goes on the lines before it.
        format!(
            "{}{entry}\n{}",
            &source[..line_start],
            &source[line_start..]
        )
    } else {
        // `}` after other text (`dependencies = {}`): break the line.
        format!(
            "{}\n{entry}\n{block_indent}{}",
            source[..close].trim_end(),
            &source[close..]
        )
    }
}

fn entry_lines(name: &str, fields: &[(&str, String)], indent: &str, step: &str) -> Vec<String> {
    let mut lines = vec![format!("{indent}{name} = {{")];
    lines.extend(fields.iter().map(|(key, value)| match *key {
        // A pinned entry is a block: its lines are indented from the field's.
        ACCEPT_UNVERIFIED => format!(
            "{indent}{step}{key} = {}",
            value.replace('\n', &format!("\n{indent}{step}"))
        ),
        _ => format!("{indent}{step}{key} = \"{value}\""),
    }));
    lines.push(format!("{indent}}}"));
    lines
}

/// `source` without `name`'s entry, and the entry's text as it was. The
/// entry's own lines go (and a trailing `//` comment on its last one), with
/// the blank line that separated it from its neighbour; an entry sharing its
/// lines with others is cut out alone. Every other byte is left as written.
pub fn without_dependency(source: &str, name: &str) -> Result<(String, String), String> {
    dependencies_block(source).ok_or("no `dependencies` block")?;
    let Entry {
        name: (name_at, _),
        close,
        ..
    } = entry(source, name).ok_or_else(|| format!("no `{name} = {{ ... }}` entry in it"))?;

    let after = close + 1;
    let line_start = source[..name_at].rfind('\n').map_or(0, |i| i + 1);
    let eol = source[after..]
        .find('\n')
        .map_or(source.len(), |i| after + i);
    let line_end = (eol + 1).min(source.len());
    let own_lines = source[line_start..name_at].trim().is_empty()
        && (source[after..eol].trim().is_empty()
            || source[after..eol].trim_start().starts_with("//"));

    let (mut start, mut end) = (line_start, line_end);
    if own_lines {
        let before = &source[..line_start];
        let previous = before
            .strip_suffix('\n')
            .map(|p| &p[p.rfind('\n').map_or(0, |i| i + 1)..]);
        let next = source[line_end..]
            .lines()
            .next()
            .filter(|_| line_end < source.len());
        let previous_blank = previous.is_some_and(|l| l.trim().is_empty());
        let next_blank = next.is_some_and(|l| l.trim().is_empty());
        let next_closes = next.is_some_and(|l| l.trim_start().starts_with('}'));
        if previous_blank && (next_blank || next_closes) {
            start = before.len() - previous.map_or(0, |l| l.len() + 1);
        } else if previous.is_some_and(|l| l.trim_end().ends_with('{')) && next_blank {
            end = line_end + next.map_or(0, |l| l.len() + 1);
        }
    } else {
        start = name_at;
        end = after;
        let is_space = |c: char| c == ' ' || c == '\t';
        let trailing = source[end..].len() - source[end..].trim_start_matches(is_space).len();
        if trailing > 0 {
            end += trailing;
        } else {
            start -= source[..start].len() - source[..start].trim_end_matches(is_space).len();
        }
    }

    // The entry's text, with its own indentation taken off.
    let indent = indent_of(source, name_at);
    let removed = source[name_at..after]
        .lines()
        .enumerate()
        .map(|(i, line)| match i {
            0 => line,
            _ => line.strip_prefix(indent).unwrap_or(line),
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok((format!("{}{}", &source[..start], &source[end..]), removed))
}

/// `source` with `key = "value"` in `name`'s entry: the string replaced
/// where the entry has the key, else a line added last.
pub fn with_field(source: &str, name: &str, key: &str, value: &str) -> Result<String, String> {
    dependencies_block(source).ok_or("no `dependencies` block")?;
    let entry =
        entry(source, name).ok_or_else(|| format!("no `{name} = {{ ... }}` entry in it"))?;

    match field(source, name, key) {
        Some(field) => {
            let Value::String(string) = &field.value.value else {
                return Err(format!("its `{key}` isn't a plain string"));
            };
            let end = field.span.1;
            let start = end - string.value.len();
            Ok(format!("{}\"{value}\"{}", &source[..start], &source[end..]))
        }
        None => Ok(with_line(
            source,
            entry.close,
            &format!("{key} = \"{value}\""),
        )),
    }
}

/// `source` with `name`'s entry carrying `accept_unverified = accepted`,
/// replacing one already there. Every other byte is left as written.
pub fn with_acceptance(
    source: &str,
    name: &str,
    accepted: &BTreeMap<String, Acceptance>,
) -> Result<String, String> {
    dependencies_block(source).ok_or("no `dependencies` block")?;
    let entry =
        entry(source, name).ok_or_else(|| format!("no `{name} = {{ ... }}` entry in it"))?;

    if let Some(field) = field(source, name, ACCEPT_UNVERIFIED)
        .filter(|f| matches!(f.value.value, Value::Dictionary(_)))
    {
        let (start, end) = field.span;
        let line = format!(
            "{ACCEPT_UNVERIFIED} = {}",
            acceptance(accepted, indent_of(source, start))
        );
        return Ok(format!("{}{line}{}", &source[..start], &source[end..]));
    }

    let close_indent = indent_of(source, entry.close);
    let field_indent = format!("{close_indent}{}", unit(close_indent));
    let line = format!(
        "{ACCEPT_UNVERIFIED} = {}",
        acceptance(accepted, &field_indent)
    );
    Ok(with_line(source, entry.close, &line))
}

/// `source` with the declared language `language` (`rust#1.85.0`) naming
/// `generator` as the one it was proven with: what `comline generation pin`
/// writes. One already there has its three strings replaced where they are;
/// every other byte is left as written.
pub fn with_generator(
    source: &str,
    language: &str,
    generator: &ProvenGenerator,
) -> Result<String, String> {
    let congregation = parse_config(source).map_err(|_| "it doesn't parse")?;
    let find = |assignments: Vec<Spanned<Assignment>>, key: &str| {
        assignments.into_iter().find(|a| key_is(&a.value.key, key))
    };
    let entry = find(congregation.assignments, "code_generation")
        .and_then(into_inside)
        .and_then(|block| find(block, "languages"))
        .and_then(into_inside)
        .and_then(|languages| find(languages, language))
        .ok_or_else(|| format!("no `{language} = {{ ... }}` entry in its `code_generation.languages`"))?;
    let (open, close) = braces(source, &entry)
        .ok_or_else(|| format!("its `{language}` isn't a dictionary"))?;
    let values = [
        ("name", &generator.name),
        ("version", &generator.version),
        ("hash", &generator.hash),
    ];

    let block = |indent: &str| {
        let step = unit(indent);
        let fields: String = values
            .iter()
            .map(|(key, value)| format!("{indent}{step}{key} = \"{value}\"\n"))
            .collect();
        format!("generator = {{\n{fields}{indent}}}")
    };

    let Some(written) = into_inside(entry).and_then(|fields| find(fields, "generator")) else {
        let close_indent = indent_of(source, close);
        let field_indent = format!("{close_indent}{}", unit(close_indent));
        let block = block(&field_indent);
        return Ok(match source[open + 1..close].trim().is_empty() {
            // `rust#1.85.0 = {}`: a hash is too long to keep it on one line.
            true => format!(
                "{}\n{field_indent}{block}\n{close_indent}{}",
                &source[..=open],
                &source[close..]
            ),
            false => with_line(source, close, &block),
        });
    };

    // Where each string is, when all three are there once.
    let (start, end) = written.span;
    let indent = indent_of(source, start).to_string();
    let fields = into_inside(written).unwrap_or_default();
    let mut strings: Vec<(usize, usize, &str)> = values
        .iter()
        .filter_map(|(key, value)| {
            let field = fields.iter().find(|f| key_is(&f.value.key, key))?;
            let Value::String(string) = &field.value.value else {
                return None;
            };
            let end = field.span.1;
            Some((end - string.value.len(), end, value.as_str()))
        })
        .collect();
    if strings.len() != values.len() || fields.len() != values.len() {
        return Ok(format!("{}{}{}", &source[..start], block(&indent), &source[end..]));
    }
    strings.sort();
    let mut edited = source.to_string();
    for (start, end, value) in strings.into_iter().rev() {
        edited.replace_range(start..end, &format!("\"{value}\""));
    }
    Ok(edited)
}

/// `{ A = ["schema_agreement"] B = [...] }`, as `config.idp` reads it; one
/// that has a pinned entry is a block, indented from `indent`.
pub fn acceptance(accepted: &BTreeMap<String, Acceptance>, indent: &str) -> String {
    written_pins(accepted, indent, unit(indent))
}

/// `source` with `line` added as the last line of the entry whose `}` is at
/// `entry_close`, in the indentation of the fields above it; an entry written
/// on one line stays on one line.
fn with_line(source: &str, entry_close: usize, line: &str) -> String {
    let line_start = source[..entry_close].rfind('\n').map_or(0, |i| i + 1);
    if source[line_start..entry_close].trim().is_empty() {
        // `}` on its own line: a new line before it, indented like the fields.
        let close_indent = indent_of(source, entry_close);
        // The line above, if it's a field further in than the `}`, sets it.
        let above = source[..line_start].trim_end_matches('\n');
        let above = &above[above.rfind('\n').map_or(0, |i| i + 1)..];
        let above_indent = &above[..above.len() - above.trim_start_matches([' ', '\t']).len()];
        let field_indent = match above.trim().is_empty() || above_indent.len() <= close_indent.len()
        {
            true => format!("{close_indent}{}", unit(close_indent)),
            false => above_indent.to_string(),
        };
        format!(
            "{}{field_indent}{line}\n{}",
            &source[..line_start],
            &source[line_start..]
        )
    } else {
        // A one-line entry (`a = { path = "../a" }`): keep it on one line.
        format!(
            "{} {line} {}",
            source[..entry_close].trim_end(),
            &source[entry_close..]
        )
    }
}

/// The leading whitespace of the line `at` is on.
pub fn indent_of(text: &str, at: usize) -> &str {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line = &text[start..];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// One indentation level, in the file's own style: a tab if the line is
/// tab-indented, else four spaces.
pub fn unit(indent: &str) -> &'static str {
    if indent.starts_with('\t') {
        "\t"
    } else {
        "    "
    }
}

fn has_blank_line(text: &str) -> bool {
    text.lines().any(|line| line.trim().is_empty())
}

/// Whether `key` is `name`, as written or quoted.
fn key_is(key: &Key, name: &str) -> bool {
    key.text() == name
}

/// How long `key` is as written, quotes and all.
fn key_len(key: &Key) -> usize {
    match key {
        Key::Identifier(k) => k.value.len(),
        Key::Namespaced(k) => k.value.len(),
        Key::VersionMeta(k) => k.value.len(),
        Key::DependencyAddress(k) => k.value.len(),
        Key::String(k) => k.value.len(),
    }
}

/// The assignments of `assignment`'s value, when it's a dictionary.
fn inside(assignment: &Spanned<Assignment>) -> Option<&[Spanned<Assignment>]> {
    match &assignment.value.value {
        Value::Dictionary(dictionary) => Some(&dictionary.assignments),
        _ => None,
    }
}

/// [`inside`], owned.
fn into_inside(assignment: Spanned<Assignment>) -> Option<Vec<Spanned<Assignment>>> {
    match assignment.value.value {
        Value::Dictionary(dictionary) => Some(dictionary.assignments),
        _ => None,
    }
}

/// The `{` and `}` of `assignment`'s value, when it's a dictionary: the
/// first `{` after its `=`, past any comment, and the last byte of its span.
fn braces(source: &str, assignment: &Spanned<Assignment>) -> Option<(usize, usize)> {
    inside(assignment)?;
    let (start, end) = assignment.span;
    let close = end.checked_sub(1)?;
    if source.as_bytes().get(close) != Some(&b'}') {
        return None;
    }
    let key_end = start + key_len(&assignment.value.key);
    let equals = key_end + after_trivia(&source[key_end..close])?;
    if source.as_bytes().get(equals) != Some(&b'=') {
        return None;
    }
    let open = equals + 1 + after_trivia(&source[equals + 1..close])?;
    (source.as_bytes().get(open) == Some(&b'{')).then_some((open, close))
}

/// Where the first byte of `text` that isn't whitespace or a comment is.
fn after_trivia(text: &str) -> Option<usize> {
    let mut at = 0;
    loop {
        let rest = &text[at..];
        let trimmed = rest.trim_start();
        at += rest.len() - trimmed.len();
        if trimmed.starts_with("//") {
            at += trimmed.find('\n')?;
        } else if let Some(comment) = trimmed.strip_prefix("/*") {
            at += 2 + comment.find("*/")? + 2;
        } else if trimmed.is_empty() {
            return None;
        } else {
            return Some(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::config::dependency::{DependencyConfig, DependencySource};
    use crate::schema::ir::frozen::unit::Guarantee;

    const HEAD: &str = "congregation app\nspecification_version = 1\n";

    /// What `source` declares, by name, as `comline package check` reads it.
    fn declared(source: &str) -> BTreeMap<String, String> {
        let congregation = parse_config(source).unwrap();
        DependencyConfig::parse_dependencies(&congregation.assignments)
            .unwrap()
            .into_iter()
            .map(|(name, d)| (name, format!("{:?} {:?}", d.source, d.accept_unverified)))
            .collect()
    }

    fn fields() -> Vec<(&'static str, String)> {
        vec![
            ("path", "../shared".to_string()),
            ("hash", "blake3:abc".to_string()),
        ]
    }

    fn generator(version: &str) -> ProvenGenerator {
        ProvenGenerator {
            name: "comline/rust".into(),
            version: version.into(),
            hash: format!("blake3:{}", "0".repeat(64)),
        }
    }

    /// `source` proven with `generator(version)`, checked to declare that and
    /// the other languages as before.
    fn proven(source: &str, language: &str, version: &str) -> String {
        use crate::package::config::ir::frozen::FrozenUnit;
        use crate::package::config::ir::interpreter::freezing::interpret_assignment_code_generation;
        let languages = |source: &str| {
            let congregation = parse_config(source).unwrap();
            let block = congregation
                .assignments
                .into_iter()
                .find(|a| key_is(&a.value.key, "code_generation"))
                .unwrap();
            interpret_assignment_code_generation(&into_inside(block).unwrap()).unwrap()
        };
        let updated = with_generator(source, language, &generator(version)).unwrap();
        let mut expected = languages(source);
        for unit in &mut expected {
            match unit {
                FrozenUnit::CodeGeneration(l) if l.name == language => {
                    l.generator = Some(generator(version))
                }
                _ => {}
            }
        }
        assert_eq!(languages(&updated), expected, "{updated}");
        updated
    }

    #[test]
    fn a_language_without_a_generator_gets_a_block() {
        let zeros = "0".repeat(64);
        let source = format!(
            "{HEAD}\ncode_generation = {{\n  languages = {{\n    python#3.11.0 = {{}}\n    rust#1.85.0 = {{}} // ours\n  }}\n}}\n"
        );
        assert_eq!(
            proven(&source, "rust#1.85.0", "0.3.0"),
            source.replace(
                "rust#1.85.0 = {}",
                &format!(
                    "rust#1.85.0 = {{\n        generator = {{\n            name = \"comline/rust\"\n            \
                     version = \"0.3.0\"\n            hash = \"blake3:{zeros}\"\n        }}\n    }}"
                )
            )
        );
        // Also with everything on one line, a comment in the entry, and tabs.
        for source in [
            format!("{HEAD}code_generation = {{ languages = {{ python#3.11.0 = {{}} rust#1.85.0 = {{}} }} }}\n"),
            format!("{HEAD}code_generation = {{\n    languages = {{\n        rust#1.85.0 = {{\n            // later\n        }}\n    }}\n}}\n"),
            format!("{HEAD}code_generation = {{\n\tlanguages = {{\n\t\trust#1.85.0 = {{ /* later */ }}\n\t}}\n}}\n"),
        ] {
            let updated = proven(&source, "rust#1.85.0", "0.3.0");
            assert_eq!(updated.contains("later"), source.contains("later"), "{updated}");
        }
    }

    #[test]
    fn a_generator_already_there_is_replaced_in_place() {
        let entry = |version: &str| {
            format!(
                "{HEAD}code_generation = {{\n    languages = {{\n        rust#1.85.0 = {{\n            generator = {{\n                \
                 hash = \"blake3:{}\" // checked\n                version = \"{version}\"\n                name = \"comline/rust\"\n            \
                 }}\n        }}\n    }}\n}}\n",
                "0".repeat(64)
            )
        };
        assert_eq!(proven(&entry("0.3.0"), "rust#1.85.0", "0.10.0"), entry("0.10.0"));

        // One that isn't whole is written anew.
        let partial = format!(
            "{HEAD}code_generation = {{ languages = {{ rust#1.85.0 = {{ generator = {{ name = \"comline/rust\" }} }} }} }}\n"
        );
        let updated = with_generator(&partial, "rust#1.85.0", &generator("0.3.0")).unwrap();
        assert_eq!(proven(&updated, "rust#1.85.0", "0.3.0"), updated);
    }

    #[test]
    fn a_language_that_isnt_declared_gets_no_generator() {
        for source in [
            HEAD.to_string(),
            format!("{HEAD}code_generation = {{ languages = {{ rust#1.70.0 = {{}} }} }}\n"),
        ] {
            assert_eq!(
                with_generator(&source, "rust#1.85.0", &generator("0.3.0")),
                Err("no `rust#1.85.0 = { ... }` entry in its `code_generation.languages`".into())
            );
        }
    }

    #[test]
    fn a_source_without_dependencies_gets_a_block_at_the_end() {
        let source = format!(
            "{HEAD}\ncode_generation = {{\n    languages = {{\n        rust#1.85.0 = {{}}\n    }}\n}}\n"
        );
        assert_eq!(
            with_dependency(&source, "shared", &fields()),
            format!(
                "{}\n\ndependencies = {{\n    shared = {{\n        path = \"../shared\"\n        hash = \"blake3:abc\"\n    }}\n}}\n",
                source.trim_end()
            )
        );
    }

    #[test]
    fn an_entry_goes_last_in_the_block_in_its_indentation() {
        let source = format!(
            "{HEAD}\ndependencies = {{\n  net = {{\n    version = \"1.0.0\"\n    uri = \"x\"\n    commit = \"c\"\n  }}\n}}\n\n// after\n"
        );
        assert_eq!(
            with_dependency(&source, "shared", &fields()),
            format!(
                "{HEAD}\ndependencies = {{\n  net = {{\n    version = \"1.0.0\"\n    uri = \"x\"\n    commit = \"c\"\n  }}\n  shared = {{\n    path = \"../shared\"\n    hash = \"blake3:abc\"\n  }}\n}}\n\n// after\n"
            )
        );
    }

    #[test]
    fn blank_lines_between_entries_are_kept_up() {
        let source = format!(
            "{HEAD}dependencies = {{\n    a = {{\n        path = \"../a\"\n    }}\n\n    b = {{\n        path = \"../b\"\n    }}\n}}\n"
        );
        let updated = with_dependency(&source, "c", &[("path", "../c".to_string())]);
        assert!(
            updated.ends_with("    }\n\n    c = {\n        path = \"../c\"\n    }\n}\n"),
            "{updated}"
        );
    }

    #[test]
    fn an_empty_block_and_tabs() {
        let source = format!("{HEAD}dependencies = {{}}\n");
        assert_eq!(
            with_dependency(&source, "a", &[("path", "../a".to_string())]),
            format!("{HEAD}dependencies = {{\n    a = {{\n        path = \"../a\"\n    }}\n}}\n")
        );

        let source = format!("{HEAD}dependencies = {{\n\ta = {{\n\t\tpath = \"../a\"\n\t}}\n}}\n");
        let updated = with_dependency(&source, "b", &[("path", "../b".to_string())]);
        assert!(
            updated.ends_with("\t}\n\tb = {\n\t\tpath = \"../b\"\n\t}\n}\n"),
            "{updated:?}"
        );
    }

    #[test]
    fn braces_in_strings_and_comments_and_nested_keys_are_skipped() {
        let source = format!(
            "{HEAD}// dependencies = {{ not = this }}\nnotes = \"dependencies = {{\"\n/* }} */\nmeta = {{\n    dependencies = {{}}\n}}\n\ndependencies = /* here */ {{\n    a = {{\n        path = \"../a\" // a }}\n    }}\n}}\n"
        );
        let (open, close) = dependencies_block(&source).unwrap();
        assert_eq!(
            &source[open..=close],
            "{\n    a = {\n        path = \"../a\" // a }\n    }\n}"
        );
        let a = entry(&source, "a").unwrap();
        assert_eq!(&source[a.name.0..a.name.1], "a");
        assert_eq!(
            &source[a.open..=a.close],
            "{\n        path = \"../a\" // a }\n    }"
        );
    }

    #[test]
    fn a_source_that_doesnt_parse_has_no_block() {
        let source = format!("{HEAD}dependencies = {{\n    a = {{\n");
        assert_eq!(dependencies_block(&source), None);
        assert_eq!(entry(&source, "a"), None);
    }

    #[test]
    fn every_addition_reads_back() {
        for source in [
            HEAD.to_string(),
            format!("{HEAD}dependencies = {{}}\n"),
            format!("{HEAD}\ndependencies = {{\n    net = {{\n        version = \"1.0.0\"\n        uri = \"x\"\n        commit = \"c\"\n    }}\n}}\n"),
        ] {
            let mut expected = declared(&source);
            let updated = with_dependency(&source, "shared", &fields());
            let added = DependencySource::Path {
                path: "../shared".into(),
                hash: Some("blake3:abc".to_string()),
            };
            expected.insert(
                "shared".to_string(),
                format!("{added:?} {:?}", BTreeMap::<String, Acceptance>::new()),
            );
            assert_eq!(declared(&updated), expected, "{updated}");
        }
    }

    fn entry_text(name: &str) -> String {
        format!("    {name} = {{\n        path = \"../{name}\"\n    }}\n")
    }

    /// `source` without `name`, checked to declare the rest as before.
    fn without(source: &str, name: &str) -> String {
        let mut expected = declared(source);
        expected.remove(name);
        let (updated, removed) = without_dependency(source, name).unwrap();
        assert!(removed.starts_with(&format!("{name} = {{")), "{removed}");
        assert_eq!(declared(&updated), expected, "{updated}");
        updated
    }

    #[test]
    fn an_entrys_lines_go_and_the_rest_stays() {
        let source = format!(
            "{HEAD}\ndependencies = {{\n{}{}{}}}\n\n// after\n",
            entry_text("a"),
            entry_text("b"),
            entry_text("c")
        );
        for (gone, left) in [("b", ["a", "c"]), ("a", ["b", "c"]), ("c", ["a", "b"])] {
            assert_eq!(
                without(&source, gone),
                format!(
                    "{HEAD}\ndependencies = {{\n{}{}}}\n\n// after\n",
                    entry_text(left[0]),
                    entry_text(left[1])
                )
            );
        }
    }

    #[test]
    fn the_blank_line_that_separated_it_goes_too() {
        let source = format!(
            "{HEAD}dependencies = {{\n{}\n{}\n{}}}\n",
            entry_text("a"),
            entry_text("b"),
            entry_text("c")
        );
        for (gone, left) in [("b", ["a", "c"]), ("a", ["b", "c"]), ("c", ["a", "b"])] {
            assert_eq!(
                without(&source, gone),
                format!(
                    "{HEAD}dependencies = {{\n{}\n{}}}\n",
                    entry_text(left[0]),
                    entry_text(left[1])
                )
            );
        }
    }

    #[test]
    fn the_last_entry_leaves_an_empty_block() {
        let source = format!("{HEAD}dependencies = {{\n{}}}\n", entry_text("a"));
        assert_eq!(
            without(&source, "a"),
            format!("{HEAD}dependencies = {{\n}}\n")
        );
    }

    #[test]
    fn a_trailing_comment_goes_with_its_entry_and_tabs_work() {
        let source = format!(
            "{HEAD}dependencies = {{\n\ta = {{\n\t\tpath = \"../a\"\n\t}} // old\n\tb = {{ path = \"../b\" }}\n}}\n"
        );
        assert_eq!(
            without(&source, "a"),
            format!("{HEAD}dependencies = {{\n\tb = {{ path = \"../b\" }}\n}}\n")
        );
    }

    #[test]
    fn entries_sharing_a_line_are_cut_out_alone() {
        let source = format!(
            "{HEAD}dependencies = {{ a = {{ path = \"../a\" }} b = {{ path = \"../b\" }} }}\n"
        );
        assert_eq!(
            without(&source, "a"),
            format!("{HEAD}dependencies = {{ b = {{ path = \"../b\" }} }}\n")
        );
        assert_eq!(
            without(&source, "b"),
            format!("{HEAD}dependencies = {{ a = {{ path = \"../a\" }} }}\n")
        );
    }

    #[test]
    fn a_missing_entry_or_block_is_reported() {
        let source = format!("{HEAD}dependencies = {{\n{}}}\n", entry_text("a"));
        assert_eq!(
            without_dependency(&source, "b"),
            Err("no `b = { ... }` entry in it".to_string())
        );
        assert_eq!(
            without_dependency(HEAD, "a"),
            Err("no `dependencies` block".to_string())
        );
        assert_eq!(
            with_field(&source, "b", "hash", "x"),
            Err("no `b = { ... }` entry in it".to_string())
        );
        assert_eq!(
            with_acceptance(HEAD, "a", &BTreeMap::new()),
            Err("no `dependencies` block".to_string())
        );
    }

    #[test]
    fn a_hash_is_replaced_where_it_stands() {
        let source = format!(
            "{HEAD}dependencies = {{\n    a = {{\n        path = \"../a\"\n        hash = \"blake3:old\" // pin\n        accept_unverified = {{ A = [\"schema_agreement\"] }}\n    }}\n    b = {{\n        hash = \"blake3:b\"\n        path = \"../b\"\n    }}\n}}\n"
        );
        assert_eq!(
            with_field(&source, "a", "hash", "blake3:new").unwrap(),
            source.replace("blake3:old", "blake3:new")
        );
        assert_eq!(
            with_field(&source, "b", "hash", "blake3:new").unwrap(),
            source.replace("blake3:b", "blake3:new")
        );
    }

    #[test]
    fn a_missing_hash_is_added_last_in_the_entrys_style() {
        let source = format!(
            "{HEAD}dependencies = {{\n  a = {{\n    path = \"../a\"\n  }}\n  b = {{ path = \"../b\" }}\n}}\n"
        );
        assert_eq!(
            with_field(&source, "a", "hash", "blake3:x").unwrap(),
            format!(
                "{HEAD}dependencies = {{\n  a = {{\n    path = \"../a\"\n    hash = \"blake3:x\"\n  }}\n  b = {{ path = \"../b\" }}\n}}\n"
            )
        );
        assert_eq!(
            with_field(&source, "b", "hash", "blake3:x").unwrap(),
            format!(
                "{HEAD}dependencies = {{\n  a = {{\n    path = \"../a\"\n  }}\n  b = {{ path = \"../b\" hash = \"blake3:x\" }}\n}}\n"
            )
        );
    }

    #[test]
    fn a_key_nested_deeper_isnt_the_entrys() {
        let source = format!(
            "{HEAD}dependencies = {{\n    a = {{\n        path = \"../a\"\n        accept_unverified = {{ hash = [\"schema_agreement\"] }}\n    }}\n}}\n"
        );
        let updated = with_field(&source, "a", "hash", "blake3:x").unwrap();
        assert!(
            updated.ends_with("] }\n        hash = \"blake3:x\"\n    }\n}\n"),
            "{updated}"
        );
    }

    #[test]
    fn a_field_that_isnt_a_string_is_refused() {
        let source = format!("{HEAD}dependencies = {{\n    a = {{\n        hash = 1\n    }}\n}}\n");
        assert_eq!(
            with_field(&source, "a", "hash", "x"),
            Err("its `hash` isn't a plain string".to_string())
        );
    }

    fn both() -> BTreeMap<String, Acceptance> {
        BTreeMap::from([(
            "Billing".to_string(),
            Acceptance::Set(vec![Guarantee::SchemaAgreement, Guarantee::WireAgreement]),
        )])
    }

    /// `source` with `billing` accepting [`both`] is `expected`, and declares
    /// the rest as before.
    fn accepts(source: &str, expected: &str) {
        let updated = with_acceptance(source, "billing", &both()).unwrap();
        assert_eq!(updated, expected);
        let (before, after) = (declared(source), declared(&updated));
        assert_eq!(before.len(), after.len());
        for (name, old) in &before {
            if name != "billing" {
                assert_eq!(&after[name], old);
            }
        }
        assert!(
            after["billing"].contains("WireAgreement"),
            "{}",
            after["billing"]
        );
    }

    #[test]
    fn a_line_goes_before_the_entrys_closing_brace() {
        accepts(
            &format!("{HEAD}dependencies = {{\n    billing = {{\n        path = \"../billing\"\n    }}\n    other = {{\n        path = \"../o\"\n    }}\n}}\n"),
            &format!("{HEAD}dependencies = {{\n    billing = {{\n        path = \"../billing\"\n        accept_unverified = {{ Billing = [\"schema_agreement\", \"wire_agreement\"] }}\n    }}\n    other = {{\n        path = \"../o\"\n    }}\n}}\n"),
        );
    }

    #[test]
    fn a_one_line_entry_stays_on_one_line() {
        accepts(
            &format!("{HEAD}dependencies = {{\n    billing = {{ path = \"../billing\" }}\n}}\n"),
            &format!("{HEAD}dependencies = {{\n    billing = {{ path = \"../billing\" accept_unverified = {{ Billing = [\"schema_agreement\", \"wire_agreement\"] }} }}\n}}\n"),
        );
    }

    #[test]
    fn an_existing_acceptance_is_replaced_in_place() {
        accepts(
            &format!("{HEAD}dependencies = {{\n    billing = {{\n        accept_unverified = {{ Billing = [\"schema_agreement\"] }} // old\n        path = \"../billing\"\n    }}\n}}\n"),
            &format!("{HEAD}dependencies = {{\n    billing = {{\n        accept_unverified = {{ Billing = [\"schema_agreement\", \"wire_agreement\"] }} // old\n        path = \"../billing\"\n    }}\n}}\n"),
        );
    }

    /// A field indented further in than the `}` sets the new line's.
    #[test]
    fn a_new_line_takes_the_indentation_of_the_field_above() {
        accepts(
            &format!("{HEAD}dependencies = {{\n    billing = {{\n          path = \"../billing\"\n    }}\n}}\n"),
            &format!("{HEAD}dependencies = {{\n    billing = {{\n          path = \"../billing\"\n          accept_unverified = {{ Billing = [\"schema_agreement\", \"wire_agreement\"] }}\n    }}\n}}\n"),
        );
    }
}
