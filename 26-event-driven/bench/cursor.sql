-- the bookmark: the last transfer of page 4,499
SELECT created_at, id FROM transfers
WHERE from_account = 1 OR to_account = 1
ORDER BY created_at DESC, id DESC
OFFSET 89979 LIMIT 1 \gset

-- page 4,500 with the cursor, the same query as our repository
EXPLAIN (ANALYZE, COSTS OFF, BUFFERS OFF)
SELECT * FROM (
    (SELECT id, from_account, to_account, amount_cents, created_at FROM transfers
    WHERE from_account = 1 AND (created_at, id) < (:'created_at', :id)
    ORDER BY created_at DESC, id DESC LIMIT 21)
    UNION ALL
    (SELECT id, from_account, to_account, amount_cents, created_at FROM transfers
    WHERE to_account = 1 AND (created_at, id) < (:'created_at', :id)
    ORDER BY created_at DESC, id DESC LIMIT 21)
) AS history ORDER BY created_at DESC, id DESC LIMIT 21;
