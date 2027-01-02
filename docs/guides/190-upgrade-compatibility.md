# 190 - Upgrade Compatibility Matrix

A compact compatibility guide for upgrades affecting Underlay-based apps.

## Change Documentation Contract

When an Underlay batch changes behavior, public APIs, configuration, migrations, or recommended integration patterns, ship these docs in the same batch:

1. An impact class: `additive`, `deprecation`, or `breaking`.
2. The exact app actions required to upgrade safely.
3. Any deprecation window or cutover date, written as concrete dates.
4. The validation commands consumers should run after upgrading.
5. The guides, patterns, or roadmap/log entries that changed with the feature.

Do not treat downstream upgrade guidance as optional follow-up work.

Reusable templates:

- [feature-upgrade-note-template.md](./code/190-upgrade-compatibility/feature-upgrade-note-template.md)
- [release-log-upgrade-block-template.md](./code/190-upgrade-compatibility/release-log-upgrade-block-template.md)

## Unreleased: last use, session states, message sources and list indexes

Impact class: `breaking` until the new migrations are applied. `check_schema` in
`underlay-auth`, `underlay-delivery` and `underlay-payments` asks for them, so the new build
does not start without them. The previous build runs on the new schema once step 1 is done.

1. Find your own SQL that changes `is_active` or `status` on `auth.session`, and make each
   write set both: `is_active = FALSE` with `revoked` or `expired`. Deploy that first. After
   `0008`, a write that sets only one is refused and the session stays live.
2. Copy and apply the ones for the crates you use, before the new build:
   - `underlay-auth`: [`0007_add_user_last_active_at.sql`](../../rust/crates/underlay-auth/migrations/0007_add_user_last_active_at.sql)
     and [`0008_session_active_matches_status.sql`](../../rust/crates/underlay-auth/migrations/0008_session_active_matches_status.sql),
     after `0004`. If you ever run `0004` again, run `0008` again after it. `0008` locks
     `auth.session` while it checks every row, and ends sessions whose two columns disagree.
     Those were not live.
   - `underlay-delivery`: [`0006_add_message_source.sql`](../../rust/crates/underlay-delivery/migrations/0006_add_message_source.sql).
   - `underlay-payments`: [`0004_add_list_indexes.sql`](../../rust/crates/underlay-payments/migrations/0004_add_list_indexes.sql), and with
     `subscriptions` [`0005_add_subscription_payment_index.sql`](../../rust/crates/underlay-payments/migrations/0005_add_subscription_payment_index.sql).
3. The new indexes block writes to their table while they build. On a large table, first
   create them yourself with the same names and `CREATE INDEX CONCURRENTLY`, outside a
   transaction. The migration then skips them.
4. Nothing else has to change. To use what is new:
   - `Accounts::last_active_at` says when an account was last used, to the hour. It starts
     empty. Fill it from your own records if you have them. Forgetting an account clears it.
   - `from_source` on `ServiceMessage`, `OptionalMessage`, `GroupMessage` and `InAppMessage`
     stores your campaign or automation ID in `delivery.message.source_id`. It stays when a
     person is forgotten, so never put anything about a person in it.

If you keep your own privacy register for these tables, add both new columns. `parts`
already has them.

