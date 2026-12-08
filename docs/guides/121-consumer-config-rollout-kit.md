# 121 - Consumer Config Rollout Kit

Use this kit for the Effigy-vault plus typed-config migration in any
Underlay-consuming app.

## 1. Migration Issue Template

```md
## Configuration Migration

### Scope
- App: <name>
- Repo: <path>
- Milestone: <date>

### Env Inventory
- [ ] Export current env surface from bootstrap docs, Effigy `[secrets.keys]`, and existing manifests
- [ ] Enumerate direct env reads in code
- [ ] Classify each key: `secret`, `runtime-env`, `app-behavior`

### Typed Config Migration
- [ ] Add typed behavior defaults in `config/default.toml`
- [ ] Add named shared overlays as needed: `config/dev.toml`, `config/uat.toml`, `config/production.toml`
- [ ] Keep `config/local.toml` as a gitignored personal override only
- [ ] Wire bootstrap to [`ConfigLoader`](192-config-model.md) for `app-behavior` keys
- [ ] Set `ENVIRONMENT` for runtime, builds and CI
- [ ] Generate browser config during static and SSR builds using [the Bun config package](120-configuration.md#recommended-project-layout)
- [ ] Keep only `secret` + `runtime-env` in env bootstrap
- [ ] Declare true secrets under root `[secrets.keys]` with Effigy targets
- [ ] Add `config/env.toml` for the remaining allowed env keys

### Compatibility Window
- [ ] Legacy keys are ignored for behavior selection
- [ ] Startup warning emitted for each detected legacy key
- [ ] Typed replacement field documented for each legacy key

### Cleanup
- [ ] Remove `.env`, `.env.local`, and `.env.example` from the repo if they still exist
- [ ] Remove migrated keys from `config/env.toml`
- [ ] Add/refresh focused bootstrap precedence tests
- [ ] Update migration report and roadmap checklist
```

## 2. Cutover Checklist

1. Add typed defaults in `config/default.toml` for all migrated behavior keys.
2. Add an overlay for every deployed environment, including `config/dev.toml`, `config/uat.toml`, `config/production.toml`.
3. Leave `config/local.toml` gitignored and optional for personal non-secret patches only.
4. Update bootstrap to read behavior from typed config first and keep env only for secrets/runtime.
5. Declare true secrets in root `effigy.toml` under `[secrets.keys]`.
6. Add `config/env.toml` for the remaining runtime and secret env surface.
7. Keep explicit legacy-key warnings during transition (no behavior fallback).
8. Remove `.env`, `.env.local`, and `.env.example` from the repo.
9. Remove migrated behavior keys from `config/env.toml`.
10. Run targeted checks:
   - `cargo test -p <infra-crate> --all-features`
   - `cargo check -p <api-crate> --all-features`
   - `cargo check -p <auth-or-jobs-crate> --all-features`
11. Update roadmap/report artifacts with exact key mapping and evidence pointers.

## 3. Deprecation Removal Schedule Guidance

Use concrete dates.

1. Day 0: typed config + warning layer ships.
2. Day 14: deployments stop setting deprecated behavior keys.
3. Day 28: remove deprecated keys from all setup docs, vault docs, and `config/env.toml`.
4. Day 42: remove warning bridge if no legacy keys detected in verification sweep.

## 4. CI Guardrails

### A. Env usage boundary (prevent scattered direct env reads)

Script: `scripts/check-env-usage-boundary.sh`

```bash
./scripts/check-env-usage-boundary.sh ../your-app ./templates/config/env-usage-allowlist.example.txt
```

Recommended app-level file:

- `config/env-usage-allowlist.txt` (copy from `templates/config/env-usage-allowlist.example.txt`)

### B. Static env/secret authority (CI-safe, no secret values)

Install [the config package](../knowledge/contracts/023-release-and-compatibility-rollout.md#release-posture-and-consumer-pin) to run the published `underlay-env-authority` bin in Bun.

```bash
underlay-env-authority ../your-app
bunx underlay-env-authority ../your-app
bun ../underlay/ts/config/bin/underlay-env-authority.ts ../your-app
```

This check validates `config/env.toml` against source reads, the Effigy
secrets manifest, Render blueprints, and `config/*.toml` overlays. It never
reads `.env` files or secret values.

Recommended app-level file:

- `config/env.toml` (copy from `templates/config/env.example.toml`, or draft
  from legacy `.txt` files with `underlay-env-authority migrate .`)

### C. Live process env presence (local/runtime only)

```bash
underlay-env-authority --live --consumer api ../your-app
```

Use this when the process environment is already populated. It prints missing
key names only and never echoes values. Do not make CI require material secret
values.

## 5. Example CI Job Snippet

```yaml
- name: Enforce env usage boundary
  run: ./scripts/check-env-usage-boundary.sh ../your-app ../your-app/config/env-usage-allowlist.txt

- name: Validate env/secret authority files
  run: bunx underlay-env-authority .
```

## 6. Rollout

Follow the [rollout order and live consumer roster](../knowledge/contracts/023-release-and-compatibility-rollout.md).
Treat each root as the rollout boundary and update all affected child packages.
