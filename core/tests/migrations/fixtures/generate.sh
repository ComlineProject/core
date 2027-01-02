#!/usr/bin/env bash
# Builds the migration fixtures' stores with the CLI (core#268, "Regenerating"
# in docs proposals/ir-migrations/proof.md), and proves that doing it again
# gives the same bytes.
#
#   generate.sh [--format N]       # write stores/format-N/ and its PRODUCED_BY
#   generate.sh ... --only NAME    # (generate, --self-check) only that history,
#                                  # while writing one
#   generate.sh --check            # regenerate every committed format into a
#                                  # temporary directory and diff it, byte for
#                                  # byte, against the committed stores
#   generate.sh --self-check [--format N]
#                                  # generate twice in two directories and
#                                  # diff: reproducibility, before and
#                                  # without a committed store
#   generate.sh --install-only [--format N]
#                                  # install the CLI of the format (the
#                                  # newest recorded one by default), if it
#                                  # isn't in the cache, and print the path
#                                  # of its binary: for the differential
#                                  # test (core/tests/migrations/
#                                  # differential), which runs it itself
#
# A format's directory also holds golden-pins.json: the pin `comline deps pin`
# writes for each path dependency of the histories' sources (the packages they
# declare, in the package that depends on it), by the same CLI. --check and
# --self-check cover it with the stores.
#
# After an `overlay` a config.idp it replaced has to carry its package's `id`:
# a build of one without writes a random id, and the store would not be the
# same twice. The script fails on an overlay whose config.idp has none.
#
# Nothing in core builds a store except this script, and only its CI job
# (.github/workflows/migration-fixtures.yml) runs it. It installs `comline`
# at the revision CLI_REV records for the format, with that revision's
# lockfile (`cargo install --locked`) and under the toolchain that revision's
# rust-toolchain.toml names (installed with rustup when it is missing; a
# revision without the file is an error), and runs each scripted history in
# corpus/histories/ as real commands. A format's CLI revision is the one
# whose lockfile pins the core that wrote that format. CLI_REV also names the
# generator that CLI needs to build a package that declares a language, which
# the script installs by its version and hash.
#
# --check installs the CLI of every format CLI_REV records, even one with no
# committed store, which it then says has nothing to compare: a revision or a
# crate that can't be installed any more shows up before a store is
# committed. CI's weekly run doesn't restore the cache of installs, so a
# yanked crate or a vanished revision can't hide behind it.
#
# A history's `from` sources are read from git, at the core revision
# SOURCES_REV records for the format (the commit that committed its stores),
# not from the working tree: the corpus sources follow core's current syntax,
# which the format's CLI may not parse (core#341 renamed the wire keys), and
# at that revision they are what it read. The revision is fetched when the
# checkout doesn't have it (CI's is shallow). A format with no line there, one
# being written now, reads the working tree.
#
# Core's only inputs besides the sources are the commit's author and its
# timestamp: the author is set here (USER) and the timestamp is
# SOURCE_DATE_EPOCH, one hour later for every action of a history, so a
# store is a function of the history and the CLI. A history's package has
# to carry an `id` (a build without one writes a random one); `id` in a
# history adds it. Nothing here runs `comline new`.
#
# COMLINE_BIN=<path> uses that binary instead of installing one, for
# --self-check only: a binary built from a branch that isn't a recorded
# revision. COMLINE_FIXTURES_CACHE is where installs are kept (one directory
# per CLI revision); CI caches it. COMLINE_FIXTURES_KEEP=1 keeps the scratch
# directory, with each history's log of commands and output, and says where.
#
# The history format is documented in corpus/histories/README.md.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
tests="$(cd "$here/../.." && pwd)"
corpus="$here/../corpus"
histories="$corpus/histories"
stores="$here/../stores"
cli_repo="https://github.com/ComlineProject/cli"
cache="${COMLINE_FIXTURES_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/comline-fixtures}"

# The first commit's timestamp, 2023-11-14T22:13:20Z, and the step between
# the actions of a history.
epoch_start=1700000000
epoch_step=3600

die() {
  echo "generate.sh: $*" >&2
  exit 1
}

usage() {
  sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'
  exit "${1:-2}"
}

# The recorded CLI revisions, as `<format> <revision>` lines.
recorded() {
  grep -v '^[[:space:]]*\(#\|$\)' "$here/CLI_REV" || true
}

