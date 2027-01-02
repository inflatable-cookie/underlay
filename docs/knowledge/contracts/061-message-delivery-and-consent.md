# Contract: Message Delivery and Consent

Status: decided 2026-12-22. Steps 1 to 5 of the [build steps](#build-steps) are built:
service mail, consent, unsubscribing, campaigns, automations and in-app messages.
[Review B](#review-b-done) is done, so step 6 may start.
Owner: repo maintainers
Depends on: `021-database-migration-and-schema-workflow.md`,
`023-release-and-compatibility-rollout.md`,
`030-auth-and-session-systems.md`, `060-jobs-events-and-operator-systems.md`

## Purpose

Send each message once, only to people who may receive it, and record bounces,
complaints, unsubscribes and clicks. Keep a record of consent that can be relied
on later.

Underlay owns this under the
[Who owns what](../architecture/product-guardrails.md#who-owns-what) ruling. It
builds on the job queue and timed shutdown in
[contract 060](060-jobs-events-and-operator-systems.md). There is no second queue.

The [adoption guide](../../guides/190-upgrade-compatibility.md#adopting-message-delivery)
starts with an empty database. A move of a running system needs its own design.

## Words Used Here

| Word | Meaning |
| --- | --- |
| Message | One thing for one person on one channel. A campaign to 5,000 people is 5,000 messages |
| Attempt | One call to the provider for one message |
| Service message | Needed to run the service: codes, receipts, account notices |
| Optional message | Anything a person can turn off: news, offers, nudges |
| Purpose | What a message is for, such as `newsletter`. Optional purposes have a consent rule |
| Contact | Someone known only by an address, with no account |
| Suppression, or stop | A stop on an address |
| Group | Messages that belong together, such as one campaign |
| Unknown | We called the provider and cannot tell whether it took the message |
| Erasure | One request to delete someone's delivery records. It may take several calls |
| Held | Part of an erasure, but not cleared yet, for example because of a legal hold |

## Rules

1. **Check when sending.** Consent, suppression, address, expiry, quiet hours and
   throttle are checked in the transaction that starts an attempt. A check at
   queueing is only a hint for the screen.
2. **Write before calling.** The attempt is committed before the provider is
   called, so a crash can never hide a call.
3. **Never guess.** An unknown attempt is not repeated unless the provider can
   refuse the duplicate. See [Uncertain outcome](#uncertain-outcome).
4. **An event counts once.** A repeated or late provider event changes nothing
   twice and never moves a message backwards.
5. **Service and optional are different types.** A campaign accepts only the
   optional type. An unsubscribe never stops a service message.
6. **No bodies at rest.** Underlay stores the template version and its inputs,
   never the finished message. A message holding a code, or a link that signs
   someone in, stores no inputs either.
7. **Consent is added to, never edited.** A change is a new row.
8. **A GET changes nothing** except a click count.
9. **Held data never sends.** Once an erasure starts, nothing kept about that
   person can cause or allow a message. A stop still stops.
10. **Unknown means stop.** An unregistered purpose, an unreadable check, a key this
    process does not hold or a missing sender setting does not send. A live stop with
    an unknown scope or reason stops every optional message, and codes too if its
    scope is unknown.
11. **One [lock order](#locks),** in every transaction.

## Stored Shapes

These are the hardest to change after launch, so they come first. They live in a
new `delivery` schema, so they can sit beside tables a product already has. Step 1
creates all of them. The [growth rules in contract
030](030-auth-and-session-systems.md#stored-shapes) apply: new columns are nullable or
defaulted, growing lists are text checked in Rust, and products copy numbered
migrations.

In the tables below:

- Times are `TIMESTAMPTZ` and hashes `BYTEA`. "Now" is a default of `now()`,
  which every `created_at` and `recorded_at` has.
- Every table whose rows a receipt can name has `id UUID` as its primary key.
- **Hash pair** means `address_hash` and `address_key_id`. Both are set or both are
  null, by a `CHECK`. An `address` always has its pair. Every `*_key_id` is a foreign
  key to `delivery.hash_key`.
- `erasure_id` is a nullable foreign key to `delivery.erasure`, set when the erasure
  starts, even if the row is held.
- A `person_id` has no foreign key, because the account is the product's.
- Each hash pair, `person_id` and `erasure_id` has an index, unless a listed one starts
  with it. A listed index that skips some rows does not count. A `message_id` that is a
  foreign key has one too, so clean-up can follow it.

The tables, checks and triggers are in
[0001](../../../rust/crates/underlay-delivery/migrations/0001_create_delivery_tables.sql),
[0002](../../../rust/crates/underlay-delivery/migrations/0002_allow_unusable_entries.sql) and
[0003](../../../rust/crates/underlay-delivery/migrations/0003_record_lifted_stops.sql),
[0004](../../../rust/crates/underlay-delivery/migrations/0004_record_click_expiry.sql),
[0005](../../../rust/crates/underlay-delivery/migrations/0005_keep_group_totals.sql) and
[0006](../../../rust/crates/underlay-delivery/migrations/0006_add_message_source.sql).
`check_schema` compares a database with them at start-up and names what is missing. It
allows extras, so an older build runs against a newer schema.

### Keys: `delivery.hash_key`

Three secrets make keyed hashes: `address`, `dedupe` and `event`. They are separate, so
a leak of one says nothing about the others. All three are stored, checked and changed
the same way.

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id` | `TEXT` | No | Primary key. Names the secret in settings, never the secret itself |
| `use` | `TEXT` | No | `CHECK`: `address`, `dedupe`, `event` |
| `method` | `TEXT` | No | `hmac-sha-256` |
| `check_value` | `BYTEA` | No | Keyed hash of a fixed string that includes the ID and use |
| `is_current` | `BOOLEAN` | No | Default false. New hashes use this key. Unique on `use` where true |
| `created_at` | time | No | Now |

- Each secret is at least 32 random bytes. Start-up refuses the same bytes under two IDs.
- **Lookups try every key of that use,** not only the current one.
- **Start-up fails** if settings lack any key in the table, or hold one that does not
  match its `check_value` or `use`. Otherwise an old stop would silently turn off. An
  empty table takes the first key of each use from settings.
- **Every transaction that reads or writes a hash** takes the shared
  [key lock](#locks), then reads this table. A key it does not hold, or an unknown
  `method`, ends the call and raises an alert. Nothing is sent.
- **Changing a key** takes two deploys. First, add the new key to settings everywhere.
  It is not in the table yet, so nothing changes. Then, once no process runs without it,
  `promote_key` adds its row and makes it current under the exclusive key lock. There is
  never a moment with two current keys, so two processes cannot store the same message
  under different keys. A build put back later needs the new key in its settings too.
- **Removing a key** deletes its row, under the exclusive key lock. The foreign keys
  refuse while anything names it. Keep its secret for as long as a backup could name it.
- **Rehashing.** After promotion, run `Delivery::rehash_addresses`. It moves rows
  that still hold an address, one canonical address at a time under its lock. If two
  movable live stops become the same, it keeps the oldest by creation time and ID,
  carries forward the latest `stopped_at`, and marks the others `merged`. If a live
  stop under the current key has no address and occupies that slot, the old stop
  stays under its key. A run reports how many rows still reference each old key,
  including zero. Interrupting the run leaves completed addresses moved.

**What a change of key does not do.** Rows without an address cannot be rehashed. Their
key stays, and someone who has stolen it can test guessed addresses against them for as
long as they are kept. Every hash here is still personal data.

Grows by: a new `method`. Wrapping old hashes under a new key adds a nullable
`wraps_key_id`, and then the stolen key alone tests nothing.

**What is hashed.** For an address: trimmed, `A`–`Z` folded as contract 030 does, then
the domain in its ASCII form, so both spellings of an international domain match. An
address whose domain has no ASCII form is refused. `address` keeps what was given.
`deliver` sends to the ASCII domain too, so the address checked for stops is the one used.

Each hash covers a label, a zero byte, then the value, so two kinds of value under one key
never match. The labels are `address`, and `key-check` for a `check_value`, whose value is
the use, a zero byte and the ID. Changing a label or the address form would turn off every
stored stop.

### Purposes: `delivery.purpose`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `key` | `TEXT` | No | Primary key |
| `kind` | `TEXT` | No | `CHECK`: `service`, `optional` |
| `rule` | `TEXT` | Yes | `needs_consent` or `allowed_until_stopped`. `CHECK`: null exactly when `service` |
| `channels` | `TEXT[]` | No | Channels it covers. `CHECK`: not empty, and no nulls |
| `replaces` | `TEXT` | Yes | Foreign key to `key`, unique. The purpose this one renames |
| `created_at`, `retired_at` | time | No; yes | A retired purpose cannot be queued. [What waits](#check) is not sent if it is optional |

The product's list has a version number, which goes up with every change. The highest
one seen is kept in [`delivery.marker`](#markers-deliverymarker). At start-up:

| The list | Result |
| --- | --- |
| Same version | Must match the table, or start-up fails |
| Newer | Must account for every key in the table: listed, renamed or marked retired. Otherwise start-up fails. The table is then updated |
| Older, such as a build put back | Starts and changes nothing. It sends only purposes it knows, under the stricter of its own rule and the stored one |

- **Loosening is said out loud.** From `optional` to `service`, from `needs_consent` to
  `allowed_until_stopped`, adding a channel, or bringing back a retired key, fails
  start-up unless the entry states exactly what it was before. The same applies between
  a purpose and the one it replaces.
- **A rename is the same purpose.** Stops, answers and links under any key in the chain
  count for all of them, in old and new builds. If the meaning changes, it is a new
  purpose, not a rename. A build that knows only an old name treats the purpose as
  optional once its newest name is.
- A purpose covers every channel it names, so turning it off covers them all. A product
  that wants separate switches registers separate purposes.

### Markers: `delivery.marker`

`name TEXT` (primary key), `value TEXT`, `set_at` time (the database clock when set). All not null. One row each for
the purpose list version, the [restore release](#restoring-a-backup) of each kind, and each
[paused](#send-and-retry) provider and stream.

### Group: `delivery.message_group`

`id UUID` (primary key, chosen by the product), `created_at` time (now), `cancelled_at`
time (null). Whichever of `queue_group` and `cancel_group` comes first creates it. It is
kept as long as message history. Its messages are [its list](#a-groups-list).

### Totals: `delivery.group_total`

What a group's messages were when [clean-up](#clean-up) or an erasure deleted them, so that
`group_counts` gives the same answer before and after. Each batch that deletes messages adds
its own rows, one for each group, `status` and `reason`, and a reader adds them up. Columns:
`group_id UUID` (foreign key to `delivery.message_group`), `status TEXT`, `reason TEXT` (empty
where the message had none), and the `BIGINT` counts `count`, `clicked` and `read`. All not
null. No key, so the same group, status and reason may have several rows. Index:
`(group_id)`. `CHECK`: `clicked` and `read` are each between 0 and `count`.

It holds no person, address, message ID or time, so it leads to nobody and
[the privacy register](063-privacy-requests-retention-and-audit.md) lists it as plain data. It
is kept as long as its group row is. `clicked` and `read` are parts of `count`, not more
messages.

### Message: `delivery.message`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id` | `UUID` | No | Primary key. Also sent to the provider, so its events find their way back |
| `dedupe_hash` | `BYTEA` | Codes | Keyed hash of the product's name for "this message to this person". In a group, Underlay makes the name from the group and the person. The name itself is never stored, because it holds the person's ID |
| `dedupe_key_id` | `TEXT` | Codes | |
| `channel` | `TEXT` | No | `email` or `in_app` |
| `kind` | `TEXT` | No | `CHECK`: `service`, `optional` |
| `purpose` | `TEXT` | No | Foreign key to `delivery.purpose` |
| `template_key`, `template_version` | `TEXT` | Yes | What to render |
| `inputs` | `JSONB` | Yes | |
| `is_code` | `BOOLEAN` | No | Default false. The message exists only in memory |
| `person_id` | `UUID` | Yes | Null for a contact. For a code, see [Code messages](#code-messages) |
| `address`, hash pair | `TEXT` | Yes | Filled only when fixed at queueing. Otherwise looked up when sending |
| `group_id` | `UUID` | Yes | Foreign key. Set only by `queue_group` |
| `source_id` | `TEXT` | Yes | The product's own ID for what it was sent for, such as a campaign or an automation. Set by `from_source`, and never read by Underlay. It must say nothing about a person, because forgetting one keeps it |
| `not_before`, `expires_at` | time | Yes; no | When it may go, and when it is no longer worth sending |
| `status`, `reason`, `status_at` | `TEXT`, `TEXT`, time | No; yes; no | See below. `reason` is a short fixed word |
| `read_at` | time | Yes | In-app only |
| `clicked` | `BOOLEAN` | No | Default false. Set in the transaction that counts the first click on the message, and never unset. It outlives the click record, so a group's `clicked` does not fall when the click expires. Migration 0005 sets it for every grouped message that has a click now |
| `created_at` | time | No | Now |
| `erasure_id`, `forgotten_at` | | Yes | `forgotten_at` is set when the row is cleared. Nothing may put an address back |

Unique: `(dedupe_key_id, dedupe_hash)`. Other indexes: `(not_before)` where `queued`;
`(status_at)` where `sending`; `(group_id, status)`; `(source_id)` where not null.

| `CHECK` | Stops |
| --- | --- |
| `is_code` needs `service`, `email`, no `inputs`, and a status other than `queued` | The queue picking up a code it cannot send |
| The dedupe pair is null exactly when `is_code` | A message that could be sent twice |
| Not forgotten: `person_id` or `address`, unless `skipped` as `address_unusable`. In-app: `person_id` and no `address` | A message for nobody |
| Forgotten: an `erasure_id`, and no `person_id`, `address` or `inputs` | A half-cleared row |

| Status | Meaning |
| --- | --- |
| `listed` | On [a group's list](#a-groups-list), and not queued yet. Nothing sends it |
| `queued` | Waiting, including for a retry or the end of quiet hours |
| `sending` | An attempt is open, or a code message is between tries |
| `sent` | The provider accepted it, or an in-app message is visible |
| `unknown` | We cannot tell. Final unless an event or a lookup settles it |
| `delivered`, `bounced`, `complained` | The provider said so later |
| `failed` | Definitely not accepted, and no tries left |
| `skipped` | A check said no. `reason` says which |
| `cancelled`, `expired` | Stopped, or too late |

Grows by: a new status needs no migration. Text messages would be a new `channel` and a
phone number held in `address`.

### Attempt: `delivery.attempt`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id`, `message_id` | `UUID` | No | `id` is the primary key. `message_id` is a foreign key, `ON DELETE CASCADE` |
| `number` | `INTEGER` | No | Unique with `message_id` |
| `provider`, `stream` | `TEXT` | No | |
| `address`, hash pair | `TEXT` | Yes | Cleared by an erasure |
| `content_hash`, `content_key_id` | `BYTEA`, `TEXT` | Yes | Under the event key. Proves a safe repeat carries the same content. Null for codes |
| `started_at`, `lease_until` | time | No | |
| `finished_at`, `outcome` | time, `TEXT` | Yes | `CHECK`: null together. Then `accepted`, `refused`, `try_later`, `not_ready` or `unknown` |
| `provider_message_id` | `TEXT` | Yes | |
| `reason` | `TEXT` | Yes | A short fixed word, never the provider's raw text |

Unique: `(message_id)` where `outcome` is null, so one attempt is open at a time. Other
indexes: `(provider, provider_message_id)`; `(lease_until)` where `outcome` is null.

Grows by: nullable columns, such as cost or a provider region.

### Provider event: `delivery.provider_event`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id` | `UUID` | No | Primary key |
| `provider`, `kind` | `TEXT` | No | |
| `event_hash`, `content_hash`, `event_key_id` | `BYTEA`, `BYTEA`, `TEXT` | No | Keyed hashes of the provider's event key and of the body. Both can hold an address, so neither is stored as it came |
| `message_id` | `UUID` | Yes | Foreign key, `ON DELETE CASCADE`. Null when nothing matched |
| `provider_message_id` | `TEXT` | Yes | |
| hash pair | | Yes | No `address` column |
| `occurred_at`, `received_at`, `applied_at` | time | Yes; no; yes | |
| `erasure_id` | `UUID` | Yes | |

Unique: `(provider, event_key_id, event_hash)`. Other indexes: `(provider,
provider_message_id)` where `message_id` is null; `(received_at DESC, id DESC)`.

Grows by: a new kind is text. An unknown kind is acknowledged and dropped.

### Suppression: `delivery.suppression`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id` | `UUID` | No | Primary key |
| `address` | `TEXT` | Yes | |
| hash pair | | No | |
| `scope` | `TEXT` | No | `all`, `optional` or `purpose:<key>` |
| `reason` | `TEXT` | No | See below |
| `source` | `TEXT` | No | `event`, `link`, `preferences`, `staff`, `erasure`, `import` or `restore` |
| `person_id` | `UUID` | Yes | `CHECK`: only with an `address` |
| `message_id` | `UUID` | Yes | Foreign key, `ON DELETE SET NULL` |
| `created_at`, `stopped_at` | time | No | First time, and the latest time it was asked for |
| `released_at`, `released_by`, `release_reason` | time, `UUID`, `TEXT` | Yes | `CHECK`: a reason exactly when released. It is a fixed word. Notes go in the product's audit row |
| `erasure_id` | `UUID` | Yes | A row in an erasure still stops messages |

| Reason | Scope | Lifted by |
| --- | --- | --- |
| `hard_bounce` | `all` | Support, with a reason |
| `complaint` | `optional` | Support, with a reason |
| `operator_block` | `all` or `optional` | Support, with a reason |
| `unsubscribed` | `purpose:<key>` | Its owner agreeing to that purpose again. Support, with a reason, if it names nobody and the person has proved the address since. See [Coming back](#coming-back) |
| `unsubscribed` | `optional` | Its owner, by [lifting it](#lifting-a-stop-on-everything). Agreeing to a purpose does not. Support, as above, only if it names nobody |

- **Bounces, complaints and operator blocks are facts about an address.** One live row
  each: unique on `(address_key_id, address_hash, scope, reason)` where live and not
  `unsubscribed`.
- **An `unsubscribed` stop has an owner:** its erasure if it is in one, otherwise its
  person, otherwise nobody, meaning the contact at that address. One live row per
  owner: unique on `(address_key_id, address_hash, scope, coalesce(erasure_id,
  person_id, <zero UUID>))` where live and `unsubscribed`. Two people sharing an inbox
  therefore have a stop each, and lifting or deleting one leaves the other.
- **"Already stopped" means that owner's own stop.** Someone else's stop, a bounce or a
  complaint does not count. Asking again moves `stopped_at` forward.
- Contacts sharing one address cannot be told apart, so they share one stop.
- **A person's own stop follows them.** It holds back their optional mail at any address, not
  only where it was made. Anyone else at that address is stopped by it too, but only there.

Released rows stay as history until an erasure covers them.

Grows by: a new scope or reason is text. Older builds treat it under rule 10.

### Consent: `delivery.consent_wording` and `delivery.consent_record`

`consent_wording` holds each text exactly as shown: `key TEXT`, `version INTEGER`,
`locale TEXT` (primary key together), `text TEXT`, `published_at` time. All not null,
except `published_at`, which is null for a draft. Underlay stores only published wording; drafts stay in the product. Only published wording is shown or agreed to, and a trigger refuses a record that names a draft. Once `published_at` is set, a
trigger refuses any change or delete, so the words cannot change between someone reading
them and agreeing.

| `consent_record` column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id` | `UUID` | No | Primary key |
| `sequence` | `BIGINT` | No | Identity, unique. Order written |
| `person_id` | `UUID` | Yes | Null for a contact |
| `address`, hash pair | `TEXT` | Yes | The address it was about |
| `address_proved_at` | time | Yes | When the person last proved that address |
| `purpose` | `TEXT` | Yes | Foreign key. Null only when they [lifted a stop on everything](#lifting-a-stop-on-everything), which is a yes to no purpose |
| `decision` | `TEXT` | No | `CHECK`: `granted`, `withdrawn` |
| `wording_key`, `wording_version`, `locale` | | Yes | Foreign key to the wording. `CHECK`: all or none |
| `decided_at`, `recorded_at` | time | No | They differ only for an import |
| `place` | `TEXT` | No | Such as `web:sign_up` or `email:one_click` |
| `action` | `TEXT` | No | Such as `ticked`, `switched_on`, `one_click` or `operator` |
| `actor`, `evidence` | `UUID`, `TEXT` | Yes | Who did it, if not the person. `evidence` is a message or import ID, never free text |
| `imported` | `BOOLEAN` | No | Default false. The other columns keep the original evidence |
| `import_key` | `TEXT` | Yes | Unique key for the imported choice |
| `erasure_id`, `forgotten_at`, `keep_until` | | Yes | `forgotten_at` when cleared but kept as evidence, and `keep_until` when it then goes |

Indexes for the current answer, both where `erasure_id` is null: `(person_id, purpose,
decided_at, sequence)`; `(address_key_id, address_hash, purpose, decided_at, sequence)`
where `person_id` is null.

| `CHECK` | Stops |
| --- | --- |
| Not forgotten: `person_id` or `address` | An answer from nobody |
| `granted` has wording, unless imported | Consent to unknown words |
| No `purpose`: `granted`, no `actor`, not imported | A lift by support, or from another system |
| `granted` without a person has `address_proved_at`, unless imported or forgotten | [Consent for someone else's address](#consent-change) |
| A hash pair, unless an imported `granted` | A withdrawal that could not become a stop |
| Forgotten: `erasure_id` and `keep_until`, and no `person_id`, `address`, `actor`, `evidence` or `import_key` | A half-cleared row |

**The current answer** is the row with no `erasure_id` and the latest `decided_at`. At the
same time a withdrawal wins, then the highest `sequence`. For a person, that is among rows naming them. For a contact, rows
naming nobody at that address. So a kept row from a deleted person never answers for
anyone.

A live `decided_at` is the database clock read after taking the lock, and always later
than the row it follows, in case the clock was set back.

A trigger refuses updates and deletes, except by the erasure, rehash and clean-up
functions. Each names itself for one transaction in the setting `delivery.consent_change`
(`erasure`, `rehash` or `clean_up`) and may change only what it exists to change. Once
cleared, a row goes only by clean-up, after `keep_until`. This stops accidents, not
someone who can already run any SQL.

Grows by: nullable columns. Consent given to one employer rather than the whole
app would add `on_behalf_of`.

### Unsubscribe token: `delivery.unsubscribe_token`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id` | `UUID` | No | Primary key |
| `token_hash` | `BYTEA` | No | Unique |
| `message_id` | `UUID` | Yes | Foreign key, `ON DELETE SET NULL`, because a token outlives its message |
| `person_id` | `UUID` | Yes | |
| `address` | `TEXT` | Yes | |
| hash pair | | No | |
| `purpose` | `TEXT` | No | Foreign key |
| `created_at`, `expires_at`, `first_used_at` | time | No; no; yes | |
| `erasure_id` | `UUID` | Yes | |

Only the token's hash is stored, and it is looked up by that, so changing the secret leaves
links already sent working. For a queued message the token comes from the secret and the
message ID, so every try has the same link. `unsubscribe_link` also uses the person, the
purpose and the address. The row names the person and the address of the latest try, so it
still works after they change address. It can stop one purpose and
do nothing else.

Grows by: a wider choice, such as "stop everything", is a new `purpose` value.

### Clicks and throttles

`delivery.click`: `id UUID` (primary key), `message_id UUID` (foreign key, `ON DELETE CASCADE`), `link
TEXT`, `first_at` and `last_at` times, `count INTEGER`. All not null. The nullable
`expires_at` records the latest signed expiry seen for the link. Unique:
`(message_id, link)`. `link` is where the click leads. Clicks are noisy because scanners follow links. They are never
proof of consent, reading or identity. There is no open tracking.

`delivery.throttle_claim`:

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id` | `UUID` | No | Primary key |
| `person_id`, hash pair | | Yes | `CHECK`: one or the other, never both |
| `throttle_key` | `TEXT` | No | |
| `message_id` | `UUID` | Yes | Foreign key, `ON DELETE SET NULL` |
| `state` | `TEXT` | No | `CHECK`: `reserved`, `used`, `released` |
| `reserved_at`, `ends_at` | time | No; yes | Null `ends_at` means once ever |
| `erasure_id` | `UUID` | Yes | |

Indexes: `(person_id, throttle_key)`; `(address_key_id, address_hash, throttle_key)`. A
`released` claim stops nothing. [Quiet hours and throttles](#quiet-hours-and-throttles) has
the rules.

### Erasure: `delivery.erasure`, `erasure_address` and `erasure_kind`

| Table | Columns |
| --- | --- |
| `erasure` | `id UUID` (primary key, a new random ID from the product), `person_id UUID` (null for a contact, unique), `started_at` time, `subject_cleared_at` time (null) |
| `erasure_address` | `erasure_id UUID`, hash pair (not null). Primary key: all three. One row per address given |
| `erasure_kind` | `erasure_id UUID`, `kind TEXT`, `cleared_at` time. All not null. Primary key: the first two |

The existing delivery sweep checks for complete erasures. It clears `person_id`,
deletes the `erasure_address` rows and sets `subject_cleared_at` in one transaction
after every kind was cleared and more than the app's message history period has
passed since the last clearance. It waits while any message still joins to the
erasure, or an event joined to it arrived within the history period. It also
waits for any unmarked contact message that could still join it because the
message was saved before the erasure and is still listed, queued or sending.
The address lookup tries every stored address key, just as the sender does.

A repeated start with that ID then returns the original receipt time and empty
lists without comparing the person or addresses. The erasure ID, kinds and
times stay. Stops and still-valid unsubscribe tokens keep their erasure ID,
so late withdrawals still add only a stop and a returning person's fresh proof
is still compared with the original erasure time. Restoring uses the identities
and addresses in the outside deletion log and repeats the same IDs, including
when the backup predates the receipt. The deletion log has its own
[backup horizon](063-privacy-requests-retention-and-audit.md#restoring-a-backup).

Grows by: a new kind is text.

## Locks

Checks, consent, stops and erasures for one person must take turns, without stopping
each other for good. Take locks in this order, and skip what a call does not need:

1. The product's account row, and anything else
   [contract 030](030-auth-and-session-systems.md) locks after it. Nothing here locks those.
   Then [contract 062's locks](062-payment-event-intake.md#locks), if payments are in the
   same transaction. The account flows save their [notice](#account-notices) last for this
   reason, and it is for one person at one address.
2. The key lock, shared.
3. A group's row.
4. Person locks.
5. Address locks.
6. The list lock.
7. The erasure row.
8. Message rows, by ID.
9. Rows that belong to those.

- Key, person and address locks are transaction-level advisory locks. Several of one sort
  are taken in order of lock number.
- **The key lock** comes before any person lock in every call that takes one, including
  `lock_recipients` and the check, even if the hash is needed only later. Taken later, it
  could wait behind a key change that is itself waiting for someone who needs that person.
- **Its exclusive form** is for changing keys and for a [restore
  release](#restoring-a-backup). `promote_key` takes no other lock in this list. Each waits
  at most half a second for it, then lets go and tries again, so calls behind it are held up
  only briefly and it gives up before Postgres looks for a deadlock.
- **The address lock** comes from the address in the form that is
  [hashed](#keys-deliveryhash_key), with an ASCII domain, but not from the hash. So both
  spellings of a domain share one lock, and it does not change with the key. Every comparison
  of two addresses uses that form too.
- Row locks are `FOR NO KEY UPDATE`, so adding a row that points at a locked one does not
  wait. Clean-up and the sweep skip locked rows. So does a group's job, so a long cancel
  does not leave it holding a person.
- **Look, lock, look again.** A call reads without a lock to learn whose locks it needs.
  After taking them it reads everything it decides on again. If the person or address has
  changed, it starts again.
- **Read committed only.** Any other isolation would read data from before the lock. A
  call that changes something refuses it with `wrong_isolation`.
- **Who takes them.** Everything that queues, checks, records a result or an event, or
  changes consent, stops or an erasure takes the person lock if there is a person, and the
  address lock for each address it uses. That includes the addresses on a person's own
  live stops when they agree or lift a stop, and on their consent records when an erasure starts. Both
  are read once the person lock is held, and cannot change under it.
- **The exception.** A stop added by hash alone has no address to lock, so it takes none.
  It may repeat one stored under another key. Agreeing, releasing and rehashing handle
  every match under every key.
- **Several people or addresses in one transaction.** The product calls `lock_recipients`
  with all of them before the first other call. It takes the key lock and every person and address lock.
- **Groups.** `queue_group` takes no person or address lock, however long its list is, so it
  holds up no code. It locks the group's row, adds the list, and only then takes **the list
  lock**. `start_erasure` takes that lock too, shared, before it looks for rows. So an erasure
  either finds the new rows, or has committed before `queue_group` looks for erasures. The
  lock is held until the product commits, so `queue_group` is the only call here in its
  transaction and comes last in it. An erasure that meets it waits that long. So does the
  hand-over of any other group. Either answers `busy` if that takes over 5 seconds, and
  nothing is saved, so the product runs it again.
- **"Address taken".** This one [notice](#account-notices) takes the list lock in place of the
  person and address locks. Whoever asked is waiting, and must not see that its owner is busy.
  An erasure finds it, or is seen by it, as with a group's list. While an erasure or a group's
  list holds that lock, an address change waits, whether the address is taken or not.
- **Totals.** A call that deletes messages of a group adds rows to `delivery.group_total` in
  the same transaction, and nothing updates or locks a row there. So a clean-up and an
  erasure never wait for each other over the totals, and the order of the kinds an erasure
  clears in one transaction does not matter to them. The insert's foreign key takes a share
  lock on the group's row, which conflicts only with deleting it and with nothing here.
- **Queueing a list** in parts locks only the rows it moves, and skips any that are locked.
  An erasure or a cancel finds an entry whether it is `listed` or `queued`.
- **Product code inside our transaction.** `check` may read but not lock. `changed` may
  add rows, and update only rows the product never locks before calling Underlay.
- **Waiting is limited** to 5 seconds. A queued message then stays queued and is tried
  again soon. A code counts it as `try_later`. If Postgres stops a transaction to break a
  deadlock, Underlay runs its own once more. In a product's transaction the product gets
  the error and runs the whole of it again.

## Deleting a Person

The product decides when to delete, which kinds to hold and how long legal periods
are. Underlay does the work inside the product's transaction and returns proof. The
privacy design relies on this section.

**1. Start.** `start_erasure` takes an erasure ID chosen by the product, the person and
their addresses. In one transaction it:

- marks all of their rows with the erasure ID, so later calls need only that ID
- cancels messages in `listed` or `queued`; a code between tries stops at its next check
- adds an `unsubscribed` stop, by hash and owned by the erasure, for every purpose whose
  current answer is `withdrawn`, unless the person's own stop is already there. It covers
  each address given and the one on the consent row. An address known only from a consent
  row gets the stop and nothing else. A contact's answers outside the time given are not
  looked at, so someone who has agreed there since is stopped too, until support helps or
  they open an account

**2. Clear.** `erase` clears one kind. Kinds can go in any order and in separate
transactions, days or years apart. It refuses with `erasure_not_started` if step 1 has
not happened.

Clearing a kind first asks whether [a legal hold](063-privacy-requests-retention-and-audit.md#asking-before-a-delete)
keeps it, through the `delete_guard` in the settings. `forget_person` is the one-call form,
and is refused whole if a hold keeps any kind. It runs step 1, then `erase` for every kind, in
one transaction. It has no rules of its own. Consent kept as evidence names nobody, so when
its date comes, anyone's hold on consent keeps it until the hold ends.

**Rows that come late.** Code that does not check may still write about the person after the
start. `mark_late` lets those rows join the erasure, by the person alone. `erase` then clears
them, also those of a kind that it cleared before. A stop or token that a late message caused
may name nobody, so it is cleared when that message is. A stop
that support lifted after it was cleared stays lifted. Privacy calls both each time it clears.

An erasure cannot be undone. A product with a cooling-off period waits before starting
one. Someone who comes back is a new person or contact, with new consent.

### Whose rows

A row belongs to the erasure if it names the person. A row that names nobody belongs
only if its address or hash matches one given, under any kept key, **and** it was
created within the time given for that address. An address given with no time matches
no such rows: it only gets the stops above, and [what still waits](#while-a-kind-is-held) for
that address is not sent. An address can have earlier and later
owners, so [contract
063](063-privacy-requests-retention-and-audit.md#rows-that-name-nobody) says who may
give a time. The time runs from its start until just before its end, and is compared with
`created_at`, `received_at` for an event or `decided_at` for consent. The start marks the rows it matched, and only
[late news](#while-a-kind-is-held) is looked up by address again. A throttle claim is compared
by `reserved_at`.
Attempts, clicks, matched events, unsubscribe tokens, throttle claims and stops a message caused follow their message, unless
the stop names someone else. A row that names someone else
is never touched, even at the same address. A row already in another erasure stays with
that one.

The product passes every address it knows is theirs. `subject_addresses` lists those
on the person's own rows and on stops their messages caused, including codes sent to an address they were changing to, so
call it before starting. They are not added automatically, because one may be a typing
mistake that belongs to someone else.

### Kinds

| Kind | Record | What happens when it is cleared |
| --- | --- | --- |
| `Messages` | Message | `forgotten_at` set. `person_id`, `address` and `inputs` cleared. Hashes, kind, purpose, status and times stay until normal clean-up |
| | Attempt | Address, both hashes and provider ID cleared |
| | Open attempt | The call cannot be recalled. Its result is still recorded, without an address or provider ID |
| | Provider event | Provider message ID and address hash cleared. The event hash stays, so a repeat is still a repeat |
| | Click | Deleted |
| `InApp` | In-app message and its clicks | Deleted. A message of a group is added to [the group's totals](#totals-deliverygroup_total) first |
| `Stops` | Live stop | Person, address and message link cleared. Hash, scope, reason and times stay for as long as the product sends mail, or we would mail someone who told us to stop |
| | Lifted stop | Deleted |
| `Consent` | Consent record | Deleted. If the product gives a keep date: `forgotten_at` and `keep_until` set, and person, address, `actor`, evidence and import key cleared. The rest, with the hash of the address, stays until that date, then the row goes |
| `Tokens` | Unsubscribe token | Person and address cleared. Hashes stay, so an old email's link still works |
| `Throttles` | Throttle claim | Deleted. A "once ever" throttle does not outlive the person |

By default only the stops outlast normal clean-up. A product sets a keep date for
consent only if its lawyer says it needs the evidence. (Tom, 2026-12-23.)

What must go together, and how that is enforced:

| Together | Why |
| --- | --- |
| The start, before any kind | Otherwise a half-deleted person could still be sent to |
| A withdrawal and its stop | For an `allowed_until_stopped` purpose, no record means yes. The start writes the stop first, so clearing `Consent` cannot lose it |
| A message, its attempts, events and clicks | They are found through the message, and a late result or event could put an address back. They are one kind and cannot be split |

A stop covers the address, so it also stops someone else sharing that inbox. We accept
that rather than lose it.

### While a kind is held

- **Nothing sends.** The check stops any message that is part of an erasure. An open
  attempt that ends in `try_later` or `not_ready` becomes `cancelled`, not `queued`.
- **What waits for a contact joins late.** An erasure given their address with no time marks
  none of their messages. So before each attempt, and before a message waits again or ends
  unsent, Underlay looks for an erasure given that address since the message was saved. If
  there is one, the message joins it, does not go, and is cleared with its kinds. If a kind is
  cleared already, that is at once, unless anyone's hold keeps it: such a message names nobody.
  Then a sweep clears it once the hold is over. The same goes while the door is shut. What the
  provider has accepted stays as it is. A `busy` answer means that the erasure is being
  cleared at that moment.
- **Nothing new starts.** `queue`, `send_code` and agreeing to a purpose refuse the
  person with `person_erased`. A contact's message with no row
  here yet is refused if it is from before an erasure that was given its address. That is so
  even if the address came with no time, because times are not kept. Using an erased message's dedupe key again returns that
  message and queues nothing.
- **Consent does not count.** A held `granted` never allows a message, and never
  answers for a new account or contact at the same address.
- **Stops still work.** Held or cleared, a suppression stops messages to that address.
- **Late news adds only a stop.** A bounce, complaint or unsubscribe adds its stop by
  hash, owned by the erasure if it is an `unsubscribed` one, with no person, address or
  consent record, whichever kinds are held. If `Messages` is already cleared, the late
  event is stored without its provider message ID or hash. An event with no message counts
  as late news if its address was given to an erasure, and joins the latest one. So does an
  unsubscribe event that the product matched itself and found nobody for. A stop that names nobody, at an
  address given to an erasure, is kept as a hash too, however it arrives.
- **Held rows stay.** Normal clean-up skips them until their kind is cleared.

**Queueing at the same moment.** Both calls take the same [lock](#locks), so either the
start sees the message and cancels it, or `queue` sees the erasure and refuses. A
contact cannot be told from one who came back, so a message queued for that address
after the start is treated as new. The product may have decided on it from data read
before the deletion. For a contact's message queued after the start, the product's own `check` is
therefore the guarantee.
For a group's list, [the list lock](#locks) does the same for everyone in it at once, and
for an "address taken" notice too.

### Receipt

Each call returns one receipt per kind; the start returns its own. It holds the
erasure ID, the kind, the time and, for each table, how many rows were cancelled,
marked, added, cleared or deleted, with their row IDs. It holds no address, person,
hash or token. The caller saves its counts in the same transaction, so the proof and the
deletion commit together. It does not keep the row IDs beside the person. A held kind has
no receipt.

**A repeat is safe.** Calls for one erasure wait for each other. The same ID and kind
returns the time it was first done, and lists only rows that joined since, which it clears. The same ID
never reaches rows made by someone who came back later. Times are not stored, so a repeat
does not compare them. If the first call rolled back,
the repeat does the whole job. The same ID with a different person or addresses is
refused with `erasure_differs`, until the person has been cleared from the erasure. A
second ID for the same person is refused with `erasure_exists`, which names the first. An
address found later gets its own erasure.

Copies at the provider are outside these functions and belong to the privacy design.

### Coming back

Someone deleted may return and ask for mail again. Lifting the old stop would remove it
for everyone at a shared inbox. So it stays, and the check passes over it for that one
person.

An `unsubscribed` stop that names nobody, or is part of an erasure, is passed over only
when all of these are true:

- The message names a person, and their current answer for that purpose is `granted`.
- They gave it themselves, signed in, by a clear action. The `action` is on a fixed list
  in Rust and `actor` is null. An import, a staff action, a pre-ticked box or "no record
  means yes" does not count.
- The record is for the address being used, compared as [Locks](#locks) says, and its `address_proved_at` is later than the
  stop's `stopped_at` and the start of its erasure, if it has one.
- The stop is for that purpose. A stop on `optional` is never passed over.

A bounce, complaint or operator block is never passed over. Nor is another live person's
stop.

An address can change hands, so an old proof is not enough. A later stop, such as someone
using a link in an old email, needs a new agreement with a newer proof. The preferences
page therefore offers everyone a way to confirm their address again with a code. It says
the same to everyone, so it does not show that somebody else used the address.

A contact who was deleted stays stopped until support helps, or they open an account.

## Exporting What Is Held

`export_subject` takes a person, addresses or both, and returns everything held about
them in every delivery table. It changes nothing, and needs a repeatable-read
transaction so that all the rows are from one moment. It works during an erasure and
returns what is still held.

- **Which rows.** The same as [whose rows](#whose-rows), times included, plus rows
  already in an erasure. Rows with only a hash are found by hashing each address given
  under every kept key. This includes stops, events with no message, and rows kept from
  a deleted account.
- **How each was found.** Every row says `person`, `address` or `hash`. A row in the
  person's own erasure says `person`, even once cleared. An address can change hands, so a
  row found only by address or hash is returned only within the time given. The product
  decides whether to pass it on.
- **Other people.** Rows that name someone else, or name nobody outside the time given,
  are left out. A flag tells staff that there are some. It is not for the person asking.
- **Consent** comes with the exact words shown.
- **Left out:** tokens, every hash, key and import IDs, consent evidence IDs, link signatures and staff IDs. A
  row that has a hash says "kept as a hash", and a staff action says "support".

[A privacy export](063-privacy-requests-retention-and-audit.md#export) does not call this. It
gives what its register marks, so `inputs`, the words of a consent and rows found only by a hash
are not in that file. Staff use `export_subject` when someone asks for the rest.

A code message shows that a code was sent, never the code. `inputs` are returned as
stored, so the product checks them for other people's details. The result cannot be
printed or logged. The product proves who is asking, chooses the format and adds its
own tables.

## Flows

Reply codes start with `delivery.`. Skip reasons are stored, not shown to the
recipient.

### Queue

The product calls `queue` in its own transaction. The message and one job are
written together through `JobRepository::enqueue_in_tx`. The job holds only the
message ID. A group has one lower-priority job. It first [queues a part of the
list](#a-groups-list), then works through due messages for 5
seconds, stops early if a single message's job is waiting, and then queues its successor.
A large campaign therefore cannot hold up a receipt. Codes use no job at all.

A group's job also stops when the provider names a wait or a rate limit, or when three
answers in a row are `try_later` or `unknown`. One or two may be a single mailbox. An
`unknown` is final, so without this a provider in trouble would use up the whole group. Its successor waits
as long as the provider asked, or 30 seconds, and never more than a minute. If nothing it tried
could be sent, and nothing was queued, it queues no successor. The sweep makes a job for any group
that has a due or `listed` message and no job, so a lost one costs about a minute. If its worker
[was killed](#when-a-worker-is-killed), it costs up to six.

**Whose clock.** Everything that is due, expires or is compared with a stop uses the
database's clock, including when a job may be claimed. Click links end by the server's
own clock, because they work without the database.

| | |
| --- | --- |
| States | None → `queued` |
| Refusals | `purpose_unknown`, `template_unknown`, `expired`, `person_erased`, `group_cancelled`. A group's list leaves out an erased person, or an address no mail can go to, and counts them. It is otherwise saved whole or not at all. The same dedupe key returns the first message and queues nothing |
| Crash | Before commit nothing exists. After commit the job runs. A minute-by-minute sweep makes a new job for any queued message without one, and ends any past `expires_at`. Code messages are never `queued`, so it never picks one up |

**Old events.** `queue` takes the time the thing happened. More than 30 days ago is
`expired`. Message history is kept for at least 30 days, so a replayed event either finds
its key or is refused. A time in the future counts as now. A campaign's time is when it
was started.

#### Code messages

Codes are not queued. `send_code` takes the finished message in memory and
writes a row with `is_code` set, no inputs and status `sending`. It makes the same
checks and attempts. It is what a product's
[`AccountMailer`](030-auth-and-session-systems.md#the-seam) calls for a code. The row
never becomes `queued` and has no job:

| Outcome | Row | `send_code` returns |
| --- | --- | --- |
| `accepted` | `sent` | `Accepted` |
| `refused`, or a check says no | `failed`, or the check's own status | `NotSent` |
| `try_later` | Stays `sending` for up to two more tries in memory, a few seconds apart, never past `ends_at`. Then `failed` | `NotSent` |
| `not_ready`, or the stream is paused | `failed` at once. The stream still pauses and staff are alerted | `NotSent` |
| `unknown` | `unknown` | `Unknown` |

A code with no stream to send on, which no current stream setup gives, is `failed` at once
with the reason `no_stream`, and is never left `sending` until it ends.

After a crash the code is gone and the person asks for another. The sweep only closes
the row: `unknown` if an attempt was left open past its lease, otherwise `failed` once
`ends_at` has passed. It never sends.

**Public pages do not wait.** Waiting for the provider would show which addresses have an
account. A public handler replies without waiting for `send_code`, and does the same work
before replying for every address. The send counts as work in hand at shutdown.

A code names the person when the flow that asks for it is for a known account. Export and
erasure then find it even when it goes to an address they are changing to. An `entry`,
`google_confirm` or `contact_confirm` code names nobody, because
[contract 030](030-auth-and-session-systems.md#flow-one-time-codes) stores no account with
it. It is found by its address.

#### Account notices

The notices of [contract 030](030-auth-and-session-systems.md#the-seam) are queued, not sent
from memory. `CodeMailer` calls `queue` in the transaction of the change, so each has the
retries, stops, restore hold, pause and sweep of other service mail.

- **What is stored.** The template `account_notice`, version `1`. Its inputs are the kind,
  the methods it names or how many recovery codes are left, and when it happened. There is no
  code, and nothing about who asked. `SavedNotice::read` turns it back, for the product's
  `has_template` and `render`. `CodeMailer::new` refuses a product that does not know it.
- **Whose it is.** The account it is about, so their export and erasure cover it. "Address
  taken" belongs to the account that has the address, not to the one that asked.
- **Where it goes.** The address is fixed when it is saved, and is not looked up again.
- **How long it lasts.** Three days from the change, by the database's clock. That outlasts a
  paused stream or stopped workers over a weekend, and the owner can still act on it. Later
  it would only confuse. A provider that is down gets the
  [usual tries](#send-and-retry), over about 36 minutes.
- **Once.** Each has a new dedupe key. A change that is tried again was rolled back with its
  first notice. An `unknown` outcome is not sent again, as with any message.
- **When it cannot be saved** the change is undone. That includes an address mail cannot go
  to, which only an account made by older code can have. The product
  [corrects it](../../guides/190-upgrade-compatibility.md#unreleased-account-notices-are-saved).
  The one exception is "address taken", which is left out if the owner is being deleted, so
  that the asker sees no difference.
- **After a restore** it waits like other service mail, and a release closes what was saved
  before it.

### Check

Render first; nothing has been sent, so this can be repeated freely. Then, in one
transaction:

1. Read the message without a lock to learn who it is for.
2. Take the shared key lock, then the person lock. For a contact, take the address lock.
3. Ask the product: does the person still exist, at what address, and does this still
   matter?
4. Take that address's lock, then lock the message row.
5. Read everything below again, in this order.

| Order | Check | If it fails |
| --- | --- | --- |
| 1 | Sending is [released](#restoring-a-backup), and this process knows the purpose | Left as it is, for later or another process. A code is `failed` |
| 2 | Still `queued`, or a code this process holds; no open attempt | Stop. Someone else has it |
| 3 | Not part of an [erasure](#while-a-kind-is-held); group not cancelled | `cancelled` |
| 4 | Not past `expires_at` | `expired` |
| 5 | The product's answer, and the purpose still has the message's kind. Optional only: the purpose, under its newest name, is not retired and still names the channel | `skipped`, with the reason. `purpose_off` for the last |
| 6 | A stop on this address, for this kind and purpose, except one [passed over](#coming-back). Optional only: a stop the person made themselves, at any address. In the app only the second counts | `skipped: suppressed` |
| 7 | Optional only: consent, and after a stop on everything, [a yes from since then](#lifting-a-stop-on-everything) | `skipped: no_consent` or `unsubscribed` |
| 8 | Optional only: [quiet hours](#quiet-hours-and-throttles), in the recipient's time zone | Stays `queued` with a later `not_before`. `expired` if that is too late |
| 9 | Optional only: throttle. A claim held by this same message passes | `skipped: throttled`, or the throttle is reserved |

A `queued` message whose `not_before` is still ahead is left as it is once checks 3 to 5
have passed, so a second job for it, or one that runs early, brings no retry forward.
Whatever set `not_before` has queued a job for then, and the sweep finds it if that job is
lost.

If all pass, the attempt and unsubscribe token are written, the message becomes
`sending`, and the transaction commits. An in-app message becomes `sent` instead.

A consent, stop or erasure change takes the same locks. It lands before the check and
stops the message, or after it, when that one message may already be on its way.

A crash before commit leaves the message as it was. After commit it is an
[uncertain outcome](#uncertain-outcome), even if the call never started.

### Send and retry

**Just before connecting,** the process checks that more than one call time is left on the
lease and that the message has not expired. It measures this on a clock that keeps
running while the process or machine is paused. If either fails it makes no call, and
closes the attempt as `try_later` if it is still open. Without this, a process that froze
could send hours later, after a stop or an erasure. A pause after this check can still
delay one call. That is the limit of what we can promise.

This table is for queued messages. Codes follow [their own](#code-messages).

| Adapter says | Message | Next |
| --- | --- | --- |
| `accepted` | `sent` | Throttle becomes used |
| `refused` | `failed` | Never retried. Throttle released |
| `try_later` | `queued`, or `cancelled` in an erasure or a cancelled group | Definitely not accepted. Retry after the provider's wait or 1, 5, then 30 minutes, up to 4 attempts, never past `expires_at`. Then `failed` |
| `not_ready` | The same | Our credentials or settings are wrong. Uses no attempt. Sending on that stream pauses and staff are alerted |
| `unknown` | `unknown` | See below. Throttle stays reserved |

A pause covers one provider and stream, so a broken newsletter sender never stops codes.
Once a minute one message, or a code if that comes first, goes through as a test. Any
other answer ends the pause. A throttle is released whenever its message ends without
being accepted, unless it ends `unknown`.

The job runner's own retries do not decide this. A job that runs twice finds the
attempt row and stops. At shutdown no new attempt starts, and an open call gets
the drain window from contract 060.

If the provider accepts but our write fails, the write is retried in the same
process. If that also fails, the open attempt becomes unknown. Late results may
settle it, but never cause a send.

### Uncertain outcome

An attempt is unknown when the connection fails after the message may have been
handed over, when the reply cannot be read, or when an open attempt passes its
lease. A connection that never opened is `try_later`.

**What can happen:** the person gets the message once or not at all. We do not know
which, and we do not send it again. We prefer a lost message to a repeated one.
Staff can see unknown messages and may send a new one, with a new key, knowing it
may be a duplicate. This is not exactly-once delivery, and nothing should say it is.

| Provider | Can it refuse a duplicate? | Can we look it up? | So |
| --- | --- | --- | --- |
| Postmark | No | Yes, by our message ID, for its 45-day default history | Found means `sent`. Not found proves nothing, so it stays `unknown` |
| SES | No. It has no field for a key | No. It replaces our Message-ID, but events carry our tag | Stays `unknown` until an event names it |
| SMTP | No | No | Stays `unknown` |
| Resend over SMTP | Yes, for 24 hours, by the `Resend-Idempotency-Key` header | Not used | May repeat within 24 hours if the content is the same |

The Resend repeat stays off until a provider test account shows it refusing a
duplicate. It never applies to an attempt made while it was off. The same content must give the same bytes, including Message-ID, date
and part boundaries. If Resend says the key was used with other content, the
attempt stays unknown.

A code can be repeated only from memory, before `ends_at`. The person sees "we
couldn't confirm your email was sent" where contract 030 allows that, and can ask
again.

### When a worker is killed

Its job stays `claimed` or `running`, and nothing else would replace it. So each sweep first closes
any `delivery.*` job that has had no sign of life for 5 minutes. A worker stops a job of ours after
two and a half, so by then it is gone. The same sweep then makes new jobs for what is left.

| Killed | What happens |
| --- | --- |
| `delivery.send`, before the attempt is written | The message is still `queued`, and goes up to six minutes late |
| `delivery.send`, after it | The attempt is open. When its lease ends it is an [uncertain outcome](#uncertain-outcome), and is not sent again |
| `delivery.group` | The message in hand is as above. The rest wait, `listed` or `queued`, for the group's next job |
| `delivery.sweep` | It may overlap itself, so the next one starts on time. What it had closed stays closed |
| The process sending a code | Nothing sends it again. The sweep closes its row once it expires, and the person asks for another |

A killed test of a paused stream is closed too, so the next test can go. A worker that was only slow
may come back: the row locks and the open attempt keep a message from going twice. Two sweeps at once
do no harm.

**The product does nothing more** than run the scheduler and a worker. If it makes its own schedule
for `delivery.sweep`, that must allow overlap. Its own recovery of stalled jobs does no harm.

### Clean-up

Use [the privacy timed deletion schedule](063-privacy-requests-retention-and-audit.md#timed-deletion)
with the delivery retention rules. The app chooses the history in whole days,
with a minimum of 30 and no default. The schedule asks about holds before
locking and removing rows in each batch. Locked rows can wait for another run.

- Finished email and in-app messages are eligible once their last status change
  is older than the cutoff. Listed, queued, sending and unknown messages stay.
  An open attempt, a recently finished attempt or a recently received matching
  provider event keeps the whole email. The history window is measured from the
  most recent of those dates and the message status date, so matching by either
  ID is available throughout it. Unmatched events are kept from their receipt
  time for the same period. A complaint arriving after the message is gone
  follows the unmatched-event rule below.
- A reserved throttle claim pins its message until the claim is settled.
  Finished messages go with their attempts and matching events. The message
  reference on a stop, unsubscribe token or throttle claim is cleared by the
  foreign key. Their own identity and expiry are independent of that reference.
- An unsubscribe token goes after its `expires_at`, and still works at any
  time before that date after the parent message goes. Click records go after
  their latest signed expiry. For records made before it was stored, use 365
  days from queueing, the longest a link could have lived. A live click record
  keeps its message, so counting and its hold keep working. A signed click link
  can still redirect after the message is gone.
- **A group's totals stay.** Deleting a message that belongs to a group adds it to
  `delivery.group_total` in the same transaction, by status, reason, whether a link was
  opened and whether it was read. A batch that rolls back adds nothing. The code does this, and
  not a trigger, because only clean-up and the erasure of in-app messages delete messages. An
  app that deletes message rows itself must add them too, with `keep_totals`, or `group_counts` will fall. The
  totals hold no one, and clean-up never removes them.
- Forgotten consent evidence goes after `keep_until`. Consent still used for
  an answer has no timed expiry. Marked records stay until their erasure kind
  clears them, with the same hold protection as other records in the class.

### Provider event

1. The adapter [checks it is genuine](#adapters), then the age where the provider signs
   one, before anything else is parsed.
2. It is matched by our message ID, then by provider message ID, and matched again once
   the [locks](#locks) are held. It is never matched by address and time.
3. It is inserted by its event key, looked up under every kept key. The same key and
   content is acknowledged and ignored. The same key with other content changes nothing
   and raises an alert.
4. The message and any suppression change in the same transaction.

| | |
| --- | --- |
| States | A message moves only up this list: `unknown`, `sent`, `delivered`, `bounced`, `complained`. A delivery, bounce or complaint also corrects `failed`. A soft bounce or unsubscribe proves only that an unsettled message was `sent`. `provider_blocked` moves an unsettled message, or `sent`, to `failed` |
| Refusals | 401 for one that is not genuine. 200 for repeats, conflicts and kinds we ignore, since retrying cannot help. 503 if we could not store it |
| Too early | An event for an open attempt settles it. One for a message waiting to retry settles it and cancels the retry. One with no match is kept, and applied when an attempt records that provider message ID |
| Crash | Nothing was committed and the provider sends it again, or everything was |

**No match.** The event still stops its address, by hash only, because the person may have
been deleted: `all` after a hard bounce, `optional` after a complaint or an unsubscribe.
An event that matches a message in an erasure also adds only [a stop by
hash](#while-a-kind-is-held).

A provider lifting its own block (`provider_unblocked`) is recorded but never renews consent or lifts ours.

### Bounce and complaint

| Event | Message | Address |
| --- | --- | --- |
| Hard bounce | `bounced` | Stops everything, including codes |
| Soft bounce | `sent` if it was unsettled, otherwise unchanged; the event is stored | Nothing |
| Complaint | `complained` | Stops optional messages and, for an optional message, adds a `withdrawn` consent record for its purpose |
| Held by the provider's own list | `failed`, reason `provider_blocked` | Nothing. Staff are alerted |

A complaint never stops a service message, such as a code or receipt, even when the
complaint was about one. (Tom, 2026-12-22.)

**The provider's own list.** Some providers keep a list of addresses they will not send
to. A message held by it is not a new bounce or complaint, and treating it as one would
turn a newsletter complaint into a stop on codes. Lifting our stop does not lift theirs,
so staff do that at the provider. Where a provider never lifts a complaint, as on a
Postmark stream, codes to that address stay blocked there, and the person needs
another address or way in.

A blocked code gets the same public answer as any other. Support sees the reason
and can lift it. A person who is signed in can change address instead.

### Unsubscribe

Every optional email carries `List-Unsubscribe` and
`List-Unsubscribe-Post: List-Unsubscribe=One-Click`, plus a visible link. Service
mail carries neither. Rendering fails if the token or the product's required footer
is missing. The provider's DKIM signature must cover both headers
([RFC 8058](https://www.rfc-editor.org/rfc/rfc8058)).

| Request | Result |
| --- | --- |
| `GET` or `HEAD` | Shows the product's page. Changes nothing |
| `POST` with `List-Unsubscribe=One-Click`, as `multipart/form-data` or URL-encoded | Unsubscribes. No cookies, no sign-in, no redirect |
| `POST` from the page's button | The same. The page must not send it by itself, because some scanners run scripts |
| Any other `POST` | 400, nothing changes |

In one transaction: add a `withdrawn` record and the suppression. Queued messages are
left alone and stop at their own check. A token in an erasure adds only the stop, by
hash.

| | |
| --- | --- |
| Repeats | Judged by the current answer and stop, not by `first_used_at`. If the person has agreed since, it withdraws again. If they are already stopped, it adds another `withdrawn` record and moves `stopped_at` forward, so that a yes from between them, imported later, does not count |
| Refusals | `token_unknown` (404), `token_expired` (410, with a way to manage preferences), `not_optional` (410: these are service messages now and cannot be stopped here). `GET` answers the last one too. The page never says that it unsubscribed them, and nothing asks a mail provider to try again |
| Crash | All or nothing. The person or mail client can press again |
| Limits | By IP, count only failed tokens, since mail providers send many good ones from one. Each good request adds a record, so the product may also limit repeats of one token, generously |

Tokens last two years by default and at least one.

### Consent change

| | |
| --- | --- |
| Input | Purpose, decision, address, place, action, and proof of the address if there is one. The browser sends back the version and locale it showed, never the words. The server refuses a version that is not current. Staff can turn a purpose off for someone, but never agree for them |
| States | No record, `granted`, `withdrawn` |
| Refusals | `purpose_unknown`, `wording_out_of_date` (409, show the new text), `not_optional`, `person_erased`, `address_not_proved` |
| Same answer again | Agreeing to new wording, or with a newer proof, adds a row. An exact repeat adds nothing. A withdrawal always adds a row |
| Agreeing | Lifts the owner's own `unsubscribed` stops for that purpose, at every address. Never one on `optional`, a bounce, a complaint or an operator block. The answer says if a stop on all optional mail is still in force, and whether it is their own, so that the page can offer to [lift it](#lifting-a-stop-on-everything) |
| Withdrawing | Always works, whatever the wording version. A version that is not known is left out of the record. Adds the owner's own stop at that address. During an erasure it adds only the stop, by hash. It needs no proof, so a contact's answer never says if anything else stops their mail |
| Crash | All or nothing |

**Proof of the address.** Otherwise anyone could type someone's address into a form, sign
them up and undo their stop.

- **A contact** needs proof that they control the address, such as a code used there in
  the last 15 minutes and after any stop it would lift. Without it the answer is
  `address_not_proved`: nothing is recorded and no stop is lifted. The product sends the
  code with `send_code`. It is a `contact_confirm` code, with the limits in
  [contract 030](030-auth-and-session-systems.md#flow-one-time-codes), and the time it was
  used is `address_proved_at`.
- **Someone signed in** can agree without it. The product sends optional mail only to an
  address they have proved, or anyone could sign up someone else's. The product passes `email_verified_at`, or
  the time of a later emailed code they used, if there is one. It is needed only for
  [coming back](#coming-back). A time later than the database's now is recorded as now, or
  a fast clock would make it newer than a later stop.
- **A public form** gives the same reply whether the address is new, agreed, stopped or
  deleted. Agreeing gives the same reply whether or not a stop exists. What Underlay says about
  a stop is only for someone who has proved the address.

Each optional purpose has one rule, chosen by the product: `needs_consent`, or
`allowed_until_stopped` for a purpose the law lets it send without asking. For the
second, no record means yes and `withdrawn` means no.

#### Lifting a stop on everything

`lift_own_stop` is how somebody who turned everything optional off allows it again.

`optional_mail` is for a signed-in person's preference page. For a person, it returns
`StoppedByThem` for their own stop on everything at any address, `Stopped` for a different
live stop at their current address, or `NotStopped`. A contact gets `NotStopped` because the
read takes no proof and must not disclose that an address is stopped. It runs at
read-committed isolation without person or address locks, so it does not wait behind a send and
may be out of date. `lift_own_stop` checks again before changing anything. An erased person gets
`PersonErased`.

- **What it lifts:** all of that person's own `unsubscribed` stops on `optional`, in one go,
  whichever address they were made at. For a contact, the one made at the address they have
  proved, by a link, a preference page or a provider's event.
- **What it never lifts:** a bounce, a complaint, an operator block, a stop with no owner that
  support or an import added, one in an erasure, or anyone else's. If one still stops optional
  mail, the answer says so. Nor does it lift the provider's own block.
- **Who may:** only they, by a clear action, with the same proof as agreeing. The product never
  calls it for support.
- **It starts nothing.** Each purpose needs a yes from after the stop, even one that is
  `allowed_until_stopped`. An older yes stays in the history and does not count again. A yes
  given while the stop was in force counts once it is lifted.
- **The record** is a consent row with no purpose: when, where, how and the words shown. The
  purpose list names those words with `lifting_with`. It is exported and deleted like any
  other. If there was nothing to lift, none is added.
- **Meeting a new stop.** The call notes which stops are there before it waits for a lock, and
  lifts only those that are unchanged once it has it. So one made meanwhile stays.
- **An import** of an older stop on everything is covered by a later lift, at any address. A yes
  from before that stop does not count either.

**Imports.** `import_choice` records a choice from an older system, in the product's own
transaction. It keeps the original time, place, action and wording, and is marked `imported`.
What is not known is left out or said to be unknown. It needs no new proof, adds nothing if
the same choice is there under its `import_key`, never lifts a stop, and adds one if the current answer is then
`withdrawn`. So each person's newest choice goes first. One dated later than now came from a
wrong clock and is refused with `choice_in_future`, for staff to settle. A key that was used for another choice is refused with
`choice_differs`, or a no could be lost without a sign. An old unsubscribe
from everything is a stop. Use `import_stop` with its original time in the product's
transaction. Newly recorded stops have source `import`. It respects a later lift and
uses the same erasure rules as `suppress`.

Cookie choices and acceptance of terms are not message consent and stay where they
are. Permission to share data with another service is not message consent either.
Neither one implies the other, and it is never stored as a delivery purpose.

### Clicks

A signed link names the message and the target, so it cannot be turned into an open
redirect. `GET` counts and redirects; `HEAD` only redirects. If counting fails or takes
over a second, or the message is in an erasure, the person is still redirected and nothing
is stored. A bad signature goes nowhere (404), and neither does a link past its end (410).
The end counts from when the message was queued, so rendering it again gives the same link.
Anyone holding the link can read the target. It is stored when opened, and exported. It must
never sign someone in. Service messages with codes have no tracked links.

**What the counts mean.** `group_counts` gives each message one status, so the statuses add
up to everyone queued. `clicked` is how many messages had any counted link opened at least
once, by anyone or anything. A repeat does not change it. A mail scanner does, so it is not
a number of people. `read` is how many in-app messages were read (`read_at`). A read message
is still `sent`, so `read` is a part of `sent` and not a status of its own.

The counts are of the messages that exist and of those [clean-up](#clean-up) or an erasure has
deleted, read together by one statement, so a message is in one or the other and the answer is
the same before and after it goes. None of them falls when someone is deleted, a click record
expires or a message is cleaned up, because a bare count names nobody. `group_counts_for`
reads a page of groups with one query and gives every group asked for. `group_left_out` lists
people, so it returns fewer once their messages are deleted. The counts are the record.

### Campaigns, automations and in-app messages

- **Campaigns.** The product hands over the whole audience once, in the transaction for its
  own change, and [Underlay keeps the list](#a-groups-list). Underlay makes the key from the
  group and the person, or the address of someone with no account, so nobody gets two in one
  group. Someone listed both ways, or two people at one address, get one each.
- **Cancelling a group** sets `cancelled_at` under the group's row lock, then cancels
  its messages in `listed` and `queued`. `queue_group` takes the same lock and refuses. A message already `sending` may arrive, but is not retried.
  One with an earlier `unknown` attempt ends `unknown`. During a restore hold nothing is
  cancelled yet: the group is marked, and the release ends its messages as `unknown`.
- **Automations.** The product decides that something happened and calls `queue_optional`
  with a key made from the automation, event and person. All messages share one set of keys,
  so an email and an in-app message about one event need two. Each has its own job, which
  runs after every service message and before a campaign.
- **In-app.** No provider, address or attempt, so address stops do not apply. An optional
  one still needs the person's consent answer for its purpose. The message is visible when
  its check commits, its text is rendered when read, and marking it read twice does
  nothing. It is not part of a group. `until` ends the wait to be shown, not the showing.
- **The person's own stops** count in the app by the same rule as for email: at whichever
  address they were made, because they said no themselves. One for a single purpose ends when
  they agree to it again. One that covers everything optional stays until [they lift
  it](#lifting-a-stop-on-everything). A bounce, a complaint about
  other mail or somebody else's stop does not count.
- **Reading.** `in_app` lists one person's newest 100, and `mark_read` changes only their own.
  Neither shows a message in an erasure. The product passes the person who is signed in.

#### A group's list

**The choice.** The list is rows in `delivery.message` with the status `listed`, not a table
of its own. An entry holds what a message holds: a person or an address, a purpose, a template
and an end. A table would need its own erasure, export, holds, retention, restore release and
counts, and each is a place to forget someone. As messages, the rows have all of these
already, and an entry is queued by changing one word. They are not `queued` at once, because
each job sorts all that is queued in its group, and because an entry can still be refused for
a deletion before it is queued.

- **Handing over.** `queue_group` takes the purpose, the time the campaign started, the
  template, an end, and everyone. It checks these once and writes one row for each person,
  so after the commit the product keeps nothing. There is no limit on how many.
- **A group has one list.** The first that commits stays. Handing over again adds nobody and
  counts everyone as `repeated`, so it is safe after a lost reply. An empty list is none.
- **Queueing.** The group's job queues at most 200 at a time, and only while fewer than 100
  are due. Each part is one transaction, so a worker killed at any point leaves the rest
  `listed`, and the sweep makes a new job. Each group has its own job, so one that fails
  holds up no other.
- **Ending without being queued.** An entry past `expires_at` becomes `expired`. A
  contact's becomes `cancelled`, reason `erased`, if an erasure was given the address since
  the list was saved, even with no time. It then joins that erasure and is cleared, and so it is
  if a cancel or a restore release ends it instead. Nobody is told the address again.
- **Left out from the start.** An erased person's row is stored already cleared, in their
  erasure. An unusable address is `skipped`, reason `address_unusable`, and is not stored,
  because no deletion could find an address that has no hash. For a contact, the row then
  names nobody.
- **Counts.** Everyone handed over has one row, and `group_counts` gives them by status and
  by reason, and keeps them after [clean-up](#clean-up). `group_left_out` lists who will not get it and who may not have: `skipped`,
  `cancelled`, `expired`, `failed` and `unknown`. It names nobody who is in an erasure.
- **During a restore hold** nothing is queued or ended, even if the group is cancelled or
  past its end. [The release](#restoring-a-backup) ends every entry as `unknown`.

### Quiet hours and throttles

The product gives both with its answer to `check`, so they are always the current ones.
Service messages and codes take no notice of either.

**Quiet hours** are two times of day in the recipient's time zone.

- They are worked out from the database's clock. A zone that is missing or that nobody knows
  is replaced by the product's own, which it must name. If that is no zone either, `check`
  fails and nothing is sent. The zone data is built in, so servers do not need their own.
- A message waits until they end and is then checked again from the start. Someone who
  has moved, or said no, in the meantime is treated as they are then.
- If the end is a time that the clocks skip, they end when the clocks jump. If it comes
  twice, they end the first time.
- A message that would expire first ends at once as `expired`, or `unknown` if an earlier try
  may have arrived. The reason is `quiet_hours`. It loses no throttle.

**A throttle** is a key and a time, or no time for "once ever". Each person has their own,
and so does each contact.

- It is reserved in the last step before the attempt is written, or the message shown. Any
  other message with that key is then skipped, even while the first waits to retry.
- **It becomes `used`** once the message was accepted or shown, also when an event says so
  later. **It is released** when the message certainly was not sent, which includes one that
  the provider's own list held back. **It stays `reserved`** when we cannot tell.
- The time counts from the last attempt.
- If the product changes the time, the longer of the old and the new one counts. So "once
  ever" stays once ever, and asking for it now also counts what was sent under a shorter
  time.
- Claims have no clean-up of their own. They outlive their message, and go only with their
  person. A claim in an erasure stops nothing, so a contact who comes back is new.

## Restoring a Backup

A restored database has forgotten recent sends and stops, and thinks deleted people still
exist. So after a restore nothing sends until someone releases it.
[Contract 063](063-privacy-requests-retention-and-audit.md#restoring-a-backup) gives the one
order for messages, payments and deletions together.

**Holding.** A setting holds a restore number, 0 at first. Whoever restores a database
raises it before any process starts on it. Each check compares it with the
`restore:service` or `restore:optional` marker and sends only if they match. Underlay
cannot see a restore for itself, so raising the number belongs in the product's restore
steps. The same number also holds [asking for
payment](062-payment-event-intake.md#restore-a-backup). Provider events and unsubscribes are
still accepted.

**Before releasing:**

1. Run the erasures made since the backup again. The product needs their IDs, people and
   addresses from outside the restored database.
2. Run `recover_stops`. It adds, by hash, each stop the provider lists since an hour before
   the backup. Older ones are left out, because support may have lifted ours since.
3. Look at what [cannot be recovered](#what-is-lost) and decide.

**Releasing** is per kind, so codes can start before newsletters. `release_after_restore`
ends every message of that kind in `listed`, `queued` or `sending` as `unknown` with reason
`restored`, because it may have gone out already. That includes messages queued during the
hold, so keep it short. One call ends at most 200, and the product commits and calls again
until it says `finished`. Only a call that finds no more than that takes the exclusive [key lock](#locks), so that
no `queue` is half-way through, and sets the marker. Until then that kind stays held. So a
large campaign's release does not keep codes waiting. Each optional message it ends also takes up its
[throttle](#quiet-hours-and-throttles), for which it asks `check`. From then on `queue` refuses anything of that kind that happened before the marker's `set_at`
with `expired`, so replayed events cannot send again either. At restore number 0 nothing
has been restored, so there is no such limit. Staff can send a new message with a new key.

| Provider | Stops it can supply |
| --- | --- |
| Postmark | Bounces, complaints and its own unsubscribes, for each stream, with dates |
| SES | Bounces and complaints on the account's list, with dates |
| SMTP | None |

### What is lost

- Unsubscribes through our own links and preference pages, consent given or withdrawn,
  and staff blocks and lifts
- Complaints and bounces the provider does not list
- Whose a recovered unsubscribe was. It stops the address and does not follow the person
- Which messages were sent, and which provider events were seen
- Throttles used since the backup by messages that are not in it. A replayed event is still
  refused, but a new event for the same "once ever" could send again. A product that cannot
  accept that turns the automation off, or skips in `check` whoever may have had it

For an `allowed_until_stopped` purpose, a lost withdrawal means mailing someone who said
stop. Releasing optional mail accepts that, so it asks for confirmation that names what
was not recovered.

## The Seam

| Underlay | Product |
| --- | --- |
| Messages, attempts, retries, outcomes | What to send, when and to whom |
| Provider adapters and events | Provider account, sender names and domains |
| Suppression and release | Who may release, and the audit row |
| Consent record and current answer | Purposes, their rule and channels, wording and legal text, and proof of a contact's address |
| Unsubscribe tokens, headers and handling | The page, its words and the footer |
| Quiet hours, throttles, groups | Their values, audiences, approval, automations |
| Click counting | Which links count, and reports |
| Locks and hash keys | The secrets, calling `promote_key`, and taking its account row first |
| Holding after a restore, and recovering stops | Raising the restore number, running lost erasures again, and who may release |
| Clean-up, erasure by kind, receipts | How long to keep things, when to delete, what to hold and why, and saving receipts |
| Export of everything held | Who may ask, the format, and its own tables |
| The mail account check | Whether each account must be test or live |

It lives in a new crate, `underlay-delivery`, because consent and in-app messages
are not email. Provider adapters stay in `underlay-email`. What it shares with
[contract 062](062-payment-event-intake.md) has one copy: keyed hashes in
`underlay_core::secret`, and the restore number and schema check in `underlay-db`. Names may be tidied
while building; the split may not.

```rust
/// What the product supplies. `conn` is the open transaction: do not commit
/// it or call the network.
#[async_trait]
pub trait DeliveryProduct: Send + Sync + 'static {
    /// Every purpose, with the list's version. Read once at start-up.
    fn purposes(&self) -> PurposeList;

    /// Whether this build can render this version. If not, another one will.
    fn has_template(&self, template: &Template) -> bool;

    /// The same message must give the same content. `links` makes its unsubscribe
    /// and click links. Optional mail without the first is not sent.
    async fn render(&self, message: &MessageRef, links: &MessageLinks<'_>)
        -> DeliveryResult<EmailContent>;

    /// Is it still wanted, at what address, and with what limits? Reads only; takes no
    /// lock. A release after a restore asks it too, for the throttle.
    async fn check(&self, conn: &mut PgConnection, message: &MessageRef)
        -> DeliveryResult<Check>;

    /// A message ended, or a provider told us about it. For counts and screens.
    async fn changed(&self, conn: &mut PgConnection, change: &MessageChange)
        -> DeliveryResult<()> { Ok(()) }

    /// Something staff should look at. It names nobody.
    fn alert(&self, alert: &DeliveryAlert);
}

/// `send(address)`, `show()` in the app, or `skip(reason)`. Then `.quiet(hours)` and
/// `.throttle(throttle)`, for optional messages.
pub struct Check { /* .. */ }
/// `new(from, until, theirs: Option<&str>, home: &str)`. An error if `home` is no time zone
pub struct QuietHours { /* .. */ }
/// `once_ever(key)` or `once_per(key, time)`
pub struct Throttle { /* .. */ }

/// Passed to `Delivery::start`.
pub struct SendSettings { /* restore: RestoreNumber,
    unsubscribe: Option<UnsubscribeSettings>, clicks: Option<ClickSettings>,
    shutdown */ }

pub struct PurposeRule { /* key, kind, rule, channels, wording key, replaces,
    retired, loosened_from: exactly what it was before */ }

/// Separate types. Neither converts into the other. These two, `GroupMessage` and
/// `InAppMessage` take a `source_id` through `from_source`.
pub struct ServiceMessage { /* service purpose, person or fixed address,
    dedupe key, happened_at, ... */ }
pub struct OptionalMessage { /* the same without a key, for an optional purpose */ }
/// What everyone in a group gets.
pub struct GroupMessage { /* optional purpose, started_at, template, end */ }
/// Its purpose says whether it is service or optional.
pub struct InAppMessage { /* key, purpose, person, happened_at, template */ }

/// Finished content in memory. Cannot be serialized or printed.
pub struct CodeMessage { /* service purpose, person if known, address, content,
    ends_at */ }

/// When this address was last proved, by a code used there.
pub struct AddressProof { /* address, proved_at */ }

impl Delivery {
    /// Before the first call, when one transaction covers several people.
    pub async fn lock_recipients(&self, conn: &mut PgConnection,
        who: &[Recipient]) -> DeliveryResult<()>;
    pub async fn queue(&self, conn: &mut PgConnection, message: ServiceMessage)
        -> DeliveryResult<Queued>;
    /// For automations.
    pub async fn queue_optional(&self, conn: &mut PgConnection, key: &str,
        message: &OptionalMessage) -> DeliveryResult<Queued>;
    pub async fn queue_in_app(&self, conn: &mut PgConnection,
        message: &InAppMessage) -> DeliveryResult<Queued>;
    /// This person's newest 100. The product renders them.
    pub async fn in_app(&self, conn: &mut PgConnection, person: Uuid)
        -> DeliveryResult<Vec<ShownInApp>>;
    /// `false` if they have no such message.
    pub async fn mark_read(&self, conn: &mut PgConnection, person: Uuid,
        message: Uuid) -> DeliveryResult<bool>;
    /// The whole audience, once. `GroupQueued` says how many were saved, repeated,
    /// erased and unusable.
    pub async fn queue_group(&self, conn: &mut PgConnection, group: Uuid,
        message: &GroupMessage, who: &[Recipient]) -> DeliveryResult<GroupQueued>;
    pub async fn cancel_group(&self, conn: &mut PgConnection, group: Uuid)
        -> DeliveryResult<u64>;
    pub async fn group_counts(&self, conn: &mut PgConnection, group: Uuid)
        -> DeliveryResult<GroupCounts>;
    /// The same for several groups, with one query. Every group asked for is in the answer.
    pub async fn group_counts_for(&self, conn: &mut PgConnection, groups: &[Uuid])
        -> DeliveryResult<BTreeMap<Uuid, GroupCounts>>;
    /// Who was left out or is in doubt, 200 at a time.
    pub async fn group_left_out(&self, conn: &mut PgConnection, group: Uuid,
        after: Option<Uuid>) -> DeliveryResult<Vec<LeftOut>>;
    /// Where a click link leads. `click` also counts it.
    pub async fn click(&self, token: &str) -> DeliveryResult<String>;
    pub fn read_click_link(&self, token: &str) -> DeliveryResult<String>;
    /// Not in a transaction. Call after commit.
    pub async fn send_code(&self, message: CodeMessage)
        -> DeliveryResult<CodeOutcome>; // Accepted | NotSent | Unknown

    /// Store words exactly as shown. The same version never changes.
    pub async fn publish_wording(&self, conn: &mut PgConnection,
        wording: &Wording) -> DeliveryResult<()>;
    pub async fn current_wording(&self, conn: &mut PgConnection, purpose: &str,
        locale: &str) -> DeliveryResult<Option<Wording>>;
    /// For a preference page. A contact gets `NotStopped` without proof. Does not lock.
    pub async fn optional_mail(&self, conn: &mut PgConnection, who: &Recipient)
        -> DeliveryResult<OptionalMail>;
    /// `ConsentChange` carries an optional `AddressProof`. Returns the stops lifted, and
    /// whether all optional mail is still stopped, by them or by something else.
    pub async fn record_consent(&self, conn: &mut PgConnection,
        change: &ConsentChange) -> DeliveryResult<Released>;
    /// Only for the person themselves. Lifts their own stops on everything.
    pub async fn lift_own_stop(&self, conn: &mut PgConnection, lift: &StopLift)
        -> DeliveryResult<Released>;
    pub async fn current_lift_wording(&self, conn: &mut PgConnection, locale: &str)
        -> DeliveryResult<Option<Wording>>;
    /// A choice from an older system. Says whether it was new.
    pub async fn import_choice(&self, conn: &mut PgConnection, old: &OldChoice)
        -> DeliveryResult<bool>;
    /// Every answer, newest first, with the words shown.
    pub async fn consent_history(&self, conn: &mut PgConnection, who: &Recipient)
        -> DeliveryResult<Vec<ConsentEntry>>;

    /// In the transaction that claims an optional message, after the check.
    pub async fn unsubscribe_link(&self, conn: &mut PgConnection, message: Uuid,
        who: &Recipient, purpose: &str) -> DeliveryResult<UnsubscribeLink>;
    /// For the page. Changes nothing.
    pub async fn read_unsubscribe_link(&self, token: &str)
        -> DeliveryResult<Unsubscribed>;
    /// Only for a `POST` that `one_click` has checked.
    pub async fn unsubscribe(&self, token: &str) -> DeliveryResult<Unsubscribed>;
    pub async fn suppress(&self, conn: &mut PgConnection, stop: &Stop)
        -> DeliveryResult<()>;
    pub async fn import_stop(&self, conn: &mut PgConnection, stop: &Stop,
        stopped_at: DateTime<Utc>) -> DeliveryResult<()>;
    /// For an optional sender.
    pub async fn check_stops(&self, conn: &mut PgConnection, who: &Recipient,
        purpose: &str) -> DeliveryResult<StopCheck>;
    /// Lifts one stop and its copies under other keys.
    pub async fn release(&self, conn: &mut PgConnection, address: &EmailAddress,
        stop: Uuid, by: Uuid, reason: ReleaseReason, proof: Option<&AddressProof>)
        -> DeliveryResult<Released>;
    /// In its own transaction. Answer 503 to an error.
    pub async fn record_event(&self, event: &ProviderEvent)
        -> DeliveryResult<EventResult>;

    pub async fn promote_key(&self, id: &str) -> DeliveryResult<()>;
    pub async fn recover_stops(&self, backup_at: DateTime<Utc>)
        -> DeliveryResult<Recovered>;
    /// Optional mail needs `accepted`: what `recover_stops` could not read.
    pub async fn release_after_restore(&self, conn: &mut PgConnection,
        kind: MessageKind, accepted: Option<&RecoveredStops>)
        -> DeliveryResult<RestoreRelease>; // how many it closed, and whether it finished

    /// The jobs that send, and the task that sweeps every minute.
    pub fn register_jobs(&self, registry: &mut JobRegistry);
    pub fn sweep_task() -> ScheduledTaskDefinition;

    /// What became of these messages, and when. For the warning in contract 063,
    /// and built with its step 4.
    pub async fn message_status(&self, conn: &mut PgConnection, ids: &[Uuid])
        -> DeliveryResult<Vec<MessageStatus>>;

    /// Addresses on this person's own rows. Call before starting an erasure.
    pub async fn subject_addresses(&self, conn: &mut PgConnection, person: Uuid)
        -> DeliveryResult<Vec<EmailAddress>>;
    /// Stops all sending and marks the rows. Must come before `erase`.
    pub async fn start_erasure(&self, conn: &mut PgConnection, id: ErasureId,
        subject: &Subject) -> DeliveryResult<ErasureReceipt>;
    /// Rows about them that were written since join the erasure.
    pub async fn mark_late(&self, conn: &mut PgConnection, id: ErasureId, person: Uuid)
        -> DeliveryResult<()>;
    /// Clears one kind. Again, it clears only rows that joined since.
    pub async fn erase(&self, conn: &mut PgConnection, id: ErasureId,
        kind: EraseKind) -> DeliveryResult<ErasureReceipt>;
    /// `start_erasure`, then `erase` for every kind. `keep_consent_until` is
    /// normally `None`, which deletes consent records now.
    pub async fn forget_person(&self, conn: &mut PgConnection, id: ErasureId,
        subject: &Subject, keep_consent_until: Option<DateTime<Utc>>)
        -> DeliveryResult<Vec<ErasureReceipt>>;
    /// Read only. Everything held, without secrets, tokens or hashes.
    pub async fn export_subject(&self, conn: &mut PgConnection, subject: &Subject)
        -> DeliveryResult<SubjectExport>;
}

/// At least one of the two. Cannot be printed.
pub struct Subject { /* person: Option<Uuid>, addresses: Vec<SubjectAddress> */ }

/// `theirs`: when staff confirmed that this person alone held the address.
/// `None` matches no row that names nobody.
pub struct SubjectAddress { /* address: EmailAddress, theirs: Option<(from, to)> */ }

pub enum EraseKind {
    Messages,
    InApp,
    Stops,
    Consent { keep_until: Option<DateTime<Utc>> }, // None: delete now
    Tokens,
    Throttles,
}
```

Purposes come from the registered list, and each constructor refuses one of the
other kind, so a stored string cannot cross the line either. Job handlers, HTTP
handlers and read functions for admin lists come with the crate. The product
chooses paths and who may use them. The handlers `one_click` and `follow_click` need the
`axum` feature.

**TypeScript:** generated request and reply types only. The unsubscribe page and
preference switches are a button and a list, so there is nothing worth sharing.

### Adapters

`EmailAdapter` gains a `deliver` method that takes exactly one recipient and reports
what happened. The current `send` stays until the closing release. `deliver` never wraps
it, because a failure after handing over must never look like one before. An adapter
without its own `deliver` makes no call and returns `not_ready`. Every adapter must:

| Report or do | Detail |
| --- | --- |
| One of five outcomes | `accepted` with the provider's ID, `refused`, `try_later` with a wait, `not_ready`, `unknown`. Anything unrecognised is `unknown` |
| What it supports | Duplicate refusal and for how long, lookup by our ID, streams, event kinds |
| Carry our message ID | As metadata, a tag or a header that comes back in events |
| Set every header itself | Unsubscribe, stream, tag and duplicate-refusal headers come from Underlay. The product supplies none |
| One call per attempt | No hidden retries or redirects, and a time limit shorter than the lease |
| Keep streams apart | Service and optional use different streams or senders. A missing one stops start-up and never falls back to the other |
| Check that events are genuine | See below |
| Translate events | To `delivered`, `hard_bounce`, `soft_bounce`, `complaint`, `unsubscribed` or `provider_blocked`, with a stable event key |
| List the provider's stops, if it can | With reason and date, for [a restore](#restoring-a-backup) |
| Keep secrets out | No token, address or body in errors, logs or debug output |
| Say what its account is | `test`, `live` or `unknown`, by asking the provider. See [the mail account guard](#mail-account-guard) |

| Adapter | Work |
| --- | --- |
| SMTP | A server that cannot be found or reached in half the call time is `try_later`. Tell permanent from temporary refusals, and a failure before the message was handed over from one after. A timeout once connected is `unknown`. Optional duplicate-refusal header. Resend's signed events |
| SES | Turn off the SDK's retries. Configuration set per stream. Tag for our ID. Signed SNS events |
| Postmark | New, and needed by a product that already sends through it. A working adapter moves in, then gains outcomes, metadata, lookup and events |

**SES events.** Anyone with an AWS account can publish a validly signed message from
their own topic, so a signature alone proves nothing. The signing certificate comes from
an AWS SNS host over HTTPS and its chain is checked. Topics must use `SignatureVersion` 2,
because version 1 signs with SHA-1. `TopicArn` must be one the product
configured, also for a subscription confirmation. Anything else is 401.

**SES's own list.** By default an account's list holds complaints as well as bounces, and
would hold back codes after a newsletter complaint. The service stream's configuration set
suppresses for bounces only, and start-up checks that. An SES adapter without a
configuration set does not start and delivers nothing. A bounce or complaint with subtype
`OnAccountSuppressionList` or `Suppressed` is `provider_blocked`.

**Faults in our own set-up,** such as a sender the provider has not verified, are
`not_ready`, never `refused`, or one bad deploy would fail every queued message. A sender
must be an ASCII address.

**Postmark streams.** Start-up checks that the stream exists, and that service mail uses a
transactional one. On a broadcast stream, unsubscribing would hold back codes.

**Postmark events** are not signed, so the handler needs HTTPS and a secret, compared in
constant time. The event key is the event ID for bounces and complaints. Subscription
changes have none, so their key is built from stream, recipient, time and new state. They
are translated by the reason given: `HardBounce` and `SpamComplaint` are a bounce and a
complaint, never an `unsubscribed` stop that a person could lift. An inactive recipient is
`refused`, reason `provider_blocked`.

On broadcast streams Postmark manages unsubscribing unless the account is approved to use
its own links. Either way its subscription change lands in our consent record. An
unsubscribe that Postmark reports before we do is the same change. When someone
[comes back](#coming-back), Postmark may still block them on that stream until the product
reactivates them there.

### Mail account guard

This stops a test system from mailing real people, and a live one from sending codes
nowhere. The product gives a setting for each provider. Underlay does not guess which
environment it is in. It should be `must_be_test` everywhere outside production, except
for a local mail catcher.

Every credential is checked at start-up, before any worker runs, and again before a
changed one is used:

| Adapter says | `must_be_test` | `must_be_live` | `not_checked` |
| --- | --- | --- | --- |
| `test` | Starts | Fails with `mail_account_test` | Starts |
| `live` | Fails with `mail_account_live` | Starts | Starts |
| `unknown`, an error, a timeout or an unreadable reply | Fails with `mail_account_unchecked` | Starts, with an alert | Starts |

`must_be_live` cannot fail on `unknown`, because SES and SMTP cannot answer, and a
provider fault must not stop codes. The error names the provider and stream, never the
credential. `test` means the provider has confirmed that the account delivers to nobody.
A setting, host name or token prefix is not proof.

`MailStreams::start` makes these checks and is the only way to get streams to deliver
through. The old `send` does not pass through it. Start-up also fails with
`mail_stream_wrong`, `mail_stream_shared`, `mail_sender_shared`, `mail_sender_invalid` or
`mail_checks_differ`. A stream whose settings cannot be read starts with an alert.

| Adapter | Can it prove it? |
| --- | --- |
| Postmark | Yes. The server details give a delivery type: `Sandbox` is `test`, `Live` is `live`, anything else is `unknown`. The adapter moving in at step 1 already does this. Keep it, with its test |
| SES | No, so `unknown`. A sandboxed account still delivers to verified addresses |
| SMTP | No, so `unknown`. A local mail catcher uses `not_checked` |
| No-op | Yes, `test`. It delivers to nobody |

## Three Unlike Apps

All three are invented to test the seam. They are not planned products.

| | Larkfield: evening classes | Harbour Rowing Union: membership body | Brightwell: workplace training |
| --- | --- | --- | --- |
| People | Students, staff | Members, club officers | Staff, and employer contacts with no account |
| Service | Codes, receipts, class changes | Codes | Codes, "your training is overdue" |
| Optional | Offers, reminders to book | Monthly newsletter | Weekly summary for employers |
| Consent rule | `needs_consent` | `allowed_until_stopped` | `allowed_until_stopped` for the summary |
| Provider | SMTP | Postmark, two streams | SES |
| Product check | Is the class still running? | Still a member? | Still overdue? Still employed there? Still the contact? |
| Limits | Quiet hours, once ever, every few days | None | Working hours in the site's time zone, one a week |
| Groups | Campaigns, automations | Newsletters | One per employer per week |
| In-app | Yes | No | No |
| Deletion | One call | One call | By kind: holds `Messages` and `Consent` during a dispute, clears the rest |

What this shaped:

- **People without accounts** mean consent, tokens and throttles can hang on an
  address alone.
- **The check when sending** stops a reminder for training finished an hour ago.
- **One person, two employers** works through the key and throttle key, which
  include the employer. Stopping is per purpose, so it covers both.
- **A shared inbox**, such as an employer's office, holds a stop for each person. One
  person agreeing again does not lift another's. Contacts without accounts share one.
- **A hold on some records** is why deletion works by kind, and why stopping all sending
  comes first.
- **Calling a message "service", or a purpose `allowed_until_stopped`, is a legal
  choice.** Types stop accidents; they do not make the choice right. The review reads the
  list of purposes.

## Settings

| Setting | Default | Limits |
| --- | --- | --- |
| Attempts per message | 4 | Fixed |
| Provider call time | 10 seconds | Fixed. Under half the lease |
| Attempt lease | 60 seconds | Fixed. Longer than the call and the shutdown settle time |
| Service message end | 24 hours | Set for each message. Required for codes |
| Optional message end | 72 hours | 14 days at most |
| Unsubscribe token life | 2 years | 1 year at least |
| Click link life | 90 days | 1 year at most |
| Mail account check | None. The product must choose for each provider | `must_be_test`, `must_be_live` or `not_checked`. [Mail account guard](#mail-account-guard) |
| Lock wait | 5 seconds | Under the provider call time |
| Restore number | 0 | Raised at every [restore](#restoring-a-backup) |
| Keep consent records after deletion | No. They are deleted | A period the product's lawyer asks for, passed as `keep_consent_until` |
| Message and attempt history | Product sets it | 30 days at least. See [old events](#queue) |

Bad settings stop start-up. The address, dedupe and event secrets are
[keys](#keys-deliveryhash_key). The token and click secrets are separate from those and
from each other. The click secret has a current one and older ones that still verify. The
token secret needs no older ones, because tokens are looked up by hash.

## Build Steps

All steps finish before the first product's full launch (Tom, 2026-12-22). Each is one
Underlay change that is safe to adopt alone. Consumers pin the merged commit under
the [temporary commit pin](023-release-and-compatibility-rollout.md#temporary-commit-pin).
One release follows step 6.

**Proof of adoption** starts with a fresh database. Use made-up people and provider
events with their addresses replaced to exercise sending, stops and recovery.

### Steps

| Step | Underlay adds | A product adopts | A product deletes |
| --- | --- | --- | --- |
| 1. Shapes and adapters (built) | `underlay-delivery` with every table, its stored words and the schema check. Key and address hashing, and the read-only key check. Adapter outcomes. Postmark adapter with lookup. Stream checks and the mail account guard | The migration, the guard, and the Postmark adapter if it uses one | Its own provider adapter |
| 2a. Stops and events (built) | Locks, storing first keys, `promote_key` and `remove_key`, purpose list, suppression, checking and translating provider events, applying them, listing the provider's stops. Erasure, `forget_person` and export, for `Messages` and `Stops` | The three secrets, its purpose list, stops, webhook checks, deletion and export | Its webhook checks |
| 2b. Service mail (built) | `queue`, `send_code`, attempts, retry, recovery sweep, SMTP duplicate refusal, restore hold | Codes, receipts, account notices, provider events, and its restore steps | Its service-mail outbox, sending helpers and event handling |
| 3. Consent and unsubscribe (built) | Wording, consent record, tokens, headers, handlers. Erasure and export for `Consent` and `Tokens` | Sign-up and preference choices, unsubscribe, support view | Its token making, consent writes and opt-out writes |
| 4. Campaigns (built) | Groups, cancel, counts, clicks. Clicks join `Messages` in erasure and export | Campaigns and newsletters | Its campaign sender and per-recipient claims |
| 5. Automations and in-app (built) | Quiet hours, throttles, in-app messages. Erasure and export for `InApp` and `Throttles` | Automations and in-app messages, if it has them | Its throttles, leases, in-app delivery and the last of its outbox |
| 6. Clean up (built) | Jobs that [rehash](#keys-deliveryhash_key), delete old messages and expired tokens, and clear the person from a finished erasure. Removes `send` from the adapter trait. Breaking, so the closing release is a minor one | Retention and erasure schedules | Any redundant housekeeping jobs |

Notes:

- **Steps 2 to 5, deletion and export.** A record kind never ships without its erasure
  and export. From step 5 `forget_person` covers every kind; before that, the product
  deleted and exported the rest itself. From step 3, starting an erasure
  also turns withdrawals into stops. Before that, the product adds them with `suppress`,
  naming the erasure.
- **Step 2 and contract 030.** `CodeMailer`, behind the `accounts` feature, gives its
  account flows an `AccountMailer` that calls `send_code` for codes and `queue` for account
  notices.
- **Step 2, campaigns.** Until step 4 they keep their own sender but use the shared
  suppression. Their messages have no row here, so the product keeps matching their
  provider events itself and calls `suppress`. A product with choices in an older
  system imports them before it sends any optional mail.
- **Step 3, optional mail.** The product still sends it. It asks `check_stops`, which now
  answers `no_consent` too, and puts `unsubscribe_link` in the email.
- **Step 3, deletion.** Consent records go with the person unless the product sets a
  period. The stop is written first, so nothing waits on that choice.
- **Step 3, imported consent.** Where the exact words are not known, the record names none,
  or a wording that says so. Nothing is filled in by guesswork. Old opt-outs become
  `withdrawn` records marked `imported`, with their stop.
- **Step 4.** `check_stops` and `unsubscribe_link` stay for optional mail that the product
  sends itself until step 5. Audiences, approval, templates, rendering and admin screens stay in the
  product.
- **Step 5.** Turning a purpose off now covers its in-app messages too, so the product
  checks each purpose's channels first. A build from before this step knows no limits, so
  none may run while automations are queued. Throttle claims keep “once ever” true. Event
  matching and automation settings stay in the product, with its checks behind `check`.
- **Step 6.** Set and schedule [clean-up](#clean-up) and use `deliver` for direct
  sends. The [upgrade guide](../../guides/190-upgrade-compatibility.md#messaging-clean-up)
  lists the app changes.
- The product with the fewest kinds of message adopts each step first.

Steps 2 and 4 carry the most risk: codes let people in, and a campaign mistake
reaches everyone. Ship each alone.

**Watch after each step:** messages by status and purpose, unknown attempts, age of
the oldest queued message, skips by reason, events with no match, and codes sent
against codes used.

## Proof

Existing tests move with the behaviour and keep their assertions. Set-up may change.
An expectation changes only where a rule here differs, such as quiet hours delaying a
message instead of skipping it.

| A product's existing tests for | Step |
| --- | --- |
| Its provider adapter | 1 |
| Outbox claims, retry, recovery, suppression, webhook checks and repeated events | 2 |
| Tokens, one-click unsubscribe, consent changes | 3 |
| Campaign sending, cancelling and interruption | 4 |
| Automation replay, throttles and in-app messages | 5 |

Tests of audiences, approval, rendering, wording and settings stay in the product and
pass at every step.

New tests, in Underlay, on real Postgres with a scripted provider:

- stop the process at every point between queue and final write: at most one call,
  or two only where the provider refuses duplicates
- two workers, a repeated job, a dead-lettered job and a job with no message
- each adapter outcome, from recorded provider replies, including a connection cut
  before, during and after handing over the message
- shutdown during a call, with a late reply
- a code that gets `try_later` or `not_ready`, and a crash between its tries: the row is
  never `queued`, has no job, ends as the table says, and the sweep sends nothing
- consent withdrawn, address changed, person deleted and group cancelled, each
  racing the check
- every event order for one message, repeats, conflicts, and an event that arrives
  before the send is recorded
- a bounce for one message leaves others to that address unchanged
- unsubscribe and complaint do not stop a code; a hard bounce does
- a campaign given a service message does not compile; a stored purpose of the wrong
  kind is refused
- `GET`, `HEAD`, prefetch and a script-running scanner do not unsubscribe; one-click
  works with no cookies and gives no redirect
- an unsubscribe link after an address change, after deletion and after key rotation
- consent rows refuse update and delete; the wording shown can be read back
- quiet hours across midnight and clock changes, and expiry inside them
- throttle kept on unknown and released on refusal
- no code, body, token or address in job rows, logs, errors or debug output
- the kinds table, row by row, and mailing the same address afterwards
- each kind held alone, and each cleared alone, in every order: nothing sends, no stop
  is lost and no address comes back
- a `withdrawn` answer with no stop, for an `allowed_until_stopped` purpose: clearing
  `Consent` still leaves that address stopped
- an erasure started while a message is being queued, checked, sent or retried
- every erasure call repeated, run twice at once, and rolled back then repeated; a
  repeat leaves a returning contact at the same address alone
- receipts match the rows changed, and hold no address, person, hash or token
- `forget_person` leaves the same rows as the separate calls
- two people at one address: deleting or exporting one does not touch or show the other
- clean-up leaves held rows, and works again once their kind is cleared
- a late bounce, complaint or unsubscribe for an erased or held message puts no address
  back
- export finds rows by person, address and hash alone, including under an old key
- every column in the `delivery` schema is either exported or on a short list with a
  reason, and every table with personal data belongs to a kind or is an erasure table, so a
  new one cannot be missed
- the mail account guard: every cell of its table; the error holds no credential. For
  Postmark, from recorded server details
- an adapter without its own `deliver` makes no call
- with no keep date, no consent row is left and every stop still blocks
- with a keep date, the row is cleared, goes on that date, and does not answer for a new
  contact with no account
- a stop made under an old hash key still blocks, and is not added twice
- keys: a missing, changed or reused secret stops start-up; a process without a promoted
  key sends nothing; two processes queue one message during `promote_key` and one is
  stored; a named key cannot be removed; both spellings of an international domain match
- two people at one address each withdraw; one agrees again, is deleted or has `Stops`
  cleared, and the other's stop still blocks
- consent for a contact without proof, or with proof older than the stop, records nothing
  and lifts nothing; public replies are identical
- coming back: works with a newer proof; not with an older one, an import, a staff action,
  a stop on `optional`, a complaint, or a late unsubscribe after agreeing; another person
  at that address stays stopped; replies are identical
- a historical choice imported after a newer live one changes nothing, importing twice adds nothing,
  and a clock set back does not reorder choices
- a group cancelled between two parts of its queueing, against a part, and during a call
  that ends in `try_later`
- a worker killed after a list is saved and between two parts: everyone gets one
- a worker killed in each kind of job, a killed test of a paused stream, a killed sweep under
  the scheduler, and a slow worker that comes back
- two groups handed over at once
- a contact deleted with no time given, however their entry ends: no row, callback or list
  names them
- the same for a message that is `queued`, waits for another try, or is in a call when they are
  deleted, and for a code between two tries
- a list being saved against an erasure, in both orders, for an account and a contact, and a
  part against an erasure
- a code to someone on a list of 20,000 while it is being saved
- a restore from before, during and after the queueing of a list, with its group cancelled or
  expired before the release
- a group whose entries cannot be ended, beside one that sends
- a queued event older than 30 days, and one with a time in the future
- every pair of calls in [Locks](#locks), run against each other in both orders for one
  person, two people at one address and a contact: no deadlock reaches a code, nothing sends
  after a committed stop or erasure, and no withdrawal is lost. Repeatable read is refused
- `promote_key` during a check, `queue`, a consent change and an erasure for one person, and
  during `lock_recipients` followed by `queue`: only `promote_key` ever gives up
- a send to one spelling of an international domain against a bounce for the other
- a process paused between its commit and its call, past the lease
- purposes: renamed, loosened, dropped and retired, with stops in place, and an older build
  put back
- a stop with an unknown scope or reason
- a stop on everything after an address change, by email and in the app; lifting it beside every
  other kind of stop; old and new answers after the lift; a lift against a new stop, at the same
  address and another; and an older stop imported after it
- a link for a purpose that has become service mail
- a forged event from another SNS topic, and a subscription confirmation for one
- a provider holding a code because of its own list adds no stop
- an unmatched unsubscribe, and a subscription change for each reason
- an in-app message for a purpose turned off by email
- the unsubscribe link pressed, consent given again, and the same link pressed again;
  one-click in both encodings
- a throttled message retried against its own claim
- a click on an old email after `Messages` is cleared
- a public handler takes the same time for known, unknown and stopped addresses
- a restore: nothing sends before release; queued messages end `unknown`; a replayed event
  is refused, also when it meets the release; provider stops come back; a stop lifted before
  the backup does not
- each database `CHECK` and unique index refuses the row it exists for
- an empty database can queue and send its first message without a restore marker
- the three apps above as test products

## Security and Privacy Review

| Attack or failure | Stopped by |
| --- | --- |
| Signing up someone else's address, or undoing their stop | [Proof of the address](#consent-change) |
| Losing one person's stop at a shared inbox | [An owner for each stop](#suppression-deliverysuppression) |
| Mailing someone who refused everything, at a new address | [Their own stop follows them](#suppression-deliverysuppression) |
| Lifting someone's stop for them, or restarting old mail with it | [Only they lift it, and it starts nothing](#lifting-a-stop-on-everything) |
| Old stops turned off by a lost or changed key | [Start-up and per-call key checks](#keys-deliveryhash_key) |
| Reading who was mailed from "forgotten" rows | Keyed hashes for the dedupe key, event key and content |
| An imported choice or stop overriding newer history | [The current answer](#consent-deliveryconsent_wording-and-deliveryconsent_record), import keys and release times |
| Renaming or loosening a purpose to restart mail | [The stored purpose list](#purposes-deliverypurpose) |
| Sending the rest of a cancelled campaign | [The stored group](#campaigns-automations-and-in-app-messages) |
| Mailing, or keeping, someone who is deleted while a campaign's list, or an "address taken" notice, is saved | [The list lock](#locks) |
| Deadlock, or a decision made on data read before a stop | [Locks](#locks) |
| Content that adds recipients or changes stream | [One recipient, and no product headers](#adapters) |
| A forged event blocking someone's codes | [Genuine events only](#adapters) |
| A newsletter complaint blocking codes | Scope `optional`, and [the provider's own list](#bounce-and-complaint) |
| A paused process sending hours later | [The check before connecting](#send-and-retry) |
| Finding who has an account | [Same public path and reply](#code-messages) |
| An old account overriding a new holder's stop | [Coming back](#coming-back) needs a newer proof |
| A test account in production, or a live one in test | [Mail account guard](#mail-account-guard) |
| A restored backup sending again | [Restoring a backup](#restoring-a-backup) |

A reviewer who did not write the code does both parts. Findings are fixed or accepted
by Tom. A serious finding stops the next step.

**Review A, before step 1 is merged.** Every table with its nulls, keys, indexes and
checks; consent evidence; the three keys and what each hash gives away; the purpose list;
the seam and the mail account guard. For deletion: the kinds, what must go together, holds,
receipts, repeats and coming back. For export: whose rows are returned and what is left out.
The same reviewer then reads step 2's change before it is merged: the check and attempt
transaction, the lock order in every call, changing a key, the restore hold, and the first
erasure and export code.

**Review B, after step 5 and before step 6 and full launch.** On the local stack:

- sending twice, sending after a stop, and passing a campaign off as service mail
- forged, repeated and reordered provider events
- unsubscribe and click links: guessing, forging, scanners, open redirects, limits
- codes and personal data in tables, job rows, logs, errors and backups
- secrets, changing them, and what a stolen one gives away
- finding out who has an account from replies, timing or suppression
- header and template injection from names and other inputs
- who can release a stop, read a person's messages or start a campaign
- each product's purposes: is each one service or optional, are its rule and channels
  lawful, and are its renames and loosenings right?
- consent wording and evidence for each place it is asked, and proof for contacts
- imported consent and stops keep their dates and scope, respect later history and
  commit with the product's transaction
- a restore from a backup, following the product's own steps
- deletion, holds, receipts, retention, coming back, and what the provider keeps
- export: nothing missing, nobody else's data, no secrets, and who can run it

Out of scope: the providers themselves, the hosting platform and the later privacy
design.

### Review B: done

Done on 2026-12-24, by a reviewer who wrote none of steps 1 to 5. Each item was tried on real
Postgres with the scripted provider, with two workers and a real backup and restore. No serious
finding is open.

**Fixed:**

- A worker killed in the middle of a job left it `running` for good. A killed sweep stopped every
  later one, a receipt waited until it expired, and a paused stream stayed paused. See [When a
  worker is killed](#when-a-worker-is-killed).
- Someone who refused all optional mail was mailed again after they changed address. Their stop
  now follows them.
- Nobody could lift that stop. Now [only they can](#lifting-a-stop-on-everything).
- After an erasure that gave no time, a deleted contact's address stayed on their entry in a
  campaign's list, and was still returned.
- After such an erasure, a contact was still sent what was already `queued` or waiting for
  another try. It is now [cancelled and cleared](#while-a-kind-is-held).
- Turning a purpose off, which needs no proof, told whoever asked if a contact's address had a
  stop on all optional mail.
- An unsubscribe link for a purpose that had become service mail answered 503, which asks a mail
  provider to try again. It now answers 410.

**Accepted:**

- `queue_group` given one person twice, first with an address that cannot be used, counts them as
  unusable. They get nothing.
- A code that an event settles between two tries reports `NotSent`, though it may have arrived.

**Left to the product:** who may release a stop, run an export or start a campaign, with an audit
row for each; whether each purpose is service or optional, its rule and its channels; and the words
people are shown.
