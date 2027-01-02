-- Underlay Payments: indexes for the staff lists, newest first.
--
-- Copy it into the application's migration folder after 0001. It may run twice,
-- and changes nothing else.

CREATE INDEX IF NOT EXISTS payment_created_idx
    ON payment.payment (created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS provider_event_received_idx
    ON payment.provider_event (account_id, received_at DESC, id DESC);
