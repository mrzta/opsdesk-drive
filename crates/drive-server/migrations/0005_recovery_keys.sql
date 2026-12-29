-- The vault keys wrapped under a recovery key that only the owner holds. The server stores a hash
-- of the proof derived from that key, so a copy of this table neither opens the vault nor lets
-- anyone reset the password.
CREATE TABLE recovery_keys (
    user_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    verifier BYTEA NOT NULL,
    salt BYTEA NOT NULL,
    wrapped_master_key BYTEA NOT NULL,
    wrapped_pq_secret_key BYTEA NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
