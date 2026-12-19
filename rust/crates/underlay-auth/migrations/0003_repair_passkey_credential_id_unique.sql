-- Underlay: repair passkey credential metadata keys and restore the
-- credential-id uniqueness index.
--
-- 0001 indexed metadata->>'credentialId', but CredentialMetadata has written
-- snake_case metadata since the JSON contract standardization. Legacy rows may
-- still carry camelCase keys. This migration repairs those keys in place,
-- refuses to continue when duplicate passkey credential IDs exist, and rebuilds
-- the unique index on metadata->>'credential_id'.

LOCK TABLE auth.credentials IN SHARE ROW EXCLUSIVE MODE;

DO $$
DECLARE
    duplicate_groups BIGINT;
BEGIN
    SELECT COUNT(*)
    INTO duplicate_groups
    FROM (
        SELECT credential_id
        FROM (
            SELECT
                CASE
                    WHEN metadata ? 'credential_id' THEN metadata ->> 'credential_id'
                    WHEN metadata ? 'credentialId' THEN metadata ->> 'credentialId'
                    ELSE NULL
                END AS credential_id
            FROM auth.credentials
            WHERE type = 'passkey'
        ) AS effective_passkeys
        WHERE credential_id IS NOT NULL
        GROUP BY credential_id
        HAVING COUNT(*) > 1
    ) AS duplicates;

    IF duplicate_groups > 0 THEN
        RAISE EXCEPTION
            'underlay-auth migration 0003: found % duplicate passkey credential_id value(s) in auth.credentials; resolve duplicates before applying this migration',
            duplicate_groups;
    END IF;
END
$$;

UPDATE auth.credentials
SET metadata = (metadata - 'credentialId') || jsonb_build_object('credential_id', metadata -> 'credentialId')
WHERE metadata ? 'credentialId'
  AND NOT metadata ? 'credential_id';

UPDATE auth.credentials
SET metadata = (metadata - 'lastCounter') || jsonb_build_object('last_counter', metadata -> 'lastCounter')
WHERE metadata ? 'lastCounter'
  AND NOT metadata ? 'last_counter';

UPDATE auth.credentials
SET metadata = (metadata - 'memoryKb') || jsonb_build_object('memory_kb', metadata -> 'memoryKb')
WHERE metadata ? 'memoryKb'
  AND NOT metadata ? 'memory_kb';

UPDATE auth.credentials
SET metadata = (metadata - 'googleUserId') || jsonb_build_object('google_user_id', metadata -> 'googleUserId')
WHERE metadata ? 'googleUserId'
  AND NOT metadata ? 'google_user_id';

DROP INDEX IF EXISTS auth.idx_auth_passkey_credential_id_unique;

CREATE UNIQUE INDEX idx_auth_passkey_credential_id_unique
    ON auth.credentials ((metadata ->> 'credential_id'))
    WHERE type = 'passkey';