rev_of() {
  local format="$1" rev
  rev="$(recorded | awk -v f="$format" '$1 == f { print $2 }')"
  [[ -n "$rev" ]] || die "no CLI revision is recorded for format $format in CLI_REV"
  [[ "$rev" =~ ^[0-9a-f]{40}$ ]] || die "CLI_REV: '$rev' is not a full commit hash"
  echo "$rev"
}

last_format() {
  local format
  format="$(recorded | awk '{ print $1 }' | sort -n | tail -n 1)"
  [[ -n "$format" ]] || die "CLI_REV records no revision yet: add a '<format> <revision>' line"
  echo "$format"
}

sha256() {
  if command -v sha256sum >/dev/null; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

# Install `comline` at the revision recorded for the format, once per
# revision, and print the path of the binary.
cli_binary() {
  local format="$1" rev root
  if [[ -n "${COMLINE_BIN:-}" ]]; then
    [[ -x "$COMLINE_BIN" ]] || die "COMLINE_BIN=$COMLINE_BIN is not an executable"
    echo "$COMLINE_BIN"
    return
  fi
  rev="$(rev_of "$format")"
  root="$cache/cli-$rev"
  if [[ ! -x "$root/bin/comline" ]]; then
    local raw="https://raw.githubusercontent.com/ComlineProject/cli/$rev" channel
    rm -rf "$root.partial"
    mkdir -p "$root.partial"
    # The CLI's own toolchain, and not core's: its lockfile was made with it.
    curl --fail --silent --show-error --location "$raw/rust-toolchain.toml" -o "$root.partial/rust-toolchain.toml" \
      || die "CLI $rev has no rust-toolchain.toml to say which toolchain installs it"
    channel="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$root.partial/rust-toolchain.toml")"
    [[ -n "$channel" ]] || die "CLI $rev: rust-toolchain.toml names no channel"
    curl --fail --silent --show-error --location "$raw/Cargo.lock" -o "$root.partial/Cargo.lock" \
      || die "CLI $rev has no Cargo.lock: it can't be installed with --locked"
    if ! RUSTUP_TOOLCHAIN="$channel" rustc --version > /dev/null 2>&1; then
      echo "installing the toolchain $channel" >&2
      rustup toolchain install "$channel" --profile minimal >&2
    fi
    echo "installing comline at $rev with $channel" >&2
    RUSTUP_TOOLCHAIN="$channel" cargo install --git "$cli_repo" --rev "$rev" --locked --root "$root.partial" comline >&2
    RUSTUP_TOOLCHAIN="$channel" rustc --version > "$root.partial/TOOLCHAIN"
    rm -rf "$root"
    mv "$root.partial" "$root"
  fi
  echo "$root/bin/comline"
}

# The generator CLI_REV records for the format, `<name> <version> <hash>`, if
# it does.
generator_of() {
  recorded | awk -v f="$1" '$1 == f && NF > 2 { print $3, $4, $5 }'
}

# The directory of the components the format's CLI builds with, where the
# generator CLI_REV records is installed, once. It is a directory of its own,
# and not the user's, so that no other installed generator is used.
components_of() {
  local format="$1" name version hash dir bin
  read -r name version hash <<< "$(generator_of "$format")"
  if [[ -z "$name" ]]; then
    mkdir -p "$scratch/no-components"
    echo "$scratch/no-components"
    return
  fi
  [[ "$hash" =~ ^blake3:[0-9a-f]{64}$ ]] || die "CLI_REV: '$hash' is not the hash of a generator"
  dir="$cache/components-${hash#blake3:}"
  if [[ ! -d "$dir" ]]; then
    bin="$(cli_binary "$format")"
    rm -rf "$dir.partial"
    mkdir -p "$dir.partial" "$scratch/home"
    HOME="$scratch/home" COMLINE_COMPONENTS="$dir.partial" \
      "$bin" --plain component add "$name" --version "$version" --hash "$hash" >&2 \
      || die "$name $version can't be installed"
    mv "$dir.partial" "$dir"
  fi
  echo "$dir"
}

# The core revision a binary links: `comline --version` says.
core_rev() {
  "$1" --version | sed -n 's/^core-rev: //p'
}

