//! A wire entry's vectors file (`profiles/x.vectors.json` beside
//! `profiles/x.json`): the cases its profile says prove it.
//!
//! A protocol keeps wire conformance on a custom format or envelope because it
//! ships vectors, so a file that couldn't prove its profile is refused when
//! the package is built. No implementation is needed to tell: [`check`] reads
//! which cases there are and which wire entry they're for, never what a case's
//! bytes mean. Whether an implementation passes them is what
//! `comline conformance` finds out.
//!
//! The case format is ComlineProject/specification's (`specs/vectors.cue`), and
//! the runner that reads all of it is ComlineProject/runtime's
//! `runtime/conformance`. What's here holds a file to the part of it that
//! says what the file covers.

// Standard Uses
use std::collections::HashSet;

// Crate Uses
use super::profile::{Profile, ProfileKind};

// External Uses
use serde_derive::Deserialize;


#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Vectors {
    /// Where the file finds its schema, which a reader ignores.
    #[serde(rename = "$schema", default)]
    _schema: Option<String>,

    feature: String,

    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    /// `<feature>/<name>`.
    id: String,

    op: String,

    #[serde(default)]
    input: serde_json::Value,

    /// Lowercase hex. A `size` case has none: each of its witnesses does.
    #[serde(default)]
    bytes: Option<String>,

    #[serde(rename = "compare", default)]
    _compare: Option<Compare>,

    #[serde(rename = "expect", default)]
    _expect: Option<Expect>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Compare {
    Bytes,
    Json,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Expect {
    Exact,
    Reject,
    Accept,
}

/// The op whose case has its bytes in its witnesses.
const SIZE: &str = "size";

/// The ops a wire entry of `kind` is asked, and the key of a case's `input`
/// that names the entry asked. No op names a handshake.
fn ops(kind: ProfileKind) -> (&'static [&'static str], Option<&'static str>) {
    match kind {
        ProfileKind::Format => (&["encode", "decode", SIZE], Some("format")),
        ProfileKind::Envelope => (&["request", "response", "peer_refusal"], Some("envelope")),
        ProfileKind::Handshake => {
            (&["handshake", "handshake_check", "handshake2_message", "handshake2_negotiate"], None)
        }
    }
}

/// Check that a vectors file could prove `profile`: it's one, each of its cases
/// asks this wire entry something its kind is asked, and every case a fact names
/// is in it. A fact that names none passes here, and `comline conformance` finds
/// it unproven. The error is a sentence.
pub fn check(bytes: &[u8], profile: &Profile) -> Result<(), String> {
    let vectors: Vectors =
        serde_json::from_slice(bytes).map_err(|e| format!("it isn't a vectors file: {e}"))?;
    if vectors.cases.is_empty() {
        return Err("it has no cases".to_string());
    }

    let mut ids = HashSet::new();
    for case in &vectors.cases {
        check_case(case, &vectors.feature, profile)?;

        if !ids.insert(case.id.as_str()) {
            return Err(format!("it has a second case `{}`", case.id));
        }
    }

    for (fact, stated) in &profile.facts {
        if let Some(missing) = stated.proven_by.iter().find(|id| !ids.contains(id.as_str())) {
            return Err(format!("it has no case `{missing}`, which the profile's `{fact}` is proven by"));
        }
    }

    Ok(())
}

fn check_case(case: &Case, feature: &str, profile: &Profile) -> Result<(), String> {
    let id = &case.id;
    if !id.split_once('/').is_some_and(|(of, name)| of == feature && !name.is_empty()) {
        return Err(format!("its case `{id}` isn't `{feature}/<name>`"));
    }

    let kind = profile.kind.as_str();
    let (ops, names_entry) = ops(profile.kind);
    if !ops.contains(&case.op.as_str()) {
        let expected = ops.iter().map(|op| format!("`{op}`")).collect::<Vec<_>>().join(", ");
        return Err(format!("its case `{id}` has the op `{}`: {kind} cases have one of {expected}", case.op));
    }

    if let Some(key) = names_entry {
        match case.input.get(key).and_then(|name| name.as_str()) {
            Some(name) if name == profile.name => {}
            Some(other) => return Err(format!("its case `{id}` is for the {kind} `{other}`, not `{}`", profile.name)),
            None => return Err(format!("its case `{id}` doesn't say which {kind} it's for (`input.{key}`)")),
        }
    }

    match &case.bytes {
        Some(bytes) if !is_hex(bytes) => Err(format!("its case `{id}` has `bytes` that aren't lowercase hex")),
        None if case.op != SIZE => Err(format!("its case `{id}` has no `bytes`")),
        _ => Ok(()),
    }
}

