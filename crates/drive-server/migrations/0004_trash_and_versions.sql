-- Set once a trashed node is deleted for good. The row stays, without metadata or chunks, so that
-- clients that were offline still learn that the node was deleted.
ALTER TABLE nodes ADD COLUMN purged_at TIMESTAMPTZ NULL;

CREATE INDEX idx_nodes_trash ON nodes(deleted_at)
    WHERE deleted_at IS NOT NULL AND purged_at IS NULL;

-- Versions of a file that a later commit replaced. parent_id is part of what the client
-- authenticated, not a live link, so it has no foreign key.
CREATE TABLE node_versions (
    node_id UUID NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    version BIGINT NOT NULL,
    parent_id UUID NULL,
    encrypted_meta BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    replaced_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (node_id, version)
);

CREATE TABLE node_version_chunks (
    node_id UUID NOT NULL,
    version BIGINT NOT NULL,
    chunk_index INTEGER NOT NULL,
    blob_id UUID NOT NULL,
    size_bytes BIGINT NOT NULL,
    PRIMARY KEY (node_id, version, chunk_index),
    FOREIGN KEY (node_id, version) REFERENCES node_versions(node_id, version) ON DELETE CASCADE
);

CREATE INDEX idx_node_versions_replaced_at ON node_versions(replaced_at);
CREATE INDEX idx_node_version_chunks_blob_id ON node_version_chunks(blob_id);
