# Scripted histories

One directory per package of the fixture corpus: `<name>/history`, and next to it the directories its `overlay`
lines name. `fixtures/generate.sh` runs a history as real `comline` commands and keeps the package's `.comline/` as the
store `<name>`. A history file has one action per line; a line that starts with `#` is a comment, and so is a blank line.

| Action | Does |
|---|---|
| `from <dir>` | the working tree becomes a copy of `core/tests/<dir>` at the format's `SOURCES_REV` (see below): a source package of the corpus (`migrations/corpus/...`) or of `core/tests/fixtures/packages` |
| `package <dir>` | the package inside the tree that the commands run in, when the tree holds several that depend on each other (default `.`) |
| `id <dir> <id>` | adds `id = "<id>"` (32 lowercase hex digits) to `<dir>/config.idp`: a build writes a random one into a package that has none, and the sources are never edited |
| `overlay <dir>` | copies `<name>/<dir>/` over the working tree, adding and replacing files |
| `remove <path>` | deletes a file or directory of the working tree |
| `build` | `comline package build` |
| `release [args]` | `comline package release --yes [args]` |
| `mark <name>` | remembers the head, `.comline/refs/heads/main` |
| `rewind <name>` | puts a remembered head back as the head: the other branch of a merge |
| `reconcile <name>` | `comline package build --reconcile <the remembered head>`: the history two Git branches leave after a merge, with the head the conflict dropped put back beside the current one |

Every `build`, `release` and `reconcile` has its own `SOURCE_DATE_EPOCH`, an hour after the one before, so two commits
of a history never share a timestamp and the same history always writes the same bytes.

A source of the corpus is edited only to follow a change of core's syntax (as core#341 moved the wire keys), and
otherwise only added to; a history changes a package with `overlay` and `remove`. The current core's tests (the golden
fresh builds) build the sources as they are now, in today's syntax. A history doesn't: `generate.sh` reads its `from`
sources from git at the revision `fixtures/SOURCES_REV` records for the format (a commit that has them as they were then),
which is what that format's CLI read, so `--check` regenerates the committed stores byte for byte. A history's own
`overlay` directories are read as they are, and so are edited only when the stores are recorded again.

The differential test (`differential/`) writes a history it found a disagreement on in this format, for a human to commit:
the first graph as a source under `corpus/<name>/`, and `histories/<name>/history` with an `overlay` of the files each edit
changed. It writes it under `COMLINE_DIFFERENTIAL_OUT` (never into this directory) and prints where.