# Where a history's `from` sources are read: core/tests at the revision
# SOURCES_REV records for the format, from git, and not the working tree. The
# corpus sources follow core's current syntax, which an older CLI can't parse;
# at that revision they are what it read when the committed stores were
# written. A format SOURCES_REV has no line for reads the working tree, as do
# runs with COMLINE_BIN (a binary built from a branch, --self-check only).
# Sets `sources`.
use_sources_of() {
  local format="$1" rev repo
  rev="$(grep -v '^[[:space:]]*\(#\|$\)' "$here/SOURCES_REV" 2>/dev/null | awk -v f="$format" '$1 == f { print $2 }')"
  if [[ -n "${COMLINE_BIN:-}" || -z "$rev" ]]; then
    sources="$tests"
    return
  fi
  [[ "$rev" =~ ^[0-9a-f]{40}$ ]] || die "SOURCES_REV: '$rev' is not a full commit hash"
  sources="$scratch/sources-$rev/core/tests"
  [[ -d "$sources" ]] && return
  repo="$(git -C "$here" rev-parse --show-toplevel)"
  if ! git -C "$repo" cat-file -e "$rev^{commit}" 2>/dev/null; then
    echo "fetching core $rev for the sources format $format's histories read" >&2
    git -C "$repo" fetch --quiet --no-tags --depth=1 origin "$rev" \
      || die "core $rev (SOURCES_REV, format $format) can't be fetched: the histories' sources are read from it"
  fi
  mkdir -p "$scratch/sources-$rev"
  git -C "$repo" archive "$rev" core/tests | tar -x -C "$scratch/sources-$rev"
}

# The directory a `from` reads.
source_dir() {
  echo "$sources/$1"
}

# Add `id = "<id>"` after the `congregation` line of a package's config.idp.
add_id() {
  local config="$1" id="$2"
  [[ "$id" =~ ^[0-9a-f]{32}$ ]] || die "an id is 32 lowercase hex digits, not '$id'"
  [[ -f "$config" ]] || die "no $config to give an id"
  ! has_id "$config" || die "$config has an id already"
  awk -v id="$id" '{ print } !done && /^congregation[ \t]/ { print "id = \"" id "\""; done = 1 }
    END { if (!done) exit 1 }' "$config" > "$config.new" || die "$config has no congregation line"
  mv "$config.new" "$config"
}

# Whether a config.idp carries an `id`.
has_id() {
  grep -q '^[[:space:]]*id[[:space:]]*=' "$1"
}

