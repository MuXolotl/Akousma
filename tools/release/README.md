# akousma-release

Sets one version across the workspace and dates the changelog. Part of
`tools/`, not published.

```sh
cargo run --release --manifest-path tools/release/Cargo.toml -- --version 0.3.0
```

Run it from the repository root on a clean tree. It rewrites:

- `[workspace.package] version` in the root `Cargo.toml`;
- the `version` of every inter-crate dependency in `crates/*/Cargo.toml`;
- the workspace crates in every committed lock file: the root `Cargo.lock`
  and each `tools/*/Cargo.lock`;
- `CHANGELOG.md`: `## [Unreleased]` becomes `## [0.3.0] — <today>`, separated
  by `---` from a fresh empty `## [Unreleased]` above it, and the links footer
  makes `[Unreleased]` compare from `v0.3.0` and links the new version at its
  tag.

Nothing else carries the version: the READMEs install with `cargo add`, and
the library names in `docs/benchmarks` and `docs/comparison` are written by
the bench tools when the reports are regenerated.

## What is matched

Edits go by crate name and origin, never by the version number alone, so a
third-party package that happens to share a name or a version is left as is:

- in a lock file, only a `[[package]]` record whose name is a workspace crate
  and that has no `source` line (a path package of this repository) gets the
  new `version`; in dependency lists only the plain `"<our crate> <old>"`
  entries change, while registry or git entries such as
  `"akousma-core 0.2.0 (registry+…)"` keep theirs;
- in a manifest, only the requirement of a workspace crate changes, and only
  when it equals the current workspace version (or is still `"0"`); any other
  value stops the run instead of being overwritten.

Versions are compared by SemVer precedence (`0.10.0` is above `0.9.0`,
`1.0.0-beta.2` is below `1.0.0-beta.10`, which is below `1.0.0`) only to refuse
a version older than the current one.

## Refusals

It refuses a dirty tree, an empty `[Unreleased]`, a version that already has a
section, a version older than the workspace version, and a version that is not
`MAJOR.MINOR.PATCH[-PRERELEASE]` (no leading `v`).

## Workflow

`.github/workflows/release.yml` takes the version as its single input (for
example `0.3.0` or `0.3.0-beta.1`), runs this tool, commits every file it
changed, waits for CI, tags `v<version>`, creates the GitHub release (marked
as a pre-release when the version has a suffix) and publishes the crates in
dependency order.
