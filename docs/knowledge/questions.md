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

## Q-003 — Should an emailed code stand in for an authenticator?

It is a policy setting, off by default. Email fallback helps someone who has lost
their authenticator, but makes the mailbox the only thing that matters.

Recommendation: off for accounts with an authenticator. They have recovery codes,
and support can reset them. This does not block the
[build](contracts/030-auth-and-session-systems.md#build-steps).

## Q-004 — Should changing an email address need more than a fresh sign-in?

Recommendation: also ask for an action proof from any method already on the
account. The cost is one extra step, and support for people who have lost their
old mailbox and have no other method. It affects step 8 only.