# A path a history names stays inside the working tree.
inside() {
  case "$1" in
    /* | .. | ../* | */.. | */../*) die "history: '$1' leaves the working tree" ;;
  esac
}

# Run one scripted history with `$bin` and leave the package's store in
# `$out/<name>`.
run_history() {
  local bin="$1" dir="$2" out="$3" scratch="$4"
  local name work marks package=. step=0 verb arg rest
  name="$(basename "$dir")"
  work="$scratch/work/$name"
  marks="$scratch/marks/$name"
  mkdir -p "$work" "$marks" "$scratch/home" "$scratch/logs"
  local log="$scratch/logs/$name.log"
  : > "$log"

  # Everything a build reads from outside the sources, fixed.
  local -a fixed_env=(
    USER=comline-fixtures HOME="$scratch/home" LC_ALL=C TZ=UTC NO_COLOR=1
    COMLINE_COMPONENTS="$components"
  )
  comline() {
    step=$((step + 1))
    echo "+ comline $*" >> "$log"
    env -u USERNAME -u LOGNAME "${fixed_env[@]}" \
      SOURCE_DATE_EPOCH=$((epoch_start + epoch_step * step)) \
      "$bin" --plain --path "$work/$package" "$@" >> "$log" 2>&1 \
      || { echo "history $name: comline $* failed:" >&2; cat "$log" >&2; exit 1; }
  }

  while read -r verb arg rest || [[ -n "$verb" ]]; do
    case "$verb" in
      '' | '#'*) continue ;;
    esac
    echo "# $verb $arg $rest" >> "$log"
    case "$verb" in
      from)
        inside "$arg"
        [[ -d "$(source_dir "$arg")" ]] || die "history $name: from $arg: no such directory under core/tests"
        cp -R "$(source_dir "$arg")/." "$work/"
        ;;
      package) inside "$arg"; package="$arg" ;;
      id) inside "$arg"; add_id "$work/$arg/config.idp" "$rest" ;;
      overlay)
        inside "$arg"
        [[ -d "$dir/$arg" ]] || die "history $name: overlay $arg: no such directory"
        cp -R "$dir/$arg/." "$work/"
        # A config the overlay replaces keeps its package's id: a build of a
        # config without one writes a random one, and the store is no longer
        # a function of the history.
        while IFS= read -r config; do
          has_id "$config" || die "history $name: overlay $arg: ${config#"$dir/"} has no \`id =\` line, so the next build would write a random package id: add the package's id to it"
        done < <(find "$dir/$arg" -name config.idp -type f | sort)
        ;;
      remove) inside "$arg"; rm -rf "${work:?}/$arg" ;;
      build) comline package build ;;
      release) comline package release --yes ${arg:+"$arg"} ${rest:+$rest} ;;
      mark) cp "$work/$package/.comline/refs/heads/main" "$marks/$arg" ;;
      rewind) cp "$marks/$arg" "$work/$package/.comline/refs/heads/main" ;;
      reconcile) comline package build --reconcile "$(tr -d '[:space:]' < "$marks/$arg")" ;;
      *) die "history $name: unknown action '$verb'" ;;
    esac
  done < "$dir/history"

  [[ -d "$work/$package/.comline" ]] || die "history $name leaves no store"
  mkdir -p "$out/$name"
  # The store: what `comline store` reads. A dependency cache is not part of it.
  for entry in "$work/$package/.comline"/*; do
    case "$(basename "$entry")" in deps-cache | backups) ;; *) cp -R "$entry" "$out/$name/" ;; esac
  done
}

# The path dependencies a config.idp declares, one `<name> <TAB> <path> <TAB>
# <hash>` line each (the hash is empty until the dependency is pinned): the
# entries of its `dependencies` block, which are the ones at its first level.
dependencies_of() {
  awk '
    /^dependencies[ \t]*=[ \t]*\{/ { inside = 1; depth = 0; name = "" }
    inside {
      line = $0
      if (depth == 1 && match(line, /^[ \t]*[A-Za-z_][A-Za-z0-9_]*[ \t]*=/)) {
        name = line
        sub(/^[ \t]*/, "", name)
        sub(/[ \t]*=.*/, "", name)
        order[++count] = name
      }
      if (name != "" && depth >= 1) {
        if (match(line, /path[ \t]*=[ \t]*"[^"]*"/)) {
          found = substr(line, RSTART, RLENGTH); sub(/^[^"]*"/, "", found); sub(/"$/, "", found)
          path[name] = found
        }
        if (match(line, /hash[ \t]*=[ \t]*"[^"]*"/)) {
          found = substr(line, RSTART, RLENGTH); sub(/^[^"]*"/, "", found); sub(/"$/, "", found)
          hash[name] = found
        }
      }
      opened = gsub(/\{/, "{", line); closed = gsub(/\}/, "}", line)
      depth += opened - closed
      if (depth <= 0) inside = 0
    }
    END { for (i = 1; i <= count; i++) if (path[order[i]] != "") printf "%s\t%s\t%s\n", order[i], path[order[i]], hash[order[i]] }
  ' "$1"
}

# A history's working tree as it starts: the source it is `from`, with the ids
# its `id` lines give, and nothing a build or an overlay did.
start_tree() {
  local dir="$1" work="$2" verb arg rest
  rm -rf "$work"
  mkdir -p "$work"
  while read -r verb arg rest || [[ -n "$verb" ]]; do
    case "$verb" in
      '' | '#'*) continue ;;
      from)
        inside "$arg"
        [[ -d "$(source_dir "$arg")" ]] || die "history $(basename "$dir"): from $arg: no such directory under core/tests"
        cp -R "$(source_dir "$arg")/." "$work/"
        ;;
      id) inside "$arg"; add_id "$work/$arg/config.idp" "$rest" ;;
      package) ;;
      *) break ;;
    esac
  done < "$dir/history"
}

# `comline deps pin <dep>` in the package that depends on it, on a fresh copy
# of the history's source, and the hash it writes into that config.idp.
pin_of() {
  local bin="$1" dir="$2" scratch="$3" dependant="$4" dep="$5"
  local name work log hash
  name="$(basename "$dir")"
  work="$scratch/pins/$name/work"
  log="$scratch/pins/$name/$dependant-$dep.log"
  mkdir -p "$scratch/home"
  start_tree "$dir" "$work"
  if ! env -u USERNAME -u LOGNAME USER=comline-fixtures HOME="$scratch/home" LC_ALL=C TZ=UTC NO_COLOR=1 \
    COMLINE_COMPONENTS="$components" SOURCE_DATE_EPOCH="$epoch_start" "$bin" --plain --path "$work/$dependant" deps pin "$dep" > "$log" 2>&1; then
    echo "history $name: comline deps pin $dep (in $dependant) failed:" >&2
    cat "$log" >&2
    exit 1
  fi
  hash="$(dependencies_of "$work/$dependant/config.idp" | awk -F'\t' -v dep="$dep" '$1 == dep { print $3 }')"
  [[ "$hash" =~ ^blake3:[0-9a-f]{64}$ ]] || die "history $name: deps pin $dep (in $dependant) wrote no pin to its config.idp (got '$hash')"
  echo "$hash"
}

