-- What copies of the server that run on the same database have to know together, and what its owner sees of
-- its health. Only the tables in the admin's schema are used, as with "people".

-- How much each drive holds. The admin's has the id 00000000-0000-0000-0000-000000000000, the others that
-- of "people".
CREATE TABLE drive_sizes (
    id UUID PRIMARY KEY,
    used_bytes BIGINT NOT NULL DEFAULT 0,
    -- Of the names and other details, which are in the tables.
    details_bytes BIGINT NOT NULL DEFAULT 0
);

-- Wrong passwords of the last minutes. "client" is a keyed hash of the address, never the address. The row
-- of everyone together has an empty one, and says in "at" since when it counts.
CREATE UNLOGGED TABLE failed_sign_ins (
    client BYTEA PRIMARY KEY,
    failures INTEGER NOT NULL DEFAULT 0,
    at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Each running copy says every few seconds that it is there, and how it is doing.
CREATE TABLE server_copies (
    id UUID PRIMARY KEY,
    name TEXT NOT NULL,
    version TEXT NULL,
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    seen_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    on_duty BOOLEAN NOT NULL DEFAULT FALSE,
    -- How strong its machine is. Empty until it was tried out.
    rank SMALLINT NULL,
    -- Whether it was already said that nobody hears of it any more.
    lost BOOLEAN NOT NULL DEFAULT FALSE,
    report JSONB NOT NULL DEFAULT '{}'
);

-- What the server did in the last day, in steps of five minutes. Nothing about who or what.
CREATE TABLE server_traffic (
    at TIMESTAMPTZ PRIMARY KEY,
    requests BIGINT NOT NULL DEFAULT 0,
    failed BIGINT NOT NULL DEFAULT 0,
    uploaded_bytes BIGINT NOT NULL DEFAULT 0,
    downloaded_bytes BIGINT NOT NULL DEFAULT 0,
    wrong_sign_ins BIGINT NOT NULL DEFAULT 0,
    -- How long the answers took, of those requests where it says something: not uploads, which take as long
    -- as the sender's network, and not devices that wait for changes.
    timed BIGINT NOT NULL DEFAULT 0,
    busy_ms DOUBLE PRECISION NOT NULL DEFAULT 0,
    slowest_ms DOUBLE PRECISION NOT NULL DEFAULT 0
);

-- How the last backup and the last clean-up went.
CREATE TABLE server_jobs (
    kind TEXT PRIMARY KEY,
    at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    seconds DOUBLE PRECISION NOT NULL,
    amount BIGINT NOT NULL DEFAULT 0,
    missing BIGINT NOT NULL DEFAULT 0,
    error TEXT NULL
);

-- What happened to the server lately, for its owner to look back.
CREATE TABLE server_events (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    kind TEXT NOT NULL,
    detail TEXT NOT NULL DEFAULT ''
);
