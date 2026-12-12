# Starting a new Underlay app

Start with the complete [underlay-reference](https://github.com/inflatable-cookie/underlay-reference)
workspace. It supplies the API, web apps, packages, root Effigy configuration,
config and lockfiles. [Contract 024](../docs/knowledge/contracts/024-new-app-bootstrap-and-bring-up.md)
owns the workspace and bring-up rules.

## Quick start

1. Clone the reference into a new directory, discard its Git history, and
   initialize your own repository. The reference is not a GitHub template.
   You need Git, Bun, Rust, Oxide, Effigy, and access to the released Git
   dependencies and the reference's Effigy bundle.

   ```bash
   git clone --depth 1 git@github.com:inflatable-cookie/underlay-reference.git myapp
   cd myapp
   rm -rf .git
   git init
   ```

2. Rename the reference identities and paths for your app. Use the checklist
   below; review replacements in context, especially migrations and example
   data. Keep the root workspace and Effigy configuration.
3. Choose compatible **released** Underlay train tags using
   [contract 023](../docs/knowledge/contracts/023-release-and-compatibility-rollout.md#release-posture-and-consumer-pin).
   Set the same `rust-v*` tag for all Underlay crates in
   `apps/myapp-api/Cargo.toml`, and the `ts-v*` tag in the root and web app
   `package.json` files. Set `config-v*` only if adding the standalone
   `@inflatable-cookie/underlay-config` package; the reference uses the root
   Underlay package's config export. Do not replace Nightfire or Poodle pins
   with Underlay tags.
4. Rename and pin changes require refreshed locks. Renaming also changes
   identifier lengths and import order, so format the Rust workspace in write
   mode first; the API's `oxide fmt --all --check` step reports the drift
   otherwise. From the new root, resolve the locks once, review `bun.lock`
   and `apps/myapp-api/Cargo.lock`, then verify reproducible restoration:

   ```bash
   oxide fmt --all --manifest-path apps/myapp-api/Cargo.toml
   bun install
   oxide update --workspace --offline --manifest-path apps/myapp-api/Cargo.toml
   effigy workspace:js:prepare
   oxide check --manifest-path apps/myapp-api/Cargo.toml --workspace --locked
   bun run underlay-workspace-shape . --check-contracts
   ```

   `oxide update --workspace` rewrites only the renamed workspace entries.
   Every dependency keeps the version the reference tested;
   `generate-lockfile` would re-resolve them all to the latest versions.
   `--offline` keeps the step off the network and the shared Cargo package
   cache. If you changed a pin, or the machine has no cached registry index
   yet, it fails with a missing-package error: run the same command without
   `--offline`. The Effigy task performs the frozen root Bun install;
   `--locked` checks the Cargo lock without changing it. Do not install per package. If you retain
   the reference names, substitute `acme-api` for `myapp-api` above.
5. Follow the reference README's local prerequisites and
   [contract 024's bring-up](../docs/knowledge/contracts/024-new-app-bootstrap-and-bring-up.md#bring-up-rule):
   create the local secrets vault on first bring-up (`effigy secrets init`)
   and unlock it (`effigy secrets unlock`; with no TTY, supply
   `EFFIGY_SECRET_PASSPHRASE` for each prompting command). Unlock once per
   vault on each machine: it lasts until `effigy secrets lock`. Then run `effigy dev` to start the reference
   services, `effigy state:local`, `effigy health`, and `effigy test --plan`.
   Without a terminal, plain `effigy dev` refuses with a non-zero exit and
   starts nothing: use `effigy dev --headless` (foreground) or `effigy dev --detach`
   (background, then `effigy dev status` / `logs` / `stop`). The reference
   README describes its host prerequisites and `effigy dev:down`. Once your
   repository is published, teammates can use
   `effigy bootstrap <your-repo-url>` from outside it.

## Rename checklist

For a project called `myapp`, rename `apps/acme-api`, `apps/acme-admin`,
`apps/acme-front`, `packages/acme-client` and `packages/acme-ui` to the
corresponding `myapp-*` paths. Search the entire tracked tree for the reference
identities, including case variants; the search results give the exact files
for the reference revision you copied:

```bash
rg -n --hidden -i 'acme|underlay[-_ ]reference' --glob '!.git/**' --glob '!bun.lock' --glob '!Cargo.lock'
```

Update these together:

- Root `package.json` workspace paths and name; each app/package `package.json`
  name, `acme-client` workspace dependency and TypeScript imports.
- Root and child `effigy.toml` catalog aliases, `bundle.dirs`, catalog and task
  references, `host`, `project_name`, `workspace_subdir` and database name.
- `apps/myapp-api/Cargo.toml` and `crates/*/Cargo.toml` crate names and
  dependencies; Rust imports (`acme_*`), types such as
  `AcmeLocalAuthService`, binary/task references and tests.
- `config/*.toml`, API config code and tests: `acme_api` namespace,
  hostnames, URLs, database, audience, mail addresses and media bucket. Keep
  `config/effigy.toml`'s bucket aligned with the renamed Effigy project name.
- SQL migrations and dev seeds using the `acme` schema, and all SQL queries
  that address it. For an existing database, plan a migration instead of
  rewriting applied migrations.
- Web/client imports and identifiers such as `configureAcmeClient`, token and
  storage keys (`acme_access_token`, `acme_refresh_token`), UI text, and
  `ACME_*` variables if present. Review static-host headers and origins.
- Root and package READMEs, `AGENTS.md`, `docs/`, and project metadata such
  as `paseo.json`: replace reference-specific names, URLs and instructions
  with your app's actual setup. Review historical examples rather than blindly
  rewriting their meaning.

Format the Rust workspace in write mode after renaming, before committing:

```bash
oxide fmt --all --manifest-path apps/myapp-api/Cargo.toml
```

Leave `changelog.d` historical entries alone on purpose: they record the
reference's own past, so do not rewrite their names or meaning.

Regenerate the locks after renaming; do not edit lockfiles by hand. Review the
search results and the resulting diff for any remaining reference-specific
values before committing.

## Optional templates

These files supplement the reference; copy them from an Underlay checkout only
when needed, and adapt them to the consumer's setup:

- [`docker/docker-compose.dev.yml`](docker/docker-compose.dev.yml): local
  PostgreSQL, MinIO and MailHog when not using the reference's Effigy-managed
  services. Replace the four placeholders shown in the file before use.
- [`config/env.example.toml`](config/env.example.toml): starting point for a
  workspace that needs to create `config/env.toml`; the reference already has
  one. Declare keys, not secret values.
- [`config/env-usage-allowlist.example.txt`](config/env-usage-allowlist.example.txt):
  starting allowlist for the optional env-usage boundary check; tailor its paths
  to the consumer. See the [config rollout kit](../docs/guides/121-consumer-config-rollout-kit.md).
- [`static-host/headers.example`](static-host/headers.example): security
  headers for an adapter-static app served by a compatible static host. Follow
  the [static-host notes](static-host/README.md) and set the API origin.
