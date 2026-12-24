-- Underlay Payments: whether the invoice we last read was marked uncollectible.
--
-- Copy it into the application's migration folder after 0001. It may run twice,
-- and changes nothing else.
--
-- `docs/knowledge/contracts/062-payment-event-intake.md` in the Underlay
-- repository says what it is for.

ALTER TABLE payment.payment
    ADD COLUMN IF NOT EXISTS uncollectible BOOLEAN NOT NULL DEFAULT FALSE;