Check with `effigy rust:test:db -- -p underlay-auth -p underlay-delivery -p underlay-payments`,
and by starting your app on a migrated copy of your data.
Contracts [030](../knowledge/contracts/030-auth-and-session-systems.md#when-an-account-was-last-used),
[061](../knowledge/contracts/061-message-delivery-and-consent.md) and
[062](../knowledge/contracts/062-payment-event-intake.md) own the shapes.

## Unreleased: schedule state and outbox retries

Impact class: `breaking` for apps using `underlay_jobs::postgres`, because the new build
needs new columns and an outbox event no longer retries forever.

1. Before deploying the build, apply
   [`0006_add_job_scheduled_task.sql`](../../rust/crates/underlay-jobs/migrations/0006_add_job_scheduled_task.sql).
   If you have `platform.domain_events`, also apply
   [`0007_add_domain_event_retries.sql`](../../rust/crates/underlay-jobs/migrations/0007_add_domain_event_retries.sql).
   Each builds indexes, which blocks writes to its table while it runs.
2. Decide how long an outbox event may keep failing. The default of 20 attempts spans a
   little over an hour; change it with `OutboxConfig::with_max_attempts`.
3. Show staff events with `failed_at` set, and
   [let them requeue one](./055-background-jobs.md#error-handling).
4. Check for schedules that are off. Deploys used to turn every registered task back on;
   a disabled one now stays off until staff enable it. That includes a task dropped from
   the code before `0006`, if the code later brings it back.
5. If your own code creates jobs for a scheduled task with `enqueue_in_tx`, call
   `ScheduledTaskRepository::mark_completed` when they finish. Only jobs `Scheduler`
   creates stamp `last_completed_at` now. Jobs already queued when `0006` runs do not.
6. With `underlay-privacy`, the register expects the new columns. `platform.events` now
   deletes a failed event once its period has passed since `failed_at`.

Way back: the previous build runs with both migrations in place. It ignores the retry
columns, so it tries failed events again and turns disabled schedules back on.

Validate with your migrations and tests. See
[055 - Background Jobs](./055-background-jobs.md) and
[contract 060](../knowledge/contracts/060-jobs-events-and-operator-systems.md).

## Unreleased: Nightfire 0.7 removed from Underlay

Impact class: `breaking` for any caller still importing Underlay's retired
Nightfire wrappers or features.

Underlay no longer depends on or wraps Nightfire in either Rust or TypeScript:

- Removed `@inflatable-cookie/underlay/nightfire/editor`,
  `./nightfire/media`, and `./nightfire/content-card`, and removed the
  `@inflatable-cookie/nightfire` peer and dev dependency from `package.json`.
- Removed `underlay-storage`'s `nightfire` feature and
  `underlay_storage::media::nightfire`, removed `underlay-core`'s
  `validation-nightfire` feature and `nightfire_validation_to_app_error`, and
  removed `nightfire` from `Cargo.toml` / `Cargo.lock`.
- `underlay-storage`'s `full` feature now enables only `renditions`.

Required app actions:

1. Depend on Nightfire 1.0 directly (`nightfire` and
   `@inflatable-cookie/nightfire/*`).
2. Replace `underlay_storage::media::nightfire` with Nightfire 1.0's
   `Opened::walk` / `Checked::walk`, emitting `MediaUsageEdgeInput` values into
   `sync_media_usages_for_record(...)`.
3. Map Nightfire validation errors to `AppError` directly at your API boundary.
4. Own your media-picker context, media block editor registration, and
   `ContentCard`-style wrapper in app code.

See [076 - Nightfire Integration](./076-nightfire.md) and
[070-nightfire-and-migration-systems.md](../knowledge/contracts/070-nightfire-and-migration-systems.md).

## Adopting message delivery

Start with an empty database. Copy
[`0001_create_delivery_tables.sql`](../../rust/crates/underlay-delivery/migrations/0001_create_delivery_tables.sql),
[`0002_allow_unusable_entries.sql`](../../rust/crates/underlay-delivery/migrations/0002_allow_unusable_entries.sql),
[`0003_record_lifted_stops.sql`](../../rust/crates/underlay-delivery/migrations/0003_record_lifted_stops.sql) and
[`0004_record_click_expiry.sql`](../../rust/crates/underlay-delivery/migrations/0004_record_click_expiry.sql),
[`0005_keep_group_totals.sql`](../../rust/crates/underlay-delivery/migrations/0005_keep_group_totals.sql) and
[`0006_add_message_source.sql`](../../rust/crates/underlay-delivery/migrations/0006_add_message_source.sql)
into your migrations and apply the `underlay-jobs` migrations. The original `0001`
was edited before release. If you applied an earlier unreleased copy, replace it
and rebuild your disposable database. A live-system move needs its own design.

1. Start `MailStreams` with `must_be_test` outside production, or `not_checked` for a local
   mail catcher. Raise the alerts it returns. For SES, use a configuration set per stream.
   The service set must suppress only `BOUNCE`, and the key needs `ses:GetConfigurationSet`.
2. Make and retain three secrets of at least 32 random bytes for `address`, `dedupe` and
   `event`. Keep each for as long as a backup could need it.
3. Implement `DeliveryProduct` with a versioned purpose list, `has_template`, `render`
   and `check`. Give a message the same rendered content on every attempt. Call
   `Delivery::start` with the streams, keys and `SendSettings` before starting workers.
4. Call `register_jobs` in each worker and schedule `sweep_task()`. It also [recovers our
   jobs](../knowledge/contracts/061-message-delivery-and-consent.md#when-a-worker-is-killed) when a
   worker is killed. A schedule of your own for it must allow overlap. Call `queue` in the
   transaction for the change being reported. Send codes through `CodeMailer` for
   `underlay_auth::accounts`, or call `send_code` after commit. Never retry a code on
   your own after `Unknown`.
5. Check provider webhooks with `PostmarkEvents`, `ResendEvents` or `SesEvents`, then
   call `record_event` for service mail. SNS topics must use `SignatureVersion` 2.
   Call `suppress` to add a stop and `release` for support. Take your account row first.
   Call `lock_recipients` first within Delivery when the transaction covers several recipients.
6. On deletion, call `subject_addresses` and `forget_person` and save the receipts.
   Include `export_subject` in your export. Give an address its time with
   `SubjectAddress::theirs` only when staff have confirmed when this person alone held it.
   Export uses those same times. Its `others` flag tells staff something was left out.

After a restore, raise the restore number before any process starts. Run lost erasures
again, then `recover_stops`, then `release_after_restore` per kind. Commit and call it
again until it is `finished`; mail of that kind stays held until then. Waiting messages of
that kind end as `unknown`. Your own optional senders must treat `StopCheck::Held` as “not now”.

Leave SMTP `with_resend_refusing_duplicates` off until a test account proves it refuses
duplicates. Before changing to another provider account with it on, stop workers and
let open attempts finish.

Check with `effigy rust:test:db -- -p underlay-delivery`.
[Contract 061](../knowledge/contracts/061-message-delivery-and-consent.md)

### Messaging clean-up

Breaking in the next minor release. Apply migrations 0004 (`DELIVERY_RETENTION_SQL`) and
0005 (`DELIVERY_TOTALS_SQL`) before the new build. They work with clicks and messages already
stored. 0005 marks each grouped message that has a click, so it reads `delivery.click` once.

1. Choose `SendSettings::history_days` and set 30 or more. Call
   `underlay_privacy::messages_by_time(history_days, &mut privacy_settings.own_code)`
   (feature `messages`) to install the schedule rules, and use the messages part it
   returns in the privacy register.
   Remove any delivery classes from `deleted_elsewhere`. Pass the started `Privacy`
   as Delivery's `delete_guard`.
2. Register the privacy jobs and schedule `Privacy::watch_task()` and
   `Privacy::schedule_task()`. Review and confirm the dry runs before the first
   real deletion. Keep the existing
   delivery sweep for sending recovery and finished erasures. Turn off app jobs
   that purge the same messages, links or consent before confirming the dry runs.
3. After promoting an address key, run `rehash_addresses` and record the remaining
   counts by key. Call `remove_key` when a non-current key has zero references.
   Keep its secret for any backup that still needs it.
4. Move direct sends from `EmailAdapter::send`, `EmailManager::send` and
   `EmailManager::send_email` to `MailStream::deliver` or
   `EmailAdapter::deliver` with an explicit sender. Build one `OutgoingEmail` per
   recipient, using `service` or `optional`, and keep the message ID stable
   across any retry permitted by the contract. Optional mail needs an unsubscribe
   link. Implement `deliver` on any custom sender, and handle the five
   `DeliveryOutcome` variants where you used `SendResult` and send-specific
   `EmailError` variants. For queued mail and account codes, use Delivery's
   queue and code paths.

5. Keep a campaign's totals. Clean-up now adds each deleted message of a group to
   `delivery.group_total`, and `group_counts` reads live messages and those totals together,
   so a campaign's numbers do not fall when its history goes. `GroupCounts::read` is how many
   in-app messages were read. It is a part of `Sent`. `clicked` and `read` no longer fall when a
   click record expires or someone is erased. `group_left_out` lists people, so it returns
   fewer after clean-up. For a list of campaigns call `group_counts_for` with the page's
   groups, in place of `group_counts` once for each row.

   If the app keeps such totals itself, with its own table or a trigger on
   `delivery.message`, move them once and drop both. In one transaction, drop the trigger,
   copy the rows, and drop the table, before the first clean-up runs on the new build. A
   trigger that is still there counts each message twice. `acme.campaign_totals` stands for
   the app's table, with one row for each group, status and reason:

   Run this as one migration, or inside a transaction when running it by hand.

   ```sql
   DROP TRIGGER IF EXISTS campaign_totals_on_delete ON delivery.message;
   INSERT INTO delivery.group_total (group_id, status, reason, count, clicked, read)
   SELECT k.group_id, k.status, coalesce(k.reason, ''), k.count, k.clicked, k.read
   FROM acme.campaign_totals k
   JOIN delivery.message_group g ON g.id = k.group_id;
   DROP TABLE acme.campaign_totals;
   ```

   Set `clicked` and `read` to 0 where the app did not keep them. Each must be at most
   `count`. A click record that expired before migration 0005 is not counted in `clicked`,
   because nothing remained of it to find.

Check the app's database, hold, unsubscribe and provider tests after the
migration. In Underlay, run
`effigy rust:test:db -- -p underlay-delivery -p underlay-privacy`.
[Contract 061](../knowledge/contracts/061-message-delivery-and-consent.md#clean-up)

### Consent and unsubscribe

For optional mail, set `SendSettings::unsubscribe`. For deletion, pass the optional
consent keep date to `forget_person`. Pass `None` to delete consent with the person.
`check_stops` answers `NoConsent` for a `NeedsConsent` purpose until there is a yes here.

1. Make one more secret of at least 32 random bytes, for links. Pass it with the address of
   your unsubscribe page in `UnsubscribeSettings`. Changing it later breaks no link.
2. Name the wording of each optional purpose with `asking_with`. The list keeps its version.
   At start-up call `publish_wording` for every version.
3. Show `current_wording` and send its version and locale back with the form, never the text.
   Record every answer with `record_consent`. On `WordingOutOfDate` show the new words and
   ask again.
4. A contact must first prove the address with a code. Pass the time in `proved`. For someone
   signed in, pass the latest time you know, and send optional mail only to an address they
   have proved. Otherwise anyone could sign up someone else's. Public forms give one reply
   whatever happened, except for `WordingOutOfDate`.
5. For provider events you match yourself, keep calling `suppress` for a complaint. Call
   `record_consent` with `WithdrawnBy::ProviderEvent` for an unsubscribe, and for a complaint
   about optional mail as well. If the unsubscribe is about service mail, or you cannot tell
   which message it was, call `suppress` with `Stop::unsubscribed_from_all` instead.
6. In every sender of optional mail that Underlay does not [queue](#automations-and-in-app-messages) for you, call `check_stops`, then `unsubscribe_link` in the same
   transaction, and send with `OutgoingEmail::optional`.
7. Serve the link's address without sign-in, cookies, CSRF check or redirect. `GET` calls
   `read_unsubscribe_link` and shows a button. The button and mail providers `POST`
   `List-Unsubscribe=One-Click`, which `one_click` (feature `axum`) checks. The page must not
   submit itself. If either call answers `NotOptional`, say that these are service messages now
   and cannot be stopped here, and not that anything was turned off.
   Send `Referrer-Policy: no-referrer`, keep tokens out of logs, and limit by
   IP only requests that get a 404. You may also limit repeats of one link, generously.
8. On deletion, `start_erasure` turns withdrawals here into stops, so stop doing that
   yourself. A contact's own yes is deleted only if the address is given with its time.
   Without one it stays and still allows mail, but what was already waiting for them is cancelled. The export's `others` flag shows staff that
   such rows exist.
9. A stop on everything (`Stop::unsubscribed_from_all`) follows the person to any address, and
   only they can lift it. Name the words with `PurposeList::lifting_with` and publish them. On a
   signed-in person's preference page, call `optional_mail` when the page opens. If it returns
   `OptionalMail::StoppedByThem`, show `current_lift_wording` and a button, and call
   `lift_own_stop` when they press it. The read does not take person or address locks, so it does
   not wait behind a send; its answer may be out of date, and the lift checks again. An
   address-only contact gets `NotStopped`, so the read cannot reveal whether a public address is
   stopped.
   Call `lift_own_stop` only for whoever is signed in, or for a contact with a fresh proof, and
   never for support. It starts nothing: ask again for each purpose, because an older yes no
   longer counts. `OptionalMail::Stopped` means that something else stops their mail, which
   support can look at. Show stop details only to somebody who is signed in or has proved the
   address. In `ConsentEntry`, `purpose` is now `None` for a lift.

**Choices from an older system.** Call `import_choice` for each, newest first for each person,
with its own date and a key that never changes. Use a different key for each purpose. Leave out what is not known. A withdrawal
becomes a stop too. For a historical stop, including an unsubscribe from everything,
call `import_stop` with the stop and its original time. It marks newly recorded stops
as `import` and respects a later lift. Both import calls use your transaction. Import
choices before sending optional mail. A yes for someone who was deleted is refused.

### Campaigns

Give `MailStreams::start` an optional stream, and set `SendSettings::unsubscribe`. Apply
`0002_allow_unusable_entries.sql`, and update every worker before you hand over a campaign.
`DeliveryProduct::render` takes a second argument, `links`.

1. Put `links.unsubscribe()` in the text and the HTML of every optional template. Without it
   the message is not sent.
2. Choose the audience and call `queue_group` once, with the campaign's ID, a `GroupMessage`
   and everyone, in the transaction that marks the campaign as started. Tens of thousands are
   fine. Make it the last step and the only delivery call there, and commit at once: a
   deletion waits until you do, and so does handing over any other campaign, though a code does
   not. Either may answer `Busy` after 5 seconds. Nothing was saved, so run it again. Underlay keeps the list and queues
   it, so after the commit you need nothing more. Repeating it is safe and adds nobody. On
   `GroupCancelled`, stop.
3. In `check`, answer with an address the person has proved, or skip. Consent and stops are
   checked for you just before each message goes.
4. Call `cancel_group` to stop it. A message being sent at that moment may still arrive.
5. Show `group_counts`, or `group_counts_for` for a list of campaigns. `Listed` have not been queued yet, and `because` counts by reason. `read` is how many in-app messages were read, a part of `Sent`.
   `clicked` counts messages with a link opened by anyone, mail scanners included. Do not
   call it people. `group_left_out` lists those who will not get it or may not have, 200 at a
   time.
6. To count clicks, make one more secret of at least 32 random bytes and set
   `SendSettings::clicks`. Use `links.click(url)` in templates, and serve the address with
   `follow_click` (feature `axum`) and no sign-in. Never track a link that signs someone in.
   Keep tokens out of logs. To change the secret, first give every process the new one in
   `also_reading`. Then make it the current one, and keep the old one in `also_reading`
   until its links have ended.
7. Delete your campaign sender and its claims for each person. If you stored the frozen
   audience yourself, let any campaign you have started finish, then delete that table, the
   job that hands it over in parts, its progress and retry marks, and its place in your
   deletion, export, retention and restore steps. Choosing the audience, approval, templates
   and screens stay yours.

A campaign is sent one message at a time and gives way to receipts. If the provider takes
200 ms for each, 100,000 take about six hours. Each message ends after 72 hours unless you say, and 14 days at most.

### Automations and in-app messages

There is no new migration. `forget_person` and `export_subject` now cover everything the crate
stores. `forget_person` returns two more receipts, at the end, for `InApp` and `Throttles`.

1. Finish the change to this version in every worker before you queue anything below. An
   older one sends without limits.
2. Call `queue_optional` in the transaction for the event behind an automation, with a key
   made from the automation, the event and the person. Give the time the event happened.
3. In `check`, add the limits to your answer, such as
   `Check::send(address).quiet(hours).throttle(Throttle::once_ever("welcome"))`. `QuietHours`
   takes the names of the person's time zone and your own, for when theirs is missing or
   wrong. It fails if yours is wrong too. Name a
   throttle after what is limited, and never put an address in it. Do not rename one: a new
   name starts again.
4. For the app, add `Channel::InApp` to the purpose, in a new version of the list with
   `loosened_from`. This gives each such purpose one switch for email and app together.
   Register two purposes if people should choose separately.
5. Call `queue_in_app`, and answer `check` with `Check::show()` when `message.channel` is
   `Channel::InApp`. List with `in_app`, render the templates yourself, and call `mark_read`.
   Pass both the person who is signed in, never an ID from the request.
6. Copy what you already sent "once ever" before you switch over. There is no import for it:
   skip those people in `check`.
7. If you clear by kind, add `EraseKind::InApp` and `EraseKind::Throttles`. Holds on
   `delivery.in_app` and `delivery.throttles` are asked about.
8. After a restore, an automation could send a "once ever" message again if it first went
   after the backup. Decide whether to turn it off before `release_after_restore`.

Retiring an optional purpose, or taking a channel from it, now also skips what is waiting for
it, as `purpose_off`. A renamed one goes on.

Check with `effigy rust:test:db -- -p underlay-delivery`.

## Adopting payment events

Start with an empty database. Copy
[`0001_create_payment_tables.sql`](../../rust/crates/underlay-payments/migrations/0001_create_payment_tables.sql),
[`0003_add_payment_uncollectible.sql`](../../rust/crates/underlay-payments/migrations/0003_add_payment_uncollectible.sql)
and [`0004_add_list_indexes.sql`](../../rust/crates/underlay-payments/migrations/0004_add_list_indexes.sql)
into your migrations and apply the `underlay-jobs` migrations. The original payment
migration was edited before release. If you applied an earlier unreleased copy, replace it
and rebuild your disposable database. A live-system move needs its own design.

1. Choose the Stripe account and mode for each environment. Use `must_be_live` in
   production and `must_be_test` elsewhere. Give a restricted key read access for balance,
   events and the Stripe objects your product uses. See the
   [account guard](../knowledge/contracts/062-payment-event-intake.md#start-up).
2. Implement `PaymentProduct`. Set access from the current view using `kept()`, so a
   refund or dispute counts even if the payment is settled. The callback can be called
   again with the same facts. For `Why::Restore`, put access right without sending a receipt.
   For `Why::CatchUp`, do all that you do for `Why::Event`.
3. Put the product in `PaymentSettings::product`. Call `Payments::start` before serving
   requests or starting workers. Give it an audit table and an `AlertSink` that reaches
   staff. Register the job handlers in every worker and schedule `sweep_task()`. It also starts the
   hourly [catch-up](#catching-up-on-missed-events). Without it, nobody can be asked to pay after two hours.
   It also [recovers our jobs](../knowledge/contracts/062-payment-event-intake.md#when-a-worker-is-killed) when a
   worker is killed. A schedule of your own for it must allow overlap.
4. Pass the Stripe signature header and the exact body to `receive`, or mount
   `receive_request` with the `axum` feature. Answer 200 after the event and its job are
   stored. Keep the body out of logs and storage.
5. Call `expect` in your own transaction before locking or changing your existing rows,
   then `may_ask` before asking Stripe. Use the returned keys and
   `PAYMENT_ID_METADATA`. Call `attach` where applicable and use `find_asked` if the
   ask's result is uncertain. Follow the [asking rules](../knowledge/contracts/062-payment-event-intake.md#ask).
6. Use `payment_by_stripe_id` to find the payment linked to a Stripe object in that account.
   An event about an unrecognised payment still gets recorded. Staff can review its
   unmatched flag and use `match_record` when they know which record it belongs to.
7. Call `forget_person` in the deletion transaction and include `export_person` in your
   export. First cancel every subscription the customer has at Stripe, and close their open checkouts
   and invoices. `export_person` lists every subscription we know is theirs. Practise the [restore](#restoring-a-backup-of-payments) before you go live.

Keep test payments in Stripe's test mode until the relevant cases pass the
[invoice gate](../knowledge/contracts/062-payment-event-intake.md#invoice-gate).
Use the `testing` feature's `ScriptedStripe` and `EventSigner` in tests.
Check with `effigy rust:test:db -- -p underlay-payments`. To test without subscriptions,
run `oxide test -p underlay-payments --no-default-features --lib --tests -- --ignored --test-threads=1`.

### Catching up on missed events

Every hour and at each start, the payment jobs ask Stripe for what never arrived. There is no
migration and nothing more to schedule. If you already run an earlier build:

1. Handle `Why::CatchUp`, and `payments.held` from every call that asks for money. Say that
   payment will be back in a moment.
2. Expect a short hold after **every** start, until the first run finishes. It takes seconds,
   but it needs a worker, so start the workers with the web processes.
3. Expect a longer hold after the first start with this build. The marker is as old as the account's
   row. If that is over 29 days, everything made at Stripe since is read again. Do it at a quiet time.
4. A restricted key needs read access for events, checkouts, invoices, payment intents, refunds,
   disputes and, if you use them, subscriptions.
5. Send `payments.events_missed`, `payments.long_gap` and `payments.catch_up_late` to staff. All
   three mean that nobody can pay for now.
6. Show staff `left_over`. A hold lifts by itself once that is empty. If something in it can never
   be read, staff look at it in Stripe and call `lift_hold`.
7. With `subscriptions` turned off again, a live subscription still stops `forget_person` and
   `retire_account`. Cancel it at Stripe, and turn the feature on to record that.

To go back, release any held account, then run the earlier build.

### Restoring a backup of payments

1. Stop every process. Restore the database.
2. Raise the restore number, the same one that Delivery uses, and start again. The account is held.
3. Wait until `left_over` says `is_caught_up` and lists no `events`.
4. Run the deletions made since the backup again. If one is refused with
   `payments.subscription_live`, cancel what `export_person` still shows as live, and refresh it.
5. Clear what `left_over` still lists. Match each payment or subscription that was paid with
   `match_record` or `match_subscription`. Expire each open checkout at Stripe.
6. Go through every other payment and subscription flagged `unmatched`. A match made since the backup
   is forgotten, so make it again. Otherwise its record looks unpaid and can be asked for twice. If
   that says `payments.record_busy`, call `find_asked` or `find_asked_subscription` on the record's
   own one first.
7. Call `lift_hold` with a reason. Until then, send no refunds and ask nobody to pay.

Begin no new deletion before step 7. A subscription whose row was lost does not say whose it is, so
`forget_person` cannot refuse for it.

Always raise the number. Without it the account is held only until everything is read, and then
lifts by itself. Receipts may go out twice, and nobody is told to make the matches in step 6 again.

### Clean-up (step 5)

**Compile change:** `PaymentSettings` now requires `keep: KeepSettings`. There is no
default for `payments_days`; the product must choose it (seven years,
`RECOMMENDED_PAYMENT_DAYS = 2557`, is recommended). `KeepSettings::new(payments_days)`
sets the event defaults (`applied_events_days = 365`, `ignored_events_days = 90`,
minimum 60 days for each) and leaves `remove_old_payments = false`.

1. Pass `keep: KeepSettings::new(RECOMMENDED_PAYMENT_DAYS)` (or your confirmed period)
   in `PaymentSettings`.
2. Leave `remove_old_payments` as `false` until
   [Q-012](../knowledge/questions.md#q-012--should-we-ask-stripe-for-its-redaction-tool)
   is settled. Nothing schedules `Payments::remove_old_payments`, and calling it while
   off returns `payments.cleanup_disabled`.
3. `sweep_task()` automatically schedules the daily low-priority `payments.clean_up`
   job for applied and ignored events and recovers it if a worker is killed. There is no
   new migration and no new schedule to add.
4. Delete your own housekeeping jobs that prune `payment.provider_event`. Do not add a
   job that deletes `payment.payment` rows.
5. If the app uses `Privacy`, pass it as `delete_guard`. Without it, once `Privacy::start` has
   run, `payments.clean_up` fails with `privacy.not_asked`. Place no hold on `payment.link` until
   every machine runs a build whose clean-up asks. While one is on, even for one person,
   clean-up pauses for everyone, and carries on the day after it ends.

The privacy register class `payment.link` keeps `Limit::None` until Q-012 is settled.

### Subscriptions

Leave the feature off when the app has no subscriptions. A subscription payment is
then recorded as unmatched. Before the first sale:

1. Enable `subscriptions` and copy
   [`0002_create_subscription_tables.sql`](../../rust/crates/underlay-payments/migrations/0002_create_subscription_tables.sql)
   and [`0005_add_subscription_payment_index.sql`](../../rust/crates/underlay-payments/migrations/0005_add_subscription_payment_index.sql)
   into your migrations. Give a restricted key `subscription_read`.
2. Implement `subscription_changed`. Call `expect_subscription` and
   `may_ask_subscription` as you would for a payment. Put the ID under
   `SUBSCRIPTION_ID_METADATA` in both checkout and subscription metadata. Make one
   checkout per ask, and give every checkout for one person the same Stripe `customer`. Use `match_subscription` to give an unmatched subscription a record.
3. Before `forget_person`, cancel the person's subscriptions in Stripe and call
   `refresh_subscription`. Expire any open checkout and call `find_asked_subscription`.
   Erasure refuses while a subscription can still charge, including an `unmatched`
   [second one from the same ask](../knowledge/contracts/062-payment-event-intake.md#a-second-subscription-from-one-ask).
   It cannot refuse for one with no person, so look at any `unmatched` alert soon. On
   `payments.person_deleted`, cancel that subscription at Stripe first: it is charging someone
   who was deleted.
4. If you use the privacy register, use `payments_with_subscriptions()` in place of
   `payments()`. Wait for the subscription cases in the
   [invoice gate](../knowledge/contracts/062-payment-event-intake.md#invoice-gate)
   before taking real money.

**In `subscription_changed`:**

- Decide access with `is_paid_up()`, never `status` alone. `Active` can be unpaid.
- It is false for about an hour at each renewal, before Stripe takes the money, and until the
  customer pays if you send invoices. Allow for that with your own grace, counted from the items'
  periods.
- It is false after any refund of the current period, however small, and while you have paused
  collection. If you want to keep access then, decide from `latest_payment`.
- It says nothing of whether the subscription is over. Check `status` and `ended_at` too.
- One record can have had several. News of one that is over must not take away what another gives.
- An unmatched one has no record and no person here, even if staff lists show one. Give it nothing.
- `payment_changed` is also called for each of its payments. A refund on an earlier renewal arrives
  only there.

**When you change a plan at Stripe:**

- Use `payment_behavior: pending_if_incomplete`, so a declined upgrade leaves the old plan paid up.
  With Stripe's default the change is made and owed, and access stops. Put the old plan back before
  you void that invoice, or they keep the new one.
- Use `proration_behavior: always_invoice` for an upgrade, or it is used before it is billed.
- If the current invoice is unpaid, use `proration_behavior: none` and void that invoice. Otherwise
  Stripe credits time nobody paid for.
- If you void a renewal, a hand-made invoice on the subscription replaces it only with the renewal's
  exact start and end. If you collect the money outside the subscription, access stays off until the
  next renewal. Give it yourself.

Once you have sold one, leave the feature on. With it off, their news is not read, so
`forget_person` goes on refusing for one that has since been cancelled, an export leaves them out,
and `subscription_changed` misses refunds.

### Uncollectible invoices

An invoice marked uncollectible in Stripe still reads as `open` (or `processing`), because it
can still be paid. `PaymentView` now carries `uncollectible: bool`, which is true only while
the invoice last read is marked uncollectible.

1. Copy
   [`0003_add_payment_uncollectible.sql`](../../rust/crates/underlay-payments/migrations/0003_add_payment_uncollectible.sql)
   (`PAYMENT_UNCOLLECTIBLE_SQL`) into your migrations after `0001`, whether or not you use
   `subscriptions`. It is additive and safe to run twice; existing and imported rows read as
   `false` until their next read.
2. In `payment_changed`, if your product grants access or delivers something before an invoice
   is paid, pause or take it back when `change.now.uncollectible` becomes `true`, and restore
   it if the invoice is later reopened or paid. Turning `uncollectible` on or off notifies the
   hook on events, catch-up and repeat reads; repeats and out-of-order events change nothing.
   It is not an alert and not an `Attention` flag.
3. For a subscription's invoice, read `uncollectible` from `latest_payment` in
   `subscription_changed`. Changing it notifies `subscription_changed` like any other change of
   the latest payment, and `is_paid_up()` does not change.
4. Do not read `payment.*` tables directly to detect uncollectible invoices; rely on
   `PaymentView::uncollectible` in the hooks.

Check with `effigy rust:test:db -- -p underlay-payments`.

### Staff lists: one payment's events, and refunds by day

These two reads are additive and need no migration. Use them instead of querying the
`payment` tables from a staff screen.

1. **Compile change:** `EventFilter` gains `payment: Option<PaymentId>`. A struct
   literal that lists every field and has no `..Default::default()` needs the new
   field. One built with `..Default::default()` needs nothing.
2. Set `filter.payment` to one payment to list only its events. It combines with
   `account`, `status`, `kind` and `event_id` (Stripe's ID), and `total` counts the
   combined filter. The order stays newest first. There is no search box, sort
   option or lookup by our own event ID: find one event by `event_id`.
3. Call `refunds_by_day(&account, start, end)` for a chart of refunds by day. The
   range is start-included and end-excluded, counted by `requested_at` in UTC. It
   counts `pending` and `succeeded` refunds only, and gives one row per day and
   currency that has any: `day`, `currency`, `count` and `total` in minor units.
   Currencies are never added together, and days with none have no row, so fill the
   gaps in your screen. A range over 400 days, or ending before it starts, returns
   `payments.invalid`. Exactly 400 days is allowed, and an equal start and end
   gives no rows. Each row holds nothing about a person.

```rust
let events = payments.list_events(
    &EventFilter { payment: Some(id), ..Default::default() }, 50, 0).await?;
let days = payments.refunds_by_day(&account, start, end).await?;
```

Check with `effigy rust:test:db -- -p underlay-payments`.

## Adopting the privacy register, step 1

Additive, and not yet in a release. Do not pin it before Review A of
[contract 063](../knowledge/contracts/063-privacy-requests-retention-and-audit.md) has
closed. Nothing deletes, holds or exports yet, so keep your own clean-up and deletion code.

1. Copy
   [`0001_create_privacy_tables.sql`](../../rust/crates/underlay-privacy/migrations/0001_create_privacy_tables.sql)
   into your migrations. First make sure the build you would roll back to accepts a migration
   it does not know (`set_ignore_missing(true)` in SQLx).
2. In an Underlay checkout at the commit you pin, write the first draft from a local
   database with your full schema:

   ```bash
   DATABASE_URL=postgres://... oxide run -p underlay-privacy --features cli \
     --bin underlay-privacy-draft
   ```

   It lists what Underlay does not, with nothing decided. Tables Underlay owns appear only if
   you added columns to them.
3. Decide each one, table by table, with whoever answers for privacy. The database cannot tell
   you what is true, so read [what the check cannot
   see](../knowledge/contracts/063-privacy-requests-retention-and-audit.md#what-the-check-cannot-see).
   Move tables with nothing personal to `plain`. Add columns to `joined` if the owner deletes
   the row, and keep them in a class of your own with `columns_only` if the row stays. For each
   table you blank, test that clearing a real row works.
4. Register `auth.users.role`, your audit table and any captured mail table yourself. Say
   `CanHold::No` everywhere until step 2.
5. Fail your database tests unless the check finds nothing:

   ```rust
   let register = Register::new(vec![
       parts::sqlx_migrations(),
       parts::sign_in(Period::Days(90)),
       parts::profile(),
       acme_tables(),
   ]);
   let found = register.check(&mut conn).await?;
   assert!(found.is_empty(), "{found:#?}");
   ```

   Leave out a part whose tables you do not have.
6. Call `Privacy::start` when the app starts, with an `AlertSink` that reaches staff. A
   register that differs alerts and never stops the app. A missing `privacy` migration does.

To rename, split or move a class later, give its old name with `Register::renamed` before any
row is copied. Way back: the previous build, leaving the empty tables.

## Adopting holds and timed deletion, step 2

Additive once step 1 is adopted, and not yet in a release. No app deletes a real person until
step 4 of [contract 063](../knowledge/contracts/063-privacy-requests-retention-and-audit.md).

**Compile changes, even if you do not adopt it:** `SendSettings` and `PaymentSettings` have a
`delete_guard`. `None` keeps today's behaviour until the app first calls `Privacy::start`.
Using `underlay_auth::accounts::check_schema` also needs auth migration `0006` first, and so
does proving an address for the first time, which now sets older methods aside. **If you do not
use `Privacy`,** delete `auth.removed_credential` rows over a day old in a daily job of your own.

**If you already adopted step 1,** `Privacy::start` now takes the pool, the register, settings
and an alert sink. It needs both migrations and the outside log, so do steps 1 to 3 before you
take this version.

1. Copy
   [`0002_add_door_times.sql`](../../rust/crates/underlay-privacy/migrations/0002_add_door_times.sql)
   and
   [`0006_create_removed_credential.sql`](../../rust/crates/underlay-auth/migrations/0006_create_removed_credential.sql).
   If you added a column to `auth.credential`, add it to `auth.removed_credential` and to your
   register too.
2. Make a private bucket for the outside log, with different access from the database and its
   backups, and a secret of at least 32 random bytes. The app needs to list, read, create and
   delete there. A bucket that keeps versions needs a rule that expires old ones.
   Each environment needs its own secret and its own bucket, or one shuts the other's door.
3. Give `Privacy::start` the pool and `PrivacySettings`. The restore number is the one messages
   and payments use. If that number is already above 0, the door starts shut: run `restore`
   once. Every store a `File` column names must be in `stores`. List every class your own jobs still delete in `deleted_elsewhere`.
4. Pass the `Privacy` as the guard to `SendSettings`, `PaymentSettings`, `PurgeSessionsJob` and
   `PurgeLoginAttemptsJob`. Once `Privacy::start` has run, those without it are refused.
5. **Call `may_delete` in every other delete of a class that says it can be held,** in the same
   transaction and before it locks its own rows. That includes staff screens, soft-delete
   purges, old deletion code, and Underlay's jobs for the older sign-in tables and
   captured emails, which take no guard. If one delete of a class does
   not ask yet, set that class to `CanHold::No` in your register, Underlay's classes included.
6. Call `move_to_removed` wherever your own code removes a sign-in method or changes its
   secret. `remove_authenticator` and the first proof of an address do it for you.
7. Call `name_file` before saving a row that names a stored file, and `drop_file` when such a
   row or name goes. Index each such column, because the job looks in all of them before it
   deletes a file. Never use a storage key twice. An upload commits its row before it sends
   the file.
8. Call `register_jobs`, and schedule `Privacy::watch_task()` and `Privacy::schedule_task()`.
   Run the schedule once straight away, or it may alert that it has not run. Put the `door`,
   which needs the `axum` feature, in front of ordinary routes, and merge in unsubscribes, provider events,
   health checks and your restore command outside it. Workers check `is_open` before other jobs.
9. Move one class at a time: take it off `deleted_elsewhere`. Its first run only counts.
   Compare the count with what the old job deletes, turn the old job off, then call
   `confirm_run`.
10. **Place no hold until every machine runs the new build.** The old one does not ask.

**Watch for:**

- One person's hold on sign-in records pauses the two old purge jobs for everyone. The schedule
  skips only the held rows, so move that class early.
- A small class with a short period often has more than 10% due, and waits for someone.
- `forget_person` in messages is refused whole while a hold keeps any kind. If it clears by
  address, anyone's hold on that kind stops it.
- A machine that was off for over 6 hours starts with the door shut. Call `not_restored`.
- After a real restore, raise the number, start, and call `restore`. Practise it once.

**Way back:** the previous build, with the old jobs on. Only do it while no hold is live, unless
those jobs call `may_delete`.

## Adopting requests and exports, step 3

Additive once step 2 is adopted, and not yet in a release. There is no migration. A deletion can
be asked for, but nothing carries it out until step 4 of
[contract 063](../knowledge/contracts/063-privacy-requests-retention-and-audit.md).

**Compile changes if you adopted step 2:** `PrivacySettings` needs `exports`, and `stores` needs
an `EXPORTS` store, or `Privacy::start` fails. Register `Privacy`'s jobs again, for the job that
builds a file.

1. Run your register check. It has new findings: an exported JSON column must list its keys, and
   an exported column on a table that leads to nobody is refused.
2. **Read every `.exported()` mark again,** because from now on each one puts that column in
   someone's file. Text that may be about other people is `Kind::OthersText`.
3. Where a row names two people, such as who acted and whom it was about, give the entry its
   second way with `Table::also`, and mark each exported column `about_first` or `about_second`.
   Read [what the check cannot see](../knowledge/contracts/063-privacy-requests-retention-and-audit.md#what-the-check-cannot-see).
4. Make a private bucket for exports. Do not back it up, and give it a rule that expires
   everything after 30 days. A store of your own needs `put_file_create_only`,
   `signed_download_url` and `delete`, and one that a `File` column names needs `get_to_file`.
   A worker needs free temporary disk for the largest export. S3 takes files up to 5 GB.
5. Implement `TellReady` to queue a message that says the file is ready, with no link in it.
6. Build the request page. Give an action proof for `RequestKind::purpose`: with no target for
   `ask`, and with the request's ID as the target for `open_export`.
7. Send the link with `private, no-store`, and keep it out of logs and analytics.
8. Build the staff pages, and decide who may use them: `ask_for`, `confirm_identity`, `refuse`,
   `open_requests` and `open_request` do not check who calls. The colleague named as `reader`
   reads the file for other people's data before passing it on.
9. Send the new alerts to staff: `ExportFailed`, `RequestDue` and `JsonUnlisted`.
10. Export a made-up person, and read the file for anyone else's data.

**Way back:** the previous build. Empty the export bucket first, or let its rule do it.

## Adopting deletion, step 4

Additive once step 3 is adopted, and not yet in a release. There is no migration. It needs step 2
of contracts 061 and 062 where the app has messages or payments. Adopt it alone, and practise a
restore first. What each part must do is in
[contract 063](../knowledge/contracts/063-privacy-requests-retention-and-audit.md#delete).

**Compile changes if you adopted step 3:** `Restored` and `PlacedHold` have new fields, and
`PrivacyAlert` new values. An address with a space, or a domain that is not ASCII, is now refused
in `ask_for` and `confirm_identity`: write such a domain in its `xn--` form. A table of yours that
leads to a person through a sign-in method is refused too; lead it through the account. A class whose rows lead to a person through a row that is
blanked must be able to be cleared before it, or the check says that the order loops.
A blanked column that cannot be null, with a default that differs each time, such as
`gen_random_uuid()` or `now()`, is refused on a row that still names the person. So is a constant
behind a call that Postgres does not mark as immutable. Let it be null, or write a plain literal.

1. Turn on the `messages` and `payments` features if you use those crates. Add `Messages` and
   `PaymentLinks` to your parts. If you keep consent as evidence, call `keep_consent_for`, and
   register `delivery.consent` as `Blank`.
2. Write a `Part` of your own. `prepare` cancels subscriptions and closes open checkouts at
   Stripe. `stop` cancels bookings, invitations and waiting jobs, and returns each provider ID
   you will need. `clear_outside` deletes one copy, and treats "already gone" as success. Every
   call may come twice. Give each provider a class with no tables.
3. Implement `DeletionProduct`. `warn` queues contract 061's messages in the given transaction.
   Return the IDs of real messages, or nobody is approved. `replaced_addresses` gives those the account gave up since a time, so a thief who changed the
   address cannot hide the warning.
4. **Call `still_here` first in every job, webhook or slow request that writes about a person**
   outside their live session.
5. If a provider ID can turn up after the start, call `save_outside_id` in the transaction that
   learns of it. If it answers `false`, that person has no deletion under way. If their account is
   closed, delete the copy yourself.
6. If you import people, or let someone claim an old account, keep a list of who was deleted, as
   [Imports](../knowledge/contracts/063-privacy-requests-retention-and-audit.md#imports) says,
   and write it in `before_delete`.
7. Begin with `DeletionSettings::new`, which gives people 7 days to change their mind, and add
   your parts. Set `cooling_off_days` if you want another number. Call `allow_deletions` with it
   once at start-up, after messages and payments have started, on every machine that runs jobs.
   It refuses settings that could not finish a deletion. Register `Privacy`'s jobs again, for the
   one that deletes.
8. Build the staff pages for `plan`, `change_known_as` and `approve`. They do not check who calls.
   Whoever approves must see the plan, its concerns and the other addresses. Send back the plan's
   `version` and `read_at`.
9. Send the new alerts to staff: `ApprovalNeeded`, `DeletionStuck`, `ClassNotCleared` and
   `StartNotLogged`.
10. Move open requests across with `ask`, then remove your own deletion code. Nothing else may
    call `start_erasure`, `close_account`, `forget_account` or either `forget_person`. A deletion
    of an account that something else closed waits until the account is open again.
11. Add rules about whole people last. The first run of each only counts, like any other rule.
12. Delete a made-up person, search the database, files, logs and Stripe's test account for them,
    then restore a backup from before that and look again.

**Watch for:**

- A deletion waits while anyone's live subscription could still charge. The door stays shut after
  a restore for the same reason, so let payments catch up before you call `restore`.
- The empty account row stays while anything names it, such as your list of deleted people.

**Way back:** the previous build, with your own deletion code off. A deletion that has started
waits, with the person closed. Once anyone was deleted, keep imports off in any build that does
not read your list.

## Adopting proof clean-up and privacy reads, step 5

Additive once step 4 is adopted, apart from the one compile change below, and not yet in a
release. There is no migration.

**Compile change:** `Table` gains `pub export_note: Option<&'static str>`, set through
`Table::export_note`. Code using `Table::new(...)` needs no change; a `Table` struct literal
written out in full needs the new field. `Class` is unchanged. `Privacy::start` now also checks
that `privacy.requests` keeps proof longer than the outside log, matching `privacy.holds`.

1. **Check the period passed to `parts::privacy(...)` before adopting.** It had no effect before
   step 5, and now decides when proof of requests and ended holds is deleted once someone confirms
   the run. [Q-011](../knowledge/questions.md#q-011--how-long-do-we-keep-proof-of-privacy-requests)
   recommends six years. On the first run of `run_schedule`, `privacy.requests`, `privacy.holds`
   and `privacy.runs` each record a dry run and wait for `confirm_run`. Review the counts and
   confirm them. Proof clean-up obeys the 20-row and 10% stop, asks about holds, waits while the
   door is shut, and keeps live holds, unfinished deletions, requests with pending file removals,
   and anything a restore may still need.
2. Move your staff and account screens onto the new reads, and **delete direct queries against
   `privacy.request`, `privacy.export_file` and `privacy.hold`**:
   - `list_requests(staff, &filter, limit, offset)` for a paged staff list (open, closed, all or
     overdue; by kind; with `total` and `waits_for_me`). Overdue means open and due before the
     database's `now()`. `limit: 0` gives the `total` with no rows, for a count. It names nobody;
     `open_request` stays the audited way to see whom one is about. An exhaustive `match` on
     `RequestGroup` needs one more arm for `Overdue`.
   - `person_requests(person, limit)` for a person's own requests, newest first, with
     `file_until`. Pass the signed-in account's ID.
   - `export_access(request, account)` to distinguish a person's own finished file from one a
     colleague was named to review, sharing `open_export`'s check. `open_export` still makes the
     real proof-checked read.
   - `ended_holds(limit, offset)` and `hold(id)` for ended holds and single-hold lookups.
     `live_holds` is unchanged.
   None of these check who is signed in; the product decides who may call them. `list_requests`,
   `person_requests`, `export_access`, `ended_holds` and `hold` are refused while the door is
   shut. `live_holds` and `end_hold` are not, on purpose: staff may need both before a restore is
   finished. `live_holds` may lack holds until `restore` has put them back. Because `hold` and
   `ended_holds` are refused while the door is shut, a command that ends holds should not call
   `hold` first.
3. Add `Table::export_note(...)` on any product table that needs a short plain-words note beside
   its file in `index.html`. Underlay's `parts::messages` already sets the note on
   `delivery.consent_record`.
4. After a final comparison, **delete your old request tables** (keeping a final copy for 30
   days as the way back).

Check with `effigy rust:test:db -- -p underlay-privacy`.
[Contract 063](../knowledge/contracts/063-privacy-requests-retention-and-audit.md)

## Unreleased: exporting formatted text inside JSON whole (`Kind::OwnDocument`)

Additive, with no migration. One compile note: `Kind` gains the `OwnDocument` variant, so an
app that writes out an exhaustive `match` on `Kind` may need one more arm.

Use `Kind::OwnDocument` for JSON that is wholly the person's own writing, such as formatted
text with nested lists and mixed strings and objects, in a format the app already validates on
save.

- It works as a whole column (`json` or `jsonb`) and as a key inside `Kind::Json`.
- An export writes it exactly as stored, never treats it as unlisted, and never alerts. Sibling
  keys inside `Kind::Json` keep their own rules, and a mixed list under `Kind::Json` still
  drops unlisted items and alerts.
- Everywhere else it behaves like `Kind::OwnText`: it is personal, a `Blank` class must clear
  it or mark it `stays()`, clearing a `Kind::Json` column keeps only `Plain` keys and drops
  it, and the check, draft tool, plan and export page treat it as `OwnText`.
- **When not to use it:** nothing inside is checked on export. Never use it for JSON that can
  hold someone else's words or details, a staff note, a secret, or a storage key. Any file
  named inside needs its own row and `Kind::File` column.
- **Depth limit:** the JSON reader (`serde_json`) allows 127 entered containers (limit 128).
  Because each exported row is wrapped in an object, a whole-column `OwnDocument` may nest up
  to 126 levels and one inside a `Kind::Json` key up to 125 (the exported `.json` file adds
  one outer array around the rows). A deeper document fails that export with an ordinary error
  and raises `PrivacyAlert::ExportFailed`, never a silent gap.

[Contract 063](../knowledge/contracts/063-privacy-requests-retention-and-audit.md)

## Unreleased: account stored shapes

Additive for Rust code. `underlay-auth` migration `0004` is the exception: it renames
the plural auth tables, and `sync-migrations` copies it. Do not apply it until the
app's own queries use the new names. The previous build cannot run after a rename, so
agree a way back first.

| Old | New |
| --- | --- |
| `auth.credentials` | `auth.credential` |
| `auth.sessions` | `auth.session` |
| `auth.auth_state` | `auth.state` |
| `auth.verification_sessions` | `auth.verification_session` |
| `auth.login_attempts` | `auth.login_attempt` |
| `auth.security_alert_events` | `auth.security_alert_event` |

1. Apply migration `0003` first, or your port of it.
2. Try `0004` on a copy of your data. It stops, with a count and no change, if
   addresses clash once `A`–`Z` is folded, a passkey or Google link has no ID or shares
   one, or an account has two passwords, authenticators or Google links. It warns about
   addresses with outer spaces or letters outside ASCII. A view or trigger on a
   `VARCHAR` column, or a foreign key to the old address rule, also stops it; drop those
   first.
   If your app stores its own account or session status, or credential type, make sure
   a `CHECK` lists it: `0004` keeps such values, but adds Underlay's list where there is
   none. The `CHECK` must be on that column alone. One `CHECK` over several columns
   counts as having no list.
3. Change `ON CONFLICT` clauses, and error handling, that name the old address rule. The
   only uniqueness rule left is `lower(email COLLATE "C")`. Write a login attempt's IP
   as `INET`, and its time as `attempted_at`.
4. Update queries, views, functions and triggers that name the old tables. Pass
   `auth.state` to `AuthStateStore`, and schedule the
   [new clean-up jobs](./055-background-jobs.md#recommended-schedules).
5. If your app relied on Underlay's default role, set the role itself: `0004` drops that
   default and list. It keeps them if you changed the list.
6. If your session table holds a second factor in columns other than `mfa_method` and
   `mfa_verified_at`, edit your copy of the migration to read them.
7. Clear any `email_verified_at` that did not come from a code used at that address.
8. Call `underlay_auth::accounts::check_schema` at start-up. It names each table and
   column that is wrong.

## Unreleased: account sessions

Additive. Nothing changes until you call it, and the older session service stays.
`underlay_auth::accounts::Accounts` starts, refreshes, raises, checks and ends sessions,
by the rules in
[contract 030](../knowledge/contracts/030-auth-and-session-systems.md#flow-session-limits-and-ending-sessions).

1. Apply `0004` first. If you copied a second factor from your own session columns, wait
   one raise lifetime (12 hours by default) after that release.
2. Implement `AccountProduct`: the roles of an account, and a `SignInPolicy` for each. Give
   accounts with no role a named base role.
3. Run `check_policies` in your tests, and on the role lists in your real data.
4. Build `Accounts` once. Pass your current `SessionServiceConfig` to
   `AccountSettings::with_session`.
5. End every sign-in path in `start_session`, and every raise in `raise_session`,
   [in this order](../knowledge/contracts/030-auth-and-session-systems.md#rust). State
   only the proofs you checked.
6. Move refresh, sign-out and access-token checks to `Accounts`. It is also an
   `AuthProvider`.
7. Call `require_second_factor` on every route in an area that needs a second factor.
8. Call `roles_changed` when roles change, and `security_changed` for the
   [other changes](../knowledge/contracts/030-auth-and-session-systems.md#when-a-proof-stops-counting).
   Close your own codes and proofs in the same place.
9. Schedule `SettleSessionsJob` beside `PurgeSessionsJob`.

Two policy points to check. A passkey is a second factor under `Always` and `ForAreas`,
not under `WhenEnrolled`. Use `WhenEnrolled` or `ForAreas` throughout your app, never
both: someone with a role of each kind would sign in without their authenticator.
`check_policies` reports an app that mixes them.

Way back: the previous build. Sessions made by either build work in the other, but the
previous build knows nothing of raises, idle time or the session limit.

## Unreleased: emailed codes and action proofs

Additive. The older email-code service stays. `Accounts` sends, checks and uses up
emailed codes, and gives one-use proofs for sensitive actions, by the rules in
[contract 030](../knowledge/contracts/030-auth-and-session-systems.md#flow-one-time-codes).

First, teach your web apps to keep the `attempt_id` a reset request returns and to send it
back with the code. Release that before the server change. Then:

1. If you send service mail through `underlay-delivery`, turn on its `accounts` feature and
   use `CodeMailer`, with the service purpose for codes and notices and a function that
   writes the message for a code. Your `check` must answer with `message.address` when
   it is set, or codes for a new address are refused. Otherwise implement `AccountMailer`
   with the sender you have. Never store, queue or log a code. For notices, see
   [account notices](#unreleased-account-notices-are-saved). In `send_code`, return `MailError::Unknown` when the provider may have
   taken it, such as after a timeout, and `NotSent` only when it did not.
2. Add `.with_mailer(mailer, secret)` where you build `Accounts`. The secret is 32 random
   bytes or more, the same in every process. Set limits with
   `AccountSettings::with_codes`, and list in `reset_lifts` any suspension reason a reset
   may lift.
3. Give every public call the caller's real IP. Without one, everybody shares one limit.
4. Move each purpose in one release, both earning and spending:

   | You have | Call |
   | --- | --- |
   | A code after a password | `request_code` with `Purpose::Login`, `check_code`, then `claim_code` between `begin` and `start_session` |
   | A sensitive action | `request_code` and `prove_by_code`, `prove_by_authenticator`, or `give_proof` for a password or passkey you checked. Then `claim_proof` in the action's transaction |
   | A password reset | `reset_start`, `reset_verify`, then `claim_reset_proof` in the transaction that stores the password |
   | A reset sent by support, or an invitation | `send_reset_code`. Put the message's `attempt_id` in the link |
   | An address for optional mail | `contact_confirm_start`, `contact_confirm_check`, then `claim_contact` in the transaction that records consent. Text that is not one address is `auth.bad_request` |

5. Claim a proof before the change and before `security_changed`, which closes every open
   proof. Roll back if a claim is refused. In a transaction that also claims a challenge
   of your own, call `lock_accounts` first.
6. For your own `product.*` actions, look at the method `claim_proof` returns and refuse
   any you do not accept. Call `require_second_factor` too if the action belongs to an area.
7. Accept only purposes from a fixed list in your routes, never one the page sends as it
   likes.
8. Schedule `PurgeEmailCodesJob`, `PurgeRateLimitCountersJob` and `PurgeActionProofsJob`
   from `underlay_jobs::postgres::tasks::accounts`.
9. At shutdown, once requests have stopped, wait for `finish_sending` with a time limit. With
   `CodeMailer`, signal the shutdown in `SendSettings` only after that, because no new call
   starts once it is given.

`security_changed` with `SessionEffect::Lower` now also makes those sessions no longer a
fresh sign-in. `check_policies` now refuses an app that mixes `WhenEnrolled` and
`ForAreas`.

Way back: the previous build. There is no migration, and sessions work in both. Codes and
action proofs from one build are unknown to the other, so someone may have to ask for
another code.

## Unreleased: email entry

Additive, with no migration. `Accounts` signs people in with an emailed code, creates
accounts for new addresses, and records when an address was proved, by the rules in
[contract 030](../knowledge/contracts/030-auth-and-session-systems.md#flow-email-entry-with-or-without-an-account).

First, teach your web apps to keep the `attempt_id` that email entry returns, and to send
finish again with both codes after `auth.2fa_required`. Release that before the server
change.

**Count these people first.** An account with a password, passkey or Google link and an
empty `email_verified_at` loses those the first time its address is proved, and its
sessions end. They set them up again once. An account with a second factor keeps
everything, and needs that factor to come in by email. If its only one is a passkey, it
signs in with that instead.

Then, in one release:

1. Move the work of creating an account into `AccountProduct`. `may_create` decides and
   writes nothing. `created` fills your columns, gives the account its role and uses up
   an invitation. Both can run again if a request is tried twice.
2. If anyone has an authenticator, add `.with_authenticator(totp, cipher)` where you
   build `Accounts`, with the `TotpService` and `SecretCipher` you use now. Secrets
   stored in plain text have to be [encrypted](#unreleased-authenticator) first.
3. Replace your email entry with `email_entry_start` and `email_entry_finish`. Show what
   `first_proof` says was removed.
4. Call `address_proved` in your own reset and Google code:

   | You have | Call |
   | --- | --- |
   | A reset | After `claim_reset_proof`, before the new password is stored. `AddressProof::Reset` |
   | Google, joining an account by its address | After you lock the account, before the link is stored. `GoogleJoin` |
   | Google, already linked | Before `start_session`. `GoogleLinked` |

   Call it every time, not only when `email_verified_at` is empty. Call it for Google only
   when Google
   [speaks for the address](../knowledge/contracts/030-auth-and-session-systems.md#flow-google).
   Pass the `security_version` it returns to `start_session`. Remove your own kinds of
   credential when it returns a `first_proof`, and tell the person what went and what
   stayed. After a reset, a passkey that stayed under `ForAreas` or `Always` still signs in
   by itself, so say how to have it removed.
5. Set `email_verified_at` nowhere else, except when you create an account from a proved
   address in the same transaction. Clear it whenever you change an address.
6. In your code that adds a method, call `may_add_method` first in the transaction that
   stores it. Checking the session or the address earlier is not enough: whoever was
   there before the owner could still add a way in. If you ask for a recent sign-in or a
   second factor, check that after the call, in the same transaction. A reset and a Google
   join follow point 4 instead, and store the method in that transaction. Any other flow
   without a session calls `lock_accounts`, then refuses an address that is not verified,
   and a `security_version` that is missing or not the one stored when the flow began.
   Offer `verify_email_start` and `verify_email_finish` to
   someone signed in.
7. Write the notice `NoticeContent::AddressVerified`, which names every method on the
   account. Treat it as a warning that helps, never as the thing that makes the proof safe:
   the first proof has already removed the older methods and ended the sessions.
8. Close every other way to register. Where staff create accounts, store the address with
   `fold_address`, and check it with `address_is_free`. Never call that for a public
   request, because it says who has an account.

Ten authenticator and recovery codes an hour are allowed for each account
(`authenticator_guesses_per_hour`). Your own sign-in keeps its own count until you move
[password sign-in](#unreleased-password-sign-in).

Way back: the previous build. Accounts, sessions and verified addresses work in both. A code
sent by one build is unknown to the other. Methods that a first proof removed do not come
back.

## Unreleased: password sign-in

Additive, with one migration. `Accounts` signs people in with a password and a second step,
locks out guessing, raises alerts, and enforces the
[set-up window](../knowledge/contracts/030-auth-and-session-systems.md#flow-first-enrolment-from-an-emailed-code)
for a first second factor. Ship it alone.

First, teach your web apps the new replies, and release that before the server change:

| Reply | Page |
| --- | --- |
| `NeedsSecondFactor` | Ask for a code and send it with `login_state_id`. If `EmailCode` is the only choice, one has been sent. Beside `Authenticator`, offer it as a button. Use the new `login_state_id` that button returns |
| `NeedsFactorSetup` | Set up an authenticator or passkey with `setup_state_id`. There is no session yet |
| `auth.mfa_enrolment_closed` | Say that support has to open set-up |

Then apply `underlay-auth` migration
[`0005`](../../rust/crates/underlay-auth/migrations/0005_password_cost_index.sql), after
`0004`. It adds one index to `auth.credential`, which cannot be written to while it is
built, and is safe to run twice. `check_schema` now asks for it. Make sure the build you
would roll back to accepts a migration it does not know.

Then, in one release:

1. Pass your own limits in `AccountSettings::with_passwords`. Sign-in needs `with_mailer`,
   and `with_authenticator` if anyone has one on.
2. Replace your password sign-in with `password_sign_in`, `second_factor` and
   `second_factor_by_email`. They count, lock out, record each try in `auth.login_attempt`
   and send the codes, so remove your own. Pass the caller's real IP and user agent: a
   second step works only from the ones that gave the password. Every wrong password now
   takes as long as your strongest stored hash needs, so check that none costs far more
   than the rest. In your own code that sets passwords, hash with `Argon2Hasher::default()`.
3. Move authenticators to the [flows below](#unreleased-authenticator). In your code that
   adds a passkey, open the transaction with `begin` and call `add_factor_in_session` in
   place of `may_add_method`. After `NeedsFactorSetup`, call `add_factor_at_sign_in`. Check
   the passkey, store it, and end with `second_factor_added`. That raises or starts the
   session, so remove your own call for that, and your own message to the person.
4. When you create an account that needs a second factor, grant a role that does, or reset
   someone's second factor after checking who they are, call `open_factor_setup` in the
   same transaction. Email the person. If it stays closed, show what it returns to whoever
   is granting the role. Nothing else opens the window, so without this call they cannot
   get in.
5. In `changed`, tell whoever granted the role when a `MethodAdded` arrives.
6. Write the notice `NoticeContent::MethodAdded`.
7. Use `security_alert` for audit rows and to tell staff. Move any alerting you have from
   the plural tables, and stop running both.
8. Have your own reset and support unlock clear `failed_login_count` and `lockout_until`.

**People you already have.** `open_factor_setup_for_existing` opens the window for each
active account whose policy says `Always`, or `ForAreas` with `WhileOpen`, that has no
second factor and whose window was never opened. It returns those it opened. Until they add
one, their mailbox is enough to do it.

1. Email those people first, and tell them how long they have.
2. Run it once just before this release goes live, from a one-off task built with it. The
   old build does not look at the window.
3. Run it again just after the old build has stopped, for accounts it made in between.
   Repeating it extends nothing.
4. When the window closes, give support the list of who is left. Support checks who they
   are, then calls `open_factor_setup`.

`require_second_factor` now says `auth.mfa_enrolment_closed` instead of
`auth.mfa_enrolment_required` when the window has to be opened first. That code,
`auth.email_not_verified` and `auth.recent_sign_in_required` now have status 403, as the
contract says.

Way back: the previous build, with `0005` left in place. Passwords, lockout and sessions
work in both, and the old build ignores the window, so it locks nobody out. Someone halfway through a second step
starts again. Going forward again, run `open_factor_setup_for_existing` once more.

## Unreleased: authenticator

Additive, with no migration, but a mailer that matches every message kind has two more to
handle. `Accounts` sets up and turns off authenticators, gives recovery codes, encrypts
stored secrets, and raises a session by code, by the rules in
[contract 030](../knowledge/contracts/030-auth-and-session-systems.md#flow-two-factor).

First, teach your web apps to ask for a proof before turning an authenticator off, and
before setting one up when the sign-in is more than 15 minutes old.

Then, in one release:

1. Build `Accounts` with `with_authenticator`, and stop start-up if the key is not set.
   If anyone has an authenticator, pass the settings and key it was set up with. If your
   secrets are encrypted in another way, turn them into Base32 text in the same release,
   and let the next point encrypt them.
2. At start-up, before you serve anyone, call `encrypt_authenticator_secrets` and stop if
   it fails. It encrypts secrets stored as Base32, with or without `plain:` in front, and
   checks that the key opens the rest. It also moves authenticators that were never
   finished to `auth.removed_credential`. Run it again after an interruption. Print its error with `{:?}`: that names
   the row, never the secret. Backups made before this still hold the plain text.
3. Replace your own code:

   | You have | Call |
   | --- | --- |
   | Set-up when signed in | `start_authenticator`, `finish_authenticator` |
   | Set-up after `NeedsFactorSetup` | `start_authenticator_at_sign_in`, `finish_authenticator_at_sign_in` |
   | Turning it off | `prove_by_authenticator` for `AuthenticatorRemove`, then `remove_authenticator` |
   | Opening an area with a code | `raise_by_authenticator`, or `raise_by_email_start` and `raise_by_email_finish` where the policy accepts email |
   | Confirming an action with a code | `prove_by_authenticator` in place of `give_proof` |

   Finish returns ten recovery codes and new tokens. Show the codes once and store the
   tokens. Never log or cache the replies of start and finish.
4. Remove your own count of guesses, and your own messages about these changes. There is no
   call for new recovery codes: the person turns the authenticator off and on again.
5. Write the notices `NoticeContent::MethodRemoved` and `RecoveryCodeUsed`.
6. Handle `auth.last_mfa_factor`: the person adds a passkey first, or asks support.

For a support reset of someone's second factor, see
[account security](#unreleased-account-security).

## Unreleased: passkeys

Additive. Removing a passkey needs auth migration `0006`, because it moves the passkey to
`auth.removed_credential`. `Accounts` adds, renames and removes passkeys, signs people in
with them, and uses them to confirm an action or raise a session, by the rules in
[contract 030](../knowledge/contracts/030-auth-and-session-systems.md#flow-passkeys). The
`accounts` feature now includes `webauthn-danger-state`.

First, teach your web apps to ask for a proof for `passkey_remove`, which names the passkey,
and for `passkey_add` when the sign-in is more than 15 minutes old.

Then, in one release:

1. Build `Accounts` with `with_passkeys`, and the same RP ID as before: another one makes
   every passkey useless. List every site that shares it with
   `with_additional_rp_origins`. `with_mailer` is needed too. Its secret also makes the
   decoys, so keep it the same in every process and over time.
2. Pass the request's `Origin` header in `Caller::origin`, unchanged. Without it every start
   is `auth.forbidden`.
3. Check what you store. `secret_encrypted` holds a `StoredPasskey` as JSON, and `metadata`
   the `CredentialMetadata::Passkey` that goes with it. Convert anything else in the same
   release. The user handle must be the account's ID, as `start_passkey_registration` sets
   it.
4. Replace your own code, and delete its challenges with it:

   | You have | Call |
   | --- | --- |
   | Sign-in, with an address or the browser's picker | `passkey_start`, `passkey_finish` |
   | Adding when signed in | `add_passkey_start`, `add_passkey_finish` |
   | Adding after `NeedsFactorSetup` | `add_passkey_at_sign_in_start`, `add_passkey_at_sign_in_finish` |
   | Confirming an action | `prove_by_passkey_start`, `prove_by_passkey_finish` in place of `give_proof` |
   | Opening an area | `raise_by_passkey_start`, `raise_by_passkey_finish` |
   | Renaming, removing | `rename_passkey`, `remove_passkey` |

   Send `options` to the browser with the challenge ID, and the ID back with its answer. Any
   answer uses the challenge up, so start again after a refusal. Finishing an add gives new
   tokens unless it returns `FactorAdded::Kept`.
5. Remove your own messages about added and removed passkeys.
6. To accept only passkeys that work without an address, set
   `with_discoverable_passkeys_required(true)`. Those already added keep working.

Sign-ins started from one IP are limited to `guesses_per_ip` an hour, in a count of their
own. A page that offers autofill starts one each time it opens, so raise it where many
people share an IP.

The `webauthn` module now returns `auth.passkey_counter_regression` when a counter goes
back. Before, its finish calls returned `auth.passkey_authentication_failed`. Handle both if
you still call it yourself.

## Unreleased: account security

Additive, with no migration, but a mailer that matches every message kind has four more to
handle. It needs auth migration `0006`, because replaced methods move to
`auth.removed_credential`. `Accounts` sets, changes and resets passwords, changes addresses,
and has the functions support needs, by the rules in
[contract 030](../knowledge/contracts/030-auth-and-session-systems.md#flow-passwords). The
`accounts` feature now includes `password`.

First, teach your web apps to:

- ask for a proof for `email_change` before every change of address, send the challenge ID
  back with the code, and use the same session for both
- ask for a proof for `password_set` when the sign-in is more than 15 minutes old
- send people to sign in after they change or reset a password, because every session ends

Then, in one release:

1. Replace your own code:

   | You have | Call |
   | --- | --- |
   | First password | `set_password` |
   | Change of password | `change_password`, with the current password or a proof |
   | Storing a password after a reset code | `reset_finish` in place of `claim_reset_proof` and `address_proved` |
   | Confirming an action with a password | `prove_by_password` in place of `give_proof` |
   | Change of address | `change_email_start`, `change_email_finish` in place of `request_new_address_code` |

2. For a change of address, answer a request without `If-Match` with your usual 428. When
   the header is your `ETag` for the row you read, pass that row's `updated_at`. Every
   write of yours to `auth.users` that your `ETag` covers must move `updated_at`.
   Underlay's own writes do, with one exception: counting wrong passwords, and clearing
   that count at sign-in. If they moved it, anyone guessing at a password could keep making
   the owner's change fail. So leave `failed_login_count` and `lockout_until` out of your
   `ETag`.
3. Carry over your own rules for new passwords in `PasswordSettings`: `min_length` and
   `min_strength`. For the breached-password check, turn on `password-hibp` and call
   `with_breached_passwords`. If that service is down, nobody can set a password.
4. Replace support actions. Call each in your admin transaction, after `lock_accounts` and
   your own check of who may do it, and write your reason and audit row there:

   | Support does | Call |
   | --- | --- |
   | Unlock | `unlock` |
   | Reset two-factor | `reset_two_factor`, then `open_factor_setup` if they must add one again |
   | Change the address | `change_email` |
   | End sessions | `end_sessions` |
   | Send a reset code | `send_reset_code`, after the commit |

   `changed` is not called for these: audit what they return. `reset_two_factor` and
   `change_email` save a notice in your transaction, so call them last and see to one
   person in each. If the person has lost their second factor as well as their
   mailbox, call `reset_two_factor` and then `change_email`, so that both notices go to the
   address they had.
5. Write the notices `NoticeContent::PasswordChanged`, `AddressChanged`, `AddressTaken` and
   `SecondFactorReset`. `AddressTaken` goes to someone who did not ask for anything: say that
   they already have an account and need do nothing. The person who asked is not told.
6. Remove your own messages about these changes, and your own count of password guesses in
   a session.

Creating and suspending accounts stay your own code. Call `security_changed` when you
suspend or reactivate one.

## Unreleased: account notices are saved

Breaking for an app that already uses `AccountMailer` or `CodeMailer` from an unreleased
build. A notice, such as "your password was changed", is now saved in the transaction of the
change it reports and sent after the commit, so a crash or a provider outage no longer loses
it. If it cannot be saved, the change does not happen. Codes work as before, in memory only.
See [contract 030](../knowledge/contracts/030-auth-and-session-systems.md#the-seam).

With `CodeMailer`:

1. `CodeMailer::new` now returns a `Result`, and its function takes an `AccountCode` only.
   Move the wording of notices to your `DeliveryProduct`.
2. In `has_template`, return true when `SavedNotice::read(template)` is `Some`. In `render`,
   match on its `content` without a catch-all arm, so that a new kind stops your code
   compiling. Say when it happened, from `at`: the email can arrive up to three days later.

   ```rust
   if let Some(notice) = SavedNotice::read(template) {
       return account_notice(notice.at, &notice.content);
   }
   ```

3. `check` must answer with `message.address` when it is set, or an address change does not
   reach the old address.
4. A worker must run with `register_jobs` and `sweep_task`. Notices now depend on it.
   Deploy a build that can render them to every worker first, or together with this one. An
   older worker leaves them for a newer one.
5. In `changed` of your `DeliveryProduct`, do not update rows that your `AccountProduct`
   locks. The two could then wait for each other.

With your own `AccountMailer`:

1. Replace `send` with `send_code` and `save_notice`.
2. In `save_notice`, add a row to a table of your own with the connection you are given, and
   return an error if that fails. Do not commit, and do not send or call anything else
   there: the change can still roll back. Store `content` as JSON and keep `address` as it is.
   `account` says whose it is, for your export and deletion.
   For `AddressTaken`, wait for no lock on that account or its rows. The person who asked is
   waiting for the reply, and a delay would tell them that the address has an account.
3. Send those rows from a job of your own, each once, and give up after a few days.

For everyone:

1. Delete your calls to `send_notice`. `reset_two_factor` and `change_email` no longer return
   a `notice`: they save it in your transaction. Call them last, for one person in each
   transaction, at read committed. Reset two-factor before you change the address.
2. `change_email_start` no longer returns `delivery` or refuses with `NotSent`, because either
   would show that the address is free. Tell the person to ask again if no code comes.
3. Remove any other sending of these notices after your own commit, or people get two.
4. An address that mail cannot go to, such as `ann@localhost`, is now refused with
   `auth.bad_request`. With `CodeMailer`, an account that already has one can change nothing
   that sends a notice, and support cannot move it either. Look for them with the check that
   `CodeMailer` makes, over every account, from a small program or test of your own:

   ```rust
   let mut accounts =
       sqlx::query_as::<_, (Uuid, String)>("SELECT id, email FROM auth.users").fetch(&pool);
   while let Some((id, email)) = accounts.try_next().await? {
       let address = EmailAddress::new(email).and_then(|address| address.with_ascii_domain());
       if address.is_err() {
           println!("{id}");
       }
   }
   ```

   Do not use a pattern in SQL instead. It misses domains that cannot exist, such as one
   with a part longer than 63 characters before `.com`. Run it before you deploy, and once more
   when no older build is running, because that one still accepts such an address.

   Correct each one yourself, once you know who it belongs to. In one transaction, set the
   right `email` in lower case, set `email_verified_at` to `NULL`, and call `security_changed` with
   `SessionEffect::EndAll`. No notice is sent, because there is nowhere to send it.

Way back: the previous build. Notices still waiting then are not sent, and expire.

## Unreleased: Google

Additive, with no migration, apart from one new field on `GoogleUserInfo`. It needs auth
migration `0006`, because a removed link moves to `auth.removed_credential`. `Accounts`
signs people in with Google, creates and joins accounts, and links, shows and removes a
Google account, by the rules in
[contract 030](../knowledge/contracts/030-auth-and-session-systems.md#flow-google). The
`accounts` feature now includes `oauth`.

First, teach your web apps to:

- ask for the code when the reply is `NeedsEmailCode`, and send it with its `attempt_id`
  from the same browser
- ask for a proof for `google_remove`, and for `google_add` when the sign-in is more than 15
  minutes old
- ask anything a new account needs before they send someone to Google. After any error from
  `google_finish` the person starts with Google again

Then, in one release:

1. Build `Accounts` with `with_google` and `with_mailer`. Keep the client, the redirect URI
   and the `openid` and `email` scopes you have. `with_google` also takes a `SecretCipher`,
   which encrypts the address of a linked Google account. Use the one you pass to
   `with_authenticator`, and stop start-up if its key is not set.
2. Replace your own code, and delete its state storage with it:

   | You have | Call |
   | --- | --- |
   | Sign-in and sign-up | `google_start`, `google_finish`, then `google_confirm` after `NeedsEmailCode` |
   | Linking when signed in | `add_google_start`, `add_google_finish` |
   | Showing the link | `google_status` |
   | Disconnecting | `remove_google` |

3. Send the browser to `authorization_url`, and set `cookie` as an `HttpOnly`, `Secure`,
   `SameSite=Lax` cookie for 30 minutes. A name that starts with `__Host-` keeps other
   subdomains from setting it. If the browser already has one, pass its value to the next
   start. Pass it to finish and to `google_confirm` too. Without it nobody can finish.
   Never log the URL or the callback's query.
4. If sign-in and linking share a redirect URI, remember in the browser which one was
   started. A callback for one is refused by the other, and still works in the right one.
5. Pass Google's `error` parameter on as it is, so that saying no to Google gets
   `auth.oauth_access_denied`.
6. Show what `first_proof` says was removed, as for email entry.
7. Remove your own messages about linked and removed Google accounts. Mailers get
   `MethodAdded` and `MethodRemoved` with `Method::Google`.
8. Retire any route that refreshes a Google token. Underlay stores none. Once nothing uses
   the old ones, clear them:

   ```sql
   UPDATE auth.credential SET secret_encrypted = 'oauth:no-refresh-token'
   WHERE type = 'oauth_google';
   ```
9. If your older build filled `auth.users.provider_verified_email`, clear the plain text once
   that build has stopped. `google_status` gives no address for those people until they next
   sign in with Google, which stores it again, encrypted. Read it only through
   `google_status`.

   ```sql
   UPDATE auth.users SET provider_verified_email = NULL, updated_at = clock_timestamp()
   WHERE provider_verified_email NOT LIKE 'enc:v1:%';
   ```

   Backups made before this still hold the plain text.

Links made before this keep working. They need `metadata.google_user_id`, which `0003`
already checks. An address outside `@gmail.com` that Google returns without a hosted domain
no longer joins or creates an account by itself: the person gets a code first.

Starts from one IP are limited to `guesses_per_ip` an hour, in a count of their own.

`GoogleUserInfo` has a new field, `hd`. Add it wherever you build one, such as in tests. Its
`Debug` no longer prints what it holds.

### Testing sign-in with a scripted Google

The `testing` feature of `underlay-auth`, off by default and in no other feature, adds
`underlay_auth::testing::ScriptedGoogle`. It is for tests only: it holds no real account,
calls nothing at Google, and no production build can point Google sign-in anywhere else.
Turn it on in the app's manifest:

```toml
[dev-dependencies]
underlay-auth = { path = "../underlay", features = ["accounts", "testing"] }
```

Use the service it gives you with `with_google`, and answer a start's `authorization_url`
as a person would:

```rust
use underlay_auth::testing::{gmail, ScriptedGoogle};

let google = ScriptedGoogle::start("https://acme.example/google").await;
let accounts = accounts.with_google(google.service(), cipher);
let start = accounts.google_start(&caller, None).await?;
let back = google.agree(&start.authorization_url, &gmail("robin", "robin@gmail.com"));
let callback = back.callback(Some(start.cookie.expose()));
let result = accounts.google_finish(&caller, &callback, None).await?;
```

`gmail`, `workspace` and `elsewhere` build the three people; `elsewhere` is verified but
not spoken for, so it asks for an emailed code. `deny` returns `access_denied`, and
`fail_tokens` or `fail_profile` make that call fail. This is no substitute for trying
sign-in with real Google accounts before release.

## Unreleased: shared web handlers

Additive, with no migration. The new `accounts-http` feature of `underlay-auth` has Axum
handlers for every account flow, in `underlay_auth::accounts::http`. Mount the ones you want
at the paths you have. The rules are in
[contract 030](../knowledge/contracts/030-auth-and-session-systems.md#web). The browser half is
[below](#unreleased-shared-browser-code).

```rust
let cookies = AuthCookieConfig::default();
let web = AccountsHttp::new(accounts, cookies)?; // stop start-up on an error
let routes = Router::new()
    .route("/v1/auth/csrf", get(http::csrf_token::<Acme>))
    .route("/v1/auth/login", post(http::password_sign_in::<Acme>))
    .route("/v1/auth/login/second", post(http::second_factor::<Acme>))
    .route("/v1/auth/refresh", post(http::refresh::<Acme>))
    .route("/v1/auth/logout", post(http::sign_out::<Acme>))
    .with_state(web);
```

1. Implement `SignedInFields` for your `AccountProduct`. It adds your own fields to every
   signed-in reply. With none, write `type Fields = NoFields;`.
2. Add `Extension(TrustedProxyConfig)` if you are behind a proxy, and serve with
   `ConnectInfo`. All requests whose IP cannot be told share one strict limit, and raise an
   alert.
3. If your pages are on another origin, let CORS allow credentials and the headers
   `x-csrf-token`, `x-auth-token-mode` and `if-match`, and expose `etag` and `retry-after`.
4. Mount `refresh` and `sign_out` under the refresh cookie path, which is
   `/v1/auth` unless you change it. The browser sends the refresh cookie nowhere else.
   Mount the Google handlers, the two that link a Google account too, on the API host.
   When cookies are secure their callback cookie is `__Host-{prefix}google_sign_in`
   with `Secure`, `Path=/` and no `Domain`, so the browser sends it back on any path
   there, and no proxy needs to rewrite cookie paths or domains for it. Over plain
   HTTP it keeps the plain `{prefix}google_sign_in` name on the refresh cookie's
   path instead, so mount the Google handlers under that path then.
5. Teach your web apps to:
   - get a token from `csrf_token` and send it as `x-csrf-token` with a refresh and a
     sign-out
   - read `status` in the replies that can ask for more: `signed_in`, `second_factor`,
     `factor_setup` or `email_code`
   - send the `ETag` of the methods list as `If-Match` with `email_change_start`. If your own
     reply gives the account instead, make its `ETag` with `account_etag`
   - sign in again after a password change, which clears the cookies
6. Clients that are not browsers send `X-Auth-Token-Mode: body` with every request that signs
   in, raises or refreshes, and with a sign-out. They get the refresh token in the body, and
   Google's `cookie` value too. Send it back in the body of the next start, the finish and the
   confirm. They must not send `Origin`, `Sec-Fetch-Site` or the refresh cookie.
7. For a device several people use, add `Extension(DeviceKind::Shared)` to its requests, on
   `csrf_token`, `refresh` and the Google starts too, so their cookies have no `Max-Age`.
   You decide which devices those are.
8. If live clients know other error codes, give the route `Extension(Renames(&[…]))`. A rename
   matches a code, and a reason if you name one, and changes only the code and status sent.
   Reasons are in the log. A body that cannot be read is always `auth.validation_failed`.

Each handler calls one method of `Accounts`. When you mount it, delete your own handler with
its request and reply types, and what the last column names.

| Handler | Method | Delete as well |
| --- | --- | --- |
| `email_entry_start`, `email_entry_finish` | The same names | |
| `password_sign_in` | `password_sign_in` | |
| `second_factor`, `second_factor_by_email` | The same names | |
| `first_authenticator_start`, `first_authenticator_finish` | `start_authenticator_at_sign_in`, `finish_authenticator_at_sign_in` | |
| `first_passkey_start`, `first_passkey_finish` | `add_passkey_at_sign_in_start`, `add_passkey_at_sign_in_finish` | |
| `passkey_start`, `passkey_finish` | The same names | |
| `reset_start`, `reset_verify`, `reset_finish` | The same names | |
| `google_start`, `google_finish`, `google_confirm` | The same names | Code that sets and reads Google's cookie |
| `google_add_start`, `google_add_finish`, `google_remove` | `add_google_start`, `add_google_finish`, `remove_google` | |
| `csrf_token` (GET) | None | Your CSRF token route |
| `refresh` | `refresh` | Code that sets the refresh cookie, and your body mode checks |
| `sign_out`, `sign_out_everywhere` | The same names | Code that clears cookies, and your CSRF check on these routes |
| `sessions` (GET), `end_session` (ID in the path) | The same names | |
| `methods` (GET) | `sign_in_methods`, which is new | Queries on `auth.credential`, and a route for `google_status` |
| `verify_email_start`, `verify_email_finish` | The same names | |
| `request_code` | `request_code` | Your own list of purposes a client may name |
| `prove_by_code`, `prove_by_authenticator`, `prove_by_password` | The same names | |
| `prove_by_passkey_start`, `prove_by_passkey_finish` | The same names | |
| `raise_by_authenticator` | `raise_by_authenticator` | |
| `raise_by_email_start`, `raise_by_email_finish` | The same names | |
| `raise_by_passkey_start`, `raise_by_passkey_finish` | The same names | |
| `authenticator_start`, `authenticator_finish`, `authenticator_remove` | `start_authenticator`, `finish_authenticator`, `remove_authenticator` | |
| `passkey_add_start`, `passkey_add_finish` | `add_passkey_start`, `add_passkey_finish` | |
| `passkey_rename`, `passkey_remove` (ID in the path) | `rename_passkey`, `remove_passkey` | |
| `password_set`, `password_change` | `set_password`, `change_password` | |
| `email_change_start`, `email_change_finish` | `change_email_start`, `change_email_finish` | Your `If-Match` check |

Once every route has moved, delete your map from refusals to replies.

These have no handler:

- **Support functions.** You decide who may call them, so keep your own routes.
- **`contact_confirm`.** Its finish belongs in your own transaction.

For a route of your own, take `Call<Acme>` or `InSession<Acme>` as an argument. They have the
`Caller`, the account and session, and `answer`, `done`, `refuse`, `sign_in`,
`signed_in_reply` and `renewed_reply`, which reply as the shared handlers do.

To publish the types in your own OpenAPI document, and generate TypeScript from it, turn on
the `openapi` feature. Describe each route you mount with `#[utoipa::path]`, because only you
know its path. A reply is wrapped in `data`:

```rust
#[utoipa::path(post, path = "/v1/auth/login", request_body = PasswordSignIn,
    responses((status = 200, body = ApiSingleResponse<SignInReply<AcmeFields>>)))]
```

**If you use `Accounts` directly:** `SignedIn` and `RenewedSession` have a new field, `email`.
Add it wherever you build one, such as in tests.

Way back: the previous build. Its own handlers read the same tables and the same cookies.

## Unreleased: shared browser code

Additive. `client/accounts` calls the [handlers above](#unreleased-shared-web-handlers), and
`runtime/accounts` has the state of each flow for your own pages. The rules are in
[contract 030](../knowledge/contracts/030-auth-and-session-systems.md#web).

**1. Create one client:**

```ts
import { createAccountsClient } from "@inflatable-cookie/underlay/client/accounts";
import { configureSessionCoordinator } from "@inflatable-cookie/underlay/client/session";

export const accounts = createAccountsClient<AcmeFields, AcmeAnswers>({
	baseUrl: API,
	paths: {
		csrfToken: "/v1/auth/csrf",
		refresh: "/v1/auth/refresh",
		signOut: "/v1/auth/logout",
		passwordSignIn: "/v1/auth/login",
		passkeyRemove: "DELETE /v1/auth/passkeys/{id}",
		// …one for each handler you mounted
	},
	lockName: "acme-session",
	onChange: (who) => (currentUser = who?.user ?? null),
});
if (typeof window !== "undefined") {
	configureSessionCoordinator(accounts.session, { origins: [API] });
}
```

- Call `accounts.session.initialize()` when the app mounts. Its answer says whether there was
  a session. Never use the client while rendering on a server, where people would share it.
- `AcmeFields` are your fields in the signed-in reply, and `AcmeAnswers` your sign-up answers.
- Each call has the name of its handler. A path is a POST unless it says otherwise.
- If a route has `Renames`, give the same codes in `renames`, by handler, so that a page sees
  the shared ones: `{ passwordSignIn: { "login.failed": "auth.wrong_credentials" } }`.
- `lockName` must differ between apps on one origin.
- `onChange` hears of a sign-in, refresh, raise and sign-out. After the person changes or verifies their address, call
  `accounts.session.refresh()` to hear of it.

**2. Create a flow in the component that draws it.** Its request and in-memory state are left with the component; a saved emailed-code note stays for `resume()` until `leave()`, completion or a refusal ends the attempt.

```svelte
<script lang="ts">
	import { onMount } from "svelte";
	import { SignIn } from "@inflatable-cookie/underlay/runtime/accounts";
	const signIn = new SignIn(accounts);
	let code = $state("");

	onMount(() => signIn.resume());

	function finish(event: SubmitEvent) {
		event.preventDefault();
		signIn.finishCode(code);
	}
</script>

{#if signIn.state.step === "code"}
	<form onsubmit={finish}>…</form>
	<button disabled={signIn.busy || signIn.resendIn > 0} onclick={() => signIn.resendCode()}>
		Send another code
	</button>
{/if}
{#if signIn.refusal}<p>{wordsFor(signIn.refusal)}</p>{/if}
```

Call `resume()` on mount for `SignIn` and `PasswordReset`. It sends no request: if this
tab saved an emailed code that is still live, it puts the fresh flow back at `code` and
restores the rest of the resend wait; otherwise it does nothing. The note holds only the
method, address if known, attempt ID and send time in `sessionStorage`, one key for each
flow. `leave()`, completion, a refusal that ends the attempt and a password reset moving to
its `password` step after verification consumes the code remove it; a reload or component
teardown keeps it. A reply that succeeds or ends the attempt after the component was
destroyed still removes only the note its run started with, so a newer note saved in the tab
survives. `SignIn` keeps its note at `second_factor`, and a request aborted with an unknown
result keeps its note. A malformed note or one older than the server's 15-minute maximum
code life is dropped, and storage that throws only loses the resume. A Google-sent code
resumes too. Never store a code, password, proof, token or sign-up answers yourself.

`VerifyEmail`, `Raise`, `ChangeEmail` and every `ActionProof` (`AddPasskey`, `RemoveMethod`
and the others) also email a code, and also have `resume()`, with the same rules. Call it once
the session is restored, not on mount alone: the note is tied to the ID of the session that
asked for the code, and `resume()` does nothing, and keeps the note, while
`accounts.session.getSessionId()` is still `null`.

```svelte
<script lang="ts">
	import { onMount } from "svelte";
	import { VerifyEmail } from "@inflatable-cookie/underlay/runtime/accounts";
	const verify = new VerifyEmail(accounts);

	onMount(async () => {
		await accounts.session.initialize();
		verify.resume();
	});
</script>
```

A page that is only shown to a signed-in person can call `resume()` on mount, because it opens
once the session is there. A note for another session is dropped, so a second person who
signs in in the same tab does not land on the first person's step. A refresh and a raise keep
the session ID. A late reply that removes a note does so even after the session was replaced
or ended, because it compares the note its run started with instead of the current session
ID. An `ActionProof` resumes only for the same purpose and target: a flow made for a different
action, or a different passkey, does nothing and leaves the note for the flow it is for.
`ChangeEmail` resumes at `code` with the new address and its `challenge_id`, or at
`prove_code`; the proof itself is never kept, so after `proved` a reload means proving again.
The notes never hold a code, password, proof ID, token, authenticator secret or recovery code.
Destroying the component that made a `SignIn` also clears the code and answers it held for a
second factor, while keeping the note.

| Flow | For |
| --- | --- |
| `SignIn` | Emailed code, password, second factor, passkey, Google and first set-up |
| `PasswordReset` | A new password by emailed code. Give it `attempt_id` from a link that support sent |
| `Raise` | A second factor in the session there is |
| `VerifyEmail` | Proving the account's address |
| `AddPasskey`, `AddAuthenticator`, `LinkGoogle`, `RemoveMethod` | Sign-in methods |
| `SetPassword`, `ChangePassword`, `ChangeEmail` | The password and the address |
| `ActionProof` | A proof for an action of your own, such as `product.export` |
| `Methods`, `Sessions` | The two lists |

**Using `ActionProof` for an action of your own.** Your app sends the `proof_id` in its own call, so Underlay cannot see how that call ends and the flow stays at `proved`. Once the call starts, treat the proof as spent and call `leave()`, whether the call succeeds or fails. `leave()` clears `refusal`, so keep your own error in a variable for the page to show:

```ts
import { ActionProof } from "@inflatable-cookie/underlay/runtime/accounts";

const flow = new ActionProof(accounts, "product.export");
// … after `flow.proveByPassword(password)` has moved it to `proved`:
const at = flow.state;
if (at.step !== "proved") return;

let failure = "";
try {
	await startExport({ proof_id: at.proof_id }); // your app's own call
} catch {
	failure = "The export did not start. Try again.";
} finally {
	flow.leave();
}
```

**3. Draw every step.** `state.step` says where the person is and `state` has what that step
needs:

- `SignIn` can go to `code`, `second_factor`, `factor_setup`, `done` or `linked`. If your
  sign-up needs answers, your own refusal leaves the code usable. Call `finishCode` again with
  the answers.
- Flows for methods, the password and the address have the step `prove` when a proof is
  needed. Call one of the `prove…` methods, then the action again.
- Show recovery codes before the page moves on. They are in `state` once.
- Nobody is signed in after `ChangePassword`. Send them to your sign-in page.
- `refusal.code` is the shared code, your own, or `passkey.cancelled` and the like if the
  browser gave no passkey. `refusal.retryAfter` is the wait in seconds.

**4. On the page Google returns to,** create a `SignIn` and call `returnFromGoogle()` when it
mounts. If a new account needs sign-up answers, pass them to the first `returnFromGoogle(answers)` call; otherwise send the person to Google again, because the first call uses the challenge. It finishes linking too, with the step `linked`. Use one page for both.

**5. Sign out** with `accounts.signOut()`. If it rejects, the server did not end the session.
Say so and offer it again.

Then delete your own copies of these:

- the auth calls with their request and reply types, and the map from error codes
- the access token store, refresh call, cross-tab lock and CSRF token cache
- the steps, busy flags, resend timers and double-press guards of your auth pages
- the passkey start and finish calls
- what you kept in browser storage for Google, for linking or for a half-finished sign-in. Also
  clear the old keys once
- a refresh token kept in the page. Those sessions cannot move to the cookie, so people sign in
  once more

`LoginPage` and `ForgotPasswordFlow` require a shared flow in their `flow` prop; replace
the removed callback props when upgrading. Two changes apply now:

- `UnderlayHttpError` has `retryAfter`, in seconds
- `SessionCoordinator` has a new method, `renew`. Add it to a mock that has the whole type

Way back: the previous build of your web app. The handlers and cookies are the same.

## Upgrading to 0.21.5

Additive. Pin `rust-v0.21.5` and `ts-v0.21.5` together.
`SystemScheduledTaskDetailPage` can now link to jobs outside `/system/jobs`
(`jobHref`) and page through job runs (`jobRunsPageSize`). Before setting
`jobRunsPageSize`, make your `jobRunsLoader` use the `{ page, limit }` it receives
as a fourth argument.

If your app excludes Underlay from Vite's `optimizeDeps`, exclude
`@inflatable-cookie/nightfire` too; see
[Vite setup](./100-frontend-web.md#5-vite-dedupe--underlay-excludes-viteconfigts).

## Upgrading to 0.21.4

Additive. Pin `rust-v0.21.4` and `ts-v0.21.4` together. A refresh refused with
`403 auth.csrf.invalid` no longer signs the user out; the session coordinator
retries it once. If your app caches its CSRF token, clear the cache on this error
as well as on 401, or the retry sends the same token again.
`isCsrfInvalidError` identifies it.

## Upgrading to 0.21.3

Additive. Pin `rust-v0.21.3` and `ts-v0.21.3` together. Underlay now accepts
Poodle `>=0.6.2 <0.9`, so apps may stay on their current version. To take Poodle
0.8, also take Nightfire 0.7.6 or later from npm; the Rust `nightfire` tag stays
at `v0.7.2`. Poodle 0.8 makes an `IconButton` with no `variant` plain instead of
solid, so first set `variant="primary"` on any that should stay solid. It also
flattens buttons, pills, switches, checkboxes, radios, tabs and toggle groups;
see its
[0.8.0 release notes](https://github.com/inflatable-cookie/poodle/blob/main/docs/release-notes/0.8.0.md).

## Upgrading to 0.21.2

Additive. Pin `rust-v0.21.2` and `ts-v0.21.2` together. Underlay's section
titles, table headers and field labels are now in sentence case, such as
"Display name" and "Last updated". Update any app test that matches the old
text. Take Poodle 0.7.1 at the same time so its labels match. The
`tracked-secrets` check now allows a tracked `.env.schema`, so remove any local
patch or skip for it.

## Upgrading to 0.21.1

Additive. Pin `rust-v0.21.1` and `ts-v0.21.1` together. Underlay now accepts
Poodle `>=0.6.2 <0.8`, so apps may stay on Poodle 0.6.x or move to 0.7.x. To
take Poodle 0.7, also take Nightfire 0.7.5 or later from npm; the Rust
`nightfire` tag stays at `v0.7.2`. Poodle 0.7.0 restyles ListCard, NavCard,
SidebarNav, Callout, RemediationBanner, EmptyState, ToastStack and OrderBy and
retires 11 CSS recipe hooks, listed in its
[0.7.0 release notes](https://github.com/inflatable-cookie/poodle/blob/main/docs/release-notes/0.7.0.md).
Underlay sets none of them; search your own styles for them before you move.

## Upgrading to 0.21.0

Pin `rust-v0.21.0` and `ts-v0.21.0` together where both are used. The Rust
train has no API change, and the `nightfire` tag stays at `v0.7.2`. Wire 1.0
and config 3.0 are unchanged. Underlay's TypeScript components no longer define or default
`--underlay-color-*` in `tokens.css`; each component reads a colour as
`var(--underlay-color-NAME, <Poodle colour>)`, so Poodle themes and
nested `[data-theme]` scopes drive the result. Impact class: `breaking`.

Do these in order:

1. Delete any `--underlay-color-*` mapping onto Poodle. Underlay no longer
   defines those names, and Poodle is now the default inside each component.
2. Replace the app's own reads of `--underlay-color-*` with the Poodle colour
   in the table below. Nothing defines those names now, so a read falls to its
   last value, often a fixed grey. This includes the names that used to exist
   in `tokens.css`: if your app still reads `--underlay-color-text`,
   `--underlay-color-text-muted`, `--underlay-color-border` or
   `--underlay-color-primary`, replace it with the Poodle token rather than
   relying on a fallback.
3. Keep an override only for a deliberate difference, using the table's
   current names (`--underlay-color-text`, `--underlay-color-text-muted`,
   `--underlay-color-accent`, `--underlay-color-focus`,
   `--underlay-color-danger`, `--underlay-color-danger-bg`,
   `--underlay-color-danger-border`, `--underlay-color-danger-solid`,
   `--underlay-color-on-danger`, `--underlay-color-success-bg`,
   `--underlay-color-warning-bg`, `--underlay-color-warning-border`,
   `--underlay-color-border`, `--underlay-color-surface-muted`,
   `--underlay-color-field-bg`, `--underlay-color-field-bg-hover`,
   `--underlay-color-hover-bg`, `--underlay-color-accent-tint-bg`). Set the
   override in your app's own CSS, not on `:root` inside Underlay.

Removed or no-longer-defined `--underlay-color-*` names map to Poodle colours
as follows:

| Removed name | Poodle colour |
| --- | --- |
| `--underlay-color-bg-surface` | `--poodle-color-background-surface` |
| `--underlay-color-popover-bg` | `--poodle-color-background-elevated` |
| `--underlay-color-menu-bg` | `--poodle-color-background-elevated` |
| `--underlay-color-dialog-bg` | `--poodle-color-background-elevated` |
| `--underlay-color-overlay-backdrop` | `--poodle-color-background-overlay` |
| `--underlay-color-text` | `--poodle-color-text-primary` |
| `--underlay-color-text-muted` | `--poodle-color-text-secondary` |
| `--underlay-color-text-subtle` | `--poodle-color-text-tertiary` |
| `--underlay-color-border` | `--poodle-color-border-subtle` |
| `--underlay-color-border-subtle` | `--poodle-color-border-subtle` |
| `--underlay-color-border-strong` | `--poodle-color-border-strong` |
| `--underlay-color-primary` | `--poodle-color-accent-text` (links, accent text), `--poodle-color-accent-focusRing` (focus outlines) or `--poodle-color-accent-base` (solid fills) |
| `--underlay-color-primary-strong` | `--poodle-color-accent-hover` |
| `--underlay-color-on-primary` | `--poodle-color-accent-on` |
| `--underlay-color-accent` | `--poodle-color-accent-text` |
| `--underlay-color-success` | `--poodle-color-status-success` |
| `--underlay-color-success-bg` | `--poodle-color-status-successFill` |
| `--underlay-color-warning` | `--poodle-color-status-warning` |
| `--underlay-color-error` | `--poodle-color-status-danger` |
| `--underlay-color-danger` | `--poodle-color-status-danger` |
| `--underlay-color-danger-strong` | `--poodle-color-status-danger` |
| `--underlay-color-danger-bg` | `--poodle-color-status-dangerFill` |
| `--underlay-color-danger-border` | `color-mix(in srgb, var(--poodle-color-status-danger) 35%, transparent)` |
| `--underlay-color-on-danger` | `--poodle-color-status-dangerOn` |
| `--underlay-color-surface-muted` | `--poodle-color-fill-rest` |
| `--underlay-color-surface-secondary` | `--poodle-color-fill-rest` |
| `--underlay-color-on-surface` | `--poodle-color-text-primary` |
| `--underlay-color-field-bg` | `--poodle-color-fill-rest` |
| `--underlay-color-field-bg-hover` | `--poodle-color-fill-hover` |
| `--underlay-color-hover-bg` | `--poodle-color-fill-hover` |
| `--underlay-color-accent-tint-bg` | `--poodle-color-select-accentSubtle` |
| `--underlay-color-accent-tint-border` | `--poodle-color-select-accentBorder` |
| `--underlay-color-button-neutral-bg` | `--poodle-color-fill-rest` |
| `--underlay-color-button-neutral-hover` | `--poodle-color-fill-hover` |
| `--underlay-color-button-secondary` | `--poodle-color-accent-base` |
| `--underlay-color-button-secondary-strong` | `--poodle-color-accent-hover` |
| `--underlay-color-surface-warning` | `--poodle-color-status-warningFill` |
| `--underlay-color-border-warning` | `color-mix(in srgb, var(--poodle-color-status-warning) 40%, transparent)` |

Don't put accent-coloured text on a filled background such as
`--poodle-color-fill-rest`: it misses 4.5:1 in some themes. Use
`--poodle-color-text-primary` there.

Current override names and their Poodle defaults:

| Current name | Poodle default |
| --- | --- |
| `--underlay-color-text` | `--poodle-color-text-primary` |
| `--underlay-color-text-muted` | `--poodle-color-text-secondary` |
| `--underlay-color-accent` | `--poodle-color-accent-text` |
| `--underlay-color-focus` | `--poodle-color-accent-focusRing` |
| `--underlay-color-danger` | `--poodle-color-status-danger` |
| `--underlay-color-danger-bg` | `--poodle-color-status-dangerFill` |
| `--underlay-color-danger-border` | `color-mix(in srgb, var(--poodle-color-status-danger) 35%, transparent)` |
| `--underlay-color-danger-solid` | `--poodle-color-status-dangerSolid` |
| `--underlay-color-on-danger` | `--poodle-color-status-dangerOn` |
| `--underlay-color-success-bg` | `--poodle-color-status-successFill` |
| `--underlay-color-warning-bg` | `--poodle-color-status-warningFill` |
| `--underlay-color-warning-border` | `color-mix(in srgb, var(--poodle-color-status-warning) 40%, transparent)` |
| `--underlay-color-border` | `--poodle-color-border-subtle` |
| `--underlay-color-surface-muted` | `--poodle-color-fill-rest` |
| `--underlay-color-field-bg` | `--poodle-color-fill-rest` |
| `--underlay-color-field-bg-hover` | `--poodle-color-fill-hover` |
| `--underlay-color-hover-bg` | `--poodle-color-fill-hover` |
| `--underlay-color-accent-tint-bg` | `--poodle-color-select-accentSubtle` |

Validation after upgrading:

```sh
effigy health
effigy check
effigy check:types
effigy test:unit
effigy test:components
effigy check:poodle-variables
effigy check:poodle-floor
effigy qa:docs
```

Check a real page in a nested `[data-theme]` scope as well. Roll back by
restoring the previous Underlay tag and your app's old CSS mappings; there is
no compatibility shim for the removed names.

## Upgrading to 0.18.0

Pin `rust-v0.18.0` and `ts-v0.18.0` together where both are used. Wire 1.0
and config 3.0 remain in effect.

- Replace each standalone `@inflatable-cookie/underlay-config` dependency
  with `@inflatable-cookie/underlay` at `ts-v0.18.0`. Import config helpers
  from `@inflatable-cookie/underlay/config` and env-authority APIs from
  `@inflatable-cookie/underlay/tools/env-authority`. The
  `underlay-env-authority` bin comes from the same package.
- In every workspace, migrate the root QA dependency and any public-config
  script, server hook and package reference in the Vite config. Update any
  tooling entries that still name the old package.
- Declare the [Svelte peers](../knowledge/contracts/090-ts-runtime-and-client-orchestration.md#typescript-package-layers)
  each package uses. The audit below covers the named consumers' imports and
  their dependency declarations, including tests.

| Consumer package | Missing Underlay peers |
| --- | --- |
| underlay-reference root | None |
| underlay-reference `apps/acme-admin` | None |
| underlay-reference `apps/acme-front` | None |
| underlay-reference `packages/acme-client` | `svelte` (the reorder-conflict test imports `/runtime/reorder`) |
| underlay-reference `packages/acme-ui` | None |

Refresh the Bun and Cargo locks. Run the consumer's normal validation
including the config build or env-authority check where used. For a mixed
workspace, run `bun run underlay-workspace-shape . --check-contracts`.
Roll back to `rust-v0.16.0`, `ts-v0.17.1`, and `config-v0.16.0` where
the standalone config package was used.

## Upgrading to 0.14

The Rust crate consolidation is a breaking change. Run the codemod from the
consumer workspace root. To migrate before installing the new TypeScript
package, run the script with Bun from a checkout of `ts-v0.14.0` where
`bun install --frozen-lockfile` has already run.

```sh
bun /path/to/underlay/ts/bin/underlay-migrate-0.14.ts --dry-run .
bun /path/to/underlay/ts/bin/underlay-migrate-0.14.ts .
```

With the TypeScript package installed, use `bun run underlay-migrate-0.14 .`.
Use `--check` to detect remaining edits without writing files. For this historical migration, the original
pins are `tag = "rust-v0.14.0"` in Cargo, `#ts-v0.14.0` for
`@inflatable-cookie/underlay` and `#config-v0.14.0` for
`@inflatable-cookie/underlay-config`. Override them with `--rust-tag`,
`--ts-tag` and `--config-tag`. You can test a pre-release checkout with
`--rust-rev`, `--ts-path` and `--config-path` in a scratch copy.

Review the diff and resolve any paths or Cargo declarations the tool reports
using the [Rust migration tables](../knowledge/contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-core).
Expand globs in split crates such as `underlay-observability` into named imports
to select the intended destinations. Review forwarded Cargo features, optional
or renamed dependencies, and source overrides if the tool flags them. Review
Bun patches against the new packages and remove patches for fixes included
upstream.

If you use Nightfire or WebAuthn types directly across Underlay's Rust API,
align those direct dependencies with the versions Underlay uses. At the 0.14
cutover, use Nightfire's HTTPS Git source at `v0.7.0` and
`webauthn-rs-proto` 0.6.2. Keep existing SQL migration versions and checksums.

Resolve the Cargo lockfile, running `oxide update` if old locked versions
conflict with the new dependency graph. Run `bun install` to refresh the Bun
lockfile. From the consumer root, run:

```sh
bun run underlay-workspace-shape . --check-contracts
```

Run the consumer's Rust check and test selectors. Exercise login and refresh,
any enabled second factors, and Postgres-backed auth state or rate limits if
used. Verify enqueue and outbox processing, plus upload, download and rendition
generation where the app uses them. To roll back, restore the previous pins,
imports and lockfiles together.

## Version Expectations

| Area | Current expectation | Notes |
|---|---|---|
| Package manager | Bun | Use `bun` through the root workspace, not `pnpm`/`npm` |
| SvelteKit admin deployment | SPA with adapter-static fallback | See `docs/guides/110-admin.md` |
| Underlay client auth flow | `configureAuth()` with a token getter; `onRefresh` is optional | Omit `onRefresh` when requests use a bound `client/session` client |
| Admin navigation pattern | Navigation context helpers | Use `gotoWithContext` + `consumeNavigationContext` |
| Form pattern | `SpaFormShell` + intent submit | Save/save-close/delete intent model; shell stays in Underlay, but status/framing UI inside it now follows Poodle surfaces |
| CORS layer build | `cors_layer_for_env(cfg, env)` | `cors_layer(cfg)` panics on mirror-origin + credentials (local-dev pattern); default `CorsConfig` now allows no cross-origin. See g08 checkpoint log |
| Client IP resolution | `TrustedProxyConfig` extension + `ConnectInfo` | `RequestContext::ip_address()` returns `None` without them; default trusts no forwarding headers |
| Rate-limit backend | `PostgresBackend` for multi-instance | `InMemoryBackend` is single-instance/non-prod only |
| OAuth secret storage | encrypted (`enc:v1:`) | `plain:` secrets rejected unless `.with_plain_migration(true)` |
| Post-login redirect | `resolveRedirectTo()` | Bare `startsWith("/")` allows `//evil.com` open redirect |
| Underlay change notes | Compatibility note plus linked roadmap/log context | Use this guide as the first stop for downstream upgrades |

## Required Output by Change Type

| Change type | Minimum consumer guidance |
|---|---|
| `additive` | What is new, whether adoption is optional, install/config steps, validation commands |
| `deprecation` | What is being replaced, the replacement path, warning behavior, exact sunset date, validation commands |
| `breaking` | What changed, why, exact before/after usage, ordered migration steps, rollback notes, validation commands |

## Where to Put the Note

- Guides or roadmap closeout: use the full feature template.
- Delivery logs: use the compact release-log block and link the fuller note when needed.
- Cross-cutting recurring policy: update this guide as well.

## Upgrade Checklist

1. Runtime/tooling
- Confirm the root Bun workspace and single-lockfile integrity.
- Confirm SvelteKit adapter/static settings for admin SPA.

2. Underlay package updates
- Update the released Underlay tag in the consuming workspace manifests.
- Run `bun install` once from the workspace root, then commit the root
  `bun.lock` and verify there are no child lockfiles.
- If Bun cannot find a published tag, follow
  [Fresh tags missing from Bun's cache](#fresh-tags-missing-from-buns-cache).
- Use `effigy workspace:js:prepare` for the frozen-install check.
- Verify no import drift for moved/renamed exports.

3. Pattern compatibility
- Validate list, form, and navigation helpers still match docs.
- Re-check recipes in `docs/patterns/000-index.md` for changed APIs.

4. Regression checks
- Run backend + frontend checks and smoke routes.
- Validate auth refresh and protected page load behavior.

5. Change-specific review
- Read the compatibility note for the subsystem you are upgrading.
- Follow any migration, SQL, or peer-dependency steps in the linked roadmap/log batch.
- Re-run the validation commands listed in the change note after upgrading.

## Common Breakage Signals

- Protected pages fail after token expiry -> auth runtime setup missing.
- Back/cancel navigation goes to wrong page -> navigation context not preserved.
- List pages lose filter/pagination behavior -> controller usage drift.
- Upload pipeline fails after initiate -> upload plan/header mismatch.

### Fresh Tags Missing From Bun's Cache

Bun can report `no commit matching vX.Y.Z found (but repository exists)`
when its cached Git checkout has not fetched a newly published tag. This
does not establish that the release is missing or defective.

First check the exact tag against the upstream repository. Replace `vX.Y.Z`
with the released tag already selected in the consumer manifests:

```bash
underlay_tag=vX.Y.Z
git ls-remote --exit-code git@github.com:inflatable-cookie/underlay.git \
  "refs/tags/${underlay_tag}" "refs/tags/${underlay_tag}^{}"
```

If that check fails or returns no tag, stop and resolve the missing release
or repository-access problem. An annotated tag's `^{}` row identifies its
commit; a lightweight tag's row identifies the commit directly.

If the exact tag exists, retry the upgrade install from the consumer workspace
root with a fresh private cache:

```bash
underlay_cache="$(mktemp -d "${TMPDIR:-/tmp}/underlay-bun-cache.XXXXXX")"
bun install --cache-dir "$underlay_cache"
```

Keep the selected tag unchanged. Check that the root `bun.lock` resolves it
to the upstream commit, review the normal upgrade diff, then run the
consumer's required validation. Commit the root lockfile with the manifest
updates. The temporary cache is local material, not a consumer dependency.

Do not delete the shared Bun cache, remove the lockfile, retag the release,
or substitute a branch or local checkout to work around this error. If the
isolated install still fails, retain that failure for diagnosis rather than
assuming the cache was the cause.

## Current Feature Notes

### Shared Client Session Coordinator (`2026-12-20`)

- Impact class: `additive` for `underlay-reference`. Existing
  `client/http` exports and app auth managers keep working; no app change is
  required until adoption.
- Affected consumers: `underlay-reference` (`packages/acme-client` client
  layer) and any app with its own client auth manager.
- New surface: `@inflatable-cookie/underlay/client/session` exports
  `createSessionCoordinator()`, `configureSessionCoordinator()`, and
  `getSessionCoordinator()`. It owns access-token expiry, one refresh per page,
  configurable Web Locks turn-taking across tabs (with a bounded wait, default
  10 seconds, before refreshing without the lock), one retry on
  `auth.token_invalid`, and success/replaced/temporary/revoked/stale outcomes.
  `configureSessionCoordinator(session, { origins })` requires a non-empty list
  of valid `http:`/`https:` API origins and automatically binds only clients on
  those parsed origins; explicit `session` still works for any `baseUrl`.
  `SessionTokens` accepts an optional stable `sessionId` so a refresh returning
  a different session id bumps the generation, rejects waiting requests
  (including parallel callers and proactive token provider callers), keeps the
  new session's tokens (clearing an omitted body-mode refresh token), resolves
  `replaced`, and calls `onSessionReplaced`. Only 400, 401, and 403 from the
  refresh endpoint are revoked; all other failures (including statusless
  transport/abort errors, network, 5xx, and 429) keep the session, with 429
  exposed through `rateLimited`. A delayed 401 from a logged-out or replaced
  session is rejected, and aborting a request stops it waiting for its token
  without cancelling the shared refresh.
- Required actions: optional migration. Bind one coordinator per browser page
  beneath `onMount` or a `typeof window` guard with explicit API origins
  (`configureSessionCoordinator(session, { origins: [apiBaseUrl] })`); map
  `sessionId: response.session_id` in `extractTokens` and wire
  `onSessionReplaced` to reload or reset user state; give public/auth clients
  `session: false` so a refresh cannot call itself; keep login, registration,
  2FA, route, and user types in app callbacks; create a coordinator per server
  request and never bind it during SSR. See the
  [session coordinator guide](./065-session-management.md#shared-browser-session-coordinator-client-session)
  for both app migration notes.
- For `useAuthenticatedData()` with those bound clients, configure only the
  token getter:

  ```ts
  configureAuth({ getToken: () => session.getAccessToken() });
  ```

  Commands that pass their own `Authorization` header skip the coordinator;
  keep an `onRefresh` handler for those commands, or remove the header so the
  client can attach the coordinator token and refresh the request.
- Validation: run the consumer's normal TypeScript check, tests, and Effigy
  validation, plus an auth smoke covering login, refresh, 401 retry, logout,
  and a second browser tab. In Underlay run `effigy validate` and
  `effigy qa:docs`.
- Changed guidance:
  [session management guide](./065-session-management.md),
  [TypeScript client guide](./080-typescript-client.md),
  [auth contract](../knowledge/contracts/030-auth-and-session-systems.md),
  [HTTP contract](../knowledge/contracts/020-http-transport-and-server-boundary.md),
  [TS runtime contract](../knowledge/contracts/090-ts-runtime-and-client-orchestration.md),
  and [TypeScript changelog](../../ts/CHANGELOG.md).

### Migration And Testing Task Cutover (`2026-08-26`)

- Impact class: `breaking` for consumers using package `db:*` selectors,
  rootless local state flows, or fail-open local dev overlays; proof hardening is
  otherwise compatible
- Affected consumers: the known consumers
- Required actions:
  1. Plan local state from the product root with `effigy state plan`.
  2. Apply it with `effigy state apply local --yes` only after identifying the
     disposable local database boundary.
  3. Route schema work through the owning API package's `migration:*` tasks.
  4. Keep durable structural migrations separate from dev-only overlays.
  5. Make reset and local overlay paths fail closed.
  6. Keep `health` cheap; place selected risk-bearing suites in `validate` or
     `qa` without forcing speculative suites into minimum-posture packages.
- Cutover:
  - package and root `db:migrate`, `db:reset`, and `db:drop` aliases are retired
    from `2026-08-26`
  - no compatibility window remains for fail-open local overlays
  - whole-app fixed-schema suites remain app-owned; `TestDb` stays the shared
    single-schema seam
- Validation:
  - `effigy tasks`
  - `effigy state plan`
  - `effigy test --plan`
  - repo-owned `effigy health`, `effigy validate`, and `effigy qa` gates
  - run destructive reset/replay proof only against a positively identified
    disposable local target
- Current consumer proof:
  - Underlay Reference `854e5ad2f9d4a7c62277447b6686bacb166516e7`
- Changed guidance:
  - [migration workflow contract](../knowledge/contracts/021-database-migration-and-schema-workflow.md)
  - [testing posture contract](../knowledge/contracts/022-testing-posture-and-shared-harnesses.md)
  - [migration state and Effigy](../usage/migration/000-state-layout-and-effigy.md)
  - fleet closeout

### Single-Repository Consumer Workspace (`2026-08-26`)

- Impact class: `breaking` for consumers using separate package repositories,
  top-level package folders, child Bun locks, or internal `file:` dependencies
- Affected consumers: every Underlay product workspace
- Required actions:
  1. Keep one Git root for the product.
  2. Move runtime applications under `apps/*`, reusable JavaScript packages
     under `packages/*`, and documentation authority to root `docs/`.
  3. Add the exact root manifest fields defined by contract `024`: `private`, a
     pinned Bun `packageManager`, and explicit JavaScript `workspaces` paths.
  4. Keep one root `bun.lock`; remove child locks and per-package installs.
  5. Replace internal `file:` edges with `workspace:*`.
  6. Consume released Underlay and Poodle versions. Keep sibling source
     checkouts outside the product workspace and use them only for QA/tooling.
  7. Update Effigy catalogs, bundle directories, aliases, generated-config
     roots, docs, and instruction paths in the same migration.
- Cutover:
  - polyrepo and flat top-level package layouts are unsupported from
    `2026-08-26`
  - all known consumer roots conform; no compatibility window remains
- Validation:
  - run the repo-owned workspace-shape selector
  - after a fast-forward, inspect any `retired-top-level-package` findings;
    remove only disposable leftover trees the checker proves safe, otherwise
    relocate or keep after explicit review
  - run one frozen root install
  - run `effigy health`, planned targeted tests/checks, and `git diff --check`
- Current consumer proof:
  - Underlay Reference is the bootstrap fixture
- Changed guidance:
  - [contract 024](../knowledge/contracts/024-new-app-bootstrap-and-bring-up.md)
  - [project structure](./020-project-structure.md)
  - [Underlay integration](./030-underlay-integration.md)
  - fleet closeout

### TS Runtime And Workflow Boundary Hardening (`2026-06-06`)

- Impact class: `breaking` for unknown consumers using retired
  compatibility-only suggestion helper import paths; no remaining source
  migration for the known consumers
- Affected consumers:
  - apps importing lower selection or reorder helpers from
    `@inflatable-cookie/underlay/patterns`
  - apps importing suggestion request helpers from
    `@inflatable-cookie/underlay/runtime/data`
  - apps carrying stale `@inflatable-cookie/underlay/components` Vite optimize
    dependency excludes
- What changed:
  - retained TS runtime, client, pattern, template, testing, tools, and utility
    paths are classified by ownership
  - lower selection and reorder helpers are no longer exported from the root
    `patterns` surface; use `runtime/data`
  - suggestion request URL and query helpers are preferred through
    `client/suggestions`
  - auth-aware fetch mechanics were consolidated internally
  - `runtime/data` and `runtime/relations` remain retained public paths
  - focused `runtime/collections`, `runtime/reorder`, and `runtime/selection`
    subpaths were added for new lower collection workflow imports
  - focused `runtime/media/types`, `runtime/media/upload`, and
    `runtime/media/detail` subpaths were added for new media workflow imports
  - focused `client/envelopes`, `client/restore`, and `client/auth-types`
    subpaths were added for new client DTO imports
  - TS public-surface and guardrail support tests were added
- Required actions:
  1. Import runtime helpers from focused `runtime/*` subpaths.
  2. Import suggestion request helpers from
     `@inflatable-cookie/underlay/client/suggestions`.
  3. Keep selection history and lower collection workflow helpers on
     `@inflatable-cookie/underlay/runtime/data`, or use focused
     `runtime/collections`, `runtime/reorder`, and `runtime/selection` subpaths
     for new code.
  4. Keep media helpers on `@inflatable-cookie/underlay/runtime/media`, or use focused
     `runtime/media/types`, `runtime/media/upload`, and
     `runtime/media/detail` subpaths for new code.
  5. Keep client DTOs on `@inflatable-cookie/underlay/client/types`, or use focused
     `client/envelopes`, `client/restore`, and `client/auth-types` subpaths for
     new code.
  6. Keep `@inflatable-cookie/underlay/patterns` for retained shared auth flows,
     `SpaFormShell`, `SpaFormResult`, and contextual actions.
  7. Remove `@inflatable-cookie/underlay/components` from live Vite optimize
     dependency config if present.
  8. Do not import app UI primitives from Underlay; use Poodle or app-local UI.
- Cutover:
  - canonical contract date: `2026-06-06`
  - the known consumer roots are already updated or confirmed compatible
  - compatibility-only suggestion helper re-exports from `runtime/data` and
    `patterns/selection-history` were retired by `g07.013`
  - `runtime/data` remains valid as the aggregate compatibility path; the
    focused subpaths added in `g07.015` are additive
  - `runtime/media` remains valid as the aggregate compatibility path; the
    focused nested media subpaths added in `g07.018` are additive
  - `client/types` remains valid as the aggregate compatibility path; the
    focused client DTO subpaths added in `g07.020` are additive
- Validation:
  - in `underlay`: `effigy qa:docs`
  - in `underlay`: `effigy qa:northstar`
  - in `underlay`: `effigy validate`
  - in consumers: run the repo-owned Svelte or TypeScript checks for edited
    packages
  - scan for stale config:
    `@inflatable-cookie/underlay/components`
- Current consumer proof:
  - `underlay-reference`: no source migration needed
  - `g07.016`: all known consumers moved live `runtime/data` source imports
    to `runtime/collections`, `runtime/reorder`, or `runtime/selection`
  - `g07.018`: nested media subpaths were added; the aggregate
    `runtime/media` path remains valid
  - `g07.019`: all known consumers moved live aggregate `runtime/media`
    imports to `runtime/media/types`, `runtime/media/upload`, or
    `runtime/media/detail`
  - `g07.020`: no consumer migration required; the focused client DTO subpaths
    are additive and the aggregate `client/types` path remains valid
  - `g07.021`: all known consumers moved live aggregate `client/types` imports
    to `client/envelopes` or `client/restore`
- Changed guidance:
  - g07.012 closeout artifact
  - g07.013 suggestion helper compatibility export retirement
  - g07.015 runtime data subpath split
  - g07.016 runtime data focused consumer migration
  - g07.018 runtime media subpath split
  - g07.019 runtime media focused consumer migration
  - g07.020 client types subpath split
  - g07.021 client types focused consumer migration
  - [090 TS runtime and client orchestration](../knowledge/contracts/090-ts-runtime-and-client-orchestration.md)
  - [100 shared patterns and workflow shells](../knowledge/contracts/100-shared-patterns-and-workflow-shells.md)
  - [120 tooling, testing, and contract artifacts](../knowledge/contracts/120-tooling-testing-and-contract-artifacts.md)

### Rust Hardening API Tightening (`2026-06-06`)

- Impact class: `breaking` for unknown consumers using retired convenience APIs;
  already rolled out for the known consumers
- Affected consumers:
  - apps configuring auth cookies with unchecked
    `AuthCookieConfig` string setters
  - apps directly reading `AuthCookieConfig` fields
  - apps constructing media Postgres config with
    `PostgresMediaConfig::with_schema`
- What changed:
  - `AuthCookieConfig` fields are no longer public
  - `AuthCookieConfig::with_domain`,
    `AuthCookieConfig::with_cookie_prefix`, and
    `AuthCookieConfig::with_refresh_token_path` are retired
  - `PostgresMediaConfig::with_schema` is retired
  - `underlay-config` rejects path-like environment and local overlay names
  - audited runtime helper mutex poison paths recover instead of panicking
- Required actions:
  1. Replace `config.domain`, `config.secure`,
     `config.refresh_token_max_age`, `config.same_site`,
     `config.cookie_prefix`, and `config.refresh_token_path` reads with
     `domain()`, `secure()`, `refresh_token_max_age()`, `same_site()`,
     `cookie_prefix()`, and `refresh_token_path()`.
  2. Replace `with_domain(value)` with `try_with_domain(value)?` or
     `with_cookie_domain(CookieDomain::parse(value)?)`.
  3. Replace `with_cookie_prefix(value)` with
     `try_with_cookie_prefix(value)?`.
  4. Replace `with_refresh_token_path(value)` with
     `try_with_refresh_token_path(value)?` or
     `with_refresh_cookie_path(CookiePath::parse(value)?)`.
  5. Replace `PostgresMediaConfig::with_schema(value)` with
     `PostgresMediaConfig::try_with_schema(value)?`.
  6. Ensure `UNDERLAY_ENV` and local overlay names are plain overlay names such
     as `dev`, `uat`, `production`, or `local`; path separators, dot
     components, control characters, and surrounding whitespace are rejected.
- Cutover:
  - canonical contract date: `2026-06-06`
  - no compatibility window remains for the known consumers because
    all known consumers validate against the current surface
- Validation:
  - in `underlay`: `cargo test -p underlay-http`
  - in `underlay`: `cargo test -p underlay-media-postgres`
  - in `underlay`: `effigy rust:check`
  - in consumers: run the repo-owned root `effigy health`
  - scan for retired symbols:
    `with_domain(`, `with_cookie_prefix(`, `with_refresh_token_path(`, and
    `PostgresMediaConfig::with_schema`
- Current consumer proof:
  - `underlay-reference`: `effigy health` passed
- Changed guidance:
  - g06.178 consumer sweep
  - [122 Rust public API inventory](../knowledge/contracts/122-rust-public-api-inventory.md)

### Rust Adapter Crate Extraction (`2026-06-05`)

For current job paths and features, use the
[Underlay Jobs migration table](../knowledge/contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-jobs).

- Impact class: `breaking`
- Affected consumers:
  - apps importing concrete Postgres job symbols from `underlay_jobs`
  - apps using `underlay-jobs` feature flags `postgres`, `scheduler`,
    `outbox`, or `full`
  - apps importing concrete media Postgres symbols from the former media crate
  - apps importing auth-state Postgres symbols from `underlay_auth`
- What changed:
  - `underlay-jobs` is now the core job contract crate
  - `underlay-jobs-postgres` owns SQLx job repositories, Pg notifier,
    scheduled task runtime, outbox processing, maintenance tasks, SQL
    constants, and `PostgresJobRunnerExt`
  - `underlay-media-postgres` owns concrete media Postgres repositories
  - `underlay-auth-state-postgres` (renamed from `underlay-auth-postgres` in g08.018) owns short-lived auth-state Postgres storage
- Required actions:
  1. keep contract crates such as `underlay-jobs`, `underlay-media`, and
     `underlay-auth` for shared traits and domain types
  2. add adapter crates where concrete storage is required
  3. move `JobRepository`, `tasks`, and `outbox` imports to the Postgres adapter
  4. import the adapter's `PostgresJobRunnerExt` wherever
     `JobRunner::run_with_notifier` is called
  5. remove the old adapter feature flags
- Cutover:
  - canonical contract date: `2026-06-05`
  - no compatibility window remains for the known consumers; all have moved
- Validation:
  - in `underlay`: `effigy rust:check`
  - in `underlay`: `effigy qa:docs`
  - in consumers: run targeted checks for the jobs wrapper and API crates
- Current consumer proof:
  - `underlay-reference/apps/acme-api`: `cargo check -p acme-jobs -p acme-api`
- Changed guidance:
  - [055 Background Jobs](055-background-jobs.md)
  - g06.025 rollout proof
  - [122 Rust public API inventory](../knowledge/contracts/122-rust-public-api-inventory.md)

### Rust Platform Contract Transition (`2026-06-05`)

- Impact class: `breaking` for unknown direct `SessionStore` implementers;
  otherwise additive/internal for the named consumer family
- Affected consumers:
  - apps or external crates implementing
    `SessionStore` from the former JWT crate directly
  - apps adopting the new typed safety helpers in `underlay-db`,
    `underlay-blob`, `underlay-http`, `underlay-media`, or
    `underlay-devtools`
- What changed:
  - `SessionStore::rotate_session_if_current` now requires atomic
    compare-and-swap refresh rotation using the expected refresh
    fingerprint/id/version
  - DB identifier/schema helpers, blob object keys, cookie/CSRF builders,
    migration-bundle references, and media repository/table helpers now have
    narrower typed construction paths
  - WebAuthn, S3 blob, media PostgreSQL, Nightfire media usage, devtools CLI,
    and migration pipeline code were split into internal modules with public
    crate-root exports preserved
- Required actions:
  1. If the app does not implement `SessionStore` directly, no code change is
     required.
  2. If the app implements `SessionStore`, update
     `rotate_session_if_current` to compare the current retained refresh state
     against the expected fingerprint/id/version before writing the rotated
     state.
  3. Keep using existing public root exports such as
     `WebAuthnService`, `S3Adapter`, and `S3Config` through their documented
     module entry points.
  4. Prefer the new typed helpers for new code instead of constructing raw SQL
     identifiers, blob keys, cookies, or migration bundle refs by string.
- Cutover:
  - canonical contract date: `2026-06-05`
  - no compatibility window is required for the known consumers
    because none owns a direct `SessionStore` implementation
- Validation:
  - in `underlay`: `effigy rust:check`
  - in `underlay`: `cargo clippy --workspace --all-features -- -D warnings`
  - in direct consumer APIs: run the repo-owned `cargo check -p <api-crate>`
  - for direct `SessionStore` implementations: add or keep a stale refresh
    rejection test around `rotate_session_if_current`
- Current consumer proof:
  - `underlay-reference/apps/acme-api`: `cargo check -p acme-api` passed
- Caveat:
  - remaining Effigy scanner findings are not release-blocking for this
    transition: god-file scan is at `critical=0`, `high=17`, `warning=44`
  - supply-chain policy hardening and the yanked `wasm-bindgen 0.2.111`
    lockfile warning are tracked as follow-up hardening, not consumer migration
    work
- Changed guidance:
  - g06.014 validation closeout
  - g06.015 release-note handoff
  - [122 Rust public API inventory](../knowledge/contracts/122-rust-public-api-inventory.md)

### Root Package Teaching Retirement (`2026-04-08`)

- Impact class: `breaking`
- Affected consumers: any app, shared package, or guide snippet importing from
  the flat `@inflatable-cookie/underlay` root path
- What changed:
  - the root package export `@inflatable-cookie/underlay` is an empty
    compatibility-only stub
  - consumers must now import from explicit package surfaces only
- Required actions:
  1. replace root-barrel imports with the real package surface
  2. keep the package dependency itself unchanged
  3. do not recreate app-local alias barrels that flatten these subpaths again
- Common replacements:
  - `@inflatable-cookie/underlay/client/*`
  - `@inflatable-cookie/underlay/runtime/*`
  - `@inflatable-cookie/underlay/patterns`
  - `@inflatable-cookie/underlay/nightfire/*`
  - `@inflatable-cookie/underlay/utils/*`
- Validation:
  - in `underlay`: `effigy check:exports && effigy qa:docs && effigy qa:northstar`
  - in consuming apps/packages: run the repo-owned Svelte check or TS check and
    scan for `@inflatable-cookie/underlay` source imports
- Caveat:
  - the dependency entry must use the released Underlay Git tag; local
    `file:` replacements are not a supported application shape. This break is
    about source import paths as well as the workspace dependency boundary.

### Poodle Public Prop Normalization (`2026-03-25`)

### Utils Root Barrel Removal (`2026-04-08`)

- Impact class: `breaking`
- Affected consumers: any app, shared package, or guide snippet importing from
  `@inflatable-cookie/underlay/utils`
- What changed:
  - the root `utils` barrel is retired
  - consumers must now import from focused utility subpaths
- Required actions:
  1. replace WebAuthn imports with `@inflatable-cookie/underlay/utils/webauthn`
  2. replace slug imports with `@inflatable-cookie/underlay/utils/slug`
  3. replace formatting imports with `@inflatable-cookie/underlay/utils/i18n`
  4. replace sequence imports with `@inflatable-cookie/underlay/utils/sequence`
  5. replace sanitization imports with `@inflatable-cookie/underlay/utils/html`
- Validation:
  - in `underlay`: `effigy check:exports && effigy qa:docs && effigy qa:northstar`
  - in consuming apps/packages: run the repo-owned Svelte check or TS check and
    scan for `@inflatable-cookie/underlay/utils` source imports

### Nightfire Root Barrel Import Guidance (`2026-04-08`)

- Impact class: `deprecation`
- Affected consumers: any app, shared package, or guide snippet importing from
  `@inflatable-cookie/underlay/nightfire`
- What changed:
  - the root Nightfire barrel is retained for compatibility
  - new code and docs should import from explicit Nightfire feature subpaths
- Required actions:
  1. move editor imports to `@inflatable-cookie/underlay/nightfire/editor`
  2. move renderer imports to `@inflatable-cookie/underlay/nightfire/renderer`
  3. move block registration helpers to `@inflatable-cookie/underlay/nightfire/block-registration`
  4. move low-level registry imports to `editor-registry`, `render-registry`, or `validator-registry`
  5. move strategy imports to `@inflatable-cookie/underlay/nightfire/strategies`
  6. move utility imports to `@inflatable-cookie/underlay/nightfire/utils` or `validation`
- Validation:
  - in `underlay`: `effigy check:exports && effigy qa:docs && effigy qa:northstar`
  - in consuming apps/packages: run the repo-owned Svelte check or TS check and
    scan for `@inflatable-cookie/underlay/nightfire` source imports

### Runtime Root Barrel Import Guidance (`2026-04-08`)

- Impact class: `deprecation`
- Affected consumers: any app, shared package, or guide snippet importing from
  `@inflatable-cookie/underlay/runtime`
- What changed:
  - the root `runtime` barrel is retained for compatibility with a tiny
    pagination type/helper surface
  - new code and docs should import from explicit runtime feature subpaths
- Required actions:
  1. move auth/data-loading helpers to `@inflatable-cookie/underlay/runtime/auth`
  2. move toasts and clipboard helpers to `@inflatable-cookie/underlay/runtime/feedback`
  3. move navigation context helpers to `@inflatable-cookie/underlay/runtime/navigation`
  4. move form helpers to `@inflatable-cookie/underlay/runtime/forms`
  5. move reorder, pagination, and selection helpers to `@inflatable-cookie/underlay/runtime/data`
  6. move relation search helpers to `@inflatable-cookie/underlay/runtime/relations`
  7. move browser/timezone helpers to `@inflatable-cookie/underlay/runtime/browser`
  8. move media/blob helpers to `@inflatable-cookie/underlay/runtime/media`, or to
     `@inflatable-cookie/underlay/runtime/media/types`,
     `@inflatable-cookie/underlay/runtime/media/upload`, and
     `@inflatable-cookie/underlay/runtime/media/detail` for focused imports
- Validation:
  - in `underlay`: `effigy check:exports && effigy qa:docs && effigy qa:northstar`
  - in consuming apps/packages: run the repo-owned Svelte check or TS check and
    scan for `@inflatable-cookie/underlay/runtime` source imports

### Client Root Barrel Import Guidance (`2026-04-08`)

- Impact class: `deprecation`
- Affected consumers: any app, shared package, or guide snippet importing from
  `@inflatable-cookie/underlay/client`
- What changed:
  - the root `client` barrel is retained for compatibility and broad client
    convenience imports
  - new code and docs should import from explicit client feature subpaths
- Required actions:
  1. move navigation helpers to `@inflatable-cookie/underlay/client/navigation`
  2. move query helpers to `@inflatable-cookie/underlay/client/query`
  3. move HTTP client primitives to `@inflatable-cookie/underlay/client/http`
  4. move HTTP errors to `@inflatable-cookie/underlay/client/errors`
  5. move SvelteKit auth/cookie helpers to `@inflatable-cookie/underlay/client/sveltekit`
  6. move route guards to `@inflatable-cookie/underlay/client/route-protection`
  7. move shared response and error-envelope types to
     `@inflatable-cookie/underlay/client/types`, or to
     `@inflatable-cookie/underlay/client/envelopes`,
     `@inflatable-cookie/underlay/client/restore`, and
     `@inflatable-cookie/underlay/client/auth-types` for focused imports
  8. move formatting helpers to `@inflatable-cookie/underlay/client/format`
- Validation:
  - in `underlay`: `effigy check:exports && effigy qa:docs && effigy qa:northstar`
  - in consuming apps/packages: run the repo-owned Svelte check or TS check and
    scan for `@inflatable-cookie/underlay/client` source imports

### Runtime Legacy Compatibility Subpath Removal (`2026-04-08`)

- Impact class: `breaking`
- Affected consumers: any app, shared package, or guide snippet importing from:
  - `@inflatable-cookie/underlay/runtime/useToasts`
  - `@inflatable-cookie/underlay/runtime/authenticated-data`
  - `@inflatable-cookie/underlay/runtime/selection-history`
  - `@inflatable-cookie/underlay/runtime/pagination-types`
  - `@inflatable-cookie/underlay/runtime/media-types`
  - `@inflatable-cookie/underlay/runtime/i18n`
- What changed:
  - these legacy compatibility aliases are retired
  - consumers must now use the real retained runtime feature slices instead
- Required actions:
  1. move `useToasts` imports to `@inflatable-cookie/underlay/runtime/feedback`
  2. move `useAuthenticatedData` imports to `@inflatable-cookie/underlay/runtime/auth`
  3. move selection-history imports to `@inflatable-cookie/underlay/runtime/data`
  4. move pagination type imports to `@inflatable-cookie/underlay/runtime/data`
  5. move media type imports to `@inflatable-cookie/underlay/runtime/media`
  6. move formatting imports to `@inflatable-cookie/underlay/utils/i18n`
  7. move slug helpers to `@inflatable-cookie/underlay/utils/slug`
- Validation:
  - in `underlay`: `effigy check:exports && effigy qa:docs && effigy qa:northstar`
  - in consuming apps/packages: run the repo-owned Svelte check or TS check and
    scan for the retired `@inflatable-cookie/underlay/runtime/*` alias imports

- Impact class: `breaking`
- Affected consumers: any app, shared component, or guide snippet using `@inflatable-cookie/poodle-svelte` or `@inflatable-cookie/poodle-svelte`
- What changed:
  - Poodle public boolean props now use plain state names consistently across primitives and composites
  - examples: `disabled`, `loading`, `readOnly`, `required`, `collapsed`, `visible`, `sticky`, `sortable`, `hideable`, `current`, `expandable`
  - retired forms like `isDisabled`, `isVisible`, `isSticky`, `isSortable`, `isHideable`, and `hasChildren` are removed API, not long-lived compatibility aliases
- Required actions:
  1. update released Poodle package versions in the workspace root manifests
  2. run one root `bun install` and commit the root `bun.lock`
  3. replace retired `is*` / `has*` Poodle prop names with the normalized names at every call site
  4. update option-object shapes as well as direct component props
     - `TabItem.disabled`
     - `MenuItem.disabled` / `MenuItem.checked`
     - `TableColumn.sortable` / `TableColumn.hideable`
     - `BreadcrumbItem.current`
     - `DrillDownItem.expandable`
  4. do not add app-local compatibility shims or restore legacy aliases in Poodle
- Cutover:
  - canonical contract date: `2026-03-25`
  - no compatibility window is planned after this cutover; the normalized names are the active API from `2026-03-25`
- Validation:
  - in `poodle`: `effigy svelte:build`
  - in `underlay`: `effigy health && effigy qa:docs && effigy qa:northstar`
  - in direct consumer apps: run the repo-owned Svelte check or equivalent smoke validation after upgrading
- Changed guidance:
  - Poodle guide surface and retained Underlay boundary docs
  - [075-validation.md](./075-validation.md)
  - [110-admin.md](./110-admin.md)
  - 043-poodle-public-prop-normalization.md

### Passkey Hooks and Manager (`2026-03-11`)

- Impact class: `additive`
- Affected consumers: apps with custom WebAuthn ceremony code or passkey settings UIs
- Required actions:
  - import `usePasskeyRegistration()` / `usePasskeyAuthentication()` from `@inflatable-cookie/underlay/runtime/auth`
  - build passkey settings screens directly in the app over shared auth hooks
    and Poodle primitives; `PasskeyManager` is no longer part of the public
    Underlay component surface
  - keep existing backend start/finish endpoints; this batch does not change backend contracts
- Validation:
  - `effigy validate`
  - consumer auth smoke tests for passkey registration and login
- Caveat:
  - conditional mediation still depends on browser support; do not assume it is universally available
  - existing `LoginPage` and `LoginPasskeyTab` stay on the app-owned `onPasskeyLogin(email?)` contract for now

### Zod Validation Export (`2026-03-11`)

- Impact class: `retired`
- Affected consumers: apps that previously depended on the short-lived shared validation export
- Required actions:
  - add `zod` to the consuming workspace manifest, then run the root
    `effigy workspace:js:prepare` task
  - move any imported schemas into app-local code
  - keep using `useValidatedForm()` from `@inflatable-cookie/underlay/runtime/forms` if the orchestration hook is still useful
- Validation:
  - `effigy validate`
  - consumer form smoke tests for client-side validation plus server-side submit handling
- Caveat:
  - server validation remains authoritative; Underlay no longer ships a canned shared validation schema package

### AI Runtime Resilience Middleware (`2026-03-11`)

- Impact class: `additive`
- Affected consumers: apps with custom LLM retry, circuit-breaker, or provider-fallback orchestration
- Required actions:
  - optionally wrap provider clients with `RetryMiddleware` and `CircuitBreakerMiddleware`
  - optionally replace app-local ordered fallback loops with `RouteChainExecutor`
  - keep provider credential loading, route resolution, and rollout policy in the consuming app
- Validation:
  - `cargo check -p underlay-ai-runtime --all-features`
  - `cargo test -p underlay-ai-runtime --all-features`
  - app smoke tests for retry, fallback, and provider-failure handling
- Caveat:
  - circuit-breaker state is in-memory per process in this batch
  - validation failures stop route fallback instead of silently trying another provider
  - cost tracking and dead-letter ownership remain app-specific
  - AI routing admin pages should now compose directly over `createAiRoutingOpsController` plus Poodle surfaces rather than depending on a shared `AiRoutingAdmin` page shell

### Background Job Reliability and Observability (`2026-03-11`)

- Impact class: `additive`
- Affected consumers: apps using `underlay-jobs-postgres` with PostgreSQL
  persistence
- Required actions:
  - copy and run [the dead-letter migration](../../rust/crates/underlay-jobs/migrations/0004_add_job_dead_letters.sql) in the consuming app before deploying dead-letter inspection or retry flows
  - keep existing retry configs if you want unchanged timing, or opt into spread with `with_retries_and_jitter()` / `with_jittered_exponential_backoff()`
  - optionally attach a shared `JobEventSink` to both `JobRepository` and `JobRunner`
- Validation:
  - `cargo check -p underlay-jobs-postgres`
  - `cargo test -p underlay-jobs-postgres`
  - app smoke tests for retry timing, permanent failure handling, and dead-letter requeue
- Caveat:
  - dead-letter persistence is PostgreSQL-backed in this batch
  - retry jitter is not enabled automatically for existing or new jobs unless consumers opt in
  - event sinks are synchronous callbacks and should stay lightweight

### Declarative Migration Verification Rules (`2026-03-11`)

- Impact class: `additive`
- Affected consumers: apps using the legacy migration framework, now at `underlay_devtools::migration`
- Required actions:
  - optionally add `PipelinePolicy.verification_rules` entries for common checks
  - keep existing `MigrationPlugin::verify_semantics()` implementations; this batch does not remove or replace them
  - update migration examples or config docs if your app exposes verification policy as app-owned configuration
- Validation:
  - `effigy rust:test -- -p underlay-devtools`
  - migration smoke runs that exercise both declarative and custom verification paths
- Caveat:
  - built-in declarative rules in this batch cover row-count, not-null, uniqueness, and referential-integrity checks only
  - CDC integration and broader migration-framework expansion remain out of scope

### Nightfire Slash Command Palette (`2026-03-11`)

- Impact class: `additive`
- Affected consumers: apps using `NightfireEditor` for multi-block structured content editing
- Required actions:
  - pass `slashCommands={{ enabled: true }}` to `NightfireEditor` where you want slash insertion enabled
  - optionally add command metadata overrides for registered block types via `slashCommands.commands`
  - keep any app-local custom keyboard handlers disabled for `/` in the same field unless you intentionally want competing behavior
- Validation:
  - `bun x vitest run ts/tests/nightfire/slash-commands.test.ts ts/tests/nightfire/value-updates.test.ts`
  - `bun x vitest --config vitest.component.config.ts run ts/tests/components/nightfire-slash-command-palette.component.test.ts ts/tests/components/nightfire-editor-slash-commands.component.test.ts`
  - app smoke tests for markdown-block slash insertion and focus return
- Caveat:
  - slash commands are `off` by default in this first Underlay release
  - the shared slash workflow currently targets markdown blocks inside multi-block editors only
  - custom commands in this batch extend metadata for registered block types; arbitrary app-specific actions remain app-owned

### OpenTelemetry Span Integration (`2026-03-11`)

- Impact class: `additive`
- Affected consumers: apps using `RequestContext` and `underlay_http::observability::trace_layer()` in Axum services
- Required actions:
  - enable `opentelemetry` on `underlay-http` for trace-context accessors,
    propagation helpers, and incoming `traceparent` and `tracestate` span fields
  - keep OTLP exporter setup, sampler policy, and backend credentials in the consuming app
- Validation:
  - `cargo check -p underlay-http --all-features`
  - `cargo test -p underlay-http --all-features`
  - app smoke tests that confirm incoming trace headers are preserved on downstream calls
- Caveat:
  - this batch adds trace-context parsing and span-field correlation, not a shared exporter bootstrap
  - runtime behavior does not change unless consumers explicitly enable the new crate features
  - automatic propagation for every HTTP client abstraction remains app-owned in this batch

### Storage Expiration Support (`2026-03-11`)

- Impact class: `additive`
- Affected consumers: apps using `storage.local`, `storage.session`, `createPersistedStore()`, or `createSessionStore()`
- Required actions:
  - optionally pass `ttl` or `expiresAt` in storage options where client state should expire automatically
  - optionally use `isExpired()` when app logic needs an explicit stale-key probe
  - keep existing callers unchanged if no expiration behavior is needed
- Validation:
  - `bun x vitest run ts/tests/patterns/storage.test.ts`
  - `effigy validate`
  - app smoke tests for any draft/cache flows that adopt TTL
- Caveat:
  - expiration is opt-in and does not rewrite existing non-expiring values
  - expired keys are removed lazily on access, while storage-backed stores created in the current session also reset themselves when their local timer elapses
  - values written with expiration use a small Underlay metadata envelope, but legacy raw values remain readable

### Smart Skeletons (`2026-03-11`)

- Impact class: `historical`
- Affected consumers: older apps that previously adopted Underlay `DataSkeleton`
- Required actions:
  - replace Underlay `DataSkeleton` usage with direct Poodle `Skeleton` composition
  - use the built-in Poodle presets (`table-row`, `roadmap`, `list-item`, `detail-section`, `avatar-line`) where they fit
  - keep app-specific loading markup local instead of depending on a shared Underlay preset registry
- Validation:
  - `effigy validate`
  - app smoke checks on key loading states migrated to direct Poodle `Skeleton`
- Caveat:
  - the old `DataSkeleton` preset registry is gone; if a repeated loading layout still matters, keep it app-owned
  - Underlay `Skeleton` has already been internalized; all public loading placeholder composition should use Poodle `Skeleton`

### Form Draft Persistence (`2026-03-11`)

- Impact class: `additive`
- Affected consumers: apps using `createFormState` for forms that currently hand-roll draft persistence with `storage.session` or `storage.local`
- Required actions:
  - optionally add an `autoSave` block to `createFormState()` with a draft key and storage target
  - keep using `use:enhance={form.enhance}` on a real form element if you want automatic restore and debounced draft writes
  - remove app-local draft-clearing code after success only if it is now redundant with the shared default behavior
- Validation:
  - `bun x vitest run ts/tests/patterns/forms.test.ts`
  - `effigy validate`
  - app smoke tests for any draft restore flow that adopts the shared pattern
- Caveat:
  - draft persistence is opt-in and existing `createFormState` usage remains unchanged
  - file inputs are intentionally not persisted in this batch
  - successful submit clears the draft by default unless `clearOnSuccess: false` is set

## Required Post-Upgrade Docs Sync

After upgrades that change conventions, update:
- `docs/guides/README.md` (reading order if needed)
- `docs/patterns/000-index.md` (recipe links/prompts)
- impacted recipe/guides with current API/component names
- this guide when the upgrade introduces a new recurring consumer obligation

`passkey_finish` and `google_finish` have no rate count of their own. Start is limited per IP, each challenge works once, and a request without a live challenge costs one lookup and checks no signature. The app router or proxy handles junk floods.

`contact_confirm` names no account: whoever holds the attempt ID and code can finish it. It is for optional mail. An app using it for an account-owned action must bind the attempt ID to the account and session that started it, verify that binding at finish, and consume it in the same transaction.

The retired `auth.argon2_memory_kb`, `auth.argon2_iterations`, and
`auth.argon2_parallelism` keys are ignored with a deprecation warning by Rust
config loading. Remove them from configuration when convenient. All other
unknown configuration keys remain errors.
