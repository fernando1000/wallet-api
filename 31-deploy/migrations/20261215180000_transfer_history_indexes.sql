CREATE INDEX transfers_sent ON transfers (from_account, created_at DESC, id DESC);
CREATE INDEX transfers_received ON transfers (to_account, created_at DESC, id DESC);
