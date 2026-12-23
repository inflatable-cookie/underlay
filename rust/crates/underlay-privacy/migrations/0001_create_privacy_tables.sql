-- Underlay Privacy: requests, the steps of a deletion, holds, scheduled runs,
-- export files, files waiting to be removed and the restore mark.
--
-- Applications copy this migration into their own `migrations/` folder and run
-- it with their own. Everything lives in a new `privacy` schema, touches
-- nothing outside it, and may run twice.
--
-- `docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md` in the
-- Underlay repository owns these shapes and says what each table is for. Person
-- and staff IDs have no foreign key, because the account is another part's. A
-- list with no CHECK here is text checked in Rust.
--
-- A JSON null is not a SQL null, so columns whose absence means something also
-- check what sort of JSON they hold.

CREATE SCHEMA IF NOT EXISTS privacy;

CREATE TABLE IF NOT EXISTS privacy.request (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    kind TEXT NOT NULL,
    person_id UUID,
    known_as JSONB,
    asked_by TEXT NOT NULL,
    rule TEXT,
    state TEXT NOT NULL DEFAULT 'received',
    version INTEGER NOT NULL DEFAULT 0,
    register_hash BYTEA,
    received_at TIMESTAMPTZ NOT NULL,
    due_at TIMESTAMPTZ NOT NULL,
    checked_at TIMESTAMPTZ,
    check_method TEXT,
    approved_at TIMESTAMPTZ,
    approved_by UUID,
    notice_ids UUID[],
    start_after TIMESTAMPTZ,
    prepared_at TIMESTAMPTZ,
    erasure_id UUID,
    started_at TIMESTAMPTZ,
    logged_at TIMESTAMPTZ,
    log_parts INTEGER NOT NULL DEFAULT 0,
    closed_at TIMESTAMPTZ,
    close_reason TEXT,
    subject_cleared_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT request_kind_known CHECK (kind IN ('export', 'deletion')),
    CONSTRAINT request_asked_by_known CHECK (asked_by IN ('person', 'staff', 'schedule')),
    CONSTRAINT request_state_known CHECK (
        state IN (
            'received', 'checked', 'approved', 'running', 'held', 'done', 'refused', 'withdrawn'
        )
        AND NOT (kind = 'export' AND state IN ('approved', 'held'))
    ),
    -- An empty list would be a request about nobody that looks like one about somebody.
    CONSTRAINT request_known_as_list CHECK (
        jsonb_typeof(known_as) = 'array' AND known_as <> '[]'
    ),
    CONSTRAINT request_closed_when_finished CHECK (
        (closed_at IS NOT NULL) = (state IN ('done', 'refused', 'withdrawn'))
        AND (closed_at IS NULL) = (close_reason IS NULL)
    ),
    CONSTRAINT request_started_when_running CHECK (
        (started_at IS NOT NULL) = (kind = 'deletion' AND state IN ('running', 'held', 'done'))
        AND (started_at IS NULL) = (erasure_id IS NULL)
        AND (started_at IS NOT NULL OR (logged_at IS NULL AND log_parts = 0))
    ),
    CONSTRAINT request_logged CHECK (
        log_parts >= 0
        AND (logged_at IS NULL OR log_parts > 0)
        AND (logged_at IS NOT NULL OR NOT (kind = 'deletion' AND state = 'done'))
    ),
    CONSTRAINT request_checked CHECK (
        (checked_at IS NULL) = (check_method IS NULL)
        AND (checked_at IS NOT NULL OR state IN ('received', 'refused', 'withdrawn'))
    ),
    CONSTRAINT request_approved CHECK (
        (approved_at IS NULL OR (kind = 'deletion' AND state NOT IN ('received', 'checked')))
        AND (approved_at IS NOT NULL OR (state <> 'approved' AND started_at IS NULL))
        AND (approved_by IS NULL OR approved_at IS NOT NULL)
    ),
    CONSTRAINT request_cooling_off CHECK (
        (
            kind <> 'export'
            OR num_nonnulls(register_hash, notice_ids, start_after, prepared_at) = 0
        )
        AND (start_after IS NOT NULL OR started_at IS NULL)
    ),
    CONSTRAINT request_rule_when_scheduled CHECK ((rule IS NOT NULL) = (asked_by = 'schedule')),
    CONSTRAINT request_subject_cleared CHECK (
        (subject_cleared_at IS NOT NULL) = (person_id IS NULL AND known_as IS NULL)
        AND (subject_cleared_at IS NULL OR closed_at IS NOT NULL)
    )
);

