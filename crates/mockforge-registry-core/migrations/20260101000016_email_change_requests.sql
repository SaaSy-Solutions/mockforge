-- SQLite mirror of 20261217000001_email_change_requests.sql.
--
-- A pending change of a user's email address (#1904): the address that was
-- asked for, and the SHA-256 of the single-use token mailed to it. The raw
-- token is never stored. The account's email only moves when that token comes
-- back, in one transaction that also deletes this row.
--
-- One row per user: a new request replaces the one before it, which retires
-- the earlier token. ON DELETE CASCADE erases a pending address with the
-- account (GDPR erasure deletes the users row).
--
-- SQLite has no row-level security. The Postgres table is policed by
-- app.current_user_id there.

CREATE TABLE IF NOT EXISTS email_change_requests (
    user_id TEXT PRIMARY KEY NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    new_email TEXT NOT NULL,
    token_hash TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

-- The confirm link looks the request up by token hash without knowing the user.
CREATE UNIQUE INDEX IF NOT EXISTS idx_email_change_requests_token ON email_change_requests(token_hash);
