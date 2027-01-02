-- Underlay Auth: when somebody last used their account.
--
-- Set when a session starts or is renewed, at most once an hour. Nothing that ends or
-- deletes a session clears it, so it outlives them. Null means not since this migration.
-- `docs/knowledge/contracts/030-auth-and-session-systems.md` in the Underlay repository
-- owns the shape.
--
-- Copy it after 0004. It may run twice, and changes nothing else.

ALTER TABLE auth.users ADD COLUMN IF NOT EXISTS last_active_at TIMESTAMPTZ;
