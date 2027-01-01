-- Folders that several people of this server share. Each is a drive of its own, with a row in "people" as the
-- drives of people have, but with an owner. Only the tables in the admin's schema are used.
--
-- The id of the owner's drive, which is 00000000-0000-0000-0000-000000000000 for the admin. Empty for people.
ALTER TABLE people ADD COLUMN owner UUID NULL;
-- How many times the folder got a key.
ALTER TABLE people ADD COLUMN folder_key BIGINT NOT NULL DEFAULT 1;
-- Whom the owner let in, sealed with the owner's key, and how many times that list was changed.
ALTER TABLE people ADD COLUMN folder_guests BYTEA NULL;
ALTER TABLE people ADD COLUMN folder_list BIGINT NOT NULL DEFAULT 1;
-- Until then nobody stores anything in it, so that the owner's app can give it a new key.
ALTER TABLE people ADD COLUMN folder_held_until TIMESTAMPTZ NULL;
CREATE INDEX idx_people_owner ON people (owner) WHERE owner IS NOT NULL;
-- That id stands for the admin's drive, also in "owner" and "person", so nobody else may have it.
ALTER TABLE people ADD CONSTRAINT people_id_is_not_of_the_admin CHECK (id <> '00000000-0000-0000-0000-000000000000');

-- Who may do what in it. The name of the folder is in "people", and both are sealed by the members' apps.
CREATE TABLE folder_members (
    folder UUID NOT NULL REFERENCES people (id) ON DELETE CASCADE,
    -- The id of the member's own drive. That of the admin is not in "people".
    person UUID NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('owner', 'editor', 'viewer')),
    -- A key that only this member and the owner have: sealed with the member's own, and with the owner's.
    member_key BYTEA NOT NULL,
    owners_copy BYTEA NOT NULL,
    -- The key of the folder, sealed with that one. So the owner can give everybody another.
    sealed_key BYTEA NOT NULL,
    -- What the others call them, sealed with the key of the folder. And the same for the owner, sealed with the key
    -- that only the two have, so that nobody else can put it beside another person.
    encrypted_name BYTEA NOT NULL,
    owners_name BYTEA NOT NULL,
    joined_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (folder, person)
);
CREATE INDEX idx_folder_members_person ON folder_members (person);

-- Each lets one person in, once. What is secret in the link never reaches the server.
CREATE TABLE folder_invites (
    id UUID PRIMARY KEY,
    folder UUID NOT NULL REFERENCES people (id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('editor', 'viewer')),
    -- The hash of what shows that somebody has the link.
    proof BYTEA NOT NULL,
    -- The key that whoever joins will share with the owner comes from what is secret in the link. This is it,
    -- sealed with the owner's, and the key of the folder, sealed with it.
    owners_copy BYTEA NOT NULL,
    sealed_key BYTEA NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_folder_invites_folder ON folder_invites (folder);

-- How long earlier versions and the trash are kept, which "users" says for a drive with an account. Unlike the tables
-- above, this one is used in the folder's own schema, where it has one row. Elsewhere it has none.
CREATE TABLE folder_retention (
    one BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (one),
    versions_days INTEGER NULL CHECK (versions_days IN (30, 90, 365)),
    trash_days INTEGER NULL CHECK (trash_days IN (30, 90))
);
