-- Underlay Delivery: messages, attempts, provider events, stops, consent,
-- unsubscribe tokens, clicks, throttles and erasures.
--
-- Applications copy this migration into their own `migrations/` folder and run
-- it with their own. Everything lives in a new `delivery` schema, touches
-- nothing outside it, and may run twice.
--
-- `docs/knowledge/contracts/061-message-delivery-and-consent.md` in the Underlay
-- repository owns these shapes and says what each table is for. Lists that will
-- grow, such as statuses and reasons, are text checked in Rust.

CREATE SCHEMA IF NOT EXISTS delivery;

-- =============================================================================
-- Keys, purposes and markers
-- =============================================================================

-- Names each secret and proves it is the right one. Never holds a secret.
CREATE TABLE IF NOT EXISTS delivery.hash_key (
    id TEXT PRIMARY KEY,
    use TEXT NOT NULL,
    method TEXT NOT NULL,
    check_value BYTEA NOT NULL,
    is_current BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT hash_key_use_known CHECK (use IN ('address', 'dedupe', 'event'))
);

CREATE UNIQUE INDEX IF NOT EXISTS hash_key_current_idx
    ON delivery.hash_key (use) WHERE is_current;

CREATE TABLE IF NOT EXISTS delivery.purpose (
    key TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    rule TEXT,
    channels TEXT[] NOT NULL,
    replaces TEXT UNIQUE REFERENCES delivery.purpose (key),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    retired_at TIMESTAMPTZ,
    CONSTRAINT purpose_kind_known CHECK (kind IN ('service', 'optional')),
    CONSTRAINT purpose_rule_known CHECK (rule IN ('needs_consent', 'allowed_until_stopped')),
    CONSTRAINT purpose_rule_only_optional CHECK ((rule IS NULL) = (kind = 'service')),
    CONSTRAINT purpose_channels_not_empty CHECK (
        cardinality(channels) > 0 AND array_position(channels, NULL) IS NULL
    )
);

CREATE TABLE IF NOT EXISTS delivery.marker (
    name TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    set_at TIMESTAMPTZ NOT NULL
);

-- =============================================================================
-- Erasures
-- =============================================================================

CREATE TABLE IF NOT EXISTS delivery.erasure (
    id UUID PRIMARY KEY,
    person_id UUID UNIQUE,
    started_at TIMESTAMPTZ NOT NULL,
    subject_cleared_at TIMESTAMPTZ
);

CREATE TABLE IF NOT EXISTS delivery.erasure_address (
    erasure_id UUID NOT NULL REFERENCES delivery.erasure (id),
    address_key_id TEXT NOT NULL REFERENCES delivery.hash_key (id),
    address_hash BYTEA NOT NULL,
    PRIMARY KEY (erasure_id, address_key_id, address_hash)
);

CREATE INDEX IF NOT EXISTS erasure_address_hash_idx
    ON delivery.erasure_address (address_key_id, address_hash);

CREATE TABLE IF NOT EXISTS delivery.erasure_kind (
    erasure_id UUID NOT NULL REFERENCES delivery.erasure (id),
    kind TEXT NOT NULL,
    cleared_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (erasure_id, kind)
);

-- =============================================================================
-- Messages and attempts
-- =============================================================================

CREATE TABLE IF NOT EXISTS delivery.message_group (
    id UUID PRIMARY KEY,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    cancelled_at TIMESTAMPTZ
);

