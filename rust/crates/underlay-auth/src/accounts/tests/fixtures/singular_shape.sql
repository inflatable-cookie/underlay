-- An invented app (Acme) that already uses the singular names, keeps its own
-- role list and display name, and restores its schema from a dump.

CREATE SCHEMA auth;

CREATE TABLE auth.users (
    id uuid NOT NULL,
    email text NOT NULL,
    display_name text NOT NULL,
    role text DEFAULT 'member'::text NOT NULL,
    status text DEFAULT 'active'::text NOT NULL,
    failed_login_count integer DEFAULT 0 NOT NULL,
    lockout_until timestamp with time zone,
    suspension_reason text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    email_verified_at timestamp with time zone,
    provider_verified_email text,
    CONSTRAINT users_display_name_check CHECK ((char_length(display_name) <= 128)),
    CONSTRAINT users_email_check CHECK ((char_length(email) <= 255)),
    CONSTRAINT users_role_check CHECK (((role = ANY (ARRAY['member'::text, 'editor'::text, 'admin'::text])) AND (char_length(role) <= 32))),
    CONSTRAINT users_status_check CHECK (((status = ANY (ARRAY['active'::text, 'suspended'::text, 'deleted'::text])) AND (char_length(status) <= 32)))
);
ALTER TABLE ONLY auth.users ADD CONSTRAINT users_pkey PRIMARY KEY (id);
CREATE INDEX idx_auth_users_email ON auth.users USING btree (email);
CREATE UNIQUE INDEX acme_email_folded ON auth.users USING btree (lower((email COLLATE "C")));

CREATE TABLE auth.credential (
    id uuid NOT NULL,
    user_id uuid NOT NULL,
    type text NOT NULL,
    secret_encrypted text NOT NULL,
    metadata jsonb NOT NULL,
    verified boolean DEFAULT true NOT NULL,
    display_name text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    last_used_at timestamp with time zone,
    CONSTRAINT credentials_type_check CHECK (((type = ANY (ARRAY['password'::text, 'totp'::text, 'passkey'::text, 'oauth_google'::text])) AND (char_length(type) <= 32)))
);
ALTER TABLE ONLY auth.credential ADD CONSTRAINT credentials_pkey PRIMARY KEY (id);
ALTER TABLE ONLY auth.credential
    ADD CONSTRAINT credentials_user_id_fkey FOREIGN KEY (user_id) REFERENCES auth.users(id) ON DELETE CASCADE;
CREATE INDEX idx_auth_credentials_type ON auth.credential USING btree (type);
CREATE INDEX idx_auth_credentials_user_id ON auth.credential USING btree (user_id);
CREATE UNIQUE INDEX idx_auth_oauth_google_unique ON auth.credential USING btree (user_id) WHERE (type = 'oauth_google'::text);
CREATE UNIQUE INDEX idx_auth_passkey_credential_id_unique ON auth.credential USING btree (((metadata ->> 'credential_id'::text))) WHERE (type = 'passkey'::text);
CREATE UNIQUE INDEX idx_auth_password_unique ON auth.credential USING btree (user_id) WHERE (type = 'password'::text);
CREATE UNIQUE INDEX idx_auth_totp_unique ON auth.credential USING btree (user_id) WHERE (type = 'totp'::text);

CREATE TABLE auth.totp_credential (
    credential_id uuid NOT NULL PRIMARY KEY REFERENCES auth.credential(id) ON DELETE CASCADE,
    last_counter bigint DEFAULT 0 NOT NULL,
    backup_code_hashes jsonb NOT NULL
);

CREATE TABLE auth.session (
    id uuid NOT NULL PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES auth.users(id) ON DELETE CASCADE,
    roles jsonb NOT NULL,
    is_active boolean NOT NULL,
    access_token_fingerprint text NOT NULL,
    refresh_token_fingerprint text NOT NULL,
    refresh_token_id uuid NOT NULL,
    refresh_token_version integer NOT NULL,
    access_token_expires_at timestamp with time zone NOT NULL,
    refresh_token_expires_at timestamp with time zone NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    last_used_at timestamp with time zone DEFAULT now() NOT NULL,
    ip_address text,
    user_agent text,
    status text DEFAULT 'active'::text NOT NULL,
    revocation_reason text,
    revoked_at timestamp with time zone,
    CONSTRAINT sessions_ip_address_check CHECK (((ip_address IS NULL) OR (char_length(ip_address) <= 45))),
    CONSTRAINT sessions_status_check CHECK (((status = ANY (ARRAY['active'::text, 'revoked'::text, 'expired'::text])) AND (char_length(status) <= 32)))
);
CREATE INDEX idx_auth_sessions_active ON auth.session USING btree (user_id, is_active);
CREATE INDEX idx_auth_sessions_refresh_id ON auth.session USING btree (refresh_token_id);
CREATE INDEX idx_auth_sessions_user_id ON auth.session USING btree (user_id);
CREATE INDEX session_refresh_expiry_idx ON auth.session USING btree (refresh_token_expires_at);

CREATE TABLE auth.state (
    id uuid NOT NULL PRIMARY KEY,
    user_id uuid REFERENCES auth.users(id) ON DELETE CASCADE,
    state_type text NOT NULL,
    state jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    CONSTRAINT auth_state_state_type_check CHECK ((char_length(state_type) <= 64))
);
CREATE INDEX idx_auth_auth_state_expires ON auth.state USING btree (expires_at);

CREATE TABLE auth.verification_session (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES auth.users(id) ON DELETE CASCADE,
    purpose text NOT NULL,
    method text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    used_at timestamp with time zone,
    verified_email text,
    CONSTRAINT verification_purpose_length_check CHECK ((char_length(purpose) <= 64)),
    CONSTRAINT verification_sessions_email_check CHECK ((((purpose = 'old_claim'::text) AND (method = 'email_totp'::text) AND (verified_email IS NOT NULL)) OR ((purpose <> 'old_claim'::text) AND (verified_email IS NULL)))),
    CONSTRAINT verification_sessions_method_check CHECK ((method = ANY (ARRAY['totp'::text, 'passkey'::text, 'email_totp'::text]))),
    CONSTRAINT verification_sessions_purpose_check CHECK ((purpose = ANY (ARRAY['login'::text, 'password_change'::text, 'password_reset'::text, 'old_claim'::text])))
);

CREATE TABLE auth.login_attempt (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES auth.users(id) ON DELETE CASCADE,
    ip_address inet,
    attempted_at timestamp with time zone DEFAULT now() NOT NULL,
    success boolean DEFAULT false NOT NULL,
    failure_reason text
);
CREATE INDEX idx_auth_login_attempts_user_id ON auth.login_attempt USING btree (user_id, attempted_at DESC);

CREATE TABLE auth.security_alert_event (
    id uuid DEFAULT gen_random_uuid() NOT NULL PRIMARY KEY,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    alert_type text NOT NULL,
    ip_address inet NOT NULL,
    window_started_at timestamp with time zone NOT NULL,
    window_ended_at timestamp with time zone NOT NULL,
    failed_attempts bigint DEFAULT 0 NOT NULL,
    distinct_user_count bigint DEFAULT 0 NOT NULL,
    lockout_count bigint DEFAULT 0 NOT NULL,
    details jsonb DEFAULT '{}'::jsonb NOT NULL
);

CREATE TABLE auth.rate_limit_counters (
    key text NOT NULL PRIMARY KEY,
    window_started_at timestamp with time zone DEFAULT now() NOT NULL,
    count bigint DEFAULT 0 NOT NULL
);
