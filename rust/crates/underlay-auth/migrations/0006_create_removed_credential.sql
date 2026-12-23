-- Underlay Auth: sign-in methods that were removed or replaced.
--
-- Nothing signs in with these. A row is evidence, kept for a day, or for as long
-- as a legal hold lasts. `docs/knowledge/contracts/030-auth-and-session-systems.md`
-- in the Underlay repository owns the shape. It may run twice, and changes nothing
-- else.
--
-- If you added a column to `auth.credential`, add it here too. It is then copied.
--
-- No foreign keys and no unique rule: the same passkey or Google account can be
-- added to another account at once.

CREATE TABLE IF NOT EXISTS auth.removed_credential (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    credential_id UUID NOT NULL,
    user_id UUID NOT NULL,
    type TEXT NOT NULL,
    secret_encrypted TEXT NOT NULL,
    metadata JSONB NOT NULL,
    verified BOOLEAN NOT NULL,
    display_name TEXT,
    added_at TIMESTAMPTZ NOT NULL,
    last_used_at TIMESTAMPTZ,
    last_counter BIGINT,
    backup_code_hashes JSONB,
    removed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    reason TEXT NOT NULL,
    CONSTRAINT removed_credential_type_check
        CHECK (type IN ('password', 'totp', 'passkey', 'oauth_google')),
    CONSTRAINT removed_credential_totp_check CHECK (
        (last_counter IS NULL) = (backup_code_hashes IS NULL)
        AND (last_counter IS NULL OR type = 'totp')
    ),
    CONSTRAINT removed_credential_reason_check
        CHECK (reason IN ('removed', 'replaced', 'reset', 'closed'))
);

CREATE INDEX IF NOT EXISTS removed_credential_user_id_idx
    ON auth.removed_credential (user_id);
CREATE INDEX IF NOT EXISTS removed_credential_credential_id_idx
    ON auth.removed_credential (credential_id);
CREATE INDEX IF NOT EXISTS removed_credential_removed_at_idx
    ON auth.removed_credential (removed_at);
