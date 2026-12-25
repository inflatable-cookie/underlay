# Contracts

Contracts hold durable reference artifacts such as schemas, inventories, and
machine-readable policy files.

## Current contracts

| Contract | Scope | Description |
|----------|-------|-------------|
| [010-foundation-primitives-and-envelopes.md](010-foundation-primitives-and-envelopes.md) | M | Shared id, success-envelope, error-envelope, and validation-boundary contract |
| [020-http-transport-and-server-boundary.md](020-http-transport-and-server-boundary.md) | M | Shared Rust and TS HTTP helpers for envelopes, query, pagination, cookies, context, caching, and CSP/security headers |
| [021-database-migration-and-schema-workflow.md](021-database-migration-and-schema-workflow.md) | M | Shared durable schema migration, dev-overlay, reset/replay, and proof contract for normal Underlay app databases |
| [022-testing-posture-and-shared-harnesses.md](022-testing-posture-and-shared-harnesses.md) | M | Shared minimum and strong proof posture plus shared Rust/TS harness usage contract for normal Underlay app packages |
| [023-release-and-compatibility-rollout.md](023-release-and-compatibility-rollout.md) | M | Shared fleet rollout, deprecation-window, upgrade-note, and compatibility-retirement proof contract for Underlay changes that affect consumer repos |
| [024-new-app-bootstrap-and-bring-up.md](024-new-app-bootstrap-and-bring-up.md) | M | Single-repository `apps/*`/`packages/*` workspace topology, root Bun manifest, dependency, docs-authority, Effigy-first bootstrap, and bring-up contract for normal Underlay apps |
| [025-rust-app-runtime-assembly-and-router-topology.md](025-rust-app-runtime-assembly-and-router-topology.md) | M | Shared Rust API workspace shape, thin entrypoint posture, `AppState`, router builder, middleware order, and operational endpoint/runtime assembly contract |
| [026-route-families-and-access-model.md](026-route-families-and-access-model.md) | M | Shared route-family taxonomy and access-model contract for runtime, shared, front/public, and admin API surfaces |
| [027-api-canonical-path-cutovers-and-compatibility-retirement.md](027-api-canonical-path-cutovers-and-compatibility-retirement.md) | M | Shared canonical-path migration, compatibility-alias, and retirement-order contract for API route cutovers |
| [028-runtime-surface-and-openapi-maturity-levels.md](028-runtime-surface-and-openapi-maturity-levels.md) | M | Shared runtime maturity ladder for health, metrics, OpenAPI JSON, and Swagger exposure across Underlay API apps |
| [029-non-resource-workflow-action-route-grammar.md](029-non-resource-workflow-action-route-grammar.md) | M | Shared workflow-action naming and placement contract for non-CRUD verbs such as restore, purge, reorder, complete, skip, claim, and release |
| [030-auth-and-session-systems.md](030-auth-and-session-systems.md) | L | Shared auth provider, session, credential-family, browser auth-store, passkey, OAuth, and retained workflow-shell contract, plus the decided design for whole sign-in and account flows |
| [031-config-and-secrets.md](031-config-and-secrets.md) | M | Shared config classes, env naming, typed-config layering, local secret posture, and bootstrap-boundary contract for normal Underlay apps |
| [032-openapi-quality-and-declaration.md](032-openapi-quality-and-declaration.md) | M | Shared minimum versus strong OpenAPI route declaration, envelope-typing, helper/status schema, and anonymous-object quality contract for normal Underlay APIs |
| [033-error-codes-and-operator-audit.md](033-error-codes-and-operator-audit.md) | M | Shared stable error-code, privileged-mutation audit, workflow-action audit, and operator-evidence contract for normal Underlay app workflows and admin mutations |
| [121-underlay-app-review-checklist-and-audit-artifact.md](121-underlay-app-review-checklist-and-audit-artifact.md) | M | Shared consumer-audit checklist contract plus machine-readable review artifact for contract-backed app reviews across the Underlay app family |
| [040-storage-blob-and-media-systems.md](040-storage-blob-and-media-systems.md) | M | Shared DB/bootstrap, soft-delete, blob adapter, storage-key, and lower media repository/storage contract |
| [immutable-verified-blob-promotion.md](immutable-verified-blob-promotion.md) | M | Verified media publication: bounded capture, create-only writes, and verified staging-to-destination blob promotion |
| [050-media-library-and-usage.md](050-media-library-and-usage.md) | L | Shared media asset, usage-graph, structured-content sync, and migration replay contract |
| [051-media-library-fleet-capability-policy.md](051-media-library-fleet-capability-policy.md) | M | Shared fleet policy for whether the full admin media family is required across the four consumer apps and how full / partial / absent media capability is classified |
| [060-jobs-events-and-operator-systems.md](060-jobs-events-and-operator-systems.md) | M | Shared job queue, scheduler, outbox, audit, email, rate-limit, and security-alert contract |
| [061-message-delivery-and-consent.md](061-message-delivery-and-consent.md) | L | Decided design for shared message delivery, provider events, suppression, unsubscribe and consent records, and how consumers move onto it |
| [062-payment-event-intake.md](062-payment-event-intake.md) | L | Receiving payment provider events (built), and the decided design for keeping payment and subscription state, and how consumers move onto it |
| [063-privacy-requests-retention-and-audit.md](063-privacy-requests-retention-and-audit.md) | L | The register of personal data and its check (built), and the decided design for privacy requests, holds, timed deletion and the restore runbook, and how consumers move onto it |
| [070-nightfire-and-migration-systems.md](070-nightfire-and-migration-systems.md) | L | Shared Nightfire durable value, strategy, TS runtime shell, and migration-core pipeline/replay contract |
| [080-ai-runtime-and-suggestions.md](080-ai-runtime-and-suggestions.md) | M | Shared Rust AI runtime, resilience/fallback helpers, suggestion query contract, and thin TS suggestion-param shell |
| [090-ts-runtime-and-client-orchestration.md](090-ts-runtime-and-client-orchestration.md) | L | Retained `runtime/*` subpath model, browser auth/controller layer, SvelteKit glue, and client-side orchestration seam |
| [095-generated-api-client-and-transport.md](095-generated-api-client-and-transport.md) | M | OpenAPI command generator, instance-scoped `ApiTransport`, opt-in `ResponseCache`, CSRF lifecycle, default no-retry 429 posture, `credentials: "omit"` public calls, and strict wire-naming preservation |
| [100-shared-patterns-and-workflow-shells.md](100-shared-patterns-and-workflow-shells.md) | L | Shared SPA form shell, auth-aware loading, relation selector, list/reorder/upload controllers, optimistic helpers, and retained workflow-shell contract |
| [110-admin-template-system.md](110-admin-template-system.md) | L | Shared three-level admin template system contract for list/detail/form page shapes, section reuse, and declarative extension |
| [111-consumer-template-adoption-and-exception-policy.md](111-consumer-template-adoption-and-exception-policy.md) | M | Shared consumer adoption, exception, and review-posture contract for when admin apps must use the retained page, trash, and card templates |
| [115-admin-resource-api-shapes.md](115-admin-resource-api-shapes.md) | M | Shared list/detail/tab API shape contract for page-shaped admin resource surfaces and child collection tabs |
| [116-canonical-collection-routes-and-query-profiles.md](116-canonical-collection-routes-and-query-profiles.md) | M | Shared canonical route, query-profile, and command-posture contract for page, selector, and filter collection consumers |
| [117-hybrid-collection-shells.md](117-hybrid-collection-shells.md) | M | Shared hybrid collection-shell contract for root/tab list surfaces with batch, reorder, and transform-launch behavior |
| [118-front-and-shared-read-api-shapes.md](118-front-and-shared-read-api-shapes.md) | M | Shared front/public/shared read envelope and helper-vs-resource shape contract for non-admin read surfaces |
| [119-helper-search-and-lookup-route-catalogue.md](119-helper-search-and-lookup-route-catalogue.md) | M | Shared helper-route naming and bounded envelope contract for lookup, search, suggest, detect, requirements, and status routes |
| [120-tooling-testing-and-contract-artifacts.md](120-tooling-testing-and-contract-artifacts.md) | M | Shared Rust/TS test harnesses, migration/schema devtools, guardrail scanners, and machine-readable contract-artifact boundary |
| [122-rust-public-api-inventory.md](122-rust-public-api-inventory.md) | M | Rust public API classification and first typed-boundary migration gates for the `g06` platform-contract transition |
| [123-local-rust-routing-and-scratch-placement.md](123-local-rust-routing-and-scratch-placement.md) | L | Local-host Oxide routing for this checkout, the remaining Cargo uses by class, matched-load clean-build timing comparisons, and agent/proof scratch placement on the Builds volume |
| [release.md](release.md) | M | Immutable Git-tag release steps, synchronized version gates, verification, and rollback posture |
| [writing-style.md](writing-style.md) | M | Glue-light internal writing style, end-of-turn reply shape, and link conventions for agents and operators |

## Supporting artifacts

- [app-review/underlay-app-review-checklist.json](app-review/underlay-app-review-checklist.json)
  is the retained machine-readable review checklist artifact for consumer-app
  audits.
- [media-capability/fleet-media-capability-matrix.csv](media-capability/fleet-media-capability-matrix.csv)
  is the retained fleet media capability inventory artifact.

## Test database boundary

Whole-app fixed-schema database suites stay app-owned; `TestDb` is the shared
single-schema seam.
