// The scripted histories (core#268, step 1.5): `corpus/histories/<name>/history`,
// which `fixtures/generate.sh` runs as `comline` commands. That script only
// runs in its own CI job, so this is what notices a history that names a
// directory that isn't there, an action that doesn't exist or a head that
// was never marked, on every pull request.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::corpus::tests_dir;

fn histories_dir() -> PathBuf {
    tests_dir().join("migrations/corpus/histories")
}

/// The histories, by name.
fn histories() -> Vec<(String, PathBuf)> {
    let mut found: Vec<_> = fs::read_dir(histories_dir())
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_dir())
        .map(|entry| (entry.file_name().into_string().unwrap(), entry.path()))
        .collect();
    found.sort();
    found
}

/// The actions of a history: the word and the rest of the line.
fn actions(dir: &Path) -> Vec<(String, String)> {
    let text = fs::read_to_string(dir.join("history")).unwrap();
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| match line.split_once(char::is_whitespace) {
            Some((verb, rest)) => (verb.to_string(), rest.trim().to_string()),
            None => (line.to_string(), String::new()),
        })
        .collect()
}

#[test]
fn there_are_histories() {
    assert!(!histories().is_empty());
}

#[test]
fn every_history_is_well_formed() {
    let mut ids = BTreeSet::new();
    for (name, dir) in histories() {
        let actions = actions(&dir);
        let mut marked = BTreeSet::new();
        for (verb, rest) in &actions {
            let word = rest.split_whitespace().next().unwrap_or("");
            let context = format!("{name}: {verb} {rest}");
            if verb != "build" && verb != "release" {
                assert!(
                    !word.starts_with('/') && !word.split('/').any(|part| part == ".."),
                    "{context}: a path stays inside the working tree"
                );
            }
            match verb.as_str() {
                "from" => assert!(
                    tests_dir().join(word).is_dir(),
                    "{context}: no such directory"
                ),
                "overlay" => assert!(dir.join(word).is_dir(), "{context}: no such directory"),
                "id" => {
                    let id = rest.split_whitespace().nth(1).unwrap_or("");
                    assert!(
                        id.len() == 32
                            && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                        "{context}: an id is 32 lowercase hex digits"
                    );
                    assert!(
                        ids.insert(id.to_string()),
                        "{context}: another package has this id"
                    );
                }
                "mark" => {
                    marked.insert(word.to_string());
                }
                "rewind" | "reconcile" => {
                    assert!(marked.contains(word), "{context}: '{word}' was not marked")
                }
                "package" | "remove" | "build" | "release" => {}
                other => panic!("{name}: unknown action '{other}'"),
            }
        }
        // What the proof asks of every history.
        let count = |verb: &str| actions.iter().filter(|(v, _)| v == verb).count();
        assert!(count("release") >= 1, "{name}: a release");
        assert!(count("build") >= 2, "{name}: builds, one of them a rebuild");
    }
}

#[test]
fn a_history_starts_from_a_source_and_names_packages_in_it() {
    for (name, dir) in histories() {
        let actions = actions(&dir);
        let (verb, from) = &actions[0];
        assert_eq!(verb, "from", "{name}: starts with `from`");
        let source = tests_dir().join(from);
        let mut package = ".";
        for (verb, rest) in &actions {
            let sub = rest.split_whitespace().next().unwrap_or("");
            match verb.as_str() {
                "package" => {
                    package = sub;
                    assert!(
                        source.join(sub).join("config.idp").is_file(),
                        "{name}: package {sub}"
                    );
                }
                "id" => assert!(
                    source.join(sub).join("config.idp").is_file(),
                    "{name}: id {sub}"
                ),
                _ => {}
            }
        }
        assert!(
            source.join(package).join("config.idp").is_file(),
            "{name}: the package built"
        );
    }
}
