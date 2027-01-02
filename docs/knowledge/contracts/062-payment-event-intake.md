# Contract: Payment Event Intake

Status: decided 2026-12-23. Steps 1 to 5 of the [build steps](#build-steps) are built,
and [Review B](#review-b-done) of steps 1 to 4 is done. Removing old payments stays off
until [Q-012](../questions.md#q-012--should-we-ask-stripe-for-its-redaction-tool) is settled.
Owner: repo maintainers
Depends on: `021-database-migration-and-schema-workflow.md`,
`023-release-and-compatibility-rollout.md`,
`030-auth-and-session-systems.md`, `060-jobs-events-and-operator-systems.md`,
`061-message-delivery-and-consent.md`

## Purpose

Take each payment provider event once, check it is real, keep payment and
subscription state right when events come late, twice or out of order, and tell the
product what changed.

Underlay owns this under the
[Who owns what](../architecture/product-guardrails.md#who-owns-what) ruling. It uses
the job queue, dead letters and timed shutdown in
[contract 060](060-jobs-events-and-operator-systems.md). There is no second queue.

It is shaped like Stripe, the only provider in use. There is no general provider
layer. What each product adopts, deletes and must watch for is planned with that
product, not in this public file.

## The Main Idea

**An event says that something changed. Stripe's current object says what is true.**

Stripe [does not promise order](https://docs.stripe.com/webhooks), and event times are
whole seconds. So Underlay stores the event, answers, then reads the current object from
Stripe and records what it finds. Late, repeated and reordered events all lead to the
same read and the same answer.

| Taken from the signed event | Read from Stripe |
| --- | --- |
| Event ID, kind, account, test or live, object ID | Status, amounts, dates, items, refunds, disputes |

The event's time is shown to staff. Nothing is ordered by it.

## Words Used Here

| Word | Meaning |
| --- | --- |
| Account | One Stripe account in one mode, test or live |
| Record | The product's own row a payment is for, such as an order |
| Purpose | Which of a record's payments this is. `main` unless the product says otherwise |
| Payment | One thing someone was asked to pay for: a checkout, an invoice or a direct payment |
| Live payment | One that is `open`, `processing` or `unknown`. Stripe may still take the money |
| Asked for | A payment someone may already be able to pay: `asked_at` is set, a Stripe object is linked to it, or the account is [held](#holding). So one found at Stripe always counts |
| Settled | Paid as asked, before any refund or dispute |
| Kept | What is left of the money after refunds and disputes |
| Unmatched | Real money or a real subscription with no known record |
| Stuck | An event Underlay stopped retrying. It stays visible |

## Rules

1. **Check first.** Nothing is parsed before the signature passes, and nothing is
   stored or acted on before the account and mode pass.
2. **Store before answering.** Stripe gets a 200 only once the event is committed, and
   only when something is sure to finish it.
3. **An event counts once.** The same event ID is never stored twice.
4. **Never backwards.** Only a newer read replaces an older one. See
   [the read ticket](#the-read-ticket).
5. **One transaction.** Underlay's change and the product's change commit together. The
   one exception is a [hook that keeps failing](#retry-and-give-up), and then
   `told_version` shows that the product has not been told.
6. **Money is never refused.** A payment that is late, unmatched or the wrong amount
   is still recorded. It is flagged, and one that is less than was asked is not settled.
7. **Nothing is dropped silently.** Every signed event for our account ends as
   applied, ignored by kind, or stuck.
8. **No card data and no event bodies at rest.** See
   [what is not stored](#what-is-not-stored).
9. **Underlay never moves money.** It only reads from Stripe. The product makes every
   call that charges or refunds, after asking [`may_ask`](#ask).
10. **Unknown means not paid.** A status we do not recognise gives nothing and raises
    an alert.
11. **One record, one payment at a time.** A record and purpose never has two live
    payments that we asked for, and a paid one is asked for again only on purpose.
12. **Everything stays within one account.** Every lookup, by our ID or Stripe's, uses the
    event's own account. An ID that belongs to another account is unmatched and alerts, so
    a test payment can never settle a live record.

## Stored Shapes

These are the hardest to change after launch, so they come first. They live in a new
`payment` schema, beside any tables a product already has. Step 1 creates all of them
except the subscription tables. The
[growth rules in contract 030](030-auth-and-session-systems.md#stored-shapes) apply:
new columns are nullable or defaulted, growing lists are text checked in Rust, and
products copy numbered migrations.

The tables are in
[the base migration](../../../rust/crates/underlay-payments/migrations/0001_create_payment_tables.sql),
with the additive `uncollectible` column in
[migration 0003](../../../rust/crates/underlay-payments/migrations/0003_add_payment_uncollectible.sql)
and indexes for the staff lists in
[migration 0004](../../../rust/crates/underlay-payments/migrations/0004_add_list_indexes.sql).
With subscriptions, [migration 0005](../../../rust/crates/underlay-payments/migrations/0005_add_subscription_payment_index.sql)
adds one more.
`check_schema` compares a database with them at start-up and names what is missing. It
allows extras, so an older build runs against a newer schema.

In the tables below:

- Times are `TIMESTAMPTZ`. "Now" is a default of `now()`. Every table has `created_at`
  (not null, now), and every table with changing rows has `updated_at` (the same). On a refund or dispute it moves
  only when something changed, or its payment got another person.
- Amounts are `BIGINT`, whole numbers in the currency's smallest unit, and `CHECK`ed not
  negative. A currency is three small letters, `CHECK`ed, in a column beside its amount.
- **No foreign key leaves the schema,** so deleting a user can never delete a payment. A
  `person_id` belongs to the product.
- **Inside the schema,** a row that belongs to a payment points at
  `(account_id, payment_id)`, so it can never belong to a payment in another account.
- Every `account_id` is a foreign key to `payment.account`, `ON DELETE RESTRICT`, and is
  never changed.

Subscription tables are a separate migration behind the `subscriptions` feature. A
product without subscriptions has neither.

### Account: `payment.account`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id` | `UUID` | No | Primary key |
| `name` | `TEXT` | No | The product's name for it, such as `main`. Unique |
| `provider_account_id` | `TEXT` | No | `acct_…`, as Stripe reports it. Never updated |
| `mode` | `TEXT` | No | `CHECK`: `test`, `live`. As Stripe reports it. Never updated |
| `api_key_fingerprint` | `BYTEA` | No | SHA-256 of the last key Stripe confirmed |
| `checked_at` | time | No | When Stripe last confirmed that key's account and mode |
| `proved_secrets` | `BYTEA[]` | No | Default empty. SHA-256 of each signing secret [proved](#receive-and-verify) to belong to this account |
| `caught_up_to` | time | No | Everything before this has been [caught up](#catch-up). Set when the row is made. Only catch-up moves it |
| `restore_number` | `INTEGER` | No | Default 0. The last [restore](#restore-a-backup) this account was released from |
| `held_since`, `held_reason` | time, `TEXT` | Yes | Set when catch-up finds a [missing event](#missing-events) or a [lost row](#left-over). Anything found before `held_since` does not keep the hold on |
| `retired_at` | time | Yes | Set on purpose when an account is no longer used. Refused while it has a live payment or a subscription that is not final, unless staff give a reason, for an account Stripe has closed. That ends them here |

Unique: `(provider_account_id, mode)`, because the two modes of one account may share an
ID.

| `CHECK` | Stops |
| --- | --- |
| `held_since` and `held_reason` are null together | A hold nobody can explain |
| `restore_number` is not negative | |

The row is made only after both [start-up reads](#start-up) succeed, so there is no
unproved account. If it is made while the restore number in settings is above 0, the old row
may have been lost, so `caught_up_to` starts 29 days earlier and the account starts held.

Grows by: another account is another row.

### Event: `payment.provider_event`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id`, `account_id` | `UUID` | No | `id` is the primary key |
| `event_id`, `kind` | `TEXT` | No | As Stripe sent them |
| `object_id` | `TEXT` | Yes | The object the event is about. Null for unsupported kinds, because it may name a customer |
| `source` | `TEXT` | No | `webhook`, `catch_up`, or `restore` for one found while [held after a restore](#restore-a-backup). Catch-up also puts its own word on one that [set the hold](#missing-events) |
| `status` | `TEXT` | No | `received`, `applied`, `ignored` or `stuck` |
| `settled_at` | time | Yes | Set when our rows include the event |
| `reason` | `TEXT` | Yes | A short fixed word |
| `attempts` | `INTEGER` | No | Default 0. Tries by our own read. Not negative |
| `next_attempt_at` | time | Yes | |
| `payment_id` | `UUID` | Yes | What it led to. Foreign key with `account_id`, `ON DELETE CASCADE` |
| `occurred_at`, `received_at` | time | No | Stripe's time; the database's (now) |

Unique: `(account_id, event_id)`. Other indexes: `(account_id, object_id)`;
`(payment_id)`; `(next_attempt_at)` where `received`; `(status, received_at)`;
`(account_id, received_at DESC, id DESC)`.

| `CHECK` | Stops |
| --- | --- |
| `ignored`: no `object_id`, `payment_id` or `settled_at` | Keeping a customer's ID, or counting an event nobody read |
| `stuck` has a `reason` | An event that gave up without saying why |

An event may be `stuck` with `settled_at` set when the read was saved after a failing
product hook. A stuck event without it still needs a successful read.

Grows by: a new kind is text.

### Payment: `payment.payment`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id`, `account_id` | `UUID` | No | `id` is the primary key. Unique together, for the foreign keys |
| `source` | `TEXT` | No | `expected` or `found` |
| `record_kind`, `record_id` | `TEXT` | Yes | The product's record. Null when unmatched. Never a person |
| `purpose` | `TEXT` | No | Default `main`. `subscription` is ours, for a subscription's own payments, and `expect` refuses it |
| `asks_again` | `BOOLEAN` | No | Default false. The product meant to ask again for something already paid |
| `person_id` | `UUID` | Yes | Null for someone with no account, or once cleared. An unmatched one can have one: see [A second subscription](#a-second-subscription-from-one-ask) |
| `erasure_id` | `UUID` | Yes | Foreign key, `ON DELETE RESTRICT`. Set once the person is cleared |
| `expected_currency`, `amount_expected`, `amount_rule` | `TEXT`, amount, `TEXT` | Yes | What was asked. The rule is `exact`, or `up_to` when Stripe may apply a discount |
| `status` | `TEXT` | No | `open`, `processing`, `paid`, `ended` or `unknown`. See [below](#from-stripes-status-to-ours) |
| `currency` | `TEXT` | Yes | What Stripe reports. Null until it reports something |
| `amount_paid` | amount | No | Default 0. All money taken so far, in `currency` |
| `amount_credit` | amount | No | Default 0. The customer's Stripe credit used instead of money |
| `amount_discount` | amount | No | Default 0. Stripe's own discount |
| `amount_credited_back` | amount | No | Default 0. Given back by a credit note in a way that is not a refund |
| `paid_at` | time | Yes | When Stripe says it was first paid. If it gives no time, as for a free checkout, the time of the first read that saw it paid |
| `paid_outside` | `BOOLEAN` | No | Default false. Marked paid in Stripe with no card payment, such as a bank transfer |
| `uncollectible` | `BOOLEAN` | No | Default false. True only while the invoice last read is marked uncollectible in Stripe. Older and imported rows read as false until their next read. Not an alert or attention flag |
| `attention` | `TEXT[]` | No | Default empty. [Why staff should look](#attention) |
| `asked_at` | time | Yes | First time the product was cleared to call Stripe |
| `read_ticket`, `applied_ticket` | `BIGINT` | No | Default 0. [The read ticket](#the-read-ticket) |
| `applied_read_at` | time | Yes | When the applied read started |
| `version`, `told_version` | `BIGINT` | No | Default 0. What we know, and what the product's hook has committed |
| `merged_into` | `UUID` | Yes | Foreign key with `account_id` to this table, `ON DELETE CASCADE`. See [Moved objects](#moved-objects) |

Unique: `(record_kind, record_id, purpose)` where `source` is `expected` and `status` is
not `paid` or `ended`. Other indexes: `(record_kind, record_id, purpose)`; `(person_id)`;
`(erasure_id)`; `(merged_into)`; `(account_id, status)` where not `paid` or `ended`;
`(id)` where `told_version < version`; `(updated_at)` where `attention` is not empty;
`(created_at DESC, id DESC)`.

| `CHECK` | Stops |
| --- | --- |
| `record_kind` and `record_id` are null together | Half a record |
| With an `erasure_id`, no `person_id` | A cleared row that still names someone |
| The three expected columns are all null or all set | A payment compared with half of what was asked |
| `expected` has a record and an expected amount | A payment we asked for but cannot check |
| No `currency`: every other Stripe amount is 0 | Money in an unknown currency |
| `paid_at` is set exactly when `paid` | A paid row with no time |
| `applied_ticket <= read_ticket`, and `applied_read_at` is null exactly when `applied_ticket` is 0 | A read nobody asked for |
| `told_version <= version` | Telling the product something we do not know |
| `merged_into`: `ended`, `amount_paid` 0, not itself | Counting the same money twice |

**Two currencies on purpose.** What was asked and what Stripe reports are kept apart, so
£50.00 expected and ¥5000 paid can never look the same. If a customer pays in their own
currency through Stripe's Adaptive Pricing, Stripe still
[reports ours](https://docs.stripe.com/payments/currencies/localize-prices/adaptive-pricing).

**No stored refund or dispute totals.** They are worked out from the rows, so they cannot
disagree with them.

**Status moves.** `open`, `processing` and `unknown` move freely between themselves, and to
`paid` or `ended`. `ended` moves only to `paid`, when money arrives anyway. `paid` stays
`paid`: refunds and disputes have their own rows. The one exception is an unmatched payment
whose money turns out to [belong to another](#moved-objects). So no read can ever make a
second live payment for a record, and the unique index can never refuse real money.

Grows by: a new status, rule, purpose or flag is text.

### Stripe IDs: `payment.payment_object`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `account_id`, `object_id` | `UUID`, `TEXT` | No | Primary key: both. So one Stripe object never belongs to two payments |
| `kind` | `TEXT` | No | `checkout_session`, `payment_intent`, `invoice` or `charge` |
| `payment_id` | `UUID` | No | Foreign key with `account_id`, `ON DELETE CASCADE` |

Other index: `(payment_id)`.

Grows by: a new Stripe object is another row.

### Refund: `payment.refund`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id`, `account_id` | `UUID` | No | `id` is the primary key |
| `payment_id` | `UUID` | No | Foreign key with `account_id`, `ON DELETE CASCADE` |
| `provider_refund_id` | `TEXT` | No | Unique with `account_id` |
| `amount`, `currency` | amount, `TEXT` | No | |
| `status` | `TEXT` | No | `pending`, `succeeded`, `failed` or `cancelled` |
| `requested_at` | time | No | Stripe's time |

Other indexes: `(payment_id)`; `(account_id)` where `pending`.

A refund is its own row because it [can fail
later](https://docs.stripe.com/refunds#failed-refunds), which gives the money back to us.
Stripe's `requires_action` is stored as `pending`. A refund missing from a later read is
kept and flagged, never deleted.

Grows by: a new status is text. An unknown one counts as `pending` and is flagged.

### Dispute: `payment.dispute`

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id`, `account_id` | `UUID` | No | `id` is the primary key |
| `payment_id` | `UUID` | No | Foreign key with `account_id`, `ON DELETE CASCADE` |
| `provider_dispute_id` | `TEXT` | No | Unique with `account_id` |
| `amount`, `currency` | amount, `TEXT` | No | Either can [differ from the payment's](https://docs.stripe.com/api/disputes/object) |
| `stage` | `TEXT` | No | `inquiry` or `dispute` |
| `status` | `TEXT` | No | `open`, `won`, `lost` or `closed` |
| `provider_status` | `TEXT` | No | Stripe's own word |
| `reason` | `TEXT` | Yes | Stripe's code |
| `respond_by` | time | Yes | |
| `opened_at` | time | No | Stripe's time |

Other indexes: `(payment_id)`; `(account_id)` where `open`.

| [Stripe's status](https://docs.stripe.com/api/disputes/object) | Stage and status |
| --- | --- |
| `warning_needs_response`, `warning_under_review` | `inquiry`, `open` |
| `warning_closed` | `inquiry`, `closed` |
| `needs_response`, `under_review`, `appeal_needs_response`, `appeal_under_review` | `dispute`, `open` |
| `won`, `lost` | `dispute`, the same word |
| `prevented` | `dispute`, `closed`. Any money given back is a refund row |

A payment [can have more than one](https://docs.stripe.com/disputes/how-disputes-work). No
status is final: a lost one can be appealed or won late, and a closed inquiry can become a
dispute. The latest read wins.

Grows by: a new Stripe status is kept in `provider_status`. Until we map it, it counts as
an open dispute and the payment is flagged.

### Erasure: `payment.erasure`

`id UUID` (primary key, a new random ID from the product) and `created_at`. It holds no
person. The rows it cleared carry its ID, so the receipt is worked out from them.

Grows by: a new table with a person gets its own `erasure_id`.

### Subscription: `payment.subscription`

Only with the `subscriptions` feature, from step 3.

| Column | Type | Null | Notes |
| --- | --- | --- | --- |
| `id`, `account_id`, `source`, `record_kind`, `record_id`, `purpose`, `person_id`, `erasure_id`, `attention`, `asked_at`, tickets, `applied_read_at`, versions | | | As for a payment, with the same `CHECK`s on them |
| `provider_subscription_id` | `TEXT` | Yes | Null until Stripe has made it. Unique with `account_id` |
| `status` | `TEXT` | No | `expected`, `never_started`, or Stripe's own word: `trialing`, `active`, `past_due`, `unpaid`, `paused`, `incomplete`, `incomplete_expired`, `canceled` |
| `collection_method` | `TEXT` | Yes | `charge_automatically` or `send_invoice` |
| `latest_payment_id` | `UUID` | Yes | Foreign key with `account_id`, `ON DELETE SET NULL (latest_payment_id)`, which leaves `account_id` alone. The payment for its latest invoice |
| `items` | `JSONB` | No | Default empty list. Price ID, quantity, period start and end. Stripe keeps periods on items |
| `cancel_at` | time | Yes | When it will end. If Stripe says only that it ends with its period, the latest end of its items |
| `ended_at` | time | Yes | |

`canceled`, `incomplete_expired` and `never_started` are final. Coming back is a new
subscription. Unique: `(record_kind, record_id, purpose)` where `source` is `expected` and
the status is not final. If Stripe ever shows a subscription for a `never_started` row, it
is stored as a new unmatched one and alerts, so the index cannot refuse it.

**`active` does not mean paid.** One paid by invoice is
[`active` before its first invoice is
paid](https://docs.stripe.com/billing/subscriptions/overview), and so is one paid by a slow
bank method. A product gives access on what is [kept](#settled-owed-and-kept) of the latest
payment, not on `active`.

**The latest invoice alone can mislead too.** A small charge for a plan change can be paid after the
renewal failed or was refunded. So a read covers every invoice for the time that is paid for now,
and `attention` holds `earlier_unpaid` if one of the others is not kept in full.

| Invoice | Counts for now |
| --- | --- |
| Stripe's latest | Yes |
| Made since the current period began, or ends when that does | Yes |
| Older, and still owed for time past the period's start | Yes. Stripe [credits unused time even if nobody paid for it](https://docs.stripe.com/billing/subscriptions/prorations), so leaving a plan is not paying for it |
| Older, and paid or refunded, for a plan they have left | No |
| A plan change that Stripe has not made: it [waits to be paid](https://docs.stripe.com/billing/subscriptions/pending-updates), or is void and the plan is not in the period it was for | No, not even as the latest. `latest_payment` is the one before it |
| A void invoice that staff made by hand | No |
| A void renewal, or a void change that was made | As unpaid, unless a paid invoice that is not for a change covers the same period. For a void change, that invoice was not made before it: a renewal paid first does not pay for a later move. A void change for part of a period looks the same as one never made |

`is_paid_up()` is true when the latest payment is kept in full, `earlier_unpaid` is not set, and the
status is not `paused` or unknown. An `active` or `trialing` one that Stripe has made no invoice for
yet owes nothing, so it is true for that too. Each read costs about 14 calls to Stripe for each of
these invoices, so a plan with some 200 in one period may not finish in time. Its events then get
stuck, and alert. It does not say whether the subscription is over. Stripe leaves a
renewal's invoice a draft for [about an
hour](https://docs.stripe.com/billing/subscriptions/webhooks), and it is false until the money is
taken, so a product allows for that. One paid by invoice takes as long as the customer does.

Grows by: a new Stripe status is text, stored as sent, and gives nothing until we know
it. `items` can gain optional fields.

`payment.subscription_payment`: `account_id`, `payment_id` (primary key: both, foreign key,
`ON DELETE CASCADE`), `subscription_id` (foreign key with `account_id`, `ON DELETE
RESTRICT`), `period_start`, `period_end` and `reason` (`first`, `renewal`, `change` or
`manual`). The period is that of the plan on the invoice, not of a part-period charge beside it.
Indexes: `(subscription_id)`; `(payment_id)`. The migration that makes the table also adds `subscription_id` to
`provider_event`, shaped like its `payment_id`.

Grows by: a new reason is text.

### What is not stored

| Never stored | Instead |
| --- | --- |
| Event bodies | At most 256 KiB is read into memory. The fields above are kept and the rest is dropped when the request ends. Stripe [gives the full event back](https://docs.stripe.com/api/events/retrieve) for 30 days |
| Card number, brand, last four digits, expiry | Checkout happens on Stripe's pages. The adapter's types have no card fields |
| Name, email, address, phone, tax number, Stripe customer ID | The product keeps what its invoices need. The customer IDs of two subscriptions are [compared in memory](#a-second-subscription-from-one-ask) |
| Stripe's free text, notes and `metadata` | Only our own payment or subscription ID is read from `metadata` |

### Personal data and deleting a person

| Table | Personal data | When a person is deleted |
| --- | --- | --- |
| `payment`, `subscription` | `person_id`. The record can also lead to a person through the product's tables | `person_id` is cleared. The amounts, dates and record stay |
| `refund`, `dispute`, `subscription_payment`, `payment_object`, `provider_event` | None of their own. They follow their payment | Kept |
| `account`, `erasure` | None | Kept |

**Payment records are kept for seven years from the last payment, refund or dispute, and
the link to the person is cleared as soon as they are deleted.** The period is a setting,
because each product answers for its own records. (Tom, 2026-12-23.) [Contract
063](063-privacy-requests-retention-and-audit.md#delete) decides when to call these functions, and
relies on this section.

- **`forget_person`** first asks whether [a legal
  hold](063-privacy-requests-retention-and-audit.md#asking-before-a-delete) keeps the link,
  through the `delete_guard` in the settings. It clears every row for that person in the product's transaction and
  returns a receipt of row IDs, as [contract 061](061-message-delivery-and-consent.md#receipt)
  does. The same erasure ID again clears anything it now finds and returns every row that
  carries the ID. Call it before deleting the account row.
- **Its ID is used for nothing else.** If the same ID were kept beside the person anywhere,
  such as in contract 061's erasure, the link would not be gone. Running a deletion again after a
  restore takes a new ID.
- **`before_forgetting`** says, without a lock, if they can still be charged, and since when
  they have an open dispute or a pending refund. That is when the newest of them last changed, or
  when its payment became theirs, so an approval never covers one that nobody saw. Contract 063
  asks it before it starts.
- **It refuses** with `payments.subscription_live` while they have a subscription that can
  still charge. That includes an `expected` one once it has been asked for, because someone
  could still finish that checkout and be charged every month with nobody attached. So does an
  unmatched [second one](#a-second-subscription-from-one-ask) from the same ask. The
  product cancels the subscription or closes the checkout first.
- **Nothing puts a person back.** `expect` and `match_record` take the same
  [person lock](#locks), then call the product's `person_active`. If it says no, both
  refuse with `payments.person_erased`. They never fill in a person where `erasure_id` is set. `may_ask` refuses a
  cleared payment too.
- Later refunds and disputes on a cleared payment still apply. The hook gets no person.
- **`export_person`** returns their payments, refunds, disputes and subscriptions, without
  fingerprints or staff IDs. It includes an unmatched [second
  subscription](#a-second-subscription-from-one-ask) and its payments, since they paid for it. [A privacy
  export](063-privacy-requests-retention-and-audit.md#export) reads the same rows from its
  register instead.
- **`remove_old_payments`** deletes payments older than `KeepSettings::payments_days` (set by
  the product, with no default), with everything that belongs to them. Age counts from the latest
  of the payment, its refunds and its disputes, or from its creation if nothing was paid. A flag
  does not keep one longer. One that can still change does: a live payment, a pending refund (or
  unknown status) or an open dispute (or unknown status). A `merged_into` parent waits for any
  child that cannot go yet. A final subscription goes once it is that old and has no payment
  left. Nothing schedules it, and it refuses with `payments.cleanup_disabled` while
  `KeepSettings::remove_old_payments` is `false`. It stays off until
  [Q-012](../questions.md#q-012--should-we-ask-stripe-for-its-redaction-tool) is settled.
- **Event clean-up** runs from `sweep_task()` as a low-priority `payments.clean_up` job, once a
  day. It deletes settled `applied` events older than `KeepSettings::applied_events_days` (default
  365, minimum 60) and `ignored` events older than `KeepSettings::ignored_events_days` (default
  90, minimum 60). Unsettled, `received` and `stuck` events stay. An event stays if its account is
  held or behind it, or if its payment (or subscription) needs attention, is not yet told or read,
  is live, or has a pending refund or open dispute; for a subscription, it must also be final.
- **Both clean-ups ask first** whether [a legal
  hold](063-privacy-requests-retention-and-audit.md#asking-before-a-delete) keeps `payment.link`,
  the class that events are in too. Each batch asks in its own transaction, before it locks a row,
  so a hold placed meanwhile waits for that batch and stops the next. They ask about everyone at
  once, because an event can name nobody: **one person's hold pauses all of it.**
  - `payments.clean_up` then deletes nothing and ends without an error or alert. So it does while
    the door is shut or the outside log is unread. The next day's run starts again from the oldest.
  - `remove_old_payments` returns the refusal, such as `privacy.held`. Batches that finished before
    it stay deleted.
  - With no `delete_guard`, both work until privacy has started in that database. After that both
    fail with `privacy.not_asked`, as `forget_person` does.
- **Batching and catch-up.** Both clean-up paths work in batches with `FOR NO KEY UPDATE SKIP
  LOCKED` in lock order (events, subscriptions, payments) and give way to live events. Each batch
  that deletes rows records the cutoff in the audit table (`payments.events_cleaned`,
  `payments.old_payments_removed`, plus any cascade-deleted event IDs from at or after the
  payment cutoff), so later catch-up runs — including long-gap reads — do not bring back removed
  events, payments or subscriptions.
- **Clearing is not making anonymous.** Stripe's IDs still lead to the person at Stripe, and
  the record may lead to them in the product. [Contract
  063](063-privacy-requests-retention-and-audit.md#stripe) covers both.

## Working Out A Payment

### From Stripe's status to ours

A read covers **every** Stripe object linked to the payment, follows every page of each
list, and combines them. The first of these that any object has wins: `paid`, `unknown` (a
status we do not recognise), `processing`, `open`, `ended`.

| Stripe object | Its status | Ours |
| --- | --- | --- |
| [Checkout](https://docs.stripe.com/api/checkout/sessions/object) | `open` | `open` |
| | `complete`, and paid or nothing to pay | `paid` |
| | `complete`, unpaid, its payment `processing` | `processing` |
| | `complete`, unpaid, its payment failed | `ended`. A finished checkout cannot be paid again |
| | `expired` | `ended` |
| [Payment intent](https://docs.stripe.com/payments/paymentintents/lifecycle), if not made by a checkout or invoice | `requires_payment_method`, `requires_confirmation`, `requires_action` | `open` |
| | `processing`, `requires_capture` | `processing` |
| | `succeeded` | `paid` |
| | `canceled` | `ended` |
| [Invoice](https://docs.stripe.com/invoicing/integration/workflow-transitions) | `draft`, `open` | `open`, or `processing` while one of its payments is |
| | `uncollectible` | `open`, or `processing` while one of its payments is. Stripe still lets it be paid. `uncollectible` is set on the payment, so the product is told |
| | `paid` | `paid` |
| | `void`, or a deleted draft | `ended` |

**Products must leave [recovery links](https://docs.stripe.com/payments/checkout/abandoned-carts)
off.** One lets an expired checkout be paid for up to 30 days, and nobody can close it early.
Underlay does not follow them, so the record could be asked for again meanwhile. Money that comes
through one is still stored, and alerts.

`processing` means Stripe has been told to take the money, or has reserved it. A Bacs
payment [takes four to seven working
days](https://docs.stripe.com/payments/payment-methods/bacs-debit), and all that time
nobody may be asked again.

**`uncollectible` is a plain fact, not an alert or an `Attention` flag.** It is true only
while the invoice we last read is marked uncollectible in Stripe (for example, the seller gave
up on collecting it for now). Turning it on or off moves the payment's version and calls
`payment_changed` (whether found by an event, catch-up or a repeat read); repeats and
out-of-order events change nothing. A product that grants access or sends something before an
invoice is paid should decide from `uncollectible` in `payment_changed` (for example, pause or
take it back when true, and restore it if the invoice is later reopened or paid). For a
subscription's invoice, `uncollectible` appears on `latest_payment`, changing it calls
`subscription_changed` as for any other change of the latest payment, and `is_paid_up()` does
not change. Products must not read `payment.*` tables for this.

### Money taken

| Amount | How it is worked out |
| --- | --- |
| `amount_paid` | What every linked payment intent received, each counted once, plus what an invoice says was [paid outside Stripe](https://docs.stripe.com/api/invoices/object) |
| `amount_credit` | The part of an invoice covered by the customer's own [Stripe credit](https://docs.stripe.com/invoicing/customer/balance) |
| `amount_discount` | The discount on the checkout or invoice, as Stripe reports it |
| `amount_credited_back` | Credit notes made after payment, less the refunds they made |

Three ways an invoice can be `paid` without a card payment:

| Case | Rule |
| --- | --- |
| Paid outside Stripe | Counts as money. `paid_outside` is set |
| Customer credit | Counts as paid, in `amount_credit` |
| [Credit note](https://docs.stripe.com/invoicing/dashboard/credit-notes) before payment | Never counts as money or credit. It can make an invoice `paid` with nothing taken, so the payment is flagged `credit_note` and is not settled |

A credit note after payment lowers what is kept, and is flagged `credit_note`.

How Stripe reports these cases is not confirmed yet. See the [invoice gate](#invoice-gate).

### Settled, owed and kept

| | |
| --- | --- |
| `is_settled()` | `paid`, matched, both currencies the same, and `amount_paid` plus `amount_credit` is at least what is owed. **It means "was paid as asked", before refunds and disputes.** False while flagged `goes_backwards` |
| `owed()` | `amount_expected`. For `up_to`, less `amount_discount`. So a lower price with no Stripe discount to explain it is not settled |
| `kept()` | `amount_paid` plus `amount_credit`, less `amount_credited_back`, less pending and succeeded refunds, less money held by disputes. Never below 0 |

**`kept()` is what a product should use to decide access:** full access while
`is_settled()` is true and `kept()` is at least `owed()`. What less than that means is the
product's rule. `is_settled()` alone would give access for a payment refunded in the same
read.

| Dispute | Holds |
| --- | --- |
| Inquiry, open or closed | Nothing. The bank has only asked a question |
| Dispute, open or lost | Its amount |
| Dispute, won or closed | Nothing |

Refunds and disputes are added up only in the payment's `currency`. One in another currency
cannot be compared, so it counts against the whole payment and is flagged.

### Attention

Each applied read works the flags out again, so a fixed one goes by itself.

| Flag | Meaning |
| --- | --- |
| `unmatched` | No record |
| `lost_row` | Unmatched, but Stripe's object carries an ID of ours. See [Left over](#left-over) |
| `amount_differs` | Paid, but for less than is owed, or `ended` with money taken |
| `currency_differs` | Paid, refunded or disputed in another currency |
| `paid_twice` | More kept than is owed, or another payment for the same record and purpose is also paid and still kept. Not counted: `asks_again` payments, and a subscription's own. |
| `still_open` | Paid, but another of its Stripe objects could still take money. The product should end it |
| `goes_backwards` | Stripe shows less than a final state allows, such as a paid invoice that is open again |
| `credit_note` | See [above](#money-taken) |
| `refund_missing` | A refund we stored is no longer listed |
| `unknown_status` | A status we do not know |
| `not_told` | The hook kept failing. The product has not acted on this |
| `person_deleted` | An unmatched subscription, or a payment of one, that can still charge someone who was deleted. **Cancel it at Stripe first.** Goes when that is read |
| `product:<reason>` | The hook returned `Flag`. Goes when it next returns `Done` |

`unmatched`, `lost_row`, `currency_differs`, `paid_twice`, `unknown_status`, `not_told` and
`person_deleted` alert. `unmatched` and `person_deleted` alert again each time more money arrives
on the payment, and for each new payment.

### Moved objects

A payment that has succeeded can be [applied to an invoice later, taken off one, or put on
another](https://docs.stripe.com/invoicing/apply-payments). So **a link follows Stripe's
latest answer.** A payment intent belongs, in this order, to the payment for the invoice it
is applied to, then to our ID in its `metadata`, then to its checkout's payment.

- Money applied to several invoices counts with the first. An invoice with no payment of its own
  goes with its money's.
- When a read shows that an object has moved, both payments are read, each with its own
  ticket. Then one transaction locks both, moves the link with its refunds and disputes, and
  applies both reads. If the locked rows show a third payment, it starts again.
- An unmatched payment left with no objects becomes `ended`, with `merged_into` set.
- A matched payment that loses its money stays `paid`, is flagged `goes_backwards`, and keeps
  nothing.
- Money taken off an invoice that belongs to nothing else becomes a new unmatched payment.

## The Read Ticket

This stops a paused process, a slow read or a second worker from writing old news.

1. In a short transaction, add one to the row's `read_ticket`. Remember the number and
   the database time. Commit.
2. Read from Stripe. No transaction is open and nothing is locked.
3. In the applying transaction, lock the row. If `applied_ticket` is higher than our
   number, a later read has already been applied, so ours is thrown away. Otherwise
   apply it and save our number and read time.

An event is settled by any applied read of its payment that **started after the event was
received**. So five events about one renewal usually cost one read, and an event whose read
was thrown away is either settled already or reads again.

**A second guard** sits behind the ticket. If a read would undo a final state, `status` and
`paid_at` stay as they are and the row is flagged `goes_backwards`. It protects those two
only. Amounts, refunds and disputes from the same read are always saved, and the hook is
told. This happens in real use: a paid invoice that was sent to the customer
[goes back to `open`](https://docs.stripe.com/invoicing/apply-payments) when its payment is
taken off.

## Locks

Take locks in this order, and skip what a call does not need:

1. The event being handled.
2. The product's account row, and anything else
   [contract 030](030-auth-and-session-systems.md#lock-order) locks after it.
3. The person lock.
4. Record locks.
5. Subscriptions, by ID.
6. Payments, by ID, then their links, refunds and disputes.
7. [Contract 061's locks](061-message-delivery-and-consent.md#locks), if a message is queued
   or a person deleted in the same transaction.
8. The product's own rows.

- **Person and record locks** are transaction-level advisory locks, taken in order of lock
  number. The record lock covers a record's kind and ID, whatever the purpose. The person
  lock is **not** the one contract 061 uses. The hook may queue a message while payments are
  locked, so sharing one lock would let a deletion and a hook wait for each other for good.
- **The event comes first.** Nothing that holds a later lock waits for an event: a read that settles other events skips
  any that are locked, and their own jobs find that the work is done.
- **Who takes them.** `expect` and `match_record` take the person lock, if there is
  a person, then the record lock. `forget_person` takes the person lock. `may_ask`,
  `attach`, `cancel_expected`, `lock_payments` and every applied read take the record lock.
  A payment of a subscription locks the subscription first. A read also locks the
  subscriptions that its own one names. `forget_person` lists the person's subscriptions again
  once it has locked them, until there is no new one.
- **Look, lock, look again.** A call reads without a lock to learn what it needs. After
  locking, it reads everything it decides on again, and starts again if the record, person
  or subscription changed.
- No call to Stripe or anyone else happens while a lock is held.
- **A product flow calls Underlay before it locks or changes its own existing rows.** That
  includes `expect`. Rows it has just added are fine.
- The hook may not lock an account. Work that needs one is queued as a job in the same
  transaction.
- Row locks are `FOR NO KEY UPDATE`. Only read committed is allowed; anything else is refused
  with `payments.wrong_isolation`. A wait is limited to 5 seconds.
- `payment.account` is locked only by start-up, catch-up and lifting a hold, before any event
  or payment. Nothing that holds one of those waits for an account.
- If Postgres stops a flow to break a deadlock, a job tries again from a new read. A product's
  own transaction gets the error and runs the whole of it again.

## Flows

Refusal codes start with `payments.`. Every flow can be repeated safely.

### Start-up

Checked before any worker runs or request is served, and again before a changed
credential is used. Every row that applies must pass; a failure always wins.

**Two reads with the key, and both must answer:** the account, for its ID, and the
[balance](https://docs.stripe.com/api/balance/balance_object), for `livemode`. The
[account](https://docs.stripe.com/api/accounts/object) does not say which mode it is in, and
Stripe's older test mode is [part of the live
account](https://docs.stripe.com/testing-use-cases), so a matching ID proves nothing about
the mode. The key's prefix is never used. A missing field is no clear answer.

| Found | Result |
| --- | --- |
| No API key, or no signing secret, for an account in use | Fails: `payments.secret_missing` |
| The key belongs to another account or mode than the stored one | Fails: `payments.wrong_account`. A new account is a new name, never an edit |
| A stored account that settings no longer mention | Fails: `payments.account_missing`, until it is retired on purpose |
| A new key for the same account and mode | Starts. The change is audited and alerted |
| A signing secret not yet proved | Starts, audited and alerted once for each secret, by its fingerprint. Stripe cannot tell us whose it is, so [the first event proves it](#receive-and-verify) |
| A test account where `must_be_live` is set | Fails: `payments.account_test` |
| A live account where `must_be_test` is set | Fails: `payments.account_live` |
| Stripe rejects the key, or it may not make either read | Fails: `payments.account_unchecked` |
| Two accounts, or one account twice, with the same signing secret | Fails: `payments.secret_shared`. A secret says which account an event is for |
| A new name for a Stripe account and mode already stored | Fails: `payments.account_shared` |
| A retired account that settings still use | Starts and alerts |
| A setting that cannot be right, such as a key with a line break | Fails: `payments.settings_invalid` |
| A table, column, key, index or `CHECK` is missing | Fails: `payments.schema` |
| No clear answer from Stripe | See the next table |

Nothing is stored unless every account passes. `Payments::start` makes these checks, and
nothing else gives a `Payments`, so none can be skipped.

"No clear answer" means an error, a timeout, or a reply we cannot read.

| Account must be | Key's fingerprint matches the last confirmed key? | With no clear answer |
| --- | --- | --- |
| Test | Either | Fails: `payments.account_unchecked`. An earlier check does not count |
| Live | No: new, changed or never confirmed | Fails: `payments.account_unchecked` |
| Live | Yes | Starts. Events are stored, but nothing is applied until Stripe confirms the key. |

So a Stripe outage cannot stop production restarting with the key it already had, and
an unproven key never starts anywhere. If a key changes while the process is running,
the process keeps the old one until the new one is confirmed.

**A restricted key** needs these
[permissions](https://docs.stripe.com/keys/permissions-reference): `balance_read`,
`event_read`, `checkout_session_read`, `payment_intent_read`, `charge_read` (refunds too),
`dispute_read`, `invoice_read`, `credit_note_read`, and with the feature
`subscription_read`. Stripe's list does not name one for reading the key's own account, so
start with the key somewhere safe before relying on it. A product's own calls need more.

**Live-account guard.** It has the same shape as the
[mail account guard](061-message-delivery-and-consent.md#mail-account-guard). The product
must say `must_be_test` or `must_be_live`, and should say `must_be_test` everywhere outside
production. The error never holds the credential.

### Ask

How a payment gets linked to the product's record before Stripe knows about it.

1. In its own transaction the product calls `expect` with the record, purpose, person,
   currency and amount, and saves its order. It gets a payment ID.
2. It calls `may_ask`, which commits `asked_at` before any call is made, and returns an
   `AskKey`.
3. It calls Stripe with the key's own idempotency key for that call, and puts the payment ID
   in the `metadata` of everything it creates: session, payment intent, invoice,
   subscription. Stripe
   [does not copy it](https://docs.stripe.com/metadata) from one to another.
4. It saves the Stripe ID with `attach`.

**One payment makes one object that can take money.** Other calls may build it, such as the
lines of an invoice.

**`expect`** looks at every payment for that record and purpose, whatever its source:

| Found | Result |
| --- | --- |
| None, or all `ended` | A new payment |
| A live one for the same person and amount | That payment. Two tabs or a retried request share one |
| A live one that differs, never asked for | That one is `ended`, and a new payment is made. A tab still holding the old one gets `payments.ended`, not a checkout for the old price |
| A live one whose person was deleted | As one that differs, whoever asks. A guest never gets it |
| A live one that differs, already [asked for](#words-used-here) | Refused: `payments.expected_differs`. End it at Stripe, `refresh`, then ask again |
| A paid one | Refused: `payments.already_paid`, unless the product sets `asks_again` |

**`may_ask`** looks again, because things change between the two:

| Found | Refused with |
| --- | --- |
| The account is [held](#holding) | `payments.held` |
| This payment is paid, or another for the record and purpose is and this one is not `asks_again` | `payments.already_paid` |
| It is `processing` | `payments.processing`. The money is on its way |
| It is `unknown` | `payments.unknown` |
| It is `ended` | `payments.ended`. Call `expect` for a new one |
| Its person was cleared | `payments.person_erased` |
| `asked_at` is over 20 hours ago, or `source` is `found`, or a Stripe object is linked and `asked_at` is null | `payments.look_first`. Call `find_asked`. A payment we did not ask for has its own checkout or invoice, which our keys know nothing about, so a new key would make a second one |

**`AskKey`** gives an idempotency key for each named call, made from the payment ID and the
call's name. Asking again inside 20 hours gives the same keys, so Stripe returns the same
checkout. It gives none after `use_before`, 23 hours after `asked_at`, because Stripe
[may forget a key after 24](https://docs.stripe.com/api/idempotent_requests). The product
takes each key just before its call, so a worker that slept for hours gets an error, not a
second checkout.

There are no attempt numbers. Stripe also replays a stored error for a key, so a declined or
failed payment is not tried again with the same one. Instead the product cancels it at Stripe
and calls `refresh`. The payment becomes `ended`, and `expect` gives a new one with new keys.

**`find_asked`** [lists, and never
searches](https://docs.stripe.com/search): search does not cover checkouts and can lag. It
goes from an hour before the payment's `created_at` to now, across checkouts, invoices,
payment intents and subscriptions, cancelled ones included, to the last page of each. It
links what carries our ID. Then it reads that and everything already linked, such as an open
invoice that has no ID of ours. "Nothing" below means nothing linked either:

| Found | Result |
| --- | --- |
| Something that can still take money | `Live`, with the object. Send the customer back to it |
| Only things that cannot | The payment is now `paid`, `processing` or `ended`, as Stripe shows |
| Nothing, less than 24 hours after `asked_at` | `WaitUntil` that time. A call may still be on its way |
| Nothing, later than that | The payment becomes `ended` |
| A list that did not finish | An error. Nothing changes |

A server error from Stripe [may hide a success](https://docs.stripe.com/error-low-level), so
it waits like any other missing answer.

**`cancel_expected`** ends a payment for an abandoned order. It works at once if the payment
was never asked for. Otherwise it is refused with `payments.look_first`: the product closes
the checkout, or lets it expire, and the read ends the payment.

**`attach`** refuses an object from another account with `payments.wrong_account`, and one
that belongs to another matched payment with `payments.object_taken`. If an unmatched payment holds
it, everything that payment has [moves](#moved-objects). It then queues a read.

| | |
| --- | --- |
| Crash | Before 3: nothing exists at Stripe. After 3: the event or the next read finds the payment by our ID. Asking again returns the same checkout |

**Subscriptions** have the same calls and the same rules. Asking again while one is still
`expected` gets that one. Any other subscription for the record and purpose that is not in a
final state, whatever its source, refuses with `payments.already_subscribed`. There is no `attach`:
the ID in `metadata` finds it, and `find_asked_subscription` looks at once. If the one still
`expected` is for another person, it is replaced, or refused with `payments.expected_differs` once
it has been asked for. One whose checkout can no longer be used becomes `never_started`.

The subscription's ID goes in the `metadata` of the checkout and, through `subscription_data`, of
the subscription. One that carries no ID of ours is stored as unmatched and alerts. Staff give it a
record with `match_subscription`.

Money asked for this way always has a row waiting for it.

#### A second subscription from one ask

A fault or a mistake at Stripe can make two subscriptions with the same ID of ours. The first has
the row. The second is stored as unmatched and alerts, and so does each renewal. It gives nobody
anything, and does not count as the record's one subscription.

It still charges someone, so **it takes the person of the row it names**, and `forget_person` refuses
until it is cancelled.

| | |
| --- | --- |
| When the name is believed | It names a subscription of ours, in the same account and mode, that Stripe has made, and both have the same customer at Stripe. Anyone who can write `metadata` could name any row |
| Otherwise | It has no person, as if it named nothing. That includes a row that Stripe never made a subscription for: there is no customer to compare |
| The person was deleted first | It takes the row's `erasure_id` and no person, and is flagged `person_deleted`. Every renewal says so |
| Its payments | Have the same person or `erasure_id`, older ones too |
| The hook | Is told no person for anything unmatched, so it cannot give access by mistake. Staff lists and the export show it |
| `match_subscription` | Keeps the person if staff name none. One that staff name replaces it. Refused with `payments.person_erased` while it can still charge someone deleted, and never gives a deleted person's subscription to another |
| Stored by an earlier build | The next read puts it right. The sweep reads each live one that has nobody, once after each start |

**The product gives every checkout for one person the same Stripe `customer`.** Otherwise Stripe makes
a new one each time, the two do not match, and the second has no person.

**A second payment from one ask has no such gap.** Whatever carries a payment's ID joins that payment's
row, so it has the same person and is cleared with it. Asking twice is flagged `paid_twice`.

### Receive and verify

1. Stop reading at 256 KiB.
2. Check the signature over the raw bytes in constant time, against each current secret
   for that endpoint, and its age against five minutes, early or late. Only
   [`v1` signatures](https://docs.stripe.com/webhooks) count. Any other entry is ignored.
3. Parse only the fields we keep.
4. Check the mode, and the account if the event names one. Ordinary events do not, so
   each endpoint's secret belongs to one account.
5. If the secret that matched is not in `proved_secrets`, fetch the event from Stripe by its
   ID with our key. Its kind and object must match. One success proves the secret. Without
   this, a secret from someone else's account would be believed.
6. In one transaction, insert the event and queue its job. Answer 200.

Only an unproved secret causes a call to Stripe here, so the answer is fast.

| Answer | When |
| --- | --- |
| 200 | Stored, already stored, or a kind nobody uses |
| 400 | Signed, but unreadable, for the wrong mode or another account, or not found with our key. Alerts with the event ID only. Stripe keeps trying, which leaves time to fix a wrong setting |
| 401 | Missing, wrong or old signature. Ten in ten minutes on one endpoint alert, at most once an hour, because a wrong secret refuses everything |
| 413 | Too large. Alerts at most once an hour, because anyone can send one. [Catch-up](#catch-up) still finds it |
| 503 | Could not be stored, or an unproved secret could not be checked. Stripe tries again. If it was our key that Stripe refused, it alerts |

These counts are kept in each process.

Some events are about something with no ID, such as
[`balance.available`](https://docs.stripe.com/api/events/types). A missing object ID is
unreadable only for a kind we use. The same event ID with a different kind or object changes
nothing, answers 200 and alerts.

A refused `invoice.created` matters more than most: Stripe
[holds back automatic invoices](https://docs.stripe.com/billing/subscriptions/webhooks) for up
to 72 hours.

**Crash:** either nothing was committed and Stripe sends it again, or the event and its
job both exist.

### Apply

A job, one event at a time.

1. If the event is no longer `received`, stop.
2. Read its object, only to learn whose it is: by our ID in `metadata`, then by a known Stripe
   ID, then by asking Stripe what the object belongs to. A payment intent's invoice comes from
   Stripe's [list of invoice
   payments](https://docs.stripe.com/changelog/basil/2025-03-31/add-support-for-multiple-partial-payments-on-invoices).
   All within the event's account. If there is no payment, create one with no record, flagged
   `unmatched`.
3. Take a [read ticket](#the-read-ticket), then read the whole picture: every object linked to
   the payment, with its refunds, disputes and credit notes, or the subscription with its items
   and the invoices for the time it is in. An invoice that belongs to a subscription reads both.
4. In one transaction, in [lock order](#locks): apply the read if its ticket is good, settle
   the events it covers, and call the product's hook if `told_version` is behind. Mark them
   `applied`. Commit.

| | |
| --- | --- |
| States | `received` to `applied`, or to `stuck` |
| Refusals | Stripe has no such object for our key: retried, then stuck as `not_ours`. An object in the wrong mode is the same |
| Crash | Before commit nothing changed, and the job runs again with a new read. After commit the event is `applied` and the rerun stops at 1 |

**A subscription's payments** have the source `found`, so several can be open at once. They
take their record, and their person or `erasure_id`, from the subscription, with the purpose
`subscription`. So a renewal is matched and can be settled, and a cleared person is not copied
back. A payment the product asked for itself, such as a one-off invoice, keeps its own record and
is only linked.

What is expected is the invoice's total, less any debt it leaves on the customer's balance, plus any
older debt it collects. An invoice too small to charge is such a debt. The checkout that starts a
subscription belongs to the subscription. The first invoice is the payment.

`client_reference_id` is never trusted, because a customer can set it in a payment
link's address.

### Retry and give up

Waits grow from one minute to four hours. After 24 hours or 12 tries, whichever is
later, the event becomes `stuck` with its reason, and an alert goes out. Tries that
fail because Stripe is down do not count. A 400, or a reply that is not in a shape we know, does
count, as `stripe_unreadable`, because waiting may never fix it. The error is stored as a code. A
sweep queues again any `received` event whose job is missing.

A hook that cannot apply something should return `Flag(reason)`: the payment is saved
and staff see it. An error undoes both changes and tries again, so it suits only faults
that may pass.

**A hook that always fails must not hide money.** The last try calls the hook once more, then saves the read without calling
the hook. `told_version` stays behind, the payment is flagged `not_told`, and the event becomes
`stuck` with the reason `hook_failed` and its `settled_at` set. The next good hook call, from a
later event or `tell_again`, clears the flag and marks the event `applied`.

A stuck event is not lost. The next good read of the same payment settles it.
**Crash:** the count is saved before each try, so a job that kills its worker still
ends as stuck.

### Replay by support

| Action | What it does |
| --- | --- |
| `replay(event)` | Puts a stuck event back to `received` |
| `refresh(payment)` | Reads Stripe again now |
| `tell_again(payment)` | Calls the hook with what we already know |
| `match_record(payment, record)` | Links an unmatched payment and says what was expected for it, then calls the hook |

`match_record` refuses with `payments.already_matched` if the payment has a record, and with
`payments.record_busy` while the record and purpose has a live payment that has been asked for,
because someone could still pay it. One never asked for is ended. If the record is already
paid, the match is allowed and flagged `paid_twice`: the money is real.

A subscription has the last three as well, for itself and its payments: `refresh_subscription`,
`tell_subscription_again` and [`match_subscription`](#a-second-subscription-from-one-ask).

All of these write an audit row naming who and why. None can create a state Stripe does not
report, so running one twice does no harm. The product decides who may use them.

### Catch up

Runs every hour, at each start and after a restore. `sweep_task` starts the hourly one, so there
is no second schedule to forget.

1. Note the time as `until`. List Stripe's events from one hour before `caught_up_to` up to
   `until`. A list takes [at most 20 kinds](https://docs.stripe.com/api/events/list), so there
   are several. Kinds only the product handles are not listed.
2. Insert each event as `received`, a page at a time. Ones we have are skipped. If a
   [missing event](#missing-events) sets the hold, it does so in this same transaction, so a crash
   cannot lose it.
3. List what was made at Stripe in the same time. Anything that carries our ID and is not linked
   to its row is stored as an event of our own, such as `checkout.session.unseen`. Reading it
   links the object, so its payment counts as [asked for](#words-used-here). If the row does not
   remember asking, or [there is no row](#left-over), it sets the hold in the same transaction.
4. When **every** list in 2 and 3 has reached its last page, move `caught_up_to` to `until`.
5. If the hold is set, run again as soon as the events are settled, not an hour later.

**A run is a chain of short jobs.** Each reads for about 20 seconds, then queues the next with
how far it got. They have a lower priority than every other payment job, so live events go first
even with one worker and a slow Stripe. The marker moves in the last one. If the chain is lost,
the sweep starts a new run from `caught_up_to`.

#### When a worker is killed

Its job stays `claimed` or `running`, and nothing else would replace it. So each sweep first gives
back any `payments.*` job that has had no sign of life for 10 minutes. A worker stops a job of ours
after 5, so by then it is gone.

| Killed | What happens |
| --- | --- |
| An event or a payment read | It is tried again. An event also waits for its next try, as [above](#retry-and-give-up) |
| Catch-up | It goes on from where that job began. Out of tries, a new run starts from `caught_up_to` |
| The sweep | It may overlap itself, so the next one starts on time and ends the dead one as failed |

A worker that was only paused may come back later. It no longer owns the job, and its
[read ticket](#the-read-ticket) is old, so it changes nothing that is newer. Two sweeps at once start
one run.

**The product does nothing more** than run the scheduler and a worker. If it makes its own schedule
for `payments.sweep`, that must allow overlap. Its own recovery of stalled jobs does no harm.

Stripe [lists newest first](https://docs.stripe.com/api/pagination). That does not matter,
because the marker moves only at the end and nothing depends on event order.

| | |
| --- | --- |
| Gap over 29 days | Stripe [keeps events for 30 days](https://docs.stripe.com/api/events/list). So it reads objects instead: every checkout, invoice, payment intent, refund, dispute and subscription made since; every live payment; every payment with an invoice; every dispute that was not won, since a lost one or a closed inquiry can change again; every subscription that is not final; and every payment with a pending refund, or one made in the 60 days before the gap, since a bank can still return it. Each is stored as an event of our own, so it is tried again, and staff are told if it cannot be read. All of them set the hold. It alerts |
| Fails, and the marker is over 2 hours old | Alerts, at most once an hour. The account is already [held](#holding) |
| Refusals | `payments.account_unchecked` until the start-up check passes |
| Crash | Starts again from `caught_up_to`. Events already stored are skipped |

#### Missing events

A missing event is one Stripe lists and we do not have. We may have been unreachable, or it is
still on its way, or the database lost rows. Underlay cannot tell which, so:

| The run | A missing event sets the hold |
| --- | --- |
| Began while [an old marker](#holding) already held the account, as after every start | Whatever its age. So does one already stored but not yet settled, which may have arrived just before the run |
| Any other | If it is over an hour old. It also alerts |

What [staff accepted](#left-over) does not set it again. One older than the account row never does. Without the first row, a backup from minutes ago
could be restored, its events stored but not yet read, and a paid order asked for again.
Stripe's own delivery mark [covers every
endpoint](https://docs.stripe.com/webhooks/process-undelivered-events), so it does not
decide this.

### Holding

While an account is held, `expect` and `may_ask` refuse with `payments.held`, so nobody is asked
twice. Events are still received and applied. It is held when any of these is true:

| Held when | Lifted by |
| --- | --- |
| The restore number in settings differs from the account's `restore_number` | Staff, with `lift_hold`, after [a restore](#restore-a-backup) |
| `held_since` is set, because catch-up found a missing event or a new `lost_row` | Itself, when a whole catch-up run has finished since and nothing is [left over](#left-over). Usually minutes. Or staff |
| The marker is old. `caught_up_to` is earlier than this process's start, or over 2 hours old | The next catch-up that finishes, never staff: `lift_hold` refuses with `payments.catch_up_first`. If that run found something, the hold above is already set, so there is no gap between the two. After a normal start this takes seconds |

The last one covers a backup restored without telling anyone. Its marker is from before the
restore, so nothing is asked for until catch-up has looked, and what it finds sets the hold
above until it is read. A database is never swapped under a running process. It does not cover [a
match that staff made](#restore-a-backup) since the backup: nothing finds that, and the hold can
lift by itself. So always raise the number.

#### Left over

`left_over` reports, for each account:

- events it added, or that set the hold, that are not settled
- payments and subscriptions flagged `lost_row`: Stripe has them with our ID, but the row was
  lost. An open checkout sends no event, so each run also lists what was made at Stripe, and
  the hold is on until these are stored as unmatched. A subscription with only an open checkout
  gets its lost ID back, so what the checkout makes is not a second one. The product closes an open one, and
  staff match one that is paid or on its way. Otherwise the record would look unpaid and be asked
  for again. One that ended with no money taken no longer counts

**While held, every live payment and `expected` subscription counts as asked for,** at its
`created_at`, because the ask may have been forgotten. While the restore numbers differ,
`find_asked` does not wait 24 hours when it finds nothing, because every process that could
still ask was stopped. Lifting a hold writes that to `asked_at` wherever it is null. One
from the last 20 hours is then asked for with the same keys, so Stripe returns the same
checkout. An older one must look first.

A hold that lifts by itself waits only for what its own runs found. Lifting one accepts everything
found before, so that blocks no later one, nor the next start. `lift_hold` needs a reason and
writes an audit row, which is how later runs know.

### Restore a backup

A restored database has forgotten recent payments and refunds, and thinks deleted people
still exist. Stripe has not forgotten the money. [Contract
063](063-privacy-requests-retention-and-audit.md#restoring-a-backup) gives the one order for
messages, payments and deletions together.

The [restore number](061-message-delivery-and-consent.md#restoring-a-backup) is contract 061's.
**One number, raised once before any process starts, covers both.** There is no separate command
to remember.

1. Stop every process, raise the number, and start again. The account is now held.
2. Let catch-up finish, from the backup's own `caught_up_to`. Payments made since the backup are
   found again. Any whose row was lost show as unmatched, with the money recorded.
3. Run the deletions made since the backup again. They come after catch-up, because until then a
   cancelled subscription still looks live and `forget_person` refuses. If it still refuses, there is
   a [second subscription](#a-second-subscription-from-one-ask) to cancel.
4. Clear what is [left over](#left-over).
5. Go through the other unmatched payments and subscriptions. The restore also forgot any match
   that staff made since the backup, and Stripe never knew of it. Such a payment has no
   `lost_row` flag, so it is not left over. Until it is matched again, its record looks unpaid. If
   the match is refused with `payments.record_busy`, the record has another payment that may still
   be paid. Call `find_asked` on that one first.
6. Lift the hold.

**Begin no new deletion before step 6.** A subscription whose row was lost does not say whose
it is, so `forget_person` cannot refuse for it, and it would go on charging someone who was deleted.
Contract 063's door does not cover this: it opens before the hold is lifted.

It never lifts by itself after a restore, because only the product knows that step 3 is done.

**Hooks** say why they were called. `Restore` means a receipt may have gone out before, so the
product puts access right without sending one. Every call says so while the restore numbers
differ, and so does one for an event found then, even after the hold is lifted. `CatchUp` is an ordinary missed event, and its receipt still needs sending.

Refunds need no special care: the read brings back every one. A product that sends refunds
itself calls `refresh` first and gives each an idempotency key from its own saved refund row.
While `is_held` it sends none.

## The Seam

| Underlay | Product |
| --- | --- |
| Receiving, checking and storing events | The path, and which accounts it uses |
| Reading Stripe, order, retries, replay, catch-up | Every call that asks for or returns money |
| Payment, refund, dispute and subscription state | Prices, what is sold, checkout offers, discounts, invoices |
| Amount asked against amount paid, and what is kept | What a partial refund or dispute means for access |
| The link to a record, and one live payment for each | The record, access rules, grace periods, asking again on purpose |
| Telling the product, once, in one transaction | Receipts, emails, wording |
| Holding, and finding what is left over | Raising the restore number, closing or matching what is left over, and lifting the hold |
| Clearing a person, export, clean-up | How long to keep things, when to delete, and whether a person still exists |
| Lists and actions for staff | Who may use them, and the screens |

It lives in a new crate, `underlay-payments`. Names may be tidied while building; the
split may not.

```rust
/// What the product supplies. `conn` is the open transaction: do not commit
/// it or call the network.
#[async_trait]
pub trait PaymentProduct: Send + Sync + 'static {
    /// Set your own rows from `change.now`. It may be called again with the
    /// same facts. Decide access with `kept()`, not `is_settled()` alone:
    /// a payment and its refund can arrive in one call.
    async fn payment_changed(&self, conn: &mut PgConnection,
        change: &PaymentChange) -> Result<Told, HookError>;

    /// Does this person still exist? Reads only; takes no lock. Say no once
    /// their account is closed, at the latest in the transaction that calls
    /// `forget_person`.
    async fn person_active(&self, conn: &mut PgConnection, person: Uuid)
        -> Result<bool, HookError>;

    /// `Active` does not mean paid. Decide access with `is_paid_up()`, and
    /// add any grace of your own.
    #[cfg(feature = "subscriptions")]
    async fn subscription_changed(&self, conn: &mut PgConnection,
        change: &SubscriptionChange) -> Result<Told, HookError>;
}

pub struct PaymentChange {
    pub now: PaymentView,
    pub why: Why, // Event | CatchUp | Restore | Support
}

pub enum Told { Done, Flag(&'static str) }

pub struct PaymentView {
    pub id: PaymentId,
    pub account: AccountName,
    pub record: Option<RecordRef>, // kind, ID and purpose; None when unmatched
    pub person: Option<Uuid>,      // None for a guest, once cleared, or in a hook if unmatched
    pub status: PaymentStatus,
    pub expected: Option<ExpectedAmount>, // currency, amount, rule
    pub paid: Option<Money>,       // in Stripe's currency; None until it reports one
    pub credit: i64,               // these three in the same currency
    pub discount: i64,
    pub credited_back: i64,
    pub paid_at: Option<DateTime<Utc>>,
    pub paid_outside: bool,
    pub uncollectible: bool,
    pub refunds: Vec<RefundView>,   // the columns of each row
    pub disputes: Vec<DisputeView>,
    pub objects: Vec<StripeObject>, // a change in these alone is not told
    pub flags: Vec<Attention>,
    #[cfg(feature = "subscriptions")]
    pub subscription: Option<SubscriptionLink>, // ID, period, reason
}

/// Defined in "Settled, owed and kept".
impl PaymentView {
    /// Was paid as asked, before refunds and disputes.
    pub fn is_settled(&self) -> bool;
    pub fn owed(&self) -> Option<Money>;
    /// What is left after refunds and disputes. Use this to decide access.
    pub fn kept(&self) -> Option<Money>;
}

impl AskKey {
    /// The idempotency key for one named call. Fails after `use_before`.
    pub fn for_call(&self, call: &'static str) -> PaymentResult<String>;
}

impl Payments {
    /// Before you lock or change your own existing rows.
    pub async fn expect(&self, conn: &mut PgConnection, new: ExpectedPayment)
        -> PaymentResult<PaymentId>;
    /// Not in a transaction. Call just before calling Stripe.
    pub async fn may_ask(&self, id: PaymentId) -> PaymentResult<AskKey>;
    pub async fn find_asked(&self, id: PaymentId) -> PaymentResult<Asked>;
    pub async fn cancel_expected(&self, conn: &mut PgConnection, id: PaymentId)
        -> PaymentResult<()>;
    pub async fn attach(&self, conn: &mut PgConnection, id: PaymentId,
        account: &AccountName, object: StripeObject) -> PaymentResult<()>;
    pub async fn lock_payments(&self, conn: &mut PgConnection, ids: &[PaymentId])
        -> PaymentResult<Vec<PaymentView>>;

    /// The start-up checks. The only way to get a `Payments`.
    pub async fn start(pool: PgPool, settings: PaymentSettings,
        alerts: Arc<dyn AlertSink>) -> Result<Payments, PaymentSetupError>;

    /// Check and store the event and queue its job together. Ok means 200.
    pub async fn receive(&self, account: &AccountName, signature: &str,
        body: &[u8]) -> PaymentResult<()>;
    pub async fn payment_by_stripe_id(&self, account: &AccountName, stripe_id: &str)
        -> PaymentResult<Option<PaymentView>>;
    pub async fn list_events(&self, filter: &EventFilter, limit: u32, offset: u64)
        -> PaymentResult<EventPage>;
    /// For staff.
    pub async fn list_payments(&self, filter: &PaymentFilter, limit: u32, offset: u64)
        -> PaymentResult<PaymentPage>;
    /// For staff. One row per UTC day and currency in `[start, end)`.
    pub async fn refunds_by_day(&self, account: &AccountName,
        start: DateTime<Utc>, end: DateTime<Utc>)
        -> PaymentResult<Vec<RefundDay>>;
    /// The job handlers. The product also schedules `sweep_task()`.
    pub fn register_jobs(&self, registry: &mut JobRegistry);
    pub async fn replay(&self, event: EventId, by: Actor, reason: &str)
        -> PaymentResult<()>;
    pub async fn refresh(&self, id: PaymentId, by: Actor, reason: &str)
        -> PaymentResult<PaymentView>;
    pub async fn tell_again(&self, id: PaymentId, by: Actor, reason: &str)
        -> PaymentResult<()>;
    pub async fn match_record(&self, id: PaymentId, record: RecordRef,
        expected: ExpectedAmount, person: Option<Uuid>, by: Actor, reason: &str)
        -> PaymentResult<()>;

    pub async fn is_held(&self, account: &AccountName) -> PaymentResult<bool>;
    pub async fn is_held_on(&self, conn: &mut PgConnection, account: &AccountName)
        -> PaymentResult<bool>;
    /// Lifts the hold early.
    pub async fn lift_hold(&self, account: &AccountName, by: Actor, reason: &str)
        -> PaymentResult<()>;
    pub async fn catch_up(&self, account: &AccountName)
        -> PaymentResult<CaughtUp>; // includes what is left over
    /// Uses the keep period in settings. Works in batches; run it on a schedule.
    pub async fn remove_old_payments(&self) -> PaymentResult<Removed>;

    pub async fn forget_person(&self, conn: &mut PgConnection, id: ErasureId,
        person: Uuid) -> PaymentResult<ErasureReceipt>;
    pub async fn export_person(&self, conn: &mut PgConnection, person: Uuid)
        -> PaymentResult<PersonPayments>;
}
```

`retire_account` is a plain function, because start-up fails until a stored account that
settings dropped is retired. It refuses while a payment is live. `retire_closed_account`
retires one even so, for an account that was closed at Stripe and can no longer be read.

The same calls for a subscription come with the feature: `expect_subscription`,
`may_ask_subscription`, `find_asked_subscription`, `cancel_expected_subscription`,
`lock_subscriptions`, `list_subscriptions` and
[support's three](#replay-by-support). `SubscriptionView` holds the ID, Stripe's ID, account,
record, person, status, items, `collection_method`, `latest_payment` (a whole `PaymentView`, so
`is_settled()`, `owed()` and `kept()` work on it), `earlier_unpaid`, `cancel_at`, `ended_at` and
flags. A change to the latest payment (including `uncollectible`), or to `earlier_unpaid`, counts
as a change to the subscription. `is_paid_up()` does not depend on `uncollectible`. Job handlers, the HTTP handler and read
functions for staff lists come with the crate. `sweep_task()` starts the jobs for `catch_up` and
event clean-up. `remove_old_payments` is not scheduled and stays off until Q-012 is settled. A
`testing` feature gives a scripted Stripe and a
signer. The scripted Stripe always answers `test`.

The adapter names its Stripe API version on every request and is tested against
recorded replies from it. The endpoint's own version does not matter, because only the
object's ID is taken from an event.

**TypeScript:** generated types for the staff lists only.

Staff lists read no `payment` table from the product. `list_events` filters combine:
account, status, kind, Stripe's event ID, and one payment (`EventFilter.payment`, our
`PaymentId`). `total` counts what the combined filter matches, and the order stays
newest first. There is no free-text search, no sort option and no lookup by our own
event ID: an app finds one event by `event_id`.

`refunds_by_day(account, start, end)` reads `[start, end)` by each refund's
`requested_at`, in UTC, for that account only. It counts `pending` and `succeeded`
refunds and no others, and gives one `RefundDay` per day and currency that has any:
the day, the currency, how many, and their sum in minor units. Currencies are never
added together, days with none have no row, and the product fills its own gaps. A
range longer than 400 days, or one that ends before it starts, is refused with
`payments.invalid`; an equal start and end gives no rows. A `RefundDay` holds nothing
about a person. Neither read needs a migration.

### Left in products

| Not shared | Why |
| --- | --- |
| Making checkouts, invoices, discounts and price changes | Each is shaped by what the product sells |
| Stripe customer records and the billing portal | A few lines each, tied to the product's idea of a customer |
| Access, seats and grace periods | Product rules |
| Accounting exports | Shaped by the accounts package. They should read refunds as well as payments |
| Making credit notes | No shared need yet. Their effect on what is [kept](#settled-owed-and-kept) is covered |

## Three Unlike Apps

All three are invented to test the seam. They are not planned products.

| | Larkfield: evening classes | Harbour Rowing Union: membership body | Brightwell: workplace training |
| --- | --- | --- | --- |
| Sells | Monthly plan, single courses, invoices to workplaces | Event entries and yearly fees | Seats by invoice, now and then by card |
| Records | Plan, course order, workplace order | Entry, fee | Seat order |
| `subscriptions` feature | On | Off: no table, setting or event kind | Off |
| Payment made from | Checkout, invoice | Checkout | Invoice, often `paid_outside` |
| Person | Student, or none for a workplace | Member, or none for a guest | None: the buyer is a company |
| Part refund | Keeps access | Keeps the entry | Staff choose which seats go |
| Dispute | Pauses access | Flags for the office | Flags for the office |
| Deleting someone | Cancels the plan, then clears the link | Clears the link | Nothing to clear here |

What this shaped:

- **An invoice paid by bank transfer** has no card payment, so a payment is the thing
  asked for, not a charge.
- **An invoice paid in two parts** is one payment that is `open` until it is all there.
- **Buyers with no account** mean `person_id` can be null from the start.
- **What a refund means** differs in all three, so Underlay reports what is kept and the rows
  behind it, and decides nothing.
- **An event with several entries and fees** for one member needs one payment for each record,
  and a deposit and a balance for one order need a `purpose` each.
- **An invoice for a subscription in an app without the feature** is recorded as an
  unmatched payment and flagged.

## Settings

| Setting | Default | Limits |
| --- | --- | --- |
| Account must be | None. The product must choose | `must_be_test` or `must_be_live`. [Live-account guard](#start-up) |
| Product | Required | A `PaymentProduct` that receives the applied views |
| Restore number | 0 | The same one as [contract 061](061-message-delivery-and-consent.md#settings). Raised at every [restore](#restore-a-backup) |
| Stripe call time | 10 seconds | Under half the job lease |
| Applied event history | 1 year | 60 days at least, since Stripe can resend for 30 |
| Ignored event history | 90 days | 60 days at least |
| Keep payment records for | None. The product must set it. Seven years is recommended | Counted from the last payment, refund or dispute. (Tom, 2026-12-23) |

Bad settings stop start-up. Received and stuck events are never cleaned up before their
payment. An account can have two signing secrets while one is being replaced.

**Each product has its own Stripe account,** one live and one test, because each is run as its
own company. (Tom, 2026-12-23.) So money nobody recognises always alerts. **No two databases share
one:** staging and each developer use their own
[sandbox](https://docs.stripe.com/testing-use-cases). Otherwise each would see the other's
checkouts as lost rows, and close them.

## Build Steps

All steps finish before the first product's full launch (Tom, 2026-12-22). Each is one
Underlay change that is safe to adopt alone. Consumers pin the merged commit under the
[temporary commit pin](023-release-and-compatibility-rollout.md#temporary-commit-pin).
One release follows step 5.

Use the [adoption guide](../../guides/190-upgrade-compatibility.md#adopting-payment-events)
to start with an empty database. A move of a running system needs its own design.
Proof starts with a fresh database and replays events with personal details replaced.

### Invoice gate

**For step 2,** four cases rest on Stripe's published description, not yet on real replies:

1. an invoice marked paid outside Stripe
2. an invoice paid by customer credit, wholly and in part
3. a credit note before payment that covers the whole invoice
4. credit notes after payment: refunded, given as customer credit, and settled outside Stripe

**An app that sells by invoice, issues credit notes, takes invoice payments outside Stripe or
uses customer credit may not take real money** until recorded replies for all four, with
personal details replaced, are in Underlay's tests and pass. An app that uses none of these may.

An app may start and exercise these flows in test mode while the replies are pending.

**For step 3,** everything about subscriptions rests on it: the first payment, a renewal, a failed
one, a plan change and a cancellation. **No app may take real money for a subscription** until
recorded replies for those pass too, and the four above if its subscriptions can meet them. A plan
change that leaves the customer in credit is one that can. The replies must also show what
`latest_invoice` and each line's `parent` and period are after a change of interval, and after a
renewal is made void and billed again.

The planner gets the replies from an empty Stripe sandbox. That is not left to the first app to
adopt the step. A follow-up Underlay task turns them into tests and fixes any difference. Until
then, tests that rest on the description have `published_description` in their names.

### Steps

| Step | Underlay adds | A product adopts | A product deletes |
| --- | --- | --- | --- |
| 1. Receive (built) | `underlay-payments` with base tables, types and schema check. Signature, account and mode checks, start-up checks, proving a secret, event store and staff list | The migration, the receive route, the live-account guard | Its signature code, test signer and key checks |
| 2. Payments (built) | Locks, read ticket, apply, retry, give up, replay. Payments, refunds, disputes. `expect` to `cancel_expected`. The hold for a restore, lifted by staff. `forget_person`, export | The calls in [Ask](#ask), the payment hook, `person_active`, and the restore number | Its handling of payment, invoice, refund and dispute events |
| 3. Subscriptions (built) | The `subscriptions` feature, with its erasure and export | The subscription hook. Skipped by a product without them | Its subscription handling |
| 4. Catch up (built) | Hourly catch-up, long-gap read, what is left over, and the holds for a missing event and an old marker | The restore runbook, and `Why::CatchUp` | Its own sync or repair jobs for payment state |
| 5. Clean up (built) | Clean-up of old events and payments (`remove_old_payments` stays off until Q-012) | `PaymentSettings::keep` with the keep period | Redundant housekeeping jobs |

Notes:

- **Step 4** only adds events and reads, so it has one build. Way back: go back to
  the step 3 build, which has no hold for an old marker and leaves the catch-up jobs alone. A held
  account must be released first.
- **Step 5** needs [Review B](#review-b-done) closed.
- A record never ships without its clearing and export.
- The product without subscriptions adopts each step first.

Steps 2 and 3 carry the most risk. Ship each alone, not beside another change to
payments.

**Watch after each step:** events by status, age of the
oldest `received`, stuck and unmatched counts, flags by reason, reads thrown away by the ticket,
and money in our totals against Stripe's for the same days.

## Proof

Existing tests move with the behaviour and keep their assertions. An expectation
changes only where a rule here differs. Tests of prices, access, seats, grace and
wording stay in the product and pass at every step.

New tests, in Underlay, on real Postgres with a scripted Stripe:

**Step 1**

- concurrent deliveries of one event store one event and one job
- job insertion failure rolls back the event and answers 503
- a new secret from another account is refused; one from ours is proved once; Stripe down
  while a secret is unproved gives 503
- `balance.available` and a customer event are stored with no object ID
- repeated 401s alert once
- each database `CHECK`, foreign key and unique index refuses the row it exists for,
  including a refund whose payment is in another account

**Replay**

- recorded event sets for: a one-off purchase, a failed then paid purchase, a delayed
  bank payment, an invoice paid in parts, outside Stripe, by credit and by credit note, full
  and part refunds, a refund that fails later, two disputes on one payment, a prevented one, a
  renewal, a failed renewal, a plan change, a cancellation
- each set in order, every event doubled, in every order (sampled above six events), and
  with each event missing and then found by catch-up. The final rows are the same every
  time, and the hook's last view equals them
- several events within one second, and two different events for one change

**Races and crashes**

- stop the process at every point between receiving and the final commit
- two workers on one event, and on two events for one payment
- a worker paused after its read while a newer read is applied: the old read is thrown
  away
- the hook fails, panics or flags: payment and product rows always agree. One that always
  fails still leaves the refund stored, `not_told` set, and the next good call clears both
- product flows, deletions and hooks that lock the same rows and queue messages, many times at
  once, with no deadlock left unresolved
- `expect` and `match_record` against `forget_person`, each finishing first: no person
  is left on any row

**Asking**

- two tabs and a retried request for one order: one payment, one checkout. The same with a
  match to that order at the same moment
- asking again for a paid order is refused, and works with `asks_again`
- a worker paused past `use_before` gets no key
- a Bacs payment in progress refuses a second ask for its whole week
- `find_asked` with an open checkout and no payment intent; a list that stops half-way; nothing
  found before and after 24 hours
- a declined payment, cancelled and asked for again
- the price changes between one tab's `expect` and its `may_ask`: no checkout at the old price
- an open invoice and a bank payment found at Stripe, then matched: `expect` at another price,
  `cancel_expected` and a second match all refuse, and `may_ask` sends the product to look first
- `cancel_expected` before and after asking, and at the same moment as `may_ask`

**Checks**

- wrong, old, missing and several signatures, and one that is not `v1`; one changed byte; a
  body over the limit
- live event on a test account and the reverse; an event naming another account; a valid
  signature for an object our key cannot read
- a live and a test key of the same account, each where the other is required; a balance reply
  with no `livemode`; a restricted key that may not make one of the reads
- a payment ID in `metadata` that belongs to another account
- every row of both [start-up](#start-up) tables, including a swapped key while Stripe is
  down, and no credential in any error
- the same event ID with a different object
- a customer-set `client_reference_id` that names someone else's record
- no card field, name, email or event body in any table, job row, log or error, using
  recorded events full of recognisable fake values

**Money**

- amount or currency differs, a payment after `ended`, a payment nobody asked for: always
  recorded, never settled when less than asked. 5000 GBP asked and 5000 JPY paid is not settled
- `up_to` with a lower price and no discount, and with a discount that covers everything, where
  Stripe takes no payment at all
- payment and full refund in one read: `kept()` is 0. Lost, won and closed disputes, an inquiry,
  and one in another currency
- one payment paid by two checkouts: both amounts counted and flagged, and access kept
- money through a recovery link, though apps must leave them off: stored, and it alerts
- an invoice payment taken off, then a refund on it; taken off one invoice and put on another;
  an unmatched payment applied to an invoice. The money is counted once
- a crash between asking Stripe and `attach`; asking again within 20 hours and after
- restore a backup from before a payment, a refund, a checkout, a cancelled subscription and a
  deletion, by raising the number. After catch-up every one is there, nobody is asked twice, and
  `may_ask` refused until the hold was lifted. An open checkout and a paid one with no row are both
  left over, also on the next run. `cancel_expected` refuses while held. Again with a gap over 30
  days, and with a queued job that had already asked
- the same with the whole database copied and put back by Postgres. A match made since the backup is
  gone and can be made again
- lift the hold and delete the person while a worker is paused in the middle of reading their payment
- Stripe answers 429 for three days: no try is used up, and other payments go on
- an unmatched payment alerts when it is found and again when it is paid
- each staff action needs a reason, and leaves one audit row with who, what and why
- the events of one payment: a second payment in the same account and events naming no
  payment are left out, `total` follows the filter, and the filter combines with `status`
- refunds by day: either side of midnight UTC, two currencies on one day, a failed (and a
  cancelled) refund and another account left out, the exact start and end instants, and
  each refused range (over 400 days, ending before it starts)
- a crash between two event lists leaves `caught_up_to` where it was
- a worker killed in an event, a read, catch-up and the sweep, with the product recovering nothing.
  A job taken 9 minutes ago is left alone, and a paused worker that comes back changes nothing
- the same restore without raising the number, from a day-old and a ten-minute-old backup:
  held at once, and nobody is asked twice. Pause between storing the events and reading
  them: still held. Again with the payment row lost; with the event delivered just before
  the run; and with a surviving row whose open checkout was forgotten, asked for at a new
  price
- a lost row that staff accepted does not stop a later hold from lifting
- a missing event over an hour old holds, even after a crash straight after it is stored, and lifts
  by itself; its receipt is sent

**Subscriptions**

- a renewal is matched, settled, and has no person once cleared
- a refunded latest payment shows in the subscription's own view
- two open invoices for one subscription
- `active` with an unpaid first invoice and with a bank payment in progress: not settled
- two tabs ask for one subscription: one is made

**Deletion and shape**

- clear a person, then a late refund arrives and the call is repeated. No person comes back
- a live subscription refuses clearing, and so does an open subscription checkout
- a second subscription from one ask refuses it too. It arrives before, during and after the
  deletion, with real pauses. Forged and foreign names, another customer and none; a renewal after
  the deletion; export, matching, a restored backup, and rows an earlier build stored
- a second payment from one ask is on the same row, and stays cleared
- deleting a product user deletes no payment row
- a payment goes seven years after its last refund, flagged or not, and not while it can change
- a hold on one person or everyone, a shut door and an unread log each keep every event and old
  payment, and clean-up carries on the day after. A hold placed during a batch, with a real pause,
  stops the next one. No guard, before and after privacy has started
- every column with personal data is cleared and exported, so a new one cannot be missed
- without the `subscriptions` feature, no subscription table, setting or hook exists
- the three apps above as test products

## Security Review

A reviewer who did not write the code does both parts. Findings are fixed or accepted by
Tom. A serious finding stops the next step.

**Review A, before step 1 is merged.** Stored shapes with every `CHECK`, key and index;
signature, secret, account and mode checks; start-up checks; the atomic event and job
insert; the seam; and what is kept from an event. The same reviewer then
checks step 2's change before it is merged: the read ticket, the lock order with contract 061 in
the same transaction, the applying transaction, one live payment for each record, the ask key,
moved objects, what is settled and kept, and a saved read after a failing hook.
Step 3's change is checked in the same way before it is merged: the latest payment and what is
unpaid beside it, one live subscription for each record, and clearing a person.

**Review B, after step 4 and before step 5 and full launch.** On the local stack:

- forged, altered, old, repeated and wrong-account events
- getting something for nothing: wrong amount, wrong currency, someone else's record, a
  test payment against a live record, a failed or refunded payment, a credit note, an `active`
  subscription nobody has paid for
- keeping something after a refund or dispute
- losing something that was paid for: paid twice, paid late, an invoice moved
- being charged twice, including two tabs, a slow bank payment, a crash, a restore and a
  day-old retry
- being charged after deletion
- stale checks and paused workers, with real pauses
- secrets: missing, swapped, replaced, and in logs or errors
- personal and card data in tables, jobs, logs, errors and backups
- staff actions: who can replay, match or lift a hold, and the audit row for each
- flooding the endpoint, and running out of Stripe's request limit
- a payment discovered by an event on a fresh database is stored, linked by Stripe ID
  and alerts when unmatched
- a full restore from backup

Out of scope: Stripe itself, the hosting platform, prices and access rules, and
[contract 063](063-privacy-requests-retention-and-audit.md), which has its own review.

### Review B: done

Done on 2026-12-24, by a reviewer who wrote none of steps 1 to 4. Each item was tried on real
Postgres with the scripted Stripe. No serious finding is open.

**Fixed:**

- Money that arrived on a payment already flagged `unmatched` raised no alert.
- A worker killed in the middle of a job left it `running` for good. The event, read or catch-up
  was never done, and after two hours nobody could be asked to pay. A killed sweep stopped every
  later one. See [When a worker is killed](#when-a-worker-is-killed).
- A guest who asked for the same record and amount was given the payment of someone deleted, and
  could never pay it.
- `forget_person` did not refuse for a second subscription made from one ask, so it went on charging
  someone deleted. Fixed after the review. See [A second
  subscription](#a-second-subscription-from-one-ask).

**Left to the restore steps,** because neither our rows nor Stripe can show it: a match made since the
backup, and whose a lost subscription is. See [Restore a backup](#restore-a-backup).

**Left to staff:** a subscription that nothing ties to a person, because it names no row of ours or has
another customer at Stripe. `forget_person` cannot refuse for it. It alerts, and so does each renewal.

**Open until the [invoice gate](#invoice-gate).** Stripe's description does not settle these, and the
scripted Stripe only repeats it:

- everything the gate lists, for invoices and for subscriptions
- whether an invoice can be made void while a bank payment for it is processing. We call it `ended`,
  so the customer could be asked again
- which event Stripe sends when money is taken off an invoice. Its guide names
  `invoice_payment.detached`, and its list of events does not. We do not ask for that kind
