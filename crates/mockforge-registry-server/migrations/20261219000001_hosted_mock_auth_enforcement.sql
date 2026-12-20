ALTER TABLE hosted_mocks
    ADD COLUMN IF NOT EXISTS enforce_auth BOOLEAN NOT NULL DEFAULT TRUE;

UPDATE hosted_mocks SET enforce_auth = FALSE;
