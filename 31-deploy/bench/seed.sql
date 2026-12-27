-- 100,000 fake transfers between accounts 1 and 2, one per second, going back in time
INSERT INTO transfers (from_account, to_account, amount_cents, created_at)
SELECT 1 + g % 2, 2 - g % 2, 100, now() - g * interval '1 second'
FROM generate_series(1, 100000) AS g;

ANALYZE transfers;
