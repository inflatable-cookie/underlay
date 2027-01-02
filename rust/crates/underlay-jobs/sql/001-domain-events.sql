-- Underlay: Domain events/outbox table (template)
--
-- Applications should copy/adapt this into their own migrations.
-- This is intentionally small and generic.

CREATE SCHEMA IF NOT EXISTS platform;

CREATE TABLE IF NOT EXISTS platform.domain_events (
  id uuid PRIMARY KEY,
  event_type text NOT NULL,
  payload jsonb NOT NULL,
  occurred_at timestamptz NOT NULL,
  processed_at timestamptz NULL,
  -- Failed handler attempts so far.
  attempts int NOT NULL DEFAULT 0,
  -- Earliest retry after a failure. NULL means now.
  next_attempt_at timestamptz NULL,
  last_error text NULL,
  -- Set when attempts run out. The event is not retried until staff clear it.
  failed_at timestamptz NULL
);

CREATE INDEX IF NOT EXISTS domain_events_unprocessed_idx
  ON platform.domain_events (occurred_at)
  WHERE processed_at IS NULL;

-- Events the processor may still claim, in claim order.
CREATE INDEX IF NOT EXISTS domain_events_runnable_idx
  ON platform.domain_events (occurred_at, id)
  WHERE processed_at IS NULL AND failed_at IS NULL;

-- Events that need staff.
CREATE INDEX IF NOT EXISTS domain_events_failed_idx
  ON platform.domain_events (failed_at DESC)
  WHERE failed_at IS NOT NULL;
