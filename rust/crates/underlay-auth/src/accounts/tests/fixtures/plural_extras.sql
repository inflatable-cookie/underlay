-- An invented app (Acme) on the plural names, on top of 0001 and 0003. It has
-- dropped the role column, added a display name that may be null, a second
-- address rule, its own second-factor columns, and an older login table.

ALTER TABLE auth.users DROP COLUMN role, ADD COLUMN display_name TEXT;
CREATE UNIQUE INDEX acme_users_email_lower ON auth.users (lower(email));

ALTER TABLE auth.credentials DROP CONSTRAINT credentials_type_check;
ALTER TABLE auth.credentials
    ADD CONSTRAINT credentials_type_check CHECK (type IN ('password', 'totp', 'passkey'));

ALTER TABLE auth.sessions
    ADD COLUMN mfa_verified_at TIMESTAMPTZ,
    ADD COLUMN mfa_method TEXT CHECK (mfa_method IN ('totp', 'backup_code', 'passkey')),
    ADD CONSTRAINT sessions_mfa_complete CHECK ((mfa_verified_at IS NULL) = (mfa_method IS NULL));

CREATE TABLE auth.login_attempts (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID REFERENCES auth.users (id) ON DELETE SET NULL,
    email TEXT,
    ip_address TEXT NOT NULL CHECK (char_length(ip_address) <= 64),
    success BOOLEAN NOT NULL,
    failure_reason TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX acme_login_attempts_ip ON auth.login_attempts (ip_address, created_at DESC);

CREATE TABLE auth.security_alert_events (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    alert_type TEXT NOT NULL,
    ip_address INET NOT NULL,
    window_started_at TIMESTAMPTZ NOT NULL,
    window_ended_at TIMESTAMPTZ NOT NULL,
    failed_attempts BIGINT NOT NULL DEFAULT 0,
    distinct_user_count BIGINT NOT NULL DEFAULT 0,
    lockout_count BIGINT NOT NULL DEFAULT 0,
    details JSONB NOT NULL DEFAULT '{}'::jsonb
);

CREATE TABLE auth.verification_sessions (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
    purpose TEXT NOT NULL CHECK (purpose IN ('login', 'password_change', 'sensitive_action')),
    method TEXT NOT NULL CHECK (method IN ('totp', 'passkey', 'email_totp')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    used_at TIMESTAMPTZ
);
CREATE INDEX idx_verification_sessions_user_purpose
    ON auth.verification_sessions (user_id, purpose, expires_at) WHERE used_at IS NULL;
