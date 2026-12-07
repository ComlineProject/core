// The differential test of the IR migrations (core#268, step 1.6; proof.md,
// "Differential property tests"). Fixtures are fixed histories; this draws
// random ones.
//
// A history is a graph of packages (`core/oracle`: schemas, types, protocols,
// handshakes, dependencies) and the edits, builds and releases made to it. It
// is rendered to sources and run twice:
//
//   old      the `comline` binary at the revision CLI_REV records, as a process
//            (`old`): the only exchange is the file system
//   current  the core this test is linked with, in process (`current`)
//
// The old store goes through the engine's chain to the format this comline
// writes (`migrate`: with the store's stamp taken off and its format assumed,
// so that the chain runs even where it has no step, as it will when format 4
// adds one), and the result is compared with what the current core built
// (`compare`, as proof.md's "What is compared" says). Format 3 is current and
// has no step into it, so the chain is empty and the test says: what the
// recorded CLI writes is what the current core writes. The commit's author,
// time and hash are not compared.
//
// The binary is `COMLINE_DIFFERENTIAL_BIN` (`generate.sh --install-only`
// prints its path); without it the test is skipped with a notice, so that a
// plain `cargo test` needs no network. Cases are 256, or `PROPTEST_CASES`: the
// pull request job runs fewer, the nightly more. A failure is shrunk (for no
// more than `SHRINK_SECONDS`, each try being a few processes) and written as a
// new corpus history (`entry`), at a path it prints, for a human to commit.

mod histories;
mod legacy;

#[cfg(feature = "deps")]
mod compare;
#[cfg(feature = "deps")]
mod current;
#[cfg(feature = "deps")]
mod entry;
#[cfg(feature = "deps")]
mod old;
#[cfg(feature = "deps")]
mod run;