CREATE TABLE IF NOT EXISTS delivery.message (
    id UUID PRIMARY KEY,
    dedupe_hash BYTEA,
    dedupe_key_id TEXT REFERENCES delivery.hash_key (id),
    channel TEXT NOT NULL,
    kind TEXT NOT NULL,
    purpose TEXT NOT NULL REFERENCES delivery.purpose (key),
    template_key TEXT,
    template_version TEXT,
    inputs JSONB,
    is_code BOOLEAN NOT NULL DEFAULT FALSE,
    person_id UUID,
    address TEXT,
    address_hash BYTEA,
    address_key_id TEXT REFERENCES delivery.hash_key (id),
    group_id UUID REFERENCES delivery.message_group (id),
    not_before TIMESTAMPTZ,
    expires_at TIMESTAMPTZ NOT NULL,
    status TEXT NOT NULL,
    reason TEXT,
    status_at TIMESTAMPTZ NOT NULL,
    read_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    erasure_id UUID REFERENCES delivery.erasure (id),
    forgotten_at TIMESTAMPTZ,
    CONSTRAINT message_kind_known CHECK (kind IN ('service', 'optional')),
    CONSTRAINT message_hash_pair CHECK (
        (address_hash IS NULL) = (address_key_id IS NULL)
        AND (address IS NULL OR address_hash IS NOT NULL)
    ),
    -- The queue must never pick up a code, because its content is gone.
    CONSTRAINT message_code_never_queued CHECK (
        NOT is_code
        OR (
            kind = 'service'
            AND channel = 'email'
            AND inputs IS NULL
            AND status NOT IN ('queued', 'takeover')
        )
    ),
    CONSTRAINT message_dedupe_unless_code CHECK (
        (dedupe_hash IS NULL) = is_code AND (dedupe_key_id IS NULL) = is_code
    ),
    CONSTRAINT message_for_somebody CHECK (
        forgotten_at IS NOT NULL
        OR CASE
            WHEN channel = 'in_app' THEN person_id IS NOT NULL AND address IS NULL
            ELSE person_id IS NOT NULL OR address IS NOT NULL
        END
    ),
    CONSTRAINT message_forgotten_whole CHECK (
        forgotten_at IS NULL
        OR (
            erasure_id IS NOT NULL
            AND person_id IS NULL
            AND address IS NULL
            AND inputs IS NULL
        )
    )
);

CREATE UNIQUE INDEX IF NOT EXISTS message_dedupe_idx
    ON delivery.message (dedupe_key_id, dedupe_hash);
CREATE INDEX IF NOT EXISTS message_queued_idx
    ON delivery.message (not_before) WHERE status = 'queued';
CREATE INDEX IF NOT EXISTS message_sending_idx
    ON delivery.message (status_at) WHERE status = 'sending';
CREATE INDEX IF NOT EXISTS message_group_idx
    ON delivery.message (group_id, status);
CREATE INDEX IF NOT EXISTS message_hash_idx
    ON delivery.message (address_key_id, address_hash) WHERE address_hash IS NOT NULL;
CREATE INDEX IF NOT EXISTS message_person_idx
    ON delivery.message (person_id) WHERE person_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS message_erasure_idx
    ON delivery.message (erasure_id) WHERE erasure_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS delivery.attempt (
    id UUID PRIMARY KEY,
    message_id UUID NOT NULL REFERENCES delivery.message (id) ON DELETE CASCADE,
    number INTEGER NOT NULL,
    provider TEXT NOT NULL,
    stream TEXT NOT NULL,
    address TEXT,
    address_hash BYTEA,
    address_key_id TEXT REFERENCES delivery.hash_key (id),
    content_hash BYTEA,
    content_key_id TEXT REFERENCES delivery.hash_key (id),
    started_at TIMESTAMPTZ NOT NULL,
    lease_until TIMESTAMPTZ NOT NULL,
    finished_at TIMESTAMPTZ,
    outcome TEXT,
    provider_message_id TEXT,
    reason TEXT,
    CONSTRAINT attempt_hash_pair CHECK (
        (address_hash IS NULL) = (address_key_id IS NULL)
        AND (address IS NULL OR address_hash IS NOT NULL)
    ),
    CONSTRAINT attempt_content_pair CHECK ((content_hash IS NULL) = (content_key_id IS NULL)),
    CONSTRAINT attempt_finished_with_outcome CHECK ((finished_at IS NULL) = (outcome IS NULL)),
    CONSTRAINT attempt_outcome_known CHECK (
        outcome IN ('accepted', 'refused', 'try_later', 'not_ready', 'unknown')
    )
);

CREATE UNIQUE INDEX IF NOT EXISTS attempt_number_idx
    ON delivery.attempt (message_id, number);
