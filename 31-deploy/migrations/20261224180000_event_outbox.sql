CREATE TABLE event_outbox (
    id BIGSERIAL PRIMARY KEY,
    subject TEXT NOT NULL,
    payload JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    published_at TIMESTAMPTZ
);

CREATE INDEX event_outbox_pending ON event_outbox (id) WHERE published_at IS NULL;
