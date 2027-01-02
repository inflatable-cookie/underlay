# Rust changelog

Earlier releases are in the [combined changelog](../CHANGELOG.md).

## [Unreleased]

### Breaking

- **New migrations for auth, delivery and payments.** `check_schema` in each crate asks for
  them at start-up. `auth.session` now refuses a row whose `is_active` and `status`
  disagree, so first make your own writes set both.
  [Upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-last-use-session-states-message-sources-and-list-indexes)
- **`underlay-jobs` needs two new migrations.** Apply `0006_add_job_scheduled_task.sql`
  (`JOB_SCHEDULED_TASK_SQL`) before deploying, and `0007_add_domain_event_retries.sql`
  (`DOMAIN_EVENT_RETRIES_SQL`) if you have `platform.domain_events`. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-schedule-state-and-outbox-retries).
- **Outbox events stop retrying after `OutboxConfig::max_attempts` failures (default 20).**
  The event then gets `failed_at` and waits for staff.

### Added

- `auth.users.last_active_at` and `Accounts::last_active_at`: when an account was last used,
  noted at most once an hour when a session starts, refreshes or is raised. It outlives the
  account's sessions.
- `from_source` on `ServiceMessage`, `OptionalMessage`, `GroupMessage` and `InAppMessage`
  stores the product's campaign or automation ID in `delivery.message.source_id`, which is
  indexed and stays when a person is forgotten.
- Indexes for listing payments, payment events and delivery events newest first, and for
  finding a payment's subscription.
- `Payments::is_held_on` takes the caller's `PgConnection` and answers like `is_held`, without
  taking a second connection from the pool. Use it inside a transaction you already have open.

### Fixed

- Registering scheduled tasks no longer turns a task staff disabled back on. A task that
  was disabled only because the code dropped it is enabled again when the code brings it back.
- `last_completed_at` is stamped only on the scheduled task that created the job, not on
  every task with the same `job_type`.
- Outbox attempts, backoff and the last error are saved on the event, so they survive
  restarts and are shared between processors.

### Changed

- The `platform.events` privacy class deletes an event that ran out of attempts once its
  period has passed since `failed_at`.

## [0.23.0] - 2026-12-29

### Changed

- No changes in this train; released in lockstep at 0.23.0.

## [0.22.0] - 2026-12-26

### Breaking

- **Breaking:** Nightfire 0.7 integrations and wrappers were removed; use Nightfire 1.0 directly. See the [upgrade guide](../docs/guides/190-upgrade-compatibility.md).

