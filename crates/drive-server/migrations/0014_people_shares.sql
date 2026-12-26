-- One account shares one file (view only) with another account on the same server.
-- Rows hold only blind account ids, public keys, and an encrypted payload sealed to the
-- recipient, so the server never sees a file name, file key, or email address. Chunk snapshots
-- keep the shared version downloadable after the owner changes the file.
CREATE TABLE people_shares (
    id UUID PRIMARY KEY,
    node_id UUID NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    node_version BIGINT NOT NULL,
    sender_account_id TEXT NOT NULL REFERENCES users(account_id) ON DELETE CASCADE,
    recipient_account_id TEXT NOT NULL REFERENCES users(account_id) ON DELETE CASCADE,
    sender_public_key BYTEA NOT NULL,
    recipient_public_key BYTEA NOT NULL,
    encrypted_payload BYTEA NOT NULL,
    revoked_at TIMESTAMPTZ NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (sender_account_id <> recipient_account_id)
);

CREATE INDEX idx_people_shares_sender ON people_shares(sender_account_id);
CREATE INDEX idx_people_shares_recipient ON people_shares(recipient_account_id);
CREATE INDEX idx_people_shares_node_id ON people_shares(node_id);

CREATE TABLE people_share_chunks (
    share_id UUID NOT NULL REFERENCES people_shares(id) ON DELETE CASCADE,
    chunk_index INTEGER NOT NULL,
    blob_id UUID NOT NULL,
    size_bytes BIGINT NOT NULL,
    PRIMARY KEY (share_id, chunk_index)
);

CREATE INDEX idx_people_share_chunks_blob_id ON people_share_chunks(blob_id);

-- Shares that work. A file in the trash works again once the file is restored.
CREATE VIEW active_people_shares AS
    SELECT s.*
    FROM people_shares s JOIN nodes n ON n.id = s.node_id
    WHERE n.deleted_at IS NULL
      AND n.purged_at IS NULL
      AND s.revoked_at IS NULL;
