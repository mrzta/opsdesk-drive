-- File request links let someone without an account send files into one folder. The browser seals
-- names and contents to the vault's public key, so the server only stores ciphertext, sizes and
-- counts. Disabled and expired requests stop accepting uploads but already received files remain
-- available to the owner until acknowledged.
CREATE TABLE file_requests (
    id UUID PRIMARY KEY,
    folder_id UUID NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    max_file_bytes BIGINT NOT NULL CHECK (max_file_bytes > 0),
    max_files INTEGER NOT NULL CHECK (max_files > 0),
    expires_at TIMESTAMPTZ NULL,
    revoked_at TIMESTAMPTZ NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_file_requests_folder_id ON file_requests(folder_id);

CREATE TABLE file_request_uploads (
    id UUID PRIMARY KEY,
    request_id UUID NOT NULL REFERENCES file_requests(id) ON DELETE CASCADE,
    encrypted_meta BYTEA NOT NULL,
    size_bytes BIGINT NOT NULL CHECK (size_bytes >= 0),
    chunk_count INTEGER NOT NULL CHECK (chunk_count >= 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    completed_at TIMESTAMPTZ NULL,
    acknowledged_at TIMESTAMPTZ NULL
);

CREATE INDEX idx_file_request_uploads_request_id ON file_request_uploads(request_id);

CREATE TABLE file_request_upload_chunks (
    upload_id UUID NOT NULL REFERENCES file_request_uploads(id) ON DELETE CASCADE,
    chunk_index INTEGER NOT NULL,
    blob_id UUID NOT NULL,
    size_bytes BIGINT NOT NULL,
    PRIMARY KEY (upload_id, chunk_index)
);

CREATE INDEX idx_file_request_upload_chunks_blob_id ON file_request_upload_chunks(blob_id);

-- Links that work. One to a folder in the trash works again once the folder is restored.
CREATE VIEW active_file_requests AS
    SELECT r.*
    FROM file_requests r JOIN nodes n ON n.id = r.folder_id
    WHERE n.is_dir
      AND n.deleted_at IS NULL
          AND n.purged_at IS NULL
      AND r.revoked_at IS NULL
      AND (r.expires_at IS NULL OR r.expires_at > NOW());
