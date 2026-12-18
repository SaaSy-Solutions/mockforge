-- SQLite mirror of 20261217000002_email_change_audit_events.sql.
--
-- SQLite stores `audit_logs.event_type` as TEXT, so the new variants
-- need no schema change here: adding them to the Rust enum is enough.
SELECT 1;
