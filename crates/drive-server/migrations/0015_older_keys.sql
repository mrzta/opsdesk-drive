-- Keys that were replaced after a device was lost, sealed under the vault's current master key. What
-- was stored before the change still needs them.
ALTER TABLE key_store ADD COLUMN wrapped_older_keys BYTEA;
ALTER TABLE key_store_archive ADD COLUMN wrapped_older_keys BYTEA;
