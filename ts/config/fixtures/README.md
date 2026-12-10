# Config loader fixtures

Shared by the Rust loader (`underlay-config`) and the TypeScript loader, so both
merge, order, select and rewrite the same way. Contract:
[031](../../../docs/knowledge/contracts/031-config-and-secrets.md).

| File | Covers |
| --- | --- |
| `merge.json` | table merging, unset values, derived values |
| `precedence.json` | files, environment bindings, profile values |
| `selection.json` | `ENVIRONMENT`, overlays, `local.toml` |
| `origin-rewrite.json` | dev-profile URLs, the origin rewrite and the S3 bucket |

The `underlay.contracts.config` declaration in [package.json](../package.json)
versions these fixtures and the [standard env key table](../standard-env-keys.json).

Each file holds `cases`:

- `files`: config file name to its lines, joined with `\n`
- `env`: the whole environment
- `require`: optional service names whose deployed checks apply
- `expect.env`, `expect.envName`: behaviour class and overlay name
- `expect.values`: dotted path to effective value; `demo.*` is the app namespace
- `expect.unset`: paths with no value
- `expect.errors`: error subjects, in order; no other check applies
- `expect.warnings`: one substring per warning

Values and paths use the TOML names. `server.trusted_proxy` is `"None"` by
default. No service is required unless listed in `require`.
