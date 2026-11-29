// The old side: the `comline` binary at the revision CLI_REV records, run as a
// process over the rendered package. The only exchange is the file system: the
// package's sources go in, its `.comline/` is read back.
//
// The environment is the one `fixtures/generate.sh` fixes: the author is
// `USER`, the timestamp of each command is its own `SOURCE_DATE_EPOCH`, an hour
// after the one before, and the package's `id` is in the sources already. The
// constants below are that script's, and `the_environment_is_the_scripts`
// reads them out of it.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use super::run::Outcome;

pub const USER: &str = "comline-fixtures";
pub const EPOCH_START: u64 = 1_700_000_000;
pub const EPOCH_STEP: u64 = 3_600;

/// What each command of the recorded CLI may take. A command takes about
/// 0.06 s; a command that takes this long has hung, and is killed and
/// recorded as an outcome of its own, `Outcome::TimedOut`.
pub const LIMIT: Duration = Duration::from_secs(60);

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

/// How a process ended within its limit.
pub enum Ended {
    /// It exited, with what it wrote to stdout and then stderr.
    Exited(ExitStatus, String),
    /// It ran past the limit, and was killed.
    TimedOut,
}

/// Run `command`, and kill it when it has run for `limit`. Its output goes to
/// files, and not to pipes, so that nothing has to read it while it runs: no
/// thread is started, and none is left behind when the process is killed.
pub fn run_within(command: &mut Command, limit: Duration) -> std::io::Result<Ended> {
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(Ended::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let read = |file: &mut File| -> std::io::Result<String> {
        let mut bytes = vec![];
        file.seek(SeekFrom::Start(0))?;
        file.read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    Ok(Ended::Exited(
        status,
        read(&mut stdout)? + &read(&mut stderr)?,
    ))
}

/// `comline <args>` on the package in `package`, as the script would run it
/// as its `step`th command (from 1). A refusal is what the CLI said; a
/// command that takes longer than `LIMIT` has timed out.
pub fn comline(bin: &Path, home: &Path, package: &Path, step: u64, args: &[&str]) -> Outcome {
    comline_within(bin, home, package, step, args, LIMIT)
}

/// `comline`, with a limit of its own.
pub fn comline_within(
    bin: &Path,
    home: &Path,
    package: &Path,
    step: u64,
    args: &[&str],
    limit: Duration,
) -> Outcome {
    let mut command = Command::new(bin);
    command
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
        );
    match run_within(&mut command, limit)
        .unwrap_or_else(|e| panic!("can't run {}: {e}", bin.display()))
    {
        Ended::TimedOut => Outcome::TimedOut,
        Ended::Exited(status, _) if status.success() => Outcome::Accepted,
        Ended::Exited(status, said) => {
            Outcome::Refused(format!("comline {} ({status}): {said}", args.join(" ")))
        }
    }
}