-- One attempt is open at a time.
CREATE UNIQUE INDEX IF NOT EXISTS attempt_open_idx
    ON delivery.attempt (message_id) WHERE outcome IS NULL;
CREATE INDEX IF NOT EXISTS attempt_lease_idx
    ON delivery.attempt (lease_until) WHERE outcome IS NULL;
CREATE INDEX IF NOT EXISTS attempt_provider_message_idx
    ON delivery.attempt (provider, provider_message_id);
CREATE INDEX IF NOT EXISTS attempt_hash_idx
    ON delivery.attempt (address_key_id, address_hash) WHERE address_hash IS NOT NULL;

-- =============================================================================
-- Provider events
-- =============================================================================

CREATE TABLE IF NOT EXISTS delivery.provider_event (
    id UUID PRIMARY KEY,
    provider TEXT NOT NULL,
    kind TEXT NOT NULL,
    event_hash BYTEA NOT NULL,
    content_hash BYTEA NOT NULL,
    event_key_id TEXT NOT NULL REFERENCES delivery.hash_key (id),
    message_id UUID REFERENCES delivery.message (id) ON DELETE CASCADE,
    provider_message_id TEXT,
    address_hash BYTEA,
    address_key_id TEXT REFERENCES delivery.hash_key (id),
    occurred_at TIMESTAMPTZ,
    received_at TIMESTAMPTZ NOT NULL,
    applied_at TIMESTAMPTZ,
    erasure_id UUID REFERENCES delivery.erasure (id),
    CONSTRAINT provider_event_hash_pair CHECK (
        (address_hash IS NULL) = (address_key_id IS NULL)
    )
);

-- A repeated event counts once.
CREATE UNIQUE INDEX IF NOT EXISTS provider_event_once_idx
    ON delivery.provider_event (provider, event_key_id, event_hash);
CREATE INDEX IF NOT EXISTS provider_event_unmatched_idx
    ON delivery.provider_event (provider, provider_message_id) WHERE message_id IS NULL;
CREATE INDEX IF NOT EXISTS provider_event_message_idx
    ON delivery.provider_event (message_id) WHERE message_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS provider_event_hash_idx
    ON delivery.provider_event (address_key_id, address_hash) WHERE address_hash IS NOT NULL;
CREATE INDEX IF NOT EXISTS provider_event_erasure_idx
    ON delivery.provider_event (erasure_id) WHERE erasure_id IS NOT NULL;

-- =============================================================================
-- Suppression
-- =============================================================================

