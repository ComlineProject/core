/// A vectors file for the wire entry `name` with these cases (`lines/request`),
/// each one its kind is asked. The bytes mean nothing: core reads which cases
/// there are, and runs none.
pub fn vectors(kind: &str, name: &str, cases: &[&str]) -> String {
    let (op, input) = match kind {
        "format" => ("decode", format!(r#""format": "{name}""#)),
        "envelope" => ("request", format!(r#""envelope": "{name}""#)),
        "handshake" => ("handshake_check", String::new()),
        other => panic!("`{other}` isn't a kind of wire entry"),
    };
    let feature = cases[0].split_once('/').unwrap().0;
    let cases: Vec<String> = cases
        .iter()
        .map(|id| format!(r#"{{ "id": "{id}", "op": "{op}", "input": {{ {input} }}, "bytes": "00", "expect": "reject" }}"#))
        .collect();

    format!(r#"{{ "feature": "{feature}", "cases": [{}] }}"#, cases.join(", "))
}
