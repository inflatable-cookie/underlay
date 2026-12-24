-- Underlay Delivery: a campaign keeps its totals when its messages are cleaned up.
--
-- Copy it after 0004. It may run twice. It marks the messages that already have a
-- click, so it reads `delivery.click` once, and it adds nothing a person could be found
-- by. `docs/knowledge/contracts/061-message-delivery-and-consent.md` in the Underlay
-- repository says what the totals mean.

-- A message whose link was opened keeps saying so after the click record has expired.
ALTER TABLE delivery.message
    ADD COLUMN IF NOT EXISTS clicked BOOLEAN NOT NULL DEFAULT FALSE;

UPDATE delivery.message m
SET clicked = TRUE
WHERE NOT m.clicked
  AND m.group_id IS NOT NULL
  AND EXISTS (SELECT FROM delivery.click c WHERE c.message_id = m.id);

-- What the messages of a group were when they were deleted. The totals name nobody: no
-- person, address, message ID or time. `reason` is empty where a message had none.
--
-- Each batch that deletes messages adds its own rows, and a reader adds them up. There is no
-- key, so no two transactions ever wait for one row, and a clean-up and an erasure cannot
-- deadlock over it whatever else the erasure's transaction does.
CREATE TABLE IF NOT EXISTS delivery.group_total (
    group_id UUID NOT NULL REFERENCES delivery.message_group (id),
    status TEXT NOT NULL,
    reason TEXT NOT NULL DEFAULT '',
    count BIGINT NOT NULL,
    clicked BIGINT NOT NULL DEFAULT 0,
    read BIGINT NOT NULL DEFAULT 0,
    CONSTRAINT group_total_parts CHECK (
        count >= 0 AND clicked BETWEEN 0 AND count AND read BETWEEN 0 AND count
    )
);

CREATE INDEX IF NOT EXISTS group_total_group_idx
    ON delivery.group_total (group_id);
