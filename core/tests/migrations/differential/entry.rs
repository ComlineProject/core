// A history the recorded CLI and the current core disagree about, written as a
// new entry of the corpus (`corpus/histories/README.md`): the first graph as a
// source to start from, a `history` file with the commands, and an `overlay`
// of the files each edit changed. A human reads it, and commits it with the
// fix, or with the reason there is none.
//
// It is written under `COMLINE_DIFFERENTIAL_OUT` (or the system's temporary
// directory), in the layout of `core/tests/`, and never into the source tree
// on its own: the path is printed, and CI uploads the directory. The history
// is the shrunk one, so it can fall short of what the corpus asks of every
// history (a release, a build that is a rebuild); that is for the human to
// complete.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use comline_core::package::build::cas::Hash;
use comline_core_oracle::history::{Command, History};

/// Where entries are written.
pub fn out_dir() -> PathBuf {
    match std::env::var_os("COMLINE_DIFFERENTIAL_OUT") {
        Some(dir) => PathBuf::from(dir),
        None => std::env::temp_dir().join("comline-differential"),
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// The name of the entry: what the history is, so the same one is written to
/// the same place.
fn name(history: &History) -> String {
    let hash = Hash::from_bytes(format!("{history:?}").as_bytes()).to_hex();
    format!("differential-{}", &hash[..8])
}

/// Write `history` under `out`, and return the directory to copy into
/// `core/tests/`.
pub fn write_entry(history: &History, why: &str, out: &Path) -> PathBuf {
    let name = name(history);
    let tests = out.join("core/tests");
    let source = tests.join("migrations/corpus").join(&name);
    let histories = tests.join("migrations/corpus/histories").join(&name);
    let _ = fs::remove_dir_all(&source);
    let _ = fs::remove_dir_all(&histories);

    let mut lines = vec![
        "# Found by the differential test (core#268): the recorded CLI and the current core"
            .to_string(),
        "# disagree on this history, shrunk to the shortest that does. What they said:".to_string(),
    ];
    lines.extend(why.lines().take(12).map(|line| format!("#   {line}")));
    lines.push(format!("from migrations/corpus/{name}"));
    lines.push(format!("package p{}", history.root()));

    let mut present: BTreeMap<String, String> = BTreeMap::new();
    for (position, step) in history.steps().into_iter().enumerate() {
        let now: BTreeMap<String, String> = step.files.into_iter().collect();
        if position == 0 {
            for (path, text) in &now {
                write(&source.join(path), text);
            }
        } else {
            let changed: Vec<_> = now
                .iter()
                .filter(|(path, text)| present.get(*path) != Some(*text))
                .collect();
            let removed: Vec<_> = present
                .keys()
                .filter(|path| !now.contains_key(*path))
                .collect();
            if !changed.is_empty() {
                let overlay = format!("s{position}");
                for (path, text) in changed {
                    write(&histories.join(&overlay).join(path), text);
                }
                lines.push(format!("overlay {overlay}"));
            }
            lines.extend(removed.into_iter().map(|path| format!("remove {path}")));
        }
        lines.push(match step.command {
            Command::Build => "build".to_string(),
            Command::Release(how) => ["release"]
                .into_iter()
                .chain(how.args())
                .collect::<Vec<_>>()
                .join(" "),
        });
        present = now;
    }
    lines.push(String::new());
    write(&histories.join("history"), &lines.join("\n"));
    tests.join("migrations/corpus")
}
