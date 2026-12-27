CREATE TABLE bank_imports (
    account_id BIGINT NOT NULL REFERENCES accounts (id),
    reference TEXT NOT NULL,
    booked_on DATE NOT NULL,
    amount_cents BIGINT NOT NULL,
    description TEXT NOT NULL,
    imported_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (account_id, reference)
);
