// A history, built by both sides, migrated and compared.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use comline_core::package::build::cas::migrate::{
    Consent, Engine, MigrateOptions, Migrated, Report,
};
use comline_core_oracle::gen;
use comline_core_oracle::history::{Command, History, Release};
use proptest::prelude::*;
use proptest::test_runner::{TestError, TestRunner};
use tempfile::TempDir;

use super::compare::{self, Compared};
use super::{current, entry, old};
use crate::migrations::corpus::{copy_dir, tests_dir};

/// The environment variable that names the recorded CLI's binary.
pub const BIN: &str = "COMLINE_DIFFERENTIAL_BIN";

/// A line that isn't captured by the test harness: the notice of a skip and
/// the budget are for whoever runs the tests, passing or not.
fn say(line: &str) {
    let _ = writeln!(std::io::stderr(), "differential: {line}");
}

/// A directory the graph's files are laid in, command after command.
struct Graph {
    dir: TempDir,
    files: BTreeMap<String, String>,
}

impl Graph {
    fn new() -> Self {
        Self {
            dir: TempDir::new().unwrap(),
            files: BTreeMap::new(),
        }
    }

    /// Make the directory hold exactly `files`, touching only what changed.
    fn lay(&mut self, files: Vec<(String, String)>) {
        let now: BTreeMap<_, _> = files.into_iter().collect();
        for path in self.files.keys().filter(|path| !now.contains_key(*path)) {
            fs::remove_file(self.dir.path().join(path)).unwrap();
        }
        for (path, text) in &now {
            if self.files.get(path) != Some(text) {
                let path = self.dir.path().join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
        }
        self.files = now;
    }

    fn package(&self, root: usize) -> PathBuf {
        self.dir.path().join(format!("p{root}"))
    }
}

/// What one side did with a command. A command that ran past its time limit
/// is an outcome of its own: it is compared like the others, and so it
/// disagrees with a side that accepted or refused the command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Accepted,
    /// What the side said.
    Refused(String),
    TimedOut,
}

impl From<Result<(), String>> for Outcome {
    fn from(outcome: Result<(), String>) -> Self {
        outcome.map_or_else(Outcome::Refused, |()| Outcome::Accepted)
    }
}

/// What a history showed.
#[derive(Debug, Default, Clone, Copy)]
pub struct Seen {
    pub commands: usize,
    /// Commands both sides refused.
    pub refused: usize,
    /// Commands both sides ran past the time limit of.
    pub timed_out: usize,
    /// The history left a store, which was compared.
    pub compared: Option<Compared>,
}

