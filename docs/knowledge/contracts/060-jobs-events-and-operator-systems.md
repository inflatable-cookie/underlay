# Contract: Jobs Events and Operator Systems

Status: active
Owner: repo maintainers
Depends on: `040-storage-blob-and-media-systems.md`

## Purpose

Define the shared async and operator-facing infrastructure contract Underlay
owns across background jobs, scheduled tasks, domain events, audit logs, email,
rate limiting, and security alerts.

This contract covers:

- the background job queue, runner, store, scheduler, dead-letter, and job
  event model
- the outbox/domain-event seam
- audit entry, writer, and query helpers
- email adapter, manager, message, and optional template-engine surfaces
- pluggable rate-limiting backends
- shared security-alert signal evaluation and persistence seams

It does not define app-local admin routes, staff workflows, notification
policy, or operator UX. Those build on this layer and belong elsewhere.

## Sources of Truth

Primary:

- [`rust/crates/underlay-jobs/src/lib.rs`](../../../rust/crates/underlay-jobs/src/lib.rs)
- [`rust/crates/underlay-jobs/src/types.rs`](../../../rust/crates/underlay-jobs/src/types.rs)
- [`rust/crates/underlay-jobs/src/store.rs`](../../../rust/crates/underlay-jobs/src/store.rs)
- [`rust/crates/underlay-jobs/src/runner.rs`](../../../rust/crates/underlay-jobs/src/runner.rs)
- [`rust/crates/underlay-jobs/src/registry.rs`](../../../rust/crates/underlay-jobs/src/registry.rs)
- [`rust/crates/underlay-jobs/src/scheduler.rs`](../../../rust/crates/underlay-jobs/src/scheduler.rs)
- [`rust/crates/underlay-jobs/src/dead_letters.rs`](../../../rust/crates/underlay-jobs/src/dead_letters.rs)
- [`rust/crates/underlay-jobs/src/job_events.rs`](../../../rust/crates/underlay-jobs/src/job_events.rs)
- [`rust/crates/underlay-jobs/src/postgres/mod.rs`](../../../rust/crates/underlay-jobs/src/postgres/mod.rs)
- [`rust/crates/underlay-jobs/src/postgres/repository.rs`](../../../rust/crates/underlay-jobs/src/postgres/repository.rs)
- [`rust/crates/underlay-jobs/src/postgres/postgres_scheduled.rs`](../../../rust/crates/underlay-jobs/src/postgres/postgres_scheduled.rs)
- [`rust/crates/underlay-jobs/src/postgres/outbox.rs`](../../../rust/crates/underlay-jobs/src/postgres/outbox.rs)
- [`rust/crates/underlay-jobs/src/events/mod.rs`](../../../rust/crates/underlay-jobs/src/events/mod.rs)
- [`rust/crates/underlay-db/src/audit/mod.rs`](../../../rust/crates/underlay-db/src/audit/mod.rs)
- [`rust/crates/underlay-db/src/audit/entry.rs`](../../../rust/crates/underlay-db/src/audit/entry.rs)
- [`rust/crates/underlay-db/src/audit/writer.rs`](../../../rust/crates/underlay-db/src/audit/writer.rs)
- [`rust/crates/underlay-db/src/audit/query.rs`](../../../rust/crates/underlay-db/src/audit/query.rs)
- [`rust/crates/underlay-email/src/lib.rs`](../../../rust/crates/underlay-email/src/lib.rs)
- [`rust/crates/underlay-email/src/adapter.rs`](../../../rust/crates/underlay-email/src/adapter.rs)
- [`rust/crates/underlay-email/src/manager.rs`](../../../rust/crates/underlay-email/src/manager.rs)
- [`rust/crates/underlay-email/src/types.rs`](../../../rust/crates/underlay-email/src/types.rs)
- [`rust/crates/underlay-email/src/templates.rs`](../../../rust/crates/underlay-email/src/templates.rs)
- [`rust/crates/underlay-auth/src/ratelimit/mod.rs`](../../../rust/crates/underlay-auth/src/ratelimit/mod.rs)
- [`rust/crates/underlay-auth/src/ratelimit/backend.rs`](../../../rust/crates/underlay-auth/src/ratelimit/backend.rs)
- [`rust/crates/underlay-auth/src/ratelimit/config.rs`](../../../rust/crates/underlay-auth/src/ratelimit/config.rs)
- [`rust/crates/underlay-db/src/security_alerts/mod.rs`](../../../rust/crates/underlay-db/src/security_alerts/mod.rs)
- [`rust/crates/underlay-db/src/security_alerts/types.rs`](../../../rust/crates/underlay-db/src/security_alerts/types.rs)
- [`rust/crates/underlay-db/src/security_alerts/detector.rs`](../../../rust/crates/underlay-db/src/security_alerts/detector.rs)

