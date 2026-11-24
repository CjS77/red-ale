---
name: bump
description: Release a new red-ale version - the workspace version, both lockfiles, redAleApi and its schema documents, the changelog, the Manual's History, a commit and a tag.
argument-hint: [level]
disable-model-invocation: true
user-invocable: true
allowed-tools: Read, Edit, Write, Glob, Grep, Bash(cargo *), Bash(git add *), Bash(git log *), Bash(git diff *), Bash(git show *), Bash(git grep *), Bash(git status *), Bash(git commit *), Bash(git tag *), Bash(git branch --show-current), Bash(gh release download *), Bash(sha256sum *), Bash(tar *), Bash(mkdir *)
context: fork
---
# Bump red-ale's version

The level for this run is: `$0`

That is what the user typed after `/bump`. Read it as `patch`, `minor` or `major` and call it LEVEL. Only if it is
empty, or an unsubstituted placeholder, is LEVEL `minor`. LEVEL is the caller's decision: never re-derive it from the
size of the change. Say LEVEL back in your first sentence.

red-ale carries two versions that move together but are not the same:

- **the workspace version** (`[workspace.package] version` in `Cargo.toml`), which every crate inherits and the
  release tag `vX.Y.Z` must match (`.github/workflows/release.yml`, job `check-version`);
- **`redAleApi`**, the JSON-RPC API's own version (`design/api.md`, "Versioning"), `API_VERSION` in
  `crates/red-ale-rpc/src/lib.rs`. Its minor rises with the first API addition in a red-ale minor release, and its
  value is `X.Y.0` of the red-ale release that first ships it.

Run the steps in order. Call the version before the bump OLD, the new one NEW, the last release tag LASTTAG
(`git describe --tags --abbrev=0`), and the current `API_VERSION` OLDAPI. Use `CARGO_BUILD_JOBS=6` for every cargo
command that builds.

## 0. Preconditions

- `git branch --show-current` is `main`, and `git status --porcelain` is empty apart from untracked files. Otherwise
  stop and report: uncommitted work needs a decision first.
- NEW is LEVEL applied to OLD.

## 0a. The tree is green before anything moves

Each of these must pass. A fix goes in its own commit, before the version commit, so the release commit holds only
the release.

1. **`cargo audit` is green.** Update a flagged crate to a patched version (`cargo update -p <crate> --precise
   <version>`, or raise its requirement in `[workspace.dependencies]` when the patch is outside it), and confirm
   `cargo deny check` still passes, since every dependency must keep a GPL-3.0-compatible licence. Commit as
   `fix(deps): <crate> <old> => <new> for <advisory id>`, one line per crate in the body. These changes are listed
   under "Dependency updates" in step 4. An advisory with no patched version: stop and report it with its id; never
   add an `ignore` on your own. `fuzz/Cargo.lock` is audited too (`cargo audit -f fuzz/Cargo.lock`), and after a
   change to `[workspace.dependencies]` it must take the same update (`cargo update -p <crate>` in `fuzz/`), since
   the fuzz workspace builds the same crates. A change to the bundled SQLite (rusqlite or libsqlite3-sys) also needs
   `cargo nextest run -p red-ale-sql` and the oracle tests (`cargo nextest run -p red-ale-testkit --features
   oracle`, with `PYTHONPATH` set as `CLAUDE.md` describes) to pass.
