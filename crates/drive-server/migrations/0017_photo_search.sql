-- What the devices worked out about the photos, for searching them. Each row is a sealed pack that is
-- stored as a blob; the server cannot tell what is in it.
CREATE TABLE photo_search_packs (
    blob_id UUID PRIMARY KEY,
    size_bytes BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
