-- Changes when the server is filled from a backup, so that devices notice even after other devices
-- have made enough new changes to hide it.
CREATE TABLE server_history (id UUID NOT NULL DEFAULT gen_random_uuid());
CREATE UNIQUE INDEX server_history_has_one_row ON server_history ((TRUE));
INSERT INTO server_history DEFAULT VALUES;
