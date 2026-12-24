-- Underlay Delivery: a consent record may be about all optional mail. It says that
-- somebody lifted their own stop on everything, and names no purpose, so it can never
-- be read as a yes to one.
--
-- Copy it after 0002. It may run twice, and changes nothing else.
-- `docs/knowledge/contracts/061-message-delivery-and-consent.md` in the Underlay
-- repository says what a lift is.

ALTER TABLE delivery.consent_record
    ALTER COLUMN purpose DROP NOT NULL,
    DROP CONSTRAINT IF EXISTS consent_record_lift,
    ADD CONSTRAINT consent_record_lift CHECK (
        purpose IS NOT NULL
        OR (decision = 'granted' AND NOT imported AND actor IS NULL)
    );