Supporting:

- [`docs/knowledge/architecture/010-package-map.md`](../architecture/010-package-map.md)
- [`docs/knowledge/architecture/020-rust-api-foundation.md`](../architecture/020-rust-api-foundation.md)

If these diverge, the shared code wins.

## Contract Goal

Underlay should provide one reusable operator-facing infrastructure layer with
clear seams:

- async work is durable and observable
- scheduled work is declarative and overlap-aware
- domain events have a reliable append/process path
- audit and security signals are retained as first-class operator evidence
- email and rate limiting are pluggable service seams, not app rewrites

The goal is a shared control plane, not an app-specific admin stack.

## Shared Boundary

### Job system spine

`underlay-jobs` is the async infrastructure anchor.

Core pieces:

- `Job`
- `JobStatus`
- `JobConfig`
- `BackoffStrategy`
- `BackoffJitter`
- `JobProgress`
- `JobHandler`
- `JobHandlerError`
- `JobStore`
- `fetch_next_with_claim_id()`
- `supports_claim_reconciliation()`
- `reconcile_claim()`
- `JobRegistry`
- `JobRunner`
- `JobRunnerConfig`
- `JobRunnerShutdownError`
- `ShutdownController`
- `ShutdownReceiver`
- `ShutdownTiming`
- `JobInterruptionOutcome`
- `JobOutcomeResolution`

Rules:

- the shared queue model is durable, typed by `job_type`, and payload-driven
- handlers register by stable job-type string
- retries, timeout, overlap policy, progress tracking, and priority are part of
  the shared job contract
- `JobRunner` owns fetch/dispatch/retry completion semantics, not business
  logic
- polling mode is the generic baseline; notification mode is the production
  recommendation when supported
- timed graceful shutdown uses one stable drain deadline anchored to the first
  shutdown signal (`signal_time + drain_timeout`); repeated signals are ignored
  and cannot extend, shorten, or duplicate drain work
- the full drain window belongs to in-flight work; `settlement_timeout` is a
  separate bounded window after the drain deadline for recording an
  interruption, resolving a completed outcome, rolling back an unfinished
  attempt, or reconciling an ambiguous claim
- shutdown stops new claims immediately, lets an in-flight job finish normally
  before the drain deadline, and otherwise cancels it and records durable
  interruption evidence through `JobStore::interrupt_claimed`
- the first signal starts both durable shutdown paths concurrently: the
  shutdown marker write and—when the store supports pre-release—the pre-release
  transaction that moves the active timed claim to a fenced pending row with
  its original claim identity. The handler keeps the rest of the drain window.
  A crash while pre-release is in flight can still find the committed marker
  for recovery's shutdown grace, while a crash while the marker response is
  delayed can still find pending work from the committed pre-release. After
  either write commits, the work is recoverable for retry without an extra
  unmarked crash grace. A handler that completes during drain records its
  outcome resolution against the preserved identity (applied immediately), and
  an unfinished handler at the drain deadline updates that pending interruption
  reason. If both writes fail or lose ownership, the unfinished claim is
  interrupted immediately so the work is durable for retry
- the timed runner polls the claim heartbeat concurrently with handler
  progress, marker/pre-release, shutdown signal, and drain deadline. Each
  heartbeat call is bounded (1s) and the total time without a successful
  heartbeat is bounded to 3s, below the 5s recovery freshness window: if calls
  fail or hang for that budget, the live handler is cancelled and the claim is
  interrupted to pending before recovery can release it to a replacement. A
  stalled heartbeat call never blocks a ready handler or shutdown observation.
  Lost heartbeat ownership before shutdown aborts the handler and returns the
  claim to polling; during drain an unresolved pre-release fence protects the
  handler until settlement. Recovery also refuses to release a timed claim
  while its heartbeat is fresh, so a recovery pass during an original handler
  before any shutdown signal cannot reset it or let a replacement claim while
  the original is still running
