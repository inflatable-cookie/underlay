# Contract: Privacy Requests, Retention and Audit

Status: decided 2026-12-23, not built. [Build steps](#build-steps) gives the
order. Until a step lands, products keep running their own.
Owner: repo maintainers
Depends on: `021-database-migration-and-schema-workflow.md`,
`023-release-and-compatibility-rollout.md`,
`030-auth-and-session-systems.md`, `060-jobs-events-and-operator-systems.md`,
`061-message-delivery-and-consent.md`, `062-payment-event-intake.md`

## Purpose

Answer "send me my data" and "delete my data", delete records when their time is up,
keep what the law requires, and be able to prove what was done.

Underlay owns this under the
[Who owns what](../architecture/product-guardrails.md#who-owns-what) ruling. It uses the
job queue and audit log in [contract 060](060-jobs-events-and-operator-systems.md) and
the file store Underlay already has. What each product adopts, deletes and must watch
for is planned with that product, not in this public file.

## Words Used Here

| Word | Meaning |
| --- | --- |
| Class | One sort of personal data with one rule, such as "course answers" |
| Register | The full list of classes, tables and columns |
| Part | The code that owns some classes: Underlay's sign-in, messages or payments, a shared library, or the product |
| Request | One person asking for a copy or a deletion |
| Start | The moment a deletion can no longer be undone |
| Hold | An order to stop deleting one class for a stated reason |
| Shell | An account row with nothing left in it but its ID, status and dates |
| Marker | A keyed hash that lets an import recognise someone who was deleted |
| Outside log | A list of deletions kept away from the database, for use after a restore |

## Rules

1. **Registered or refused.** A table or column nobody has classified fails the build.
2. **Each part clears its own columns.** Nothing here writes SQL against another part's.
3. **Stop, then clear.** Nothing is deleted until the person can no longer be sent
   anything, charged or graded.
4. **Decide under the lock.** Holds, approval and state are read again in the transaction
   that deletes.
5. **Proof commits with the deletion.** A step and its receipt are one transaction.
6. **Written down outside first.** No row is cleared until the outside log has the
   deletion.
7. **A hold stops one class.** Everything else carries on.
8. **Old news never wins.** No import, late event or restored backup brings someone back.
9. **Nothing is called anonymous** while anything held here or at a provider can still
   lead to the person.
10. **Unknown means stop.** An unknown class, missing key or undated row is reported,
    never counted as "nothing to delete".

## Stored Shapes

These are the hardest to change after launch, so they come first. They live in a
`privacy` schema, beside any tables a product already has there. The
[growth rules in contract 030](030-auth-and-session-systems.md#stored-shapes) apply.

Times are `TIMESTAMPTZ`. Every table has `id UUID` as its primary key unless a row says
otherwise, and a `created_at` of now. Text lists are checked in Rust, except where a
`CHECK` is named. Person and staff IDs have no foreign key, because the account is
another part's.

### Request: `privacy.request`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `kind` | `TEXT` | No | `CHECK`: `export`, `deletion` |
| `person_id` | `UUID` | Yes | Null for someone with no account |
| `known_as` | `JSONB` | Yes | Addresses proved to be theirs, and IDs from older systems |
| `asked_by` | `TEXT` | No | `person`, `staff`, `schedule` |
| `state` | `TEXT` | No | See [the flows](#flows) |
| `version` | `INTEGER` | No | Default 0. Goes up with each change. Staff actions send `If-Match` |
| `received_at`, `due_at` | time | No | |
| `checked_at`, `check_method` | time, `TEXT` | Yes | How identity was proved, never a copy of a document |
| `approved_at`, `start_after` | time | Yes | `start_after` ends the cooling-off |
| `erasure_id` | `UUID` | Yes | Random. Set at approval of a deletion. Unique |
| `started_at`, `logged_at` | time | Yes | `logged_at` is when the outside log confirmed it |
| `closed_at`, `close_reason` | time, `TEXT` | Yes | Reason is a code from the product's list |
| `subject_cleared_at` | time | Yes | When the two subject columns were emptied: at the end of a deletion. An export or a refused request keeps them until that person is deleted, or for 30 days if they have no account |

- `CHECK`: `subject_cleared_at` is set exactly when `person_id` and `known_as` are both
  null. `erasure_id` only on a deletion. `logged_at` needs `started_at`, which needs
  `approved_at`, which needs `checked_at`. `closed_at` and `close_reason` go together.
- Unique: `(person_id, kind)` where `closed_at` is null. Someone with no account can have
  two open requests; the second repeats work and harms nothing.
- Indexes: `person_id`; `due_at` where `closed_at` is null.

There is no free-text box. Staff notes about a request are personal data nobody would
find again. A product that needs them links its own case by number.

### Step: `privacy.step`

One row per class in a request. Primary key: `(request_id, class)`.

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `request_id` | `UUID` | No | Foreign key, `ON DELETE CASCADE` |
| `class` | `TEXT` | No | |
| `position` | `INTEGER` | No | From the register when identity was checked |
| `outside_ids` | `JSONB` | Yes | IDs a [provider step](#copies-elsewhere) needs after the product's rows are gone. Saved in the start. `CHECK`: null once `done` |
| `state` | `TEXT` | No | `waiting`, `needs_look`, `held`, `done` |
| `look_result`, `looked_by`, `looked_at` | `TEXT`, `UUID`, time | Yes | All or none, by `CHECK` |
| `attempts`, `last_error` | `INTEGER`, `TEXT` | No; yes | An error code, never the message |
| `done_at` | time | Yes | `CHECK`: set exactly when `done` |

`held` is there to be shown. Whether a hold applies is always read from
`privacy.hold`.

### Hold: `privacy.hold`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `class` | `TEXT` | No | One. A case over three classes is three holds |
| `scope` | `TEXT` | No | `CHECK`: `class`, `person`, `record` |
| `person_id`, `record_id` | `UUID`, `TEXT` | Yes | Who or what is held. `CHECK`: a live hold has the one its scope needs |
| `reason` | `TEXT` | No | A code from the product's list |
| `case_ref` | `TEXT` | Yes | The product's case number |
| `ends_on`, `review_on` | `DATE` | Yes | `CHECK`: at least one. A hold ends on a date, or waits for a decision and is reviewed |
| `placed_by`, `placed_at` | `UUID`, time | No | |
| `ended_by`, `ended_at`, `end_reason` | `UUID`, time, `TEXT` | Yes | `ended_by` is null if the date ended it |

Index: `class` where `ended_at` is null. A passed `review_on` alerts and keeps the hold.

### Scheduled run: `privacy.schedule_run`

One row per class per run: `class TEXT`, `cutoff` time, `period TEXT`, `dry_run BOOLEAN`,
`started_at`, `finished_at` (null while running), `result TEXT` (null while running:
`done`, `held`, `too_many`, `failed`), and `BIGINT` counts `found`, `deleted`, `held`,
`undated`. All others not null. It names no person or row. Index: `(class, started_at)`.

### Receipt: `privacy.receipt`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `request_id` | `UUID` | No | Foreign key, `ON DELETE CASCADE` |
| `erasure_id` | `UUID` | Yes | Null for payments |
| `class` | `TEXT` | No | |
| `action` | `TEXT` | No | `deleted`, `blanked`, `kept`, `nothing` |
| `kept_reason` | `TEXT` | Yes | `CHECK`: set exactly when `kept` |
| `tables` | `JSONB` | No | Per table: how many, and the IDs of rows that still exist |
| `register_hash` | `BYTEA` | No | Which version of the rules ran |

Index: `request_id`. A receipt from [contract 061](061-message-delivery-and-consent.md#receipt)
is stored as given. No receipt holds an address, name, person ID, hash or text.

**Payments keep counts only.** The request still names the person while other classes finish,
so a payment's row ID or erasure ID beside it would keep the link that was just cleared. Each
call to [`forget_person`](062-payment-event-intake.md#personal-data-and-deleting-a-person)
therefore gets a new random ID, used for nothing else and not stored in this schema.
The times of the two records still match, so someone with the whole database could guess. That
ends when the person is cleared from the request.

### Files: `privacy.export_file` and `privacy.file_removal`

| Table | Columns |
| --- | --- |
| `export_file` | `request_id UUID` (foreign key, unique where `deleted_at` is null), `storage_key TEXT` (random, unique, saved before the upload), `sha256 BYTEA` and `bytes BIGINT` (null until built), `ready_at`, `expires_at`, `deleted_at` times (null) |
| `file_removal` | `storage_key TEXT` (primary key), `request_id UUID` (null for a scheduled run), `attempts INTEGER` |

A deletion that drops a row naming a stored file adds the file to `file_removal` in the
same transaction. A job deletes the file, then the row, once storage confirms. So a file
is never left behind with nothing pointing at it.

### Markers and keys: `privacy.marker` and `privacy.hash_key`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `source` | `TEXT` | No | Which import it guards |
| `use` | `TEXT` | No | `address` or `old_id` |
| `recipe` | `TEXT` | No | `v1`, or the name of an older app's hash, applied before ours |
| `key_id`, `hash` | `TEXT`, `BYTEA` | No | Key is a foreign key. Unique with `source`, `use` and `recipe` |

- **Who can read it.** Someone with only the database learns nothing, even about small
  numbers such as old account IDs. Someone with an address and our key can test that
  address. That is the job, so a marker is still personal data and is in the register.
- **It names no erasure and no person,** so it cannot join an old ID to a receipt.
- `hash_key` has the shape, start-up check, two-deploy change and removal rules of
  [`delivery.hash_key`](061-message-delivery-and-consent.md#keys-deliveryhash_key), and
  shares its code. The secrets are its own: `marker` and `log`. A missing or wrong key
  stops start-up, and every lookup tries every key.
- **An older app's markers** are kept by hashing the old hash with our key. The old
  recipe and any key it used stay in settings while such a marker exists.
- **A marker goes** when its import is switched off for good. A product that imports
  from nowhere has none.

### Restore mark: `privacy.restore_mark`

One row: `number INTEGER` and `ready_at`. The migration adds it at 0, never from settings, so
a backup older than this table still counts as restored. See [Restoring a backup](#restoring-a-backup).

### What is left after a deletion

| Record | Still says | Kept for |
| --- | --- | --- |
| Request, steps, receipts | That a deletion happened, when, under which rules, with what result. No person | The [proof period](../questions.md#q-011--how-long-do-we-keep-proof-of-privacy-requests) after it closes |
| Audit rows | Staff ID, action, request ID. What the person did themselves says `person`, with no ID | The product's audit period |
| Hold | Its person is cleared when both the hold and the deletion have ended | The proof period |
| Scheduled run | Counts | The proof period |
| Marker | A keyed hash | As long as its import exists |
| Outside log | Person ID, addresses, old IDs, sealed | As long as the oldest backup, plus 7 days |
| Shell | Account ID, status, dates | Until no kept record needs it |
| Stops, consent evidence | See [061](061-message-delivery-and-consent.md#kinds) | See 061 |
| Payment records | Amounts, dates and Stripe IDs. **Not anonymous:** those IDs [lead to a person at Stripe](#stripe) | See [062](062-payment-event-intake.md#personal-data-and-deleting-a-person) |

Until the outside log entry and the erasure rows in 061 expire, an operator with access to
both could work out whose receipt is whose. We say so rather than claim otherwise.

## The Register

Each part lists its classes. The product adds them all together at start-up.

| Each class states | Choices |
| --- | --- |
| Tables, and how a row leads to a person | Every column by name, with a [type](#column-types) |
| On deletion | `Delete`. `Blank` named columns and keep the row. `Keep`, with a reason shown to the person |
| Time limit | A period and the column it counts from, or a stated reason for having none |
| Export | Which columns, or a reason to leave them out |
| Order | Which classes must go before it |
| Look | Whether a person must read it first |

**A shared library above Underlay registers the same way.** One that holds learner
records lists its own classes and brings its own code. The product sets the periods.

### Columns on another part's table

A product may add columns to a table Underlay owns, such as a staff number on `auth.users`.
**Every column belongs to one part. The part whose migration makes the table owns its rows,
and only that part deletes them.** The product lists the columns it added:

| The owner's rule for the row | The product's columns |
| --- | --- |
| Kept and blanked, as `auth.users` is | A class of the product's own. It exports them, and blanks them to null or their default before the account class runs. It can be held or kept by itself |
| Deleted, as `auth.session` is | Join the owner's class. The product gives only their type and whether they are exported. They go with the row, and a hold on the class holds them too |

### Column types

| Type | Meaning |
| --- | --- |
| `Person`, `Personal` | Leads to a person, or is about them |
| `OwnText` | Free text the person typed |
| `OthersText` | Text that may name someone else |
| `File` | A storage key |
| `Secret` | Personal, never exported |
| `Json` | Its keys are listed, each with a type. An unlisted key counts as `OthersText` |
| `Plain` | Not personal |

### The check

It compares the register with the real database, in the product's tests and at start-up.
It fails if:

- a table or column is not listed. This includes tables with nothing personal in them, so
  a new `email` column on a price table is caught
- a listed table or column is gone
- a class has no rule for deletion, time or export
- a `Keep` has no time limit. Keeping something for ever needs a stated reason
- a class that can delete a row, on request or by time, has a foreign key that would then
  delete rows of another class. The database would delete held rows without asking
- the order has a loop, two parts claim one column, or two parts claim a table's rows

**Cascades from `auth.users` pass,** because the account class only ever blanks that row. So
its child tables keep their `ON DELETE CASCADE` and can be classes of their own. The one call
that does delete the row, [`remove_shell`](030-auth-and-session-systems.md#forgetting-and-exporting-an-account),
refuses while anything still points at it, so there is nothing left to cascade to. A cascade
inside one class, such as `auth.credential` to `auth.totp_credential`, passes too.

A command writes the first draft from the database with everything marked `Unsorted`,
which fails until someone decides. It guesses nothing. The check can see a column's
name, not its contents, so whoever adds one answers for its type. The review reads the
list.

### What Underlay registers

| Part | Classes | Clear and export |
| --- | --- | --- |
| Sign-in | Account: `users`. Sign-in methods: `credential`, `totp_credential`. Sign-in records: the other `auth` tables | [Contract 030](030-auth-and-session-systems.md#forgetting-and-exporting-an-account) |
| Profile | `account.user_profile` | This crate |
| Messages | One per [kind](061-message-delivery-and-consent.md#kinds) | `start_erasure`, `erase`, `export_subject` |
| Payments | Payment link | `forget_person`, `export_person` |
| Jobs, events, errors | `platform` rows | By time only. A job or event carries IDs, never names, addresses or text |
| Audit | The product's audit table | IP and the person's own details blanked. The row stays for its period |
| This crate | Requests, holds, markers, files | As above |

If a product's old jobs or events do carry personal data, it registers them as its own
class with a time limit of days until they are fixed.

## Locks

1. The account, and what [contract 030](030-auth-and-session-systems.md#lock-order) locks
   after it. Several in ID order.
2. The request, then its steps.
3. Class locks, in name order.
4. Marker locks.
5. One part's own locks, in that part's order.
6. The product's rows.

- **One part per transaction.** Contracts 061 and 062 each have their own order after the
  account. Clearing them in separate transactions means they never have to agree. The one
  exception is the start. It calls sign-in, then this crate, then messages, then the
  product, which follows the order above. It never locks a payment row.
- **The class lock** is a transaction-level advisory lock. Anything that deletes takes it
  shared, then reads the holds. Placing or ending a hold takes it exclusively. So a hold
  that has been saved stops every later delete, and no delete is working from an older
  list. A person placing a hold waits up to 5 seconds, then gets `privacy.busy`.
- **The marker lock** is an advisory lock on the value being hashed. The start takes it
  exclusively and an import shared.
- **Read committed only,** for the reason [contract
  061](061-message-delivery-and-consent.md#locks) gives. Anything else is refused.
  An export is the exception: it changes no personal data and reads one moment.
- **No call to anyone outside** happens while a lock is held.
- Scheduled deletion skips rows that are locked and finds them next time. It never locks an
  account or request. If a part's clean-up opens its own transactions, as payments does, a
  second connection holds the class lock while it runs.

### Late writers

A job, webhook or slow request may try to add a row for someone just deleted. Two things
stop it:

1. **`still_here`.** Code that writes about a person outside a live session calls it first,
   in the same transaction. It takes a shared lock on the account and refuses with
   `privacy.person_gone` if it is closed. Code that will change the account calls
   `lock_accounts` instead, since two shared locks that both want more would deadlock.
2. **The recount.** Before a deletion finishes, every class is counted again, after longer
   than any job or request can run. Anything found is cleared. This is what makes it safe
   when a writer forgot the first, and for people with no account to lock.

A payment hook runs too late in its order to lock an account, so it relies on the recount.

## Flows

One job moves each request along. It carries only the request ID. An hourly sweep finds
requests with work left and no job.

| State | Next |
| --- | --- |
| `received` | `checked`, `refused`, `withdrawn` |
| `checked` | `approved`, `refused`, `withdrawn` |
| `approved` | `running`, `withdrawn`, or `refused` if something changed |
| `running` | `done`, or `held` when only held classes are left |
| `held` | `running` when a hold ends |
| `done`, `refused`, `withdrawn` | Final |

Every change is written to the audit log in the same transaction. A repeat of the same
action returns the current state. A stale `If-Match` gets the product's usual 412.

### Ask

| | |
| --- | --- |
| Who | The person, staff for someone who wrote in, or the [schedule](#timed-deletion) |
| Reply | A reference. Anyone holding it sees the state and dates only, so it works after the account is gone |
| Refusals | `privacy.already_asked` with the open request |
| Crash | Nothing saved, or saved and picked up |

A job adds the request to the outside log, then sends "we have your request" with the
reference. In that order, a restore cannot lose a request we said we had.

### Check who is asking

| Who | Proof |
| --- | --- |
| Signed in | An [action proof](030-auth-and-session-systems.md#flow-one-time-codes) for `product.privacy_export` or `product.privacy_deletion`. The request goes straight to `checked` |
| Cannot sign in | Account recovery first. If that fails, staff check and record the method |
| No account | Staff check that they control the address |
| Someone acting for them | Staff check both people and the authority |

No identity document is stored. An address counts as theirs only if they proved it.
Others that [`subject_addresses`](061-message-delivery-and-consent.md#whose-rows) finds are
shown to staff, because one may be a typing mistake that belongs to a stranger.

### Approve

The steps are written once identity is checked. Staff then see a plan: each class, how many
rows, what happens to it and why. Seeing it is audited. Approving sets the erasure ID.

- **The product says who approves:** nobody, one person, or someone other than whoever
  entered it. With `nobody`, a request that needs no look goes straight on.
- **A look** is asked for here. See [Free text](#free-text).
- **Cooling-off.** A deletion waits [7 days](../questions.md#q-009--how-long-can-someone-change-their-mind-about-deletion)
  by default. The person is told, and can withdraw by signing in. This is the defence
  against someone else asking from a stolen session.

| Refusals | When |
| --- | --- |
| `privacy.not_checked` | Identity is not proved |
| `privacy.needs_look` | A class still needs reading |
| `privacy.unknown_class` | The register has changed since the steps were written. Staff make a new plan |

### Refuse or withdraw

Possible until the start. The reason is a code, and the product owns the wording,
including how to complain to the regulator. Nothing has been touched, so there is nothing
to undo. After the start both are refused with `privacy.started`.

Refusing one class is a `Keep` in the register. Refusing a whole request is for "we could
not tell who you are" or "ask your employer".

### Export

1. In one repeatable-read, read-only transaction, every part writes its rows for the
   person. So it all comes from one moment.
2. It streams to a private file under a key saved beforehand: a ZIP with JSON, and a page a
   person can read. That page lists every class: included, empty, or left out and why.
3. The request is `done` when the file is ready, and the person is told, with no link in
   the mail.

| | |
| --- | --- |
| Who can fetch | The person, signed in, with a fresh action proof. For someone with no account, one named staff member |
| How | Through the app, `private, no-store`. If the store gives links, one that lasts at most 5 minutes |
| How long | 7 days, then deleted. A new request makes a new file |
| Where | Private storage with no public address, encrypted, and not in the general backup |
| Recorded | Each build, fetch and deletion |
| Refusals | `privacy.file_gone`, `auth.recent_sign_in_required` |
| Crash | The half-made file goes to `file_removal` and it is built again |

Only columns the register lists are written. A new column cannot leak by being
forgotten, because the check fails first. `Secret` columns never appear. Provider copies
are named with what they hold, not fetched.

A deletion cannot start while an export is unfinished: the person gets their copy, or
withdraws it. Starting a deletion deletes any export file.

### Delete

**Before the first delete.** The job checks everything below. If all is well, it asks each
part to get ready, outside any lock: for payments, the product cancels subscriptions and
closes open checkouts at Stripe. Then it locks the account and request and checks it all
again:

| Checked | If not |
| --- | --- |
| Approved, cooling-off over, not withdrawn | Stops |
| The account, and every address, still belong to this person | `privacy.subject_changed`. Staff look again |
| No other account uses one of the addresses | `privacy.address_in_use`. Staff decide |
| The register matches the database | `privacy.unknown_class` |
| Every key is present | `privacy.key_missing` |
| No export is unfinished | Waits |
| The parts say they are ready | Tries again, and alerts after a day |

**The start** is one transaction, in this order:

1. Close the account: status `deleted`, version raised, sessions and codes ended.
2. Mark the request `running`, and write the markers.
3. `start_erasure` for messages, so nothing sends.
4. The product's `stop` step: cancel grading, bookings, invitations and jobs waiting for
   this person, and save the IDs that provider steps will need.

From here it cannot be undone, but no data has been deleted.

**The outside log.** The job then writes the deletion to it and saves `logged_at`. Every
clearing transaction refuses to run without that.

**Clearing** goes in this order. Each class is one transaction: lock, read the holds, clear,
save the receipt, mark the step `done`.

| Order | What | Why here |
| --- | --- | --- |
| 1 | Payments. Get ready again first, in case a checkout finished during the start. `payments.subscription_live` means try again | A late payment event then finds no person to give access to |
| 2 | Product and library classes, in the register's order | Children before the rows they hang on |
| 3 | Messages, by kind | |
| 4 | The account, down to its shell | Everything before it finds the person by it |
| Any time after the log | [Copies elsewhere](#copies-elsewhere) and files | They use saved IDs, so a provider that is down holds up nothing else |

A held class is skipped, and the rest carry on. A hold on one record leaves only that
record: the step stays `held`, and clearing the rest adds a receipt now and another later.
A part that cannot leave out one record holds the whole class for that person. Only a hold
on the account class keeps the address in use.

**Finish.** After the settling time, every class is counted again. Leftovers are cleared
with a second receipt. When
nothing is left and no class is held, the person is cleared from the request and it is
`done`.

| Crash | What happens |
| --- | --- |
| Before the start commits | Nothing changed. A subscription may already be cancelled, so the person is told that when they ask |
| After the start, before the log is confirmed | It is written again under a new name. Two entries for one deletion are harmless. Nothing was cleared yet |
| Between two classes | Continues at the first step not `done` |
| During one class | It rolls back whole, with its receipt |
| After clearing, before a provider answers | The step repeats. "Already gone" counts as success |
| The same class fails 5 times | Alerts, keeps trying and stays `running`. Classes that must come after it wait. Nothing is sent meanwhile. A subscription found still live alerts at once, not after 5 |

There is no last "you have been deleted" email: by then we have no address. The message
sent at approval gives the reference and the date.

### Hold and release

- `place_hold` names a class, a reason, and an end or review date. It works at any time,
  before or during a deletion, but cannot bring back what is gone. It says if the class was
  already cleared.
- `end_hold`, or its end date, wakes each deletion waiting on it. The next scheduled run
  takes the rest.
- A held class is not used for anything else. Its rows wait, and nobody is sent, charged
  or graded from them.
- The person is told that something is kept and why, unless the product marks the reason
  as one the law forbids saying.
- A part that deletes old rows only for everyone at once, such as payments, pauses that for
  the whole class while any hold on it is live.

Refusals: `privacy.hold_needs_end`, `privacy.unknown_reason`, `privacy.busy`. Both changes
also go in the outside log.

### Timed deletion

Runs daily, one class at a time in the register's order.

1. Read the database time once. Work out the cutoff in calendar months or days. Delete only
   what is strictly older.
2. For each batch of 500: take the class lock, read the holds, delete, commit.
3. Save the counts.

| | |
| --- | --- |
| Dry run | The same query, deleting nothing. Always first for a new class or a shorter period |
| Undated row | Never deleted. Counted and alerted |
| Too many | A run that finds over 500 rows and over 10% of the class stops with `too_many` until someone confirms. A wrong period then does little harm |
| Order that matters | A class may bring its own code. Marking results go before the tasks they came from, those before the answers, and those before the attempt. A summary is not rebuilt from half of it |
| Text stored twice | Both copies are blanked in one transaction. If one is missing or they do not match, neither is touched and it alerts |
| Shells | Removed with `remove_shell` once every class counts nothing for that person, kept records included |
| Whole people | "Delete members two years after they leave" makes one deletion request each, with `asked_by` set to `schedule`. Identity counts as checked by the schedule. The rest of the path is the same, with the same stops and proof |
| Other clean-up | 061 and 062 keep their own clean-up code and periods. This run calls it, so there is one schedule and one place for holds |
| Crash | The next run carries on. Deleting old rows twice is harmless |

A period is a limit, not a promise to keep something that long.

## Free Text

Nobody can reliably find names in text by machine, so nothing here tries.

| Text | On deletion | In an export |
| --- | --- | --- |
| What they wrote for themselves: answers, notes | Deleted with its row, in every copy. Where the row must stay, the text is blanked | Included |
| What others wrote about them: feedback, comments | Deleted with its row | Included. The writer is shown by role |
| What they wrote where others are named: messages, reports | Someone looks: delete, blank, or place a hold | Someone looks first. What they do not pass is left out, and the page says so |
| What someone else's record says about them: an incident report | Cannot be found from their ID. The product lists likely records and someone looks | Same |
| Text given to a machine: marking prompts, error messages | Not stored, or stored for days | Named, not included |

- Unlinking text from its writer is not deletion. It can still name them.
- A look records who, when and which choice. It never copies the text.
- Totals worked out from many people may stay if no small group can be picked out. The
  product sets that number.

## Copies Elsewhere

Each is a class with its own step and receipt. The product makes the call; Underlay
runs, retries and records it.

| Where | What to do |
| --- | --- |
| Stripe | [Below](#stripe) |
| Mail provider | Its message history expires on its own setting, which the product sets as short as it can. Its list of blocked addresses stays, or mail could restart |
| File store | Delete every version. Old versions must expire no later than backups do |
| Error tracking, analytics, AI services | Send no names or text. Otherwise delete through their own call, or let it expire within days and say so |
| Backups | Not edited. They age out, and a restore [deletes again](#restoring-a-backup) |

### Stripe

What we keep after a deletion is a payment's amounts, dates, status and Stripe IDs, because
[financial records must be kept](062-payment-event-intake.md#personal-data-and-deleting-a-person).
Anyone with access to our Stripe account can go from those IDs to a name, email and card
details. So the records are unlinked, not anonymous, and the privacy notice says so.

1. **Before the start:** cancel subscriptions and expire open checkouts.
2. **At the Stripe step:** [delete the Stripe customer](https://docs.stripe.com/api/customers/delete).
   That removes saved cards and stops new charges. The payments, and what was typed at
   checkout, remain at Stripe, and a deleted customer can still be looked up by ID.
3. **When the payment record's time is up:** ask Stripe to
   [redact](https://docs.stripe.com/privacy/redaction) its payments, then delete our record.
   Not sooner, because a redacted payment cannot be refunded and loses any dispute.

Limits, as Stripe documents them on 2026-12-23: redaction is a preview that Stripe must turn
on ([Q-012](../questions.md#q-012--should-we-ask-stripe-for-its-redaction-tool)), it does not
cover [invoices](https://docs.stripe.com/privacy/deletion-requests), payments made without a
customer need a separate request, and Stripe keeps what its own law requires. Contract 062
does not yet hand over the Stripe IDs it is about to delete, and step 3 needs them. **Its
clean-up of old payments stays off until it does,** or the IDs would be lost and the copies
at Stripe never redacted. That is a small change, and only imported payments could be near
that age in the first years.

## Imports

An import that could carry a deleted person calls `known_deleted` with the address and old
ID, in the transaction that writes. If the address is new, it inserts the account first, as
[contract 030](030-auth-and-session-systems.md#lock-order) says.

- **A match is skipped and counted,** never merged or refilled. That holds even if the
  person has since come back with a new account: their old history stays deleted.
- **An import only fills gaps.** It never replaces a value the product changed later, and
  compares under the lock, not from a list read at the start.
- **The lock makes the race safe.** Either the import sees the marker, or the start sees
  the new account and stops with `privacy.address_in_use`.
- Signing up again is a new decision by the person. It is never blocked by a marker.

## Restoring a Backup

This is the one runbook for contracts 061, 062 and this one. Their restore sections own
what each command does; this owns the order.

A restored database has forgotten recent deletions, holds and requests. **The outside log
remembers them.**

| The outside log | |
| --- | --- |
| Entries | Request received, deletion started, hold placed, hold ended, request closed |
| Each holds | IDs, time and kind. "Received" and "started" also have the person ID, addresses and old IDs. Holds have all their columns |
| Where | One file per entry in private storage, apart from the database and its backups, under different access. Written with [create-only](../../../rust/crates/underlay-storage/src/blob/adapter.rs), so an entry cannot be changed |
| Protected by | Sealed to a public key, so the app can add but not read. Its private key is kept with the restore instructions. Signed with the `log` key, so a planted file is refused |
| Kept | As long as the oldest backup that could be restored, plus 7 days. The product must set this. See [Q-010](../questions.md#q-010--how-long-do-we-keep-backups-and-where-does-the-deletion-log-live) |

If the log cannot be written, deletions wait and alert. Nothing is cleared unlogged.

**The steps:**

1. **Shut the door.** Stop the apps, workers and schedules. Restore the database.
2. **Raise the restore number** in settings. It is
   [the one contract 061 uses](061-message-delivery-and-consent.md#restoring-a-backup).
   While `restore_mark` is lower, every web request gets a 503 with `privacy.restoring`, and
   workers run only what these steps need.
3. **Check keys and schema.** Bring the schema up to date. Start-up refuses a missing key.
4. **Payments:** hold them, as
   [contract 062](062-payment-event-intake.md#restore-a-backup) says.
5. **Close people again:** run `replay`. It applies holds from the log first, then starts
   every logged deletion under its first ID, except that payments take a new one. It skips
   checks passed the first time, and puts back requests that were open. Someone missing from
   the backup still gets their markers and is stopped by address.
6. **Payments:** let catch-up finish, or a cancelled subscription still looks live.
   Hooks may give access back to someone from step 5. The next step clears it.
7. **Clear again:** run `replay` until it reports nothing left except held classes and
   providers that have not answered. It then applies hold endings and clears what they free.
8. **Timed deletion:** run the schedule, dry run first. `too_many` is likely here; confirm it.
9. **Messages:** run `recover_stops` and look at
   [what is lost](061-message-delivery-and-consent.md#what-is-lost).
10. **Open the door.** `finish_restore` checks 5 to 8 and sets `restore_mark`. End the
    payment hold as contract 062 says. Then release service mail, and later optional mail.

| If | Then |
| --- | --- |
| A step crashes | Run it again. Each is safe to repeat |
| A payment event is stuck | Settle it as contract 062 says. That person's payment link waits, and the door opens only once it is cleared |
| The log cannot be read | The door stays shut. Someone decides with the privacy lead. Opening anyway takes a named override, which is audited |
| The log and database are both lost | Deletions since the backup are unknown. That is a personal data breach to assess, so they are kept apart |

Practise this before the first real deletion, and once a year.

### While old code still deletes

From build step 4 to the switch in step 5, the product's old code does the deleting, so it
must write to the outside log itself. `log_old` does that:

| Entry | When the product calls it |
| --- | --- |
| Received, closed | After the old request is saved, and after it is refused, withdrawn or finished |
| Started | Once the old request can no longer be refused or withdrawn, and before the first delete. If the call fails, nothing is deleted. After it succeeds, the old code must finish. It passes the erasure ID it gives contract 061, if it does |

- It is called outside any transaction. Calling again after a crash adds a harmless second
  entry. Holds are written by `place_hold` and `end_hold` as usual.
- **On adoption,** a command writes entries for live holds, open requests, and every deletion
  newer than the oldest backup that the product still has a record of. A person ID is enough.
  Destroy older backups that hold someone whose deletion cannot be listed, or keep them only
  with that gap written down.
- **A restore during step 4** follows the same steps, but `replay` does not exist yet. In its
  place, `read_log` lists the entries, and the product places the holds, runs its old deletion
  for each one started, and reopens the requests. `finish_restore` then opens the door.
- **A restore from step 5's Ready build on** uses `replay` for every entry, whichever code
  wrote it. It clears by the register, so it does not matter that the old code did the first
  deletion. If the backup already had it, the repeat finds nothing.

## The Seam

| Underlay | Product |
| --- | --- |
| Requests, states, dates and proof | Who may approve, and the screens |
| The register's form and the check | Its classes, tables and column types |
| Running, retrying, order and locks | Its own code for a class that needs it |
| Holds and scheduled runs | Reasons, periods, legal exceptions |
| Export file, access and expiry | Wording, and the summary page's labels |
| Markers, outside log, replay | Which imports exist, where the log lives, backup length |
| Clearing sign-in, messages and payments, through their own calls | Calls to Stripe and other providers |

It lives in a new crate, `underlay-privacy`. Names may be tidied while building; the split
may not.

```rust
pub struct Class {
    pub name: &'static str,
    pub tables: Vec<Table>,          // every column it owns, with its type
    pub on_delete: OnDelete,         // Delete | Blank(columns) | Keep { reason }
    pub limit: Limit,                // After { period, from } | WithRow | None { why }
    pub after: Vec<&'static str>,    // classes that must be cleared first
    pub look: Look,                  // Never | OnDelete | OnExport | Both
}

/// Columns a product added to a table whose owner deletes the row.
pub struct Joined {
    pub class: &'static str,         // the owner's class
    pub table: &'static str,
    pub columns: Vec<Column>,        // type, and exported or why not
}

/// Owns some classes. `Tables` implements all of it from `Class` alone; write
/// your own only when order or a provider matters. `conn` is the open
/// transaction: do not commit or call out.
#[async_trait]
pub trait Part: Send + Sync {
    fn classes(&self) -> Vec<Class>;
    fn joined(&self) -> Vec<Joined> { Vec::new() }
    /// Before the start, outside any transaction: cancel what could still charge.
    /// Delete nothing here. Safe to repeat.
    async fn prepare(&self, work: &Work) -> PrivacyResult<Ready>; // Ready | NotYet
    /// In the start. Stop anything waiting to happen to this person. Returns
    /// the IDs that `clear_outside` will need.
    async fn stop(&self, conn: &mut PgConnection, work: &Work)
        -> PrivacyResult<OutsideIds>;
    /// After the outside log, outside any transaction: delete a provider's copy.
    async fn clear_outside(&self, class: &str, ids: &OutsideIds)
        -> PrivacyResult<Cleared>;
    async fn count(&self, conn: &mut PgConnection, class: &str, who: &Subject)
        -> PrivacyResult<u64>;
    async fn clear(&self, conn: &mut PgConnection, class: &str, work: &Work,
        holds: &Holds) -> PrivacyResult<Cleared>;
    async fn export(&self, conn: &mut PgConnection, class: &str, who: &Subject,
        out: &mut ExportWriter) -> PrivacyResult<()>;
    /// One batch strictly older than `cutoff`, without what `holds` names.
    async fn remove_old(&self, conn: &mut PgConnection, class: &str,
        cutoff: Cutoff, holds: &Holds, run: RunMode) -> PrivacyResult<Batch>;
}

impl Privacy {
    /// Pool, parts, policy, file store, outside log and keys. Runs the check.
    pub async fn start(setup: Setup) -> PrivacyResult<Self>;

    pub async fn ask(&self, conn: &mut PgConnection, ask: Ask) -> PrivacyResult<Request>;
    pub async fn plan(&self, id: RequestId, by: Actor) -> PrivacyResult<Plan>;
    pub async fn confirm_identity(&self, id: RequestId, how: CheckMethod, by: Actor,
        version: Version) -> PrivacyResult<Request>;
    pub async fn record_look(&self, id: RequestId, class: &str, choice: LookChoice,
        by: Actor, version: Version) -> PrivacyResult<Request>;
    pub async fn approve(&self, id: RequestId, by: Actor, version: Version)
        -> PrivacyResult<Request>;
    pub async fn refuse(&self, id: RequestId, reason: &str, by: Actor, version: Version)
        -> PrivacyResult<Request>;
    pub async fn withdraw(&self, id: RequestId, by: Actor) -> PrivacyResult<Request>;
    pub async fn open_export(&self, id: RequestId, by: Actor) -> PrivacyResult<ExportStream>;

    pub async fn place_hold(&self, hold: NewHold, by: Actor) -> PrivacyResult<Hold>;
    pub async fn end_hold(&self, id: HoldId, reason: &str, by: Actor) -> PrivacyResult<()>;
    pub async fn run_schedule(&self, mode: RunMode) -> PrivacyResult<Vec<ScheduleRun>>;

    /// For code that writes about a person outside a live session.
    pub async fn still_here(&self, conn: &mut PgConnection, person: Uuid)
        -> PrivacyResult<()>;
    /// For imports.
    pub async fn known_deleted(&self, conn: &mut PgConnection, source: &str,
        known: &KnownAs) -> PrivacyResult<bool>;
    /// For deletion code that has not moved here yet. Received | Started | Closed.
    /// Returns once the entry is safely stored.
    pub async fn log_old(&self, entry: OldEntry) -> PrivacyResult<()>;

    /// For a restore. `key` opens the outside log.
    pub async fn read_log(&self, key: LogKey) -> PrivacyResult<Vec<LogEntry>>;
    /// Refuses while anything logged is not done.
    pub async fn finish_restore(&self, report: RestoreReport, by: Actor)
        -> PrivacyResult<()>;
    pub async fn replay(&self, key: LogKey, mode: ReplayMode) -> PrivacyResult<Replayed>;
}
```

Job handlers, the readiness check, staff list queries and a command line for every staff
action come with the crate. `Subject`, `Work` and `ExportWriter` cannot be printed or
logged. A `testing` feature gives a scripted file store and a tool that stops the process
between any two steps. **TypeScript:** generated types for the lists.

### Left in products

| Not shared | Why |
| --- | --- |
| Moving people from active to lapsed to archived | Membership rules. Only the last deletion belongs here |
| Correcting data, objecting, restricting use | Each is an ordinary edit or setting in the product |
| Search for a name inside other people's records | Depends on what the records are |
| Privacy notice, cookie banner | Wording |
| Statistics that no longer identify anyone | The safe group size depends on the data |
| Staff screens | Shaped by who does the work. The lists and actions are shared |

## Three Unlike Apps

All three are invented to test the seam. They are not planned products.

| | Harbour Rowing Union: membership body | Larkfield: evening classes | Brightwell: workplace training |
| --- | --- | --- | --- |
| Who deals with requests | Nobody. One office volunteer reads alerts | A privacy lead | The employer decides about its staff |
| Approval | `nobody`, 7 days' cooling-off | One person | Someone other than whoever entered it |
| Classes of its own | Members, entries | Answers and marks from a shared learning library, plus bookings and tutor messages | Training records, site staff list |
| Kept after deletion | Payment records | Payment records | Training records, `employer_duty`, for the employer's period |
| Look | None | Tutor messages | Incident notes |
| Time limit on people | Two years after leaving | None | When the employer's contract ends |
| Imports | An old member list, until it is switched off | None | Staff lists, weekly |
| Needs | The defaults and one command | Everything | Holds and `Keep` |

What this shaped:

- **The smallest app needs no privacy desk.** Harbour lists two classes, uses `Tables` for
  both, and adds two buttons to its account page. Checks, approval, clearing and proof run
  by themselves. What reaches the volunteer is an alert.
- **Brightwell's training record holds its own copy of the name and staff number.** So the
  account can go while the record stands. `Keep` shows the person the reason, and its time
  limit still ends it.
- **An employer's weekly staff list is new information, not an old import.** Listing someone
  again makes a new account and brings nothing back, so it is not checked against markers.
- **Leaving a job is not a deletion request.** It ends a membership. The person may have
  another employer on the same account.
- **A shared library's classes** go in its order, inside the product's.

## Settings

| Setting | Default | Limits |
| --- | --- | --- |
| Reply to requests within | 30 days | 30 at most. Alerts 7 days before |
| Cooling-off | 7 days | 0–14 |
| Who approves | None. The product must choose | |
| Settling time | 1 hour | Longer than the longest job lease and request |
| Export file life | 7 days | 30 at most |
| Batch size | 500 | |
| Too many | Over 500 rows and over 10% | |
| Oldest backup kept | None. The product must set it | |
| Keep proof for | None. The product must set it | |
| Restore number | 0 | The same value as contract 061 |

Bad settings stop start-up.

## Build Steps

All steps finish before the first product's full launch (Tom, 2026-12-22). Each is one
Underlay change that is safe to adopt alone. Consumers pin the merged commit under the
[temporary commit pin](023-release-and-compatibility-rollout.md#temporary-commit-pin). One
release follows step 6.

**Proof of adoption** is on the local stack with replayed data: a database filled by the
previous build with made-up people who have rows in every class. No hosted environment is
needed, and no real person's data is used.

| Step | Underlay adds | A product adopts | A product deletes |
| --- | --- | --- | --- |
| 1. Register | The crate, all tables, `Class`, `Tables`, the draft command, the check | Its register, and the check in its tests | Its own table list, once the new one drives the old code |
| 2. Time and holds | Schedule, holds, file removal | One class at a time | Each clean-up job as its class moves |
| 3. Export | Requests, checks, looks, the file. [030's export](030-auth-and-session-systems.md#forgetting-and-exporting-an-account) | The request page, wording, action proof | Its export builder, file job and links |
| 4. Memory | Markers, `still_here`, `known_deleted`, the outside log with `log_old` and `read_log`, the restore mark | All of them, [around its existing deletion code](#while-old-code-still-deletes). It copies its old markers and writes both kinds | Nothing |
| 5. Deletion | Start, clearing, finish, replay, the runbook. 030's close and forget | Its `stop` and `prepare` code, approval, provider steps | Its deletion runner and request tables' writers |
| 6. Clean up | Clean-up of old proof | A last comparison | Its old request, receipt and marker tables, and the code that wrote old markers |

Each needs only the ones above it, except that 5 needs 061 step 2 and 062 step 2, and
switches on as each part is ready. Sign-in's classes come with step 1, its export with 3 and
its clearing with 5; the product's old code does that work until then. Until messages or
payments land, the product registers its own tables for them and removes the entries when it
moves.

**The way back:**

- **Step 1** changes nothing at run time. Remove the check.
- **Step 2.** Turn the class off and the old job on. Never both: two schedules with
  different holds would let one delete what the other is keeping. What was deleted stays
  deleted, so each class runs dry beside the old job for a week of replayed dates first, and
  the counts must agree.
- **Step 3.** The previous build. Files already made expire by themselves.
- **Step 4** only adds. Go back to the previous build and leave the tables. Its imports read
  the old markers, which are complete because **every deletion writes both kinds until step 6,**
  in the same transaction. From step 5 the product's `stop` code writes the old one. While both
  exist, an import skips a person found in either.
- **Step 5** is adopted in two builds. **Ready** has the new worker, but new requests still go
  to the old code. **Switch** sends them to the new. The way back is to Ready, never straight
  to the build before it, because **a deletion finishes in the code that started it.** Going
  back further is safe once no new-style deletion is unfinished. A command reports that.
- **Step 6.** Restore the tables from the final copy, kept 30 days, then the step 5 build. That
  build also reads the new markers, so it still knows anyone deleted since the copy.

Step 5 carries the most risk, so it is adopted alone, with a restore practised first. Ship
step 1 early: it finds what today's deletion misses.

**Watch after each step:** requests near their date, steps by state and age, leftovers found
by the recount, undated rows, `too_many`, holds past review, files waiting for removal, and
the age of the oldest unlogged deletion.

## Proof

Existing tests move with the behaviour and keep their assertions. Tests of periods, order
of marking purge, text blanking and wording stay with their owner and pass at every step.

New tests, in Underlay, on real Postgres:

**Register**

- add a table, a column and a JSON key: each fails until classified. So does a loop, a `Keep`
  with no limit, and two parts claiming one column
- the check passes on contract 030's own schema, cascades included, with its three classes. A
  cascade from a row a class can delete into another class fails
- an app with its own columns on `auth.users` and `auth.session` passes once they are listed,
  and fails before. Hold its `auth.users` class: the rest of the account is blanked and those
  columns stay. Every one is exported and cleared
- `remove_shell` refuses while any row points at the account, even one added at that moment
- fill every registered column with a recognisable value. After a deletion, search every
  table, job, log, error and file for it. It is found only where the register says `Keep`
- the same values all appear in an export, except those left out with a reason

**Crash and repeat**

- stop between every two statements of a deletion and an export, then resume. The end is
  the same, no deletion lacks its receipt, and nothing is cleared before `logged_at`
- every call repeated, and run twice at once
- storage, Stripe and the outside log each fail, time out, and succeed without telling us

**Races**

- a hold placed while its class is being cleared, by request and by schedule: one wins
  whole
- a job, webhook, payment, sign-up, import and sign-in, each arriving at every point of a
  deletion. Nobody is sent, charged or graded, and the recount leaves nothing
- all lock users of 030, 061, 062 and this contract together, many times, with no deadlock
  left unresolved
- withdrawing at the moment of the start

**Coming back**

- an old import after a deletion, before one, and during one; with a changed address; after
  a key change; with a copied older marker. No one returns, and no newer value is replaced
- delete people at steps 4 and 5, go back to the build before step 4, and run its import: no one
  returns
- the person signs up again. The new account is untouched by the old request and import
- a missing, wrong or swapped key stops start-up

**Time**

- one second either side of a cutoff, month ends, leap days, undated rows, and a wrong
  period stopped by `too_many`
- a dry run finds exactly what the real run deletes

**Restore**

- restore a backup from before a deletion, a hold, a hold ending, an open request, a changed
  address and a cancelled subscription. Follow the runbook, stopping and repeating each
  step. Until it is finished no page is served and nothing is sent
- the same with a deletion made by old code, at step 4 through `read_log` and at Ready through
  `replay`, stopping the old code on each side of `log_old`
- a changed, planted or missing log entry
- someone who joined after the backup and was then deleted

**Access**

- another person, a signed-out browser, an old link, staff without the right, and the
  person with a stale sign-in cannot fetch an export
- no address, name or text in any audit row, receipt, job, error or log
- while a deletion waits on a hold, no payment, payment row ID or payment erasure ID
  appears in this schema
- the three apps above as test products, Harbour with no staff action at all

## Security and Privacy Review

| Attack or failure | Stopped by |
| --- | --- |
| Deleting or copying someone else's data | [Identity check](#check-who-is-asking), action proof, cooling-off |
| Stealing an export | [Who can fetch it, and for how long](#export) |
| A table nobody remembered | [The check](#the-check) and the recount |
| Deleting under a hold | [The class lock](#locks), and no cascade across classes |
| Charging or mailing someone half deleted | [The start](#delete) comes first |
| A wrong period deleting everything | Dry run and [`too_many`](#timed-deletion) |
| An import or backup bringing people back | [Markers](#imports), and [the outside log](#restoring-a-backup) |
| Learning who was deleted | Keyed hashes, a sealed log, receipts with no person |
| A planted log entry deleting someone at a restore | Signed entries |
| A lost key turning markers off | Start-up check |
| Staff looking without reason | Every plan, look and fetch is audited |

A reviewer who did not write the code does both parts. Findings are fixed or accepted by
Tom. A serious finding stops the next step.

**Review A, before step 1 is merged.** Every table with its nulls, keys, indexes and checks;
what each kept record gives away, alone and joined to others; the marker and the outside
log; the class form and what the check cannot see; the lock order against 030, 061 and 062.
The same reviewer reads step 5 before it is merged.

**Review B, after step 5 and before step 6 and full launch.** On the local stack, for each
product:

- its register, column by column: types, reasons to keep, periods and their legal basis
- who can ask, approve, look, hold, fetch and restore, and whether audit shows it
- the export of one made-up person, read by a human for other people's data
- one full deletion, then a search of the database, files, logs and Stripe's test account
- the runbook, followed by someone who did not write it
- old imports run again after deletions
- what each provider still holds, against what the privacy notice says

Out of scope: the providers themselves, the hosting platform, and legal advice. A lawyer
confirms the periods and reasons.
