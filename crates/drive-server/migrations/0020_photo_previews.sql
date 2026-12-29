-- When an item came into the drive. For those that were there before this was noted, as far back as
-- their older versions still say.
ALTER TABLE nodes ADD COLUMN created_at TIMESTAMPTZ NULL;
UPDATE nodes SET created_at = LEAST(
    updated_at,
    (SELECT MIN(v.created_at) FROM node_versions v WHERE v.node_id = nodes.id)
);
ALTER TABLE nodes ALTER COLUMN created_at SET DEFAULT NOW(), ALTER COLUMN created_at SET NOT NULL;

-- When its contents last changed. updated_at also counts a new name, star or album.
ALTER TABLE nodes ADD COLUMN contents_at TIMESTAMPTZ NULL;
UPDATE nodes SET contents_at = updated_at;
ALTER TABLE nodes ALTER COLUMN contents_at SET DEFAULT NOW(), ALTER COLUMN contents_at SET NOT NULL;

-- Small pictures of photos and videos, which the devices make and seal, so that other devices need not
-- fetch whole files to show many of them. They are stored as blobs, beside the pieces of the files.
-- Backups leave them out, as the devices make them again.
CREATE TABLE photo_previews (
    node_id UUID PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
    blob_id UUID NOT NULL UNIQUE,
    size_bytes BIGINT NOT NULL
);
