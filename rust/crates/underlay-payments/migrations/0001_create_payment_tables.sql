-- Underlay Payments: accounts, provider events, payments, their Stripe IDs,
-- refunds, disputes and erasures.
--
-- Applications copy this migration into their own `migrations/` folder and run
-- it with their own. Everything lives in a new `payment` schema, touches
-- nothing outside it, and may run twice.
--
-- `docs/knowledge/contracts/062-payment-event-intake.md` in the Underlay
-- repository owns these shapes and says what each table is for. Lists that will
-- grow, such as statuses and sources, are text checked in Rust.
--
-- Nothing here holds a card detail, a name, an email address or an event body.
-- Subscription tables are a later migration that only some products need.

CREATE SCHEMA IF NOT EXISTS payment;

-- One Stripe account in one mode. Made only once Stripe has confirmed both.
CREATE TABLE IF NOT EXISTS payment.account (
    id UUID PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    provider_account_id TEXT NOT NULL,
    mode TEXT NOT NULL,
    api_key_fingerprint BYTEA NOT NULL,
    checked_at TIMESTAMPTZ NOT NULL,
    proved_secrets BYTEA[] NOT NULL DEFAULT '{}',
    caught_up_to TIMESTAMPTZ NOT NULL,
    restore_number INTEGER NOT NULL DEFAULT 0,
    held_since TIMESTAMPTZ,
    held_reason TEXT,
    retired_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT account_mode_known CHECK (mode IN ('test', 'live')),
    CONSTRAINT account_held_with_reason CHECK ((held_since IS NULL) = (held_reason IS NULL)),
    CONSTRAINT account_restore_number_not_negative CHECK (restore_number >= 0)
);

-- The two modes of one account may share an ID.
CREATE UNIQUE INDEX IF NOT EXISTS account_provider_idx
    ON payment.account (provider_account_id, mode);

