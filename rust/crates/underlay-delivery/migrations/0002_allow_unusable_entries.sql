-- Underlay Delivery: a campaign's list keeps a row for a contact whose address no
-- mail can go to, so that they are counted. The address itself is not stored,
-- because a deletion could never find it.
--
-- Copy it after 0001. It may run twice, and changes nothing else.
-- `docs/knowledge/contracts/061-message-delivery-and-consent.md` in the Underlay
-- repository says what a list is.

ALTER TABLE delivery.message
    DROP CONSTRAINT IF EXISTS message_for_somebody,
    ADD CONSTRAINT message_for_somebody CHECK (
        forgotten_at IS NOT NULL
        OR CASE
            WHEN channel = 'in_app' THEN person_id IS NOT NULL AND address IS NULL
            ELSE person_id IS NOT NULL
                OR address IS NOT NULL
                OR (status = 'skipped' AND reason IS NOT DISTINCT FROM 'address_unusable')
        END
    );
