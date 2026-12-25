# Fuzzing the parsers and the compiler

[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets for what reads
user input: the `.ids` schema parser, the schema compiler behind it, and the
`config.idp` parser and interpreter, the guarantee-safety oracle, and the IR migration engine. This crate is
outside the workspace and needs nightly.

```sh
core/fuzz/seed-corpus.sh
cargo +nightly fuzz run --fuzz-dir core/fuzz ids_parse -- -dict=core/fuzz/ids.dict -max_len=1024
```

## Targets

The parsing targets take any bytes, skip those that aren't UTF-8 (every reader
takes `&str`), and check two things:

- **It never panics, overflows the stack or runs out of memory.**
- **A refusal is a diagnostic with a span:** the input gets at least one
  diagnostic back, and each one points inside it, on character boundaries,
  so the CLI and the language server can show where. `src/lib.rs` has the
  check.

| Target | What it runs |
|---|---|
| `ids_parse` | `schema::idl::parse::parse_schema`: the parser, the depth and integer-range checks, and the typed document. |
| `ids_compile` | `parse_schema`, then `IncrementalInterpreter::check_and_from_declarations` on what parses: aliases, bounds and settings checked, the frozen units built. |
| `idp_parse` | `package::config::idl::parse::parse_config` (what `ProjectInterpreter::from_config_source` calls: the syntax and value depth checks, then the parser), then `interpret_context` on what parses. |
| `unverified_oracle` | A graph of packages drawn from the bytes, built with `compile_package` and checked against an oracle (below). |
| `store_migrate` | A blob of a store of a real IR format, from arbitrary bytes or from a value of the frozen types, through the codec and the migration engine's chain (below). |

### `unverified_oracle`

The one target whose input isn't text: the bytes are read as a package graph
(`core/oracle`'s `Spec`: one to three packages, their schemas, structs and
protocols, handshakes, `@unverified` markers, the package's own `unverified`,
each consumer's `accept_unverified`, and an upstream change between two
builds). It writes the graph as `config.idp` and `.ids` files, builds the root
the way `comline package build` does, and checks the guarantee-safety invariant
(core#223): the build succeeds exactly when the oracle, working from the rules
alone, says every guarantee given up anywhere a protocol reaches was
acknowledged and accepted, and then each protocol's frozen given-up set is the
oracle's. It is the same check as the property test in
`tests/package/unverified_oracle.rs`; the graph, the oracle and the
`harness.rs` that builds with core are shared. A finding prints the graph as
its files. The oracle (`core/oracle`) has no dependency on `comline-core`; it
is its own small crate because the test and this target are in different
crates, and both need it without it needing core.

### `store_migrate`

The IR migration engine (core#268, `docs/proposals/ir-migrations/proof.md`).
The first byte of the input picks the kind of blob a version holds (`store::ROLES`: a
frozen unit, the config, `docs`, `facts`, `unknown`, `produced_by`, a dependency's
`dependency_configs` and `manifest`, a blob no role knows) and the form, in its high bit:

- **Arbitrary bytes** as that blob. They never panic, and the format's decoder refuses them
  exactly when the codec does. When they decode, the version goes through the engine as the
  only version of a store that lost its stamp (so the chain runs, from format 3 now),
  and the result has to be a store that verifies, whose version encodes and decodes and whose
  every step's witness holds (the engine refuses a migration that doesn't). With no step
  yet, the result is the same bytes.
- **A value of the frozen types**, drawn from the rest of the input with `Arbitrary` (the
  `arbitrary` feature of `comline-ir-formats`, which no release build carries). It has to encode and
  decode back to itself, and then goes the same way: totality over the whole format and not over
  what a build happens to write. A configuration value is drawn only up to `MAX_VALUE_DEPTH`
  dictionaries (64, core#312): past it a value is refused by both parsers and by the encoders, so it
  is not part of the format. The bytes form has no such bound.

Only the real formats are reachable from here, format 3 now; a format that becomes the target needs
its codec in `src/store.rs`, and the target fails until it has it. The formats that exist in the
test tree only (`tests/migrations/proof`) are out of reach, and are proved by the harness with their
own steps.

`ids.dict` and `idp.dict` hold each grammar's tokens, so the fuzzer can write
keywords instead of finding them a byte at a time.

## Seeds

`seed-corpus.sh` copies the repo's own `.ids` and `.idp` files (std, the test
fixtures, the examples) into `corpus/<target>/`, and `seeds/store_migrate/` into
`corpus/store_migrate/`. The corpus isn't committed; those seeds are: one file for
each distinct blob (under 1000 bytes) of the stores the CLI builds from the fixture histories
(`tests/migrations/fixtures/generate.sh`, the only thing that builds a store), the role's index and
then the blob. They are extracted from those stores and nothing here builds one: `store_seeds` only
reads stores. The stores are committed (`core/tests/migrations/stores/format-N/`, written by
`generate.sh`), and the seeds are extracted from there. Format 3 is frozen, so they don't go stale;
to regenerate them, or to add a format's:

```sh
bash core/tests/migrations/fixtures/generate.sh     # writes core/tests/migrations/stores/format-N/
cargo run --manifest-path core/fuzz/Cargo.toml --bin store_seeds -- \
    core/tests/migrations/stores/format-3 core/fuzz/seeds/store_migrate
```

(Each argument but the last is a store, or a directory of stores: a `stores/format-N/`, or a
`COMLINE_FIXTURES_KEEP` scratch output.)

`cargo test --manifest-path core/fuzz/Cargo.toml --lib` runs every seed through the chain
without nightly.

## CI

[`.github/workflows/fuzz.yml`](../../.github/workflows/fuzz.yml):

- **A pull request that touches the compiler:** each target runs for 60
  seconds, seeded from the repo (`unverified_oracle` needs no seed or
  dictionary).
- **A push to `master` that touches it, nightly, and by hand:** each target
  runs for 10 minutes on a corpus cached between runs, with a process on every
  core (`-fork=N`). A failure uploads the crash and opens an issue titled after
  the target, unless one with that title is already open. It doesn't block
  anyone's pull request.

Every run writes `core.fuzz.json` (seconds, executions, corpus and findings
per target) with langsframew's `report-fuzz` action. A push to `master`, or a
manual run there, also publishes it to the `reports` branch, where the
[Observatory](https://comlineproject.github.io/observatory/) charts it. The
nightly run doesn't, so each version there is a change to the code.

Inputs stop at 1 KiB (`-max_len=1024`). Under the address sanitizer the
parser costs about a millisecond per kilobyte, and what it gets wrong shows
up in short inputs.

## A finding

1. Reproduce it: `cargo +nightly fuzz run --fuzz-dir core/fuzz <target> artifacts/<target>/crash-…`.
2. Minimise it: `cargo +nightly fuzz tmin --fuzz-dir core/fuzz <target> artifacts/<target>/crash-…`.
3. Fix it, and add the minimised input as a regression test next to the code
   it broke, as a plain `#[test]`, so it runs on every platform without
   nightly.
