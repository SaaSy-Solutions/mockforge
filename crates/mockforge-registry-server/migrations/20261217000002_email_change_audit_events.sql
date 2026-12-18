-- Audit event types for the verified email change (#1904).
--
-- Moving the address that receives password-reset links is an account-security
-- event, so each step of the flow leaves a row: a change was asked for
-- (`email_change_requested`), it completed (`email_changed`, which has been in
-- the enum since the audit log was created), or the user withdrew it
-- (`email_change_cancelled`). A requested change that nobody confirms is the
-- interesting one for forensics: someone who knew the password tried to move
-- the account.
--
-- The rows carry the user id only, never an address: `audit_logs` is
-- append-only, hash-chained, and outlives account erasure (see
-- `src/audit_entries.rs`).
--
-- The Rust mirror lives in
-- `crates/mockforge-registry-core/src/models/audit_log.rs`
-- (`AuditEventType::{EmailChangeRequested, EmailChangeCancelled}`). The
-- round-trip test in that file guarantees every snake_case literal below also
-- exists on the Rust side.
--
-- ADD VALUE is safe inside this migration's transaction because neither value
-- is *used* (referenced as a literal cast to the enum) in the same migration.

ALTER TYPE audit_event_type ADD VALUE IF NOT EXISTS 'email_change_requested';
ALTER TYPE audit_event_type ADD VALUE IF NOT EXISTS 'email_change_cancelled';
