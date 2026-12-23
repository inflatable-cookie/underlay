-- Underlay: account stored shapes (sign-in build step 1).
--
-- Moves the auth tables to the shapes in docs/knowledge/contracts/
-- 030-auth-and-session-systems.md#stored-shapes. It starts from an empty
-- database, from the plural names in 0001, or from the singular names, and is
-- safe to run again.
--
-- Rows that would stop it are counted first, before anything changes. A view or
-- trigger on a VARCHAR column, or a foreign key to the old address rule, stops it
-- later, so run it in one transaction. Apart
-- from the rename it only adds or loosens, so a build that already uses the
-- singular names keeps working. Three things such a build changes first, if it has
-- them: ON CONFLICT naming the old address rule, a login attempt's IP written as
-- text, and a login attempt's time read from created_at.
--
-- Counts are raised as notices and warnings. They never contain an address.

CREATE SCHEMA IF NOT EXISTS auth;

-- =========================================
-- 1. Checks. Nothing has changed yet.
-- =========================================

DO $$
DECLARE
    names TEXT[];
    found_table REGCLASS;
    credentials REGCLASS;
    listed RECORD;
    bad BIGINT;
BEGIN
    FOREACH names SLICE 1 IN ARRAY ARRAY[
        ['credentials', 'credential'],
        ['sessions', 'session'],
        ['auth_state', 'state'],
        ['verification_sessions', 'verification_session'],
        ['login_attempts', 'login_attempt'],
        ['security_alert_events', 'security_alert_event']
    ] LOOP
        IF to_regclass('auth.' || names[1]) IS NOT NULL
            AND to_regclass('auth.' || names[2]) IS NOT NULL
        THEN
            RAISE EXCEPTION
                'underlay-auth migration 0004: auth.% and auth.% both exist; move any rows to auth.% and drop auth.% before applying this migration',
                names[1], names[2], names[2], names[1];
        END IF;
    END LOOP;

    -- Hold off writers, so what is checked here is still true below.
    FOREACH found_table IN ARRAY array_remove(ARRAY[
        to_regclass('auth.users'),
        to_regclass('auth.auth_state'), to_regclass('auth.state'),
        to_regclass('auth.verification_sessions'), to_regclass('auth.verification_session'),
        to_regclass('auth.credentials'), to_regclass('auth.credential'),
        to_regclass('auth.totp_credential'),
        to_regclass('auth.sessions'), to_regclass('auth.session'),
        to_regclass('auth.login_attempts'), to_regclass('auth.login_attempt'),
        to_regclass('auth.security_alert_events'), to_regclass('auth.security_alert_event')
    ], NULL) LOOP
        EXECUTE format('LOCK TABLE %s IN ACCESS EXCLUSIVE MODE', found_table);
    END LOOP;

    IF to_regclass('auth.users') IS NOT NULL THEN
        IF NOT EXISTS (
            SELECT 1 FROM pg_attribute
            WHERE attrelid = 'auth.users'::regclass AND attname = 'email' AND NOT attisdropped
              AND atttypid IN ('text'::regtype, 'character varying'::regtype)
        ) THEN
            RAISE EXCEPTION
                'underlay-auth migration 0004: auth.users.email must be TEXT; change its type before applying this migration'
                USING HINT = 'Nothing was changed.';
        END IF;

        SELECT count(*) INTO bad FROM (
            SELECT 1 FROM auth.users
            WHERE email IS NOT NULL
            GROUP BY lower(email COLLATE "C") HAVING count(*) > 1
        ) AS clashes;
        IF bad > 0 THEN
            RAISE EXCEPTION
                'underlay-auth migration 0004: % address(es) in auth.users.email belong to more than one account once A-Z is folded; resolve them before applying this migration',
                bad
                USING HINT = 'Nothing was changed. Group auth.users by lower(email COLLATE "C") to find them.';
        END IF;
    END IF;

    -- A column with no list gets one below, so its rows must fit.
    FOR listed IN
        SELECT found.tbl, lists.col, lists.allowed
        FROM (VALUES
            ('auth.users', 'auth.users', 'status', ARRAY['active', 'suspended', 'deleted']),
            ('auth.credential', 'auth.credentials', 'type',
             ARRAY['password', 'totp', 'passkey', 'oauth_google']),
            ('auth.session', 'auth.sessions', 'status', ARRAY['active', 'revoked', 'expired'])
        ) AS lists (name, old_name, col, allowed)
        CROSS JOIN LATERAL (
            SELECT COALESCE(to_regclass(lists.name), to_regclass(lists.old_name)) AS tbl
        ) AS found
        JOIN pg_attribute AS a ON a.attrelid = found.tbl AND a.attname = lists.col
        WHERE NOT EXISTS (
            SELECT 1 FROM pg_constraint AS c
            WHERE c.conrelid = found.tbl AND c.contype = 'c' AND c.conkey = ARRAY[a.attnum]
              AND strpos(pg_get_constraintdef(c.oid), '''') > 0)
    LOOP
        EXECUTE format('SELECT count(*) FROM %s WHERE %I <> ALL ($1)', listed.tbl, listed.col)
            INTO bad USING listed.allowed;
        IF bad > 0 THEN
            RAISE EXCEPTION
                'underlay-auth migration 0004: % row(s) in % have a % that Underlay does not know, and no CHECK lists it; add a CHECK with your own values, or resolve them, before applying this migration',
                bad, listed.tbl, listed.col
                USING HINT = 'Nothing was changed.';
        END IF;
    END LOOP;

    credentials := COALESCE(to_regclass('auth.credential'), to_regclass('auth.credentials'));
    IF credentials IS NOT NULL THEN
        EXECUTE format(
            $q$SELECT count(*) FROM %s
               WHERE type = 'passkey' AND COALESCE(metadata ->> 'credential_id', '') = ''$q$,
            credentials) INTO bad;
        IF bad > 0 THEN
            RAISE EXCEPTION
                'underlay-auth migration 0004: % passkey row(s) in % have no metadata credential_id; resolve them before applying this migration',
                bad, credentials
                USING HINT = 'Nothing was changed. Migration 0003 renames the older credentialId key and comes first.';
        END IF;

        EXECUTE format(
            $q$SELECT count(*) FROM %s
               WHERE type = 'oauth_google' AND COALESCE(metadata ->> 'google_user_id', '') = ''$q$,
            credentials) INTO bad;
        IF bad > 0 THEN
            RAISE EXCEPTION
                'underlay-auth migration 0004: % Google link(s) in % have no metadata google_user_id; resolve them before applying this migration',
                bad, credentials
                USING HINT = 'Nothing was changed. Migration 0003 renames the older googleUserId key and comes first.';
        END IF;

        EXECUTE format(
            $q$SELECT count(*) FROM (
                   SELECT 1 FROM %s WHERE type = 'oauth_google'
                   GROUP BY metadata ->> 'google_user_id' HAVING count(*) > 1
               ) AS shared$q$,
            credentials) INTO bad;
        IF bad > 0 THEN
            RAISE EXCEPTION
                'underlay-auth migration 0004: % Google account(s) in % are linked to more than one account; resolve them before applying this migration',
                bad, credentials
                USING HINT = 'Nothing was changed. Group the oauth_google rows by metadata google_user_id to find them.';
        END IF;

        EXECUTE format(
            $q$SELECT count(*) FROM (
                   SELECT 1 FROM %s WHERE type = 'passkey'
                   GROUP BY metadata ->> 'credential_id' HAVING count(*) > 1
               ) AS shared$q$,
            credentials) INTO bad;
        IF bad > 0 THEN
            RAISE EXCEPTION
                'underlay-auth migration 0004: % passkey ID(s) in % are stored more than once; resolve them before applying this migration',
                bad, credentials
                USING HINT = 'Nothing was changed. Group the passkey rows by metadata credential_id to find them.';
        END IF;

        -- An unfinished authenticator is deleted below, so it does not count.
        EXECUTE format(
            $q$SELECT count(*) FROM (
                   SELECT 1 FROM %s
                   WHERE type IN ('password', 'oauth_google') OR (type = 'totp' AND verified)
                   GROUP BY user_id, type HAVING count(*) > 1
               ) AS doubled$q$,
            credentials) INTO bad;
        IF bad > 0 THEN
            RAISE EXCEPTION
                'underlay-auth migration 0004: % account(s) in % have two passwords, authenticators or Google links; resolve them before applying this migration',
                bad, credentials
                USING HINT = 'Nothing was changed. Group the rows by user_id and type to find them.';
        END IF;
    END IF;
END
$$;

-- =========================================
-- 2. Singular names
-- =========================================

ALTER TABLE IF EXISTS auth.credentials RENAME TO credential;
ALTER TABLE IF EXISTS auth.sessions RENAME TO session;
ALTER TABLE IF EXISTS auth.auth_state RENAME TO state;
ALTER TABLE IF EXISTS auth.verification_sessions RENAME TO verification_session;
ALTER TABLE IF EXISTS auth.login_attempts RENAME TO login_attempt;
ALTER TABLE IF EXISTS auth.security_alert_events RENAME TO security_alert_event;

-- =========================================
-- 3. Tables that are missing
-- =========================================

CREATE TABLE IF NOT EXISTS auth.users (
    id UUID PRIMARY KEY,
    email TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'suspended', 'deleted')),
    suspension_reason TEXT,
    email_verified_at TIMESTAMPTZ,
    provider_verified_email TEXT,
    failed_login_count INTEGER NOT NULL DEFAULT 0,
    lockout_until TIMESTAMPTZ,
    factor_setup_until TIMESTAMPTZ,
    security_version INTEGER NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS auth.credential (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
    type TEXT NOT NULL CHECK (type IN ('password', 'totp', 'passkey', 'oauth_google')),
    secret_encrypted TEXT NOT NULL,
    metadata JSONB NOT NULL,
    verified BOOLEAN NOT NULL DEFAULT TRUE,
    display_name TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_used_at TIMESTAMPTZ
);

CREATE TABLE IF NOT EXISTS auth.totp_credential (
    credential_id UUID PRIMARY KEY REFERENCES auth.credential (id) ON DELETE CASCADE,
    last_counter BIGINT NOT NULL DEFAULT 0,
    backup_code_hashes JSONB NOT NULL
);

-- Every emailed code. The id is also the attempt ID, so it must stay random.
CREATE TABLE IF NOT EXISTS auth.email_code (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID REFERENCES auth.users (id) ON DELETE CASCADE,
    email TEXT NOT NULL,
    purpose TEXT NOT NULL,
    target_id TEXT,
    code_hash TEXT NOT NULL,
    security_version INTEGER,
    attempts INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 5,
    expires_at TIMESTAMPTZ NOT NULL,
    used_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT email_code_user_version_check
        CHECK ((user_id IS NULL) = (security_version IS NULL))
);

CREATE TABLE IF NOT EXISTS auth.state (
    id UUID PRIMARY KEY,
    user_id UUID REFERENCES auth.users (id) ON DELETE CASCADE,
    session_id UUID,
    security_version INTEGER,
    state_type TEXT NOT NULL,
    state JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE IF NOT EXISTS auth.verification_session (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
    session_id UUID,
    purpose TEXT NOT NULL,
    target_id TEXT,
    method TEXT NOT NULL,
    verified_email TEXT,
    security_version INTEGER,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    used_at TIMESTAMPTZ
);

CREATE TABLE IF NOT EXISTS auth.rate_limit_counters (
    key TEXT PRIMARY KEY,
    window_started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    count BIGINT NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS auth.session (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
    roles JSONB NOT NULL,
    is_active BOOLEAN NOT NULL,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'revoked', 'expired')),
    revocation_reason TEXT,
    revoked_at TIMESTAMPTZ,
    access_token_fingerprint TEXT NOT NULL,
    refresh_token_fingerprint TEXT NOT NULL,
    refresh_token_id UUID NOT NULL,
    refresh_token_version INTEGER NOT NULL,
    access_token_expires_at TIMESTAMPTZ NOT NULL,
    refresh_token_expires_at TIMESTAMPTZ NOT NULL,
    ip_address TEXT,
    user_agent TEXT,
    auth_methods JSONB NOT NULL DEFAULT '[]'::jsonb,
    authenticated_at TIMESTAMPTZ,
    absolute_expires_at TIMESTAMPTZ,
    idle_timeout_secs INTEGER,
    device_kind TEXT NOT NULL DEFAULT 'personal',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_used_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS auth.login_attempt (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID REFERENCES auth.users (id) ON DELETE CASCADE,
    ip_address INET,
    attempted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    success BOOLEAN NOT NULL DEFAULT FALSE,
    failure_reason TEXT
);

CREATE TABLE IF NOT EXISTS auth.security_alert_event (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    alert_type TEXT NOT NULL,
    scope_key TEXT NOT NULL DEFAULT '',
    ip_address INET,
    window_started_at TIMESTAMPTZ NOT NULL,
    window_ended_at TIMESTAMPTZ NOT NULL,
    failed_attempts BIGINT NOT NULL DEFAULT 0,
    distinct_user_count BIGINT NOT NULL DEFAULT 0,
    lockout_count BIGINT NOT NULL DEFAULT 0,
    details JSONB NOT NULL DEFAULT '{}'::jsonb
);

-- =========================================
-- 4. Columns on tables that were already there
-- =========================================

-- Text is TEXT. A length limit held as VARCHAR(n) goes; one held as a CHECK stays.
DO $$
DECLARE
    item RECORD;
BEGIN
    FOR item IN
        SELECT c.relname, a.attname
        FROM pg_attribute AS a
        JOIN pg_class AS c ON c.oid = a.attrelid
        JOIN (VALUES
            ('users', ARRAY['email', 'status', 'suspension_reason', 'provider_verified_email']),
            ('credential', ARRAY['type', 'secret_encrypted', 'display_name']),
            ('email_code', ARRAY['email', 'purpose', 'target_id', 'code_hash']),
            ('state', ARRAY['state_type']),
            ('verification_session', ARRAY['purpose', 'target_id', 'method', 'verified_email']),
            ('rate_limit_counters', ARRAY['key']),
            ('session', ARRAY['status', 'revocation_reason', 'access_token_fingerprint',
                'refresh_token_fingerprint', 'ip_address', 'user_agent', 'device_kind']),
            ('login_attempt', ARRAY['failure_reason']),
            ('security_alert_event', ARRAY['alert_type', 'scope_key'])
        ) AS shared (tbl, cols) ON shared.tbl = c.relname AND a.attname = ANY (shared.cols)
        WHERE c.relnamespace = 'auth'::regnamespace AND NOT a.attisdropped
          AND a.atttypid = 'character varying'::regtype
    LOOP
        EXECUTE format('ALTER TABLE auth.%I ALTER COLUMN %I TYPE TEXT', item.relname, item.attname);
    END LOOP;
END
$$;

ALTER TABLE auth.users
    ADD COLUMN IF NOT EXISTS suspension_reason TEXT,
    ADD COLUMN IF NOT EXISTS email_verified_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS provider_verified_email TEXT,
    ADD COLUMN IF NOT EXISTS failed_login_count INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS lockout_until TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS factor_setup_until TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS security_version INTEGER NOT NULL DEFAULT 0;
ALTER TABLE auth.users
    ALTER COLUMN suspension_reason DROP NOT NULL,
    ALTER COLUMN email_verified_at DROP NOT NULL,
    ALTER COLUMN provider_verified_email DROP NOT NULL,
    ALTER COLUMN lockout_until DROP NOT NULL,
    ALTER COLUMN factor_setup_until DROP NOT NULL;

ALTER TABLE auth.credential
    ADD COLUMN IF NOT EXISTS display_name TEXT,
    ADD COLUMN IF NOT EXISTS last_used_at TIMESTAMPTZ;
ALTER TABLE auth.credential
    ALTER COLUMN display_name DROP NOT NULL,
    ALTER COLUMN last_used_at DROP NOT NULL;

ALTER TABLE auth.state
    ADD COLUMN IF NOT EXISTS session_id UUID,
    ADD COLUMN IF NOT EXISTS security_version INTEGER;
ALTER TABLE auth.state
    ALTER COLUMN user_id DROP NOT NULL,
    ALTER COLUMN session_id DROP NOT NULL,
    ALTER COLUMN security_version DROP NOT NULL;

ALTER TABLE auth.verification_session
    ADD COLUMN IF NOT EXISTS session_id UUID,
    ADD COLUMN IF NOT EXISTS target_id TEXT,
    ADD COLUMN IF NOT EXISTS verified_email TEXT,
    ADD COLUMN IF NOT EXISTS security_version INTEGER;
ALTER TABLE auth.verification_session
    ALTER COLUMN session_id DROP NOT NULL,
    ALTER COLUMN target_id DROP NOT NULL,
    ALTER COLUMN verified_email DROP NOT NULL,
    ALTER COLUMN security_version DROP NOT NULL,
    ALTER COLUMN used_at DROP NOT NULL;

-- auth_methods is filled from a product's own second-factor columns only in the
-- run that adds it. Copying again later could bring back a raise that has since
-- been taken away.
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_attribute
        WHERE attrelid = 'auth.session'::regclass AND attname = 'auth_methods' AND NOT attisdropped
    ) THEN
        ALTER TABLE auth.session ADD COLUMN auth_methods JSONB NOT NULL DEFAULT '[]'::jsonb;

        -- A product that named these columns differently changes them here.
        IF (
            SELECT count(*) = 2 FROM pg_attribute
            WHERE attrelid = 'auth.session'::regclass
              AND attname IN ('mfa_method', 'mfa_verified_at') AND NOT attisdropped
        ) THEN
            EXECUTE $q$
                UPDATE auth.session AS s
                SET auth_methods = jsonb_build_array(
                        jsonb_build_object('method', known.method, 'at', s.mfa_verified_at))
                FROM (VALUES
                    ('totp', 'totp'),
                    ('backup_code', 'recovery_code'),
                    ('recovery_code', 'recovery_code'),
                    ('passkey', 'passkey')
                ) AS known (stored, method)
                WHERE s.mfa_method = known.stored AND s.mfa_verified_at IS NOT NULL
            $q$;
        END IF;
    END IF;
END
$$;

ALTER TABLE auth.session
    ADD COLUMN IF NOT EXISTS revocation_reason TEXT,
    ADD COLUMN IF NOT EXISTS revoked_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS ip_address TEXT,
    ADD COLUMN IF NOT EXISTS user_agent TEXT,
    ADD COLUMN IF NOT EXISTS authenticated_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS absolute_expires_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS idle_timeout_secs INTEGER,
    ADD COLUMN IF NOT EXISTS device_kind TEXT NOT NULL DEFAULT 'personal';
ALTER TABLE auth.session
    ALTER COLUMN revocation_reason DROP NOT NULL,
    ALTER COLUMN revoked_at DROP NOT NULL,
    ALTER COLUMN ip_address DROP NOT NULL,
    ALTER COLUMN user_agent DROP NOT NULL,
    ALTER COLUMN authenticated_at DROP NOT NULL,
    ALTER COLUMN absolute_expires_at DROP NOT NULL,
    ALTER COLUMN idle_timeout_secs DROP NOT NULL;

DO $$
DECLARE
    old_check RECORD;
    address TEXT;
BEGIN
    -- The time of an attempt was called created_at in some copies.
    IF NOT EXISTS (
        SELECT 1 FROM pg_attribute
        WHERE attrelid = 'auth.login_attempt'::regclass AND attname = 'attempted_at'
          AND NOT attisdropped
    ) AND EXISTS (
        SELECT 1 FROM pg_attribute
        WHERE attrelid = 'auth.login_attempt'::regclass AND attname = 'created_at'
          AND NOT attisdropped
    ) THEN
        ALTER TABLE auth.login_attempt RENAME COLUMN created_at TO attempted_at;
    END IF;

    -- An IP held as text becomes INET. One that cannot be read is cleared.
    IF EXISTS (
        SELECT 1 FROM pg_attribute
        WHERE attrelid = 'auth.login_attempt'::regclass AND attname = 'ip_address'
          AND NOT attisdropped AND atttypid IN ('text'::regtype, 'character varying'::regtype)
    ) THEN
        FOR old_check IN
            SELECT c.conname
            FROM pg_constraint AS c
            JOIN pg_attribute AS a ON a.attrelid = c.conrelid AND a.attnum = ANY (c.conkey)
            WHERE c.conrelid = 'auth.login_attempt'::regclass
              AND c.contype = 'c' AND a.attname = 'ip_address'
        LOOP
            EXECUTE format('ALTER TABLE auth.login_attempt DROP CONSTRAINT %I', old_check.conname);
        END LOOP;
        ALTER TABLE auth.login_attempt ALTER COLUMN ip_address DROP DEFAULT;
        ALTER TABLE auth.login_attempt ALTER COLUMN ip_address DROP NOT NULL;

        FOR address IN
            EXECUTE 'SELECT DISTINCT ip_address FROM auth.login_attempt WHERE ip_address IS NOT NULL'
        LOOP
            BEGIN
                PERFORM address::inet;
            EXCEPTION WHEN invalid_text_representation THEN
                EXECUTE 'UPDATE auth.login_attempt SET ip_address = NULL WHERE ip_address = $1'
                    USING address;
            END;
        END LOOP;

        ALTER TABLE auth.login_attempt ALTER COLUMN ip_address TYPE INET USING ip_address::inet;
    END IF;
END
$$;

ALTER TABLE auth.login_attempt
    ADD COLUMN IF NOT EXISTS ip_address INET,
    ADD COLUMN IF NOT EXISTS failure_reason TEXT;
ALTER TABLE auth.login_attempt
    ALTER COLUMN user_id DROP NOT NULL,
    ALTER COLUMN ip_address DROP NOT NULL,
    ALTER COLUMN failure_reason DROP NOT NULL,
    ALTER COLUMN success SET DEFAULT FALSE,
    ALTER COLUMN attempted_at SET DEFAULT now();

ALTER TABLE auth.security_alert_event
    ADD COLUMN IF NOT EXISTS scope_key TEXT NOT NULL DEFAULT '';
ALTER TABLE auth.security_alert_event
    ALTER COLUMN ip_address DROP NOT NULL;

-- Add the defaults that are missing, and rewrite those that only spell the same
-- value differently: a UUID function from an extension, or a VARCHAR cast. Any
-- other default is left for the schema check to name.
DO $$
DECLARE
    item RECORD;
BEGIN
    FOR item IN
        SELECT wanted.*
        FROM (VALUES
            ('users', 'status', $d$'active'::text$d$),
            ('session', 'status', $d$'active'::text$d$),
            ('session', 'device_kind', $d$'personal'::text$d$),
            ('security_alert_event', 'scope_key', $d$''::text$d$),
            ('email_code', 'id', 'pg_catalog.gen_random_uuid()'),
            ('verification_session', 'id', 'pg_catalog.gen_random_uuid()'),
            ('login_attempt', 'id', 'pg_catalog.gen_random_uuid()'),
            ('security_alert_event', 'id', 'pg_catalog.gen_random_uuid()')
        ) AS wanted (tbl, col, def)
        JOIN pg_attribute AS a
          ON a.attrelid = format('auth.%I', wanted.tbl)::regclass AND a.attname = wanted.col
        LEFT JOIN pg_attrdef AS d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
        WHERE d.oid IS NULL
           OR pg_get_expr(d.adbin, d.adrelid) ~ '^\w+\.gen_random_uuid\(\)$'
           OR replace(pg_get_expr(d.adbin, d.adrelid), '::character varying', '::text')
              IN (wanted.def, '(' || wanted.def || ')::text')
    LOOP
        EXECUTE format('ALTER TABLE auth.%I ALTER COLUMN %I SET DEFAULT %s',
            item.tbl, item.col, item.def);
    END LOOP;

    -- A default that spells out NULL is no default.
    FOR item IN
        SELECT c.relname AS tbl, a.attname AS col
        FROM pg_attrdef AS d
        JOIN pg_class AS c ON c.oid = d.adrelid
        JOIN pg_attribute AS a ON a.attrelid = d.adrelid AND a.attnum = d.adnum
        WHERE c.relnamespace = 'auth'::regnamespace
          AND c.relname IN ('users', 'credential', 'email_code', 'state', 'verification_session',
              'session', 'login_attempt', 'security_alert_event')
          AND pg_get_expr(d.adbin, d.adrelid) ~ '^NULL(::[a-z ]+)?$'
    LOOP
        EXECUTE format('ALTER TABLE auth.%I ALTER COLUMN %I DROP DEFAULT', item.tbl, item.col);
    END LOOP;
END
$$;

-- =========================================
-- 5. Role and display name belong to the product
-- =========================================

DO $$
DECLARE
    first_list TEXT;
BEGIN
    -- 0001 gave auth.users a role default and one product's list of names. Drop
    -- them only while the list is still exactly that one. A product that set its
    -- own list or default owns the column, and keeps it as it is. A product that
    -- wants to keep 0001's list removes this block from its copy.
    SELECT conname INTO first_list
    FROM pg_constraint
    WHERE conrelid = 'auth.users'::regclass AND contype = 'c'
      AND pg_get_constraintdef(oid) =
          'CHECK ((role = ANY (ARRAY[''student''::text, ''tester''::text, ''tutor''::text, '
          || '''editor''::text, ''admin''::text, ''support''::text, ''superadmin''::text])))';
    IF first_list IS NOT NULL THEN
        EXECUTE format('ALTER TABLE auth.users DROP CONSTRAINT %I', first_list);
        ALTER TABLE auth.users ALTER COLUMN role DROP DEFAULT, ALTER COLUMN role DROP NOT NULL;
    END IF;

    -- Underlay creates accounts without knowing a product's display name.
    IF EXISTS (
        SELECT 1 FROM pg_attribute
        WHERE attrelid = 'auth.users'::regclass AND attname = 'display_name'
          AND NOT attisdropped AND attnotnull AND NOT atthasdef
    ) THEN
        ALTER TABLE auth.users ALTER COLUMN display_name SET DEFAULT '';
    END IF;
