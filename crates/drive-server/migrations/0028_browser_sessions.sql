-- A sign-in on the page in the browser, which ends sooner and may do less than one in an app.
ALTER TABLE sessions ADD COLUMN browser BOOLEAN NOT NULL DEFAULT FALSE;
