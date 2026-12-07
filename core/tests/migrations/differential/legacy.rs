// The sources the recorded CLI is given: today's, written in the names it
// knows. The generator writes the vocabulary of specification 0.17 (core#341:
// `wire_agreement`, `@envelope`, `comline.handshake@1`, `wire = { handshake }`),
// which the format-3 CLI refuses; it gets the same package in the names before
// the rename (`encoding_agreement`, `@framing`, `comline@1`, a top-level
// `handshake`), which is what the current core stores for it anyway
// (`comline_core::wire::frozen`).
//
// A schema's frozen units hold spans, so the two sides' `.ids` texts must lay
// everything out at the same offsets: where a renamed word is shorter than its
// other spelling, the side with the shorter one gets spaces after it. Both
// sides are changed that way; nothing else differs. A config holds no spans,
// so its keys are rewritten freely.
//
// It goes when the recorded CLI speaks the new names: format 4's, written by a
// core after this rename (core#319).

use regex::Regex;

/// Words and names that are spelled differently on the two sides, as
/// (current, recorded CLI's). A quoted name is matched with its quotes.
const SCHEMA_WORDS: [(&str, &str); 9] = [
    ("wire_agreement", "encoding_agreement"),
    ("wire_conformance", "encoding_conformance"),
    ("@envelope", "@framing"),
    ("\"comline.call@1\"", "\"datagram\""),
    ("\"comline.call@2\"", "\"datagram@2\""),
    ("\"comline.call@3\"", "\"datagram@3\""),
    ("\"comline.handshake@1\"", "\"comline@1\""),
    ("\"comline.handshake@2\"", "\"comline@2\""),
    ("\"comline.packed@1\"", "\"packed@1\""),
];

/// `files` for the recorded CLI and for the current core, in that order.
pub fn sources(files: Vec<(String, String)>) -> (Vec<(String, String)>, Vec<(String, String)>) {
    files
        .into_iter()
        .map(|(path, text)| {
            if path.ends_with(".ids") {
                let (old, new) = schema(&text);
                ((path.clone(), old), (path, new))
            } else if path.ends_with("config.idp") {
                ((path.clone(), config(&text)), (path, text))
            } else {
                ((path.clone(), text.clone()), (path, text))
            }
        })
        .unzip()
}

fn word_boundary(token: &str) -> String {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let escaped = regex::escape(token);
    let start = if token.starts_with(word) { r"\b" } else { "" };
    let end = if token.ends_with(word) { r"\b" } else { "" };
    format!("{start}{escaped}{end}")
}

/// A schema's text for each side, every renamed word padded to the longer
/// spelling so that both lay out the same.
fn schema(text: &str) -> (String, String) {
    let alternatives: Vec<String> = SCHEMA_WORDS.iter().map(|(new, _)| word_boundary(new)).collect();
    let pattern = Regex::new(&alternatives.join("|")).unwrap();
    let (mut old, mut new) = (String::new(), String::new());
    let mut last = 0;
    for found in pattern.find_iter(text) {
        let current = found.as_str();
        let Some((_, recorded)) = SCHEMA_WORDS.iter().find(|(n, _)| *n == current) else { continue };
        old.push_str(&text[last..found.start()]);
        new.push_str(&text[last..found.start()]);
        let width = current.len().max(recorded.len());
        old.push_str(&format!("{recorded:width$}"));
        new.push_str(&format!("{current:width$}"));
        last = found.end();
    }
    old.push_str(&text[last..]);
    new.push_str(&text[last..]);
    (old, new)
}

/// A config's text in the recorded CLI's keys: `wire = { handshake = X ... }`
/// to a top-level `handshake = X` beside `wire = { format, framing }`, the
/// guarantee keys, and the names, by the same table.
fn config(text: &str) -> String {
    let mut out = String::new();
    let wire = Regex::new(r"^wire = \{ (.*) \}$").unwrap();
    let entry = Regex::new(r#"(\w+) = ("[^"]*")"#).unwrap();
    for line in text.lines() {
        let line = rename(line);
        let Some(inner) = wire.captures(&line) else {
            out.push_str(&line);
            out.push('\n');
            continue;
        };
        let inner = &inner[1];
        let mut rest = vec![];
        for found in entry.captures_iter(inner) {
            match &found[1] {
                "handshake" => out.push_str(&format!("handshake = {}\n", &found[2])),
                "format" => rest.push(format!("format = {}", &found[2])),
                "envelope" => rest.push(format!("framing = {}", &found[2])),
                other => panic!("the recorded CLI's config has no `wire.{other}` the translation knows: {line}"),
            }
        }
        assert!(
            !inner.contains('{'),
            "a `wire` dictionary this translation doesn't know (core#319: extend it): {line}"
        );
        if !rest.is_empty() {
            out.push_str(&format!("wire = {{ {} }}\n", rest.join(" ")));
        }
    }
    out
}

/// One line's words and names in the recorded CLI's spelling, and
/// `wire.handshake` in a pin as the CLI's `handshake`.
fn rename(line: &str) -> String {
    let mut line = line.replace("\"wire.handshake = ", "\"handshake = ");
    for (new, old) in SCHEMA_WORDS {
        let pattern = Regex::new(&word_boundary(new)).unwrap();
        line = pattern.replace_all(&line, regex::NoExpand(old)).into_owned();
    }
    line
}

#[test]
fn the_two_sides_lay_out_the_same_and_differ_only_in_the_names() {
    let text = "@handshake = \"comline.handshake@1\"\n@unverified(wire_agreement = \"a\")\nprotocol P {\n}\n";
    let (old, new) = schema(text);
    assert_eq!(old.len(), new.len());
    assert_eq!(old, "@handshake = \"comline@1\"          \n@unverified(encoding_agreement = \"a\")\nprotocol P {\n}\n");
    assert_eq!(new, "@handshake = \"comline.handshake@1\"\n@unverified(wire_agreement     = \"a\")\nprotocol P {\n}\n");
    assert_eq!(
        config("congregation p0\nwire = { handshake = \"none\" }\nunverified = { wire_agreement = \"r\" }\n"),
        "congregation p0\nhandshake = \"none\"\nunverified = { encoding_agreement = \"r\" }\n"
    );
}
