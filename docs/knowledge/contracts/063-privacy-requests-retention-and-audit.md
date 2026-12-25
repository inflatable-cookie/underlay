# Contract: Privacy Requests, Retention and Audit

Status: decided 2026-12-23. Steps 1 to 5 of the [build steps](#build-steps) are built. An app
deletes nobody until it calls `allow_deletions`.
Owner: repo maintainers
Depends on: `021-database-migration-and-schema-workflow.md`,
`023-release-and-compatibility-rollout.md`,
`030-auth-and-session-systems.md`, `060-jobs-events-and-operator-systems.md`,
`061-message-delivery-and-consent.md`, `062-payment-event-intake.md`

## Purpose

Export and delete a person's data, delete records when their time is up, keep what the law
requires, and prove what was done. Underlay owns this under the [Who owns
what](../architecture/product-guardrails.md#who-owns-what) ruling. Each product's own plan is
kept with that product, not in this public file.

## Words Used Here

| Word | Meaning |
| --- | --- |
| Class | One sort of personal data with one rule, such as "course answers" |
| Register | The full list of classes, tables and columns |
| Part | The code that owns some classes: Underlay's sign-in, messages or payments, a shared library, or the product |
| Start | The moment a deletion can no longer be undone |
| Hold | An order to stop deleting one class, for everyone or for one person |
| Shell | An account row with only its ID, status and dates left |
| Outside log | Deletions started and holds placed, kept away from the database for a restore |

## Rules

1. **Registered or refused.** A table or column nobody has classified fails the tests.
2. **Each part clears its own columns.** Nothing here writes SQL against another part's.
3. **Stop, then clear.** Nothing is deleted until the person can no longer be sent anything,
   charged or graded, and the outside log has it.
4. **Every delete asks first,** under a lock, whether a hold stops it.
5. **Proof commits with the deletion,** in one transaction for each class.
6. **Old news never wins.** No import, late event or restored backup brings someone back.
7. **Nothing is called anonymous** while anything held here or at a provider can still lead to
   the person.
8. **Unknown means stop.** An unknown class, missing key or undated row is reported, never
   counted as "nothing to delete".

## Stored Shapes

These are the hardest to change after launch, so they come first. Step 1 creates all of them,
in a `privacy` schema, in [the
migration](../../../rust/crates/underlay-privacy/migrations/0001_create_privacy_tables.sql).
Step 2 [adds](../../../rust/crates/underlay-privacy/migrations/0002_add_door_times.sql)
`shut_at`, `log_read_at` and `timed_since` to the restore mark.
The [growth rules in contract 030](030-auth-and-session-systems.md#stored-shapes) apply.

Times are `TIMESTAMPTZ`. Every table has `created_at` (not null, default `now()`) and, unless
another primary key is named, `id UUID` with a default of `gen_random_uuid()`. Person and staff
IDs have no foreign key, because the account is another part's. Text lists are checked in Rust
unless a `CHECK` is named.

### Request: `privacy.request`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `kind` | `TEXT` | No | `CHECK`: `export`, `deletion` |
| `person_id` | `UUID` | Yes | Null for someone with no account |
| `known_as` | `JSONB` | Yes | List of `{kind, value, proved_at, how, from, to}`. `kind` is `address` or `old_id`. `from` and `to` are the time staff [confirmed](#rows-that-name-nobody) it was theirs, and are null otherwise |
| `asked_by` | `TEXT` | No | `CHECK`: `person`, `staff`, `schedule` |
| `rule` | `TEXT` | Yes | The [whole-people rule](#whole-people) that asked |
| `state` | `TEXT` | No | Default `received`. See [the flows](#flows) |
| `version` | `INTEGER` | No | Default 0. Goes up with each change. Staff actions send `If-Match` |
| `register_hash` | `BYTEA` | Yes | Hash of every class's name and deletion rule, when the plan was made |
| `received_at`, `due_at` | time | No | |
| `checked_at`, `check_method` | time, `TEXT` | Yes | How identity was proved, never a copy of a document |
| `approved_at`, `approved_by` | time, `UUID` | Yes | `approved_by` is null if nobody had to |
| `notice_ids` | `UUID[]` | Yes | The [warnings](#cooling-off) sent, as message IDs |
| `start_after` | time | Yes | When the cooling-off ends |
| `prepared_at` | time | Yes | When something outside was first cancelled for this |
| `erasure_id` | `UUID` | Yes | Random, made by the start, for contract 061 |
| `started_at`, `logged_at` | time | Yes | `logged_at` is when the outside log had the start and every ID saved since. Null while it lacks one |
| `log_parts` | `INTEGER` | No | Default 0. The number of the last [log part](#restoring-a-backup) this row includes |
| `closed_at`, `close_reason` | time, `TEXT` | Yes | A code |
| `subject_cleared_at` | time | Yes | When the person was removed from this row |

| `CHECK` | Stops |
| --- | --- |
| `state` is one of the eight in [the flows](#flows). An export is never `approved` or `held` | A state no code can move |
| `closed_at` and `close_reason` are set exactly when `done`, `refused` or `withdrawn` | A finished request that blocks the next one |
| `started_at` and `erasure_id` are set exactly for a deletion that is `running`, `held` or `done`. `logged_at` and a `log_parts` above 0 need them | A withdrawn deletion that had begun |
| `log_parts` is not negative. `logged_at` needs it above 0. A deletion that is `done` needs `logged_at` | A finished deletion a restore could not repeat |
| `checked_at` and `check_method` go together. Only `received`, `refused` and `withdrawn` may lack them | Acting for a stranger |
| `approved_at` is null for an export and when `received` or `checked`, and set when `approved` or started. `approved_by` needs it | A deletion nobody approved |
| `register_hash`, `notice_ids`, `start_after` and `prepared_at` are null for an export. `start_after` is set once started | A start with no cooling-off |
| `rule` is set exactly when `asked_by` is `schedule` | A scheduled request nobody can test again |
| `subject_cleared_at` is set exactly when `person_id` and `known_as` are both null, and needs `closed_at` | An open request about nobody |
| `known_as` is a JSON list with something in it, when set | An empty list or JSON null that passes for a person |

Unique: `(person_id, kind)` where `closed_at` is null; `(erasure_id)`. Other indexes:
`(person_id)`; `(due_at)` and `(state)` where `closed_at` is null; `(started_at)` where it is
set and `logged_at` is null.

The person is given the `id` as a reference. Someone with no account can have two open
requests; the second only repeats work. There is no free-text box.

### Step: `privacy.step`

One row per class in a deletion, and the proof of what was done. Primary key: `(request_id,
class)`.

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `request_id` | `UUID` | No | Foreign key, `ON DELETE CASCADE` |
| `class` | `TEXT` | No | |
| `state` | `TEXT` | No | Default `waiting`. `CHECK`: `waiting`, `held`, `cleared`, `done` |
| `action`, `kept_reason` | `TEXT` | Yes | `CHECK`: `deleted`, `blanked`, `kept` or `nothing`, with a reason exactly when `kept` |
| `counts` | `JSONB` | Yes | How many rows in each table. Never a row ID |
| `register_hash` | `BYTEA` | Yes | Which rules ran |
| `outside_ids` | `JSONB` | Yes | What is needed after our rows are gone: IDs for a [provider step](#copies-elsewhere), and the storage keys of a class's files |
| `calling_at` | time | Yes | A provider call may be under way since then |
| `attempts`, `last_error` | `INTEGER`, `TEXT` | No; yes | Default 0. An error code, never the message |
| `cleared_at`, `done_at` | time | Yes | `done` means counted again, with nothing left |

| `CHECK` | Stops |
| --- | --- |
| `action`, `counts`, `register_hash` and `cleared_at` are all null or all set, and set when `cleared` or `done` | A deletion with no proof |
| `done_at` is set exactly when `done`. `outside_ids` and `calling_at` are then null | Provider IDs kept for no reason |
| `counts` is a JSON object, when set | JSON null that passes for proof |

Other index: `(class)` where `state` is not `done`. `held` is only for show. Whether a hold
applies is always read from `privacy.hold`.

### Hold: `privacy.hold`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `class` | `TEXT` | No | One. A case over three classes is three holds |
| `tables` | `TEXT[]` | No | The class's tables when it was placed |
| `scope` | `TEXT` | No | `CHECK`: `class`, `person` |
| `person_id` | `UUID` | Yes | |
| `reason`, `case_ref` | `TEXT` | No; yes | A code, and the product's case number |
| `review_on` | `DATE` | No | Alerts when it passes. The hold stays |
| `placed_by`, `placed_at` | `UUID`, time | No | |
| `ended_by`, `ended_at`, `end_reason` | `UUID`, time, `TEXT` | Yes | |
| `logged_at`, `person_cleared_at` | time | Yes | When the outside log had it, and when the person went |

| `CHECK` | Stops |
| --- | --- |
| The three `ended` columns are all null or all set | A hold that ended by itself |
| `person_id` is set exactly when `scope` is `person` and `person_cleared_at` is null | A hold on nobody |
| `person_cleared_at` needs `scope` `person` and `ended_at`. With it, or on an ended `class` hold, `case_ref` is null | An old hold that still leads to someone |

Indexes: `(class)` where `ended_at` is null; `(person_id)` where set; `(placed_at)` where
`logged_at` is null.

### Scheduled run: `privacy.schedule_run`

One row per class or whole-people rule per run. It names no person or row.

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `class`, `rule` | `TEXT` | No | The class or whole-people rule, and its exact period, date columns, conditions, what goes along, and whether its own code deletes |
| `cutoff`, `dry_run` | time, `BOOLEAN` | No | |
| `started_at`, `finished_at` | time | No; yes | |
| `result` | `TEXT` | Yes | `CHECK`: `done`, `too_many`, `failed` |
| `total`, `found`, `deleted`, `held`, `blocked`, `undated` | `BIGINT` | No | Default 0. `CHECK`: not negative |
| `confirmed_by`, `confirmed_at` | `UUID`, time | Yes | |
| `uses_run` | `UUID` | Yes | The confirmed run this one acts on. Foreign key to this table, `ON DELETE SET NULL` |

| `CHECK` | Stops |
| --- | --- |
| The `confirmed` columns go together, and need a dry run that is `done` or a real one that is `too_many` | Confirming what nobody could read |
| `finished_at` and `result` go together. `uses_run` is null on a dry run | A run with no outcome |

Unique: `(uses_run)`, so one confirmation is used once; `(class)` where `finished_at` is null
and `dry_run` is false. Other index: `(class, started_at)`.

### Files: `privacy.export_file` and `privacy.file_removal`

| `export_file` column | Type | Null | Notes |
| --- | --- | --- | --- |
| `request_id` | `UUID` | No | Foreign key, `ON DELETE CASCADE` |
| `storage_key` | `TEXT` | No | Random. Unique. Saved before the upload |
| `reader_id` | `UUID` | Yes | The one staff member who may fetch it, for someone with no account |
| `sha256`, `bytes`, `ready_at`, `expires_at` | `BYTEA`, `BIGINT`, time, time | Yes | `CHECK`: all null until built, then all set |
| `deleted_at` | time | Yes | |

Unique: `(request_id)` where `deleted_at` is null. Other index: `(expires_at)` where
`deleted_at` is null.

| `file_removal` column | Type | Null | Notes |
| --- | --- | --- | --- |
| `store`, `storage_key` | `TEXT` | No | Primary key: both. `store` names a file store |
| `request_id` | `UUID` | Yes | Foreign key, `ON DELETE RESTRICT`. Null for a scheduled run. Indexed |
| `removing_at` | time | Yes | Set once nothing names the file and storage may be called |
| `attempts`, `last_error` | `INTEGER`, `TEXT` | No; yes | Default 0. An error code |

A deletion that drops a row naming a stored file adds the file to `file_removal` in the same
transaction. A job deletes the file, then the row, once storage confirms. **It first checks
every registered `File` column.** If another row names the file, only the removal row goes. A
step's saved storage keys join `file_removal` when its class is cleared, never while it is held.

**The file lock** stops a new row from naming a file that is being removed. It is an advisory
lock held to the end of the transaction. Files share 256 of them by a hash of store and key, so
a big delete cannot use up the database's locks:

- **Every transaction that adds or removes a row naming a file takes it, shared,** through one
  helper. With it held, a copy checks that its source row still names the file. An upload saves
  its row before it sends the file. Both get `privacy.file_going` if `removing_at` is set.
- **The job takes it alone,** checks the columns, then drops the removal row or sets
  `removing_at`, and commits. Only then does it call storage, with no lock held.

One job at a time waits for a file's lock, so two cannot deadlock with someone who names two
files. So a new row is either seen by the check or refused. After a crash the job deletes the file
again. It leaves a new removal row for the [settling
time](#settings), so an upload under way has landed.

### Restore mark: `privacy.restore_mark`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `only_row` | `BOOLEAN` | No | Primary key, default true. `CHECK`: true |
| `number` | `INTEGER` | No | Default 0. The last restore finished here. `CHECK`: not negative |
| `ready_at`, `seen_at` | time | Yes | When it finished, and when the app last ran. A null `seen_at` means that no app has used this crate here |
| `shut_at` | time | Yes | Set when something looked like a [restore](#restoring-a-backup). The door is shut until someone clears it |
| `log_read_at` | time | Yes | When the whole outside log was last read |
| `timed_since` | `JSONB` | No | Default `{}`. When each class with a period was first seen, by class name |

The migration adds the row at 0, never from settings, so a backup older than this table still
counts as restored. An app whose number is already above 0 runs
[`restore`](#restoring-a-backup) once when it adopts this.

### What is left after a deletion

| Record | Still says | Kept for |
| --- | --- | --- |
| All their requests, ended holds | What happened, when, by which rules, counts and staff IDs. No person. With no account, a request loses the person 30 days after closing | The [proof period](../questions.md#q-011--how-long-do-we-keep-proof-of-privacy-requests) |
| Audit rows | Staff ID, action, request ID. What the person did says `person`, with no ID | The product's audit period |
| Outside log | Person ID, addresses, old IDs, provider IDs and storage keys, sealed | As long as the oldest backup, plus 7 days |
| Shell, stops, consent evidence | See [030](030-auth-and-session-systems.md#forgetting-and-exporting-an-account) and [061](061-message-delivery-and-consent.md#kinds) | The same |
| Payment records | Amounts, dates and Stripe IDs. **Not anonymous:** they [lead to a person at Stripe](#stripe) | See [062](062-payment-event-intake.md#personal-data-and-deleting-a-person) |

**What can still be joined.** 061 keeps the erasure ID beside the person until its message
history time has passed, and the log names them until its entry expires. Until then either
could show whose request this was, and matching times could suggest their payments.

Each call to 062's `forget_person` gets a new random ID, used for nothing else and not stored
here, or it would keep the link just cleared.

## The Register

Each part lists its classes. The product adds them together at start-up, and sets the periods
for a shared library's classes too.

| Each class states | Choices |
| --- | --- |
| Tables, and how a row leads to a person | Every column by name, with a [type](#column-types). A table may serve several classes of one part, or be listed twice by one class, if a condition sends each row to exactly one |
| On deletion | `Delete`. `Blank` named columns and keep the row, except in tables it says are deleted, such as a message's clicks or a lifted stop. `Keep`, with a reason shown to the person |
| Time limit | A period and the column it counts from. `WithRow`: it goes with the row it hangs on. Or a stated reason for having none |
| Export | Which columns, or a reason to leave them out |
| Order | Which classes must go before it |
| Can be held | Yes, if every delete of it [asks first](#asking-before-a-delete). Or no, and why |

**A renamed or moved class lists its old names,** given by the product, before any row is
copied. Holds, locks and steps under an old name count for every class that lists it, so a move
cannot drop a legal hold. If the old name had old names of its own, those count too. A hold
also follows a table that has left its class, and covers what that table's rows go with now.

### Rows that name nobody

Some rows hold only an address or old ID, such as a message to someone with no account. **An
address alone never shows whose they are:** a mailbox can have earlier and later owners, or be
shared. Proof today says nothing about last year.

- Such a row is theirs only if a record that names this person points at it, or it was written
  between the `from` and `to` that staff confirmed for that address.
- **Staff confirm a time only with recorded evidence** that this person alone held the address
  throughout, never for a shared mailbox, and before approval. `to` is not in the future.
- An old ID follows the same rule, unless the app's own record ties it to this account.
- **Every other row is left alone** by clearing, counting, exporting and a restore. Only a
  message that still waits for the address [is cancelled and
  cleared](061-message-delivery-and-consent.md#while-a-kind-is-held). The plan
  says how many each class has, so staff can look. It is never a leftover, so it cannot keep a
  deletion open. It goes at its class's time limit, or the class says why it has none, and the
  person is told. If no staff member looks at a request, all such rows wait for that limit.

A class with such rows names the column that says when one was written. `known_as` is kept until
the deletion is done, because a new build may bring a class that needs it. Messages are marked with the
erasure ID at the start and counted by it, never by address.

### Rows about two people

Some rows are about two people, such as an audit row that says who acted and whom it was
about. A table can name **a second way to a person, with a condition:** a column that holds
their ID, and SQL that says when it does. Acme's audit table:

```rust
Table::new("acme.audit_log", LeadsTo::Person("actor_id"))
    .also("resource_id", "resource_type = 'account'")
    .columns("actor_id resource_id", Kind::Person)
    .columns("action occurred_at", Kind::Plain.exported())
    .columns("ip_address", Kind::Personal.exported().about_first())
    .columns("changes", Kind::Personal.exported().about_second())
```

- **An export finds the row through either.** It never shows the other person's ID, or a column
  marked as about them. A `Plain` column is about nobody, so both see it. Someone who is both
  sees it all.
- **Every other exported column must say whom it is about,** or the check fails.
- **A hold on either person keeps the row.** If neither way names anyone, it is a [row that names
  nobody](#rows-that-name-nobody). Code that deletes such a row asks `may_delete` for each of
  them.
- **Timed deletion does not change,** apart from those holds. A second way is not part of a
  rule, so adding one needs no new dry run.
- **A person's deletion** finds the row through either, and never deletes it. It clears the
  columns about the person being deleted, their ID, and any that do not say whom they are about.
  What is about the other person stays, with the row.

The check refuses a second way if:

- its column is gone or is not `Person`, or its condition does not run
- it can never apply, as far as Postgres can tell from the condition and the table's rules
- the table has no first way of its own, or the two are the same column
- a person's deletion would delete the row, because it is also the other person's
- another table leads to a person through this one, because nobody could say to which

The key or ID by which a row leads to its first person stays when only the second one goes.

A table about one person needs no change.

### Columns on another part's table

**The part whose migration makes a table owns its rows, and only that part deletes them.** A
product lists the columns it adds:

- **On a row that stays,** kept whole or blanked, such as `auth.users`, they are a class of the
  product's own, blanked before the owner's class. It can be held or kept by itself. If the row
  goes by time, a hold on the columns keeps it, so the owner's class must be able to be held
  too. The columns' files go with the row.
- **On a row that is deleted,** such as `auth.session`, they join the owner's class, and go or
  are held with the row. The product gives their type and whether they are exported.

### Column types

| Type | Meaning |
| --- | --- |
| `Person`, `Personal` | Leads to a person, or is about them |
| `OwnText`, `OthersText` | Text about themselves or written for them, and text that may be about someone else |
| `OwnDocument` | JSON that is wholly the person's own writing, exported exactly as stored (works whole or as a key inside `Json`). Nothing inside is checked, so never use it for JSON that can hold someone else's words or details, a staff note, a secret, or a storage key. A file named inside must have its own row and `File` column. The app's own validation on save is what makes it safe |
| `Secret` | Personal. Like `OthersText`, never exported |
| `File` | A storage key, with its store |
| `Json` | Its keys are listed, each with a type |
| `MayLose` | A link that empties when the row it points at goes, even under a hold |
| `Plain` | Not personal |

Each column also says if it is exported and, in a `Blank` class, if it is cleared, cleared by
the part's own code, or stays on purpose. A key says if the row it points at is always the
same person's or, where classes share a table, always in the same class. Where the database
ties a cleared column to another, such as a date that says it was cleared, both are marked.

**The check cannot see inside JSON or text.** Blanking a JSON column keeps only keys listed as
`Plain` (dropping `OwnDocument` keys as it drops `OwnText` keys), and blanking a whole
`OwnDocument` column clears it to null or its default. An export writes only listed keys of
`Json` and alerts on unlisted ones, whereas an `OwnDocument` is written exactly as stored with
no key filtering and no unlisted alert. Never mark a column or key `OwnDocument` if it can
hold someone else's words or details, a staff note, a secret, or a storage key; a file named
inside needs its own row and `File` column, and the app's validation on save is what makes it
safe.

### The check

It compares the register with the real database. In a product's tests it fails if:

- a table, column, materialised view or delete trigger is not listed, or a listed one is gone.
  Tables with nothing personal count too, so a new `email` on a price table is caught. A view
  belongs to a class, which refreshes it after clearing
- a class lacks a rule, or a `Keep` has neither a time limit nor a reason for having none
- `Blank` would fail: a column with neither null nor a default, or a unique rule that two
  blanked rows would break. So does a default that differs each time, such as a random or a
  current one, on a row that still names the person: nobody could tell a late value from a
  cleared one. A call or cast that Postgres does not mark as immutable counts too, so write a
  plain literal, or let the column be null. A class with its own code for that column passes
- a personal column on a `Blank` row is neither cleared nor said to stay
- a class that is cleared has a table that leads to nobody, a table in no class has a personal
  column or points at a class, or a type that is never exported is marked for export
- an exported column holds JSON and is none of `Plain`, `Json` or `OwnDocument`, or a class that exports marked
  columns has no table that leads to a person
- a table outside `auth` leads to a person through a sign-in method, because that row moves to
  another table when the account closes
- a [second way to a person](#rows-about-two-people) is wrong
- a class blanks a column that says whose another class's columns on the row are, and does not
  lead by it itself, or one person's deletion would leave the other's columns to nobody. Give the
  class that second way
- a row leads to a person by a key that empties when the row it points at goes: `MayLose`,
  `SET NULL` or `SET DEFAULT`. It passes only if both always go together: they are in one class,
  or this one is `WithRow` of that class, and it has no date of its own and is not `untimed`.
  A row that is only ever blanked empties no key
- JSON has a file's key inside, where the job that deletes files could not see it
- a class with a period has a table with no date column that neither hangs on another of its
  rows nor is marked `untimed`. That mark is for rows with no age, such as work still to do,
  which count in the class and never go. Or nothing says which row of a `WithRow` table's other class it goes with: it
  leads by that key, or has only one key to that class
- the order has a loop or names a class nobody has, or two parts claim one column or one
  table's rows
- a foreign key from a class to another class, or to a table in none, breaks this table. A
  target that is only ever blanked, such as `auth.users`, always passes. The order still counts
  if rows [lead to a person through it](#delete):

| Key on a row of class A, pointing at B | Rule |
| --- | --- |
| `ON DELETE CASCADE` | Refused, because A's held rows would go without asking |
| `SET NULL`, `SET DEFAULT` | Refused unless the column is `MayLose`, because it edits a held row |
| Any other, if B deletes rows | B lists A in its order. A deletes its rows or blanks the key, so it is not `Keep`. Both rows lead to one person, or B is `Blank`; otherwise one person's reply stops another's deletion for ever. If A can be held, so can B, and B's order reaches A only through classes whose rows go, or that A leads through |

Within one class, a row may point at another person's, such as a reply to a post. The same
table applies unless the row hangs on the one it points at, or the key says it is always the
same person's. It applies even then if the class deletes the target and keeps A's row.

- **A kept row may wait for another kept row to go by time.** The key must neither
  cascade nor set a value. Both rows must be kept on a person's deletion, the target
  must have a time limit, neither table may be `untimed`, and the pointing row must have a limit no longer than the
  target's, or go with that target. The pointing class still precedes the target's,
  and a hold on the pointing class must also hold the target. A later-dated pointing
  row can leave the target `blocked` until a later run.
- **If classes share B's table, each is judged by itself,** unless the key says its row is
  always in A's own class.
- **One exception, for a class that goes by time only,** names nobody and cannot be held: a key
  between its own rows may stop a delete. No person's deletion waits for it and no hold is on
  it. The older row counts as [`blocked`](#timed-deletion) until the newer one goes. Cascades
  and `SET NULL` follow the table as usual.

**A hold on A also covers B** for the same people, and whatever B depends on, unless B's row is
only blanked and A's rows do not need it to lead to their person. So a hold on sign-in methods or records does not hold the account. The plan and
`place_hold` say what is covered.

**At start-up, something unlisted never stops the app,** or a new column would keep the
previous build from restarting. It alerts, and pauses exports, deletion starts and scheduled
deletion until the register matches. A live hold or unfinished step that names an unknown class
does the same. A deletion already started clears the classes it knows but cannot finish. A
delete that meets a hold on a class it does not know stops, because a newer build may have
placed it.

A command, `underlay-privacy-draft`, writes the first draft, with everything `Unsorted`, which
fails until someone decides. A finding names a table, column or class, never what a row holds.

#### What the check cannot see

People must look for these when they review a register:

- whether a type, a reason, "always the same person's" or "always in the same class" is true
- anything inside JSON or text, and data outside the database
- a `CHECK` that a blanked row would break, or an update trigger that copies the old values.
  Underlay's tests clear a real row in each table it blanks; a product should do the same
- whether the conditions on a shared table send each row to exactly one class
- a key that stays and points at a column that is blanked. That deletion stops, with an alert
- whether a second way's condition is right, reads no column that is blanked for the other
  person, and whom each column is about. A misspelt value
  looks like one no row has yet, unless a `CHECK` lists the values
- a link to a person with no foreign key, and who uses it
- a delete that does not [ask first](#asking-before-a-delete)
- an ordinary view, which stores nothing but may show personal data

### What Underlay registers

| Part | Classes | Who clears |
| --- | --- | --- |
| Sign-in | Records: `session`, `login_attempt`, `security_alert_event`. Methods: `credential`, `totp_credential`, `removed_credential`. Account: `users`. These three can each be held. Challenges, which cannot: `email_code`, `state`, `verification_session`. Limits: `rate_limit_counters`, by time only | [Contract 030](030-auth-and-session-systems.md#forgetting-and-exporting-an-account), one class at a time |
| Profile | `account.user_profile` | This crate |
| Messages | One per [kind](061-message-delivery-and-consent.md#kinds), with the erasure receipt and its subject | `start_erasure`, `erase`, and the [delivery retention rules](061-message-delivery-and-consent.md#clean-up) |
| Payments | Payment link | `forget_person` |
| Jobs, events, errors, captured mail | The `platform` tables, by time only | Kept for days. Free text, such as an error message, is `OthersText` |
| Audit | The product's audit table | IP and the person's own details blanked. The row stays for its period |
| This crate | Requests with their steps and export files, holds, files to remove. Scheduled runs, by time only | This crate |

- **The register is in**
  [`parts.rs`](../../../rust/crates/underlay-privacy/src/parts.rs), one function for each part.
  A test runs every migration in this repository against it. **A migration that adds a table or
  column fails that test until it is added there.**
- **The schedule leaves some classes to other code:** challenges and limits to their own hourly
  jobs. This crate's proof (`privacy.requests`, `privacy.holds`, `privacy.runs`) runs on the
  schedule, keeping live holds, unfinished deletions, rows with pending file removals, and
  anything a restore may still need. Delivery adds its message, in-app, token and consent rules
  to this schedule. The delivery sweep clears finished erasure subjects.
- **The product registers** its captured mail and audit tables, because no migration here makes
  them, and `auth.users.role`, because the role is the product's own.
- **Consent** is deleted with the person unless the app sets a keep date. An app
  that does so changes its deletion rule to `Blank` and marks the columns,
  `forgotten_at` and `keep_until` included. Timed deletion uses that row's keep date.
- **A live hold keeps its person.** Only an ended one is cleared.

**A stolen passkey can be removed under a hold.** Removing or replacing a method moves it to
[`removed_credential`](030-auth-and-session-systems.md#removed-methods-authremoved_credential)
in the same transaction. Nothing there can sign in, and the evidence stays. Moving asks no
hold; deleting the moved row, a day later, does. Challenges end in minutes and are deleted as
they are used.

The links to a message from stops, tokens and throttles are `MayLose`.

## Holds

### Asking before a delete

`may_delete` takes [the hold lock](#locks), reads the holds and refuses with `privacy.held`.
Every delete of a class that can be held calls it: a person deleting their own message, staff
deleting a record, a clean-up job, and old deletion code. It also refuses while the door is
shut, and with `privacy.log_unread` unless the outside log was read since the app started and
in the last 2 hours.

Underlay's own deletes in jobs, messages and payments are given the app's `Privacy` as their
`DeleteGuard`. One that was given none works only until `Privacy::start` has first run in that
database. After that it is refused with `privacy.not_asked`.

- **No hold before that is true.** Until the register says a class can be held, `place_hold`
  refuses with `privacy.cannot_hold`.
- **A row that names nobody** might be the held person's, so while a person hold is live on a
  class, all such rows count as held. A row does not name nobody if a record that names someone
  points at it, such as the message a stop came from: it is that person's.
- **A hold stops deletion, not ordinary edits.** A changed address still replaces the old one,
  and removing a Google sign-in clears the address Google vouched for.
- It comes before the caller locks its own rows. Code that holds a later lock, such as a
  payment hook, leaves the delete to a job.
- **So clearing one person's delivery records by an address waits for anyone's hold** on that
  kind. This is decided: it is the safe side, and holds are rare. Without an address, only
  their own rows are touched, and only their own hold matters.
- The clean-up in contracts 030, 060 and 061 moves to [this schedule](#timed-deletion), a batch
  at a time under the hold lock. Until an app moves a class, its old job asks for everyone at
  once, so one person's hold pauses that whole job.

### Placing and ending

- **`place_hold`** returns how many rows it covers now. If none, it refuses with
  `privacy.covers_nothing`, unless told to hold future rows for everyone or a live account.
  For a person, rows that name nobody count, because any could be theirs.
- **It reports success only once the outside log has it.** Otherwise it returns
  `privacy.hold_not_logged`, the hold stands, and a job keeps trying.
- It lists every class it covers: the class, and those whose rows must go before or with it.
- It also says if the class was already cleared, or if a provider call has begun and
  it may be too late for that copy.
- **`end_hold`** changes only the hold. A job then wakes the deletions waiting on it. No hold
  ends by itself.
- Held rows are used for nothing else. The person is told, unless the law forbids it.

## Locks

1. The account, and what [contract 030](030-auth-and-session-systems.md#lock-order) locks after
   it. Several in ID order.
2. Requests in ID order, then their steps.
3. The hold lock.
4. The app's [list of deleted people](#imports), if it has one. New accounts are inserted after
   it.
5. One part's own locks, in that part's order.
6. The product's rows.
7. [File locks](#files-privacyexport_file-and-privacyfile_removal), in key order.

- **One part per transaction,** because 061 and 062 each have their own order after the
  account. The one exception is the start, which follows the order above and never locks a
  payment row.
- **The hold lock** is one transaction-level advisory lock for every class. A delete takes it
  shared, then reads the holds. Placing or ending a hold, and putting holds back after a
  restore, take it alone, and lock no account, request or step. So a saved hold stops every
  later delete. One lock is enough because holds are rare, and it leaves no order to get wrong
  and no way to miss a class that was renamed or split.
- **Read committed only,** as in [contract 061](061-message-delivery-and-consent.md#locks). An
  export reads one moment instead, and changes no personal data.
- **No call to anyone outside** happens while a lock is held. A wait is limited to 5 seconds.
  Staff then get `privacy.busy`, and a job tries again.
- Scheduled deletion skips locked rows and locks no account or request. Asking for a whole
  person and removing a shell are separate jobs.

### Late writers

A job, webhook or slow request may try to add a row for someone just deleted.

1. **`still_here`.** Code that writes about a person outside a live session calls it first, in
   the same transaction. It takes a shared lock on the account and refuses with
   `privacy.person_gone` if it is closed or its row is gone. Code that will change the account
   calls `lock_accounts` instead, or two shared locks could deadlock.
2. **The recount,** which makes it safe when a writer forgot the first. A payment hook runs too
   late in its order to lock an account, so it relies on this.

A row written for a bare address after the start is treated as new, as contract 061 does.

## Flows

One job moves each request along. It carries only the request ID. The watch, every 10 minutes,
finds requests with work left and no job for an hour. It also retries starts and holds that were
not logged, which alert after 10 minutes.

| State | Next |
| --- | --- |
| `received` | `checked`, `refused`, `withdrawn` |
| `checked` | `approved` for a deletion, `running` for an export, `refused`, `withdrawn` |
| `approved` | `running`, `refused`, `withdrawn`, or back to `checked` |
| `running` | `done`. A deletion is `held` when only held classes are left. An export can be `refused` or `withdrawn` |
| `held` | `running` when a hold ends |
| `done`, `refused`, `withdrawn` | Final |

Every change is audited in the same transaction. Repeating an action returns the current state.
A stale `If-Match` gets the product's usual 412.

### Ask and check

- **Signed in:** an [action proof](030-auth-and-session-systems.md#flow-one-time-codes) for
  `product.privacy_export` or `product.privacy_deletion`. `ask` claims it with the account
  locked, in the transaction that saves the request as `checked`.
- **Cannot sign in:** account recovery first. If that fails, staff save the request with
  `ask_for`, check who it is, and record how with `confirm_identity`.
- **No account:** the same, and staff check that they control the address. Staff name the one
  colleague who may fetch the file.
- **Someone acting for them:** staff check both people and the authority.
- The reply is a reference, which shows only state and dates and works after the account is
  gone. A second open request gets `privacy.already_asked`. One that a [rule](#whole-people) made
  and that has not started is closed instead, as `replaced`.
- An address is saved without spaces around it. One with a space inside is refused, and so is a
  domain that is not ASCII: write it in its `xn--` form. An account that spells the domain the
  other way still counts as using the address. A row that does is found too, in capitals, in
  any other spelling of the same domain, or with spaces, invisible marks or a last full stop
  around the address. In the name before the `@` only `A` to `Z` are folded, as in
  [contract 061](061-message-delivery-and-consent.md): other letters may be another mailbox.
- An address counts as theirs only if they proved it. Others that
  [`subject_addresses`](061-message-delivery-and-consent.md#whose-rows) finds are shown to
  staff, because one may be a typing mistake that belongs to a stranger. Counting as theirs
  carries over their unsubscribes for it. It does not make [rows that name
  nobody](#rows-that-name-nobody) theirs.

### Approve

Only a deletion needs approval. Staff first see a plan: each class, how many rows, how many more name nobody but have their address, what
happens and why, any concern, and where else to [look](#free-text). Seeing it is audited. The
product says who approves: nobody, or one person.

**A concern always needs a person,** whatever the setting. It alerts, and they place a hold or
approve. There are two:

- an open dispute or pending refund, because the deletion could clear evidence for the bank
- a warning that could not be sent, or bounced, because the real person may not know

A person's approval covers only concerns recorded at least a minute before they read the plan. If a newer one
appears before the start, or a class's deletion rule changes, the request goes back to
`checked` for a new plan and approval. It keeps its warning and waiting time, so frequent
releases cannot put a deletion off for ever. Nor can the app approve what nobody has planned:
`approve` needs the plan's `version` and `read_at`, and refuses with `privacy.look_again` if a rule changed since. A
plan read under changed rules has a new `version`, so an older one never passes.

If there is nobody to warn, the first approval only says so. A second one goes ahead without.

#### Cooling-off

A deletion waits [7
days](../questions.md#q-009--how-long-can-someone-change-their-mind-about-deletion) by default,
and at least 3 when nobody approves. This is the defence against a stolen session.

- Approval sends a warning with the reference and request version, unless one went already. Each ID the product
  returns must be a message of contract 061, or it is refused with `privacy.not_told`. It goes to the
  account's address and any it replaced in the last 30 days, since a thief may have just
  changed it.
- The wait counts from when the provider accepted every warning. If one fails, is skipped or
  bounces, that is a concern, and the wait counts from the person's approval instead.
- If the account's address changes, the request goes back to `checked`, and both warning and
  wait start again.

### Refuse or withdraw

Possible until the start, then refused with `privacy.started`. The reason is a code. The
product owns the wording, including how to complain to the regulator. If `prepared_at` is set,
the person is told which subscriptions were already cancelled. Refusing one class is a `Keep`
in the register, not a refused request.

### Export

One repeatable-read, read-only transaction reads every class whose export is `Marked`, straight
from the register. So no part has export code of its own, and a column is in the file only
because the register says so. Rows go one at a time into a private temporary file: a ZIP with a
JSON file for each table, and a page that lists every class as included, empty, or left out and
why. The person is told it is ready, with no link in the mail.

- **Whose rows.** Those that lead to the person, by [either way](#rows-about-two-people), and
  those written to an address or old ID inside a time staff confirmed. Nothing else.
- **JSON** gives only its listed keys. A mixed list under `Json` still drops anything not
  listed, because it may be about someone else. The page says which columns had unlisted keys,
  and it alerts.
- **`OwnDocument`**, whether a whole column or a key inside `Json`, is written exactly as
  stored: every key, list, order, number and null, at any depth the JSON reader allows. It never
  counts as unlisted and never alerts; the keys around it in a `Json` column keep their own
  rules. The reader (`serde_json`) allows 127 entered containers (limit 128). Because every
  exported row is wrapped in one JSON object, a whole-column `OwnDocument` may nest up to 126
  levels, and one inside a `Json` key up to 125 (the exported `.json` file wraps rows in one
  more array, so a whole-file `serde_json` reader allows one level fewer). A deeper document
  fails that export with an ordinary error and raises `ExportFailed`, never a crash or silent
  gap.
- **A stored file** named by an exported `File` column goes in too, read after the transaction
  ends. One dropped since then is still there for the [settling time](#settings). One that is
  missing, or storage that fails, fails the export.
- **It waits, whole,** while the register differs from the database or the door is shut.

**Left out,** and named on the page with how to ask staff for the rest:

- text that may be about other people, secrets, and any other personal column not marked for
  export
- rows with their address that [name nobody](#rows-that-name-nobody) and are not shown to be
  theirs. For someone with no account, a named staff member also reads the file before passing
  it on
- copies at providers, with what they hold

**Fetching.** Only the person, signed in, or the staff member in `reader_id`, with a fresh
proof for `product.privacy_export` whose target is the request's ID. `open_export` claims it in
its own transaction, audits it, and gives a store link that lasts at most 5 minutes. Anyone
else gets `privacy.not_found`, as if there were no request. A suspended account cannot fetch.

**Keeping.** The file goes after 7 days, or as soon as its account is closed. Its private storage
area is not backed up, and has **its own expiry rule of 30 days,** because after a restore
nothing here remembers a file built since the backup.

**If it fails,** the half-made file goes to `file_removal`, it alerts, and it is built again under
a new key. At its due date it alerts, and staff or the person can close it. Closing it drops
whatever was built. A deletion cannot start while an export is unfinished, and the start removes
a finished one.

### Delete

**Before the start,** the job checks everything below. If all is well it saves `prepared_at`
and asks each part to get ready, outside any lock: the product cancels subscriptions and closes
open checkouts at Stripe. Then it locks the account and request and checks it all again:

| Checked | If not |
| --- | --- |
| Approved, cooling-off over, concerns covered, rules unchanged | Waits, or back to `checked` |
| For `schedule`: the rule still holds, and no session was made or used since the request | Closes as `withdrawn`, reason `no_longer_due`. Every look before the start tests this too |
| The account, and every proved address, still belong to this person | Back to `checked`, with a new warning |
| The account was not closed by something else. Only a deletion may close one | Waits until it is open again |
| No other live account uses one of the addresses | `privacy.address_in_use`. Staff drop the address or refuse |
| The register matches the database, every key and the log are there, no export is unfinished, and the parts are ready | Tries again, and alerts after a day. The whole log is read just before `prepare`, in case a backup was restored since the last look |

**The start** is one transaction, in this order:

1. Close the account: status `deleted`, version raised, sessions and codes ended, methods moved
   to `removed_credential`.
2. Mark the request `running`, with its `erasure_id`, and write a step for each class. A kept
   class is `done` at once.
3. Call the app's [deleted-people hook](#imports). If it fails, so does the start.
4. `start_erasure` for messages, so nothing sends.
5. The product's `stop`: cancel grading, bookings, invitations and jobs waiting for this
   person.
6. Save in each step's `outside_ids` the provider IDs and storage keys it will need.

From here it cannot be undone, but no data has been deleted. The job then writes the start to
the outside log, with those IDs, as part 1. **Clearing refuses to run without `logged_at`.** If a provider ID turns up later, say from a checkout that finished during the start,
`save_outside_id` saves it and empties `logged_at`, so nothing more is cleared or called until the log has it too, in the next
part. Its step goes back to `waiting` if it was `cleared` or `done`. A `done` request takes no
more IDs: `save_outside_id` answers `false`, and the caller deletes that copy itself.

**Confirming a part** locks the request and saves `log_parts`. It sets `logged_at` only if the
parts so far hold every saved ID; otherwise another part follows. If the next part is already
in the log, from a crash or a second job, its IDs are saved to the steps in the same way, and
it is confirmed instead of written.

**Clearing.** Each class is one transaction: lock the account if it is a sign-in class, then
the request, take the hold lock, read the holds, clear, save the counts, mark the step
`cleared`. The order is:

1. Payments, so a late payment finds no person to give access to. They get ready again first,
   in case a checkout finished during the start.
2. Product and library classes, in the register's order.
3. Messages, by kind.
4. Sign-in records, methods, challenges, then the account, because everything before finds the
   person by it. None of the four waits for another that is held.

**Rows that lead to a person only through a row that loses that person go before it,** whatever
the order above says, even if that row is a payment and nobody listed the order. That includes a
product's own column on a payment, or on any row where another class blanks the column that says
whose it is, and every class that shares such a table. If more of them came
late, they are cleared first. While anyone's hold keeps one of them, the row it goes through stays
too, with whatever that row points at, and those classes are `held`.

[Copies elsewhere](#copies-elsewhere) and files go at any time after the log. They use saved
IDs, so a provider that is down holds up nothing else, and one ID it refuses keeps out no other.
**A file that came after the start goes into the log, as a further part, before its row goes.** A held class with rows for this person
is skipped, and the rest carry on, the account included. Only a hold on the account class keeps
the address in use.

**Counting again.** After the settling time, each cleared class is counted. Leftovers are
cleared and counted again after another settling time. With none, the step is `done`. Leftovers
three times running alert, because something is still writing.

**Finish.** Once every step is `done`, the log is read again, because a request that is done takes no
more IDs. With no file waiting for removal, every class in the current
register is counted once more. One with rows left goes back to `waiting`, and one this request never had gets a step, as it does at the start of each run. A step whose class was renamed or split moves to the new names, and its proof stays. One whose class is now kept is `done`, and one that was kept and is now cleared starts again. It alerts with `was_kept`, and staff look by hand for copies elsewhere, and for rows that led to the person through one that is blank by now. If there are none, the person is cleared from this request, their other
requests and their ended holds, and it is `done`.

| Crash or failure | What happens |
| --- | --- |
| Before the start commits | Nothing here changed. `prepared_at` says if something outside did |
| Before a log part is confirmed | It is written, or read back if it is there, and confirmed |
| During a class or a provider call | The class rolls back whole, or the call repeats. "Already gone" counts as success |
| One class fails 5 times | Alerts and keeps trying. Classes that must follow it wait. A subscription found still live alerts at once |

**Shells.** A separate job calls
[`remove_shell`](030-auth-and-session-systems.md#forgetting-and-exporting-an-account) once no
open request names the person and no class has a row for them, or a kept column on the shell itself.

### Timed deletion

Runs daily, one class at a time, each after those it lists as going first. For each it checks the
outside log, reads the database time once, works out the cutoff in calendar months or days, and deletes
only what is strictly older, newest first. Each batch of 500 is one transaction: hold lock,
holds, delete, counts. The count before it reads the holds but does not keep the lock, so a new
hold need not wait for it. A batch follows a chain of rows for at most 1,000 steps. What it leaves
because of that is alerted.

| | |
| --- | --- |
| Dry run first | A new or changed rule deletes nothing until a dry run of that exact rule is confirmed |
| Too many | A run that would delete over 20 rows and over 10% of the class stops before deleting. Held and blocked rows do not count as deleted, and the class includes rows with no date. The same goes for whole people. Confirming it, or the dry run, allows one run at that cutoff for at most that many rows |
| Undated, or still pointed at | Not deleted. Counted as `undated` or `blocked`, and alerted. A row with no date column of its own, or in a `WithRow` class, goes with the row it hangs on, through any number of tables. If anything that points at an old row, or at one going along, is held or must stay, they all stay. Each row is locked before what points at it is looked for, and only a row that was looked at is deleted. It belongs to whoever it led to at that moment |
| Held | Those rows are skipped. A part that can only delete for everyone at once pauses the whole class |
| Order that matters | A class may bring its own code. Marks go before the answers they grade, and answers before the attempt |
| Text stored twice | The product's own code. Both copies are blanked in one transaction. If they do not match, neither is touched and it alerts |
| Not running | Alerts when a class with a period has had no finished real run for 2 days. One that never finished counts from its own first try, or from when it was first seen |
| Crash | The next run carries on |

#### Whole people

"Delete members two years after they leave" makes an ordinary deletion request each, with
`asked_by` set to `schedule`. The product's rule is SQL that gives each `person_id` and `left_at`. No `left_at` in any row
means that they have not left. Someone who signed in, or whose last request to be deleted was
closed, counts from that day if it is later. A sign-in older than any session the app keeps
cannot be seen, so such an app gives a later `left_at` itself.

## Imports

**An app that still imports people, or lets someone claim an old account, keeps its own list of
who was deleted,** and drops it when the old system is retired. Underlay gives it one hook,
`before_delete`, called in [the start](#delete) with the account locked and before anything is
cleared. A restore calls it again, so it must be safe to repeat.

- **Every import and claim takes the same account locks, then the list's own lock, and reads
  the list before it writes.** The hook takes the list's lock exclusively. Someone with no
  account has no other lock to share.
- The hook refuses if another live record has the same address or old ID, and staff decide. In
  a restore it only adds to the list, because that check was passed the first time and an older
  copy could fail it for ever.
- A match is skipped and counted, never merged, even if the person has come back. Signing up
  again is their own decision, and the list never blocks it.
- The list is personal data, registered as `Keep`.

Acme Sailing, an invented club, copies members from an old system each night. One batch:

1. Find every account that exists, by old ID and by address, and lock them in ID order.
2. Take the list's lock, shared, and read the list for **every** member, new ones included.
3. Drop and count each match. Nothing has been written, so there is nothing to undo.
4. For the rest, insert the new accounts in address order, then fill gaps only, comparing with
   the rows as they are now.

If an insert finds that the address now has an account, the whole batch rolls back and starts
again, so that step 1 can lock it. Inserting after the list's lock is safe, because nobody can
be waiting for an account that does not exist yet. A sign-up that also claims an old account
takes the list's lock in 030's `may_create`, before its account is inserted.

## Free Text

- **What they wrote for themselves, or others wrote for them to read,** such as answers and
  feedback, goes with its row in every copy, or is blanked where the row stays. It is exported,
  with another writer shown by role.
- **What they wrote where others are named,** such as messages, goes the same way, but an
  export leaves it out. Staff who need it place a hold.
- **What someone else's record says about them** cannot be found from their ID. The plan lists
  likely places to look. Where nobody approves, nobody looks, and the privacy notice says so.
- **Text given to a machine,** such as an error message, is kept for days at most.

Unlinking text from its writer is not deletion.

## Copies Elsewhere

Each is a class with its own step and no tables. An ID we still hold counts as one row. The
product makes the call; Underlay runs, retries and records it. Before each try, one transaction
takes the hold lock, reads the holds and saves `calling_at`.

- **Mail provider.** Its history expires on its own setting, as short as it can be. Its list of
  blocked addresses stays, or mail could restart.
- **File store.** Delete every version. Old versions expire no later than backups do.
- **Error tracking, analytics, AI services.** Send no names or text. Otherwise delete through
  their own call, or let it expire within days and say so.
- **Backups** are not edited. They age out, and a restore [deletes again](#restoring-a-backup).

### Stripe

Payment records [must be
kept](062-payment-event-intake.md#personal-data-and-deleting-a-person), and their IDs lead to a
name and card details at Stripe. The privacy notice says so. The Stripe step [deletes the
customer](https://docs.stripe.com/api/customers/delete), which removes saved cards and stops
new charges. The payments, and what was typed at checkout, stay there.

**Clearing old payment records stays off** until
[Q-012](../questions.md#q-012--should-we-ask-stripe-for-its-redaction-tool) is settled.
Deleting ours first would lose the IDs needed to clear Stripe's copy.

## Restoring a Backup

This is the one runbook for contracts 061, 062 and this one. Their restore sections own what
each command does; this owns the order.

A restored database has forgotten recent deletions and holds. **The outside log remembers
them.**

| The outside log | |
| --- | --- |
| Entries | Deletion started, hold placed. Each has all the columns of its row. A start also has every step's class and `outside_ids`. An ID found later goes in a further part, numbered from 1 with no gaps, and the parts are read as one entry |
| Where | Private storage, apart from the database and its backups, under different access. One [create-only](../../../rust/crates/underlay-storage/src/blob/adapter.rs) file per part, named by kind, row ID and number. A name already there is never overwritten. A hold's must match its row, or it alerts |
| Protected by | Sealed and signed with one secret from settings, so a planted or changed file is refused. An older secret stays in settings while an entry made with it exists |
| Kept | As long as the oldest backup that could be restored, plus 7 days, counted from an entry's last part, or from the restore that last put it back. See [Q-010](../questions.md#q-010--how-long-do-we-keep-backups-and-where-does-the-deletion-log-live) |

**The door** is shut while the restore number in settings differs from `restore_mark`. Every
web request then gets a 503 with `privacy.restoring`, except unsubscribes, provider events and
the commands below. Workers run only what these steps need.

**A restore nobody announced** also shuts it. At start-up and every 10 minutes, the app lists the log and
then looks for each start, hold and part in the database. A missing start or hold means a
restore, however recent. **So does a part numbered above the request's `log_parts`.** The one
exception is the very next part while `logged_at` is null: that is a write not yet
[confirmed](#delete), and confirming it adds its IDs before anything is cleared.

**A part missing before a request's last one,** which this database never had, alerts, and `restore` stops until it is
back, because nobody can say what it named.

The schedule looks again before each class, and a deletion before it starts. Between two looks a restore goes unnoticed, so stop
every machine before you restore a backup.

If the log cannot be listed, deletions wait and it alerts. A `seen_at` over 6 hours old may mean a
restore, so that shuts it too. Someone then raises the number, or confirms with `not_restored`
that the app was only switched off. That is audited, and refused while anything logged is
missing.

**An entry that cannot be opened,** for a hold the database lacks, counts as missing, because
nobody can say what it is. So anyone who can write to the log's storage can shut the door, but
never open it or free a held row. Remove the file to open it again.

**The steps:**

1. **Shut the door.** Stop the apps, workers and schedules. Restore the database.
2. **Raise the restore number** in settings. It is [the one contract 061
   uses](061-message-delivery-and-consent.md#restoring-a-backup), so messages and payments are
   held too. Update the schema and start again.
3. **Payments:** let catch-up finish, as [contract
   062](062-payment-event-intake.md#restore-a-backup) says. Until then a cancelled subscription
   still looks live, and hooks may give access back to someone deleted.
4. **Run `restore`** until it opens the door.
5. **Payments:** clear what is left over, [make lost matches
   again](062-payment-event-intake.md#restore-a-backup), and lift the hold. Begin no new deletion
   before that.
6. **Timed deletion:** run the schedule. `too_many` is likely here; confirm it.
7. **Messages:** run `recover_stops`, look at [what is
   lost](061-message-delivery-and-consent.md#what-is-lost), and release mail.

**`restore`** is one command, safe to repeat after a crash. It returns what this run put back,
and which classes still wait. The audit row `restore_began` keeps what each run closed or sent
back, even if it then crashes. It:

1. reads the whole log, and stops if an entry cannot be opened or the register does not match
2. adds back each missing hold, and lists them. One that ended since the backup is live until
   someone ends it again, which is the safe side
3. closes each export whose identity was checked, as `restored`, and drops every export file,
   because either may have been refused or withdrawn since the backup. People ask again
4. sends each approved deletion that had not started, and has no entry, back to `checked`, with
   a new warning and wait. So one withdrawn since the backup is not simply carried out
5. runs the start again for each entry the database has not started, with its first
   `erasure_id`, `started_at` and confirmed times, and without the checks it passed the first
   time. It first closes that person's other open requests as `replaced`. If one of them started
   already, that one takes over the account and the logged IDs. The logged one then clears only what
   an address or old ID that it alone knew leads to, or is closed if there is none. That holds
   too if the other one has already finished. The request and its
   steps are made from the entry if the backup lacks them. Someone missing from the backup has
   no account to close, and the rest of the start still runs
6. **adds the logged `outside_ids` to each step,** beside any the restored rows give, in that
   same transaction. So a Stripe customer or file made after the backup is still removed, though
   no row or account here mentions it. A start the database already has gets them too if its
   `log_parts` is behind, and a step already `cleared` or `done` goes back to `waiting`. `log_parts` becomes
   the last part's number. An ID the log lacks goes in the next part before anything is cleared
7. clears, as [above](#delete). A provider step runs from its saved IDs alone
8. saves the number and opens the door, once every part in the log is in the database, and
   nothing is left to clear but held classes and providers that have not answered

If the log cannot be read, the door stays shut unless someone opens it with a named, audited
override, which closes exports in the same way. If log and database are both lost, that is a personal data breach to assess.
Requests, approvals and withdrawals made since the backup are always lost, and the product
tells people to ask again.

Practise it before the first real deletion, and yearly.

## The Seam

The product owns its classes, periods, reasons, wording and screens, who may approve, calls to
providers, and correcting data. Underlay owns the rest, in a new crate, `underlay-privacy`.
Names may be tidied while building; the split may not.

```rust
pub struct Class {
    pub name: &'static str,
    pub tables: Vec<Table>,          // every column it owns, with its type and marks
    pub views: Vec<&'static str>,    // materialised views to refresh after clearing
    pub on_delete: OnDelete,         // Delete | Blank, for the marked columns | Keep { reason }
    pub limit: Limit,                // After(period), from each table's date | WithRow(class)
                                     //   | None { why }
    pub export: Export,              // Marked, for the marked columns | LeftOut { why }
    pub after: Vec<&'static str>,    // classes that must be cleared first
    pub hold: CanHold,               // Yes: every delete asks first | No { why }
}
```

Each choice also has `Unsorted`, which the check refuses. `Register::new` adds the parts
together, and `renamed` gives a class an old name. `Privacy::start` makes the start-up check,
and `paused_by` says why work must wait.

A **`Part`** owns some classes. `Tables` does all of it from `Class` alone; a product writes
its own only when order or a provider matters. An export needs only `Tables`.

| `Part` | |
| --- | --- |
| `classes` | Those it clears with its own code. The register clears the rest |
| `addresses` | Other addresses on their rows, for staff to look at |
| `concerns` | Why a person must approve, and when each reason was recorded |
| `prepare` | Outside any transaction: cancel what could still charge. Deletes nothing |
| `ready` | With the account locked, just before the start: refuse while something could still charge. Reads only |
| `stop` | In the start: stop what is waiting to happen. Returns the IDs for providers and the storage keys. Someone with no rows is not an error |
| `clear_outside` | Outside any transaction: delete a provider's copy |
| `clear` | One class for one person, on the open transaction. The register counts what is left |

Sign-in is built in. `Messages` and `PaymentLinks`, each behind a feature, are the parts for
contracts 061 and 062. The app's own part cancels at Stripe and deletes the customer there. A
class whose old rows must go in an order brings its own `RemoveOld`. A call that hangs for a
minute or panics counts as failed, and stops no other class.

The product also supplies `TellReady` (queues the message that an export is ready, in the
transaction that finishes it), `replaced_addresses` (those an account gave up since a given time),
`warn` (queues the warning through contract 061 and returns the message IDs), its rules about
[whole people](#whole-people) and [`before_delete`](#imports), which does nothing by default.

`Privacy` offers:

- in the caller's transaction: `ask`, `may_delete(conn, class, person)`, where no person means
  a row that names nobody or rows of everyone, and `save_outside_id`. `still_here(conn,
  person)`, `name_file` and `drop_file` need no `Privacy`
- for the person: `request_status`, `person_requests`, `export_access` (shares `open_export`'s
  check, without spending a proof or auditing), `withdraw`, `open_export`
- for staff: `ask_for`, `open_requests`, `list_requests` (paged, names nobody, says whether a
  finished file waits for that reader; the groups are open, closed, all and overdue, where
  overdue is open and due before the database's `now()`; `limit: 0` gives an empty page with
  the true `total`), `open_request`, which is audited because it shows who it
  is about, `confirm_identity`, `plan`, `change_known_as`, `approve`, `refuse`, `open_export`,
  `place_hold`, `end_hold`, `live_holds`, `ended_holds`, `hold`, `confirm_run`
  (`list_requests`, `person_requests`, `export_access`, `open_requests`, `open_request`,
  `live_holds`, `ended_holds` and `hold` do not check who is signed in; the product decides who
  may call them, and `open_export` makes the real proof-checked read)
- for operators: `run_schedule`, `restore`, `not_restored`, `open_without_log`
- for the app: `allow_deletions`, once the parts have started, `register_jobs`, the two tasks that schedule them, `is_open` and the `door`

Job handlers and staff list queries come with the crate. A command line and TypeScript types
wait until an app needs them.
Types that hold personal data cannot be printed or logged. The tests stop the work between any two
waits, so no build has a way to.

## Three Unlike Apps

All three are invented to test the seam.

| | Harbour Rowing Union: membership body | Larkfield: evening classes | Brightwell: workplace training |
| --- | --- | --- | --- |
| Who approves | Nobody. A volunteer reads alerts | A privacy lead | The employer's named person |
| Classes of its own | Members, entries. `Tables` does both | Answers and marks from a shared library, tutor messages | Training records, kept for the employer's period, with their own copy of the name |
| Time limit on people | Two years after leaving | None | When the employer's contract ends |
| Imports | An old member list, so it keeps a list of who was deleted | None | Weekly staff lists. These are new information: they make a new account and bring nothing back |

## Settings

| Setting | Default | Limits |
| --- | --- | --- |
| Reply to requests within | 30 days | 30 at most. Alerts 7 days before |
| Cooling-off | 7 days | 0–14. At least 3 when nobody approves |
| Who approves | None. The product must choose | `nobody` or `one_person` |
| Settling time | 1 hour | Longer than any job lease or request. An upload may take half of it, and at most 20 minutes |
| How to ask staff, and what providers hold | None. The product must write both | Shown on the export's page |
| Export store | None. The product must set it | Private, not backed up, with its own expiry of 30 days |
| Oldest backup kept; keep proof for | None. The product must set both | Proof outlives the outside log |
| Restore number | 0 | The same value as contract 061 |
| Outside log and its secret | None. The product must set both | At least 32 random bytes. Each environment needs its own secret and its own storage, or one finds the other's holds missing and shuts its door |

A bad setting that a built step uses stops start-up.

## Build Steps

All steps finish before the first product's full launch (Tom, 2026-12-22). Each is one Underlay
change that is safe to adopt alone. Consumers pin the merged commit under the [temporary commit
pin](023-release-and-compatibility-rollout.md#temporary-commit-pin). One release
follows step 5.

**A condition of adoption: no app deletes a real person before it adopts step 4,** because
nothing here can log or repeat a deletion made by other code. Earlier requests wait, and the
person is told when. Adoption is proved on the local stack, with made-up people.

| Step | Underlay adds | A product adopts | A product deletes |
| --- | --- | --- | --- |
| 1. Register (built) | The crate, all tables, `Class`, `Tables`, the draft command, the check | Its register, and the check in its tests | Nothing |
| 2. Time and holds (built) | Outside log, holds, `may_delete`, schedule, file removal and its lock, the door, and `restore` for holds. 030's `removed_credential` | The log and its secret, the runbook, `may_delete` in every other delete, the file lock wherever a row names a file, then one class at a time | Each clean-up job as its class moves |
| 3. Export (built) | Requests, identity checks, the file, and [rows about two people](#rows-about-two-people) | The request page, wording, action proof, and the 30-day expiry rule | Its export builder, file job and links |
| 4. Deletion (built) | Approval, warning, start, `still_here`, clearing, whole people, and `restore` for deletions. 030's close, forget and shell removal | `stop`, `prepare`, provider steps, and `still_here` in late writers. If it imports people, the hook, the list and the locks | Its deletion runner and list of tables |
| 5. Clean up (built) | Clean-up of old proof, staff and person reads, and `Table::export_note` | A last comparison | Its old request tables and direct `privacy.*` queries |

Each needs only the ones above it, except that 3 needs step 3 of contract 030, and 4 needs step
2 of both 061 and 062. Until messages or payments land, the product registers its own tables
for them, and gives the old names when it moves.

**The way back** is the previous build, with these limits:

- **Step 2.** Turn the class off and the old job on, but only if that job calls `may_delete` or
  no hold is live. Never run both. Each class first runs dry beside the old job, and the counts
  must agree.
- **Step 4.** The previous build runs with its own deletion switched off. Requests wait, and so
  does a deletion that has started, with the person already closed and nothing sent. Once
  anyone has been deleted, imports stay off in any build that does not read the list.
- **Step 5.** Restore the tables from the final copy, kept 30 days.

Step 4 carries the most risk, so it is adopted alone, with a restore practised first. Open
requests are moved across with `ask`, keeping their dates. After it, nothing else calls
`start_erasure`, `forget_account` or either `forget_person`, so one person never has two
erasures.

## Proof

Existing tests move with the behaviour and keep their assertions. New tests, in Underlay, on
real Postgres:

- **Check.** Each failure it lists. It passes on the schemas of 030, 060, 061, 062 and this
  contract. With an unlisted column at start-up the app serves, and a running deletion does not
  finish
- **Completeness.** Fill every column for two people with recognisable values and delete them
  in turn. Each value is then only where the register says, in tables, jobs, logs and files
- **Rows.** Every row a `CHECK` should refuse. No name, address, text, row ID or payment ID in
  a step, audit row, job or error
- **Crash and repeat.** Stop between every two statements of a deletion, export and restore.
  Run every call twice, and twice at once. Storage, Stripe and the log each fail, time out, and
  succeed without telling us
- **Holds.** Hold sign-in records, methods and account, each alone. The other two are cleared,
  the held one is complete and signs nobody in, and it clears once the hold ends. While methods
  are held, a new account can use the same address, Google account and passkey. Under a hold, a
  removed passkey, changed password or replaced authenticator fails at once and is kept
- **Files.** Copy, upload and delete at every point of the removal job, with a crash either side
  of the storage call. No row is left naming a deleted file, and no unnamed file stays
- **Races.** A hold, job, webhook, payment, sign-up, import, sign-in, withdrawal and dispute at
  every point of a deletion. All lock users of 030, 061, 062 and this contract together: no
  deadlock is left unresolved. Rename, split and move a class under a live hold
- **Other people.** One address with an earlier owner, this person, then a later one, all with
  rows that name nobody. Clear, count, export and restore, with and without a confirmed time,
  and with a hold that ends later: only rows inside it are touched, and the deletion finishes.
  Fetch with a wrong person, session, target or used proof
- **Coming back.** The Acme import before, during and after a deletion, with a changed address,
  and with no account. A batch with a match before, between and after new members: every new one
  is saved. A batch beside another, and beside a sign-up, with one new address. A scheduled
  deletion for someone who comes back
- **Time.** Either side of a cutoff, and a wrong period in a class of 400
- **Restore.** A backup from before a deletion, a hold, a hold ending, a withdrawal, a changed
  address, a second request, a cancelled subscription, and the person's own sign-up. The same
  without raising the number, from a day-old and a ten-minute-old backup. A changed, planted or
  missing entry. An account, Stripe customer and file made after the backup, and a customer
  found after the start: all are gone, with a crash between any two steps, and after a second
  restore. A ten-minute-old backup from between a start's first part and a later one, number not
  raised, with the real request still running and already `done`: the door shuts, and the later
  customer and file go. A crash between writing and confirming a part, with another ID saved
  meanwhile: the door stays open and both IDs are logged
- **The three apps above,** Harbour with no staff action at all

## Security and Privacy Review

A reviewer who did not write the code does both parts. Findings are fixed or accepted by Tom. A
serious finding stops the next step.

**Review A, before step 1 is merged.** Every table with its nulls, keys, indexes and checks;
what each kept record gives away, alone and joined to others; the outside log; the class form
and what the check cannot see; the lock order against 030, 061 and 062. The same reviewer reads
step 4, and the file lock in step 2, before each is merged. They try to get someone else's data
deleted or exported, held data deleted, someone brought back, a deletion that never ends, a
deadlock, or a deletion planted in the log.

**Review B, after step 4 and before step 5 and full launch.** On the local stack, for each
product:

- its register, column by column, and every delete of a class it says can be held
- who can ask, approve, hold, fetch and restore, and whether audit shows it
- one made-up person's export, read by a human for other people's data, then their full
  deletion and a search of the database, files, logs and Stripe's test account
- the runbook, followed by someone who did not write it, with imports and claims run after
- what each provider still holds, against the privacy notice

Out of scope: providers, hosting and legal advice. A lawyer confirms the periods and reasons.