- **Delivery and payments drop the unreleased cutover APIs.** Remove the build and stage
  settings and supply `PaymentSettings::product`. The original delivery and payment
  migrations changed in place. Early commit-pin adopters replace those copies and rebuild
  their disposable databases. See the adoption steps for
  [delivery](../docs/guides/190-upgrade-compatibility.md#adopting-message-delivery) and
  [payments](../docs/guides/190-upgrade-compatibility.md#adopting-payment-events).

- The compatibility preset constructor was renamed to
  `RenditionConfig::square_thumbnails_128()` in `underlay-storage`, with no
  alias for the previous name. The preset values are unchanged (128px square
  thumbnails, quality 80, rendition name `thumb_128`, previews off). Callers
  of the previous name must move to the new constructor; there is no behavior
  change for other callers. Before 1.0 this takes the next minor version for
  both trains at release time.

### Fixed

- Body-mode account calls refuse a refresh cookie even when its value is empty.

- `Privacy::plan` now counts unnamed rows (`PlannedClass::nameless`) under the account's
  present address in any spelling before approval, matching the plan read after approval,
  without adding the address to `known_as` or treating those rows as theirs.

### Changed

- **The Google sign-in cookie is a `__Host-` cookie when cookies are secure.** The
  shared `google_*` handlers now name it `__Host-{prefix}google_sign_in` and set
  `Secure`, `Path=/` and no `Domain`, including a configured one, and read only that
  name, so another subdomain cannot plant it. Over plain HTTP the plain
  `{prefix}google_sign_in` name stays on the refresh cookie's path. On a shared
  device it has no `Max-Age`. No proxy needs to rewrite cookie paths or domains for
  it. `auth.email_send_failed` also takes its shared 500 status from `http_status`,
  as contract 030's table says.
  See the [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-shared-web-handlers).
- **Messaging clean-up (breaking).** Set `SendSettings::history_days`, apply
  `DELIVERY_RETENTION_SQL` and `DELIVERY_TOTALS_SQL`, and use the privacy schedule for
  delivery retention, with `underlay_privacy::messages_by_time` (feature `messages`).
  `Delivery::rehash_addresses` moves address-bearing rows after key promotion and
  reports the references left on old keys. Direct sends use `deliver`.
  `EmailAdapter::send`, `EmailManager::send`, `EmailManager::send_email` and
  `SendResult` were removed.
  [Upgrade steps](../docs/guides/190-upgrade-compatibility.md#messaging-clean-up)

- `underlay-jobs` claims a job when it is due by the database's clock, and dates claims and
  retries by it too. The scheduler decides by it as well. A worker whose clock ran behind used to leave due jobs waiting, and one
  ahead ran them early.
- `MailStreams::start` compares senders as they are sent, so two that differ only in
  spaces or case count as one. The SES adapter blames the sender for "not verified" only
  if SES names it. The Postmark adapter accepts a 404 or 422 only when it checks a stream.
- The config contract moves from 3.0 to 3.1 because only sample values in the
  `origin-rewrite` config fixture changed; no config keys, bindings, or loader
  behaviour changed, and consumers need do nothing. Impact class: `additive`.
  See the [combined changelog](../CHANGELOG.md).

### Added

- **`Kind::OwnDocument` in `underlay-privacy` (additive; one `match` arm if exhaustive).**
  Marks JSON that is wholly the person's own writing, such as formatted text with mixed lists
  and nested blocks. An export writes it exactly as stored, as a whole column or as a key
  inside `Kind::Json`, never counting it as unlisted or alerting; sibling keys keep their own
  rules, and `Kind::Json`, `Kind::OwnText` and `Kind::Plain` are unchanged. Elsewhere it is
  treated as `Kind::OwnText` (blanking clears it or drops it beside `Plain` keys). Nothing
  inside is checked, so never use it for another person's words or details, a staff note, a
  secret, or a storage key; files named inside need their own row and `Kind::File` column.
  Documents deeper than the `serde_json` reader allows (126 levels as a column, 125 inside a
  `Json` key, including the row wrapper) fail that export with an error and `ExportFailed`.
  No migration is needed; an app that matches exhaustively on `Kind` may need one more arm.
  See [contract 063](../docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md)
  and the
  [upgrade guide](../docs/guides/190-upgrade-compatibility.md#unreleased-exporting-formatted-text-inside-json-whole-kindowndocument).
- **Privacy step 5: proof clean-up, staff and person reads, and export table notes (additive,
  apart from one compile change on `Table`).** `underlay-privacy`'s schedule now cleans up old
  proof (`privacy.requests`, `privacy.holds` and `privacy.runs`), obeying dry-run-first, the
  20-row and 10% stop, holds and the shut door, while keeping live holds, unfinished deletions,
  requests with pending file removals, and anything a restore may still need. `Privacy` gains
  `list_requests`, `person_requests`, `export_access` (sharing `open_export`'s check),
  `ended_holds` and `hold` (`RequestFilter`, `RequestGroup`, `StaffRequest`, `RequestPage`,
  `ExportAccess`, `Hold`, `HoldPage`), all refused while the door is shut. `RequestGroup::Overdue`
  lists open requests due before the database's `now()`, soonest due first (one more `match`
  arm if exhaustive), and `limit: 0` gives the `total` without rows. `Table` gains
  `export_note` (a builder method and `pub export_note: Option<&'static str>`, shown escaped
  beside that table's file in `index.html`), set on `delivery.consent_record` in
  `parts::messages`. No migration is needed. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#adopting-proof-clean-up-and-privacy-reads-step-5).
- **A scripted Google for app tests.** `underlay-auth`'s `testing` feature (off by default)
  adds `underlay_auth::testing::ScriptedGoogle`, with a `GoogleOAuthService` to pass to
  `with_google`, `agree` and `deny` from a start's authorization URL, Gmail, Workspace and
  verified-but-unhosted people, and token or profile failures. It checks the client, secret,
  redirect, PKCE verifier and one-use codes. It is for tests only, holds no real account and
  calls nothing at Google; production builds have no setting for another endpoint. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#testing-sign-in-with-a-scripted-google).
- **Two staff reads for payments (additive, apart from one compile break).**
  `EventFilter` gains `payment: Option<PaymentId>`, so `list_events` can list the
  events of one payment; it combines with the other filters, and `total` follows it.
  A struct literal without `..Default::default()` needs the new field.
  `Payments::refunds_by_day` gives one row per UTC day and currency in
  `[start, end)` with the refund count and their sum in minor units, counting
  `pending` and `succeeded` refunds by `requested_at`; a range over 400 days, or
  ending before it starts, returns `payments.invalid`. Neither read needs a
  migration. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#staff-lists-one-payments-events-and-refunds-by-day).
- **A campaign keeps its totals when its messages are cleaned up.** `group_counts` returns the
  same answer before and after message clean-up and after an erasure, because deleting a
  message of a group adds it to the new `delivery.group_total` in the same transaction
  (migration `0005_keep_group_totals.sql`, `DELIVERY_TOTALS_SQL`; it belongs with the
  unreleased messaging clean-up, so apply 0004 and 0005 together). The table holds counts by
  status and reason and names nobody. `GroupCounts` gains `read`, how many in-app messages were
  read, a part of `Sent`. `clicked` no longer falls when a click record expires or someone is
  erased, and `Delivery::group_counts_for` reads several groups with one query.
  `group_left_out` still lists only people who are on file. An app that keeps such totals
  itself moves them once. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#messaging-clean-up).
- **Optional-mail preference read (additive).** `Delivery::optional_mail` lets a signed-in
  preference page show whether the person stopped all optional mail themselves. It does not
  wait behind sends and may return an answer that is a moment old; `lift_own_stop` checks again.
  A contact gets `NotStopped`, so a public form cannot learn whether an address is stopped.
- **Shared web handlers for the account flows.** The `accounts-http` feature of
  `underlay-auth` has an Axum handler for each flow, with fixed request and reply types. Apps
  mount the ones they want at their own paths, add their own fields to the signed-in reply
  with `SignedInFields`, and keep old error codes with `Renames`. The refresh token goes only
  in an `HttpOnly` cookie, except to clients that are not browsers. `openapi` gives the types
  schemas. `Accounts::sign_in_methods` lists the ways into an account. In `underlay-http`,
  `AuthCookieConfig::until_browser_closes` leaves out `Max-Age`, and `extract_cookie_value` is
  public. `SignedIn` and `RenewedSession` gain `email` (breaking for code that builds one).
  See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-shared-web-handlers).
- **Account notices are saved with the change they report (breaking for unreleased
  `AccountMailer` and `CodeMailer`).** A crash or a provider outage no longer loses one, and
  a change whose notice cannot be saved does not happen. `AccountMailer` now has `send_code`
  and `save_notice` in place of `send`, with the types `AccountCode`, `AccountNotice` and
  `NoticeContent` in place of `AccountMessage` and `MessageContent`. In `underlay-delivery`,
  `CodeMailer` queues a notice as service mail that lasts three days, your
  `DeliveryProduct` renders it with the new `SavedNotice`, and `CodeMailer::new` returns a
  `Result`. `Notice`, `Accounts::send_notice` and the `notice` fields are gone. "Address
  taken" now belongs to the account that has the address. `change_email_start` no longer
  waits for the code to be sent or returns `delivery`, because either would show that an
  address is free. An address that mail cannot go to, such as `ann@localhost`, is refused,
  and an account that already has one must be corrected first. Codes are still never stored.
  See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-account-notices-are-saved).
- **Underlay keeps a campaign's audience (breaking for unreleased `queue_group`).**
  `Delivery::queue_group` takes a `GroupMessage` and the whole audience once, with no size
  limit, instead of parts of 200. Its own job queues the list. `MessageStatus` gains
  `Listed`, `GroupCounts` gains `because`, and `group_left_out` lists who will not get it or
  may not have. Copy the new migration `0002_allow_unusable_entries.sql`
  (`DELIVERY_LIST_SQL`). See the
  [adoption steps](../docs/guides/190-upgrade-compatibility.md#campaigns).
- **A stop on all optional mail follows the person, and only they lift it (breaking for
  unreleased `ConsentEntry` and `Released`).** The check now applies a person's own stops at any
  address. `Delivery` gains `lift_own_stop` and `current_lift_wording`, and `PurposeList` gains
  `lifting_with`. `Released::optional` says whether all optional mail is still stopped, and
  `ConsentEntry::purpose` is `None` for a lift. After a lift each purpose needs a new yes. An
  unsubscribe link for a purpose that has become service mail answers 410 instead of 503. A
  contact deleted by an address with no time is no longer sent what was already waiting. Copy the
  new migration `0003_record_lifted_stops.sql` (`DELIVERY_LIFT_SQL`). See the
  [adoption steps](../docs/guides/190-upgrade-compatibility.md#consent-and-unsubscribe).
- **Account stored shapes, step 1 of the shared sign-in flows (additive, apart from
  the rename below).** `underlay-auth` gains an `accounts` feature with the flow types,
  `check_schema` and `security_changed`. Migration `0004_account_stored_shapes.sql`
  adds the tables, columns, checks and indexes in
  [contract 030](../docs/knowledge/contracts/030-auth-and-session-systems.md#stored-shapes).
  It renames the plural auth tables, which a build using those names cannot run on, so
  read the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-account-stored-shapes)
  before copying it. `underlay-jobs` gains `postgres::tasks::accounts`, with clean-up
  jobs for the new names; its `accounts` feature adds the inactive-account job. The older
  jobs are unchanged.
- **Account sessions, step 2 of the shared sign-in flows (additive).**
  `underlay_auth::accounts` gains `Accounts`, which starts, refreshes, raises, checks,
  lists and ends sessions, the `AccountProduct` trait, one policy combined from several
  roles, and `check_policies`.
  `underlay-jobs` gains `SettleSessionsJob`. The older session service is unchanged. See
  the [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-account-sessions).
- **Emailed codes and action proofs, step 3 of the shared sign-in flows (additive).**
  `Accounts::with_mailer` adds one store for every emailed code, password reset requests,
  `contact_confirm` codes with their own limits, one-use action proofs and the
  `AccountMailer` trait. `underlay-jobs` gains `PurgeEmailCodesJob` and
  `PurgeRateLimitCountersJob`. `check_policies` now reports an app whose roles use both
  `WhenEnrolled` and `ForAreas`, and a session made basic by `security_changed` no longer
  counts as a fresh sign-in. The older email-code service is unchanged. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-emailed-codes-and-action-proofs).
- **Email entry, step 4 of the shared sign-in flows (additive).** `Accounts` gains
  `email_entry_start` and `email_entry_finish`, which sign in or create an account through
  the product's `may_create` and `created`, `with_authenticator` for accounts that need a
  second factor, `verify_email_start` and `verify_email_finish`, `address_proved` and `may_add_method`. The
  first proof of an address removes older methods and sessions. `fold_address` and
  `address_is_free` are exported, and mailers get the notice `NoticeContent::AddressVerified`.
  The `accounts` feature now includes `totp`. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-email-entry).
- **Password sign-in, step 5 of the shared sign-in flows (additive).** `Accounts` gains
  `password_sign_in` with lockout and limits, `second_factor`, `second_factor_by_email`,
  `open_factor_setup` and `open_factor_setup_for_existing` for the set-up window, and
  `add_factor_in_session`, `add_factor_at_sign_in`, `factor_setup_account` and
  `second_factor_added` for a product's own set-up code. Migration
  `0005_password_cost_index.sql` adds an index that `check_schema` asks for.
  `AccountProduct` gains
  `security_alert`, which does nothing by default. `SignIn` gains `NeedsFactorSetup`, and
  mailers get the notice `NoticeContent::MethodAdded`. An account
  with no second factor and a closed window now gets `auth.mfa_enrolment_closed` from
  `require_second_factor`, and that code, `auth.email_not_verified` and
  `auth.recent_sign_in_required` have status 403. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-password-sign-in).
- **Authenticators, step 6 of the shared sign-in flows (additive, apart from two new
  message kinds).** `Accounts` gains `start_authenticator` and `finish_authenticator` in a
  session, the same two `_at_sign_in`, and `remove_authenticator`; `prove_by_authenticator`;
  `raise_by_authenticator`, `raise_by_email_start` and `raise_by_email_finish`; and
  `encrypt_authenticator_secrets` for start-up. `with_authenticator` now refuses secrets
  stored in plain text, whatever its cipher allows. Mailers get
  the notices `NoticeContent::MethodRemoved` and `RecoveryCodeUsed`. See
  the [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-authenticator).
- **Passkeys, step 7 of the shared sign-in flows (additive).** `Accounts::with_passkeys`
  adds `passkey_start` and `passkey_finish` to sign in, `add_passkey_start` and
  `add_passkey_finish` in a session, the same two `_at_sign_in`, `prove_by_passkey_*`,
  `raise_by_passkey_*`, `rename_passkey` and `remove_passkey`. An address without passkeys
  gets a stable made-up one. `AccountSettings` gains `with_discoverable_passkeys_required`,
  and the `accounts` feature now includes `webauthn-danger-state`. Turning an authenticator
  off no longer leaves a session raised because of a passkey the policy does not allow. See
  the [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-passkeys).
- **Account security, step 8 of the shared sign-in flows (additive, apart from four new
  message kinds).** `Accounts` gains `set_password`, `change_password`, `reset_finish` and
  `prove_by_password`; `with_breached_passwords` behind `password-hibp`;
  `change_email_start` and `change_email_finish`; and for support, in the product's own
  transaction, `unlock`, `reset_two_factor`, `change_email` and `end_sessions`. `PasswordSettings` gains the length and strength of a
  new password and a cap on guesses in a session. Mailers get
  the notices `NoticeContent::PasswordChanged`, `AddressChanged`, `AddressTaken` and
  `SecondFactorReset`. The `accounts` feature now includes
  `password`. `add_passkey_start`, `prove_by_passkey_start` and `raise_by_passkey_start`
  now fail at once without a mailer. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-account-security).
- **Google, step 9 of the shared sign-in flows (additive, apart from one new field).**
  `Accounts::with_google` adds `google_start`, `google_finish` and `google_confirm` to sign
  in, join and create accounts; `add_google_start`, `add_google_finish`, `google_status` and
  `remove_google` for a link. The linked Google address is stored encrypted. The `accounts` feature now includes `oauth`. `GoogleUserInfo`
  gains `hd`, which stops code that builds one from compiling until it sets it, and its
  `Debug` no longer prints what it holds. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-google).
