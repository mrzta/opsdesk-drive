-- Zero-knowledge user accounts and revocable session tokens.
-- The server never receives or stores plaintext emails, device names, passwords, KEKs, or raw
-- session tokens: only a blind account_id hash, a salted auth verifier, and hashed session tokens.
CREATE TABLE IF NOT EXISTS users (
    id UUID PRIMARY KEY,
    account_id TEXT NOT NULL UNIQUE,
    salt BYTEA NOT NULL,
    auth_salt BYTEA NOT NULL,
    auth_verifier BYTEA NOT NULL,
    keystore_id TEXT NOT NULL DEFAULT 'default',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS sessions (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash BYTEA NOT NULL UNIQUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL,
    revoked_at TIMESTAMPTZ NULL
);

CREATE INDEX IF NOT EXISTS idx_sessions_user_id ON sessions(user_id);
CREATE INDEX IF NOT EXISTS idx_sessions_expires_at ON sessions(expires_at);
