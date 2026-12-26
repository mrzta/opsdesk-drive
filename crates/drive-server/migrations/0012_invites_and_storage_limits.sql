-- Invitation codes for servers that require them to create an account. Only the BLAKE3 hash of a
-- code is stored, so a copy of the database cannot be used to claim an account.
CREATE TABLE invites (
    id UUID PRIMARY KEY,
    code_hash BYTEA NOT NULL UNIQUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL,
    used_at TIMESTAMPTZ NULL,
    used_by UUID NULL REFERENCES users(id) ON DELETE SET NULL,
    revoked_at TIMESTAMPTZ NULL
);

CREATE INDEX idx_invites_expires_at ON invites(expires_at);

-- Bytes promised to an upload that is still in flight. A reservation key is the blob id for a
-- direct chunk upload, or the upload id for a public file request upload. Reservations expire so
-- an abandoned upload cannot hold quota forever.
CREATE TABLE upload_reservations (
    reservation_id UUID PRIMARY KEY,
    bytes BIGINT NOT NULL CHECK (bytes >= 0),
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX idx_upload_reservations_expires_at ON upload_reservations(expires_at);
