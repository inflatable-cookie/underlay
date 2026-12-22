-- Underlay Jobs: durable resolution records for timed shutdown outcomes
--
-- These tables let a bounded shutdown record a completed job outcome or a
-- completed outbox event without touching the locked queue/outbox row. Recovery
-- applies the resolution before resetting a stalled job or claiming another
-- event, so completed work is not redelivered by stalled-job recovery.
--
-- Required when adopting timed graceful shutdown outcome resolution. Untimed
-- job/outbox paths guard these tables so existing callers can upgrade first.

CREATE TABLE platform.job_outcome_resolution (
    job_id UUID PRIMARY KEY,
    attempts INT NOT NULL,
    claimed_by TEXT,
    claimed_at TIMESTAMPTZ,
    outcome TEXT NOT NULL CHECK (outcome IN ('succeeded', 'failed')),
    error TEXT,
    is_permanent BOOLEAN NOT NULL DEFAULT FALSE,
    max_attempts INT NOT NULL DEFAULT 1,
    retry_delay_ms BIGINT NOT NULL DEFAULT 0,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE platform.job_claim_recovery (
    job_id UUID PRIMARY KEY,
    ordinary_used BOOLEAN NOT NULL DEFAULT FALSE,
    shutdown_window_used BOOLEAN NOT NULL DEFAULT FALSE,
    shutdown_used BOOLEAN NOT NULL DEFAULT FALSE,
    fence_timeout_ms BIGINT NOT NULL DEFAULT 0,
    claim_fence_until TIMESTAMPTZ,
    recovered_attempts INT,
    recovered_claimed_by TEXT,
    recovered_claimed_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE platform.job_shutdown_marker (
    job_id UUID PRIMARY KEY,
    attempts INT NOT NULL,
    claimed_by TEXT,
    claimed_at TIMESTAMPTZ,
    marked_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE platform.domain_event_completion (
    event_id UUID PRIMARY KEY,
    completed_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

COMMENT ON TABLE platform.job_outcome_resolution IS 'Completed job outcomes awaiting application to the job row during recovery';
COMMENT ON TABLE platform.job_claim_recovery IS 'Per-job separate one-shot ordinary-crash and shutdown grace flags plus recovered-claim claim fence';
COMMENT ON TABLE platform.job_shutdown_marker IS 'Durable shutdown request marker for the active timed job claim';
COMMENT ON TABLE platform.domain_event_completion IS 'Completed outbox events awaiting processed_at reconciliation';
