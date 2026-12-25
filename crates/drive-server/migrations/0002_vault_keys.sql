CREATE TABLE IF NOT EXISTS vault_keys (
    id SMALLINT PRIMARY KEY CHECK (id = 1),
    salt BYTEA NOT NULL,
    encrypted_master_key BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
