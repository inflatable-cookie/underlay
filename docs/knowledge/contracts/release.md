# Release

Underlay publishes immutable Git tags and GitHub release notes.

| Train | Tag | Version source | Changelog |
| --- | --- | --- | --- |
| Rust | `rust-vX.Y.Z` | [Cargo.toml](../../../Cargo.toml) `workspace.package.version` | [Rust](../../../rust/CHANGELOG.md) |
| TypeScript | `ts-vX.Y.Z` | [package.json](../../../package.json) | [TypeScript](../../../ts/CHANGELOG.md) |

Operator ruling, 2026-12-13. Starting at 0.18.0, the Rust and TypeScript trains
share one version and release from the same source commit. The existing
`v0.13.x` and `config-v*` tags remain valid historical pins. Put shared
contract changes and cross-cutting notes in the [root changelog](../../../CHANGELOG.md)
and train-specific notes in each train's log.

Prepare and publish each require operator authorization. Operator ruling,
2026-12-22: for the closing release of lane `app-plumbing-before-launch`, that
authorization is given once its checks pass, so no separate per-release approval
is needed. Before 1.0, a breaking
entry in either train takes the next minor for both. Other releases take the
next patch. Mark breaking changes under `### Breaking` or start the changelog
entry with `**Breaking:**`. During the transition to lockstep, unequal
manifest versions take the next minor after the higher version.
See [Contract 023](023-release-and-compatibility-rollout.md) for consumer pins
and compatibility.

## Contract changes

The wire contract in OpenAPI and the config contract in both manifests
use `epoch.revision`. Increase the revision for an additive change. Increase
the epoch and reset the revision to zero for a breaking change.

Update the contract declarations and run
`effigy check:contracts -- --write-lock` when changing versioned artifacts. The
gate compares against the PR base in CI, or the previous tip on pushes to
`main` and maintenance branches. Locally it uses the merge base with
`origin/main` or the remote maintenance branch. Use
`effigy check:contracts -- --base <commit>` when validating against a different
release baseline. Keep the version change and lock update together. Raising the
Rust wire revision keeps current TS clients compatible. Raise TS's `requires`
only when the client starts using the new revision.

## Prepare

1. Land the code and `[Unreleased]` notes on the release branch. Start from a
   clean checkout at the remote branch tip. Include the
   [consumer upgrade block](../../guides/code/190-upgrade-compatibility/release-log-upgrade-block-template.md)
   for consumer-affecting changes.
2. Run `effigy release:plan -- --plan`. It validates both changelogs and
   prints the shared version, both tags, and the files to prepare.
3. Set both manifest versions. Run `oxide update --workspace --quiet` and
   verify that only workspace crate versions changed in `Cargo.lock`.
4. In both changelogs, insert `## [X.Y.Z] - YYYY-MM-DD` below `[Unreleased]`
   so the notes move under that version. For an empty train, add
   `No changes in this train; released in lockstep at X.Y.Z.` under
   `### Changed`. Run `effigy check:release-tag -- rust-vX.Y.Z` and
   `effigy check:release-tag -- ts-vX.Y.Z`.
5. In a fresh worktree, run `bun install --frozen-lockfile` before
   `effigy release gates`. The shared gate set lives in
   [effigy.toml](../../../effigy.toml). Commit the reviewed changes with both
   train tags in the release commit message.

## Publish

Confirm the prepared source commit on the release branch and verify that both
tags are unused locally and remotely. Rust uses an annotated tag. TypeScript
uses a lightweight tag for Bun Git installs.

```sh
source_commit=$(git rev-parse HEAD)
git tag -a rust-vX.Y.Z "${source_commit}" -m "Release rust-vX.Y.Z"
git tag ts-vX.Y.Z "${source_commit}"
```

Push both tag refs in one atomic push. Include the release branch if the
prepared commit still needs to be pushed. For a release on `main`:

```sh
git push --atomic origin main refs/tags/rust-vX.Y.Z refs/tags/ts-vX.Y.Z
```

Create a GitHub Release for each published tag using the matching version
section. For example, `effigy changelog extract ts/CHANGELOG.md --version X.Y.Z`
supplies the notes for
`gh release create ts-vX.Y.Z --verify-tag --title "Underlay ts-vX.Y.Z" --notes-file -`.

## Verify

- Verify hosted checks and confirm both tags resolve to the prepared source commit.
- Resolve the published Rust and TypeScript pins from a reference consumer with
  its lockfiles.
- For consumer-affecting releases, run the reference consumer's normal
  validation and the [compatibility check](023-release-and-compatibility-rollout.md#installed-contract-compatibility).

## Maintenance and rollback

Cut a maintenance branch from the last paired release in the supported minor
line. Land the fix on `main` first, backport it with its train note, and use the
same paired prepare and publish process on the maintenance branch. Keep the
backport within that line's contract compatibility.

Consumers roll back to their previous compatible pins. Fix a faulty tag with
a new patch and name the tag to skip in the new release notes.
