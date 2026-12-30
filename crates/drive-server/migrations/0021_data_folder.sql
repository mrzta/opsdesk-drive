-- A name for this database. The folder with the files carries the same one, so that a new or another
-- database never takes the files there for its own and cleans them up.
CREATE TABLE data_folder (id UUID NOT NULL DEFAULT gen_random_uuid());
CREATE UNIQUE INDEX data_folder_has_one_row ON data_folder ((TRUE));
INSERT INTO data_folder DEFAULT VALUES;