fn describe(command: Command) -> String {
    match command {
        Command::Build => "build".to_string(),
        Command::Release(how) => ["release"]
            .into_iter()
            .chain(how.args())
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// The old store, through the engine's chain: a copy of `.comline/` whose
/// stamp is taken off and its format assumed, so that the chain runs from the
/// format the store says it is to the one this comline writes, whatever the
/// steps in between are (none, while the format is the first).
pub fn migrate(old_store: &Path) -> Result<(TempDir, Report), String> {
    let project = TempDir::new().unwrap();
    let store = project.path().join(".comline");
    copy_dir(old_store, &store);
    let stamp = store.join("FORMAT_VERSION");
    let from: u32 = fs::read_to_string(&stamp)
        .map_err(|e| format!("the old store has no stamp: {e}"))?
        .trim()
        .parse()
        .map_err(|e| format!("the old store's stamp is not a number: {e}"))?;
    fs::remove_file(&stamp).unwrap();
    let mut engine = Engine::current();
    let report = match engine.migrate(
        project.path(),
        &MigrateOptions {
            assume_format: Some(from),
            restart: false,
        },
        Consent::Command,
    ) {
        Ok(Migrated::Done(report)) => report,
        Ok(Migrated::NothingToDo) => {
            return Err(format!(
                "a store assumed to be format {from} had nothing to migrate"
            ))
        }
        Err(e) => {
            return Err(format!(
                "the engine refused the old store (format {from}): {e:#}"
            ))
        }
    };
    engine
        .verify(project.path())
        .map_err(|e| format!("the migrated store doesn't verify: {e:#}"))?;
    Ok((project, report))
}

/// Both sides build `history`; the old store is migrated and compared with
/// the fresh one. `old` runs a command on the old side, from its number (1
/// first) and the package's directory. The current side is in process, and
/// has no time limit: a thread can't be stopped, and one that was left
/// running would go on writing into the directory the test has moved on from.
pub fn run_with<O: Into<Outcome>>(
    history: &History,
    old: impl Fn(u64, &Path, Command) -> O,
) -> Result<Seen, String> {
    run_with_sources(history, |files| (files.clone(), files), old)
}

/// [`run_with`], with the sources each side is given made from the
/// history's by `sources`: (the old side's, the current core's).
pub fn run_with_sources<O: Into<Outcome>>(
    history: &History,
    sources: impl Fn(Vec<(String, String)>) -> (Vec<(String, String)>, Vec<(String, String)>),
    old: impl Fn(u64, &Path, Command) -> O,
) -> Result<Seen, String> {
    let root = history.root();
    let (mut before, mut after) = (Graph::new(), Graph::new());
    let mut seen = Seen::default();
    for (n, step) in history.steps().into_iter().enumerate() {
        let (old_files, new_files) = sources(step.files);
        before.lay(old_files);
        after.lay(new_files);
        let (had, has): (Outcome, Outcome) = (
            old(n as u64 + 1, &before.package(root), step.command).into(),
            current::run(&after.package(root), step.command).into(),
        );
        seen.commands += 1;
        match (had, has) {
            (Outcome::Accepted, Outcome::Accepted) => {}
            (Outcome::Refused(_), Outcome::Refused(_)) => seen.refused += 1,
            (Outcome::TimedOut, Outcome::TimedOut) => seen.timed_out += 1,
            (had, has) => {
                let said = |outcome: Outcome| match outcome {
                    Outcome::Accepted => "accepted it".to_string(),
                    Outcome::Refused(e) => format!("refused it: {e}"),
                    Outcome::TimedOut => "timed out".to_string(),
                };
                return Err(format!(
                    "command {} (`{}`): the recorded CLI {}\nthe current core {}",
                    n + 1,
                    describe(step.command),
                    said(had),
                    said(has)
                ));
            }
        }
    }

    let (old_store, fresh) = (
        before.package(root).join(".comline"),
        after.package(root).join(".comline"),
    );
    match (compare::has_store(&old_store), compare::has_store(&fresh)) {
        (false, false) => return Ok(seen),
        (true, true) => {}
        (had, has) => {
            return Err(format!(
                "the recorded CLI left {} store, the current core {}",
                if had { "a" } else { "no" },
                if has { "a" } else { "no" }
            ))
        }
    }
    let (migrated, report) = migrate(&old_store)?;
    seen.compared = Some(compare::stores(
        &old_store,
        &migrated.path().join(".comline"),
        &fresh,
        &report,
    )?);
    Ok(seen)
}

/// Both sides, the old one being the recorded CLI, which is given the
/// sources in the names it knows (`legacy`, until core#319).
pub fn run(bin: &Path, home: &Path, history: &History) -> Result<Seen, String> {
    run_with_sources(history, super::legacy::sources, |step, package, command| {
        let mut args = vec!["package"];
        match command {
            Command::Build => args.push("build"),
            Command::Release(how) => {
                args.extend(["release", "--yes"]);
                args.extend(how.args());
            }
        }
        old::comline(bin, home, package, step, &args)
    })
}

#[derive(Debug, Default)]
struct Stats {
    histories: usize,
    commands: usize,
    refused: usize,
    timed_out: usize,
    stores: usize,
    versions: usize,
    releases: usize,
    with_dependencies: usize,
    refused_everything: usize,
}

impl Stats {
    fn add(&mut self, seen: &Seen) {
        self.histories += 1;
        self.commands += seen.commands;
        self.refused += seen.refused;
        self.timed_out += seen.timed_out;
        self.refused_everything += usize::from(seen.refused == seen.commands);
        if let Some(compared) = seen.compared {
            self.stores += 1;
            self.versions += compared.versions;
            self.releases += compared.releases;
            self.with_dependencies += compared.with_dependencies;
        }
    }
}

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(256)
}

/// What a failure may spend on shrinking: every try is a few processes.
const SHRINK_SECONDS: u32 = 600;

#[test]
fn the_recorded_cli_and_the_current_core_write_the_same_store() {
    let Some(bin) = old::binary() else {
        say(&format!(
            "skipped: {BIN} is not set. Set it to the recorded CLI's binary \
             (`core/tests/migrations/fixtures/generate.sh --install-only` prints its path)"
        ));
        return;
    };
    let cases = cases();
    let home = TempDir::new().unwrap();
    let config = ProptestConfig {
        cases,
        // A failure is written as a corpus entry, by a human's hand, and not
        // as a seed next to this file.
        failure_persistence: None,
        max_shrink_time: SHRINK_SECONDS * 1000,
        ..ProptestConfig::default()
    };
    let stats = Mutex::new(Stats::default());
    let started = Instant::now();
    let result = TestRunner::new(config).run(&gen::history(), |history| {
        let seen = run(&bin, home.path(), &history).map_err(TestCaseError::fail)?;
        stats.lock().unwrap().add(&seen);
        Ok(())
    });
    let stats = stats.into_inner().unwrap();
    let seconds = started.elapsed().as_secs_f64();
    say(&format!(
        "{} histories, {seconds:.0}s ({:.2}s each, {:.2}s a command): {stats:#?}",
        stats.histories,
        seconds / stats.histories.max(1) as f64,
        seconds / stats.commands.max(1) as f64
    ));

    match result {
        Ok(()) => {}
        Err(TestError::Fail(reason, history)) => {
            let out = entry::out_dir();
            let written = entry::write_entry(&history, &reason.to_string(), &out);
            panic!(
                "the recorded CLI and the current core disagree.\n\n{reason}\n\nThe shortest history found: {history:?}\n\n\
                 Written as a corpus history, to copy into core/tests/migrations/corpus: {}",
                written.display()
            );
        }
        Err(TestError::Abort(reason)) => panic!("aborted: {reason}"),
    }

    // Not vacuous: stores that were compared, with releases and dependencies
    // in them. Only at a case count where that is a certainty.
    if cases >= 100 {
        assert!(
            stats.stores * 2 >= stats.histories,
            "fewer than half the histories left a store: {stats:#?}"
        );
        assert!(
            stats.releases >= stats.histories / 20,
            "hardly a release was compared: {stats:#?}"
        );
        assert!(
            stats.with_dependencies >= 5,
            "hardly a dependency was compared: {stats:#?}"
        );
        assert!(
            stats.refused >= 1,
            "no command was refused by both: {stats:#?}"
        );
    }
}

#[test]
fn the_environment_is_the_scripts() {
    let script = fs::read_to_string(tests_dir().join("migrations/fixtures/generate.sh")).unwrap();
    for line in [
        format!("epoch_start={}", old::EPOCH_START),
        format!("epoch_step={}", old::EPOCH_STEP),
        format!("USER={}", old::USER),
    ] {
        assert!(
            script.lines().any(|l| l.trim_start().starts_with(&line)),
            "generate.sh doesn't say `{line}`: the differential test fixes the same environment"
        );
    }
}

// ---------- the test's own tests: what it would say to a wrong old side ----------

/// A small history that builds: two packages, a field added, a release, a
/// package that stops depending on the first and one that does again.
fn small() -> History {
    use comline_core_oracle::history::{Action, Edit};
    use comline_core_oracle::spec::{InnerSpec, TyKind, TySpec};
    let field = TySpec {
        kind: TyKind::Bytes { bounded: true },
        pick: 0,
        mark: InnerSpec::Nothing,
    };
    History {
        spec: super::histories::spec().well_written(),
        actions: vec![
            Action::Release(Release::Plain),
            Action::Edit(Edit::AddField {
                pkg: 1,
                schema: 0,
                strukt: 0,
                ty: field,
            }),
            Action::Build,
            Action::Edit(Edit::AddField {
                pkg: 0,
                schema: 0,
                strukt: 0,
                ty: field,
            }),
            Action::Release(Release::Plain),
        ],
    }
}

#[test]
fn the_same_core_on_both_sides_agrees() {
    let seen = run_with(&small(), |_, package, command| {
        current::run(package, command)
    })
    .unwrap();
    let compared = seen.compared.expect("a store");
    assert_eq!(seen.commands, 4);
    assert_eq!(seen.refused, 0, "{seen:?}");
    assert!(
        compared.versions >= 4 && compared.releases == 2 && compared.with_dependencies >= 1,
        "{compared:?}"
    );
}

#[test]
fn an_old_side_that_leaves_out_a_release_is_seen() {
    let error = run_with(&small(), |_, package, command| match command {
        Command::Release(_) => current::run(package, Command::Build),
        build => current::run(package, build),
    })
    .unwrap_err();
    assert!(error.contains("versions"), "{error}");
}

#[test]
fn an_old_side_that_builds_something_else_is_seen() {
    let added = std::cell::Cell::new(false);
    let error = run_with(&small(), |_, package, command| {
        if !added.replace(true) {
            let schema = package.join("src/s0.ids");
            let text = fs::read_to_string(&schema).unwrap();
            fs::write(
                &schema,
                format!("{text}\nstruct Extra {{\n    f0: char[max 8]\n}}\n"),
            )
            .unwrap();
        }
        current::run(package, command)
    })
    .unwrap_err();
    assert!(
        error.contains("differs from what the current core builds"),
        "{error}"
    );
}

#[test]
fn a_command_one_side_refuses_and_the_other_doesnt_is_seen() {
    let error = run_with(&small(), |step, package, command| {
        if step == 2 {
            return Outcome::Refused("refused".into());
        }
        current::run(package, command).into()
    })
    .unwrap_err();
    assert!(
        error.contains("the recorded CLI refused it")
            && error.contains("the current core accepted it"),
        "{error}"
    );
}

#[test]
fn a_command_the_old_side_times_out_on_is_seen() {
    let error = run_with(&small(), |step, package, command| {
        if step == 2 {
            return Outcome::TimedOut;
        }
        current::run(package, command).into()
    })
    .unwrap_err();
    assert!(
        error.contains("the recorded CLI timed out")
            && error.contains("the current core accepted it"),
        "{error}"
    );
}

#[cfg(unix)]
mod limit {
    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::super::old::{run_within, Ended};

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn a_process_that_outlives_its_limit_is_killed_and_timed_out() {
        let started = Instant::now();
        let ended = run_within(&mut sh("exec sleep 30"), Duration::from_millis(200)).unwrap();
        assert!(matches!(ended, Ended::TimedOut));
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "it was waited for: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_process_within_its_limit_says_what_it_said() {
        let ended = run_within(
            &mut sh("echo out; echo err >&2; exit 3"),
            Duration::from_secs(60),
        )
        .unwrap();
        let Ended::Exited(status, said) = ended else {
            panic!("it timed out");
        };
        assert_eq!(status.code(), Some(3));
        assert_eq!(said, "out\nerr\n");
    }

    #[test]
    fn output_larger_than_a_pipe_is_no_reason_to_time_out() {
        let ended = run_within(
            &mut sh("head -c 1000000 /dev/zero | tr '\\0' x"),
            Duration::from_secs(60),
        )
        .unwrap();
        let Ended::Exited(status, said) = ended else {
            panic!("it timed out");
        };
        assert!(status.success());
        assert_eq!(said.len(), 1_000_000);
    }
}

#[test]
fn an_entry_replays_to_the_history_it_was_written_from() {
    let history = small();
    let out = TempDir::new().unwrap();
    let corpus = entry::write_entry(&history, "the CLI said x\nand y", out.path());
    let name = fs::read_dir(corpus.join("histories"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name();
    let dir = corpus.join("histories").join(&name);

    // `generate.sh`'s actions, over the files: `from`, `overlay`, `remove`,
    // and a command is the files it runs on.
    let mut files: BTreeMap<String, String> = BTreeMap::new();
    let mut ran = vec![];
    let read = |dir: &Path| -> Vec<(String, String)> {
        let mut found = vec![];
        fn walk(base: &Path, dir: &Path, found: &mut Vec<(String, String)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(base, &path, found);
                } else {
                    found.push((
                        path.strip_prefix(base)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/"),
                        fs::read_to_string(&path).unwrap(),
                    ));
                }
            }
        }
        walk(dir, dir, &mut found);
        found
    };
    let text = fs::read_to_string(dir.join("history")).unwrap();
    assert!(
        text.contains("#   the CLI said x") && text.contains("#   and y"),
        "{text}"
    );
    for line in text
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
        match verb {
            "from" => files.extend(read(&out.path().join("core/tests").join(rest))),
            "package" => assert_eq!(rest, format!("p{}", history.root())),
            "overlay" => files.extend(read(&dir.join(rest))),
            "remove" => assert!(files.remove(rest).is_some(), "{line}"),
            "build" | "release" => ran.push((line.to_string(), files.clone())),
            other => panic!("{other}"),
        }
    }
    let wanted: Vec<_> = history
        .steps()
        .into_iter()
        .map(|step| {
            (
                describe(step.command),
                step.files.into_iter().collect::<BTreeMap<_, _>>(),
            )
        })
        .collect();
    assert_eq!(ran, wanted);
}