2. **`cargo fmt --all --check` is green.** If not, run `cargo fmt --all` and commit as `style: cargo fmt`.
3. **`cargo clippy --workspace --all-targets -- -D warnings` is green.** Fix a lint only when the fix is mechanical
   and changes no behaviour (the lint's own suggestion), and commit it as `style: <what clippy asked for>`. A lint
   whose fix needs a judgement, or that touches money, the file backends or locking: stop and report it.

Re-run all three after any fix, then continue.

## 1. The workspace version and both lockfiles

1. Set `version` under `[workspace.package]` in `Cargo.toml` to NEW. No crate declares its own version.
2. `cargo update --workspace --offline` moves the workspace crates in `Cargo.lock`. It must change nothing else.
3. `fuzz/` is a workspace of its own with its own `Cargo.lock`. In `fuzz/`, run `cargo update --offline -p <crate>`
   for each `red-ale-*` crate that lockfile lists (`grep 'name = "red-ale-' fuzz/Cargo.lock`, skipping
   `red-ale-fuzz`), then `cargo metadata --locked --offline --format-version 1 >/dev/null` to prove it is consistent.
   Any other change it makes must match the main `Cargo.lock`. Mention it in the report.

## 2. redAleApi

Decide whether the API changed since LASTTAG:

1. Download LASTTAG's Linux binary into the scratchpad and check its checksum:
   `gh release download LASTTAG -p 'red-ale-x86_64-unknown-linux-musl.*'`, then compare `sha256sum` of the archive
   with the `.sha256` file and unpack it with `tar -xzf`.
2. Write `<that binary> schema` and `cargo run -q -p red-ale -- schema` to two files and compare them.

If they differ only in the `redAleApi` value, or not at all, the API is unchanged: leave `redAleApi` alone and say so in the
changelog. If they differ and LEVEL is `patch`, stop and ask: an API addition belongs in a minor release.

Otherwise NEWAPI is `<NEW major>.<NEW minor>.0`, and every one of these moves:

- `API_VERSION` in `crates/red-ale-rpc/src/lib.rs`;
- the assertion `schema["redAleApi"]` in `crates/red-ale-rpc/tests/help.rs`;
- the `"redAleApi"` test fixtures in `crates/red-ale-docs/src/generate.rs`, `crates/red-ale-docs/src/lib.rs` and
  `crates/red-ale-docs/src/site/markdown.rs`;
- the list "`0.1.0` in v0.1, ..." under "Versioning" in `design/api.md` gains "`NEWAPI` in vX.Y";
- **the OLDAPI schema document.** Save LASTTAG's `red-ale schema` output, unchanged, as
  `crates/red-ale-rpc/tests/schemas/red-ale-api-OLDAPI.json` (if it is not already there), and in
  `crates/red-ale-rpc/tests/api_additive.rs` add its `include_str!` constant, a test
  `the_api_is_additive_over_<OLDAPI with underscores>` shaped like the others, and its name in the module comment.
  This is what keeps the API additive across releases.

Search for OLDAPI afterwards (`git grep -n 'OLDAPI'`). Leave it where it is history: doc comments such as "the
additions of `redAleApi` 0.6.0", `design/milestone*.md`, `design/api/*.md` "from 0.6.0" notes, earlier changelog
entries, and the committed schema documents.

## 3. Other places that name a version

- `README.md`: the pinned-install example `RED_ALE_VERSION=vX.Y.Z` becomes `vNEW`.
- `docs/legal/history.md`: the GFDL History of the Manual. For a minor or major release in which `docs/` changed
  since LASTTAG (`git diff --stat LASTTAG -- docs`), add an item `- **red-ale NEW**: ...` naming what the Manual
  gained, in one line.
- Finally `git grep -n -F 'OLD'` and look at every match. Bring to NEW only this project's own version declared
  again; leave dependency versions, examples of other things, history and earlier changelog entries alone.

## 4. CHANGELOG.md

Turn `## Unreleased` (or add a section) into `## NEW - YYYY-MM-DD`, keeping any entries already there, and add what
the commits since LASTTAG did (`git log LASTTAG..HEAD`):

- The section opens with the `redAleApi` line: "`redAleApi` is NEWAPI, additive over OLDAPI: ..." naming the
  additions, or "`redAleApi` is unchanged at OLDAPI."
- Subsections `### Added`, `### Changed`, `### Fixed` as earlier sections use them, in the same voice: what a user
  can now do, not which commit did it.
- `### Dependency updates`, one line each, `crate: old => new`, from the `Cargo.toml` diffs (never `Cargo.lock`).

## 5. Verify

- `cargo fmt --all --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo audit`
- `cargo nextest run -p red-ale-rpc -p red-ale-docs -p red-ale-manual` (the API checks, the schema version and the
  Manual's build)

A failure stops the release: report it, and commit nothing more.

## 6. Commit and tag

Run these as **separate** commands: the permission check refuses a commit and a tag chained in one.

1. `git add` the changed files by name, then commit: heading `chore: set the workspace version to NEW`, and a body
   that says, when it moved, that `redAleApi` became NEWAPI and the OLDAPI document was committed.
2. `git tag vNEW`.

If the permission check refuses a commit, don't retry or work around it: leave the changes staged, write the message
to a scratchpad file, and give the user the `git commit -F <file>` and `git tag` commands to run.

Never push. Report what moved (every file beyond `Cargo.toml`), the `redAleApi` decision with the schema evidence,
the test result, and the next steps for the user:

- push `main` first and run the release workflow by hand (`gh workflow run release.yml --ref main`) when
  `release.yml` or `docker/` changed since LASTTAG, since a manual run builds and smoke-tests everything without
  releasing;
- then `git push origin vNEW`, which builds the binaries, the release and the container image
  `ghcr.io/cjs77/red-ale:NEW`.
