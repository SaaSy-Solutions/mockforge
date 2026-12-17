//! A pending change of a user's email address (#1904).
//!
//! The email address is where password-reset links go, so moving it is an
//! account-takeover primitive: a stolen session that could rewrite it could
//! then reset the password and lock the owner out. The address therefore never
//! changes in the request that asks for it. [`EmailChangeRequest`] holds the
//! address that was asked for together with the hash of a single-use token
//! mailed to that address, and `users.email` only moves when that token comes
//! back.

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use uuid::Uuid;

/// How long a confirmation link stays usable, counted from the request or the
/// last resend.
///
/// Short like a password-reset link rather than long like a signup
/// verification link: the link alone moves the account's sign-in identity, and
/// a fresh one is one click away in Account Settings.
pub const EMAIL_CHANGE_TOKEN_TTL_HOURS: i64 = 1;

/// The pending email change of one account.
#[derive(Debug, Clone, FromRow)]
pub struct EmailChangeRequest {
    /// The account whose address would change. Also the table's primary key:
    /// an account has at most one pending change, so a new request retires
    /// the one before it by construction.
    pub user_id: Uuid,
    /// The address asked for, already trimmed and lower-cased.
    pub new_email: String,
    /// SHA-256 of the raw confirmation token, hex-encoded. The raw token is
    /// never stored: it exists only in the link mailed to `new_email`.
    pub token_hash: String,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

impl EmailChangeRequest {
    /// Digest of a raw confirmation token, as kept in
    /// [`EmailChangeRequest::token_hash`].
    pub fn hash_token(raw: &str) -> String {
        hex::encode(Sha256::digest(raw.as_bytes()))
    }

    /// A fresh confirmation token: 32 bytes of operating-system randomness in
    /// URL-safe base64, the same shape as the signup verification token.
    pub fn generate_token() -> String {
        use base64::{engine::general_purpose, Engine as _};
        use rand::RngCore;
        let mut bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }

    /// A request for `user_id` that asks for `new_email` and confirms with
    /// `raw_token`, usable for [`EMAIL_CHANGE_TOKEN_TTL_HOURS`] from `now`.
    pub fn new(user_id: Uuid, new_email: &str, raw_token: &str, now: DateTime<Utc>) -> Self {
        Self {
            user_id,
            new_email: new_email.to_string(),
            token_hash: Self::hash_token(raw_token),
            expires_at: now + chrono::Duration::hours(EMAIL_CHANGE_TOKEN_TTL_HOURS),
            created_at: now,
        }
    }

    /// Whether the request can still be confirmed at `now`.
    pub fn is_live_at(&self, now: DateTime<Utc>) -> bool {
        self.expires_at > now
    }
}

/// What confirming a pending email change did. Nothing but
/// [`EmailChangeOutcome::Confirmed`] changes the account: every other outcome
/// leaves `users.email` as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmailChangeOutcome {
    /// The address moved, it is verified, and the request is gone.
    Confirmed,
    /// The request was not found, was replaced by a newer one, or had
    /// expired.
    Stale,
    /// Another account took the address after the request was made. The dead
    /// request is gone, so a new one has to be started.
    AddressTaken,
    /// The database refused to mark the address verified for this account
    /// because the address's verified identity belongs to another account
    /// that still exists. The dead request is gone.
    VerificationRefused,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_hash_is_a_stable_digest_that_does_not_reveal_the_token() {
        let token = EmailChangeRequest::generate_token();

        let hash = EmailChangeRequest::hash_token(&token);

        assert_eq!(hash, EmailChangeRequest::hash_token(&token));
        assert_eq!(hash.len(), 64);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(!hash.contains(&token));
        assert_ne!(hash, EmailChangeRequest::hash_token("another token"));
    }

    #[test]
    fn generated_tokens_are_long_and_unique() {
        let a = EmailChangeRequest::generate_token();
        let b = EmailChangeRequest::generate_token();

        assert_eq!(a.len(), 43);
        assert_ne!(a, b);
        for token in [a, b] {
            assert!(token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'));
        }
    }

    #[test]
    fn a_request_expires_one_hour_after_it_was_made() {
        let now = Utc::now();
        let request = EmailChangeRequest::new(Uuid::new_v4(), "New@Example.com", "raw", now);

        assert_eq!(request.new_email, "New@Example.com");
        assert_eq!(request.token_hash, EmailChangeRequest::hash_token("raw"));
        assert_eq!(request.expires_at, now + chrono::Duration::hours(EMAIL_CHANGE_TOKEN_TTL_HOURS));
        assert!(request.is_live_at(now));
        assert!(request.is_live_at(now + chrono::Duration::minutes(59)));
        assert!(!request.is_live_at(request.expires_at));
        assert!(!request.is_live_at(now + chrono::Duration::hours(2)));
    }
}