CREATE TABLE IF NOT EXISTS delivery.suppression (
    id UUID PRIMARY KEY,
    address TEXT,
    address_hash BYTEA NOT NULL,
    address_key_id TEXT NOT NULL REFERENCES delivery.hash_key (id),
    scope TEXT NOT NULL,
    reason TEXT NOT NULL,
    source TEXT NOT NULL,
    person_id UUID,
    message_id UUID REFERENCES delivery.message (id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    stopped_at TIMESTAMPTZ NOT NULL,
    released_at TIMESTAMPTZ,
    released_by UUID,
    release_reason TEXT,
    import_key TEXT UNIQUE,
    erasure_id UUID REFERENCES delivery.erasure (id),
    CONSTRAINT suppression_person_with_address CHECK (person_id IS NULL OR address IS NOT NULL),
    CONSTRAINT suppression_release_reason CHECK (
        (released_at IS NULL) = (release_reason IS NULL)
    )
);

-- A bounce, complaint or operator block is a fact about the address: one live
-- row each. An unsubscribe belongs to its owner: one live row per owner, so two
-- people sharing an inbox each keep their own.
CREATE UNIQUE INDEX IF NOT EXISTS suppression_live_address_idx
    ON delivery.suppression (address_key_id, address_hash, scope, reason)
    WHERE released_at IS NULL AND reason <> 'unsubscribed';
CREATE UNIQUE INDEX IF NOT EXISTS suppression_live_owner_idx
    ON delivery.suppression (
        address_key_id,
        address_hash,
        scope,
        coalesce(erasure_id, person_id, '00000000-0000-0000-0000-000000000000'::uuid)
    )
    WHERE released_at IS NULL AND reason = 'unsubscribed';
CREATE INDEX IF NOT EXISTS suppression_hash_idx
    ON delivery.suppression (address_key_id, address_hash);
CREATE INDEX IF NOT EXISTS suppression_person_idx
    ON delivery.suppression (person_id) WHERE person_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS suppression_message_idx
    ON delivery.suppression (message_id) WHERE message_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS suppression_erasure_idx
    ON delivery.suppression (erasure_id) WHERE erasure_id IS NOT NULL;

-- =============================================================================
-- Consent
-- =============================================================================

CREATE TABLE IF NOT EXISTS delivery.consent_wording (
    key TEXT NOT NULL,
    version INTEGER NOT NULL,
    locale TEXT NOT NULL,
    text TEXT NOT NULL,
    published_at TIMESTAMPTZ,
    PRIMARY KEY (key, version, locale)
);

CREATE TABLE IF NOT EXISTS delivery.consent_record (
    id UUID PRIMARY KEY,
    sequence BIGINT GENERATED ALWAYS AS IDENTITY UNIQUE,
    person_id UUID,
    address TEXT,
    address_hash BYTEA,
    address_key_id TEXT REFERENCES delivery.hash_key (id),
    address_proved_at TIMESTAMPTZ,
    purpose TEXT NOT NULL REFERENCES delivery.purpose (key),
    decision TEXT NOT NULL,
    wording_key TEXT,
    wording_version INTEGER,
    locale TEXT,
    decided_at TIMESTAMPTZ NOT NULL,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    place TEXT NOT NULL,
    action TEXT NOT NULL,
    actor UUID,
    evidence TEXT,
    imported BOOLEAN NOT NULL DEFAULT FALSE,
    import_key TEXT UNIQUE,
    erasure_id UUID REFERENCES delivery.erasure (id),
    forgotten_at TIMESTAMPTZ,
    keep_until TIMESTAMPTZ,
    FOREIGN KEY (wording_key, wording_version, locale)
        REFERENCES delivery.consent_wording (key, version, locale),
    CONSTRAINT consent_record_decision_known CHECK (decision IN ('granted', 'withdrawn')),
    CONSTRAINT consent_record_hash_pair CHECK (
        (address_hash IS NULL) = (address_key_id IS NULL)
        AND (address IS NULL OR address_hash IS NOT NULL)
    ),
    CONSTRAINT consent_record_whole_wording CHECK (
        num_nonnulls(wording_key, wording_version, locale) IN (0, 3)
    ),
    CONSTRAINT consent_record_from_somebody CHECK (
        forgotten_at IS NOT NULL OR person_id IS NOT NULL OR address IS NOT NULL
    ),
    CONSTRAINT consent_record_granted_to_words CHECK (
        decision <> 'granted' OR imported OR wording_key IS NOT NULL
    ),
    CONSTRAINT consent_record_contact_proved CHECK (
        decision <> 'granted'
        OR person_id IS NOT NULL
        OR address_proved_at IS NOT NULL
        OR imported
        OR forgotten_at IS NOT NULL
    ),
    -- A withdrawal must be able to become a stop, which needs the hash.
    CONSTRAINT consent_record_can_stop CHECK (
        address_hash IS NOT NULL OR (imported AND decision = 'granted')
    ),
    CONSTRAINT consent_record_forgotten_whole CHECK (
        forgotten_at IS NULL
        OR (
            erasure_id IS NOT NULL
            AND keep_until IS NOT NULL
            AND num_nonnulls(person_id, address, actor, evidence, import_key) = 0
        )
    )
);

-- The current answer, for a person and for a contact.
CREATE INDEX IF NOT EXISTS consent_record_person_answer_idx
    ON delivery.consent_record (person_id, purpose, decided_at, sequence)
    WHERE erasure_id IS NULL;
CREATE INDEX IF NOT EXISTS consent_record_contact_answer_idx
    ON delivery.consent_record (address_key_id, address_hash, purpose, decided_at, sequence)
    WHERE erasure_id IS NULL AND person_id IS NULL;
-- Every row, for erasure, export and rehashing. The two above skip some.
CREATE INDEX IF NOT EXISTS consent_record_person_idx
    ON delivery.consent_record (person_id) WHERE person_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS consent_record_hash_idx
    ON delivery.consent_record (address_key_id, address_hash) WHERE address_hash IS NOT NULL;
CREATE INDEX IF NOT EXISTS consent_record_erasure_idx
    ON delivery.consent_record (erasure_id) WHERE erasure_id IS NOT NULL;

-- Words cannot change between someone reading them and agreeing to them.
CREATE OR REPLACE FUNCTION delivery.keep_published_wording()
RETURNS TRIGGER AS $$
BEGIN
    IF TG_OP = 'TRUNCATE' OR OLD.published_at IS NOT NULL THEN
        RAISE EXCEPTION 'published consent wording cannot be changed or deleted'
            USING ERRCODE = 'restrict_violation';
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS consent_wording_keep ON delivery.consent_wording;
CREATE TRIGGER consent_wording_keep
    BEFORE UPDATE OR DELETE ON delivery.consent_wording
    FOR EACH ROW EXECUTE FUNCTION delivery.keep_published_wording();
DROP TRIGGER IF EXISTS consent_wording_keep_all ON delivery.consent_wording;
CREATE TRIGGER consent_wording_keep_all
    BEFORE TRUNCATE ON delivery.consent_wording
    FOR EACH STATEMENT EXECUTE FUNCTION delivery.keep_published_wording();

-- A draft can still change, so agreeing to one would prove nothing.
CREATE OR REPLACE FUNCTION delivery.require_published_wording()
RETURNS TRIGGER AS $$
BEGIN
    -- Half a wording is refused by the table's own check.
    IF num_nonnulls(NEW.wording_key, NEW.wording_version, NEW.locale) = 3 AND NOT EXISTS (
        SELECT 1 FROM delivery.consent_wording
        WHERE key = NEW.wording_key
            AND version = NEW.wording_version
            AND locale = NEW.locale
            AND published_at IS NOT NULL
    ) THEN
        RAISE EXCEPTION 'consent needs published wording'
            USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS consent_record_published ON delivery.consent_record;
CREATE TRIGGER consent_record_published
    BEFORE INSERT ON delivery.consent_record
    FOR EACH ROW EXECUTE FUNCTION delivery.require_published_wording();

-- Consent is added to, never edited. Underlay's erasure, rehash and clean-up
-- functions name themselves in `delivery.consent_change` for one transaction,
-- and each may change only what it exists to change. This stops accidents. It
-- does not stop someone who can already run any SQL.
CREATE OR REPLACE FUNCTION delivery.keep_consent_record()
RETURNS TRIGGER AS $$
DECLARE
    doing TEXT := coalesce(current_setting('delivery.consent_change', TRUE), '');
    allowed delivery.consent_record;
BEGIN
    IF TG_OP = 'DELETE' THEN
        -- Once cleared, a row kept as evidence stays until its own date.
        IF (doing = 'erasure' AND OLD.erasure_id IS NOT NULL AND OLD.forgotten_at IS NULL)
            OR (doing = 'clean_up' AND OLD.forgotten_at IS NOT NULL AND OLD.keep_until <= now())
        THEN
            RETURN OLD;
        END IF;
    ELSIF TG_OP = 'UPDATE' THEN
        allowed := OLD;
        IF doing = 'rehash' AND OLD.address IS NOT NULL THEN
            allowed.address_hash := NEW.address_hash;
            allowed.address_key_id := NEW.address_key_id;
        ELSIF doing = 'erasure' AND OLD.erasure_id IS NULL THEN
            allowed.erasure_id := NEW.erasure_id;
        ELSIF doing = 'erasure' AND OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL THEN
            allowed.forgotten_at := NEW.forgotten_at;
            allowed.keep_until := NEW.keep_until;
            allowed.person_id := NULL;
            allowed.address := NULL;
            allowed.actor := NULL;
            allowed.evidence := NULL;
            allowed.import_key := NULL;
        END IF;
        IF NEW IS NOT DISTINCT FROM allowed AND NEW IS DISTINCT FROM OLD THEN
            RETURN NEW;
        END IF;
    END IF;
    RAISE EXCEPTION 'consent records are added to, never changed or deleted'
        USING ERRCODE = 'restrict_violation';
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS consent_record_keep ON delivery.consent_record;
CREATE TRIGGER consent_record_keep
    BEFORE UPDATE OR DELETE ON delivery.consent_record
    FOR EACH ROW EXECUTE FUNCTION delivery.keep_consent_record();
DROP TRIGGER IF EXISTS consent_record_keep_all ON delivery.consent_record;
CREATE TRIGGER consent_record_keep_all
    BEFORE TRUNCATE ON delivery.consent_record
    FOR EACH STATEMENT EXECUTE FUNCTION delivery.keep_consent_record();

-- =============================================================================
-- Unsubscribe tokens, clicks and throttles
-- =============================================================================

CREATE TABLE IF NOT EXISTS delivery.unsubscribe_token (
    id UUID PRIMARY KEY,
    token_hash BYTEA NOT NULL UNIQUE,
    message_id UUID REFERENCES delivery.message (id) ON DELETE SET NULL,
    person_id UUID,
    address TEXT,
    address_hash BYTEA NOT NULL,
    address_key_id TEXT NOT NULL REFERENCES delivery.hash_key (id),
    purpose TEXT NOT NULL REFERENCES delivery.purpose (key),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    first_used_at TIMESTAMPTZ,
    erasure_id UUID REFERENCES delivery.erasure (id)
);

CREATE INDEX IF NOT EXISTS unsubscribe_token_message_idx
    ON delivery.unsubscribe_token (message_id) WHERE message_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS unsubscribe_token_person_idx
    ON delivery.unsubscribe_token (person_id) WHERE person_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS unsubscribe_token_hash_idx
    ON delivery.unsubscribe_token (address_key_id, address_hash);
CREATE INDEX IF NOT EXISTS unsubscribe_token_erasure_idx
    ON delivery.unsubscribe_token (erasure_id) WHERE erasure_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS delivery.click (
    id UUID PRIMARY KEY,
    message_id UUID NOT NULL REFERENCES delivery.message (id) ON DELETE CASCADE,
    link TEXT NOT NULL,
    first_at TIMESTAMPTZ NOT NULL,
    last_at TIMESTAMPTZ NOT NULL,
    count INTEGER NOT NULL,
    UNIQUE (message_id, link)
);

CREATE TABLE IF NOT EXISTS delivery.throttle_claim (
    id UUID PRIMARY KEY,
    person_id UUID,
    address_hash BYTEA,
    address_key_id TEXT REFERENCES delivery.hash_key (id),
    throttle_key TEXT NOT NULL,
    message_id UUID REFERENCES delivery.message (id) ON DELETE SET NULL,
    state TEXT NOT NULL,
    reserved_at TIMESTAMPTZ NOT NULL,
    ends_at TIMESTAMPTZ,
    import_key TEXT UNIQUE,
    erasure_id UUID REFERENCES delivery.erasure (id),
    CONSTRAINT throttle_claim_hash_pair CHECK (
        (address_hash IS NULL) = (address_key_id IS NULL)
    ),
    CONSTRAINT throttle_claim_one_owner CHECK (
        (person_id IS NULL) <> (address_hash IS NULL)
    ),
    CONSTRAINT throttle_claim_state_known CHECK (state IN ('reserved', 'used', 'released'))
);

CREATE INDEX IF NOT EXISTS throttle_claim_person_idx
    ON delivery.throttle_claim (person_id, throttle_key);
CREATE INDEX IF NOT EXISTS throttle_claim_hash_idx
    ON delivery.throttle_claim (address_key_id, address_hash, throttle_key);
CREATE INDEX IF NOT EXISTS throttle_claim_message_idx
    ON delivery.throttle_claim (message_id) WHERE message_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS throttle_claim_erasure_idx
    ON delivery.throttle_claim (erasure_id) WHERE erasure_id IS NOT NULL;
