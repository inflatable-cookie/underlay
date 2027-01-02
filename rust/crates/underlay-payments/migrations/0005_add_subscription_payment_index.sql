-- Underlay Payments: find the subscription a payment belongs to.
--
-- Only for applications that turn on the `subscriptions` feature. They copy it
-- into their own `migrations/` folder after 0002. It may run twice, and changes
-- nothing else.

CREATE INDEX IF NOT EXISTS subscription_payment_payment_idx
    ON payment.subscription_payment (payment_id);
