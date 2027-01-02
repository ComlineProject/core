// The sources the recorded CLI is given: today's, written in the names it
// knows. The generator writes the names of the waiver rename (core#370,
// specification 0.31: `@waives`, and `waives` and `accept_waivers` in
// `config.idp`), which that CLI refuses. It gets the same package in the names
// before it (`@unverified`, `unverified`, `accept_unverified`), which is what
// the current core stores for it anyway (`comline_core::wire::frozen`).
//
// A schema's frozen units hold spans, so the two sides' `.ids` texts must lay
// everything out at the same offsets: the marker is shorter now, so the
// current core's gets spaces after it. Nothing else differs. A config holds no
// spans, so its keys are rewritten freely.
//
// It goes when the recorded CLI speaks the new names: format 4's, written by a
// core after this rename (core#319).

use regex::Regex;

/// The marker in a schema, as (current, the recorded CLI's).
const MARKER: (&str, &str) = ("@waives", "@unverified");

/// The keys of a config, as (current, the recorded CLI's).
const CONFIG_KEYS: [(&str, &str); 2] =
    [("accept_waivers", "accept_unverified"), ("waives", "unverified")];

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

/// A schema's text for each side, the marker as long in one as in the other.
fn schema(text: &str) -> (String, String) {
    let (new, old) = MARKER;
    let marker = Regex::new(&format!(r"{new}\b")).unwrap();
    let width = old.len();
    (
        marker.replace_all(text, regex::NoExpand(old)).into_owned(),
        marker.replace_all(text, regex::NoExpand(&format!("{new:width$}"))).into_owned(),
    )
}

/// A config's text in the recorded CLI's keys.
fn config(text: &str) -> String {
    CONFIG_KEYS.iter().fold(text.to_string(), |text, (new, old)| {
        let key = Regex::new(&format!(r"\b{new} = ")).unwrap();
        key.replace_all(&text, regex::NoExpand(&format!("{old} = "))).into_owned()
    })
}

#[test]
fn the_two_sides_lay_out_the_same_and_differ_only_in_the_names() {
    let text = "@handshake = \"none\"\n@waives(wire_agreement = \"a\")\nprotocol P {\n    \
                function f(@waives = \"b\" x: string);\n}\n";
    let (old, new) = schema(text);
    assert_eq!(old.len(), new.len());
    assert_eq!(
        old,
        "@handshake = \"none\"\n@unverified(wire_agreement = \"a\")\nprotocol P {\n    \
         function f(@unverified = \"b\" x: string);\n}\n"
    );
    assert_eq!(
        new,
        "@handshake = \"none\"\n@waives    (wire_agreement = \"a\")\nprotocol P {\n    \
         function f(@waives     = \"b\" x: string);\n}\n"
    );
    assert_eq!(
        config(
            "congregation p0\nwaives = { wire_agreement = \"r\" }\n\
             settings = { annotations = { waives = { allowed = true } } }\n\
             dependencies = {\n    p1 = {\n        accept_waivers = { P = [\"wire_agreement\"] }\n    }\n}\n"
        ),
        "congregation p0\nunverified = { wire_agreement = \"r\" }\n\
         settings = { annotations = { unverified = { allowed = true } } }\n\
         dependencies = {\n    p1 = {\n        accept_unverified = { P = [\"wire_agreement\"] }\n    }\n}\n"
    );
}