CREATE UNIQUE INDEX IF NOT EXISTS request_open_idx
    ON privacy.request (person_id, kind) WHERE closed_at IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS request_erasure_idx ON privacy.request (erasure_id);
CREATE INDEX IF NOT EXISTS request_person_idx ON privacy.request (person_id);
CREATE INDEX IF NOT EXISTS request_due_idx ON privacy.request (due_at) WHERE closed_at IS NULL;
CREATE INDEX IF NOT EXISTS request_state_idx ON privacy.request (state) WHERE closed_at IS NULL;
CREATE INDEX IF NOT EXISTS request_unlogged_idx
    ON privacy.request (started_at) WHERE started_at IS NOT NULL AND logged_at IS NULL;

-- One class in one deletion, and the proof of what was done.
CREATE TABLE IF NOT EXISTS privacy.step (
    request_id UUID NOT NULL REFERENCES privacy.request (id) ON DELETE CASCADE,
    class TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'waiting',
    action TEXT,
    kept_reason TEXT,
    counts JSONB,
    register_hash BYTEA,
    outside_ids JSONB,
    calling_at TIMESTAMPTZ,
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    cleared_at TIMESTAMPTZ,
    done_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (request_id, class),
    CONSTRAINT step_state_known CHECK (state IN ('waiting', 'held', 'cleared', 'done')),
    CONSTRAINT step_action_known CHECK (action IN ('deleted', 'blanked', 'kept', 'nothing')),
    CONSTRAINT step_kept_with_reason CHECK (
        (kept_reason IS NOT NULL) = (action IS NOT NULL AND action = 'kept')
    ),
    CONSTRAINT step_counts_object CHECK (jsonb_typeof(counts) = 'object'),
    CONSTRAINT step_cleared_with_proof CHECK (
        num_nonnulls(action, counts, register_hash, cleared_at) IN (0, 4)
        AND (cleared_at IS NOT NULL OR state NOT IN ('cleared', 'done'))
    ),
    CONSTRAINT step_done_holds_no_ids CHECK (
        (done_at IS NOT NULL) = (state = 'done')
        AND (done_at IS NULL OR num_nonnulls(outside_ids, calling_at) = 0)
    )
);

CREATE INDEX IF NOT EXISTS step_unfinished_idx ON privacy.step (class) WHERE state <> 'done';

CREATE TABLE IF NOT EXISTS privacy.hold (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    class TEXT NOT NULL,
    tables TEXT[] NOT NULL,
    scope TEXT NOT NULL,
    person_id UUID,
    reason TEXT NOT NULL,
    case_ref TEXT,
    review_on DATE NOT NULL,
    placed_by UUID NOT NULL,
    placed_at TIMESTAMPTZ NOT NULL,
    ended_by UUID,
    ended_at TIMESTAMPTZ,
    end_reason TEXT,
    logged_at TIMESTAMPTZ,
    person_cleared_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT hold_scope_known CHECK (scope IN ('class', 'person')),
    CONSTRAINT hold_ended_by_someone CHECK (
        num_nonnulls(ended_by, ended_at, end_reason) IN (0, 3)
    ),
    CONSTRAINT hold_on_somebody CHECK (
        (person_id IS NOT NULL) = (scope = 'person' AND person_cleared_at IS NULL)
    ),
    CONSTRAINT hold_cleared_leads_to_nobody CHECK (
        (person_cleared_at IS NULL OR (scope = 'person' AND ended_at IS NOT NULL))
        AND (
            case_ref IS NULL
            OR (person_cleared_at IS NULL AND NOT (scope = 'class' AND ended_at IS NOT NULL))
        )
    )
);

