# Contract: Message Delivery and Consent

Status: decided 2026-12-22, not built. [Build steps](#build-steps) gives the
order. Until a step lands, products keep running their own.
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

The design keeps what already works in current products and is stricter in places.
What each product adopts, deletes and must watch for is planned with that product,
not in this public file.

## Words Used Here

| Word | Meaning |
| --- | --- |
| Message | One thing for one person on one channel. A campaign to 5,000 people is 5,000 messages |
| Attempt | One call to the provider for one message |
| Service message | Needed to run the service: codes, receipts, account notices |
| Optional message | Anything a person can turn off: news, offers, nudges |
| Purpose | What a message is for, such as `newsletter`. Optional purposes have a consent rule |
| Suppression | A stop on an address |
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
10. **Unknown means stop.** An unregistered purpose, an unreadable check or a
    missing sender setting does not send.

## Stored Shapes

These are the hardest to change after launch, so they come first. They live in a
new `delivery` schema, so they can sit beside tables a product already has. The [growth rules in contract 030](030-auth-and-session-systems.md#stored-shapes)
apply: new columns are nullable or defaulted, growing lists are text checked in
Rust, and products copy numbered migrations.

**Addresses.** Live rows hold the address and `address_hash`, a keyed hash of the
address folded as contract 030 folds it. Every `address_hash` has an
`address_key_id` beside it, naming the key used. Deleting a person clears the address
and keeps the hash.

**Row IDs.** Every table below has a UUID `id`, so a receipt can name a row without
naming a person.

**Changing the hash key.** Every lookup by address tries the hash under each kept key,
not only the current one. A job rehashes rows that still hold an address. Forgotten
rows cannot be rehashed, so a key is kept for as long as any row names it.

### Message: `delivery.message`

| Column | Use |
| --- | --- |
| `id` | Also sent to the provider, so its events find their way back |
| `dedupe_key` | Unique. The product's name for "this message to this person". IDs only, never a name or address |
| `channel` | `email` or `in_app` |
| `kind`, `purpose` | `service` or `optional`, and which one |
| `template_key`, `template_version`, `inputs` | What to render. `inputs` is null for code messages |
| `is_code` | The message exists only in memory. The database refuses `queued` for these rows |
| `person_id`, `address`, `address_hash` | Who. `person_id` is null for someone with no account. `address` is filled only when it is fixed at queueing; otherwise it is looked up when sending |
| `group_id` | Campaign or automation run. Null for single messages |
| `not_before`, `expires_at` | When it may go, and when it is no longer worth sending |
| `status`, `reason`, `status_at` | See below |
| `read_at`, `created_at` | In-app read time; creation |
| `erasure_id` | The [erasure](#deleting-a-person) this row is part of. Set when it starts, even if the row is held |
| `forgotten_at` | Set when the row is cleared. Nothing may put an address back |

| Status | Meaning |
| --- | --- |
| `queued` | Waiting, including for a retry or the end of quiet hours |
| `sending` | An attempt is open, or a code message is between tries |
| `sent` | The provider accepted it, or an in-app message is visible |
| `unknown` | We cannot tell. Final unless an event or a lookup settles it |
| `delivered`, `bounced`, `complained` | The provider said so later |
| `failed` | Definitely not accepted, and no tries left |
| `skipped` | A check said no. `reason` says which |
| `cancelled`, `expired` | Stopped, or too late |

Grows by: a new purpose or status needs no migration. Text messages would be a new
`channel` and a phone number held in `address`.

### Attempt: `delivery.attempt`

`message_id`, `number`, `provider`, `address`, `address_hash`, `content_hash`,
`started_at`, `lease_until`, `finished_at`, `outcome`, `provider_message_id`,
`reason`.

- `outcome` is null while open, then `accepted`, `refused`, `try_later`,
  `not_ready` or `unknown`. A unique index allows one open attempt per message.
- `content_hash` proves a safe repeat carries the same content. It is null for
  code messages, because a short code can be guessed from a hash.
- `reason` is a short fixed word, never the provider's raw text.

Grows by: nullable columns, such as cost or a provider region.

### Provider event: `delivery.provider_event`

`provider`, `event_key` (unique together), `content_hash`, `kind`, `message_id`,
`provider_message_id`, `address_hash`, `occurred_at`, `received_at`, `applied_at`,
`erasure_id`.
The raw body is not stored, because it holds addresses and sometimes text.

Grows by: a new kind is text. An unknown kind is acknowledged and dropped.

### Suppression: `delivery.suppression`

`id`, `address`, `address_hash`, `scope`, `reason`, `source`, `person_id`,
`message_id`, `created_at`, `released_at`, `released_by`, `release_reason`,
`erasure_id`. A row in an erasure still stops messages.

| Reason | Scope | Lifted by |
| --- | --- | --- |
| `hard_bounce` | `all` | Support, with a reason |
| `complaint` | `optional` | Support, with a reason |
| `operator_block` | `all` or `optional` | Support, with a reason |
| `unsubscribed` | `purpose:<key>` or `optional` | The same person agreeing again |

One live row per address, scope and reason, so a later bounce does not overwrite a
complaint. A unique index covers `address_key_id`, `address_hash`, `scope` and
`reason` on live rows. It cannot see the same address under another key, so a new stop
first takes the address lock and looks under every kept key. The lock comes from the
folded address itself, so it does not change with the key. Rows are released, not
deleted.

Grows by: a new scope or reason is text.

### Consent: `delivery.consent_wording` and `delivery.consent_record`

`consent_wording` holds each text exactly as shown: `key`, `version`, `locale`,
`text`, `published_at`. It cannot be changed or deleted while a record points to it.

| `consent_record` column | Answers |
| --- | --- |
| `id`, `sequence` | Order written |
| `person_id`, `address`, `address_hash` | Who. A person with an account, or an address without one |
| `purpose`, `decision` | What: `granted` or `withdrawn` |
| `wording_key`, `wording_version`, `locale` | To which words. Null for a withdrawal with none |
| `decided_at`, `recorded_at` | When. They differ only for an import |
| `place` | Where, such as `web:sign_up` or `email:one_click` |
| `action` | How, such as `ticked`, `switched_off`, `one_click`, `operator` or `import` |
| `actor`, `evidence` | Who did it, if not the person. `evidence` is a message or import ID, never free text |
| `erasure_id` | The erasure this row is part of. Set when it starts, even if the row is held |
| `forgotten_at`, `keep_until` | Set when the row is cleared but kept as evidence, and when it then goes |

The latest row by `sequence` with no `erasure_id` is the current answer. That is what
separates a deleted person's row from a live contact who never had an account: both
have no `person_id`. The database refuses updates and deletes, except through the
[erasure functions](#deleting-a-person) and the clean-up of rows past `keep_until`.

Grows by: nullable columns. Consent given to one employer rather than the whole
app would add `on_behalf_of`.

### Unsubscribe token: `delivery.unsubscribe_token`

`token_hash` (unique), `message_id`, `person_id`, `address`, `address_hash`,
`purpose`, `created_at`, `expires_at`, `first_used_at`, `erasure_id`.

The token is derived from a secret and the message ID, so rendering again gives the
same link and only the hash is stored. It names the person and the address it was
sent to, so it still works after they change address. It can stop one purpose and
do nothing else.

Grows by: a wider choice, such as "stop everything", is a new `purpose` value.

### Clicks and throttles

| Table | Holds |
| --- | --- |
| `delivery.click` | One row per message and link: first time, last time, count |
| `delivery.throttle_claim` | Person or address hash, throttle key, message, `reserved`, `used` or `released`, end time, `erasure_id` |

Clicks are noisy because scanners follow links. They are never proof of consent,
reading or identity. There is no open tracking.

### Erasure: `delivery.erasure` and `delivery.erasure_address`

`erasure` holds `id`, `person_id` (unique, null for someone with no account),
`started_at`, and each kind cleared with its time. `erasure_address` holds
`erasure_id`, `address_hash` and `address_key_id` for each address given.

The person and hashes stay until every kind is cleared and the message history time
has passed since the last one. Then only the ID, kinds and times stay, so a very late
repeat still does nothing.

Grows by: a new kind is text.

### Deleting a person

The product decides when to delete, which kinds to hold and how long legal periods
are. Underlay does the work inside the product's transaction and returns proof. The
privacy design relies on this section.

**1. Start.** `start_erasure` takes an erasure ID chosen by the product, the person and
their addresses. In one transaction, under the same locks as the
[check](#check), it:

- marks all of their rows with the erasure ID, so later calls need only that ID
- cancels queued messages; a code between tries stops at its next check
- adds an `unsubscribed` stop, by hash, for every purpose whose current answer is
  `withdrawn` and which has none. It covers each address given and any on the consent
  row

**2. Clear.** `erase` clears one kind. Kinds can go in any order and in separate
transactions, days or years apart. It refuses with `erasure_not_started` if step 1 has
not happened.

`forget_person` is the one-call form. It runs step 1, then `erase` for every kind, in
one transaction. It has no rules of its own.

An erasure cannot be undone. A product with a cooling-off period waits before starting
one. Someone who comes back is a new person or contact, with new consent.

#### Whose rows

A row belongs to the erasure if it names the person, or if it names nobody and its
address or hash matches one given, under any kept key. Attempts, clicks and matched
events follow their message. A row that names someone else is never touched, even at
the same address. A row already in another erasure stays with that one.

The product passes every address it knows is theirs. `subject_addresses` lists those
on the person's own rows, so call it before starting. They are not added automatically,
because one may be a typing mistake that belongs to someone else.

#### Kinds

| Kind | Record | What happens when it is cleared |
| --- | --- | --- |
| `Messages` | Message | `forgotten_at` set. `person_id`, `address` and `inputs` cleared. Hash, dedupe key, kind, purpose, status and times stay until normal clean-up |
| | Attempt | Address, both hashes and provider ID cleared |
| | Open attempt | The call cannot be recalled. Its result is still recorded, without an address or provider ID |
| | Provider event | Provider message ID and address hash cleared. The event key stays, so a repeat is still a repeat |
| | Click | Deleted |
| `InApp` | In-app message and its clicks | Deleted |
| `Stops` | Suppression | Person, address and message link cleared. Hash, scope and reason stay for as long as the product sends mail, or we would mail someone who told us to stop |
| `Consent` | Consent record | Deleted. If the product gives a keep date: `forgotten_at` and `keep_until` set, and person, address and evidence cleared. Hash, purpose, wording, time, place and action stay until that date, then the row goes |
| `Tokens` | Unsubscribe token | Person and address cleared. Hashes stay, so an old email's link still works |
| `Throttles` | Throttle claim | Deleted. A "once ever" throttle does not outlive the person |

By default only the stops outlast normal clean-up. A product sets a keep date for
consent only if its lawyer says it needs the evidence. (Tom, 2026-12-23.)

What must go together, and how that is enforced:

| Together | Why |
| --- | --- |
| The start, before any kind | Otherwise a half-deleted person could still be sent to |
| A withdrawal and its stop | For an `AllowedUntilStopped` purpose, no record means yes. The start writes the stop first, so clearing `Consent` cannot lose it |
| A message, its attempts, events and clicks | They are found through the message, and a late result or event could put an address back. They are one kind and cannot be split |

A stop covers the address, so it also stops someone else sharing that inbox. We accept
that rather than lose it.

#### While a kind is held

- **Nothing sends.** The check stops any message that is part of an erasure. An open
  attempt that ends in `try_later` or `not_ready` becomes `cancelled`, not `queued`.
- **Nothing new starts.** `queue` and agreeing to a purpose refuse the person with
  `person_erased`. Using an erased message's dedupe key again returns that message and
  queues nothing. Someone with no account cannot be told from a contact who came back,
  so for them the product's own check decides.
- **Consent does not count.** A held `granted` never allows a message, and never
  answers for a new account or contact at the same address.
- **Stops still work.** Held or cleared, a suppression stops messages to that address.
- **Late news adds only a stop.** A bounce, complaint or unsubscribe adds its stop by
  hash, with no person, address or consent record, whichever kinds are held. If
  `Messages` is already cleared, the late event is stored without its provider message
  ID or hash.
- **Held rows stay.** Normal clean-up skips them until their kind is cleared.

**A message queued in another transaction** may commit just after the start. The minute
sweep and the check both look for the person's erasure, or, for a message with no
person, one for that address which started at or after the message's `created_at`. They
cancel the message and mark it. If its kind is already cleared, they clear it too, and
`changed` gets a receipt for it. The product's own check is the second guard.

#### Receipt

Each call returns one receipt per kind; the start returns its own. It holds the
erasure ID, the kind, the time and, for each table, how many rows were cancelled,
marked, added, cleared or deleted, with their row IDs. It holds no address, person,
hash or token. The product saves it in the same transaction, so the proof and the
deletion commit together. A held kind has no receipt.

**A repeat is safe.** Calls for one erasure wait for each other. The same ID and kind
changes nothing and returns empty lists with the time it was first done. The same ID
never reaches rows made by someone who came back later. If the first call rolled back, the repeat does the whole job. The same ID with a
different person or addresses is refused with `erasure_differs`. A second ID for the
same person is refused with `erasure_exists`, which names the first. An address found
later gets its own erasure.

A keyed hash is still personal data: anyone with the key and an address can test
it. Copies at the provider are outside these functions and belong to the privacy
design.

### Exporting what is held

`export_subject` takes a person, addresses or both, and returns everything held about
them in every delivery table. It changes nothing, and needs a repeatable-read
transaction so that all the rows are from one moment. It works during an erasure and
returns what is still held.

- **Which rows.** The same as [whose rows](#whose-rows), plus rows already in an
  erasure. Rows with only a hash are found by hashing each address given under every
  kept key. This includes stops, events with no message, and rows kept from a deleted
  account.
- **How each was found.** Every row says `person`, `address` or `hash`. An address can
  change hands, so a row found only by address or hash may be about someone else. The
  product decides whether to pass it on.
- **Other people.** Rows that name someone else are left out. A flag tells staff that
  there are some. It is not for the person asking.
- **Consent** comes with the exact words shown.
- **Left out:** tokens, every hash, key IDs, link signatures and staff IDs. A row that
  has a hash says "kept as a hash", and a staff action says "support".

A code message shows that a code was sent, never the code. `inputs` are returned as
stored, so the product checks them for other people's details. The result cannot be
printed or logged. The product proves who is asking, chooses the format and adds its
own tables, including old delivery tables during a [move](#moving-without-losing-or-repeating).

## Flows

Reply codes start with `delivery.`. Skip reasons are stored, not shown to the
recipient.

### Queue

The product calls `queue` in its own transaction. The message and one job are
written together through `JobRepository::enqueue_in_tx`. The job holds only the
message ID. A group has one lower-priority job that works through its messages for
a set time, then queues its successor in the same transaction. A large campaign
therefore cannot hold up a receipt.

| | |
| --- | --- |
| States | None → `queued` |
| Refusals | `purpose_unknown`, `template_unknown`, `expired`, `person_erased`. A group leaves out an erased person and counts them. The same `dedupe_key` returns the first message and queues nothing |
| Crash | Before commit nothing exists. After commit the job runs. A minute-by-minute sweep makes a new job for any queued message without one. Code messages are never `queued`, so it never picks one up |

**Code messages** are not queued. `send_code` takes the finished message in memory and
writes a row with `is_code` set, no inputs and status `sending`. It makes the same
checks and attempts. It is what a product's
[`AccountMailer`](030-auth-and-session-systems.md#the-seam) calls for a code. The row never
becomes `queued` and has no job:

| Outcome | Row | `send_code` returns |
| --- | --- | --- |
| `accepted` | `sent` | `Accepted` |
| `refused`, or a check says no | `failed`, or the check's own status | `NotSent` |
| `try_later` | Stays `sending` for up to two more tries in memory, a few seconds apart, never past `ends_at`. Then `failed` | `NotSent` |
| `not_ready`, or the provider is paused | `failed` at once. The provider still pauses and staff are alerted | `NotSent` |
| `unknown` | `unknown` | `Unknown` |

After a crash the code is gone and the person asks for another. The sweep only closes
the row: `unknown` if an attempt was left open past its lease, otherwise `failed` once
`ends_at` has passed. It never sends.

### Check

Render first; nothing has been sent, so this can be repeated freely. Then, in one
transaction with the message row locked:

| Order | Check | If it fails |
| --- | --- | --- |
| 1 | Still `queued`, or a code this process holds; not part of an [erasure](#while-a-kind-is-held), group not cancelled, no open attempt | Stop. Someone else has it |
| 2 | Past `expires_at` | `expired` |
| 3 | The product: does the person still exist, at what address, and does this still matter? | `skipped`, with the product's reason |
| 4 | Suppression for this address and kind | `skipped: suppressed` |
| 5 | Optional only: consent | `skipped: no_consent` or `unsubscribed` |
| 6 | Optional only: quiet hours, in the recipient's time zone | Stays `queued` with a later `not_before`. `expired` if that is too late |
| 7 | Optional only: throttle | `skipped: throttled`, or the throttle is reserved |

If all pass, the attempt and unsubscribe token are written, the message becomes
`sending`, and the transaction commits.

A consent or suppression change takes the same per-person or per-address lock. It
lands before the check and stops the message, or after it, when that one message
may already be on its way.

A crash before commit leaves the message as it was. After commit it is an
[uncertain outcome](#uncertain-outcome), even if the call never started.

### Send and retry

This table is for queued messages. Codes follow [their own](#queue).

| Adapter says | Message | Next |
| --- | --- | --- |
| `accepted` | `sent` | Throttle becomes used |
| `refused` | `failed` | Never retried. Throttle released |
| `try_later` | `queued` | Definitely not accepted. Retry after the provider's wait or 1, 5, then 30 minutes, up to 4 attempts, never past `expires_at`. Then `failed` |
| `not_ready` | `queued` | Our credentials or settings are wrong. Uses no attempt. Sending for that provider pauses and staff are alerted |
| `unknown` | `unknown` | See below. Throttle stays reserved |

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
duplicate. The same content must give the same bytes, including Message-ID, date
and part boundaries. If Resend says the key was used with other content, the
attempt stays unknown.

A code can be repeated only from memory, before `ends_at`. The person sees "we
couldn't confirm your email was sent" where contract 030 allows that, and can ask
again.

### Provider event

1. The adapter checks the signature or shared secret, then the age where the
   provider signs one, before anything is parsed.
2. The event is inserted by `event_key`. The same key and content is acknowledged
   and ignored. The same key with other content changes nothing and raises an alert.
3. It is matched by our message ID, then by provider message ID. It is never matched
   by address and time.
4. The message and any suppression change in the same transaction.

| | |
| --- | --- |
| States | A message moves only up this list: `unknown`, `sent`, `delivered`, `bounced`, `complained`. An event also corrects `failed` |
| Refusals | 401 for a bad signature or secret. 200 for repeats, conflicts and kinds we ignore, since retrying cannot help. 503 if we could not store it |
| Too early | An event for an open attempt settles it. One for a message waiting to retry settles it and cancels the retry. One with no match is kept, and applied when an attempt records that provider message ID |
| Crash | Nothing was committed and the provider sends it again, or everything was |

An event with no match still suppresses its address after a hard bounce or
complaint. Only the hash is stored, because the person may have been deleted. The same
holds for an event that matches a message in an erasure: it adds the stop by hash, with
no person or address, and no consent record. A provider lifting its own block is recorded but never renews consent or lifts ours.

### Bounce and complaint

| Event | Message | Address |
| --- | --- | --- |
| Hard bounce | `bounced` | Stops everything, including codes |
| Soft bounce | Status unchanged; the event is stored | Nothing |
| Complaint | `complained` | Stops optional messages and, for an optional message, adds a `withdrawn` consent record for its purpose |

A complaint never stops a service message, such as a code or receipt, even when the
complaint was about one. (Tom, 2026-12-22.)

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
| `POST` with `List-Unsubscribe=One-Click` | Unsubscribes. No cookies, no sign-in, no redirect |
| `POST` from the page's button | The same. The page must not send it by itself, because some scanners run scripts |
| Any other `POST` | 400, nothing changes |

In one transaction: add a `withdrawn` record and the suppression. Queued messages are
left alone and stop at their own check. A token in an erasure adds only the stop, by
hash.

| | |
| --- | --- |
| States | Unused → used. Using it again gives the same success and adds nothing |
| Refusals | `token_unknown` (404), `token_expired` (410, with a way to manage preferences) |
| Crash | All or nothing. The person or mail client can press again |
| Limits | Only failed tokens count towards a limit, since mail providers send many good ones from one IP |

Tokens last two years by default and at least one. Existing links in people's
inboxes must keep working, so an adopting product imports stored tokens as hashes or
supplies a checker for its old signed ones until the last has expired.

### Consent change

| | |
| --- | --- |
| Input | Purpose, decision, place, action. The server fills in the wording it offered, and refuses a version that is not current |
| States | No record, `granted`, `withdrawn` |
| Refusals | `purpose_unknown`, `wording_out_of_date` (409, show the new text), `not_optional`, `person_erased` |
| Same answer again | Agreeing to new wording adds a row. An exact repeat adds nothing |
| Agreeing | Lifts an `unsubscribed` stop made by the same person for that purpose. Never a bounce, complaint or operator block |
| Withdrawing | Always works, whatever the wording version. During an erasure it adds only the stop, by hash |
| Crash | All or nothing |

Each optional purpose has one rule, chosen by the product: `NeedsConsent`, or
`AllowedUntilStopped` for a purpose the law lets it send without asking. For the
second, no record means yes and `withdrawn` means no.

Cookie choices and acceptance of terms are not message consent and stay where they
are. Permission to share data with another service is not message consent either.
Neither one implies the other, and it is never stored as a delivery purpose.

### Clicks

A signed link names the message and the target, so it cannot be turned into an open
redirect. `GET` counts and redirects; `HEAD` only redirects. If counting fails, the
person is still redirected. A bad signature goes nowhere. Service messages with
codes have no tracked links.

### Campaigns, automations and in-app messages

- **Campaigns.** The product freezes its audience and queues one message per person
  with a key made from the campaign and person. A crash part-way is safe to repeat.
  Cancelling a group stops everything not yet `sending`.
- **Automations.** The product decides that something happened. Its key is made from
  the automation, event and person. Quiet hours delay a message; they do not lose
  it unless it expires.
- **Throttles.** "Once ever" and "once per period" are reserved at the check. An
  unknown outcome keeps the reservation, so the person is not messaged twice.
- **In-app.** No provider, address, consent or attempt. The message is visible when
  its check commits, its text is rendered when read, and marking it read twice does
  nothing.

## The Seam

| Underlay | Product |
| --- | --- |
| Messages, attempts, retries, outcomes | What to send, when and to whom |
| Provider adapters and events | Provider account, sender names and domains |
| Suppression and release | Who may release, and the audit row |
| Consent record and current answer | Purposes, their rule, wording and legal text |
| Unsubscribe tokens, headers and handling | The page, its words and the footer |
| Quiet hours, throttles, groups | Their values, audiences, approval, automations |
| Click counting | Which links count, and reports |
| Clean-up, erasure by kind, receipts | How long to keep things, when to delete, what to hold and why, and saving receipts |
| Export of everything held | Who may ask, the format, and its own tables |
| The test-account check | Whether to require it |

It lives in a new crate, `underlay-delivery`, because consent and in-app messages
are not email. Provider adapters stay in `underlay-email`. Names may be tidied
while building; the split may not.

```rust
/// What the product supplies. `conn` is the open transaction: do not commit
/// it or call the network.
#[async_trait]
pub trait DeliveryProduct: Send + Sync + 'static {
    /// Every purpose the product uses. Read once at start-up.
    fn purposes(&self) -> Vec<PurposeRule>;

    /// Same inputs and links must give the same content.
    async fn render(&self, message: &MessageRef, links: &Links)
        -> Result<Rendered, RenderError>;

    /// Is it still wanted, at what address, and with what limits?
    async fn check(&self, conn: &mut PgConnection, message: &MessageRef)
        -> DeliveryResult<Check>;

    /// A message changed status. For counts and campaign screens. Carries a
    /// receipt when a late message was cleared for an erasure.
    async fn changed(&self, conn: &mut PgConnection, change: &MessageChange)
        -> DeliveryResult<()> { Ok(()) }
}

pub enum Check {
    Send { address: Option<EmailAddress>, limits: Limits }, // no address: in-app
    Skip(&'static str),
}

/// Separate types. Neither converts into the other.
pub struct ServiceMessage { /* service purpose, person or fixed address, ... */ }
pub struct OptionalMessage { /* optional purpose, person or address, ... */ }

/// Finished content in memory. Cannot be serialized or printed.
pub struct CodeMessage { /* service purpose, address, content, ends_at */ }

impl Delivery {
    pub async fn queue(&self, conn: &mut PgConnection, message: ServiceMessage)
        -> DeliveryResult<Queued>;
    pub async fn queue_optional(&self, conn: &mut PgConnection,
        message: OptionalMessage) -> DeliveryResult<Queued>;
    pub async fn queue_group(&self, conn: &mut PgConnection, group: GroupId,
        messages: Vec<OptionalMessage>) -> DeliveryResult<GroupQueued>;
    pub async fn cancel_group(&self, conn: &mut PgConnection, group: GroupId)
        -> DeliveryResult<u64>;
    /// Not in a transaction. Call after commit.
    pub async fn send_code(&self, message: CodeMessage)
        -> DeliveryResult<CodeOutcome>; // Accepted | NotSent | Unknown

    pub async fn record_consent(&self, conn: &mut PgConnection,
        change: ConsentChange) -> DeliveryResult<ConsentState>;
    pub async fn unsubscribe(&self, token: &str) -> DeliveryResult<Unsubscribed>;
    pub async fn suppress(&self, conn: &mut PgConnection, stop: Stop)
        -> DeliveryResult<()>;
    pub async fn release(&self, conn: &mut PgConnection, id: Uuid,
        by: Actor, reason: &str) -> DeliveryResult<()>;

    /// Addresses on this person's own rows. Call before starting an erasure.
    pub async fn subject_addresses(&self, conn: &mut PgConnection, person: Uuid)
        -> DeliveryResult<Vec<EmailAddress>>;
    /// Stops all sending and marks the rows. Must come before `erase`.
    pub async fn start_erasure(&self, conn: &mut PgConnection, id: ErasureId,
        subject: &Subject) -> DeliveryResult<ErasureReceipt>;
    /// Clears one kind.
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
pub struct Subject { /* person: Option<Uuid>, addresses: Vec<EmailAddress> */ }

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
chooses paths and who may use them.

**TypeScript:** generated request and reply types only. The unsubscribe page and
preference switches are a button and a list, so there is nothing worth sharing.

### Adapters

`EmailAdapter` gains a `deliver` method that reports what happened. The current
`send` stays until the closing release. Every adapter must:

| Report or do | Detail |
| --- | --- |
| One of five outcomes | `accepted` with the provider's ID, `refused`, `try_later` with a wait, `not_ready`, `unknown`. Anything unrecognised is `unknown` |
| What it supports | Duplicate refusal and for how long, lookup by our ID, streams, event kinds |
| Carry our message ID | As metadata, a tag or a header that comes back in events |
| One call per attempt | No hidden retries or redirects, and a time limit shorter than the lease |
| Keep streams apart | Service and optional use different streams or senders. A missing one stops start-up and never falls back to the other |
| Check and translate events | To `delivered`, `hard_bounce`, `soft_bounce`, `complaint` or `unsubscribed`, with a stable event key |
| Keep secrets out | No token, address or body in errors, logs or debug output |
| Say what its account is | `test`, `live` or `unknown`, by asking the provider. See [the test-mail guard](#test-mail-guard) |

| Adapter | Work |
| --- | --- |
| SMTP | Tell permanent from temporary refusals, and a failure before the message was handed over from one after. Optional duplicate-refusal header. Resend's signed events |
| SES | Turn off the SDK's retries. Configuration set per stream. Tag for our ID. Signed SNS events |
| Postmark | New, and needed by a product that already sends through it. A working adapter moves in, then gains outcomes, metadata, lookup and events |

Postmark does not sign events, so its handler needs HTTPS and a secret, compared in
constant time. Its event key is the event ID for bounces and complaints. Subscription
changes have none, so their key is built from stream, recipient hash, time and new
state. On broadcast streams Postmark manages unsubscribing unless the account is
approved to use its own links. Either way its subscription change lands in our
consent record. An unsubscribe that Postmark reports before we do is the same change.

### Test-mail guard

This stops a test system from mailing real people. For each provider, the product says
whether a test account is required. It should say yes everywhere outside production.
Underlay does not guess which environment it is in.

When required, every credential for that provider is checked at start-up, before any
worker runs, and again before a changed one is used:

| Adapter says | Start-up |
| --- | --- |
| `test` | Continues |
| `live` | Fails with `mail_account_live` |
| `unknown`, an error, a timeout or an unreadable reply | Fails with `mail_account_unchecked` |

The error names the provider and stream, never the credential. `test` means the
provider has confirmed that the account delivers to nobody. A setting, host name or
token prefix is not proof.

| Adapter | Can it prove it? |
| --- | --- |
| Postmark | Yes. The server details give a delivery type: `Sandbox` is `test`, `Live` is `live`, anything else is `unknown`. The adapter moving in at step 1 already does this. Keep it, with its test |
| SES | No, so `unknown`. A sandboxed account still delivers to verified addresses |
| SMTP | No, so `unknown`. A product using a local mail catcher does not require the check for it |

## Three Unlike Apps

All three are invented to test the seam. They are not planned products.

| | Larkfield: evening classes | Harbour Rowing Union: membership body | Brightwell: workplace training |
| --- | --- | --- | --- |
| People | Students, staff | Members, club officers | Staff, and employer contacts with no account |
| Service | Codes, receipts, class changes | Codes | Codes, "your training is overdue" |
| Optional | Offers, reminders to book | Monthly newsletter | Weekly summary for employers |
| Consent rule | `NeedsConsent` | `AllowedUntilStopped` | `AllowedUntilStopped` for the summary |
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
- **A shared inbox**, such as an employer's office, has one address stop. One person
  agreeing again does not lift another's.
- **A hold on some records** is why deletion works by kind, and why stopping all sending
  comes first.
- **Calling a message "service", or a purpose `AllowedUntilStopped`, is a legal choice.** Types stop accidents; they do
  not make the choice right. The review reads the list of purposes.

## Settings

| Setting | Default | Limits |
| --- | --- | --- |
| Attempts per message | 4 | 1–10 |
| Provider call time | 10 seconds | Under half the lease |
| Attempt lease | 60 seconds | Longer than the call and the shutdown settle time |
| Service message end | 24 hours | Required for codes |
| Optional message end | 72 hours | 14 days at most |
| Unsubscribe token life | 2 years | 1 year at least |
| Click link life | 90 days | 1 year at most |
| Require a test account | None. The product must say yes or no for each provider | [Test-mail guard](#test-mail-guard) |
| Keep consent records after deletion | No. They are deleted | A period the product's lawyer asks for, passed as `keep_consent_until` |
| Message and attempt history | Product sets it | 30 days at least, so a replayed event still finds its key |

Bad settings stop start-up. Token, click and address-hash secrets are separate, and
each has a current key and older ones that still verify.

## Build Steps

All steps finish before the first product's full launch (Tom, 2026-12-22). Each is one
Underlay change that is safe to adopt alone. Consumers pin the merged commit under
the [temporary commit pin](023-release-and-compatibility-rollout.md#temporary-commit-pin).
One release follows step 6.

**Proof of adoption** is on the local stack with replayed data: a database filled by
the previous build with made-up people, messages in every status, and recorded
provider events with their addresses replaced. A hosted test environment is not
needed.

### Moving without losing or repeating

Each product adopts a sending step in two builds:

1. **Ready.** Adds the tables and copies old sends, stops and choices across. It can
   work both old and new queues, but still queues the old way. The old code now also
   claims its key in `delivery.message` in the same transaction. Suppression,
   consent and unsubscribes are written to both places, and a stop in either one
   counts. The copy runs again once the previous build has stopped.
2. **Switch.** Queues the new way. Old messages finish in the old code.

| Case | Why it is sent once |
| --- | --- |
| Queued before the step | Its old job finishes it. The new code never picks it up |
| The same event replayed after the switch | The key is built the same way, and the row is already there |
| Old attempt left open | Copied as `unknown`. Not sent again |
| Old attempt certainly refused, with tries left | Copied as open to takeover. The first new `queue` with that key fills in the inputs and sends |
| Old reason does not prove a refusal | Copied as `unknown` |

Ready also copies in both directions each time it starts, so what Switch recorded
reaches the old tables. The newer change wins, so a stop lifted since is not brought
back. In both builds, starting an erasure also stops the old code sending to that
person, and clearing a kind clears it in old and new tables in the same transaction.
A copy skips every kind an erasure has cleared, and marks rows it copies for a held
kind, so it cannot restore an address or make a held row live. Until step 6, erasure rows
keep their person and hashes so that the copy can tell.

**The way back** from Switch is to redeploy Ready, which sends what Switch queued.
Never go from Switch straight to the previous build. Going from Ready to the previous
build is safe when both are true:

- no message queued by Switch is still `queued` or `sending`, because the previous build
  cannot see the new queue
- the copy back has finished, so the old tables hold every stop, choice and sent key

A command reports both. Old code goes only when no old work is unfinished; old tables
stay until step 6.

### Steps

| Step | Underlay adds | A product adopts | A product deletes |
| --- | --- | --- | --- |
| 1. Shapes and adapters | `underlay-delivery` with tables, types and schema check, including erasure. Adapter outcomes. Postmark adapter. Test-mail guard | The migration, the test-mail guard, and the Postmark adapter if it uses one | Its own provider adapter |
| 2. Service mail and suppression | `queue`, `send_code`, attempts, retry, recovery sweep, provider events, suppression. Erasure, `forget_person` and export, for `Messages` and `Stops` | Codes, receipts, account notices, provider events, deletion | Its service-mail outbox, sending helpers and webhook handling |
| 3. Consent and unsubscribe | Wording, consent record, tokens, headers, handlers. Erasure and export for `Consent` and `Tokens` | Sign-up and preference choices, unsubscribe, support view | Its token making, consent writes and opt-out writes |
| 4. Campaigns | Groups, cancel, counts, clicks. Clicks join `Messages` in erasure and export | Campaigns and newsletters | Its campaign sender and per-recipient claims |
| 5. Automations and in-app | Quiet hours, throttles, in-app messages. Erasure and export for `InApp` and `Throttles` | Automations and in-app messages, if it has them | Its throttles, leases, in-app delivery and the last of its outbox |
| 6. Clean up | Removes `send` from the adapter trait. Breaking, so the closing release is a minor one | A last comparison of old and new tables | Old outbox, event, suppression, consent and delivery tables; double writes |

Notes:

- **Step 1** changes no queue, so it has one build. Way back: the previous build,
  leaving the empty tables.
- **Steps 2 to 5, deletion and export.** A record kind never ships without its erasure
  and export. `forget_person` covers the kinds built so far; until the last one lands,
  the product still deletes and exports the rest itself. From step 3, starting an erasure
  also turns withdrawals into stops. Before that, the product adds them with `suppress`.
- **Step 2 and contract 030.** Its step 3 introduces `AccountMailer`. Either may land
  first: the mailer calls whatever sender the product has, and this step changes that
  one call. Codes in flight are not carried across; the person asks again.
- **Step 2, campaigns.** Until step 4 they keep their own sender but use the shared
  suppression and pass our message ID, so provider events reach their screens through
  `changed`. A late event for an older send still stops the address but may match no
  message.
- **Step 3, deletion.** Consent records go with the person unless the product sets a
  period. The stop is written first, so nothing waits on that choice.
- **Step 3, copied consent.** Every past decision is copied in order with its time,
  source and wording version. Where the exact words are not known, the wording row says
  so. Nothing is filled in by guesswork. Old opt-outs become `withdrawn` records with
  action `import`.
- **Step 3, old links.** Stored tokens are copied as hashes. A checker for old signed
  tokens stays until the last one expires, even after step 6.
- **Step 4.** A campaign started before Switch finishes in the old code. One is never
  split between the two. Audiences, approval, templates, rendering and admin screens
  stay in the product.
- **Step 5.** In-app messages keep their IDs and read state. Copied throttle claims keep
  "once ever" true. Event matching and automation settings stay in the product. Its own
  "is this still true?" checks move behind `check`.
- **Step 6** needs [Review B](#security-and-privacy-review) closed, and old delivery
  history copied or past its keeping time. Way back: restore the old tables from the
  final copy, kept for 30 days.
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
- a `withdrawn` answer with no stop, for an `AllowedUntilStopped` purpose: clearing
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
- the test-mail guard: `test` starts; `live`, `unknown`, an error, a timeout and an
  unreadable reply do not; the error holds no credential. For Postmark, from recorded
  server details
- with no keep date, no consent row is left and every stop still blocks
- with a keep date, the row is cleared, goes on that date, and does not answer for a new
  contact with no account
- a stop made under an old hash key still blocks, and is not added twice
- the three apps above as test products

For each product and each sending step: fill the old build's database, go to Ready, to
Switch, back to Ready and to Switch again, then back to Ready and the previous build, with work queued at every stage. Mailpit,
or a local fake of Postmark, must show each message exactly once, except those listed
as unknown.

## Security and Privacy Review

A reviewer who did not write the code does both parts. Findings are fixed or accepted
by Tom. A serious finding stops the next step.

**Review A, before step 1 is merged.** Stored shapes, consent evidence, address hashing,
the seam and the test-mail guard. For deletion: the kinds, what must go together, holds,
receipts and repeats. For export: whose rows are returned and what is left out. The same
reviewer then checks the check and attempt transaction, and the first erasure and export
code, in step 2's change before it is merged.

**Review B, after step 5 and before step 6 and full launch.** On the local stack:

- sending twice, sending after a stop, and passing a campaign off as service mail
- forged, repeated and reordered provider events
- unsubscribe and click links: guessing, forging, scanners, open redirects, limits
- codes and personal data in tables, job rows, logs, errors and backups
- secrets and their rotation
- finding out who has an account from replies, timing or suppression
- header and template injection from names and other inputs
- who can release a stop, read a person's messages or start a campaign
- each product's purposes: is each one service or optional, and is its rule lawful?
- consent wording and evidence for each place it is asked
- the copy of old consent and stops: counts match and nobody is opted back in
- deletion, holds, receipts, retention and what the provider keeps
- export: nothing missing, nobody else's data, no secrets, and who can run it

Out of scope: the providers themselves, the hosting platform and the later privacy
design.
