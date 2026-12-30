-- What the server's owner should hear of: a backup that failed or is old, a disk that is nearly full,
-- somebody at their limit. A row stays when the problem is gone, so that one that comes and goes is not
-- mailed each time.
CREATE TABLE server_warnings (
    kind TEXT PRIMARY KEY,
    present BOOLEAN NOT NULL DEFAULT TRUE,
    since TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- For the mail only: the apps show one plain line.
    detail TEXT NOT NULL DEFAULT '',
    mailed_at TIMESTAMPTZ NULL
);

-- Where the warnings go. Without it, to the sender's own address.
ALTER TABLE mail_settings ADD COLUMN warn_to TEXT NULL;
