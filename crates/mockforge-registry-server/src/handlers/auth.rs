//! Authentication handlers

use axum::{extract::State, http::HeaderMap, Json};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    auth::{
        create_token_pair, create_token_pair_for_jti, hash_password, verify_password,
        verify_refresh_token, REFRESH_TOKEN_EXPIRY_DAYS,
    },
    database::RefreshExchange,
    email::EmailService,
    error::{ApiError, ApiResult},
    middleware::{trusted_proxy::extract_client_ip_from_headers, AuthUser},
    models::{organization::Plan, AuditEventType},
    AppState,
};

/// Resolve the source IP for an audit record from proxy headers.
///
/// Returns `None` when the extractor yields its `"unknown"` sentinel so the
/// audit `ip_address` column stays NULL rather than storing a placeholder.
pub(crate) fn audit_source_ip(headers: &HeaderMap) -> Option<String> {
    let ip = extract_client_ip_from_headers(headers);
    if ip == "unknown" {
        None
    } else {
        Some(ip)
    }
}

/// Cookie name carrying the session JWT.
///
/// Set `HttpOnly` so XSS cannot read it; the auth middleware accepts it as a
/// token source so browsers can authenticate without holding the JWT in
/// JS-reachable storage. See `middleware::auth_middleware` for extraction.
pub const SESSION_COOKIE: &str = "mockforge_session";

/// Cookie name carrying the rotating refresh token.
///
/// HttpOnly like the session cookie: the browser never needs to read it, and
/// `/auth/token/refresh` accepts it from here so the client does not have to
/// persist it in JS-reachable storage.
pub const REFRESH_COOKIE: &str = "mockforge_refresh";

fn cookie_secure() -> bool {
    static SECURE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var("MOCKFORGE_SESSION_COOKIE_SECURE")
            .map(|v| v.eq_ignore_ascii_case("1") || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
    });
    *SECURE
}

/// Cookie attributes for auth cookies.
///
/// `MOCKFORGE_SESSION_COOKIE_SECURE=1` (hosted HTTPS deployments, including
/// the cloud Pages → api.mockforge.dev cross-origin setup) switches to
/// `SameSite=None; Secure`, which is required for the browser to attach the
/// cookies to cross-site requests. Same-site (self-hosted) deployments keep
/// `SameSite=Lax` and omit `Secure` so plain-HTTP local use works.
fn cookie_attributes() -> &'static str {
    if cookie_secure() {
        "; HttpOnly; SameSite=None; Secure"
    } else {
        "; HttpOnly; SameSite=Lax"
    }
}

/// Build the `Set-Cookie` value establishing the browser session.
fn session_set_cookie(access_token: &str, expires_at_epoch: i64) -> String {
    let max_age = (expires_at_epoch - Utc::now().timestamp()).max(0);
    format!(
        "{SESSION_COOKIE}={access_token}; Path=/{}; Max-Age={max_age}",
        cookie_attributes()
    )
}

/// Build the `Set-Cookie` value for the rotating refresh token.
fn refresh_set_cookie(refresh_token: &str) -> String {
    let max_age_secs = REFRESH_TOKEN_EXPIRY_DAYS * 24 * 60 * 60;
    format!(
        "{REFRESH_COOKIE}={refresh_token}; Path=/{}; Max-Age={max_age_secs}",
        cookie_attributes()
    )
}

/// `Set-Cookie` values that expire both auth cookies (logout).
pub fn clear_auth_cookies() -> [String; 2] {
    [
        format!("{SESSION_COOKIE}=; Path=/{}; Max-Age=0", cookie_attributes()),
        format!("{REFRESH_COOKIE}=; Path=/{}; Max-Age=0", cookie_attributes()),
    ]
}

/// Attach session + refresh cookies to an auth response.
fn with_session_cookie<T>(
    response: Json<T>,
    access_token: &str,
    refresh_token: &str,
    access_expires_at_epoch: i64,
) -> (
    axum::response::AppendHeaders<[(axum::http::header::HeaderName, axum::http::HeaderValue); 2]>,
    Json<T>,
) {
    let pair =
        |value: String| axum::http::HeaderValue::from_str(&value).expect("cookie value is ASCII");
    (
        // AppendHeaders (not a bare array) so BOTH Set-Cookie headers survive —
        // a bare [(k, v); N] replaces earlier values of the same header name.
        axum::response::AppendHeaders([
            (
                axum::http::header::SET_COOKIE,
                pair(session_set_cookie(access_token, access_expires_at_epoch)),
            ),
            (axum::http::header::SET_COOKIE, pair(refresh_set_cookie(refresh_token))),
        ]),
        response,
    )
}

