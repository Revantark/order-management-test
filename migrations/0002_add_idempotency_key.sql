-- Optional idempotency support: a client-supplied key dedups concurrent
-- or retried order creations. NULL means "no key" (no dedup).

ALTER TABLE orders ADD COLUMN idempotency_key TEXT;

-- Partial unique index: only non-NULL keys are deduplicated. SQLite
-- serializes writers, so the unique index is the race-free enforcement
-- point — a concurrent duplicate gets SQLITE_CONSTRAINT_UNIQUE.
CREATE UNIQUE INDEX idx_orders_idempotency_key
    ON orders(idempotency_key)
    WHERE idempotency_key IS NOT NULL;
