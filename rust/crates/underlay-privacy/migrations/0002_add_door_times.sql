-- Underlay Privacy: when the door was shut, and when the outside log was last read.
--
-- Copy it after 0001. It may run twice, and changes nothing else.
-- `docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md` in the
-- Underlay repository says what they are for.

ALTER TABLE privacy.restore_mark
    ADD COLUMN IF NOT EXISTS shut_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS log_read_at TIMESTAMPTZ;