/// Best-effort resolution of a user's organization for an audit record.
///
/// Auth events are user-scoped but the audit log is org-partitioned, so we
/// attribute the event to the user's first organization. Falls back to the nil
/// UUID when the user belongs to no org or the lookup fails — auditing must
/// never block (or fail) the auth action itself (#871).
pub(crate) async fn audit_org_for_user(state: &AppState, user_id: Uuid) -> Uuid {
    match state.store.list_organizations_by_user(user_id).await {
        Ok(orgs) => orgs.first().map(|o| o.id).unwrap_or_else(Uuid::nil),
        Err(e) => {
            tracing::warn!("Failed to resolve org for auth audit (user {}): {}", user_id, e);
            Uuid::nil()
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct RegisterRequest {
    pub username: String,
    pub email: String,
    pub password: String,
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
    pub two_factor_code: Option<String>, // Optional 2FA code (required if 2FA is enabled)
}

/// Legacy auth response (for backwards compatibility)
#[derive(Debug, Serialize)]
pub struct AuthResponse {
    pub token: String,
    pub user_id: String,
    pub username: String,
}

/// New auth response with both access and refresh tokens
#[derive(Debug, Serialize)]
pub struct AuthResponseV2 {
    pub access_token: String,
    pub refresh_token: String,
    pub access_token_expires_at: i64,
    pub refresh_token_expires_at: i64,
    pub user_id: String,
    pub username: String,
}

pub async fn register(
    State(state): State<AppState>,
    Json(mut request): Json<RegisterRequest>,
) -> ApiResult<impl axum::response::IntoResponse> {
    use validator::ValidateEmail;
    request.email = request.email.trim().to_lowercase();
    if request.email.len() > 255 || !request.email.validate_email() {
        return Err(ApiError::InvalidRequest("Email address is not valid".into()));
    }
    // Validate input
    if request.username.len() < 3 {
        return Err(ApiError::InvalidRequest("Username must be at least 3 characters".to_string()));
    }

    if request.password.len() < 8 {
        return Err(ApiError::InvalidRequest("Password must be at least 8 characters".to_string()));
    }

    // Check if user already exists
    if state.store.find_user_by_email(&request.email).await?.is_some() {
        return Err(ApiError::InvalidRequest("Email already registered".to_string()));
    }

    if state.store.find_user_by_username(&request.username).await?.is_some() {
        return Err(ApiError::InvalidRequest("Username already taken".to_string()));
    }

    // Hash password
    let password_hash = hash_password(&request.password).map_err(ApiError::Internal)?;

    // Create user
    let user = state
        .store
        .create_user(&request.username, &request.email, &password_hash)
        .await
        .map_err(|error| match error {
            crate::error::StoreError::Database(sqlx::Error::Database(ref database))
                if database.code().as_deref() == Some("23505") =>
            {
                ApiError::Conflict("Email or username already registered".into())
            }
            other => other.into(),
        })?;

    // Auto-create a personal organization for the user
    let org_slug = format!("{}-personal", request.username.to_lowercase().replace(' ', "-"));
    if let Err(e) = state
        .store
        .create_organization(&format!("{}'s Org", request.username), &org_slug, user.id, Plan::Free)
        .await
    {
        tracing::warn!("Failed to create personal org for user {}: {}", user.id, e);
    }

    // Send verification email (non-blocking — don't fail registration if SMTP is down)
    match state.store.create_verification_token(user.id).await {
        Ok(verification_token) => {
            let verification_email = EmailService::generate_verification_email(
                &user.username,
                &user.email,
                &verification_token.token,
            );
            tokio::spawn(async move {
                match EmailService::from_env() {
                    Ok(email_service) => {
                        if let Err(e) = email_service.send(verification_email).await {
                            tracing::warn!("Failed to send verification email at signup: {}", e);
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Email service unavailable at signup: {}", e);
                    }
                }
            });
        }
        Err(e) => {
            tracing::warn!("Failed to create verification token at signup: {}", e);
        }
    }

    // Generate token pair (access + refresh)
    let (token_pair, jti) = create_token_pair(&user.id.to_string(), &state.config.jwt_secret)
        .map_err(ApiError::Internal)?;

    // Store refresh token JTI in database for revocation support
    let expires_at = Utc::now()
        .checked_add_signed(Duration::days(REFRESH_TOKEN_EXPIRY_DAYS))
        .ok_or_else(|| ApiError::Internal(anyhow::anyhow!("Failed to calculate token expiry")))?;

    state.db.store_refresh_token_jti(&jti, user.id, expires_at).await.map_err(|e| {
        tracing::warn!("Failed to store refresh token JTI: {}", e);
        ApiError::Internal(e)
    })?;

    let issued_access_token = token_pair.access_token.clone();
    let issued_refresh_token = token_pair.refresh_token.clone();
    Ok(with_session_cookie(
        Json(AuthResponseV2 {
            access_token: token_pair.access_token,
            refresh_token: token_pair.refresh_token,
            access_token_expires_at: token_pair.access_token_expires_at,
            refresh_token_expires_at: token_pair.refresh_token_expires_at,
            user_id: user.id.to_string(),
            username: user.username,
        }),
        &issued_access_token,
        &issued_refresh_token,
        token_pair.access_token_expires_at,
    ))
}

pub async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<LoginRequest>,
) -> ApiResult<impl axum::response::IntoResponse> {
    let source_ip = audit_source_ip(&headers);

    // Find user
    let user = match state.store.find_user_by_email(&request.email).await? {
        Some(user) => user,
        None => {
            // Unknown-user branch — emit LoginFailed so password-spray against
            // non-existent accounts is still visible (#871). user_id is NULL;
            // org is nil since we have no user to attribute to.
            let entry = crate::audit_entries::login_failed_unknown_user(
                &state.config.jwt_secret,
                &request.email,
            );
            state
                .store
                .record_audit_event(
                    Uuid::nil(),
                    None,
                    AuditEventType::LoginFailed,
                    entry.description,
                    entry.metadata,
                    source_ip.as_deref(),
                    None,
                )
                .await;
            return Err(ApiError::InvalidRequest("Invalid email or password".to_string()));
        }
    };

    // Verify password
    let valid =
        verify_password(&request.password, &user.password_hash).map_err(ApiError::Internal)?;

    if !valid {
        // Wrong-password branch — emit LoginFailed for brute-force visibility
        // (#871). We know the user, so attribute the org + user_id.
        let org_id = audit_org_for_user(&state, user.id).await;
        let entry = crate::audit_entries::login_failed_bad_password(
            &state.config.jwt_secret,
            &request.email,
        );
        state
            .store
            .record_audit_event(
                org_id,
                Some(user.id),
                AuditEventType::LoginFailed,
                entry.description,
                entry.metadata,
                source_ip.as_deref(),
                None,
            )
            .await;
        return Err(ApiError::InvalidRequest("Invalid email or password".to_string()));
    }

    // Check if 2FA is enabled
    if user.two_factor_enabled {
        // Require 2FA code
        let code = request
            .two_factor_code
            .ok_or_else(|| ApiError::InvalidRequest("2FA code is required".to_string()))?;

        // Get secret
        let secret = user.two_factor_secret.ok_or_else(|| {
            ApiError::Internal(anyhow::anyhow!("2FA enabled but no secret found"))
        })?;

        // Verify TOTP code
        use crate::two_factor::verify_totp_code;
        let totp_valid = verify_totp_code(&secret, &code, Some(1))
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("TOTP verification error: {}", e)))?;

        if !totp_valid {
            // Try backup codes
            let mut backup_valid = false;
            if let Some(backup_codes) = &user.two_factor_backup_codes {
                use crate::two_factor::verify_backup_code;
                for (index, hashed_code) in backup_codes.iter().enumerate() {
                    if verify_backup_code(&code, hashed_code).map_err(|e| {
                        ApiError::Internal(anyhow::anyhow!("Backup code verification error: {}", e))
                    })? {
                        // Remove used backup code
                        state.store.remove_user_backup_code(user.id, index).await?;
                        backup_valid = true;
                        break;
                    }
                }
            }

            if !backup_valid {
                return Err(ApiError::InvalidRequest("Invalid 2FA code".to_string()));
            }
        }

        // Update 2FA verified timestamp
        state.store.update_user_2fa_verified(user.id).await?;
    }

    // Generate token pair (access + refresh)
    let (token_pair, jti) = create_token_pair(&user.id.to_string(), &state.config.jwt_secret)
        .map_err(ApiError::Internal)?;

    // Store refresh token JTI in database for revocation support
    let expires_at = Utc::now()
        .checked_add_signed(Duration::days(REFRESH_TOKEN_EXPIRY_DAYS))
        .ok_or_else(|| ApiError::Internal(anyhow::anyhow!("Failed to calculate token expiry")))?;

    state.db.store_refresh_token_jti(&jti, user.id, expires_at).await.map_err(|e| {
        tracing::warn!("Failed to store refresh token JTI: {}", e);
        ApiError::Internal(e)
    })?;

    // Successful login — audit with org (if resolvable), user_id and source IP (#871).
    let org_id = audit_org_for_user(&state, user.id).await;
    state
        .store
        .record_audit_event(
            org_id,
            Some(user.id),
            AuditEventType::LoginSucceeded,
            "Login succeeded".to_string(),
            Some(serde_json::json!({
                "two_factor": user.two_factor_enabled,
            })),
            source_ip.as_deref(),
            None,
        )
        .await;

    let issued_access_token = token_pair.access_token.clone();
    let issued_refresh_token = token_pair.refresh_token.clone();
    Ok(with_session_cookie(
        Json(AuthResponseV2 {
            access_token: token_pair.access_token,
            refresh_token: token_pair.refresh_token,
            access_token_expires_at: token_pair.access_token_expires_at,
            refresh_token_expires_at: token_pair.refresh_token_expires_at,
            user_id: user.id.to_string(),
            username: user.username,
        }),
        &issued_access_token,
        &issued_refresh_token,
        token_pair.access_token_expires_at,
    ))
}

#[derive(Debug, Deserialize)]
pub struct RefreshTokenRequest {
    /// Present when the client keeps the token in JS-reachable storage;
    /// absent when the browser relies on the `mockforge_refresh` cookie.
    pub refresh_token: Option<String>,
}

/// Response for refresh token endpoint
#[derive(Debug, Serialize)]
pub struct RefreshTokenResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub access_token_expires_at: i64,
    pub refresh_token_expires_at: i64,
}

