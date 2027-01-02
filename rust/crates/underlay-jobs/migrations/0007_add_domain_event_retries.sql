-- Domain event retry and failure state
--
-- Additive. Apply it before deploying a build that processes the outbox.
-- Like 0003, it needs the app-owned `platform.domain_events` table. It does
-- nothing to a table created from the current `sql/001-domain-events.sql`.

ALTER TABLE platform.domain_events
    ADD COLUMN IF NOT EXISTS attempts INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS next_attempt_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS last_error TEXT,
    ADD COLUMN IF NOT EXISTS failed_at TIMESTAMPTZ;

-- Events the processor may still claim, in claim order.
CREATE INDEX IF NOT EXISTS domain_events_runnable_idx
    ON platform.domain_events (occurred_at, id)
    WHERE processed_at IS NULL AND failed_at IS NULL;

-- Events that need staff.
CREATE INDEX IF NOT EXISTS domain_events_failed_idx
    ON platform.domain_events (failed_at DESC)
    WHERE failed_at IS NOT NULL;

COMMENT ON COLUMN platform.domain_events.attempts IS 'Failed handler attempts so far';
COMMENT ON COLUMN platform.domain_events.next_attempt_at IS 'Earliest retry after a failure. NULL means now.';
COMMENT ON COLUMN platform.domain_events.last_error IS 'Error from the latest failed attempt. Cleared on success.';
COMMENT ON COLUMN platform.domain_events.failed_at IS 'When the event ran out of attempts. It is not retried until staff clear this.';