- once a handler completes, its success/failure outcome write gets a bounded
  primary settlement cutoff; on timeout or write error it falls back to
  `JobStore::record_outcome_resolution`, which records the final outcome in a
  separate durable resolution row without touching a locked job row. Recovery
  applies the resolution instead of resetting/rerunning completed work. If the
  fallback also fails or misses the final settlement deadline, timed shutdown
  fails explicitly with `JobRunnerShutdownError::OutcomeSettlementUnresolved`
- a timed Postgres claim atomically records a recoverable-claim marker in the
  same claim UPDATE; if the worker crashes before writing an outcome or
  interruption, `reset_stalled` recognizes the marker on the final permitted
  attempt and grants one durable per-job ordinary shadow retry (restoring the
  attempt) rather than dead-lettering it. A committed shutdown marker matching
  the running claim is durable shutdown evidence and always preserves retry
  when recovery applies it, including across repeated marked shutdown crashes
  and after the ordinary grace was spent. Unmarked ordinary crashes consume the
  one-shot ordinary grace and a second unmarked crash dead-letters, so a
  handler that keeps crashing without new shutdown evidence cannot retry
  forever
- timed claim fetch requires `supports_claim_reconciliation`: stores that
  support it use a unique claim id and reconcile a potentially committed claim
  after a cancelled fetch, while unsupported stores fail immediately with
  `ClaimReconciliationUnsupported` instead of hanging on a fetch or dropping an
  unreconcilable claim
- an unsupported claim capability, an unresolved claim reconciliation, or an
  interruption disposition that misses its settlement deadline fails the timed
  shutdown via `JobRunnerShutdownError` instead of silently losing the claim
- a panicking or failing job during drain records its normal failure outcome;
  it is not also treated as an interruption

Crash recovery is guaranteed once either durable shutdown write commits: a
crash after the shutdown marker or pre-release commits retries without losing
the job. A crash before either commits leaves no durable shutdown evidence and
is indistinguishable from an unmarked ordinary crash: it consumes ordinary
attempt/grace accounting and may dead-letter after the ordinary limit (a
consistently crashing handler must not retry forever). Dead-lettered jobs remain
visible through the dead-letter listing/`platform.job_dead_letter`, and an
operator can requeue them.

### Job persistence and Postgres implementation

The job contract lives at the `underlay-jobs` root. Enable `postgres` for
`underlay_jobs::postgres`, the concrete Postgres runtime.

Core pieces:

- `JobRepository`
- `RepoError`
- `claim_batch()`
- `mark_running()`
- `mark_succeeded()`
- `mark_failed()`
- `interrupt_claimed()`
- `begin_shutdown_drain()`
- `interrupt_claimed_in_tx()`
- `reconcile_claim()`
- job migration SQL exposed from the module

Rules:

- the shared Postgres path uses durable queue records with explicit status
  transitions
- claim semantics rely on `FOR UPDATE SKIP LOCKED`
- when a job or scheduled task is due, a retry's date and a heartbeat's age all use the
  database's clock, so a worker whose own clock is wrong claims nothing early or late
- retry and failure storage semantics belong in the shared repo implementation,
  not in each app’s handlers
- interruption disposition atomically fences the running claim (attempt count,
  claiming worker, and claim timestamp), restores the attempt increment taken
  at claim, clears active claim fields, records the interruption reason in
  `last_error`, and returns the row to `pending` so a replacement worker can
  retry it without dead-lettering or attempt inflation
- a stale interruption against a reclaimed or completed attempt is fenced as
  `LostOwnership` and cannot modify the new owner
- Postgres claims use a caller-supplied unique claim id and a transaction-scoped
  advisory lock; reconciliation acquires the same lock so it waits for any
  in-flight claim transaction to commit or roll back, then restores a committed
  running row to `pending` with its attempt restored and claim fields cleared
- timed claims set the recoverable-claim marker in that same claim UPDATE;
  `mark_succeeded` clears it, `mark_failed`/`interrupt_claimed` replace it with
  the durable outcome reason, and `reset_stalled` restores the claimed attempt
  for retry instead of consuming or dead-lettering the last attempt. Timed
  runner claims refresh `heartbeat_at` through `JobStore::heartbeat_claimed`;
  `reset_stalled` does not reset a timed running claim whose heartbeat is fresh
- `reset_if_stalled` looks at the job's age again with the row locked, so a job that has a new
  worker since `find_stalled` listed it keeps that worker
- `begin_shutdown_drain` atomically restores a running timed claim to a fenced
  pending row, records its recovered claim identity/configured fence timeout,
  and writes the durable shutdown marker in one transaction