/// Read `name=value` out of the request's Cookie header.
fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookies = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    cookies.split(';').find_map(|pair| {
        let (key, value) = pair.trim().split_once('=')?;
        (key == name).then(|| value.to_string())
    })
}

/// Record a refresh-token reuse in the suspicious-activity log, after the
/// revocation has committed: a failed insert is logged and never undoes the
/// revocation. The org lookup runs only here, not on every refresh.
async fn record_refresh_reuse(state: &AppState, headers: &HeaderMap, user_id: Uuid, jti: &str) {
    let org_id = Some(audit_org_for_user(state, user_id).await).filter(|id| !id.is_nil());
    let ip_address = audit_source_ip(headers);
    let user_agent = headers.get("User-Agent").and_then(|h| h.to_str().ok());
    let (activity, severity, description, metadata) = refresh_reuse_event(jti);
    state
        .store
        .record_suspicious_activity(
            org_id,
            Some(user_id),
            activity,
            severity,
            description,
            Some(metadata),
            ip_address.as_deref(),
            user_agent,
        )
        .await;
}

/// The suspicious-activity record a refresh-token reuse produces.
fn refresh_reuse_event(
    jti: &str,
) -> (crate::models::SuspiciousActivityType, &'static str, String, serde_json::Value) {
    (
        crate::models::SuspiciousActivityType::AccountTakeoverAttempt,
        "high",
        "A rotated refresh token was presented again; every refresh token of the user was revoked"
            .to_string(),
        serde_json::json!({ "event": "refresh_token_reuse", "jti": jti }),
    )
}

