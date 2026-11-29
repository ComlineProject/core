// The histories of `core/oracle`: what a step is, what an edit does and what
// it leaves alone. The oracle crate is outside the workspace, so nothing runs
// its own tests: these do.

use comline_core_oracle::history::*;
use comline_core_oracle::model::Handshake;
use comline_core_oracle::spec::*;

pub fn spec() -> Spec {
    let field = TySpec {
        kind: TyKind::Str { bounded: true },
        pick: 1,
        mark: InnerSpec::Nothing,
    };
    let schema = SchemaSpec {
        structs: vec![StructSpec {
            max_depth: false,
            fields: vec![field],
            mark: InnerSpec::Nothing,
        }],
        protocols: vec![ProtocolSpec {
            handshake: Handshake::Default,
            marker: AckSpec::Auto,
            args: vec![field],
            mark: InnerSpec::Nothing,
        }],
    };
    let package = PackageSpec {
        gate: true,
        handshake: Handshake::Default,
        unverified: AckSpec::Nothing,
        schemas: vec![schema],
        deps: vec![],
    };
    Spec {
        packages: vec![package.clone(), package],
        change: None,
    }
}

fn fields_of(step: &Step, file: &str) -> usize {
    let (_, text) = step.files.iter().find(|(path, _)| path == file).unwrap();
    text.lines()
        .filter(|line| line.starts_with("    f") && line.as_bytes()[5].is_ascii_digit())
        .count()
}

#[test]
fn a_history_is_a_build_of_its_graph_then_a_step_for_each_command() {
    let field = TySpec {
        kind: TyKind::Bytes { bounded: true },
        pick: 0,
        mark: InnerSpec::Nothing,
    };
    let history = History {
        spec: spec(),
        actions: vec![
            Action::Edit(Edit::AddField {
                pkg: 1,
                schema: 0,
                strukt: 0,
                ty: field,
            }),
            Action::Edit(Edit::AddField {
                pkg: 1,
                schema: 0,
                strukt: 0,
                ty: field,
            }),
            Action::Release(Release::Plain),
            Action::Build,
        ],
    };
    assert_eq!(history.root(), 1);
    let steps = history.steps();
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[0].command, Command::Build);
    assert_eq!(steps[1].command, Command::Release(Release::Plain));
    assert_eq!(steps[2].command, Command::Build);
    assert_eq!(fields_of(&steps[0], "p1/src/s0.ids"), 1);
    assert_eq!(
        fields_of(&steps[1], "p1/src/s0.ids"),
        3,
        "both edits are in the files the release runs on"
    );
    assert_eq!(fields_of(&steps[2], "p1/src/s0.ids"), 3);
    for step in &steps {
        for (path, text) in &step.files {
            assert!(
                !path.ends_with("config.idp") || text.contains("id = \""),
                "{path} has an id"
            );
        }
    }
}

#[test]
fn an_edit_that_names_nothing_changes_nothing() {
    let base = spec().well_written();
    for edit in [
        // The last field and the last protocol stay, and the first package
        // has no dependencies to remove.
        Edit::RemoveField {
            pkg: 0,
            schema: 0,
            strukt: 0,
            field: 0,
        },
        Edit::RemoveProtocol {
            pkg: 0,
            schema: 0,
            protocol: 0,
        },
        Edit::RemoveDependency { pkg: 0, dep: 3 },
    ] {
        assert_eq!(base.edited(&edit).model(), base.model(), "{edit:?}");
    }
}

#[test]
fn a_bound_is_taken_away_where_there_is_one_and_never_invented_for_a_struct() {
    let base = spec().well_written();
    // Picks are reduced modulo what there is: field 9 of 1 is field 0.
    let taken = base.edited(&Edit::SetBound {
        pkg: 0,
        schema: 9,
        strukt: 9,
        field: 9,
        bounded: false,
    });
    assert!(taken.model().files()[1].1.contains("f0: string"));
    let mut listed = base.clone();
    listed.packages[0].schemas[0].structs[0].fields[0].kind = TyKind::Struct { array: true };
    let same = listed.edited(&Edit::SetBound {
        pkg: 0,
        schema: 0,
        strukt: 0,
        field: 0,
        bounded: false,
    });
    assert_eq!(
        same.packages[0].schemas[0].structs[0].fields,
        listed.packages[0].schemas[0].structs[0].fields
    );
}

#[test]
fn a_dependency_is_added_to_and_removed_from_a_package_s_config() {
    let base = spec().well_written();
    let dep = DepSpec {
        on: 0,
        accepts: vec![],
        reversed: false,
    };
    let config = |spec: &Spec| {
        spec.model()
            .files()
            .into_iter()
            .find(|(path, _)| path == "p1/config.idp")
            .unwrap()
            .1
    };
    // The last package depends on a lower one whether it says so or not.
    assert!(config(&base).contains("path = \"../p0\""));
    let two = base.edited(&Edit::AddDependency { pkg: 1, dep });
    assert_eq!(two.packages[1].deps.len(), 1);
    assert_eq!(
        two.edited(&Edit::RemoveDependency { pkg: 1, dep: 0 })
            .packages[1]
            .deps
            .len(),
        0
    );
}

#[test]
fn a_release_names_the_arguments_comline_takes() {
    assert_eq!(Release::Plain.args(), Vec::<&str>::new());
    assert_eq!(
        Release::Raise(Level::Minor).args(),
        ["--raise", "minor", "--reason", "because"]
    );
    assert_eq!(Release::Stable.args(), ["1.0"]);
}

#[test]
fn every_history_the_strategy_draws_renders() {
    use comline_core_oracle::gen;
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};

    TestRunner::new(Config {
        cases: 256,
        failure_persistence: None,
        ..Config::default()
    })
    .run(&gen::history(), |history| {
        let steps = history.steps();
        prop_assert!(!steps.is_empty() && steps[0].command == Command::Build);
        prop_assert!(steps.iter().all(|step| !step.files.is_empty()));
        prop_assert!(steps.len() <= history.actions.len() + 1);
        Ok(())
    })
    .unwrap();
}

#[test]
fn every_history_the_fuzzer_draws_renders() {
    use arbitrary::{Arbitrary, Unstructured};

    let mut seed = 0x9e37_79b9_u32;
    let mut drawn = 0;
    for round in 0..300usize {
        // Bytes of every kind: nothing, ascending, and pseudo-random.
        let data: Vec<u8> = (0..(round % 64) * 16)
            .map(|i| match round % 3 {
                0 => 0,
                1 => i as u8,
                _ => {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8
                }
            })
            .collect();
        if let Ok(history) = History::arbitrary(&mut Unstructured::new(&data)) {
            assert!(history.root() < history.spec.packages.len());
            assert_eq!(history.steps()[0].command, Command::Build);
            drawn += 1;
        }
    }
    assert!(drawn > 100, "only {drawn} histories came out of the bytes");
}
