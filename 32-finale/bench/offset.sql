-- page 4,500 with OFFSET
EXPLAIN (ANALYZE, COSTS OFF, BUFFERS OFF)
SELECT id, from_account, to_account, amount_cents, created_at
FROM transfers
WHERE from_account = 1 OR to_account = 1
ORDER BY created_at DESC, id DESC
OFFSET 89980 LIMIT 20;