/// How long a client should wait before retrying a refresh that timed out on
/// the user's token lock.
const REFRESH_RETRY_AFTER_SECS: u32 = 2;

/// The answer to a refresh whose exchange failed. A wait on the user's token
/// lock that hit `lock_timeout` changed nothing and is worth retrying: 503
/// with `Retry-After`, which the client treats as transient (no sign-out).
/// Anything else is a real failure: 500.
pub(crate) fn refresh_exchange_failed(error: anyhow::Error) -> ApiResult<axum::response::Response> {
    use axum::response::IntoResponse;
    if crate::database::is_lock_timeout(&error) {
        tracing::warn!("Refresh timed out waiting for the user's token lock; asked to retry");
        return Ok((
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            [(axum::http::header::RETRY_AFTER, REFRESH_RETRY_AFTER_SECS.to_string())],
            Json(serde_json::json!({
                "error": "Your session is being refreshed elsewhere; please retry",
                "code": "REFRESH_BUSY",
            })),
        )
            .into_response());
    }
    tracing::warn!("Failed to exchange refresh token: {}", error);
    Err(ApiError::Internal(error))
}

/// Rotate the token pair.
///
/// Accepts the refresh token from the JSON body (existing clients) or, when
/// absent, from the HttpOnly `mockforge_refresh` cookie issued at login.
pub async fn refresh_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<RefreshTokenRequest>,
) -> ApiResult<axum::response::Response> {
    use axum::response::IntoResponse;
    // Body token first (existing clients), then the HttpOnly refresh cookie.
    let supplied_refresh_token = request
        .refresh_token
        .or_else(|| cookie_value(&headers, REFRESH_COOKIE))
        .ok_or_else(|| ApiError::InvalidRequest("Missing refresh token".to_string()))?;

    // Verify the refresh token (not just any token)
    let (claims, old_jti) = verify_refresh_token(&supplied_refresh_token, &state.config.jwt_secret)
        .map_err(|e| {
            tracing::debug!("Refresh token validation failed: {}", e);
            ApiError::InvalidRequest("Invalid or expired refresh token".to_string())
        })?;

    // Parse user ID from claims
    let user_id = Uuid::parse_str(&claims.sub)
        .map_err(|_| ApiError::InvalidRequest("Invalid user ID".to_string()))?;

    // Find user to ensure they still exist and are active
    let user = state
        .store
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("User not found".to_string()))?;

    // Rotate under the user's token lock. A just-rotated token replayed once
    // inside the grace window gets its existing successor re-signed (one
    // chain per session); any other replay revokes every refresh token of the
    // user (see `Database::exchange_refresh_token`).
    let new_jti = Uuid::new_v4().to_string();
    let new_expires_at = Utc::now()
        .checked_add_signed(Duration::days(REFRESH_TOKEN_EXPIRY_DAYS))
        .ok_or_else(|| {
        ApiError::Internal(anyhow::anyhow!("Failed to calculate token expiry"))
    })?;
    let outcome = state
        .db
        .exchange_refresh_token(
            &old_jti,
            user.id,
            &new_jti,
            new_expires_at,
            crate::database::REFRESH_REUSE_GRACE_SECS,
        )
        .await;
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => return refresh_exchange_failed(error),
    };
    let (jti, expires_at) = match outcome {
        RefreshExchange::Rotated { jti, expires_at } => (jti, expires_at),
        RefreshExchange::GraceReissue { jti, expires_at } => {
            tracing::info!("Refresh token replayed inside its grace window: jti={}", old_jti);
            (jti, expires_at)
        }
        RefreshExchange::ReuseDetected { report } => {
            tracing::warn!(
                "Refresh token reuse detected; all refresh tokens of user {} revoked: jti={}",
                user.id,
                old_jti
            );
            if report {
                record_refresh_reuse(&state, &headers, user.id, &old_jti).await;
            }
            return Err(ApiError::AuthRequired);
        }
        RefreshExchange::Rejected => {
            tracing::warn!("Attempt to use revoked refresh token: jti={}", old_jti);
            return Err(ApiError::InvalidRequest("Refresh token has been revoked".to_string()));
        }
    };
    let token_pair = create_token_pair_for_jti(
        &user.id.to_string(),
        &state.config.jwt_secret,
        &jti,
        expires_at.timestamp(),
    )
    .map_err(ApiError::Internal)?;

    let issued_access_token = token_pair.access_token.clone();
    let issued_refresh_token = token_pair.refresh_token.clone();
    Ok(with_session_cookie(
        Json(RefreshTokenResponse {
            access_token: token_pair.access_token,
            refresh_token: token_pair.refresh_token,
            access_token_expires_at: token_pair.access_token_expires_at,
            refresh_token_expires_at: token_pair.refresh_token_expires_at,
        }),
        &issued_access_token,
        &issued_refresh_token,
        token_pair.access_token_expires_at,
    )
    .into_response())
}

