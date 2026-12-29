-- Everybody besides the admin. Each of them has a drive with tables and files of its own: the schema
-- person_<id>, with all the tables of this one, and the folder people/<id>. The tables here are only
-- used in the admin's.
CREATE TABLE people (
    id UUID PRIMARY KEY,
    -- The same code made from the username as in "users". Empty until somebody has joined.
    account_id TEXT NULL UNIQUE,
    -- The name that the admin typed, sealed by the admin's app.
    encrypted_label BYTEA NOT NULL,
    limit_bytes BIGINT NULL CHECK (limit_bytes >= 0),
    -- Of the starting password. Gone once it is used.
    invite_hash BYTEA NULL UNIQUE,
    invite_expires_at TIMESTAMPTZ NULL,
    paused BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    joined_at TIMESTAMPTZ NULL,
    -- Set first when somebody is removed, so that it is finished even after a power cut.
    removed_at TIMESTAMPTZ NULL
);

-- How the server sends invitations.
CREATE TABLE mail_settings (
    host TEXT NOT NULL,
    port INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
    -- 'tls' from the start, or 'starttls' right after connecting. Never without.
    security TEXT NOT NULL CHECK (security IN ('tls', 'starttls')),
    username TEXT NOT NULL DEFAULT '',
    -- Sealed with a key that only this server has.
    sealed_password BYTEA NULL,
    sender TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX mail_settings_has_one_row ON mail_settings ((TRUE));

-- What the server did each day, for the admin. Nothing about who or what.
CREATE TABLE server_days (
    day DATE PRIMARY KEY,
    requests BIGINT NOT NULL DEFAULT 0,
    uploaded_bytes BIGINT NOT NULL DEFAULT 0,
    downloaded_bytes BIGINT NOT NULL DEFAULT 0,
    failed_sign_ins BIGINT NOT NULL DEFAULT 0,
    used_bytes BIGINT NULL
);