CREATE INDEX IF NOT EXISTS hold_live_idx ON privacy.hold (class) WHERE ended_at IS NULL;
CREATE INDEX IF NOT EXISTS hold_person_idx
    ON privacy.hold (person_id) WHERE person_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS hold_unlogged_idx
    ON privacy.hold (placed_at) WHERE logged_at IS NULL;

CREATE TABLE IF NOT EXISTS privacy.schedule_run (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    class TEXT NOT NULL,
    rule TEXT NOT NULL,
    cutoff TIMESTAMPTZ NOT NULL,
    dry_run BOOLEAN NOT NULL,
    started_at TIMESTAMPTZ NOT NULL,
    finished_at TIMESTAMPTZ,
    result TEXT,
    total BIGINT NOT NULL DEFAULT 0,
    found BIGINT NOT NULL DEFAULT 0,
    deleted BIGINT NOT NULL DEFAULT 0,
    held BIGINT NOT NULL DEFAULT 0,
    blocked BIGINT NOT NULL DEFAULT 0,
    undated BIGINT NOT NULL DEFAULT 0,
    confirmed_by UUID,
    confirmed_at TIMESTAMPTZ,
    uses_run UUID REFERENCES privacy.schedule_run (id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT schedule_run_result_known CHECK (result IN ('done', 'too_many', 'failed')),
    CONSTRAINT schedule_run_counts_not_negative CHECK (
        least(total, found, deleted, held, blocked, undated) >= 0
    ),
    -- `IS TRUE`, because an unfinished run has no result and must not pass as unknown.
    CONSTRAINT schedule_run_confirmed_when_readable CHECK (
        (confirmed_by IS NULL) = (confirmed_at IS NULL)
        AND (
            confirmed_at IS NULL
            OR (result = CASE WHEN dry_run THEN 'done' ELSE 'too_many' END) IS TRUE
        )
    ),
    CONSTRAINT schedule_run_finished_with_result CHECK (
        (finished_at IS NULL) = (result IS NULL)
        AND (uses_run IS NULL OR NOT dry_run)
    )
);

CREATE UNIQUE INDEX IF NOT EXISTS schedule_run_used_once_idx
    ON privacy.schedule_run (uses_run);
CREATE UNIQUE INDEX IF NOT EXISTS schedule_run_one_at_a_time_idx
    ON privacy.schedule_run (class) WHERE finished_at IS NULL AND NOT dry_run;
CREATE INDEX IF NOT EXISTS schedule_run_class_idx
    ON privacy.schedule_run (class, started_at);

CREATE TABLE IF NOT EXISTS privacy.export_file (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    request_id UUID NOT NULL REFERENCES privacy.request (id) ON DELETE CASCADE,
    storage_key TEXT NOT NULL UNIQUE,
    reader_id UUID,
    sha256 BYTEA,
    bytes BIGINT,
    ready_at TIMESTAMPTZ,
    expires_at TIMESTAMPTZ,
    deleted_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT export_file_built_whole CHECK (
        num_nonnulls(sha256, bytes, ready_at, expires_at) IN (0, 4)
    )
);

CREATE UNIQUE INDEX IF NOT EXISTS export_file_live_idx
    ON privacy.export_file (request_id) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS export_file_expires_idx
    ON privacy.export_file (expires_at) WHERE deleted_at IS NULL;

CREATE TABLE IF NOT EXISTS privacy.file_removal (
    store TEXT NOT NULL,
    storage_key TEXT NOT NULL,
    request_id UUID REFERENCES privacy.request (id) ON DELETE RESTRICT,
    removing_at TIMESTAMPTZ,
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (store, storage_key)
);

CREATE INDEX IF NOT EXISTS file_removal_request_idx ON privacy.file_removal (request_id);

CREATE TABLE IF NOT EXISTS privacy.restore_mark (
    only_row BOOLEAN PRIMARY KEY DEFAULT TRUE,
    number INTEGER NOT NULL DEFAULT 0,
    ready_at TIMESTAMPTZ,
    seen_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT restore_mark_only_row CHECK (only_row),
    CONSTRAINT restore_mark_number_not_negative CHECK (number >= 0)
);

-- At 0, never from settings, so a backup older than this table still counts as
-- restored.
INSERT INTO privacy.restore_mark (number) VALUES (0) ON CONFLICT DO NOTHING;
