-- The starting password that the setup shows once. Without it nobody can create the account. Only a
-- salted value of it is kept, until the owner has chosen a password of their own.
CREATE TABLE admin_login (
    salt BYTEA NOT NULL,
    verifier BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX admin_login_has_one_row ON admin_login ((TRUE));
