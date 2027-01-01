-- A device that somebody signs in with a QR code instead of the password, for the few minutes that takes.
-- Only the table in the admin's schema is used, as with "people". Nothing here opens anything: the key of the
-- vault goes across sealed for the new device, and the code itself never reaches the server.
CREATE UNLOGGED TABLE device_links (
    id UUID PRIMARY KEY,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- Who offered it, if the signed-in device shows the code: the hash of its session.
    offered_by BYTEA NULL,
    -- From where a new device asked that shows a code itself, as a keyed hash. Nobody may take all the places.
    asked_from BYTEA NULL,
    -- Of the new device. Empty until it has asked.
    public_key BYTEA NULL,
    -- Shows the signed-in device that the key is from whoever has the code.
    proof BYTEA NULL,
    -- The hash of what the new device collects the answer with.
    collector BYTEA NULL,
    -- Whose drive it gets into, once a signed-in device has said yes: the id from "people", or that of nobody
    -- for the admin's, and the account there.
    drive UUID NULL,
    user_id UUID NULL,
    sealed BYTEA NULL,
    -- The session that said yes. It has to be there still when the new device collects.
    approved_by BYTEA NULL
);
CREATE INDEX idx_device_links_created_at ON device_links (created_at);
CREATE INDEX idx_device_links_asked_from ON device_links (asked_from);
