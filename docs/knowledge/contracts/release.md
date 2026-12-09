# Release

Underlay publishes immutable Git tags and GitHub release notes.

| Train | Tag | Version source | Changelog |
| --- | --- | --- | --- |
| Rust | `rust-vX.Y.Z` | [Cargo.toml](../../../Cargo.toml) `workspace.package.version` | [Rust](../../../rust/CHANGELOG.md) |
| TypeScript | `ts-vX.Y.Z` | [package.json](../../../package.json) | [TypeScript](../../../ts/CHANGELOG.md) |
| Standalone config | `config-vX.Y.Z` | [ts/config/package.json](../../../ts/config/package.json) | [Config](../../../ts/config/CHANGELOG.md) |

Each train starts at `0.14.0` in one coordinated cutover. After that, cut each
train when its consumers need a release. The existing `v0.13.x` tags remain
valid historical pins. All new tags use a train prefix. Put shared contract
changes and cross-cutting notes in the [root changelog](../../../CHANGELOG.md)
and release notes in the affected train's log.

Prepare and publish each require operator authorization. On a pre-1.0 train,
a breaking change takes the minor version. Other changes take the patch.
Mark breaking changes under `### Breaking` or start their changelog entry
with `**Breaking:**`.
See [Contract 023](023-release-and-compatibility-rollout.md) for consumer pins
and compatibility.

## Contract changes

The wire contract in OpenAPI and the config contract in the package metadata
use `epoch.revision`. Increase the revision for an additive change. Increase
the epoch and reset the revision to zero for a breaking change. A wire epoch
change coordinates Rust and TypeScript publication from one release commit.
A config epoch change coordinates Rust, TypeScript's embedded config, and the
standalone config package.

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
2. Run `effigy release:rust -- --plan`, `effigy release:ts -- --plan`, or
   `effigy release:config -- --plan` for each train in the cut. Effigy 0.17
   uses one changelog in its built-in release pipeline. These tasks parse the
   selected train's changelog and print the version and files to prepare.
3. Set each selected manifest version. For Rust, run
   `oxide update --workspace --quiet` and verify that only workspace crate
   versions changed in `Cargo.lock`.
4. In each selected train's changelog, insert
   `## [X.Y.Z] - YYYY-MM-DD` below `[Unreleased]` so the notes move under that
   version. Verify the prepared tag with
   `effigy check:release-tag -- <train>-vX.Y.Z`.
5. Run `effigy release gates` on the prepared checkout. The shared gate set
   lives in [effigy.toml](../../../effigy.toml). Commit the reviewed changes
   with the train tag or coordinated tag list in the release commit message.

## Publish

Confirm the prepared commit and its parent, verify that each intended tag is
unused locally and remotely, and check that the remote release branch still
points at the prepared commit's parent. Create only the selected train tags.
Rust uses an annotated tag. TS and config use lightweight tags for Bun Git
installs. The config tag points at a standalone commit whose root is the
prepared `ts/config` tree, including the config changelog.

```sh
source_commit=$(git rev-parse HEAD)
git tag -a rust-vX.Y.Z "$source_commit" -m "Release rust-vX.Y.Z"
git tag ts-vX.Y.Z "$source_commit"
config_commit=$(git commit-tree "$source_commit:ts/config" \
  -m "Release config-vX.Y.Z" -m "Source-Commit: $source_commit")
git tag config-vX.Y.Z "$config_commit"
```

Use the respective versions and push the release branch and selected tag refs
in one atomic push. For example, for a TS-only release on `main`:

```sh
git push --atomic origin main refs/tags/ts-vX.Y.Z
```

Create a GitHub Release for each published tag using the matching version
section. For example, `effigy changelog extract ts/CHANGELOG.md --version X.Y.Z`
supplies the notes for
`gh release create ts-vX.Y.Z --verify-tag --title "Underlay ts-vX.Y.Z" --notes-file -`.

## Verify

- Verify hosted checks on the exact source commit. Confirm the config tag's
  root tree matches `ts/config` on that commit.
- Resolve the published Rust and JS pins from a reference consumer with its
  lockfiles. Install config with Bun and a frozen lockfile when that train ships.
- For consumer-affecting releases, run the reference consumer's normal
  validation and the [compatibility check](023-release-and-compatibility-rollout.md#release-posture-and-consumer-pin)
  for mixed Rust and TypeScript pins.

## Maintenance and rollback

Cut `rust/<minor>` or `ts/<minor>` on demand from the last train tag in the
supported minor line, for example `rust/0.14`. Land the fix on `main` first,
backport it with its train note, and use the same prepare and publish process
on the maintenance branch. Keep the backport within that line's contract
compatibility.

Consumers roll back by pinning their previous compatible tags. Fix a faulty
tag with a new patch and name the tag to skip in the new release notes.
