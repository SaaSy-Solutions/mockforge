//! Encryption of stored operator-owned secrets.
//!
//! The same envelope protects BYOK provider keys and per-deployment webhook
//! signing secrets. Values are encrypted before they are written and are
//! never logged or returned by an API once stored.

use crate::error::ApiError;

/// Encryption key salt for operator-owned secrets (stable across restarts).
const BYOK_KEY_SALT: &[u8] = b"mockforge-byok-api-key-encryption";

/// Derive an encryption key from MOCKFORGE_BYOK_ENCRYPTION_KEY, falling back
/// to the deployment's JWT secret for installations that already rely on it.
fn get_byok_encryption_key() -> Result<mockforge_core::encryption::EncryptionKey, ApiError> {
    let secret = std::env::var("MOCKFORGE_BYOK_ENCRYPTION_KEY")
        .or_else(|_| std::env::var("JWT_SECRET"))
        .or_else(|_| std::env::var("MOCKFORGE_JWT_SECRET"))
        .unwrap_or_else(|_| "mockforge-default-key-change-me".to_string());

    mockforge_core::encryption::EncryptionKey::from_password_pbkdf2(
        &secret,
        Some(BYOK_KEY_SALT),
        mockforge_core::encryption::EncryptionAlgorithm::Aes256Gcm,
    )
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("Failed to derive encryption key: {}", e)))
}

/// Encrypt an operator-owned secret before storing it.
pub(crate) fn encrypt_api_key(api_key: &str) -> Result<String, ApiError> {
    if api_key.is_empty() {
        return Ok(String::new());
    }
    let key = get_byok_encryption_key()?;
    key.encrypt(api_key, None)
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("Failed to encrypt API key: {}", e)))
}

/// Decrypt a stored operator-owned secret.
pub(crate) fn decrypt_api_key(encrypted: &str) -> Result<String, ApiError> {
    if encrypted.is_empty() {
        return Ok(String::new());
    }
    let key = get_byok_encryption_key()?;
    key.decrypt(encrypted, None)
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("Failed to decrypt API key: {}", e)))
}
