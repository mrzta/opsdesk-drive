-- Public links to one version of a file. encrypted_payload holds the file key and name, encrypted
-- with a key that is only in the link after the '#', which browsers never send to the server.
CREATE TABLE shares (
    id UUID PRIMARY KEY,
    node_id UUID NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    node_version BIGINT NOT NULL,
    encrypted_payload BYTEA NOT NULL,
    expires_at TIMESTAMPTZ NULL,
    revoked_at TIMESTAMPTZ NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_shares_node_id ON shares(node_id);

CREATE TABLE share_blobs (
    share_id UUID NOT NULL REFERENCES shares(id) ON DELETE CASCADE,
    chunk_index INTEGER NOT NULL,
    blob_id UUID NOT NULL,
    size_bytes BIGINT NOT NULL,
    PRIMARY KEY (share_id, chunk_index)
);

CREATE INDEX idx_share_blobs_blob_id ON share_blobs(blob_id);

-- Links that work. One to a file in the trash works again once the file is restored.
CREATE VIEW active_shares AS
    SELECT s.*
    FROM shares s JOIN nodes n ON n.id = s.node_id
    WHERE n.deleted_at IS NULL
      AND s.revoked_at IS NULL
      AND (s.expires_at IS NULL OR s.expires_at > NOW());