/// The token revocations a logout needs; `Database` in production, a fake in
/// tests that forces a failure.
pub(crate) trait RefreshRevoker {
    async fn revoke_token(&self, jti: &str, reason: &str) -> anyhow::Result<()>;
    async fn revoke_refresh_family(
        &self,
        jti: &str,
        user_id: Uuid,
        reason: &str,
    ) -> anyhow::Result<u64>;
    async fn revoke_all_user_tokens(&self, user_id: Uuid, reason: &str) -> anyhow::Result<u64>;
}

impl RefreshRevoker for crate::database::Database {
    async fn revoke_token(&self, jti: &str, reason: &str) -> anyhow::Result<()> {
        crate::database::Database::revoke_token(self, jti, reason).await
    }
    async fn revoke_refresh_family(
        &self,
        jti: &str,
        user_id: Uuid,
        reason: &str,
    ) -> anyhow::Result<u64> {
        crate::database::Database::revoke_refresh_family(self, jti, user_id, reason).await
    }
    async fn revoke_all_user_tokens(&self, user_id: Uuid, reason: &str) -> anyhow::Result<u64> {
        crate::database::Database::revoke_all_user_tokens(self, user_id, reason).await
    }
}

/// End the logging-out session: revoke every active token of its family, so
/// neither the current token nor a successor a grace replay could re-issue
/// survives, while the user's other devices stay signed in. Fails closed: if
/// that fails, every refresh token of the user is revoked instead, and if
/// that fails too the logout is reported as failed.
pub(crate) async fn end_refresh_session(
    db: &impl RefreshRevoker,
    jti: &str,
    user_id: Option<Uuid>,
) -> anyhow::Result<()> {
    let Some(user_id) = user_id else {
        return db.revoke_token(jti, "logout").await;
    };
    match db.revoke_refresh_family(jti, user_id, "logout").await {
        Ok(_) => Ok(()),
        Err(error) => {
            tracing::warn!(
                "Logout could not revoke its session, revoking every refresh token instead: {}",
                error
            );
            db.revoke_all_user_tokens(user_id, "logout_fallback").await?;
            Ok(())
        }
    }
}

