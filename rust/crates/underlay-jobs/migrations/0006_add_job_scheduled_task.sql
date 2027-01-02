-- Underlay Jobs: link jobs to the scheduled task that created them
--
-- Additive. Apply it before deploying a build that writes these columns.
--
-- `platform.job.scheduled_task_id` lets a finished job stamp
-- `last_completed_at` on its own schedule. Ad-hoc jobs, and jobs created before
-- this migration, keep NULL and stamp nothing.
--
-- `platform.scheduled_task.retired_at` separates a task Underlay switched off
-- because the code no longer registers it from one staff switched off.
-- Registration switches the first kind back on and leaves the second alone.

ALTER TABLE platform.job
    ADD COLUMN scheduled_task_id UUID
        REFERENCES platform.scheduled_task(id) ON DELETE SET NULL;

CREATE INDEX idx_platform_job_scheduled_task
    ON platform.job (scheduled_task_id, created_at DESC)
    WHERE scheduled_task_id IS NOT NULL;

ALTER TABLE platform.scheduled_task
    ADD COLUMN retired_at TIMESTAMPTZ;

COMMENT ON COLUMN platform.job.scheduled_task_id IS 'Scheduled task that created this job. NULL for ad-hoc jobs.';
COMMENT ON COLUMN platform.scheduled_task.retired_at IS 'When registration disabled the task because the code no longer defines it. NULL if staff disabled it.';
