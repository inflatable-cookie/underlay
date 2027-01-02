-- Underlay Auth: a session's `is_active` and `status` always agree.
--
-- Copy it after 0004, which renames `auth.sessions` and drops older rules like this one.
-- It may run twice. If 0004 ever runs again, run this again after it.
--
-- First change any code of your own that ends a session by setting only one of the two
-- columns. Once this has run, such a write is refused and the session stays live.
--
-- Sessions that disagree were not live, and are ended in both columns.

DO $$
DECLARE
    ended BIGINT;
BEGIN
    IF to_regclass('auth.session') IS NULL THEN
        RAISE EXCEPTION
            'underlay-auth migration 0008: auth.session does not exist; apply migration 0004 first'
            USING HINT = 'Nothing was changed.';
    END IF;

    -- Hold off writers, so no row disagrees between the repair and the rule.
    LOCK TABLE auth.session IN ACCESS EXCLUSIVE MODE;

    IF EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conrelid = 'auth.session'::regclass AND contype = 'c' AND convalidated
          AND pg_get_constraintdef(oid) = 'CHECK ((is_active = (status = ''active''::text)))'
    ) THEN
        RETURN;
    END IF;

    UPDATE auth.session
    SET is_active = FALSE,
        revoked_at = COALESCE(revoked_at, now()),
        revocation_reason = COALESCE(revocation_reason, 'session_state_mismatch'),
        status = CASE WHEN status = 'active' THEN 'revoked' ELSE status END,
        updated_at = now()
    WHERE is_active <> (status = 'active');
    GET DIAGNOSTICS ended = ROW_COUNT;
    IF ended > 0 THEN
        RAISE NOTICE 'underlay-auth migration 0008: ended % session(s) whose is_active and status disagreed', ended;
    END IF;

    ALTER TABLE auth.session
        DROP CONSTRAINT IF EXISTS session_is_active_matches_status,
        ADD CONSTRAINT session_is_active_matches_status CHECK (is_active = (status = 'active'));
END
$$;
