-- Underlay Payments: subscriptions, and which payments belong to each.
--
-- Only for applications that turn on the `subscriptions` feature. They copy it
-- into their own `migrations/` folder after 0001, and it may run twice.
--
-- `docs/knowledge/contracts/062-payment-event-intake.md` in the Underlay
-- repository owns these shapes.

CREATE TABLE IF NOT EXISTS payment.subscription (
    id UUID PRIMARY KEY,
    account_id UUID NOT NULL REFERENCES payment.account (id) ON DELETE RESTRICT,
    source TEXT NOT NULL,
    record_kind TEXT,
    record_id TEXT,
    purpose TEXT NOT NULL DEFAULT 'main',
    person_id UUID,
    erasure_id UUID REFERENCES payment.erasure (id) ON DELETE RESTRICT,
    provider_subscription_id TEXT,
    status TEXT NOT NULL,
    collection_method TEXT,
    latest_payment_id UUID,
    items JSONB NOT NULL DEFAULT '[]',
    cancel_at TIMESTAMPTZ,
    ended_at TIMESTAMPTZ,
    attention TEXT[] NOT NULL DEFAULT '{}',
    asked_at TIMESTAMPTZ,
    read_ticket BIGINT NOT NULL DEFAULT 0,
    applied_ticket BIGINT NOT NULL DEFAULT 0,
    applied_read_at TIMESTAMPTZ,
    version BIGINT NOT NULL DEFAULT 0,
    told_version BIGINT NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT subscription_in_account_key UNIQUE (account_id, id),
    CONSTRAINT subscription_latest_payment_fkey FOREIGN KEY (account_id, latest_payment_id)
        REFERENCES payment.payment (account_id, id) ON DELETE SET NULL (latest_payment_id),
    CONSTRAINT subscription_whole_record CHECK ((record_kind IS NULL) = (record_id IS NULL)),
    CONSTRAINT subscription_erased_has_no_person CHECK (erasure_id IS NULL OR person_id IS NULL),
    CONSTRAINT subscription_expected_has_record CHECK (
        source <> 'expected' OR record_kind IS NOT NULL
    ),
    CONSTRAINT subscription_items_are_a_list CHECK (jsonb_typeof(items) = 'array'),
    CONSTRAINT subscription_read_was_asked_for CHECK (
        applied_ticket <= read_ticket AND (applied_read_at IS NULL) = (applied_ticket = 0)
    ),
    CONSTRAINT subscription_told_what_is_known CHECK (told_version <= version)
);

CREATE UNIQUE INDEX IF NOT EXISTS subscription_provider_idx
    ON payment.subscription (account_id, provider_subscription_id);
-- One subscription that we asked for and is not over, for each record and purpose.
CREATE UNIQUE INDEX IF NOT EXISTS subscription_live_record_idx
    ON payment.subscription (record_kind, record_id, purpose)
    WHERE source = 'expected'
        AND status NOT IN ('canceled', 'incomplete_expired', 'never_started');
CREATE INDEX IF NOT EXISTS subscription_record_idx
    ON payment.subscription (record_kind, record_id, purpose);
CREATE INDEX IF NOT EXISTS subscription_person_idx ON payment.subscription (person_id);
CREATE INDEX IF NOT EXISTS subscription_erasure_idx ON payment.subscription (erasure_id);
CREATE INDEX IF NOT EXISTS subscription_latest_payment_idx
    ON payment.subscription (latest_payment_id);
CREATE INDEX IF NOT EXISTS subscription_live_idx
    ON payment.subscription (account_id, status)
    WHERE status NOT IN ('canceled', 'incomplete_expired', 'never_started');
CREATE INDEX IF NOT EXISTS subscription_untold_idx
    ON payment.subscription (id) WHERE told_version < version;
CREATE INDEX IF NOT EXISTS subscription_attention_idx
    ON payment.subscription (updated_at) WHERE attention <> '{}';

CREATE TABLE IF NOT EXISTS payment.subscription_payment (
    account_id UUID NOT NULL REFERENCES payment.account (id) ON DELETE RESTRICT,
    payment_id UUID NOT NULL,
    subscription_id UUID NOT NULL,
    period_start TIMESTAMPTZ,
    period_end TIMESTAMPTZ,
    reason TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (account_id, payment_id),
    CONSTRAINT subscription_payment_payment_fkey FOREIGN KEY (account_id, payment_id)
        REFERENCES payment.payment (account_id, id) ON DELETE CASCADE,
    CONSTRAINT subscription_payment_subscription_fkey FOREIGN KEY (account_id, subscription_id)
        REFERENCES payment.subscription (account_id, id) ON DELETE RESTRICT
);

CREATE INDEX IF NOT EXISTS subscription_payment_subscription_idx
    ON payment.subscription_payment (subscription_id);

ALTER TABLE payment.provider_event ADD COLUMN IF NOT EXISTS subscription_id UUID;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conrelid = 'payment.provider_event'::regclass
            AND conname = 'provider_event_subscription_fkey'
    ) THEN
        ALTER TABLE payment.provider_event
            ADD CONSTRAINT provider_event_subscription_fkey
                FOREIGN KEY (account_id, subscription_id)
                REFERENCES payment.subscription (account_id, id) ON DELETE CASCADE,
            ADD CONSTRAINT provider_event_ignored_names_no_subscription CHECK (
                status <> 'ignored' OR subscription_id IS NULL
            );
    END IF;
END $$;

CREATE INDEX IF NOT EXISTS provider_event_subscription_idx
    ON payment.provider_event (subscription_id);