END
$$;

-- =========================================
-- 6. Rows
-- =========================================

-- An authenticator is on once its first code was accepted. The rest never were.
DELETE FROM auth.credential WHERE type = 'totp' AND NOT verified;

INSERT INTO auth.totp_credential (credential_id, last_counter, backup_code_hashes)
SELECT c.id, 0, '[]'::jsonb
FROM auth.credential AS c
WHERE c.type = 'totp'
ON CONFLICT (credential_id) DO NOTHING;

UPDATE auth.security_alert_event
SET scope_key = host(ip_address)
WHERE scope_key = '' AND ip_address IS NOT NULL;

-- =========================================
-- 7. Constraints
-- =========================================

DO $$
DECLARE
    item RECORD;
    old_item RECORD;
BEGIN
    -- Lists that grow are checked in Rust, so a new value needs no migration. A
    -- rule that quotes no value, such as a length limit, is the product's. A rule
    -- tying is_active to status would stop a writer that sets one from ending a
    -- session. A foreign key on session_id would lock these rows with the session.
    FOR old_item IN
        SELECT DISTINCT rules.tbl, c.conname
        FROM (VALUES
            ('verification_session', 'purpose', FALSE),
            ('verification_session', 'method', FALSE),
            ('verification_session', 'verified_email', FALSE),
            ('email_code', 'purpose', TRUE),
            ('state', 'state_type', TRUE),
            ('users', 'suspension_reason', TRUE),
            ('session', 'revocation_reason', TRUE),
            ('session', 'is_active', FALSE),
            ('login_attempt', 'failure_reason', TRUE),
            ('security_alert_event', 'alert_type', TRUE)
        ) AS rules (tbl, col, alone)
        JOIN pg_attribute AS a
          ON a.attrelid = format('auth.%I', rules.tbl)::regclass AND a.attname = rules.col
        JOIN pg_constraint AS c
          ON c.conrelid = a.attrelid AND c.contype = 'c' AND a.attnum = ANY (c.conkey)
        WHERE strpos(pg_get_constraintdef(c.oid), '''') > 0
          AND (NOT rules.alone OR c.conkey = ARRAY[a.attnum])
        UNION
        SELECT rel.relname, c.conname
        FROM pg_constraint AS c
        JOIN pg_class AS rel ON rel.oid = c.conrelid
        JOIN pg_attribute AS a ON a.attrelid = c.conrelid AND a.attnum = ANY (c.conkey)
        WHERE c.conrelid IN ('auth.state'::regclass, 'auth.verification_session'::regclass)
          AND c.contype = 'f' AND a.attname = 'session_id'
    LOOP
        EXECUTE format('ALTER TABLE auth.%I DROP CONSTRAINT %I', old_item.tbl, old_item.conname);
        RAISE NOTICE 'underlay-auth migration 0004: dropped constraint % on auth.%',
            old_item.conname, old_item.tbl;
    END LOOP;

    -- Short lists. A rule that lacks one of Underlay's values is widened to allow
    -- them, and still allows everything it did, so an older build's own values keep
    -- working. Only a column with no list at all gets a new one.
    FOR item IN
        SELECT * FROM (VALUES
            ('users', 'status', ARRAY['active', 'suspended', 'deleted']),
            ('credential', 'type', ARRAY['password', 'totp', 'passkey', 'oauth_google']),
            ('session', 'status', ARRAY['active', 'revoked', 'expired'])
        ) AS lists (tbl, col, allowed)
    LOOP
        FOR old_item IN
            SELECT c.conname, c.convalidated, pg_get_expr(c.conbin, c.conrelid) AS rule
            FROM pg_constraint AS c
            JOIN pg_attribute AS a
              ON a.attrelid = c.conrelid AND c.conkey = ARRAY[a.attnum]
            WHERE c.conrelid = format('auth.%I', item.tbl)::regclass AND c.contype = 'c'
              AND a.attname = item.col
              AND strpos(pg_get_constraintdef(c.oid), '''') > 0
              AND EXISTS (
                  SELECT 1 FROM unnest(item.allowed) AS allowed (value)
                  WHERE strpos(pg_get_constraintdef(c.oid), quote_literal(value)) = 0)
        LOOP
            EXECUTE format('ALTER TABLE auth.%I DROP CONSTRAINT %I', item.tbl, old_item.conname);
            EXECUTE format('ALTER TABLE auth.%I ADD CONSTRAINT %I CHECK (%s OR %I IN (%s)) %s',
                item.tbl, old_item.conname, old_item.rule, item.col,
                (SELECT string_agg(quote_literal(value), ', ') FROM unnest(item.allowed) AS v (value)),
                CASE WHEN old_item.convalidated THEN '' ELSE 'NOT VALID' END);
        END LOOP;

        IF NOT EXISTS (
            SELECT 1
            FROM pg_constraint AS c
            JOIN pg_attribute AS a
              ON a.attrelid = c.conrelid AND c.conkey = ARRAY[a.attnum]
            WHERE c.conrelid = format('auth.%I', item.tbl)::regclass AND c.contype = 'c'
              AND a.attname = item.col
              AND strpos(pg_get_constraintdef(c.oid), '''') > 0
        ) THEN
            EXECUTE format('ALTER TABLE auth.%I ADD CHECK (%I IN (%s))', item.tbl, item.col,
                (SELECT string_agg(quote_literal(value), ', ') FROM unnest(item.allowed) AS v (value)));
        END IF;
    END LOOP;

    FOR item IN
        SELECT * FROM (VALUES
            ('credential_passkey_id_check',
             $c$CHECK (((type <> 'passkey'::text) OR (COALESCE((metadata ->> 'credential_id'::text), ''::text) <> ''::text)))$c$),
            ('credential_google_id_check',
             $c$CHECK (((type <> 'oauth_google'::text) OR (COALESCE((metadata ->> 'google_user_id'::text), ''::text) <> ''::text)))$c$)
        ) AS checks (name, def)
    LOOP
        IF NOT EXISTS (
            SELECT 1 FROM pg_constraint
            WHERE conrelid = 'auth.credential'::regclass AND contype = 'c'
              AND convalidated AND pg_get_constraintdef(oid) = item.def
        ) THEN
            EXECUTE format('ALTER TABLE auth.credential ADD CONSTRAINT %I %s', item.name, item.def);
        END IF;
    END LOOP;

    -- Deleting an account deletes everything Underlay holds about it.
    FOR item IN
        SELECT * FROM (VALUES
            ('credential', 'user_id', 'users'),
            ('totp_credential', 'credential_id', 'credential'),
            ('email_code', 'user_id', 'users'),
            ('state', 'user_id', 'users'),
            ('verification_session', 'user_id', 'users'),
            ('session', 'user_id', 'users'),
            ('login_attempt', 'user_id', 'users')
        ) AS keys (tbl, col, parent)
    LOOP
        IF NOT EXISTS (
            SELECT 1
            FROM pg_constraint AS c
            JOIN pg_attribute AS a
              ON a.attrelid = c.conrelid AND c.conkey = ARRAY[a.attnum]
            WHERE c.conrelid = format('auth.%I', item.tbl)::regclass AND c.contype = 'f'
              AND c.confrelid = format('auth.%I', item.parent)::regclass
              AND a.attname = item.col AND c.confdeltype = 'c'
        ) THEN
            FOR old_item IN
                SELECT c.conname
                FROM pg_constraint AS c
                JOIN pg_attribute AS a
                  ON a.attrelid = c.conrelid AND c.conkey = ARRAY[a.attnum]
                WHERE c.conrelid = format('auth.%I', item.tbl)::regclass AND c.contype = 'f'
                  AND a.attname = item.col
            LOOP
                EXECUTE format('ALTER TABLE auth.%I DROP CONSTRAINT %I', item.tbl, old_item.conname);
            END LOOP;
            EXECUTE format(
                'ALTER TABLE auth.%I ADD FOREIGN KEY (%I) REFERENCES auth.%I (id) ON DELETE CASCADE',
                item.tbl, item.col, item.parent);
        END IF;
    END LOOP;
END
$$;

-- A session is live only if both columns say so. End the ones that disagree.
-- This waits until the older rules are gone: one that refused the new values would
-- stop the migration and print the row.
UPDATE auth.session
SET is_active = FALSE,
    revoked_at = CASE WHEN status = 'active' THEN COALESCE(revoked_at, now()) ELSE revoked_at END,
    revocation_reason = CASE WHEN status = 'active'
        THEN COALESCE(revocation_reason, 'session_state_mismatch') ELSE revocation_reason END,
    status = CASE WHEN status = 'active' THEN 'revoked' ELSE status END,
    updated_at = now()
WHERE is_active <> (status = 'active');

-- =========================================
-- 8. Indexes
-- =========================================

DO $$
DECLARE
    item RECORD;
    address_rule OID;
BEGIN
    -- An index counts by what it does, not by its name, so one a product already
    -- has is kept. The definitions are written as Postgres prints them.
    FOR item IN
        SELECT * FROM (VALUES
            ('users', TRUE, 'users_email_canonical_unique',
             $i$btree (lower((email COLLATE "C")))$i$),

            ('credential', TRUE, 'credential_password_unique',
             $i$btree (user_id) WHERE (type = 'password'::text)$i$),
            ('credential', TRUE, 'credential_totp_unique',
             $i$btree (user_id) WHERE (type = 'totp'::text)$i$),
            ('credential', TRUE, 'credential_oauth_google_unique',
             $i$btree (user_id) WHERE (type = 'oauth_google'::text)$i$),
            ('credential', TRUE, 'credential_passkey_id_unique',
             $i$btree (((metadata ->> 'credential_id'::text))) WHERE (type = 'passkey'::text)$i$),
            ('credential', TRUE, 'credential_google_id_unique',
             $i$btree (((metadata ->> 'google_user_id'::text))) WHERE (type = 'oauth_google'::text)$i$),
            ('credential', FALSE, 'credential_user_id_idx', 'btree (user_id)'),
            ('credential', FALSE, 'credential_type_idx', 'btree (type)'),

            ('email_code', TRUE, 'email_code_live_unique',
             $i$btree (user_id, purpose) WHERE ((user_id IS NOT NULL) AND (used_at IS NULL) AND (purpose <> 'password_reset'::text))$i$),
            ('email_code', FALSE, 'email_code_open_address_idx',
             $i$btree (purpose, lower((email COLLATE "C"))) WHERE ((user_id IS NULL) AND (used_at IS NULL))$i$),
            ('email_code', FALSE, 'email_code_user_id_idx',
             'btree (user_id) WHERE (user_id IS NOT NULL)'),
            ('email_code', FALSE, 'email_code_expires_at_idx', 'btree (expires_at)'),

            ('state', FALSE, 'state_user_id_idx', 'btree (user_id)'),
            ('state', FALSE, 'state_expires_at_idx', 'btree (expires_at)'),
            ('state', FALSE, 'state_state_type_idx', 'btree (state_type)'),

            ('verification_session', FALSE, 'verification_session_open_idx',
             'btree (user_id, purpose, expires_at) WHERE (used_at IS NULL)'),
            ('verification_session', FALSE, 'verification_session_user_id_idx', 'btree (user_id)'),
            ('verification_session', FALSE, 'verification_session_expires_at_idx',
             'btree (expires_at)'),

            ('session', FALSE, 'session_user_id_idx', 'btree (user_id)'),
            ('session', FALSE, 'session_user_active_idx', 'btree (user_id, is_active)'),
            ('session', FALSE, 'session_refresh_token_id_idx', 'btree (refresh_token_id)'),
            ('session', FALSE, 'session_refresh_token_expires_at_idx',
             'btree (refresh_token_expires_at)'),

            ('login_attempt', FALSE, 'login_attempt_user_idx',
             'btree (user_id, attempted_at DESC)'),
            ('login_attempt', FALSE, 'login_attempt_ip_idx',
             'btree (ip_address, attempted_at DESC) WHERE (ip_address IS NOT NULL)'),
            ('login_attempt', FALSE, 'login_attempt_attempted_at_idx', 'btree (attempted_at)'),

            ('security_alert_event', FALSE, 'security_alert_event_created_at_idx',
             'btree (created_at DESC)'),
            ('security_alert_event', FALSE, 'security_alert_event_ip_idx',
             'btree (alert_type, ip_address, created_at DESC)'),
            ('security_alert_event', FALSE, 'security_alert_event_scope_idx',
             'btree (alert_type, scope_key, created_at DESC)')
        ) AS indexes (tbl, is_unique, name, def)
    LOOP
        IF NOT EXISTS (
            SELECT 1 FROM pg_index AS i
            WHERE i.indrelid = format('auth.%I', item.tbl)::regclass
              AND i.indisvalid AND i.indisunique = item.is_unique
              AND split_part(pg_get_indexdef(i.indexrelid), ' USING ', 2) = item.def
        ) THEN
            EXECUTE format('CREATE %s INDEX %I ON auth.%I USING %s',
                CASE WHEN item.is_unique THEN 'UNIQUE' ELSE '' END,
                item.name, item.tbl, item.def);
        END IF;
    END LOOP;

    -- Never drop a rule without knowing that the new one is there.
    SELECT indexrelid INTO address_rule
    FROM pg_index
    WHERE indrelid = 'auth.users'::regclass AND indisunique AND indisvalid
      AND split_part(pg_get_indexdef(indexrelid), ' USING ', 2)
          = 'btree (lower((email COLLATE "C")))'
    LIMIT 1;
    IF address_rule IS NULL THEN
        RAISE EXCEPTION
            'underlay-auth migration 0004: the unique index on auth.users.email was not created as expected';
    END IF;

    -- The folded address is now unique, so every other uniqueness rule on it goes,
    -- whatever its name and whether it is a constraint or a bare index.
    FOR item IN
        SELECT i.indexrelid::regclass AS index_name, c.conname
        FROM pg_index AS i
        LEFT JOIN pg_constraint AS c
          ON c.conindid = i.indexrelid AND c.conrelid = i.indrelid AND c.contype IN ('u', 'x')
        WHERE i.indrelid = 'auth.users'::regclass
          AND (i.indisunique OR i.indisexclusion) AND NOT i.indisprimary
          AND i.indexrelid <> address_rule
          AND EXISTS (
              SELECT 1 FROM generate_series(1, i.indnkeyatts) AS k (n)
              WHERE regexp_replace(pg_get_indexdef(i.indexrelid, k.n, FALSE), $r$'[^']*'$r$, '', 'g')
                  ~ '\memail\M')
    LOOP
        RAISE NOTICE 'underlay-auth migration 0004: dropped address rule %', item.index_name;
        IF item.conname IS NOT NULL THEN
            EXECUTE format('ALTER TABLE auth.users DROP CONSTRAINT %I', item.conname);
        ELSE
            EXECUTE format('DROP INDEX %s', item.index_name);
        END IF;
    END LOOP;
END
$$;

-- =========================================
-- 9. What the product should know
-- =========================================

DO $$
DECLARE
    spaced BIGINT;
    not_ascii BIGINT;
    unverified BIGINT;
    passkey_only BIGINT;
BEGIN
    SELECT count(*) FILTER (WHERE email ~ '^\s|\s$'),
           count(*) FILTER (WHERE octet_length(email) <> char_length(email)),
           count(*) FILTER (WHERE email_verified_at IS NULL)
    INTO spaced, not_ascii, unverified
    FROM auth.users;

    SELECT count(*) INTO passkey_only
    FROM auth.users AS u
    WHERE u.email_verified_at IS NULL
      AND EXISTS (SELECT 1 FROM auth.credential AS c
                  WHERE c.user_id = u.id AND c.type = 'passkey' AND c.verified)
      AND NOT EXISTS (SELECT 1 FROM auth.credential AS c
                      WHERE c.user_id = u.id AND c.type = 'totp');

    IF spaced > 0 THEN
        RAISE WARNING 'underlay-auth migration 0004: % address(es) in auth.users.email have outer spaces, so sign-in will not find them', spaced;
    END IF;
    -- Whether a letter is a capital depends on the database locale, so count them all.
    IF not_ascii > 0 THEN
        RAISE WARNING 'underlay-auth migration 0004: % address(es) in auth.users.email hold letters outside ASCII; any capitals among those are no longer folded', not_ascii;
    END IF;
    RAISE NOTICE 'underlay-auth migration 0004: % account(s) have no verified address; % of those have a passkey as their only second factor',
        unverified, passkey_only;
END
$$;
