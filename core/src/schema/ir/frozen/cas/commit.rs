// Commit creation utilities for CAS

use crate::package::build::cas::objects::Commit;
use crate::package::build::cas::Hash;
use eyre::{bail, Result};
use std::time::{SystemTime, UNIX_EPOCH};

/// The environment variable that fixes the timestamp of a commit, the one
/// the reproducible-builds specification names: seconds since the Unix
/// epoch, in decimal.
pub const SOURCE_DATE_EPOCH: &str = "SOURCE_DATE_EPOCH";

/// Create a commit for a schema version
pub fn create_commit(
    tree_hash: Hash,
    parent: Option<Hash>,
    version: &str,
    message: &str,
) -> Result<Commit> {
    Ok(Commit::new(
        tree_hash,
        parent.into_iter().collect(),
        get_author(),
        get_timestamp()?,
        message.to_string(),
        version.to_string(),
    ))
}

/// Create an initial commit (no parent)
pub fn create_initial_commit(tree_hash: Hash, version: &str) -> Result<Commit> {
    create_commit(tree_hash, None, version, "Initial commit")
}

/// Create a commit with a parent (version bump)
pub fn create_version_commit(
    tree_hash: Hash,
    parent_hash: Hash,
    version: &str,
    message: &str,
) -> Result<Commit> {
    create_commit(tree_hash, Some(parent_hash), version, message)
}

/// Get the current user as commit author
fn get_author() -> String {
    // Use whoami crate if available, otherwise default
    #[cfg(feature = "whoami")]
    {
        whoami::username()
    }
    #[cfg(not(feature = "whoami"))]
    {
        std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "unknown".to_string())
    }
}

/// The Unix timestamp a new commit gets.
///
/// `SOURCE_DATE_EPOCH`, when it is set, so that building the same history
/// twice gives the same bytes; the clock otherwise. A value that is set but
/// is not a non-negative decimal integer is an error and not a fall back to
/// the clock: the reproducible-builds specification says to fail, because a
/// build that silently reads the clock is the one a typo makes unreproducible.
pub fn get_timestamp() -> Result<i64> {
    match std::env::var(SOURCE_DATE_EPOCH) {
        Ok(value) => parse_source_date_epoch(&value),
        Err(std::env::VarError::NotUnicode(_)) => {
            bail!("{SOURCE_DATE_EPOCH} is set but is not text; it should be a number of seconds")
        }
        Err(std::env::VarError::NotPresent) => Ok(SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("Time went backwards")
            .as_secs() as i64),
    }
}

/// The value of `SOURCE_DATE_EPOCH`: ASCII digits only, so no sign, no
/// fraction and no blanks, and a count of seconds that fits a timestamp.
pub fn parse_source_date_epoch(value: &str) -> Result<i64> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        bail!(
            "{SOURCE_DATE_EPOCH} is '{value}', but it should be a whole number of seconds since \
             the Unix epoch, like the output of `date +%s`; unset it to use the clock"
        );
    }
    match value.parse::<i64>() {
        Ok(seconds) => Ok(seconds),
        Err(_) => bail!("{SOURCE_DATE_EPOCH} is '{value}', which is too large for a timestamp"),
    }
}