/// The logout response. The auth cookies are expired on success AND on
/// failure: a failed logout that left them set would sign the user straight
/// back in on the next reload.
fn logout_response(result: Result<(), ApiError>) -> axum::response::Response {
    use axum::response::IntoResponse;
    let pair =
        |value: String| axum::http::HeaderValue::from_str(&value).expect("cookie value is ASCII");
    let cleared = clear_auth_cookies();
    // AppendHeaders so both expiring Set-Cookie headers are sent.
    let headers = axum::response::AppendHeaders([
        (axum::http::header::SET_COOKIE, pair(cleared[0].clone())),
        (axum::http::header::SET_COOKIE, pair(cleared[1].clone())),
    ]);
    match result {
        Ok(()) => (headers, Json(serde_json::json!({ "success": true }))).into_response(),
        Err(error) => (headers, error.into_response()).into_response(),
    }
}

/// Log the browser session out.
///
/// Expires both auth cookies and, when the refresh cookie is present and
/// valid, revokes its session server-side so a copied cookie cannot outlive
/// the logout. Idempotent: logging out without cookies still succeeds.
pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> axum::response::Response {
    let mut result = Ok(());
    if let Some(refresh_token) = cookie_value(&headers, REFRESH_COOKIE) {
        match verify_refresh_token(&refresh_token, &state.config.jwt_secret) {
            Ok((claims, jti)) => {
                let user_id = Uuid::parse_str(&claims.sub).ok();
                result = end_refresh_session(&state.db, &jti, user_id).await.map_err(|e| {
                    tracing::error!("Logout could not revoke the session's refresh tokens: {}", e);
                    ApiError::Internal(e)
                });
            }
            Err(e) => {
                tracing::debug!("Logout with invalid/expired refresh cookie: {}", e);
            }
        }
    }
    logout_response(result)
}

// Password reset handlers (moved here to avoid axum version conflicts)

#[derive(Debug, Deserialize)]
pub struct PasswordResetRequest {
    pub email: String,
}

#[derive(Debug, Serialize)]
pub struct PasswordResetRequestResponse {
    pub success: bool,
    pub message: String,
}

/// Request password reset (sends email with reset token)
pub async fn request_password_reset(
    State(state): State<AppState>,
    Json(request): Json<PasswordResetRequest>,
) -> ApiResult<Json<PasswordResetRequestResponse>> {
    // Find user by email
    let user = match state.store.find_user_by_email(&request.email).await? {
        Some(user) => user,
        None => {
            // Don't reveal if email exists or not (security best practice)
            return Ok(Json(PasswordResetRequestResponse {
                success: true,
                message:
                    "If an account with that email exists, a password reset link has been sent."
                        .to_string(),
            }));
        }
    };

    // Create password reset token (reusing VerificationToken model).
    // Token expires in 1 hour instead of the default 24.
    let reset_token = state.store.create_verification_token(user.id).await?;
    state.store.set_verification_token_expiry_hours(reset_token.id, 1).await?;

    // Send password reset email (non-blocking)
    let email_service = match EmailService::from_env() {
        Ok(service) => service,
        Err(e) => {
            tracing::warn!("Failed to create email service: {}", e);
            return Ok(Json(PasswordResetRequestResponse {
                success: true,
                message:
                    "If an account with that email exists, a password reset link has been sent."
                        .to_string(),
            }));
        }
    };
    let reset_email = EmailService::generate_password_reset_email(
        &user.username,
        &user.email,
        &reset_token.token,
    );

    tokio::spawn(async move {
        if let Err(e) = email_service.send(reset_email).await {
            tracing::warn!("Failed to send password reset email: {}", e);
        }
    });

    tracing::info!("Password reset requested: user_id={}, email={}", user.id, user.email);

    Ok(Json(PasswordResetRequestResponse {
        success: true,
        message: "If an account with that email exists, a password reset link has been sent."
            .to_string(),
    }))
}

#[derive(Debug, Deserialize)]
pub struct PasswordResetConfirmRequest {
    pub token: String,
    pub new_password: String,
}

#[derive(Debug, Serialize)]
pub struct PasswordResetConfirmResponse {
    pub success: bool,
    pub message: String,
}

