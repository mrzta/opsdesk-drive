-- What share links need, including links to something in the trash: they work again once it is
-- restored.
CREATE VIEW kept_share_blobs AS
    SELECT b.blob_id, b.size_bytes
    FROM share_blobs b
    JOIN shares s ON s.id = b.share_id
    JOIN nodes n ON n.id = s.node_id
    WHERE n.purged_at IS NULL
      AND s.revoked_at IS NULL
      AND (s.expires_at IS NULL OR s.expires_at > NOW());
