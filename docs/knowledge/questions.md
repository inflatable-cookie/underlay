# Questions

Questions that block or shape work. Reference them by ID from the plan and from
briefs. An answered question keeps only its pointer to where the answer lives.

## Q-001 — Where does each consumer stand on the Nightfire repoint?

[Nightfire compatibility posture](../guides/076-nightfire.md#compatibility-posture)
documents the direct dependency paths and retained Underlay exports used by
the active consumers.

## Q-002 — Which consumers still need verified media adoption?

Answer: [Consumer Proof](contracts/immutable-verified-blob-promotion.md#consumer-proof)
owns the requirements. The five-root evidence is in Queue outcome
`ec38cfbb-76b1-4eff-a5f8-55380473d9af` and
[the proof matrix](https://github.com/inflatable-cookie/underlay/pull/49).

## Q-003 — Should an emailed code stand in for an authenticator, for staff?

Answer: not once a staff account has a stronger factor. A product may accept an emailed
code for one group of people and refuse it for another.
[Emailed code as a second factor](contracts/030-auth-and-session-systems.md#emailed-code-as-a-second-factor)
owns the rule.

## Q-004 — Should changing an email address need more than a fresh sign-in?

Answer: yes, an action proof from a method already on the account.
[Adding, removing and changing methods](contracts/030-auth-and-session-systems.md#flow-adding-removing-and-changing-methods)
owns the rule and what happens when no method works.

## Q-005 — Should a spam complaint also stop sign-in codes and receipts?

Answer: no, it stops optional messages only. A hard bounce stops both.
[Bounce and complaint](contracts/061-message-delivery-and-consent.md#bounce-and-complaint)
owns the rule.

## Q-006 — How long do we keep consent records and stops after deleting someone?

Answer: consent records are deleted with the person, unless a product's lawyer says
it needs them for a set period. Stops stay for as long as the product sends mail.
[Deleting a person](contracts/061-message-delivery-and-consent.md#deleting-a-person)
owns the rule.

## Q-007 — How long do we keep payment records?

Payments, refunds and disputes stay after someone is deleted, with the link to them
removed. Each product must set how long. Recommendation: seven years from the last
payment, refund or dispute, which covers the usual UK six years after the financial
year ends, and clear the link to the person as soon as they are deleted. Ask the
accountant to confirm before step 5 of
[contract 062](contracts/062-payment-event-intake.md#build-steps). Nothing before that
waits on the answer.

## Q-008 — Does each product get its own Stripe account?

Recommendation: yes, one live and one test account per product. A shared account sends
every product the others' events, makes a missing match look normal, and lets one
product's key read another's customers. Sharing works through a setting in
[contract 062](contracts/062-payment-event-intake.md#settings), but alerts less. Decide
before live keys are made.

## Q-009 — How long can someone change their mind about deletion?

Recommendation: 7 days by default, and any product can set 0 to 14. It protects someone
whose session was stolen, and fits easily inside the month the law allows. Deletion
cannot be undone after it. See
[Approve](contracts/063-privacy-requests-retention-and-audit.md#approve).

## Q-010 — How long do we keep backups, and where does the deletion log live?

Recommendation: backups for 35 days, and the log in a separate private bucket under a
different login from the database. One mistake or stolen key must not lose both. The log
is kept 7 days longer than the oldest backup. Decide before step 4 of
[contract 063](contracts/063-privacy-requests-retention-and-audit.md#build-steps).

## Q-011 — How long do we keep proof of privacy requests?

Recommendation: six years after a request closes, the usual UK time limit for a legal
claim. The proof names no person. Ask the lawyer to confirm before step 6 of
[contract 063](contracts/063-privacy-requests-retention-and-audit.md#build-steps).

## Q-012 — Should we ask Stripe for its redaction tool?

Recommendation: yes, for each Stripe account, now, because it is a preview that Stripe has
to turn on. We would use it only when a payment record's keeping time ends. Until then,
deleting someone removes their Stripe customer and saved cards, but Stripe keeps their past
payments. See [Stripe](contracts/063-privacy-requests-retention-and-audit.md#stripe).