- `record_outcome_resolution` writes `platform.job_outcome_resolution`
  independently of the locked job row, serialized per job with `reset_stalled`
  via a transaction advisory lock and fenced to the exact claim identity
  (attempts, claiming worker, and claim timestamp). It reports success only
  when the resolution belongs to the current running claim or to a pending
  recovery row with the same recovered claim identity, so stale lost-ownership
  outcomes are ignored without emitting events. `reset_stalled` applies a
  matching pending succeeded/failed resolution (including retry schedule or
  dead-letter) before ordinary recovery; a resolution from an older claim that
  arrives after recovery returned the job to pending is applied to that pending
  row immediately. Recovery records the original claim identity and sets a
  durable claim fence sized to the timed claim's configured settlement window
  (not a fixed constant), while atomic drain pre-release sets the fence to the
  configured drain plus settlement window; claim queries exclude jobs with a
  pending resolution
  or active fence, and pending-resolution application requires the recovered
  claim identity to match. A replacement therefore cannot claim during a valid
  late-fallback window, and stale resolutions cannot affect a replacement claim
  that reuses an attempt number
- untimed job/outbox paths guard the optional resolution tables with
  `to_regclass` checks so existing callers can upgrade without applying
  `SHUTDOWN_RESOLUTION_SQL` first; adopting timed outcome resolution,
  pre-release, or the one-shot crash grace requires migration 0005
- the repository and scheduler require migration 0006, which has no
  `to_regclass` guard; apply it before deploying the build
- LISTEN/NOTIFY is an optimization layer over a durable queue, not the source
  of truth

### Scheduled tasks

Recurring work is a first-class extension of the shared job system.
Pure scheduler configuration remains part of the job contract. The
Postgres-bound scheduler runtime lives in `underlay_jobs::postgres`.

Core pieces:

- `ScheduledTask`
- `ScheduledTaskDefinition`
- `ScheduledTaskRepository`
- `Scheduler`
- `SchedulerConfig`
- `PgJobNotifier`
- `JOB_NOTIFY_CHANNEL`

Rules:

- scheduled tasks are code-registered definitions persisted into durable task
  rows
- cron schedule parsing and due-task evaluation belong to the shared scheduler
- registration never re-enables a task staff disabled. `disable_stale` sets
  `retired_at` on the enabled tasks it disables, and only those are enabled again
  when the code brings them back
- the scheduler records `platform.job.scheduled_task_id` on each job it creates.
  Success stamps `last_completed_at` on that task only, never by `job_type`. A
  dead-letter retry keeps the link; ad-hoc jobs have none
- overlap prevention is explicit per task
- scheduled tasks create jobs; they are not a separate execution model
- notification support improves responsiveness but must still tolerate missed
  notifications through fallback polling

### Dead-letter and failure handling

Failed async work is first-class operator data.

Core pieces:

- `DeadLetter`
- `DeadLetterFilters`
- `DeadLetterStore`
- `JobFailureOutcome`
- `PgDeadLetterRepository`

Rules:

- exhausted or permanently failed jobs become dead-letter records
- retrying dead letters produces new job ids
- archiving old dead letters is a supported maintenance operation
- operator inspection and remediation depend on this retained failure history

### Job event stream

Underlay owns an internal event sink seam around job lifecycle changes.

Core pieces:

- `JobEvent`
- `JobEventSink`
- `JobEventHub`

Rules:

- job events are internal operator/observability hooks, not a replacement for
  durable job state
- sinks must tolerate fan-out semantics from the shared runner/repo path
- event payloads reflect lifecycle transitions like enqueue, claim, start,
  fail, complete, and dead-lettering

The concrete Postgres adapter exposes transaction-scoped transitions using
[Contract 021](021-database-migration-and-schema-workflow.md).
`JobRepository::enqueue_in_tx` and `PgDeadLetterRepository::retry_in_tx` leave
in-process notifications to the caller. Call `JobRepository::emit_enqueued`
after a successful commit. The pool entry points emit automatically.
Postgres delivers trigger-based LISTEN/NOTIFY wake-ups on commit.

### Domain events and outbox

Underlay owns a shared event-append and reliable outbox-processing seam.

Core pieces:

- `DomainEvent`
- `NewDomainEvent`
- `DomainEventWriter`
- `OutboxEvent`
- `OutboxConfig`
- `OutboxNotifier`
- `OutboxProcessor`
- `OutboxShutdownError`
- `DOMAIN_EVENT_NOTIFY_CHANNEL`