- **Support actions and the set-up window now move `auth.users.updated_at`.** So do
  `security_changed` and everything that calls it. Counting wrong passwords does not.
- **The logged reason for a stale sign-in changed.** `auth.recent_sign_in_required` now has
  the `reason` `sign_in_not_fresh`, not `add_method`. Change any log search or rename table
  that matches on it. The code and status are the same.
- **A passkey counter that goes back has its own error.** The finish calls of
  `WebAuthnService` now return `PassKeyCounterRegression` for it. They returned
  `PassKeyAuthenticationFailed`.
- **Review fixes for the account flows (additive).** A guess at an authenticator code is no longer counted when
  the account has gone or its address has moved, and `verify_email_finish` and
  `prove_by_code` check the session before the code. In `underlay-delivery`, a repeated job
  no longer sends a retry before its `not_before`, and a code with no stream to send on
  ends as `failed` at once.
- **Timed graceful shutdown for jobs and the outbox (additive).** `underlay-jobs`
  now exposes `ShutdownController`/`ShutdownReceiver`, `ShutdownTiming`, timed
  shutdown variants for `JobRunner`, the Postgres notification runner, and
  `OutboxProcessor`, durable `JobStore::interrupt_claimed` disposition, and
  claim reconciliation (`JobRepository::interrupt_claimed`,
  `interrupt_claimed_in_tx`, `record_outcome_resolution`, and
  `reconcile_claim`). `SHUTDOWN_RESOLUTION_SQL` (migration 0005) adds separate
  outcome/completion resolution and one-shot crash-grace tables; it is required
  only when adopting timed outcome resolution/grace, while untimed job/outbox
  paths guard the tables and remain additive without it. The first shutdown
  signal stops new claims and anchors a full drain window; a separate
  settlement window bounds interruption evidence, claim reconciliation, outcome
  resolution, and outbox rollback. Unfinished claimed jobs are restored to
  `pending` without dead-lettering or attempt inflation; completed job outcomes
  and outbox completions use a bounded primary write plus durable resolution
  fallback, serialized with recovery/claiming and fenced to the claim identity,
  so recovery applies them without duplicate retries. Timed Postgres claims
  atomically record a recoverable-claim marker and poll claim heartbeats
  concurrently with handler and shutdown progress, bounding each call and the
  total heartbeat outage below recovery's freshness window; an unmaintainable
  heartbeat cancels the live handler and interrupts the claim to pending before
  recovery can release it to a replacement, while fresh heartbeats stop recovery
  from releasing an active timed claim. On the first signal Postgres starts the
  shutdown marker and atomic pre-release transaction concurrently, so a crash
  while either write is in flight or delayed leaves either the marker for
  shutdown grace or a fenced pending row for direct retry; completion resolves
  against the preserved identity (including ambiguous/delayed pre-release
  responses), a committed shutdown marker matching the active claim always
  preserves retry while a second unmarked ordinary crash still dead-letters
  normally, and outcome resolution reporting ignores stale lost-ownership
  claims. Recovery
  records claim identity and fences claims for the configured settlement window
  (or drain plus settlement for pre-release) so late resolutions still apply
  after recovery wins, and a forced
  recovery-first race still applies the completed outcome instead of rerunning,
  and outbox claims recheck completion with a fresh snapshot after row lock. Unresolved stages or failed fallback writes
  report explicit `JobRunnerShutdownError` / `OutboxShutdownError` errors, while
  timed claim fetching requires a store with reconciliation support and fails
  explicitly otherwise. Repeated signals are ignored and existing untimed
  shutdown entry points are unchanged. Impact class: `additive`; consumers
  change nothing until they adopt the new entry points. See
  [contract 060](../docs/knowledge/contracts/060-jobs-events-and-operator-systems.md)
  and the [jobs guide](../docs/guides/055-background-jobs.md).