/// Confirm password reset (with token and new password)
pub async fn confirm_password_reset(
    State(state): State<AppState>,
    Json(request): Json<PasswordResetConfirmRequest>,
) -> ApiResult<Json<PasswordResetConfirmResponse>> {
    // Validate password
    if request.new_password.len() < 8 {
        return Err(ApiError::InvalidRequest("Password must be at least 8 characters".to_string()));
    }

    // Find token
    let reset_token = state
        .store
        .find_verification_token_by_token(&request.token)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Invalid or expired reset token".to_string()))?;

    // Check if token is valid (not expired and not used)
    if !reset_token.is_valid() {
        return Err(ApiError::InvalidRequest(
            "Reset token has expired or already been used".to_string(),
        ));
    }

    // Get user
    let user = state
        .store
        .find_user_by_id(reset_token.user_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("User not found".to_string()))?;

    // Hash new password
    let password_hash = hash_password(&request.new_password).map_err(ApiError::Internal)?;

    // Update user password
    state.store.update_user_password_hash(user.id, &password_hash).await?;

    // Revoke all existing refresh tokens for security (password changed)
    let revoked_count =
        state.db.revoke_all_user_tokens(user.id, "password_reset").await.map_err(|e| {
            tracing::warn!("Failed to revoke user tokens on password reset: {}", e);
            ApiError::Internal(e)
        })?;

    tracing::info!(
        "Revoked {} refresh tokens for user {} on password reset",
        revoked_count,
        user.id
    );

    // Mark token as used
    state.store.mark_verification_token_used(reset_token.id).await?;

    tracing::info!("Password reset completed: user_id={}, email={}", user.id, user.email);

    Ok(Json(PasswordResetConfirmResponse {
        success: true,
        message: "Password has been reset successfully. You can now log in with your new password."
            .to_string(),
    }))
}

/// Verify token response
#[derive(Debug, Serialize)]
pub struct VerifyTokenResponse {
    pub valid: bool,
    pub user_id: String,
    pub username: String,
    pub email: String,
}

/// Verify that the current JWT is valid (GET /api/v1/auth/verify)
pub async fn verify_token(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
) -> ApiResult<Json<VerifyTokenResponse>> {
    let user = state
        .store
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("User not found".to_string()))?;

    Ok(Json(VerifyTokenResponse {
        valid: true,
        user_id: user.id.to_string(),
        username: user.username,
        email: user.email,
    }))
}

/// User info response
#[derive(Debug, Serialize)]
pub struct MeResponse {
    pub user_id: String,
    pub username: String,
    pub email: String,
    pub is_verified: bool,
    pub is_admin: bool,
    pub two_factor_enabled: bool,
    pub email_notifications: bool,
    pub security_alerts: bool,
    pub preferences: serde_json::Value,
    pub created_at: DateTime<Utc>,
}

/// Get current user info (GET /api/v1/auth/me)
pub async fn me(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
) -> ApiResult<Json<MeResponse>> {
    let user = state
        .store
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("User not found".to_string()))?;

    Ok(Json(MeResponse {
        user_id: user.id.to_string(),
        username: user.username,
        email: user.email,
        is_verified: user.is_verified,
        is_admin: user.is_admin,
        two_factor_enabled: user.two_factor_enabled,
        email_notifications: user.email_notifications,
        security_alerts: user.security_alerts,
        preferences: user.preferences,
        created_at: user.created_at,
    }))
}

#[derive(Debug, Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

#[derive(Debug, Serialize)]
pub struct ChangePasswordResponse {
    pub success: bool,
    pub message: String,
}

/// Change password for the authenticated user.
///
/// Verifies the user's current password, stores the new hash, revokes any
/// outstanding refresh tokens (so other sessions are cut off), and — when
/// the user has opted in to security alerts — sends a notification email.
pub async fn change_password(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Json(request): Json<ChangePasswordRequest>,
) -> ApiResult<Json<ChangePasswordResponse>> {
    if request.new_password.len() < 8 {
        return Err(ApiError::InvalidRequest("Password must be at least 8 characters".to_string()));
    }
    if request.new_password == request.current_password {
        return Err(ApiError::InvalidRequest(
            "New password must differ from the current password".to_string(),
        ));
    }

    let user = state
        .store
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("User not found".to_string()))?;

    if !verify_password(&request.current_password, &user.password_hash)
        .map_err(ApiError::Internal)?
    {
        return Err(ApiError::InvalidRequest("Current password is incorrect".to_string()));
    }

    let password_hash = hash_password(&request.new_password).map_err(ApiError::Internal)?;
    state.store.update_user_password_hash(user.id, &password_hash).await?;

    let revoked_count = state
        .db
        .revoke_all_user_tokens(user.id, "password_changed")
        .await
        .map_err(|e| {
            tracing::warn!("Failed to revoke user tokens on password change: {}", e);
            ApiError::Internal(e)
        })?;
    tracing::info!(
        "Password changed: user_id={}, revoked {} refresh tokens",
        user.id,
        revoked_count
    );

    // Audit the password change with the existing PasswordChanged type (#873).
    let org_id = audit_org_for_user(&state, user.id).await;
    state
        .store
        .record_audit_event(
            org_id,
            Some(user.id),
            AuditEventType::PasswordChanged,
            "Password changed".to_string(),
            Some(serde_json::json!({
                "revoked_sessions": revoked_count,
            })),
            audit_source_ip(&headers).as_deref(),
            None,
        )
        .await;

    // Best-effort security-alert email. Never fails the request.
    if user.security_alerts {
        if let Ok(email_service) = EmailService::from_env() {
            let msg = EmailService::generate_security_alert_email(
                &user.username,
                &user.email,
                "Your password was changed",
                "If you did not perform this change, reset your password immediately and contact support.",
            );
            if let Err(e) = email_service.send(msg).await {
                tracing::warn!("Failed to send password-change security alert: {}", e);
            }
        }
    }

    Ok(Json(ChangePasswordResponse {
        success: true,
        message: "Password changed successfully. Other sessions have been signed out.".to_string(),
    }))
}

