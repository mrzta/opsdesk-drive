-- Optional authenticator app (TOTP) sign-in. The server must know the TOTP secret to check codes,
-- so it is stored here and never logged. Backup codes are one-way hashed with a per-user salt.
CREATE TABLE two_step (
    user_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    enabled_at TIMESTAMPTZ NULL,
    secret BYTEA NULL,
    pending_secret BYTEA NULL,
    pending_expires_at TIMESTAMPTZ NULL,
    last_used_step BIGINT NULL,
    backup_salt BYTEA NULL,
    failed_attempts INTEGER NOT NULL DEFAULT 0,
    locked_until TIMESTAMPTZ NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE two_step_backup_codes (
    user_id UUID NOT NULL REFERENCES two_step(user_id) ON DELETE CASCADE,
    code_hash BYTEA NOT NULL,
    used_at TIMESTAMPTZ NULL,
    PRIMARY KEY (user_id, code_hash)
);

-- Short-lived login challenges issued after the password step when two-step sign-in is on.
-- Only the token hash is stored; the token itself never reaches the database.
CREATE TABLE two_step_challenges (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash BYTEA NOT NULL UNIQUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL,
    failed_attempts INTEGER NOT NULL DEFAULT 0,
    consumed_at TIMESTAMPTZ NULL
);

CREATE INDEX idx_two_step_challenges_user_id ON two_step_challenges(user_id);
CREATE INDEX idx_two_step_challenges_expires_at ON two_step_challenges(expires_at);
