# Product Guardrails

Status: active
Owner: repo maintainers

## Rules

- Keep shared code generic and project-agnostic.
- Do not drag app-local composition back into Underlay just because several
  consumers currently share a pattern.
- Keep Underlay-owned runtime/client/pattern boundaries separate from
  Poodle-owned visible UI surfaces.
- Do not use the Rust platform-contract transition as a pretext to move
  app-local behavior into Underlay without a stable reusable boundary.
- For the reference-grade reset, breaking changes are allowed only when they
  remove ambiguous shared surface and update affected consumers in the same
  lane.

## Who owns what

Operator ruling (Tom, 2026-12-22): Underlay owns a mechanism that would be the
same in an app with no learning in it. Products keep what makes them different.

| Underlay owns | Products keep |
| --- | --- |
| Sign-in | Prices |
| Message delivery | Access rules |
| Consent records | Legal periods |
| Event delivery | Audiences |
| Privacy requests | Wording |
| Retention | |
| Payment event intake | |
| API clients | |

- The test is the mechanism, not today's code. Code in one product can still be
  Underlay's to own.
- Each mechanism moves under its own contract, which sets the seam and the steps.
  Sign-in is first: [Account Flows](../contracts/030-auth-and-session-systems.md#account-flows).
  Message delivery and consent records are next:
  [Message Delivery and Consent](../contracts/061-message-delivery-and-consent.md).
  Then payment events:
  [Payment Event Intake](../contracts/062-payment-event-intake.md).
  Then privacy requests and retention:
  [Privacy Requests, Retention and Audit](../contracts/063-privacy-requests-retention-and-audit.md).
- Until a mechanism has moved, its product keeps running it.

## Scan warnings

Keep advisory scan warnings visible; do not turn threshold compliance into
unrelated product or consumer refactors.
