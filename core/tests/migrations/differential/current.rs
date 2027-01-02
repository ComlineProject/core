// The current side: the core the test is linked with builds the same history
// in process, with what the CLI does for the same commands (`comline package
// build` is `build`, and `comline package release` is a `build` and then a
// `release`).
// Its commits carry the real author and time, which nothing compares.

use std::path::Path;

use comline_core::package::build::{build, release, ReleaseRequest, VersionBump};
use comline_core_oracle::history::{Command, Level, Release};

fn bump(level: Level) -> VersionBump {
    match level {
        Level::Patch => VersionBump::Patch,
        Level::Minor => VersionBump::Minor,
        Level::Major => VersionBump::Major,
    }
}

fn request(how: Release) -> ReleaseRequest {
    match how {
        Release::Plain => ReleaseRequest::default(),
        Release::Raise(level) => ReleaseRequest {
            raise: Some(bump(level)),
            reason: Some("because".into()),
            stable: false,
        },
        Release::Stable => ReleaseRequest {
            stable: true,
            ..ReleaseRequest::default()
        },
    }
}

/// `command` on the package in `package`. The error is what core said.
pub fn run(package: &Path, command: Command) -> Result<(), String> {
    let failed = |e: eyre::Report| format!("{e:#}");
    build(package).map_err(failed)?;
    if let Command::Release(how) = command {
        release(package, &request(how)).map_err(failed)?;
    }
    Ok(())
}
