-- Every key bundle that was ever replaced in key_store. Losing a bundle makes all files encrypted
-- under it permanently unreadable, so replaced bundles are kept until an operator removes them.
-- They remain wrapped by the password that was in use at the time.
CREATE TABLE key_store_archive (
    archive_id BIGSERIAL PRIMARY KEY,
    archived_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    keystore_id TEXT NOT NULL,
    cipher_suite TEXT NOT NULL,
    salt BYTEA NOT NULL,
    wrapped_master_key BYTEA NOT NULL,
    pq_public_key BYTEA NULL,
    wrapped_pq_secret_key BYTEA NULL
);
