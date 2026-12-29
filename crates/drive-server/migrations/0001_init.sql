CREATE TABLE IF NOT EXISTS nodes (
    id UUID PRIMARY KEY,
    parent_id UUID NULL REFERENCES nodes(id) ON DELETE CASCADE,
    is_dir BOOLEAN NOT NULL DEFAULT FALSE,
    encrypted_meta BYTEA NOT NULL,
    version BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL
);

CREATE TABLE IF NOT EXISTS file_chunks (
    node_id UUID NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    chunk_index INTEGER NOT NULL,
    blob_id UUID NOT NULL,
    size_bytes BIGINT NOT NULL,
    PRIMARY KEY (node_id, chunk_index)
);

CREATE TABLE IF NOT EXISTS sync_events (
    seq_id BIGSERIAL PRIMARY KEY,
    node_id UUID NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('UPSERT', 'DELETE')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS key_store (
    id TEXT PRIMARY KEY,
    cipher_suite TEXT NOT NULL DEFAULT 'ML-KEM-1024+X25519+SHA3-256+AES-256-GCM',
    salt BYTEA NOT NULL,
    wrapped_master_key BYTEA NOT NULL,
    pq_public_key BYTEA NULL,
    wrapped_pq_secret_key BYTEA NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_nodes_parent_id ON nodes(parent_id);
CREATE INDEX IF NOT EXISTS idx_sync_events_seq_id ON sync_events(seq_id);
CREATE INDEX IF NOT EXISTS idx_file_chunks_blob_id ON file_chunks(blob_id);