Rules:

- `underlay_jobs::events` owns domain event types, the writer trait and schema.
  The `events` feature exposes them independently of the Postgres runtime.
- apps own their `DomainEventWriter` implementations. For the recommended
  `platform.domain_events` schema, `underlay_jobs::postgres::outbox::append_event_in_tx`
  is the reference writer for app transactions
- reliable asynchronous processing uses the outbox pattern, not in-request
  best-effort dispatch
- the Postgres jobs adapter owns the durable claim/process/mark-processed model
  and LISTEN/NOTIFY wake-up path
- LISTEN/NOTIFY is a wake-up mechanism layered on top of durable outbox rows;
  `OutboxNotifier` needs a session-mode connection, and transaction-pooled
  deployments run polling without it
- outbox handlers mark events processed only after successful handling
- a failed or timed-out attempt saves `attempts`, `last_error` and
  `next_attempt_at` on the event row in the claim transaction. Backoff uses the
  database's clock and holds across restarts and replicas
- an event that fails `OutboxConfig::max_attempts` times (default 20) gets
  `failed_at` and is not claimed again until staff clear it. Success clears
  `last_error` and `next_attempt_at`
- an attempt interrupted by shutdown or by the process dying is not counted
- the processor requires the retry columns from `DOMAIN_EVENTS_SQL` or migration
  0007
- outbox loops expose timed graceful shutdown alongside the untimed shutdown
  future variants: the first signal stops new claims, an in-flight handler gets
  the full drain window and may commit before its deadline, and a deadline
  interruption rolls back the claim transaction under the settlement window so
  the event stays unprocessed and retryable
- after a handler succeeds, the processed update and commit gets a bounded
  primary settlement cutoff; on timeout or write error the processor records a
  durable completion row in `platform.domain_event_completion` while it still
  holds the event row lock, so a competing processor cannot claim the event in
  the gap. Reconciliation consumes and applies only the completion rows visible
  to a single transaction snapshot, the claim query excludes any event with a
  completion row, and after acquiring the row lock the processor performs a
  fresh-statement completion recheck to fence a competing claim that took an
  older snapshot before the completion committed. If the fallback also fails
  or misses the settlement deadline, timed shutdown returns
  `OutboxShutdownError::UnresolvedDisposition`
- before a handler starts and while rolling back a failed/interrupted attempt,
  timed outbox shutdown bounds transaction acquisition, claim query, and
  rollback with the drain/settlement deadlines; an unresolved disposition fails
  with `OutboxShutdownError` instead of holding shutdown indefinitely
- timed outbox shutdown never marks an interrupted event processed and keeps
  the same first-signal deadlines across repeated signals
- the outbox table name stays `platform.domain_events`; apps with another
  schema rename their table rather than adding a table-name setting

### Audit log contract

`underlay_db::audit` (feature `audit` on `underlay-db`) owns the reusable audit-entry and query seam over app-owned
tables.

Core pieces:

- `AuditAction`
- `AuditEntry`
- `AuditLogRow`
- `AuditTable`
- `append_audit_log_to_table()`
- `append_audit_log_to_table_async()`
- `AuditLogFilters`
- `list_audit_logs_from_table()`
- `get_audit_log_by_id_from_table()`
- `count_audit_logs_from_table()`

Rules:

- audit logs use app-owned schema/table locations but share one retained
  entry/query model
- typed table config is the API boundary; raw string table-name helpers are not
  retained
- the shared contract is the row shape, write helpers, filters, and query
  semantics, not a fixed shared migration-owned table
- audit entries capture actor, action, resource identity, details, correlation
  id, and IP address
- shared audit actions provide a common baseline but allow custom extensions
- append success confirms the INSERT statement finished. For required audit
  evidence, append through the mutation's transaction executor and commit
  both together. The fire-and-forget helper is for optional events.
- audit is retained operator evidence, not just debug logging

### Email infrastructure

`underlay-email` owns a pluggable outbound email service seam. Reliable delivery,
suppression and consent live in `underlay-delivery`, under
[contract 061](061-message-delivery-and-consent.md), and build on the jobs above.

Core pieces:

- `EmailAddress`
- `Email`
- `EmailBuilder`
- `DeliveryOutcome`
- `EmailAdapter`
- `EmailManager`
- `EmailManagerConfig`
- `AdapterType`
- `SmtpConfig`
- `SesConfig`
- `PostmarkConfig`
- `MailStreams`
- `DevCaptureConfig`
- optional `EmailTemplateEngine`
- optional `EmailContext`

