-- How long each account keeps replaced file versions and trashed items. NULL means keep forever;
-- the defaults keep the previous 30-day behaviour for existing and new accounts.
ALTER TABLE users
    ADD COLUMN version_retention_days INTEGER DEFAULT 30
        CHECK (version_retention_days IS NULL OR version_retention_days IN (30, 90, 365)),
    ADD COLUMN trash_retention_days INTEGER DEFAULT 30
        CHECK (trash_retention_days IS NULL OR trash_retention_days IN (30, 90));