fn is_hex(text: &str) -> bool {
    text.len() % 2 == 0 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}


#[cfg(test)]
mod tests {
    use super::*;

    fn profile(kind: &str, name: &str, facts: &[(&str, &str, &str)]) -> Profile {
        let facts: Vec<String> = facts
            .iter()
            .map(|(fact, value, by)| {
                let by = if by.is_empty() { String::new() } else { format!("\"{by}\"") };
                format!(r#""{fact}": {{ "value": "{value}", "proven_by": [{by}] }}"#)
            })
            .collect();
        let text = format!(r#"{{ "name": "{name}", "kind": "{kind}", "facts": {{ {} }} }}"#, facts.join(", "));
        serde_json::from_str(&text).unwrap()
    }

    fn lines() -> Profile {
        profile("envelope", "com.acme.lines@1", &[("calls", "by_name", "lines/a"), ("errors", "by_name", "lines/b")])
    }

    const A: &str = r#"{ "id": "lines/a", "op": "request", "input": { "envelope": "com.acme.lines@1" }, "bytes": "00ff" }"#;
    const B: &str = r#"{ "id": "lines/b", "op": "response", "expect": "reject", "input": { "envelope": "com.acme.lines@1" }, "bytes": "" }"#;

    fn file(cases: &[&str]) -> String {
        format!(r#"{{ "feature": "lines", "cases": [{}] }}"#, cases.join(", "))
    }

    fn error(cases: &[&str]) -> String {
        check(file(cases).as_bytes(), &lines()).unwrap_err()
    }

    #[test]
    fn a_file_with_every_case_its_profile_names_is_taken() {
        assert_eq!(check(file(&[A, B]).as_bytes(), &lines()), Ok(()));
    }

    #[test]
    fn a_file_that_proves_nothing_is_refused() {
        assert_eq!(error(&[]), "it has no cases");
        assert_eq!(error(&[A]), "it has no case `lines/b`, which the profile's `errors` is proven by");
        for text in ["[]", "{}", "not json", r#"{ "feature": "lines", "cases": [], "extra": 1 }"#] {
            let error = check(text.as_bytes(), &lines()).unwrap_err();
            assert!(error.starts_with("it isn't a vectors file: "), "{text}: {error}");
        }
    }

    #[test]
    fn a_case_has_to_ask_this_entry_something() {
        for (from, to, expected) in [
            ("com.acme.lines@1", "jsonrpc@1", "its case `lines/a` is for the envelope `jsonrpc@1`, not `com.acme.lines@1`"),
            (r#""envelope": "com.acme.lines@1""#, "", "its case `lines/a` doesn't say which envelope it's for (`input.envelope`)"),
            ("request", "encode", "its case `lines/a` has the op `encode`: envelope cases have one of `request`, `response`, `peer_refusal`"),
            ("lines/a", "other/a", "its case `other/a` isn't `lines/<name>`"),
            ("lines/a", "lines/", "its case `lines/` isn't `lines/<name>`"),
            ("00ff", "00f", "its case `lines/a` has `bytes` that aren't lowercase hex"),
            ("00ff", "00FF", "its case `lines/a` has `bytes` that aren't lowercase hex"),
            (r#", "bytes": "00ff""#, "", "its case `lines/a` has no `bytes`"),
        ] {
            assert_eq!(error(&[&A.replace(from, to), B]), expected);
        }

        assert_eq!(error(&[A, B, A]), "it has a second case `lines/a`");
    }

    #[test]
    fn a_size_case_has_its_bytes_in_its_witnesses() {
        let codec = profile("format", "com.acme.codec@1", &[("output", "bytes", "codec/size")]);
        let file = r#"{ "feature": "codec", "cases": [
            { "id": "codec/size", "op": "size", "input": { "format": "com.acme.codec@1" } }
        ] }"#;
        assert_eq!(check(file.as_bytes(), &codec), Ok(()));
    }

    #[test]
    fn a_handshakes_cases_name_no_handshake() {
        let hello = profile(
            "handshake", "com.acme.hello@1",
            &[("schema_agreement", "true", "hello/refuses"), ("wire_agreement", "false", "")],
        );
        let file = r#"{ "feature": "hello", "cases": [
            { "id": "hello/refuses", "op": "handshake_check", "expect": "reject", "input": { "envelope": "comline.call@2" }, "bytes": "01" }
        ] }"#;
        assert_eq!(check(file.as_bytes(), &hello), Ok(()));
    }
}