# golden-pins.json: the pin of every path dependency of a history's source, as
# the CLI of the format writes it (`comline deps pin`, run in the package that
# depends on it): what a pin made then is, for the pin check of the formats
# after it. The dependencies are the ones the sources declare.
write_pins() {
  local format="$1" out="$2" scratch="$3"; shift 3
  local bin dir name config dependant dep path hash pin lines="$scratch/pins.tsv"
  bin="$(cli_binary "$format")"
  components="$(components_of "$format")"
  use_sources_of "$format"
  : > "$lines"
  for dir in "$@"; do
    name="$(basename "$dir")"
    start_tree "$dir" "$scratch/pins/$name/discover"
    while IFS= read -r config; do
      dependant="${config#"$scratch/pins/$name/discover/"}"
      dependant="${dependant%config.idp}"
      dependant="${dependant%/}"
      dependant="${dependant:-.}"
      while IFS=$'\t' read -r dep path hash; do
        pin="$(pin_of "$bin" "$dir" "$scratch" "$dependant" "$dep")"
        printf '%s\t%s\t%s\n' "$name" "$dep" "$pin" >> "$lines"
      done < <(dependencies_of "$config")
    done < <(find "$scratch/pins/$name/discover" -name config.idp -type f | sort)
  done
  LC_ALL=C sort -t$'\t' -k1,1 -k2,2 "$lines" | awk -F'\t' -v format="$format" '
    {
      if (!($1 in seen)) { seen[$1] = 1; groups[++total] = $1 }
      items[$1, ++count[$1]] = $2 "\t" $3
    }
    END {
      printf "{\n  \"format\": %s,\n  \"pins\": {", format
      for (i = 1; i <= total; i++) {
        group = groups[i]
        printf "%s\n    \"%s\": {", (i > 1 ? "," : ""), group
        for (j = 1; j <= count[group]; j++) {
          split(items[group, j], pair, "\t")
          printf "%s\n      \"%s\": \"%s\"", (j > 1 ? "," : ""), pair[1], pair[2]
        }
        printf "\n    }"
      }
      printf "%s}\n}\n", (total > 0 ? "\n  " : "")
    }' > "$out/golden-pins.json"
}

# Generate every history (or the ones named) for a format into `$out`.
generate_into() {
  local format="$1" out="$2" scratch="$3"; shift 3
  local bin dir
  bin="$(cli_binary "$format")"
  components="$(components_of "$format")"
  use_sources_of "$format"
  mkdir -p "$out"
  for dir in "$@"; do
    run_history "$bin" "$dir" "$out" "$scratch"
  done
  write_pins "$format" "$out" "$scratch" "$@"
}