-- A receipt for clearing a person. It does not say who.
CREATE TABLE IF NOT EXISTS payment.erasure (
    id UUID PRIMARY KEY,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS payment.payment (
    id UUID PRIMARY KEY,
    account_id UUID NOT NULL REFERENCES payment.account (id) ON DELETE RESTRICT,
    source TEXT NOT NULL,
    record_kind TEXT,
    record_id TEXT,
    purpose TEXT NOT NULL DEFAULT 'main',
    asks_again BOOLEAN NOT NULL DEFAULT FALSE,
    person_id UUID,
    erasure_id UUID REFERENCES payment.erasure (id) ON DELETE RESTRICT,
    expected_currency TEXT,
    amount_expected BIGINT,
    amount_rule TEXT,
    status TEXT NOT NULL,
    currency TEXT,
    amount_paid BIGINT NOT NULL DEFAULT 0,
    amount_credit BIGINT NOT NULL DEFAULT 0,
    amount_discount BIGINT NOT NULL DEFAULT 0,
    amount_credited_back BIGINT NOT NULL DEFAULT 0,
    paid_at TIMESTAMPTZ,
    paid_outside BOOLEAN NOT NULL DEFAULT FALSE,
    attention TEXT[] NOT NULL DEFAULT '{}',
    asked_at TIMESTAMPTZ,
    read_ticket BIGINT NOT NULL DEFAULT 0,
    applied_ticket BIGINT NOT NULL DEFAULT 0,
    applied_read_at TIMESTAMPTZ,
    version BIGINT NOT NULL DEFAULT 0,
    told_version BIGINT NOT NULL DEFAULT 0,
    merged_into UUID,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- What every row that belongs to a payment points at, so it can never
    -- belong to a payment in another account.
    CONSTRAINT payment_in_account_key UNIQUE (account_id, id),
    CONSTRAINT payment_merged_into_fkey FOREIGN KEY (account_id, merged_into)
        REFERENCES payment.payment (account_id, id) ON DELETE CASCADE,
    CONSTRAINT payment_whole_record CHECK ((record_kind IS NULL) = (record_id IS NULL)),
    CONSTRAINT payment_erased_has_no_person CHECK (erasure_id IS NULL OR person_id IS NULL),
    CONSTRAINT payment_whole_expectation CHECK (
        num_nonnulls(expected_currency, amount_expected, amount_rule) IN (0, 3)
    ),
    CONSTRAINT payment_expected_can_be_checked CHECK (
        source <> 'expected' OR (record_kind IS NOT NULL AND amount_expected IS NOT NULL)
    ),
    CONSTRAINT payment_expected_currency_format CHECK (
        expected_currency COLLATE "C" ~ '^[a-z]{3}$'
    ),
    CONSTRAINT payment_currency_format CHECK (currency COLLATE "C" ~ '^[a-z]{3}$'),
    CONSTRAINT payment_amounts_not_negative CHECK (
        amount_paid >= 0
        AND amount_credit >= 0
        AND amount_discount >= 0
        AND amount_credited_back >= 0
    ),
    CONSTRAINT payment_expected_not_negative CHECK (amount_expected >= 0),
    CONSTRAINT payment_money_has_currency CHECK (
        currency IS NOT NULL
        OR (
            amount_paid = 0
            AND amount_credit = 0
            AND amount_discount = 0
            AND amount_credited_back = 0
        )
    ),
    CONSTRAINT payment_paid_with_time CHECK ((paid_at IS NOT NULL) = (status = 'paid')),
    CONSTRAINT payment_read_was_asked_for CHECK (
        applied_ticket <= read_ticket AND (applied_read_at IS NULL) = (applied_ticket = 0)
    ),
    CONSTRAINT payment_told_what_is_known CHECK (told_version <= version),
    CONSTRAINT payment_merged_counts_nothing CHECK (
        merged_into IS NULL OR (status = 'ended' AND amount_paid = 0 AND merged_into <> id)
    )
);

-- One live payment that we asked for, for each record and purpose.
CREATE UNIQUE INDEX IF NOT EXISTS payment_live_record_idx
    ON payment.payment (record_kind, record_id, purpose)
    WHERE source = 'expected' AND status NOT IN ('paid', 'ended');
CREATE INDEX IF NOT EXISTS payment_record_idx
    ON payment.payment (record_kind, record_id, purpose);
CREATE INDEX IF NOT EXISTS payment_person_idx ON payment.payment (person_id);
CREATE INDEX IF NOT EXISTS payment_erasure_idx ON payment.payment (erasure_id);
CREATE INDEX IF NOT EXISTS payment_merged_into_idx ON payment.payment (merged_into);
CREATE INDEX IF NOT EXISTS payment_live_idx
    ON payment.payment (account_id, status) WHERE status NOT IN ('paid', 'ended');
CREATE INDEX IF NOT EXISTS payment_untold_idx
    ON payment.payment (id) WHERE told_version < version;
CREATE INDEX IF NOT EXISTS payment_attention_idx
    ON payment.payment (updated_at) WHERE attention <> '{}';

-- Every Stripe object that belongs to a payment.
CREATE TABLE IF NOT EXISTS payment.payment_object (
    account_id UUID NOT NULL REFERENCES payment.account (id) ON DELETE RESTRICT,
    object_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    payment_id UUID NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (account_id, object_id),
    CONSTRAINT payment_object_payment_fkey FOREIGN KEY (account_id, payment_id)
        REFERENCES payment.payment (account_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS payment_object_payment_idx ON payment.payment_object (payment_id);

CREATE TABLE IF NOT EXISTS payment.refund (
    id UUID PRIMARY KEY,
    account_id UUID NOT NULL REFERENCES payment.account (id) ON DELETE RESTRICT,
    payment_id UUID NOT NULL,
    provider_refund_id TEXT NOT NULL,
    amount BIGINT NOT NULL,
    currency TEXT NOT NULL,
    status TEXT NOT NULL,
    requested_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT refund_payment_fkey FOREIGN KEY (account_id, payment_id)
        REFERENCES payment.payment (account_id, id) ON DELETE CASCADE,
    CONSTRAINT refund_amount_not_negative CHECK (amount >= 0),
    CONSTRAINT refund_currency_format CHECK (currency COLLATE "C" ~ '^[a-z]{3}$')
);

CREATE UNIQUE INDEX IF NOT EXISTS refund_provider_idx
    ON payment.refund (account_id, provider_refund_id);
CREATE INDEX IF NOT EXISTS refund_payment_idx ON payment.refund (payment_id);
CREATE INDEX IF NOT EXISTS refund_pending_idx
    ON payment.refund (account_id) WHERE status = 'pending';

CREATE TABLE IF NOT EXISTS payment.dispute (
    id UUID PRIMARY KEY,
    account_id UUID NOT NULL REFERENCES payment.account (id) ON DELETE RESTRICT,
    payment_id UUID NOT NULL,
    provider_dispute_id TEXT NOT NULL,
    amount BIGINT NOT NULL,
    currency TEXT NOT NULL,
    stage TEXT NOT NULL,
    status TEXT NOT NULL,
    provider_status TEXT NOT NULL,
    reason TEXT,
    respond_by TIMESTAMPTZ,
    opened_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT dispute_payment_fkey FOREIGN KEY (account_id, payment_id)
        REFERENCES payment.payment (account_id, id) ON DELETE CASCADE,
    CONSTRAINT dispute_amount_not_negative CHECK (amount >= 0),
    CONSTRAINT dispute_currency_format CHECK (currency COLLATE "C" ~ '^[a-z]{3}$')
);

CREATE UNIQUE INDEX IF NOT EXISTS dispute_provider_idx
    ON payment.dispute (account_id, provider_dispute_id);
CREATE INDEX IF NOT EXISTS dispute_payment_idx ON payment.dispute (payment_id);
CREATE INDEX IF NOT EXISTS dispute_open_idx
    ON payment.dispute (account_id) WHERE status = 'open';

-- `status` says the event is finished, by whichever code handled it.
-- `settled_at` says our own rows include it.
CREATE TABLE IF NOT EXISTS payment.provider_event (
    id UUID PRIMARY KEY,
    account_id UUID NOT NULL REFERENCES payment.account (id) ON DELETE RESTRICT,
    event_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    object_id TEXT,
    source TEXT NOT NULL,
    status TEXT NOT NULL,
    settled_at TIMESTAMPTZ,
    reason TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TIMESTAMPTZ,
    payment_id UUID,
    occurred_at TIMESTAMPTZ NOT NULL,
    received_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT provider_event_payment_fkey FOREIGN KEY (account_id, payment_id)
        REFERENCES payment.payment (account_id, id) ON DELETE CASCADE,
    CONSTRAINT provider_event_attempts_not_negative CHECK (attempts >= 0),
    CONSTRAINT provider_event_ignored_names_nothing CHECK (
        status <> 'ignored' OR num_nonnulls(object_id, payment_id, settled_at) = 0
    ),
    CONSTRAINT provider_event_stuck_with_reason CHECK (status <> 'stuck' OR reason IS NOT NULL)
);

-- An event counts once.
CREATE UNIQUE INDEX IF NOT EXISTS provider_event_once_idx
    ON payment.provider_event (account_id, event_id);
CREATE INDEX IF NOT EXISTS provider_event_object_idx
    ON payment.provider_event (account_id, object_id);
CREATE INDEX IF NOT EXISTS provider_event_payment_idx
    ON payment.provider_event (payment_id);
CREATE INDEX IF NOT EXISTS provider_event_next_idx
    ON payment.provider_event (next_attempt_at) WHERE status = 'received';
CREATE INDEX IF NOT EXISTS provider_event_unsettled_idx
    ON payment.provider_event (received_at) WHERE settled_at IS NULL AND status <> 'ignored';
CREATE INDEX IF NOT EXISTS provider_event_status_idx
    ON payment.provider_event (status, received_at);
