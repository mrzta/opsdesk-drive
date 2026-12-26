-- What the list of signed-in devices shows. The name and platform are encrypted on the device, so
-- the server cannot read them.
ALTER TABLE sessions ADD COLUMN encrypted_info BYTEA NULL;

-- Sessions from before this stay NULL until used again, rather than claiming a use at upgrade time.
ALTER TABLE sessions ADD COLUMN last_used_at TIMESTAMPTZ NULL;
ALTER TABLE sessions ALTER COLUMN last_used_at SET DEFAULT NOW();