all_histories() {
  local dir
  for dir in "$histories"/*/; do
    [[ -f "$dir/history" ]] && echo "${dir%/}"
  done
}

# Byte for byte: the same files with the same contents.
same() {
  local a="$1" b="$2"
  if diff -r "$a" "$b" >&2; then return 0; else return 1; fi
}

mode=generate
format=
only=
while [[ $# -gt 0 ]]; do
  case "$1" in
    --check) mode=check ;;
    --self-check) mode=self-check ;;
    --install-only) mode=install-only ;;
    --format) shift; format="${1:?--format needs a number}" ;;
    --only) shift; only="${1:?--only needs a history name}" ;;
    -h | --help) usage 0 ;;
    *) usage ;;
  esac
  shift
done

[[ -z "${COMLINE_BIN:-}" || "$mode" == self-check ]] || die "COMLINE_BIN is for --self-check only: a store is built by the recorded revision"

scratch="$(mktemp -d)"
if [[ -n "${COMLINE_FIXTURES_KEEP:-}" ]]; then
  trap 'echo "kept $scratch" >&2' EXIT
else
  trap 'rm -rf "$scratch"' EXIT
fi
if [[ "$mode" == install-only ]]; then
  [[ -z "$only" ]] || die "--install-only runs no history"
  cli_binary "${format:-$(last_format)}"
  exit 0
fi
mapfile -t all < <(all_histories)
if [[ -n "$only" ]]; then
  [[ "$mode" != check ]] || die "--check checks every committed store"
  [[ -f "$histories/$only/history" ]] || die "no history '$only'"
  all=("$histories/$only")
fi
[[ ${#all[@]} -gt 0 ]] || die "no history in $histories"

case "$mode" in
  generate)
    format="${format:-$(last_format)}"
    dest="$stores/format-$format"
    [[ ! -e "$dest" ]] || die "$dest exists: stores are fixtures, kept for ever. --check says whether a regeneration would differ; to replace them, remove the directory first"
    generate_into "$format" "$scratch/out" "$scratch/a" "${all[@]}"
    bin="$(cli_binary "$format")"
    rev="$(rev_of "$format")"
    {
      echo "format: $format"
      echo "cli-rev: $rev"
      echo "core-rev: $(core_rev "$bin")"
      echo "cli-lock-sha256: $(sha256 "$cache/cli-$rev/Cargo.lock")"
      echo "toolchain: $(cat "$cache/cli-$rev/TOOLCHAIN")"
      generator="$(generator_of "$format")"
      [[ -z "$generator" ]] || echo "generator: $generator"
      echo "command: core/tests/migrations/fixtures/generate.sh --format $format"
    } > "$scratch/out/PRODUCED_BY"
    mkdir -p "$stores"
    mv "$scratch/out" "$dest"
    echo "wrote $dest"
    ;;

  self-check)
    format="${format:-$(last_format)}"
    generate_into "$format" "$scratch/one" "$scratch/a" "${all[@]}"
    generate_into "$format" "$scratch/two" "$scratch/b/second" "${all[@]}"
    same "$scratch/one" "$scratch/two" || die "two runs of the same histories wrote different stores"
    echo "format $format: ${#all[@]} histories, written twice in different directories, byte for byte the same"
    ;;

  check)
    [[ -z "$format" ]] || die "--check checks every committed format"
    # A committed format has to be one CLI_REV records.
    for dest in "$stores"/format-*/; do
      [[ -d "$dest" ]] || continue
      dest="${dest%/}"
      rev_of "${dest##*-}" > /dev/null
    done
    recorded_formats="$(recorded | awk '{ print $1 }' | sort -n)"
    [[ -n "$recorded_formats" ]] || echo "CLI_REV records no revision: nothing to check"
    for format in $recorded_formats; do
      dest="$stores/format-$format"
      rev="$(rev_of "$format")"
      if [[ ! -d "$dest" ]]; then
        cli_binary "$format" > /dev/null
        echo "format $format: CLI $rev installs; no store is committed to compare"
        continue
      fi
      grep -qx "cli-rev: $rev" "$dest/PRODUCED_BY" || die "$dest/PRODUCED_BY names another CLI revision than CLI_REV does"
      # The histories this format was generated with: a history added later
      # has no store here.
      histories_of=()
      for dir in "${all[@]}"; do
        [[ -d "$dest/$(basename "$dir")" ]] && histories_of+=("$dir")
      done
      generate_into "$format" "$scratch/f$format" "$scratch/w$format" "${histories_of[@]}"
      # Every committed store is regenerated, and nothing else is there.
      for committed in "$dest"/*/; do
        [[ -d "$scratch/f$format/$(basename "$committed")" ]] || die "$committed has no history to regenerate it"
      done
      (cd "$dest" && find . -mindepth 1 -maxdepth 1 -type d | sort) > "$scratch/committed.txt"
      (cd "$scratch/f$format" && find . -mindepth 1 -maxdepth 1 -type d | sort) > "$scratch/fresh.txt"
      same "$scratch/committed.txt" "$scratch/fresh.txt" || die "format $format: the stores and the histories disagree"
      for name in $(sed 's|^\./||' "$scratch/fresh.txt"); do
        same "$dest/$name" "$scratch/f$format/$name" || die "format $format: the store of $name differs from a regeneration"
      done
      same "$dest/golden-pins.json" "$scratch/f$format/golden-pins.json" || die "format $format: golden-pins.json differs from a regeneration"
      echo "format $format: ${#histories_of[@]} stores and golden-pins.json are what CLI $rev writes"
    done
    ;;
esac
