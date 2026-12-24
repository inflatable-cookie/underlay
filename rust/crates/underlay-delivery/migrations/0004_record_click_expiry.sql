-- Old clicks did not record the signed expiry. Cleanup uses the maximum lifetime
-- from the message's queue time for those rows.
ALTER TABLE delivery.click ADD COLUMN IF NOT EXISTS expires_at TIMESTAMPTZ;