- **Automations and in-app messages, step 5 of message delivery.** `Delivery` gains
  `queue_optional`, `queue_in_app`, `in_app` and `mark_read`. `Check` gains `show`, `quiet` and
  `throttle`, with `QuietHours` and `Throttle`. `EraseKind` gains `InApp` and `Throttles`, which
  `forget_person` and `export_subject` include. A waiting optional message is skipped as
  `purpose_off` once its purpose is retired or loses its channel. `jiff` is a new dependency, for time zones. There is no new
  migration. See the
  [adoption steps](../docs/guides/190-upgrade-compatibility.md#automations-and-in-app-messages).
- **Campaigns, step 4 of message delivery.** `Delivery` gains `queue_group`,
  `cancel_group` and `group_counts` for optional mail that goes once to each person, and
  sends it with the consent, stop and unsubscribe rules. `SendSettings::clicks` and
  `MessageLinks::click` make signed click links, which `click` and `follow_click` count and
  follow. Clicks are part of erasure and export. `DeliveryProduct::render` takes the
  message's links, and `SendSettings` has a new field. `release_after_restore` ends at most
  200 messages a call: repeat it until `finished`. See the
  [adoption steps](../docs/guides/190-upgrade-compatibility.md#campaigns).
- **Message delivery and consent (additive to the last release).**
  `underlay-delivery` starts on a fresh schema with a versioned purpose list, key rotation,
  stops and provider events, queued service mail, codes, retries, and a restore hold.
  It records consent and historical choices and stops, with erasure and export.
  The `accounts` feature adds `CodeMailer` and `axum` adds RFC 8058 one-click unsubscribe.
  `underlay-email` adds checked streams, a Postmark adapter and provider event adapters.
  See the [adoption guide](../docs/guides/190-upgrade-compatibility.md#adopting-message-delivery).
  Its sweep recovers its own jobs when a worker is killed. A schedule of your own for
  `delivery.sweep` must allow overlap. An entry on a campaign's list that ends because its contact
  was deleted no longer keeps or returns their address.
- **Payment events and subscriptions (additive to the last release).**
  `underlay-payments` verifies and queues Stripe events and applies the current Stripe state
  through `PaymentProduct`. It provides the payment asking flow, Stripe ID lookup, refunds,
  disputes, support actions, the restore hold, erasure and export. It asks Stripe every hour, and
  at each start, for events that never arrived, and holds the account while something may be
  missing. The optional
  `subscriptions` feature adds the subscription migration and hook.
  `underlay-core` adds the `secret` feature, `underlay-db` adds `RestoreNumber`, and
  `underlay-privacy` adds `payments_with_subscriptions`. Leave Checkout recovery links off.
  Check the [invoice gate](../docs/knowledge/contracts/062-payment-event-intake.md#invoice-gate)
  before taking real payments. See the
  [adoption guide](../docs/guides/190-upgrade-compatibility.md#adopting-payment-events).
  Its sweep recovers its own jobs when a worker is killed, with the new
  `JobRepository::reset_if_stalled` in `underlay-jobs`.
  A second subscription from one ask takes the person of the first, so `forget_person` refuses until
  it is cancelled. One that turns up after the deletion raises `payments.person_deleted`
  (`Attention::PersonDeleted`). Hooks are told no person for anything unmatched. No migration.
- **A register of personal data, checked against the database (additive).** Step 1 of
  [contract 063](../docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md).
  The new `underlay-privacy` crate holds the `privacy` tables, the register for every
  Underlay table, a check for a product's tests and its start-up, and a command that writes
  a first draft. Nothing deletes, holds or exports yet. Impact class: `additive`. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#adopting-the-privacy-register-step-1).
- **Legal holds, timed deletion and file removal (additive once step 1 is adopted).** Step 2
  of [contract 063](../docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md).
  `Privacy` places holds that every delete asks about, keeps each in a sealed log outside the
  database, deletes old records after a confirmed dry run, deletes files no row names, and
  shuts the app's door after a restore until the holds are back. `Privacy::start` now takes a
  pool and `PrivacySettings`. `underlay-auth` gains `auth.removed_credential` (migration
  `0006`) and `move_to_removed`; `accounts::check_schema` now needs that table. `SendSettings`
  and `PaymentSettings` gain a required `delete_guard`, where `None` changes nothing until an
  app uses holds. `BlobAdapter` gains `list_keys`. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#adopting-holds-and-timed-deletion-step-2).
- **Privacy requests and exports (additive once step 2 is adopted).** Step 3 of
  [contract 063](../docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md).
  Someone signed in, or staff for someone who is not, asks for an export or a deletion.
  `Privacy` builds the export from the register, and gives its link only to that person, with a
  fresh proof. Deletions wait for step 4. A register entry can name a second person with
  `Table::also`. `PrivacySettings` gains a required `exports`, and `stores` needs an `EXPORTS`
  store. `BlobAdapter` gains `put_file_create_only` and `get_to_file`, which refuse by default.
  See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#adopting-requests-and-exports-step-3).
- **Deleting a person (additive once step 3 is adopted).** Step 4 of
  [contract 063](../docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md).
  `Privacy` approves a deletion, warns the person, waits, closes the account, clears every class
  in the register and finishes after any crash. It deletes people whose time is up, and `restore`
  repeats every deletion made since the backup. Nothing is deleted until the app calls
  `allow_deletions`. `Restored` now also lists `deletions` and `waiting`, `PlacedHold` gains
  `too_late`, and `still_here` refuses late writers. The `messages` and `payments` features add
  the parts for contracts 061 and 062. `underlay-auth` gains `close_account`, `forget_account` and
  `remove_shell`, and `underlay-payments` gains `before_forgetting`. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#adopting-deletion-step-4).
- **Payment clean-up asks before it deletes.** The `payments.clean_up` job and
  `remove_old_payments` ask `PaymentSettings::delete_guard` before each batch. A hold on
  `payment.link`, even for one person, pauses both. An app that has started `Privacy` must
  pass it, or the job fails with `privacy.not_asked`. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#clean-up-step-5).

## [0.21.5] - 2026-12-21

### Changed

- The Rust train has no API change. It moves to 0.21.5 in lockstep with the
  TypeScript train, which is additive. Adopt `rust-v0.21.5` and `ts-v0.21.5`
  together. The `nightfire` tag stays at `v0.7.2`. Wire 1.0 and config 3.0 are
  unchanged. Impact class: `additive`. To roll back, pin `rust-v0.21.4` and
  `ts-v0.21.4`.

## [0.21.4] - 2026-12-21

### Changed

- The Rust train has no API change. It moves to 0.21.4 in lockstep with the
  TypeScript train, which is additive. Adopt `rust-v0.21.4` and `ts-v0.21.4`
  together. The `nightfire` tag stays at `v0.7.2`. Wire 1.0 and config 3.0 are
  unchanged. Impact class: `additive`. To roll back, pin `rust-v0.21.3` and
  `ts-v0.21.3`.

## [0.21.3] - 2026-12-21

### Changed

- The Rust train has no API change. It moves to 0.21.3 in lockstep with the
  TypeScript train, which is additive. Adopt `rust-v0.21.3` and `ts-v0.21.3`
  together. The `nightfire` tag stays at `v0.7.2`. Wire 1.0 and config 3.0 are
  unchanged. Impact class: `additive`. To roll back, pin `rust-v0.21.2` and
  `ts-v0.21.2`.

## [0.21.2] - 2026-12-21

### Changed

- The Rust train has no API change. It moves to 0.21.2 in lockstep with the
  TypeScript train, which is additive. Adopt `rust-v0.21.2` and `ts-v0.21.2`
  together. The `nightfire` tag stays at `v0.7.2`. Wire 1.0 and config 3.0 are
  unchanged. Impact class: `additive`. To roll back, pin `rust-v0.21.1` and
  `ts-v0.21.1`.

## [0.21.1] - 2026-12-21

### Changed

- The Rust train has no API change. It moves to 0.21.1 in lockstep with the
  TypeScript train, which is additive. Adopt `rust-v0.21.1` and `ts-v0.21.1`
  together. The `nightfire` tag stays at `v0.7.2`. Wire 1.0 and config 3.0 are
  unchanged. Impact class: `additive`. To roll back, pin `rust-v0.21.0` and
  `ts-v0.21.0`.

## [0.21.0] - 2026-12-20

### Security

- Require `sha2` 0.11.3 or later because upstream yanked 0.11.2. The upstream
  0.11.3 notes list fixes for big-endian AArch64 backends, an AArch64 backend
  compile error, and the 32-bit RISC-V backend; they do not state the yank's
  reason explicitly. This floor reaches published crates that depend on
  `sha2`, including `underlay-auth`, `underlay-devtools`, `underlay-http`,
  `underlay-storage`, and `underlay-testing`. The MSRV remains 1.97.1.
  Impact class: `additive`.

### Changed

- The Rust train has no API change. It moves to 0.21.0 in lockstep with the
  TypeScript train, which is breaking. Adopt `rust-v0.21.0` and `ts-v0.21.0`
  together. The `nightfire` tag stays at `v0.7.2`. Wire 1.0 and config 3.0 are
  unchanged. To roll back, pin `rust-v0.20.3` and `ts-v0.20.3`; keep `sha2` at
  0.11.3 or later.

## [0.20.3] - 2026-12-20

### Security

- The workspace requires `serde_json` 1.0.157 or later, which fixes
  RUSTSEC-2026-0649, RUSTSEC-2026-0650 and RUSTSEC-2026-0659. Every published
  crate that depends on `serde_json` inherits the floor. Apps that resolve
  an older `serde_json` through their own dependencies should move to 1.0.157
  too. The lockfile moves
  `serde`, `serde_core` and `serde_derive` to 1.0.230 and `pin-project-lite` to
  0.2.19, which replace yanked releases. Impact class: `additive`. The Rust
  MSRV is unchanged at 1.97.1.

### Changed

- Adopt `rust-v0.20.3` and `ts-v0.20.3` together. The `nightfire` tag stays at
  `v0.7.2`. Wire 1.0 and config 3.0 are unchanged. To roll back, pin
  `rust-v0.20.2` and `ts-v0.20.2`; keep `serde_json` at 1.0.157 or later.

## [0.20.2] - 2026-12-20

### Changed

- The Rust train has no code change. It moves to 0.20.2 in lockstep with the
  TypeScript train. Impact class: `additive`. Adopt `rust-v0.20.2` and
  `ts-v0.20.2` together. Wire 1.0 and config 3.0 are unchanged. To roll back,
  pin `rust-v0.20.1` and `ts-v0.20.1`.

## [0.20.1] - 2026-12-20

### Changed

- Session refresh now tolerates ordinary concurrent tabs and page reloads
  without signing people out. `SessionServiceConfig::refresh_replay_window`
  defaults to 10 seconds, zero disables it, and it is clamped to at most 60
  seconds. Inside the window, the immediately previous refresh token for an
  active session is accepted and answered with the current refresh token
  (rebuilt deterministically from the stored session and checked against its
  stored fingerprint) plus a fresh access token; no session write occurs, so
  replaying does not extend the window. Tokens older than one version, tokens
  outside the window, and rebuild fingerprint mismatches keep their existing
  behavior (older/outside replays revoke the family; a rebuild mismatch
  refuses without revoking). Logout accepts the current refresh token or the
  immediately previous token inside the same window, ends the session without
  issuing a token, and retries its conditional revoke after a concurrent
  rotation. Older, outside-window, zero-window, and already-ended logout cases
  remain refused. A refresh that loses the rotation CAS re-reads the session
  and takes the same path instead of returning `auth.token_invalid`.
  `verify_access_principal` now checks the JWT, active session, and subject
  without requiring the newest access-token fingerprint, and returns roles from
  the session record so a refresh's role update reaches every tab. Access-token
  fingerprints are still written on issue and rotation so rollback is safe.
  There is no `SessionRepository` or database change. Trade-off: a stolen
  previous refresh token is usable inside the window and is caught at the next
  refresh after it; a stolen access token can last its full lifetime.
- Impact class: `additive` (session security/behavior change, no signature
  removals; new `refresh_replay_window` config accessor and builder).
- What apps should check: custom `SessionRepository` implementations must
  preserve `refresh_token_id`, `refresh_token_version`, and
  `refresh_token_expires_at` accurately and must not rewrite the stored expiry;
  browser clients must handle a refresh response that returns the same current
  refresh token; tests or clients that expected immediate previous-token replay
  to revoke the session, or expected an older access token to stop after a
  refresh, need updating; callers that consumed access-token claim roles should
  expect the session record's roles from `verify_access_principal`.
- Adopt `rust-v0.20.1` and `ts-v0.20.1` together. Wire 1.0 and config 3.0 are
  unchanged.
- Rollback: pin `rust-v0.20.0` and `ts-v0.20.0`. There is no schema or
  repository trait change, and rotation continues to write access-token
  fingerprints, so existing session rows work with the older behavior. Remove
  any use of the new `SessionServiceConfig::refresh_replay_window` builder if
  rolling back.
- Affected consumers: apps using `underlay_auth::session::SessionService`
  against their own `SessionRepository` and `AccountProvider` adapters,
  including `underlay-reference` and one other consumer app.

## [0.20.0] - 2026-12-19

### Changed

- Passkey registration prefers discoverable credentials while still accepting
  non-discoverable credentials. Existing passkeys may need to be registered
  again for email-free sign-in. Impact class: `additive` (registration behavior change).
- The Rust train has no breaking change. It moves to 0.20.0 in lockstep with the
  TypeScript train. Adopt `rust-v0.20.0` and `ts-v0.20.0` together. Wire 1.0 and
  config 3.0 are unchanged. To roll back, pin `rust-v0.19.2` and `ts-v0.19.2`;
  passkeys registered on 0.20.0 keep working.

## [0.19.2] - 2026-12-19

### Fixed

- Passkey credential IDs are unique again. The canonical auth migration indexed
  `metadata->>'credentialId'`, but `CredentialMetadata::Passkey` has written
  `credential_id` since the snake_case JSON contract change, so new passkeys
  were not covered by the unique index. The new
  [`0003_repair_passkey_credential_id_unique.sql`](../rust/crates/underlay-auth/migrations/0003_repair_passkey_credential_id_unique.sql)
  migration renames legacy camelCase metadata keys (`credentialId`,
  `lastCounter`, `memoryKb`, `googleUserId`) where the snake_case key is
  absent, raises a clear error when duplicate passkey credential IDs exist
  without deleting or merging rows, and rebuilds
  `idx_auth_passkey_credential_id_unique` on `metadata->>'credential_id'`. It
  is safe when an app has already rebuilt its index on `credential_id`.
- Impact class: `additive`. No Rust API changes, and an app that takes this
  release without the migration behaves as it did before. Apply or port the
  migration to get the uniqueness rule back.
- Affected consumers: apps using the canonical `auth.credentials` schema,
  including `underlay-reference`, and apps with their own auth schema such as
  one other consumer app (`auth.credential`).
- Train pins and contracts: adopt `rust-v0.19.2` and `ts-v0.19.2` together.
  Wire 1.0 and config 3.0 are unchanged.
- Check your own passkey queries too. A lookup that reads
  `metadata->>'credentialId'` never finds a passkey saved since the snake_case
  change, so sign-in with it fails. Read `credential_id` instead.
- To restore uniqueness:
  - Canonical-schema apps: run
    `underlay-devtools sync-migrations --target <migrations>` to receive
    `900000000003__underlay_auth__0003_repair_passkey_credential_id_unique.sql`
    and apply it. Resolve any duplicate passkey credential IDs first; the
    migration stops without changing rows if duplicates exist.
  - Apps with their own auth table or index names (for example an app whose
    table is `auth.credential`): do not apply the canonical file to `auth.credentials`
    unchanged. Write and apply the equivalent migration for your table in this
    order:
    - First, stop with a clear error if duplicate passkey credential IDs exist,
       reading `credential_id` and falling back to `credentialId` for each row.
       Never delete or merge duplicate rows.
    - Next, rename the legacy camelCase metadata keys (`credentialId` to
       `credential_id`, `lastCounter` to `last_counter`, `memoryKb` to
       `memory_kb`, `googleUserId` to `google_user_id`) where the snake_case
       key is absent. Do this even when your passkey index already targets
       `credential_id`, because old rows still need the snake_case keys.
    - Last, rebuild your passkey unique index on `(metadata->>'credential_id')`
       where `type = 'passkey'`, or confirm an existing index already targets
       it. The canonical file itself targets `auth.credentials`.
- Validation: `effigy rust:test:db -- -p underlay-auth` and the app's Postgres
  migration/auth tests.
- Rollback: pin `rust-v0.19.1` and `ts-v0.19.1`. The repaired index and metadata
  keys also work with 0.19.1 and can stay. See the
  [auth database schema](../docs/knowledge/architecture/050-auth-database-schema.md).

## [0.19.1] - 2026-12-19

### Changed

- No changes in this train; released in lockstep at 0.19.1.

## [0.19.0] - 2026-12-19

### Changed

- No Rust source changes. Develop against the Nightfire `v0.7.2` tag alongside
  the TypeScript development version `0.7.2`; the TypeScript Nightfire peer
  floor stays at `>=0.7.1 <0.8` for the embed host fix, alongside Poodle
  `>=0.6.2 <0.7`. Consumers with a direct Rust `nightfire` dependency move it
  to `v0.7.2` too, which keeps start times and unlisted Vimeo hashes on
  page-link videos.

## [0.18.6] - 2026-12-19

### Changed

- Use the Nightfire v0.7.1 tag alongside the TypeScript development dependency; Rust source is unchanged from v0.7.0.

## [0.18.5] - 2026-12-19

### Changed

- No changes in this train; released in lockstep at 0.18.5.

## [0.18.4] - 2026-12-19

### Changed

- No changes in this train; released in lockstep at 0.18.4.

## [0.18.3] - 2026-12-19

### Added

- `FieldMapping::map_expr`, `filter_expr`, `sort_expr`, `resolve_filter`, and
  `resolve_sort` (with `ResolvedField`) in `underlay-core` (re-exported from
  `underlay-http`) to declare compile-time static (`&'static str`) SQL
  expressions such as `COALESCE(...)` searches and `::text` casts. Expressions
  are parenthesised when interpolated and filter values stay bound.
- `WhereBuilder::add_mapped_filter`, `add_mapped_filters`, `diagnostics`, and
  `has_invalid_filters` (with `FilterDiagnostic`) so callers can pass
  `&FieldMapping` directly and inspect fail-closed diagnostics.
- `QueryParams` and `ListQueryParams` `sql_order_by_mapped`,
  `sql_order_by_mapped_or`, and `sql_order_by_checked_or` helpers that support
  static sort expressions, log a diagnostic on invalid declared sort columns,
  and fall back to a safe default order.
- `underlay_http::strong_etag_for_version(resource_type, id, version)` for
  collision-free, length-prefixed strong ETags suitable for `If-Match`
  optimistic concurrency checks.

### Changed

- Impact class: `additive` (fail-closed behavior fix for invalid declared
  filters; existing valid plain-column mappings and undeclared client fields
  keep their previous behavior).
- Affected consumers: `underlay-reference` and one other consumer app.
- Train pins and contracts: `rust-v0.18.3` and `ts-v0.18.3`; wire 1.0 and
  config 3.0 are unchanged.
- Migrate affected filter mappings in the same change as the upgrade. Until
  then, using one returns an empty list instead of an unfiltered one.
- Rollback: pin `rust-v0.18.2` and `ts-v0.18.2`. That restores the silent
  filter drop.
- `WhereBuilder::add_filter` and `WhereBuilder::add_mapped_filter` now fail
  closed with `FALSE` and a diagnostic when a declared filter column fails
  identifier validation (including via `FieldMapping::filter_map()`), instead
  of silently dropping the filter and returning unfiltered rows.
- `if_match_matches` keeps RFC 9110 strong comparison strict and emits a
  warning diagnostic (via `tracing::warn!` when tracing is enabled, or `stderr`
  in default builds without tracing) when the server's `current_etag` is weak.
  Invalid declared filter and sort mappings follow the same diagnostic routing.
- Consumer action — find and migrate affected mappings and edit ETags:
  - Search Rust handlers (including multiline declarations) for `FieldMapping`
    calls whose target is not a plain `column` or `alias.column` identifier
    (for example `COALESCE(`, `::`, `||`, spaces, or parentheses):
    ```sh
    rg -nU '\.(map|filter_only|sort_only)\s*\(\s*"[^"]+"\s*,\s*"[^"]*[^A-Za-z0-9_."][^"]*"'
    ```
    Replace those declarations with `filter_expr`, `sort_expr`, or `map_expr`,
    and switch filter/sort application to `WhereBuilder::add_mapped_filter` and
    `sql_order_by_mapped_or`.
  - Search edit/detail handlers that pair `weak_etag_for_bytes` with
    `if_match_matches` (`rg -n 'weak_etag_for_bytes|if_match_matches'`) and
    switch editable detail `ETag` generation to `strong_etag_for_version`.

## [0.18.2] - 2026-12-18

### Changed

- No changes in this train; released in lockstep at 0.18.2.

## [0.18.1] - 2026-12-17

### Changed

- No changes in this train; released in lockstep at 0.18.1.

## [0.18.0] - 2026-12-13

### Changed

- No changes in this train; released in lockstep at 0.18.0.

- Impact class: `breaking` (consumer rollout).
- Affected consumers: underlay-reference and one other consumer app.
- Train pins and contract versions: `rust-v0.18.0` and `ts-v0.18.0`, wire 1.0
  and config 3.0.
- Required actions:
  - Pin both release tags where both trains are used.
  - Replace standalone config pins with `@inflatable-cookie/underlay` and
    import config helpers from `@inflatable-cookie/underlay/config`.
  - Declare any missing Svelte peers listed in the upgrade note.
- Validation:
  - Run the consumer's normal validation, including config checks where used.
  - In mixed workspaces, run `bun run underlay-workspace-shape . --check-contracts`.
- Removal date: 2026-12-13.
- Rollback: pin `rust-v0.16.0`, `ts-v0.17.1`, and `config-v0.16.0` where used.
- Reference docs:
  - [Upgrading to 0.18.0](../docs/guides/190-upgrade-compatibility.md#upgrading-to-0180).

## [0.16.0] - 2026-12-13

### Changed

- Impact class: `breaking`
- Affected consumers: underlay-reference and one other consumer app.
- Train pins and contract versions: `rust-v0.16.0`, `ts-v0.17.0` and `config-v0.16.0`, with wire 1.0 unchanged and
  config 3.0.
- Required actions:
  - Delete `PUBLIC_HOST`, `PUBLIC_PORT` and `PUBLIC_SCHEME` declarations from
    `config/env.toml` and any docs that list them.
  - Set `app.urls.api_base_url` in config. Effigy profiles already set
    `EFFIGY_PROFILE_API_PUBLIC_URL`.
  - Upgrade `rust-v0.16.0`, `ts-v0.17.0` and `config-v0.16.0` together.
- Validation:
  - The app's config checks (`qa:env-authority` or equivalent) and a normal
    API start with no `PUBLIC_*` variables set.
- Deprecation/removal date: deprecated in 0.13; removed 2026-12-13.
- Rollback: pin `rust-v0.15.2`, `ts-v0.16.1` and `config-v0.15.0` together.

### Breaking

- The deprecated `PUBLIC_HOST`, `PUBLIC_PORT` and `PUBLIC_SCHEME` URL bridge
  has been removed. Delete `PUBLIC_*` declarations from `config/env.toml` and
  set `app.urls.api_base_url`. Effigy profiles already provide
  `EFFIGY_PROFILE_API_PUBLIC_URL`. The config contract moves from 2.0 to 3.0;
  upgrade Rust, embedded TypeScript config and standalone config together.

## [0.15.2] - 2026-12-12

### Changed

- Impact class: `additive`
- Affected consumers: underlay-reference (acme-api) and one other consumer app.
- Train pins and contract versions: `rust-v0.15.2`, with wire 1.0 and
  config 2.0 unchanged.
- Required actions:
  - None. DB suites with fixed schemas can move to
    `TestDbServer::create_database` and drop `--test-threads=1`.
- Validation:
  - The app's DB tests, run in parallel once adopted.
- Deprecation/removal date: `n/a`
- Rollback: pin `rust-v0.15.1`.

### Added

- `underlay-testing::TestDbServer` clones one migrated Postgres template into
  separate databases for tests that use fixed schemas. This additive Rust
  change keeps the wire and config contracts at 1.0 and 2.0. After upgrading
  to a Rust tag that includes it, suites can share a server, call
  `create_database(&MIGRATOR)` per test and run their DB tests in parallel.
  External Postgres users call `cleanup` per test and can clear old templates
  between runs. See the [testing contract](../docs/knowledge/contracts/022-testing-posture-and-shared-harnesses.md#per-test-databases-for-fixed-schemas).

## [0.15.1] - 2026-12-11

### Changed

- Impact class: `additive`
- Affected consumers: underlay-reference (acme-api) and one other consumer app.
- Train pins and contract versions: `rust-v0.15.1`, with wire 1.0 and
  config 2.0 unchanged.
- Required actions:
  - None. Writers that take the whole-table reorder lock for batches or
    cascades can switch to `lock_reorder_scopes_in_tx`.
- Validation:
  - The app's DB tests, including reorder races.
- Deprecation/removal date: `n/a`
- Rollback: pin `rust-v0.15.0`.

### Added

- `lock_reorder_scopes_in_tx` coordinates a membership write that touches
  several parent scopes, such as a batch or cascade writer, with scoped
  reorders. It takes the shared table lock once, then locks each distinct
  parent in sorted order, so overlapping batches cannot deadlock against
  each other. Use it instead of the whole-table
  (`ReorderScope::none()`) lock when a write knows every parent it touches;
  the single-scope and whole-table paths are unchanged.
- `underlay-testing` re-exports `TEST_POSTGRES_TAG` from its crate root, so
  container-backed tests can pin their own Postgres containers to the same
  `postgres:16-alpine` image `TestDb` starts instead of the testcontainers
  default.

### Fixed

- `reorder_scoped` begins its transaction at Read Committed explicitly,
  whatever the database default isolation level is, like the security-alert
  pool wrappers. Under a Repeatable Read default it could read a stale
  membership snapshot taken before it waited for the scope lock and rewrite
  weights from that stale set instead of reporting a conflict. The `_in_tx`
  variant still runs in the caller's transaction, which must be Read
  Committed.

## [0.15.0] - 2026-12-11

### Breaking

- `Environment::default()` now returns `Prod`. Set `Environment::Local`,
  `Effigy`, or `Test` explicitly when you need local behavior. Whitespace around
  primary or legacy environment values is trimmed for both overlay selection
  and runtime behavior. Correct padded values if you relied on their former
  fallback to production.
- The guarded HTTP client follows the documented third redirect. Update tests
  that expected a rejection on hop three. If an integration must stop at two
  hops, enforce that lower limit in its outbound policy.
- `AwsConfig` debug output shows only the endpoint origin. Use `endpoint_url()`
  in code that needs the full service URL and keep it out of logs.
- `impl_soft_deletable!` locks existing rows through transaction completion,
  including when it returns `AlreadyDeleted`. Finish transactions promptly
  where restore or purge may wait for that lock.
- The audit writer's success trace now says `Audit log INSERT statement
  succeeded`. Update log matchers and use the transaction commit or the stored
  row as evidence of persistence.
- Rust suggestion parameters deduplicate hints in first-seen order before
  applying the cap. Callers that used `hint_count()` to count duplicate inputs
  should count the raw inputs separately.

- Scoped reorders now hold a transaction advisory lock even for empty or
  conflicting submissions. For `rust-v0.15.0`, wrap membership changes in a
  `READ COMMITTED` transaction and call `lock_reorder_scope_in_tx` before
  touching the collection. Acquire both scopes for moves. Call
  `reorder_scoped_in_tx` on a connection from an open SQLx transaction.
  Verify insert, restore, and move races in the consumer's database tests.
  See [reorder scope coordination](../docs/knowledge/contracts/021-database-migration-and-schema-workflow.md#reorder-scope-coordination).
- **Overall validation failures are preserved (F-004).** A message-only
  (overall) `ValidationError` is no longer discarded. `into_result`,
  `merge` and `merge_nested` previously dropped the overall `message`
  and `code` when there were no field errors, so a cross-field rule, and
  a nested validator reporting only an overall failure through a derived
  parent, validated as `Ok`. Overall failures now fail validation,
  merge into the parent's overall message and code (each component adopted
  independently, first non-empty value wins), and surface through
  `ValidatedJson` in the existing error envelope (`error.code` and
  `error.message`, with no `fieldErrors`). `has_errors()` now also
  reports overall-only failures, and finalisation defaults a missing
  message and code independently without replacing a supplied code.
  Input that was accepted before can now return a validation error.
  Consumer action: review manual `Validate` implementations and clients
  that relied on overall-only errors being ignored; expect such requests
  to fail with 400 and update tests accordingly. Rollback: pin the
  previous Rust train.
- **Repeated derive bounds no longer compile (F-006).**
  `#[validate(length(min = …, min = …))]`, and the same repetition in
  `range` and `collection_length`, previously kept only the last bound
  silently. A duplicated `min` or `max` bound inside one validator is
  now a compile error naming the duplicated bound and validator.
  Consumer action: remove the repeated bound so each bound is specified
  once per validator; separate `length(…)`, `range(…)` or
  `collection_length(…)` attributes on one field still accumulate.

- A zero statement cache capacity is rejected with transaction pooling.
  `services.postgres.statement_cache_capacity = 0` with
  `pooling = "transaction"` now fails config load
  (`services.postgres.statement_cache_capacity`, and `DbConfig::from_section`
  returns the same key). `create_pool` also returns
  `sqlx::Error::Configuration` before connecting when the effective capacity
  is zero, whether it came from `with_statement_cache_capacity(0)` or the URL's
  `statement-cache-capacity=0`; an explicit override still wins over the URL.
  Zero used unnamed statements, which are unsafe behind PgBouncer. A consumer
  that set zero should unset it (SQLx's default of 100) or pick a positive
  value; session pooling is unchanged. This is config contract 2.0 (was 1.2):
  upgrade Rust, the root TypeScript package and `@inflatable-cookie/underlay-config`
  together.
- Security-alert cooldown locks use new keys. The advisory lock now names the
  table by its resolved relation instead of its spelling, so `events` and
  `public.events` serialise together. During a rolling deploy, instances on
  the old and new version do not exclude each other until all run the new
  version. `insert_alert_event_if_not_in_cooldown` and
  `insert_scoped_alert_event_if_not_in_cooldown` now begin at Read Committed
  whatever the database default is. The `_in_tx` variants still run in the
  caller's transaction, which must be Read Committed.
- `run_sql_dir` and `run_sql_dir_with_options` read every script before
  executing any, then run all statements on one pooled connection and close it
  afterwards, so session state (`SET`, temporary tables, session locks) carries
  from one file to the next and never reaches other pool users. An unreadable
  file now fails the run before any SQL executes rather than after earlier
  files ran. Nothing to change unless a script relied on landing on different
  connections.

### Changed

- Impact class: `breaking`
- Affected consumers: underlay-reference (acme-api) and one other consumer app.
- Train pins and contract versions: `rust-v0.15.0`, config contract 2.0,
  wire contract 1.0 unchanged. Pair with `ts-v0.16.0`, plus `config-v0.15.0`
  where the standalone package is used.
- Required actions:
  - Review the Breaking items above: overall validation failures, duplicate
    derive bounds, the `Environment::default()` change, the transaction-pool
    cache rule, the reorder scope lock for membership writers, and the
    security-alert lock keys during a rolling deploy.
  - Membership writers for reordered collections call
    `lock_reorder_scope_in_tx` in a Read Committed transaction.
- Validation:
  - `cargo check --all-features`, the app's test suite, and its DB tests,
    including reorder races and validation rejection cases.
  - `underlay-workspace-shape . --check-contracts`
- Deprecation/removal date: `n/a`
- Rollback: pin `rust-v0.14.2` with `ts-v0.15.0` and `config-v0.14.0`.

### Fixed

- `drop_schemas` and `drop_schema_identifiers` run in one transaction, and
  `drop_schemas` validates every name before any DDL, so a bad name or a failing
  drop no longer leaves earlier schemas dropped.
- Container-only `underlay-db` tests that skip because an external Postgres is
  set and Docker is missing now print a `::warning` annotation, and
  `UNDERLAY_REQUIRE_CONTAINER_TESTS=1` turns the skip into a failure. The
  PgBouncer proof now sends the app pool through PgBouncer and the migration
  pool to Postgres directly.

### Added

- `try_init_tracing` returns initialization errors for applications that share
  a process with another subscriber. Existing tracing helpers remain available.
- `redacted_error_for_status` and `read_bounded_body` handle guarded HTTP
  responses without exposing URLs in errors or collecting oversized bodies.
- Opt-in strict query parsing rejects unsupported operators and directions.
  `sql_order_by_checked` accepts only plain or qualified column identifiers.

- `ReorderConflict::into_recovery_context()` maps Rust's conflict lists to the
  existing 409 payload for TypeScript reorder recovery. Use it in handlers
  that populate the [reorder conflict context](../docs/guides/186-reorder-conflict-recovery.md#backend-contract).
- `CursorPaginationParams::limit()` returns a clamped SQL page size. Use
  `PaginationBuilder::mapped_keyset_order_by` and `mapped_keyset_condition`
  for request-selected fields in a consumer sort map. Cursor encoding and
  response shapes stay the same. See [Pagination](../docs/guides/093-pagination.md#paginationbuilder).

## [0.14.2] - 2026-12-11

### Changed

- Impact class: `additive` (security behaviour change, no signature changes)
- Affected consumers: apps using `underlay-auth` password login or email
  TOTP codes (underlay-reference and one other consumer app).
- Train pins and contract versions: `rust-v0.14.2`; wire and config contracts
  unchanged.
- Required actions:
  - Update any handler that matched `AccountLocked` on a failed password; it
    now sees `WrongPassword`.
  - Override `EmailTotpCodeRepository::reserve_code_send` with one atomic
    statement where you implement the repository.
- Validation:
  - The app's auth test suite, especially lockout and email-code tests.
- Deprecation/removal date: `n/a`
- Rollback: pin `rust-v0.14.1`.

### Security

- Password login no longer reveals which emails have accounts through
  lockout. A wrong password on a locked account gets the same
  `WrongCredentials` answer as an unknown email, and so does the attempt that
  trips the lockout. `PasswordAuthError::AccountLocked` with its retry-after
  is returned only for the correct password, after the usual hash verify.
  Lockout still blocks sign-in. Code that matched `AccountLocked` for any
  failed password should expect `WrongPassword` instead.
- Email TOTP code sends reserve their slot before the email goes out.
  Concurrent `request_code` calls can no longer exceed
  `max_codes_per_hour`, and a failed send still counts toward the cap.
  `EmailTotpCodeRepository` gains `reserve_code_send` with a default
  implementation, so existing implementations compile unchanged. The default
  calls `increment_send_count` before sending, not after. Implementations
  should override `reserve_code_send` with one atomic statement.

## [0.14.1] - 2026-12-11

### Security

- The workspace lock moves to `p521` 0.14.1 and `ecdsa` 0.17.1 for
  RUSTSEC-2026-0662. Underlay pulls `p521` in only through `webauthn-rs`
  attestation verification and holds no P-521 signing keys. Consumers should
  run `cargo update -p p521 -p ecdsa` so their own lockfiles clear the
  advisory.
- `underlay-email` requires `lettre` 0.11.26 or later for RUSTSEC-2026-0665
  to 0668 and the SMTP command-injection advisory published alongside them
  (header and SMTP command injection, `FileTransport` path traversal,
  line-ending denial of service).

## [0.14.0] - 2026-12-11

### Security

- The http.request span field is renamed from uri to path and stores the
  request path only. Database-backed HTTP error logs store only the request
  path and do not copy query strings or values into context. The guarded Rust
  HTTP client omits original URLs from request errors.

### Fixed

- External Postgres test runs continue past container-only tests when Docker is
  unavailable, with the skip reason visible in the test output.
- `TestDb` starts `postgres:16-alpine` (`TEST_POSTGRES_TAG`) instead of the
  testcontainers default `postgres:11-alpine`, which is end-of-life and lacks
  built-in `gen_random_uuid()`.
- Deployed transaction pooling requires a migration URL only when Postgres is required.
- Default log formats now follow deployment status: deployed environments,
  including Dev, use JSON; Local, Effigy, and Test use pretty output.

### Added

- The Effigy dev profile binds `EFFIGY_PROFILE_BUCKET` to `services.s3.bucket`
  (`ENVIRONMENT=effigy` only). With the S3 endpoint/public-URL pair it joins the
  bucket onto the public URL without doubling one already there; on its own it
  moves a bucket path already inside `services.s3.public_base_url` with it.
  Additive config contract revision 2.

- The Rust train gets its own `rust-v` tags. Consumers can check compatibility
  from `underlay_core::contracts` and can upgrade Rust independently when their
  TypeScript client still satisfies the wire contract.

### Changed

- Upgrade block, impact class breaking:
  - Affected consumers: every Rust consumer of the retired crates (one other
    consumer app, underlay-reference acme-api).
  - Train pins and contracts: `rust-v0.14.0`, `ts-v0.14.0` and, where used,
    `config-v0.14.0`. Wire contract 1.0, config contract 1.2.
  - Required actions: run `bun run underlay-migrate-0.14 . --dry-run`, then
    without `--dry-run`, from the consumer root with the 0.14 TypeScript
    package installed. Then run `underlay-workspace-shape --check-contracts`.
    Deployed Dev now logs JSON by default; set the log format explicitly to
    keep pretty output there.
  - Validation: the consumer's `oxide check`, Rust tests and Postgres tests.
  - Rollback: pin the previous `v0.13.1` tags.
  - Reference: [upgrade guide](../docs/guides/190-upgrade-compatibility.md#upgrading-to-014).

- **Breaking:** Consolidated crates are retired in the 0.14 Rust train. Run
  `bun run underlay-migrate-0.14 .` from the consumer root with the 0.14
  TypeScript package installed, or follow the
  [upgrade guide](../docs/guides/190-upgrade-compatibility.md#upgrading-to-014).

- **Breaking:** Query, suggestions, validation, AWS setup and the HTTP client
  move to `underlay-core`. Tracing initialization moves to
  `underlay_core::telemetry`. Enable the features and update imports using the
  [Rust migration table](../docs/knowledge/contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-core).
- **Breaking:** Audit logging (`underlay-audit`), soft delete
  (`underlay-soft-delete`), and security alerts (`underlay-security-alerts`)
  move into `underlay-db` behind the `audit`, `soft-delete`, and
  `security-alerts` features, with soft-delete `#[macro_export]` macros at
  `underlay_db::`. Update imports and features using the
  [Rust migration table](../docs/knowledge/contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-db).
- **Breaking:** JWT, sessions, password auth, TOTP, email verification, OAuth,
  WebAuthn, Postgres auth state and rate limiting move into feature-gated
  `underlay-auth` modules. Existing Axum extractor imports require the `axum`
  feature. Replace the old dependencies and imports using the
  [Rust migration table](../docs/knowledge/contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-auth).
- **Breaking:** `underlay-jobs-postgres` and `underlay-events` move to
  `underlay_jobs::postgres` and `underlay_jobs::events`. Enable the corresponding
  features and retain existing SQL migration versions and checksums. See the
  [jobs migration table](../docs/knowledge/contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-jobs).
- **Breaking:** `underlay-blob` and `underlay-media` move to
  `underlay_storage::blob` and `underlay_storage::media`. Enable the features
  for the adapters and media capabilities you use. See the
  [storage migration table](../docs/knowledge/contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-storage).
- **Breaking:** HTTP request IDs and tracing move to `underlay_http::observability`,
  Prometheus helpers to `underlay_http::metrics`, and `ValidatedJson` to
  `underlay_http::validation`. Enable the features in the
  [HTTP migration table](../docs/knowledge/contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-http).
- **Breaking:** Deterministic migration APIs move to `underlay_devtools::migration`.
  Enable `migration` for the pipeline, migration bundles and reports, and seed
  bundles, including the CLI's `migration` and `seed` commands.
