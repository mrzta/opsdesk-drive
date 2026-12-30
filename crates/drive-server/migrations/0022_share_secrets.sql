-- What the owner needs to hand a link out again: the part after the "#", sealed with the owner's key on
-- the device. Links from before have none.
ALTER TABLE shares ADD COLUMN owner_secret BYTEA;

-- The view names its columns when it is made, so it is made again to have the new one.
CREATE OR REPLACE VIEW active_shares AS
    SELECT s.*
    FROM shares s JOIN nodes n ON n.id = s.node_id
    WHERE n.deleted_at IS NULL
      AND s.revoked_at IS NULL
      AND (s.expires_at IS NULL OR s.expires_at > NOW());