#[cfg(test)]
mod logout_revocation_tests {
    use super::*;
    use std::sync::Mutex;

    /// Records each call; `fail` names the steps that return an error.
    #[derive(Default)]
    struct FakeRevoker {
        fail: Vec<&'static str>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeRevoker {
        fn failing(steps: &[&'static str]) -> Self {
            Self {
                fail: steps.to_vec(),
                ..Self::default()
            }
        }
        fn step(&self, name: &'static str, detail: String) -> anyhow::Result<()> {
            self.calls.lock().unwrap().push(format!("{name}:{detail}"));
            if self.fail.contains(&name) {
                anyhow::bail!("forced {name} failure");
            }
            Ok(())
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl RefreshRevoker for FakeRevoker {
        async fn revoke_token(&self, jti: &str, reason: &str) -> anyhow::Result<()> {
            self.step("revoke_token", format!("{jti}:{reason}"))
        }
        async fn revoke_refresh_family(
            &self,
            jti: &str,
            user_id: Uuid,
            reason: &str,
        ) -> anyhow::Result<u64> {
            self.step("revoke_family", format!("{jti}:{user_id}:{reason}")).map(|()| 1)
        }
        async fn revoke_all_user_tokens(&self, user_id: Uuid, reason: &str) -> anyhow::Result<u64> {
            self.step("revoke_all", format!("{user_id}:{reason}")).map(|()| 3)
        }
    }

    #[tokio::test]
    async fn a_clean_logout_revokes_only_its_own_session_family() {
        let user = Uuid::new_v4();
        let db = FakeRevoker::default();
        end_refresh_session(&db, "jti-1", Some(user)).await.unwrap();
        assert_eq!(db.calls(), vec![format!("revoke_family:jti-1:{user}:logout")]);
    }

    #[tokio::test]
    async fn a_failed_family_revoke_falls_back_to_revoking_every_refresh_token() {
        let user = Uuid::new_v4();
        let db = FakeRevoker::failing(&["revoke_family"]);
        end_refresh_session(&db, "jti-1", Some(user)).await.unwrap();
        assert_eq!(db.calls().last().unwrap(), &format!("revoke_all:{user}:logout_fallback"));
    }

    #[tokio::test]
    async fn logout_reports_failure_when_the_fallback_fails_too() {
        let user = Uuid::new_v4();
        let db = FakeRevoker::failing(&["revoke_family", "revoke_all"]);
        assert!(end_refresh_session(&db, "jti-1", Some(user)).await.is_err());
    }

    #[tokio::test]
    async fn logout_without_a_user_revokes_the_token_and_reports_its_failure() {
        let db = FakeRevoker::default();
        end_refresh_session(&db, "jti-1", None).await.unwrap();
        assert_eq!(db.calls(), vec!["revoke_token:jti-1:logout".to_string()]);
        let failing = FakeRevoker::failing(&["revoke_token"]);
        assert!(end_refresh_session(&failing, "jti-1", None).await.is_err());
    }

    fn expired_cookies(response: &axum::response::Response) -> Vec<String> {
        response
            .headers()
            .get_all(axum::http::header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .filter(|v| v.contains("Max-Age=0"))
            .collect()
    }

    #[test]
    fn a_failed_logout_still_expires_both_auth_cookies() {
        let failed = logout_response(Err(ApiError::Internal(anyhow::anyhow!("db down"))));
        assert_eq!(failed.status(), axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        let cookies = expired_cookies(&failed);
        assert_eq!(cookies.len(), 2, "{cookies:?}");
        assert!(cookies.iter().any(|c| c.starts_with(&format!("{REFRESH_COOKIE}="))));

        let ok = logout_response(Ok(()));
        assert_eq!(ok.status(), axum::http::StatusCode::OK);
        assert_eq!(expired_cookies(&ok).len(), 2);
    }

    #[test]
    fn a_reuse_is_recorded_as_a_high_severity_takeover_attempt() {
        let (activity, severity, _, metadata) = refresh_reuse_event("jti-9");
        assert_eq!(activity, crate::models::SuspiciousActivityType::AccountTakeoverAttempt);
        assert_eq!(severity, "high");
        assert_eq!(metadata["event"], "refresh_token_reuse");
        assert_eq!(metadata["jti"], "jti-9");
    }
}
