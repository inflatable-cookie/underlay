-- Underlay: find the strongest stored password hash without reading them all.
--
-- Sign-in does as much work for every wrong password as the strongest hash needs, so
-- it looks that up each time. The key is Argon2 memory times passes. The query in
-- `accounts/password.rs` must use the same expression.

CREATE INDEX IF NOT EXISTS credential_password_cost_idx ON auth.credential (
    (substring(secret_encrypted FROM '[$,]m=([0-9]{1,9})[$,]')::bigint
        * substring(secret_encrypted FROM '[$,]t=([0-9]{1,9})[$,]')::bigint) DESC NULLS LAST
) WHERE type = 'password' AND verified;