Rules:

- email sending is adapter-based
- the manager owns default-from composition and high-level send flow
- message composition is explicit and typed
- template rendering is optional convenience, not a required part of the core
  email contract
- if used, template rendering belongs to the shared email system rather than
  leaking Tera-specific concerns into unrelated packages
- local development delivery should use SMTP against the Effigy-provided Mailpit
  service
- DB-backed email capture and `/system/emails` admin/API surfaces are deprecated
  and must not be added to new Underlay apps
- legacy `dev_capture` config aliases may map to SMTP during compatibility
  cleanup, but they must not imply a retained captured-email store

### Rate limiting

`underlay_auth::ratelimit` owns the generic rate-limit backend contract.

Core pieces:

- `RateLimitBackend`
- `RateLimitConfig`
- `RateLimitResult`
- `InMemoryBackend`

Rules:

- rate limiting is backend-pluggable
- the shared contract covers check, increment, reset, and combined
  check-and-increment behavior
- the in-memory backend is a convenience implementation, not the implied
  production backend for every app
- rate limits are reusable infrastructure, not auth-only logic

### Security alerts

`underlay_db::security_alerts` (feature `security-alerts` on `underlay-db`) owns a thin shared login-security signal layer.

Core pieces:

- `SecurityAlertConfig`
- `SecurityAlertType`
- `LoginAttemptSignalCounts`
- `SecurityAlertEventInput`
- `LoginAttemptsTable`
- `SecurityAlertEventsTable`
- `SecurityAlertTables`
- `evaluate_alerts()`
- `load_ip_signal_counts_from_table()`
- `has_recent_alert_in_table()`
- `insert_alert_event_into_table()`

Rules:

- shared security alerts are signal evaluation and deduped persistence helpers,
  not a full notification product
- consuming apps own how login attempts are recorded and how alerts are sent
- typed table config is the API boundary; raw string table-name helpers are not
  retained
- cooldown and threshold logic are shared config, so alerting behavior is
  portable across apps

## Invariants

- async work is durable state first, notification second
- scheduled tasks are a job producer, not a separate execution universe
- dead letters and audit rows are retained operator evidence
- domain events must have a reliable append/process path
- email, rate limiting, and security alerts remain seam-based and backend
  pluggable
- shared operator infrastructure must stay app-agnostic even when it enables
  rich admin/system pages downstream

## Extension Points

Allowed:

- app-local job handlers registered through the shared registry
- custom `JobStore`, `DomainEventWriter`, `RateLimitBackend`, and `EmailAdapter`
  implementations
- app-specific audit table names and custom audit actions
- app-local notification policy for dead letters, alerts, and email
- provider/backend expansion beyond current SMTP/SES/dev-capture and in-memory
  implementations

Not allowed:

- collapsing queue semantics into fire-and-forget in-process tasks
- treating LISTEN/NOTIFY as durable queue state
- moving operator/admin page behavior back down into the shared async crates
- replacing retained audit or dead-letter evidence with transient logs only

## Known Drift And Assessment Hooks

Current drift worth assessing later:

- `underlay_jobs::events` and `underlay_jobs::postgres::outbox` both define parts of
  the domain event/outbox story, so the ownership line between the pure event
  contract and the processor/runtime path should be checked
- audit and security-alert raw-string table wrappers were removed after the
  six-consumer typed-table rollout
- `SchedulerConfig` is exported from `underlay-jobs` while the actual scheduler
  runtime lives in `underlay_jobs::postgres`, which keeps dependencies clean but
  still deserves future config-vs-runtime assessment
- email templating is optional and shared, but later assessment should confirm
  whether it still earns retained Underlay ownership versus app-local message
  composition

These are assessment hooks, not reasons to widen the contract.

## Assessment Questions

Use this contract to judge later implementation work:

- does a proposed async/operator feature belong in the shared control plane or
  in app-local admin workflows
- are durable state, notifications, and handler execution still cleanly
  separated
- do audit, dead-letter, and security-alert seams preserve operator evidence
  well enough to support system pages
- are email and rate-limit backends still truly pluggable
- does the event/outbox story remain coherent across `underlay_jobs::events` and
  `underlay-jobs`

## Next Task

Execute `g04.008`: write `070-nightfire-and-migration-systems.md`.
