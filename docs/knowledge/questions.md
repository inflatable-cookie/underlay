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

Answered for ordinary accounts: it may, as a policy setting with `Never` as the
default. See [Flow: two-factor](contracts/030-auth-and-session-systems.md#flow-two-factor).

Still open for staff accounts. It helps someone who has lost their authenticator,
but makes the mailbox the only thing that matters.

Recommendation: off for staff. They have recovery codes, and support can reset
them. The [build](contracts/030-auth-and-session-systems.md#build-steps) does not
depend on the answer.

## Q-004 — Should changing an email address need more than a fresh sign-in?

Answer: yes, an action proof from a method already on the account.
[Adding, removing and changing methods](contracts/030-auth-and-session-systems.md#flow-adding-removing-and-changing-methods)
owns the rule and what happens when no method works.

## Q-005 — Should a spam complaint also stop sign-in codes and receipts?

Marking a newsletter as spam says "stop the newsletter", not "lock me out". But some
providers count every later message against us.

Recommendation: a complaint stops all optional messages and leaves service messages
alone. A hard bounce stops both. Each product keeps what it does today until this is
answered. It does not block the
[build](contracts/061-message-delivery-and-consent.md#build-steps).

## Q-006 — How long do we keep consent records and stops after deleting someone?

[Deletion](contracts/061-message-delivery-and-consent.md#deleting-a-person) removes
the name and address and keeps a keyed hash.

Recommendation: keep stops for as long as the app sends mail, because dropping one
could mean mailing someone who said no. Keep consent records for six years, the usual
limit for contract claims in England, once a lawyer agrees. Each product sets its own
period, so this blocks step 3 only.
