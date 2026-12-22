-- Underlay Jobs: durable resolution records for timed shutdown outcomes
--
-- These tables let a bounded shutdown record a completed job outcome or a
-- completed outbox event without touching the locked queue/outbox row. Recovery
-- applies the resolution before resetting a stalled job or claiming another
-- event, so completed work is not redelivered by stalled-job recovery.

CREATE TABLE platform.job_outcome_resolution (
    job_id UUID PRIMARY KEY,
    attempts INT NOT NULL,
    outcome TEXT NOT NULL CHECK (outcome IN ('succeeded', 'failed')),
    error TEXT,
    is_permanent BOOLEAN NOT NULL DEFAULT FALSE,
    max_attempts INT NOT NULL DEFAULT 1,
    retry_delay_ms BIGINT NOT NULL DEFAULT 0,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE platform.domain_event_completion (
    event_id UUID PRIMARY KEY,
    completed_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

COMMENT ON TABLE platform.job_outcome_resolution IS 'Completed job outcomes awaiting application to the job row during recovery';
COMMENT ON TABLE platform.domain_event_completion IS 'Completed outbox events awaiting processed_at reconciliation';
