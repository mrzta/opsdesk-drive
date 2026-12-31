-- Where the encrypted pieces are. In a folder, each piece is a file and nothing here says more. In S3 storage,
-- these tables decide which pieces there are, so that nothing depends on what an S3 server can do besides
-- storing, reading and deleting. As with "people", only the admin's schema has the tables of the whole server:
-- "piece_store" and "leftover_objects". Each drive has "pieces" of its own.

CREATE TABLE piece_store (
    one BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (one),
    kind TEXT NOT NULL DEFAULT 'folder' CHECK (kind IN ('folder', 's3')),
    -- In front of the name of every object, so that two servers never touch those of each other.
    id UUID NOT NULL DEFAULT gen_random_uuid()
);
INSERT INTO piece_store DEFAULT VALUES;

CREATE TABLE pieces (
    blob_id UUID PRIMARY KEY,
    -- Its name in S3. Every upload gets a new one and none is ever replaced.
    object UUID NOT NULL,
    size_bytes BIGINT NOT NULL,
    stored_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Objects that belong to no piece: not yet, or not any more. They are deleted after a while.
CREATE TABLE leftover_objects (
    object UUID PRIMARY KEY,
    since TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX leftover_objects_since ON leftover_objects (since);
