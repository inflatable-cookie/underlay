# Contract: Payment Event Intake

Status: decided 2026-12-23, not built. [Build steps](#build-steps) gives the
order. Until a step lands, products keep running their own.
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

Stripe does not promise order, and event times are whole seconds. So Underlay
stores the event, answers, then reads the current object from Stripe and records
what it finds. Late, repeated and reordered events all lead to the same read and the
same answer.

| Taken from the signed event | Read from Stripe |
| --- | --- |
| Event ID, kind, account, test or live, object IDs | Status, amounts, dates, items, refunds, disputes |

The event's time is shown to staff. Nothing is ordered by it.

## Words Used Here

| Word | Meaning |
| --- | --- |
| Account | One Stripe account in one mode, test or live |
| Record | The product's own row a payment is for, such as an order |
| Payment | One thing someone was asked to pay for: a checkout, an invoice or a direct payment |
| Final | A state no later read should change |
| Unmatched | Real money or a real subscription with no known record |
| Stuck | An event Underlay stopped retrying. It stays visible |

## Rules

1. **Check first.** Nothing is parsed before the signature passes, and nothing is
   stored or acted on before the account and mode pass.
2. **Store before answering.** Stripe gets a 200 only once the event is committed.
3. **An event counts once.** The same event ID is never stored twice.
4. **Never backwards.** Only a newer read replaces an older one. See
   [the read ticket](#the-read-ticket).
5. **One transaction.** Underlay's change and the product's change commit together or
   not at all.
6. **Money is never refused.** A payment that is late, unmatched or the wrong amount
   is still recorded. It is flagged, and the product is told not to treat it as
   settled.
7. **Nothing is dropped silently.** Every signed event for our account ends as
   applied, ignored by kind, or stuck.
8. **No card data and no event bodies at rest.** See
   [what is not stored](#what-is-not-stored).
9. **Underlay never moves money.** It only reads from Stripe. The product makes every
   call that charges or refunds, after asking [`may_ask`](#ask).
10. **Unknown means not paid.** A status we do not recognise gives nothing and raises
    an alert.

## Stored Shapes

These are the hardest to change after launch, so they come first. They live in a new
`payment` schema, beside any tables a product already has. The
[growth rules in contract 030](030-auth-and-session-systems.md#stored-shapes) apply:
new columns are nullable or defaulted, growing lists are text checked in Rust, and
products copy numbered migrations.

Amounts are whole numbers in the currency's smallest unit, with the currency beside
them. Every table has a UUID `id`, `created_at` and `updated_at`. No table has a
foreign key to a product or account table, so deleting a user can never delete a
payment.

Subscription tables are a separate migration behind the `subscriptions` feature. A
product without subscriptions has neither.

### Account: `payment.account`

| Column | Notes |
| --- | --- |
| `name` | The product's name for it, such as `main`. Unique |
| `provider_account_id`, `mode` | `acct_…` and `test` or `live`, as Stripe reports them. Unique together. Never updated |
| `api_key_fingerprint` | SHA-256 of the last key Stripe confirmed. Written only with `checked_at` |
| `signing_fingerprints` | SHA-256 of each signing secret in use, so a change is noticed |
| `checked_at` | When Stripe last confirmed that key's account and mode |
| `caught_up_to` | Everything before this has been [caught up](#catch-up) |
| `held_since`, `held_reason` | Set while the product must not ask for money |
| `retired_at` | Set on purpose when an account is no longer used |

Grows by: another account is another row.

### Event: `payment.provider_event`

| Column | Notes |
| --- | --- |
| `account_id`, `event_id` | Unique together |
| `kind`, `object_id`, `related_ids` | Kind is text. `related_ids` holds IDs of payment objects, never a customer |
| `occurred_at`, `received_at` | Stripe's time, and the database's |
| `source` | `webhook`, `catch_up` or `import` |
| `status`, `reason` | `received`, `applied`, `ignored` or `stuck` |
| `attempts`, `next_attempt_at` | |
| `payment_id`, `subscription_id` | What it led to. Plain UUIDs. The subscription migration adds the second |

Grows by: a new kind is text. A kind we do not use is stored as `ignored`.

### Payment: `payment.payment`

| Column | Notes |
| --- | --- |
| `account_id` | |
| `record_kind`, `record_id` | The product's record, as text. Null when unmatched. Never a person |
| `person_id` | Null for someone with no account, or once cleared |
| `status` | `open`, `paid`, `ended` or `unknown` |
| `currency`, `amount_expected`, `amount_rule` | What the product asked for. `exact`, or `up_to` when Stripe may apply a discount |
| `amount_paid` | Total taken so far. An invoice may be paid in parts |
| `amount_refunded`, `amount_refund_pending`, `amount_disputed` | Totals of the rows below |
| `paid_at`, `paid_outside` | `paid_outside` means marked paid in Stripe with no card payment, such as a bank transfer |
| `last_failure` | Stripe's failure code. Never its message |
| `attention`, `attention_at` | Why staff should look. One or more of `unmatched`, `amount_differs`, `goes_backwards`, `object_conflict`, `unknown_status` |
| `asked_at` | First time the product was cleared to call Stripe |
| `read_ticket`, `applied_ticket`, `applied_read_at` | [The read ticket](#the-read-ticket) |
| `version`, `told_version` | What we know, and what the product's hook has committed |
| `source` | `expected`, `found` or `import` |
| `erasure_id` | Set once the person is cleared |

`payment.payment_object` maps each Stripe ID (checkout session, payment intent,
invoice, charge) to one payment. `account_id` and `object_id` are unique together, so
one Stripe object can never belong to two payments.

`open` moves to `paid` or `ended`. `ended` means Stripe can no longer take the money,
but money that arrives anyway still moves it to `paid`. `paid` is final: refunds and
disputes have their own rows and never turn it back.

Grows by: a new Stripe object is another `payment_object` row.

### Refund: `payment.refund`

`payment_id`, `provider_refund_id` (unique per account), `amount`, `currency`,
`status` (`pending`, `succeeded`, `failed`, `cancelled`), `reason` as Stripe's code,
and `requested_at`.

A refund is its own row because Stripe can fail one later, which lowers the total
again. `requires_action` is stored as `pending`. A refund missing from a later read is
kept and flagged, never deleted.

Grows by: a new status or reason is text. An unknown status counts as `pending` and is
flagged.

### Dispute: `payment.dispute`

`payment_id`, `provider_dispute_id` (unique per account), `amount`, `currency`,
`stage` (`inquiry` or `dispute`), `status` (`open`, `won`, `lost`, `closed`),
`provider_status`, `amount_withdrawn` (net of anything returned), `reason` as a code,
`respond_by` and `opened_at`.

A payment can have more than one. `lost` is not final, since an appeal can follow. The
latest read wins.

Grows by: a new Stripe status is kept in `provider_status`. Until we map it, `status`
stays `open` and the payment is flagged.

### Subscription: `payment.subscription`

Only with the `subscriptions` feature.

| Column | Notes |
| --- | --- |
| `record_kind`, `record_id`, `person_id`, `erasure_id` | As for a payment |
| `provider_subscription_id` | Null until Stripe has made it. Unique per account |
| `status` | `expected`, `never_started`, or Stripe's own word: `trialing`, `active`, `past_due`, `unpaid`, `paused`, `incomplete`, `incomplete_expired`, `canceled` |
| `items` | List of price ID, quantity, period start and end. Stripe keeps periods on items |
| `cancel_at`, `ended_at` | |
| Attention, ticket, version and source columns | As for a payment |

`canceled` and `incomplete_expired` are final. Coming back is a new subscription.

Grows by: a new Stripe status is text, stored as sent, and gives nothing until we know
it. `items` can gain optional fields.

`payment.subscription_payment` links a payment to a subscription with the period it
covers and why it was charged: `first`, `renewal`, `change` or `manual`.

Grows by: a new reason is text.

### Erasure: `payment.erasure`

The erasure ID chosen by the product, the time, and the IDs of the rows changed. It
holds no person.

Grows by: a new table adds its row IDs to the same list.

### What is not stored

| Never stored | Instead |
| --- | --- |
| Event bodies | At most 256 KiB is read into memory. The fields above are kept and the rest is dropped when the request ends. Stripe shows the full event for 30 days |
| Card number, brand, last four digits, expiry | Checkout happens on Stripe's pages. The adapter's types have no card fields |
| Name, email, address, phone, tax number | The product keeps what its invoices need |
| Stripe's free text, notes and `metadata` | Only our own payment or subscription ID is read from `metadata` |

### Personal data and deleting a person

| Table | Personal data | When a person is deleted |
| --- | --- | --- |
| `payment`, `subscription` | `person_id`. The record can also lead to a person through the product's tables | `person_id` is cleared. The amounts, dates and record stay |
| `refund`, `dispute`, `subscription_payment`, `payment_object`, `provider_event` | None of their own. They follow their payment | Kept |
| `account`, `erasure` | None | Kept |

Financial records usually have to be kept by law, so deleting someone removes the
link and leaves the money. The privacy design relies on this section.

- `forget_person` clears every row for that person in the product's transaction and
  returns a receipt of row IDs, as [contract 061](061-message-delivery-and-consent.md#receipt)
  does. The same erasure ID again changes nothing and returns the same receipt.
- The product decides when. If the law needs the link for a time, the product calls
  later. Nothing here contacts anyone, so there is no separate "start" step.
- It refuses with `payments.subscription_live` while they have a subscription that can
  still charge. The product cancels it first.
- Later refunds and disputes on a cleared payment still apply. The hook gets no person,
  and nothing fills one in again.
- `export_person` returns their payments, refunds, disputes and subscriptions, without
  fingerprints or staff IDs.
- `remove_old_payments` deletes finished payments, with everything that belongs to them,
  once they are older than the period the product sets. See
  [Q-007](../questions.md#q-007--how-long-do-we-keep-payment-records).
- What Stripe holds is outside these functions and belongs to the privacy design.

## The Read Ticket

This stops a paused process, a slow read or a second worker from writing old news.

1. In a short transaction, add one to the row's `read_ticket`. Remember the number and
   the database time. Commit.
2. Read from Stripe. No transaction is open and nothing is locked.
3. In the applying transaction, lock the row. If `applied_ticket` is higher than our
   number, a later read has already been applied, so ours is thrown away. Otherwise
   apply it and save our number and read time.

An event is settled by any applied read that **started after the event was received**.
So five events about one renewal usually cost one read, and an event whose read was
thrown away is either settled already or reads again.

A second guard sits behind the ticket: if a read would undo a final state, nothing
changes and the row is flagged `goes_backwards`.

## Lock Order

1. The account row in contract 030, if the product's transaction needs it.
2. Subscription.
3. Payments, in ID order.
4. Refunds and disputes.
5. The event.
6. The product's own rows.

- No call to Stripe or anyone else happens while a lock is held.
- A product flow that changes both calls Underlay's functions, or `lock_payments`,
  before it locks its own rows. `expect` only adds a row, so it can come at any point.
- The hook runs at step 6, so it may not lock an account. Work that needs one is
  queued as a job in the same transaction.
- If Postgres stops a flow to break a deadlock, the job tries again from a new read.

## Flows

Refusal codes start with `payments.`. Every flow can be repeated safely.

### Start-up

Checked before any worker runs or request is served, and again before a changed
credential is used. Every row that applies must pass; a failure always wins.

| Found | Result |
| --- | --- |
| No API key, or no signing secret, for an account in use | Fails: `payments.secret_missing` |
| The key belongs to another account or mode than the stored one | Fails: `payments.wrong_account`. A new account is a new name, never an edit |
| A stored account that settings no longer mention | Fails: `payments.account_missing`, until it is retired on purpose |
| A new key for the same account and mode | Starts. The change is audited and alerted |
| A new signing secret | Starts, audited and alerted. Stripe cannot tell us whose it is, so [reading back](#apply) proves it |
| A test account in production | Fails: `payments.test_account`, unless the product allows it |
| A live account where a test account is required | Fails: `payments.account_live` |
| Stripe rejects the key | Fails: `payments.account_unchecked` |
| No clear answer from Stripe | See the next table |

"No clear answer" means an error, a timeout, or a reply we cannot read.

| Test account required? | Key's fingerprint matches the last confirmed key? | With no clear answer |
| --- | --- | --- |
| Yes | Either | Fails: `payments.account_unchecked`. An earlier check does not count |
| No | No: new, changed or never confirmed | Fails: `payments.account_unchecked` |
| No | Yes | Starts. Events are stored, but nothing is applied until Stripe confirms the key |

So a Stripe outage cannot stop production restarting with the key it already had, and
an unproven key never starts anywhere. If a key changes while the process is running,
the process keeps the old one until the new one is confirmed.

**Live-account guard.** It has the same shape as the
[test-mail guard](061-message-delivery-and-consent.md#test-mail-guard). The product must
say whether a test account is required, and should say yes everywhere outside
production. Proof is Stripe's own reply to a read with that key, not the key's prefix.
The error never holds the credential.

### Ask

How a payment gets linked to the product's record before Stripe knows about it.

1. In its own transaction the product saves its order and calls `expect` with the
   record, person, currency and amount. It gets a payment ID.
2. It calls `may_ask`, which commits `asked_at` before any call is made.
3. It calls Stripe with an idempotency key made from the payment ID, and puts that ID in
   the `metadata` of everything it creates: session, payment intent, invoice,
   subscription.
4. It saves the Stripe ID with `attach`.

| | |
| --- | --- |
| States | `open`, then as Stripe reports |
| Refusals | `payments.held` during a restore. `payments.already_paid`. `payments.ended`: start a new payment. `payments.look_first` when the first ask was over 20 hours ago, because Stripe may forget the key after 24. The product then calls `find_asked`, which looks at Stripe for our ID and clears `asked_at` only if nothing is there |
| Crash | Before 3: nothing exists at Stripe. After 3: the event or the next read finds the payment by our ID. Asking again returns the same session |

Money asked for this way always has a row waiting for it.

### Receive and verify

1. Stop reading at 256 KiB.
2. Check the signature over the raw bytes in constant time, against each current secret
   for that endpoint, and its age against five minutes.
3. Parse only the fields we keep.
4. Check the mode, and the account if the event names one. Ordinary events do not, so
   each endpoint's secret belongs to one account.
5. In one transaction, insert the event and queue its job. Answer 200.

No call to Stripe happens here, so the answer is fast.

| Answer | When |
| --- | --- |
| 200 | Stored, already stored, or a kind we ignore |
| 400 | Signed, but unreadable, for the wrong mode or for another account. Alerts with the event ID only. Stripe keeps trying, which leaves time to fix a wrong setting |
| 401 | Missing, wrong or old signature |
| 413 | Too large. Alerts. [Catch-up](#catch-up) still finds it |
| 503 | Could not be stored. Stripe tries again |

The same event ID with different kept fields changes nothing, answers 200 and alerts.
**Crash:** either nothing was committed and Stripe sends it again, or the event and its
job both exist.

### Apply

A job, one event at a time.

1. If the event is no longer `received`, stop.
2. Find the payment or subscription: by our ID in `metadata`, then by a known Stripe ID,
   then by asking Stripe what the object belongs to. If there is none, create one with no
   record, flagged `unmatched`.
3. Take a [read ticket](#the-read-ticket), then read the whole picture: the payment with
   its refunds and disputes, or the subscription with its items. An invoice that belongs
   to a subscription reads both.
4. In one transaction, in [lock order](#lock-order): apply the read if its ticket is good,
   mark the event `applied`, and call the product's hook if `told_version` is behind.
   Commit.

| | |
| --- | --- |
| States | `received` to `applied`, or to `stuck` |
| Refusals | Stripe has no such object for our key: retried, then stuck as `not_ours`. This is what catches an event signed for someone else's account. An amount or currency that differs from what was asked is recorded and flagged, and the hook is told |
| Crash | Before commit nothing changed, and the job runs again with a new read. After commit the event is `applied` and the rerun stops at 1 |

`client_reference_id` is never trusted, because a customer can set it in a payment
link's address.

### Retry and give up

Waits grow from one minute to four hours. After 24 hours or 12 tries, whichever is
later, the event becomes `stuck` with its reason, and an alert goes out. Tries that
fail because Stripe is down do not count. The error is stored as a code. A sweep
queues again any `received` event whose job is missing.

A hook that cannot apply something should return `Flag(reason)`: the payment is saved
and staff see it. An error undoes both changes and tries again, so it suits only faults
that may pass.

A stuck event is not lost. The next good read of the same payment settles it.
**Crash:** the count is saved before each try, so a job that kills its worker still
ends as stuck.

### Replay by support

| Action | What it does |
| --- | --- |
| `replay(event)` | Puts a stuck event back to `received` |
| `refresh(payment)` | Reads Stripe again now |
| `tell_again(payment)` | Calls the hook with what we already know |
| `match_record(payment, record)` | Links an unmatched payment, then calls the hook. Refused with `payments.already_matched` if it has a record |

All four write an audit row naming who and why. None can create a state Stripe does not
report, so running one twice does no harm. The product decides who may use them.

### Catch up

Runs every hour, at start-up and after a restore.

1. List Stripe's events of the kinds we use, oldest first, from one hour before
   `caught_up_to`. Insert each as `received` with source `catch_up`. Ones we have are
   skipped.
2. After each page commits, move `caught_up_to` forward.

| | |
| --- | --- |
| Gap over 29 days | Stripe keeps events for 30 days. So it reads objects instead: every payment, refund, dispute and subscription made since; every open payment and open dispute; every subscription that is not final; and every payment with a pending refund, or one made in the 60 days before the gap, since a bank can still return it |
| Refusals | `payments.account_unchecked` until the start-up check passes |
| Crash | Starts again from the last saved page |

An event Stripe says it delivered but we do not have means we lost data. That alerts.

### Restore a backup

A restored database has forgotten recent payments and refunds. Stripe has not.

1. Before starting workers, run the `restored` command. It sets `held_since`, and marks
   every open payment with no Stripe ID as asked long ago, so the product must look
   before asking again.
2. Catch up from the backup's own `caught_up_to`.
3. Payments made since the backup are found again. If the product's order was lost too,
   they show as `unmatched`, with the money recorded.
4. The hold lifts when catch-up has reached the present and every event it added is
   settled. Staff can lift it over a stuck event, with a reason.

While held, `expect` and `may_ask` refuse, so nobody is asked twice. Hooks run with
`why: CatchUp`, so the product can redo access without sending a week-old receipt
again. Refunds need no special care: the read brings back every one. A backup also
brings back people deleted since, so the product runs those erasures again.

A product that sends refunds itself calls `refresh` first and gives each an idempotency
key from its own saved refund row. While held it sends none.

### Import

`import` takes rows a product already has.

- It adds a row only where none exists for that Stripe ID, and fills only empty record
  and person fields.
- It never changes a row that has had a Stripe read, and never fills in a person who
  was cleared.
- Every imported payment that is open, recent, refunded or disputed, and every
  subscription that is not final, is then read from Stripe. The read wins.

## The Seam

| Underlay | Product |
| --- | --- |
| Receiving, checking and storing events | The path, and which accounts it uses |
| Reading Stripe, order, retries, replay, catch-up | Every call that asks for or returns money |
| Payment, refund, dispute and subscription state | Prices, what is sold, checkout offers, discounts, invoices |
| Amount asked against amount paid | What a partial refund or dispute means for access |
| The link to a record | The record, access rules, grace periods |
| Telling the product, once, in one transaction | Receipts, emails, wording |
| Clearing a person, export, clean-up | How long to keep things, and when to delete |
| Lists and actions for staff | Who may use them, and the screens |

It lives in a new crate, `underlay-payments`. Names may be tidied while building; the
split may not.

```rust
/// What the product supplies. `conn` is the open transaction: do not commit
/// it or call the network.
#[async_trait]
pub trait PaymentProduct: Send + Sync + 'static {
    /// Set your own rows from `change.now`, not from the difference. It may
    /// be called again with the same facts.
    async fn payment_changed(&self, conn: &mut PgConnection,
        change: &PaymentChange) -> Result<Told, HookError>;

    #[cfg(feature = "subscriptions")]
    async fn subscription_changed(&self, conn: &mut PgConnection,
        change: &SubscriptionChange) -> Result<Told, HookError>;
}

pub struct PaymentChange {
    pub before: Option<PaymentView>, // what the product was last told
    pub now: PaymentView,
    pub why: Why, // Event | CatchUp | Support | Takeover
}

pub enum Told { Done, Flag(&'static str) }

pub struct PaymentView {
    pub id: PaymentId,
    pub account: AccountName,
    pub record: Option<RecordRef>, // kind and ID; None when unmatched
    pub person: Option<Uuid>,      // None for a guest, or once cleared
    pub status: PaymentStatus,
    pub expected: Option<ExpectedAmount>, // amount and rule; None if not asked for
    pub paid: Money,
    pub refunded: Money,
    pub refund_pending: Money,
    pub disputed: Money,
    pub paid_at: Option<DateTime<Utc>>,
    pub paid_outside: bool,
    pub refunds: Vec<RefundView>,   // the columns of each row
    pub disputes: Vec<DisputeView>,
    pub flags: Vec<Attention>,
    #[cfg(feature = "subscriptions")]
    pub subscription: Option<SubscriptionLink>, // ID, record, period, reason
}

impl PaymentView {
    /// Paid in full, matched, and the amount and currency agree.
    pub fn is_settled(&self) -> bool;
}

impl Payments {
    pub async fn expect(&self, conn: &mut PgConnection, new: ExpectedPayment)
        -> PaymentResult<PaymentId>;
    /// Not in a transaction. Call just before calling Stripe.
    pub async fn may_ask(&self, id: PaymentId) -> PaymentResult<AskKey>;
    pub async fn find_asked(&self, id: PaymentId)
        -> PaymentResult<Option<ProviderObject>>;
    pub async fn attach(&self, conn: &mut PgConnection, id: PaymentId,
        object: ProviderObject) -> PaymentResult<()>;
    pub async fn lock_payments(&self, conn: &mut PgConnection, ids: &[PaymentId])
        -> PaymentResult<Vec<PaymentView>>;

    pub async fn receive(&self, account: &AccountName, signature: &str,
        body: &[u8]) -> PaymentResult<Received>;

    pub async fn replay(&self, event: EventId, by: Actor, reason: &str)
        -> PaymentResult<()>;
    pub async fn refresh(&self, id: PaymentId, by: Actor, reason: &str)
        -> PaymentResult<PaymentView>;
    pub async fn tell_again(&self, id: PaymentId, by: Actor, reason: &str)
        -> PaymentResult<()>;
    pub async fn match_record(&self, id: PaymentId, record: RecordRef,
        person: Option<Uuid>, by: Actor, reason: &str) -> PaymentResult<()>;

    /// Run once after a restore, before any worker starts.
    pub async fn restored(&self, by: Actor, reason: &str) -> PaymentResult<()>;
    /// Lifts the hold early, over a stuck event.
    pub async fn lift_hold(&self, account: &AccountName, by: Actor, reason: &str)
        -> PaymentResult<()>;
    pub async fn catch_up(&self, account: &AccountName) -> PaymentResult<CaughtUp>;
    /// Uses the keep period in settings. Works in batches; run it on a schedule.
    pub async fn remove_old_payments(&self) -> PaymentResult<Removed>;

    pub async fn import(&self, conn: &mut PgConnection, row: ImportedPayment)
        -> PaymentResult<Imported>;
    pub async fn forget_person(&self, conn: &mut PgConnection, id: ErasureId,
        person: Uuid) -> PaymentResult<ErasureReceipt>;
    pub async fn export_person(&self, conn: &mut PgConnection, person: Uuid)
        -> PaymentResult<PersonPayments>;
}
```

`expect_subscription`, `attach_subscription` and `import_subscription` come with the
feature. `SubscriptionView` holds the ID, account, record, person, status, items,
`cancel_at`, `ended_at` and flags. Job handlers, the HTTP handler and read functions for
staff lists come with the crate. The product's own command line calls `restored`, and its
scheduler runs the jobs for `catch_up` and `remove_old_payments`. A `testing` feature gives a scripted Stripe and a signer. The scripted Stripe
always answers `test`.

The adapter names its Stripe API version on every request and is tested against
recorded replies from it. The endpoint's own version does not matter, because only IDs
are taken from events.

**TypeScript:** generated types for the staff lists only.

### Left in products

| Not shared | Why |
| --- | --- |
| Making checkouts, invoices, discounts and price changes | Each is shaped by what the product sells |
| Stripe customer records and the billing portal | A few lines each, tied to the product's idea of a customer |
| Access, seats and grace periods | Product rules |
| Accounting exports | Shaped by the accounts package. They should read refunds as well as payments |
| Credit notes | No shared need yet. A refund through Stripe is covered |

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
- **What a refund means** differs in all three, so Underlay reports totals and rows and
  decides nothing.
- **An invoice for a subscription in an app without the feature** is recorded as an
  unmatched payment and flagged.

## Settings

| Setting | Default | Limits |
| --- | --- | --- |
| Require a test account | None. The product must say yes or no | [Live-account guard](#start-up) |
| Allow a test account in production | No | |
| Shared account | No | Yes means other systems use this Stripe account. Unmatched payments without our ID are then listed but do not alert. See [Q-008](../questions.md#q-008--does-each-product-get-its-own-stripe-account) |
| Stripe call time | 10 seconds | Under half the job lease |
| Applied event history | 1 year | 60 days at least, since Stripe can resend for 30 |
| Ignored event history | 90 days | 60 days at least |
| Keep payment records for | None. The product must set it | Counted from the last payment, refund or dispute |

Bad settings stop start-up. Received and stuck events, and flagged payments, are never
cleaned up. An account can have two signing secrets while one is being replaced.

## Build Steps

All steps finish before the first product's full launch (Tom, 2026-12-22). Each is one
Underlay change that is safe to adopt alone. Consumers pin the merged commit under the
[temporary commit pin](023-release-and-compatibility-rollout.md#temporary-commit-pin).
One release follows step 5.

**Proof of adoption** is on the local stack with replayed events: a database filled by
the previous build with made-up people and payments in every status, and recorded
events with personal details replaced. A hosted test environment is not needed.

### Moving without losing or repeating

Steps 2 and 3 are adopted in two builds:

1. **Ready.** Imports old rows. The product calls `expect`, and Underlay reads and records
   beside the old code, but the hook is off. The old code still decides. A report
   compares the two. An event's status follows the old code, and our read runs as a
   separate job.
2. **Switch.** Starts once Ready has stopped. Runs the import again, then turns the
   hook on. Every row whose `told_version` is behind is told once, with `why:
   Takeover`. The old handler no longer runs.

| Case | Why it is applied once |
| --- | --- |
| Handled by old code before the step | The hook sees the product's row already agrees and changes nothing, so it sends no email |
| Received before the step, never finished | Its row is still `received`, so the new code applies it |
| Sent while nothing was running | Stripe retries for three days, and after step 4 catch-up finds it |
| An old row that differs from Stripe | The import reads Stripe, and the hook is told what is true |
| Event resent after the switch | The event row is already there |

**The way back** from Switch is to redeploy Ready. Until step 5 the hook also writes the
rows the old code reads, so the old code sees everything that was applied. Ready fetches
any event still `received` from Stripe by its ID and gives it to the old code. Never go
from Switch straight to the previous build. Going from Ready to the previous build is
safe once no event is `received` or `stuck`. A command reports that.

### Steps

| Step | Underlay adds | A product adopts | A product deletes |
| --- | --- | --- | --- |
| 1. Receive | `underlay-payments` with base tables, types and schema check. Signature, account and mode checks, start-up checks, event store and staff list | The migration, `receive` in front of its old handler, the live-account guard | Its signature code, test signer and key checks |
| 2. Payments | Read ticket, apply, retry, give up, replay. Payments, refunds, disputes. Import, `forget_person`, export | `expect`, `may_ask`, `attach` and the payment hook | Its handling of payment, invoice, refund and dispute events |
| 3. Subscriptions | The `subscriptions` feature, with its erasure and export | The subscription hook. Skipped by a product without them | Its subscription event handling and state machine |
| 4. Catch up | Hourly catch-up, long-gap read, `restored` command and hold | The schedule, and the restore runbook | Its own sync or repair jobs for payment state |
| 5. Clean up | Clean-up of old events and payments | A last comparison, and the keep period | Old event, receipt, dispute and subscription state tables. Double writes |

Notes:

- **Step 1** changes no payment state, so it has one build. The event is stored first,
  then the old handler runs in the same request and marks it applied in its own
  transaction. If the old handler fails, the answer is still an error, so Stripe tries
  again, but now the event is visible. A repeat of an applied event never reaches the
  old handler. Way back: the previous build, leaving the tables.
- **Step 1, guard.** Confirm every environment's key first. The guard will stop a
  development machine that holds a live key, which is the point.
- **Step 2, old payments.** Checkouts opened before the step have no ID of ours in
  `metadata`. They are found by the Stripe ID the import copied.
- **Step 2, subscriptions.** Until step 3, a product with subscriptions leaves them, and
  invoices that belong to one, with the old code. Each event has one owner, by kind and
  invoice type. Never both.
- **Step 3.** Grace periods, reminders and access move behind the hook unchanged.
- **Step 4** only adds events and reads, so it has one build. Way back: turn off the
  schedule. A held account must be released first.
- **Step 5** needs [Review B](#security-review) closed. Way back: restore the old tables
  from the final copy, kept for 30 days. Columns a product's own pages use can stay in
  the product, written by its hook.
- A record never ships without its clearing and export.
- The product without subscriptions adopts each step first.

Steps 2 and 3 carry the most risk. Ship each Switch alone, not beside another change to
payments.

**Watch after each step:** events by status, age of the oldest `received`, stuck and
unmatched counts, flags by reason, reads thrown away by the ticket, and money in our
totals against Stripe's for the same days.

## Proof

Existing tests move with the behaviour and keep their assertions. An expectation
changes only where a rule here differs. Tests of prices, access, seats, grace and
wording stay in the product and pass at every step.

New tests, in Underlay, on real Postgres with a scripted Stripe:

**Replay**

- recorded event sets for: a one-off purchase, a failed then paid purchase, a delayed
  bank payment, an invoice paid in parts and outside Stripe, full and part refunds, a
  refund that fails later, two disputes on one payment, a renewal, a failed renewal, a
  plan change, a cancellation
- each set in order, every event doubled, in every order (sampled above six events), and
  with each event missing and then found by catch-up. The final rows are the same every
  time, and the hook's last view equals them
- several events within one second, and two different events for one change

**Races and crashes**

- stop the process at every point between receiving and the final commit
- two workers on one event, and on two events for one payment
- a worker paused after its read while a newer read is applied: the old read is thrown
  away
- the hook fails, panics or flags: payment and product rows always agree
- product flows and hooks that lock the same rows, many times at once, with no deadlock
  left unresolved

**Checks**

- wrong, old, missing and several signatures; one changed byte; a body over the limit
- live event on a test account and the reverse; an event naming another account; a valid
  signature for an object our key cannot read
- every row of both [start-up](#start-up) tables, including a swapped key while Stripe is
  down, and no credential in any error
- the same event ID with different fields
- a customer-set `client_reference_id` that names someone else's record
- no card field, name, email or event body in any table, job row, log or error, using
  recorded events full of recognisable fake values

**Money**

- amount or currency differs, a payment after `ended`, a payment nobody asked for: always
  recorded, never settled
- a crash between asking Stripe and `attach`; asking again within 20 hours and after
- restore a backup from before a payment, a refund and a checkout. After catch-up every
  one is there, nobody is asked twice, and `may_ask` refused until then. Again with a gap
  over 30 days, and with a queued job that had already asked
- an old import after a newer read changes nothing

**Deletion and shape**

- clear a person, then a late refund arrives; repeat the call; import again. No person
  comes back
- a live subscription refuses clearing
- deleting a product user deletes no payment row
- every column with personal data is cleared and exported, so a new one cannot be missed
- without the `subscriptions` feature, no subscription table, setting or event kind exists
- the three apps above as test products

For each product, and for steps 2 and 3: fill the old build's database, go to Ready, to
Switch, back to Ready, to Switch again, then back to Ready and the previous build, with
events waiting at every stage. Each must be applied once, and each email sent once.

## Security Review

A reviewer who did not write the code does both parts. Findings are fixed or accepted by
Tom. A serious finding stops the next step.

**Review A, before step 1 is merged.** Stored shapes, signature and account checks,
start-up checks, the seam and what is kept from an event. The same reviewer then checks
the read ticket, lock order and applying transaction in step 2's change before it is
merged.

**Review B, after step 4 and before step 5 and full launch.** On the local stack:

- forged, altered, old, repeated and wrong-account events
- getting something for nothing: wrong amount, wrong currency, someone else's record, a
  test payment against a live record, a failed or refunded payment
- keeping something after a refund or dispute
- being charged twice, including after a crash, a restore and a day-old retry
- stale checks and paused workers, with real pauses
- secrets: missing, swapped, replaced, and in logs or errors
- personal and card data in tables, jobs, logs, errors and backups
- staff actions: who can replay, match or lift a hold, and the audit row for each
- flooding the endpoint, and running out of Stripe's request limit
- the import: totals match Stripe, and nobody gains or loses access
- a full restore from backup

Out of scope: Stripe itself, the hosting platform, prices and access rules, and the
later privacy design.
