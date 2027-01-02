-- Underlay Delivery: what a message was sent for, so a campaign or automation can find its
-- messages, and an index for listing provider events newest first.
--
-- Copy it after 0005. It may run twice, and changes nothing else.
-- `docs/knowledge/contracts/061-message-delivery-and-consent.md` in the Underlay
-- repository says what a source is.

-- The product's own ID. It names no person, so deleting a person leaves it.
ALTER TABLE delivery.message ADD COLUMN IF NOT EXISTS source_id TEXT;

CREATE INDEX IF NOT EXISTS message_source_idx
    ON delivery.message (source_id) WHERE source_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS provider_event_received_idx
    ON delivery.provider_event (received_at DESC, id DESC);
