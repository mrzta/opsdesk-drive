-- Folder shares snapshot every live file in the shared subtree. Existing file shares keep
-- their node ID in the new file_id column.
ALTER TABLE share_blobs ADD COLUMN file_id UUID;
UPDATE share_blobs b SET file_id = s.node_id FROM shares s WHERE b.share_id = s.id;
ALTER TABLE share_blobs ALTER COLUMN file_id SET NOT NULL;
ALTER TABLE share_blobs DROP CONSTRAINT share_blobs_pkey;
ALTER TABLE share_blobs ADD PRIMARY KEY (share_id, file_id, chunk_index);

CREATE TABLE share_files (
    share_id UUID NOT NULL REFERENCES shares(id) ON DELETE CASCADE,
    file_id UUID NOT NULL,
    PRIMARY KEY (share_id, file_id)
);

INSERT INTO share_files (share_id, file_id)
SELECT DISTINCT share_id, file_id FROM share_blobs;

CREATE TABLE share_pages (
    share_id UUID NOT NULL REFERENCES shares(id) ON DELETE CASCADE,
    page_index INTEGER NOT NULL,
    encrypted_page BYTEA NOT NULL,
    PRIMARY KEY (share_id, page_index)
);
