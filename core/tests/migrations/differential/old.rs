// The old side: the `comline` binary at the revision CLI_REV records, run as a
// process over the rendered package. The only exchange is the file system: the
// package's sources go in, its `.comline/` is read back.
//
// The environment is the one `fixtures/generate.sh` fixes: the author is
// `USER`, the timestamp of each command is its own `SOURCE_DATE_EPOCH`, an hour
// after the one before, and the package's `id` is in the sources already. The
// constants below are that script's, and `the_environment_is_the_scripts`
// reads them out of it.

use std::path::{Path, PathBuf};
use std::process::Command;

pub const USER: &str = "comline-fixtures";
pub const EPOCH_START: u64 = 1_700_000_000;
pub const EPOCH_STEP: u64 = 3_600;

/// The binary the test runs, from `COMLINE_DIFFERENTIAL_BIN`; none, and the
/// test is skipped. One that is named and isn't there is an error: a job
/// that installs the binary and misnames it must not pass by skipping.
pub fn binary() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os(super::run::BIN)?);
    assert!(
        path.is_file(),
        "{}={} is not a file; `generate.sh --install-only` prints the path of the recorded CLI",
        super::run::BIN,
        path.display()
    );
    Some(path)
}

/// `comline <args>` on the package in `package`, as the script would run it
/// as its `step`th command (from 1). The error is what the CLI said.
pub fn comline(
    bin: &Path,
    home: &Path,
    package: &Path,
    step: u64,
    args: &[&str],
) -> Result<(), String> {
    let output = Command::new(bin)
        .arg("--plain")
        .arg("--path")
        .arg(package)
        .args(args)
        .env_remove("USERNAME")
        .env_remove("LOGNAME")
        .env("USER", USER)
        .env("HOME", home)
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .env("NO_COLOR", "1")
        .env(
            "SOURCE_DATE_EPOCH",
            (EPOCH_START + EPOCH_STEP * step).to_string(),
        )
        .output()
        .unwrap_or_else(|e| panic!("can't run {}: {e}", bin.display()));
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "comline {} ({}): {}{}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}
