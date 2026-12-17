//! Changing the signed-in user's email address, verified end to end (#1904).
//!
//! The email address is where password-reset links go. `PATCH /users/me`
//! used to rewrite it on the strength of a session alone, so a stolen session
//! could move the address and then take the account over with a password
//! reset. The change is a request that has to be confirmed now:
//!
//! 1. `POST /api/v1/auth/email/change` (signed in). The user gives their
//!    current password and the new address. Nothing on the account changes
//!    yet: the address is stored as a pending request with the hash of a
//!    single-use token, and that token is mailed to the NEW address. The
//!    CURRENT address is told a change was requested, without a token.
//! 2. `POST /api/v1/auth/email/change/confirm` (public: the link carries the
//!    token, and it is opened from another inbox, often on another device).
//!    Checks again that the address is free, moves the account to it, marks
//!    it verified, and consumes the request, all in one transaction. The
//!    previous address is told the change completed, without a token.
//!
//! A password that does not verify ends the request, whatever else is true.
//! An account without a MockForge password (created by an identity provider)
//! is rejected with a message that says where its address is managed: the
//! codebase has no "recently authenticated" marker to accept in place of a
//! password, so there is nothing safer to do.
//!
//! The logic lives in functions that take a [`RegistryStore`] and a
//! [`Mailer`], so it runs against any store backend with a mailer that
//! records what it was asked to send. The handlers below are thin.

use async_trait::async_trait;
use axum::{extract::State, http::HeaderMap, Json};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use validator::ValidateEmail;

use crate::{
    audit_entries::{self, AuditEntry},
    auth::verify_password,
    email::{EmailMessage, EmailService},
    error::{ApiError, ApiResult, StoreResult},
    handlers::auth::{audit_org_for_user, audit_source_ip},
    middleware::AuthUser,
    models::{AuditEventType, EmailChangeOutcome, EmailChangeRequest, User},
    store::RegistryStore,
    AppState,
};

/// Said when a request is registered but its confirmation mail could not be
/// sent. The request stays pending, so resending is the way forward.
pub const MAIL_NOT_SENT_MESSAGE: &str = "We couldn't send the confirmation email right now. Please try again in a few minutes or contact support.";

/// The answer to any confirmation link that cannot be used: unknown, already
/// used, replaced by a newer request, or expired. One message for all four,
/// so the endpoint says nothing about which is which.
pub const INVALID_LINK_MESSAGE: &str = "Invalid or expired confirmation link";

// ---------------------------------------------------------------------------
// Pluggable collaborators
// ---------------------------------------------------------------------------

/// Sends transactional mail. [`EmailService`] is the production one; tests
/// record what would have been sent.
#[async_trait]
pub trait Mailer: Send + Sync {
    /// Whether a real provider is configured.
    fn is_configured(&self) -> bool;
    /// Send one message.
    async fn send(&self, message: EmailMessage) -> anyhow::Result<()>;
}

#[async_trait]
impl Mailer for EmailService {
    fn is_configured(&self) -> bool {
        EmailService::is_configured(self)
    }

    async fn send(&self, message: EmailMessage) -> anyhow::Result<()> {
        EmailService::send(self, message).await
    }
}

/// How an account may be signed into without a MockForge password.
///
/// These lookups never decide anything on their own: they run only after the
/// password failed, to tell a user without a password where their address is
/// managed instead of only saying "wrong password".
#[async_trait]
pub trait ExternalSignIn: Send + Sync {
    /// `"github"` or `"google"` when a social login is the account's sign-in.
    async fn social_provider(&self, user_id: Uuid) -> StoreResult<Option<String>>;

    /// The domain of `email` when an enabled SSO configuration of some
    /// organization routes it.
    async fn sso_domain(&self, email: &str) -> StoreResult<Option<String>>;
}

/// [`ExternalSignIn`] answered from the registry store.
pub struct StoreExternalSignIn<'a>(pub &'a dyn RegistryStore);

#[async_trait]
impl ExternalSignIn for StoreExternalSignIn<'_> {
    async fn social_provider(&self, user_id: Uuid) -> StoreResult<Option<String>> {
        self.0.find_user_auth_provider(user_id).await
    }

    async fn sso_domain(&self, email: &str) -> StoreResult<Option<String>> {
        let Some(domain) = crate::sso_domain::domain_of_email(email) else {
            return Ok(None);
        };
        Ok(self.0.find_sso_config_by_email_domain(&domain).await?.map(|_| domain))
    }
}

/// What the flow needs from its surroundings.
pub struct EmailChangeDeps<'a> {
    pub store: &'a dyn RegistryStore,
    pub mailer: &'a dyn Mailer,
    pub external_sign_in: &'a dyn ExternalSignIn,
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct RequestEmailChangeRequest {
    /// The address the account should move to.
    pub new_email: String,
    /// The account's current MockForge password. Absent counts as empty, so
    /// a missing password is answered with a message and not a parse error.
    #[serde(default)]
    pub current_password: String,
}

/// A change that was asked for and not yet confirmed or withdrawn.
#[derive(Debug, Clone, Serialize)]
pub struct PendingEmailChange {
    pub new_email: String,
    pub expires_at: DateTime<Utc>,
}

impl From<&EmailChangeRequest> for PendingEmailChange {
    fn from(request: &EmailChangeRequest) -> Self {
        Self {
            new_email: request.new_email.clone(),
            expires_at: request.expires_at,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct EmailChangeResponse {
    /// Whether the confirmation mail went out. `false` with a pending change
    /// means the request is registered and "resend" is the way forward.
    pub success: bool,
    pub message: String,
    pub pending: PendingEmailChange,
}

#[derive(Debug, Serialize)]
pub struct EmailChangeStatus {
    /// `None` when nothing is pending, including when a request expired.
    pub pending: Option<PendingEmailChange>,
}

#[derive(Debug, Deserialize)]
pub struct ConfirmEmailChangeRequest {
    pub token: String,
}

#[derive(Debug, Serialize)]
pub struct ConfirmEmailChangeResponse {
    pub success: bool,
    pub message: String,
    /// The account's address now.
    pub email: String,
}

#[derive(Debug, Serialize)]
pub struct CancelEmailChangeResponse {
    pub success: bool,
    /// Whether there was a pending change to withdraw.
    pub cancelled: bool,
    pub message: String,
}

// ---------------------------------------------------------------------------
// The flow
// ---------------------------------------------------------------------------

/// A registered request: the account as it still is, the pending change, and
/// whether the confirmation mail went out.
#[derive(Debug)]
pub struct EmailChangeRequested {
    pub user: User,
    pub pending: PendingEmailChange,
    pub delivered: bool,
}

/// A completed change. `user` is the account as it was before the swap, so
/// `user.email` is the address it left.
#[derive(Debug)]
pub struct ConfirmedEmailChange {
    pub user: User,
    pub new_email: String,
}

/// Ask to move the signed-in user's account to `new_email`.
pub async fn request(
    deps: &EmailChangeDeps<'_>,
    user_id: Uuid,
    new_email: &str,
    current_password: &str,
) -> ApiResult<EmailChangeRequested> {
    let user = load_user(deps.store, user_id).await?;
    let new_email = normalize_new_email(new_email)?;
    if new_email == user.email.trim().to_lowercase() {
        return Err(ApiError::InvalidRequest(
            "New email address must be different from your current email".to_string(),
        ));
    }

    // The password is the gate. Everything below only happens once it
    // verified, so a stolen session gets nothing from this endpoint.
    verify_current_password(deps, &user, current_password).await?;

    if let Some(owner) = deps.store.find_user_by_email(&new_email).await? {
        if owner.id != user.id {
            return Err(ApiError::InvalidRequest("Email is already in use".to_string()));
        }
    }

    let (request, raw_token) = register_request(deps, &user, new_email).await?;
    let delivered = deliver_confirmation(deps, &user, &request, &raw_token).await;

    // Whoever reads the current inbox should learn that the account is about
    // to leave it, most of all when they are not the one who asked.
    notify_previous_address(
        deps,
        EmailService::generate_email_change_requested_email(
            &user.username,
            &user.email,
            &request.new_email,
        ),
    )
    .await;

    Ok(EmailChangeRequested {
        user,
        pending: PendingEmailChange::from(&request),
        delivered,
    })
}

/// The user's pending change, or `None` when there is none that can still be
/// confirmed.
pub async fn pending(
    store: &dyn RegistryStore,
    user_id: Uuid,
) -> ApiResult<Option<PendingEmailChange>> {
    Ok(live_request(store, user_id).await?.as_ref().map(PendingEmailChange::from))
}

/// Mail a fresh confirmation link for the user's pending change.
pub async fn resend(deps: &EmailChangeDeps<'_>, user_id: Uuid) -> ApiResult<EmailChangeRequested> {
    let user = load_user(deps.store, user_id).await?;
    let Some(current) = live_request(deps.store, user_id).await? else {
        return Err(ApiError::InvalidRequest("No pending email change".to_string()));
    };

    // The address may have been taken since the request was made. Such a
    // request can never be confirmed, so it is withdrawn here rather than
    // left to fail at the link.
    if address_taken_by_someone_else(deps.store, &user, &current.new_email).await? {
        deps.store.cancel_email_change(user_id).await?;
        return Err(address_taken());
    }

    let (request, raw_token) = register_request(deps, &user, current.new_email).await?;
    let delivered = deliver_confirmation(deps, &user, &request, &raw_token).await;
    Ok(EmailChangeRequested {
        user,
        pending: PendingEmailChange::from(&request),
        delivered,
    })
}

/// Withdraw the user's pending change. Returns whether there was one.
pub async fn cancel(store: &dyn RegistryStore, user_id: Uuid) -> ApiResult<(User, bool)> {
    let user = load_user(store, user_id).await?;
    let cancelled = store.cancel_email_change(user_id).await?;
    Ok((user, cancelled))
}

/// Complete the change that `raw_token` was mailed for.
pub async fn confirm(
    deps: &EmailChangeDeps<'_>,
    raw_token: &str,
) -> ApiResult<ConfirmedEmailChange> {
    let token_hash = EmailChangeRequest::hash_token(raw_token);
    let Some(request) = deps.store.find_email_change_request_by_token(&token_hash).await? else {
        return Err(invalid_link());
    };
    let Some(user) = deps.store.find_user_by_id(request.user_id).await? else {
        return Err(invalid_link());
    };

    // The store re-checks, under a row lock, that this token is still the
    // user's unexpired request, and that no other account owns the address:
    // the unique index on `users.email` is the check, so it holds even
    // against a registration that lands in the same instant.
    match deps
        .store
        .confirm_email_change(user.id, &token_hash, &request.new_email)
        .await?
    {
        EmailChangeOutcome::Confirmed => {}
        EmailChangeOutcome::Stale => return Err(invalid_link()),
        EmailChangeOutcome::AddressTaken => return Err(address_taken()),
        EmailChangeOutcome::VerificationRefused => {
            return Err(ApiError::InvalidRequest(
                "This email address can't be verified for your account. Contact support."
                    .to_string(),
            ));
        }
    }

    // The previous inbox no longer receives password resets for the account.
    // Say so, most of all when the person reading it is not the one who
    // moved it.
    notify_previous_address(
        deps,
        EmailService::generate_email_change_completed_email(
            &user.username,
            &user.email,
            &request.new_email,
        ),
    )
    .await;

    Ok(ConfirmedEmailChange {
        user,
        new_email: request.new_email,
    })
}

// ---------------------------------------------------------------------------
// Steps
// ---------------------------------------------------------------------------

async fn load_user(store: &dyn RegistryStore, user_id: Uuid) -> ApiResult<User> {
    store
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("User not found".to_string()))
}

/// Trim, lower-case and validate an address asked for.
fn normalize_new_email(raw: &str) -> ApiResult<String> {
    let email = raw.trim().to_lowercase();
    if email.is_empty() || email.len() > 255 || !email.validate_email() {
        return Err(ApiError::InvalidRequest("Email address is not valid".to_string()));
    }
    Ok(email)
}

/// Reject unless `current_password` is the account's password.
async fn verify_current_password(
    deps: &EmailChangeDeps<'_>,
    user: &User,
    current_password: &str,
) -> ApiResult<()> {
    if current_password.is_empty() {
        return Err(ApiError::InvalidRequest("Current password is required".to_string()));
    }
    let matches =
        verify_password(current_password, &user.password_hash).map_err(ApiError::Internal)?;
    if matches {
        return Ok(());
    }
    Err(ApiError::InvalidRequest(password_rejection(deps.external_sign_in, user).await))
}

/// The message for a password that did not verify.
///
/// It always says the password is wrong, which is true whether the account
/// has a password or not. When the account can also be signed into through
/// an identity provider, it adds where that kind of account changes its
/// address. The lookups only word the rejection: if either fails, the plain
/// message is used and the request is still refused.
async fn password_rejection(external: &dyn ExternalSignIn, user: &User) -> String {
    const WRONG: &str = "Current password is incorrect.";
    let social = external.social_provider(user.id).await.ok().flatten();
    let provider = match social.as_deref() {
        Some("github") => Some("GitHub"),
        Some("google") => Some("Google"),
        // Any other recorded provider is named generically rather than echoed.
        Some(_) => return format!("{WRONG} If you sign in with your identity provider, your account has no MockForge password: change the email address with your identity provider instead."),
        None => None,
    };
    if let Some(provider) = provider {
        return format!(
            "{WRONG} If you sign in with {provider}, your account has no MockForge password: change the email address with {provider} instead."
        );
    }
    match external.sso_domain(&user.email).await.ok().flatten() {
        Some(_) => format!("{WRONG} If you sign in through your organization's SSO, your account has no MockForge password: change the email address with your identity provider instead."),
        None => WRONG.to_string(),
    }
}

async fn address_taken_by_someone_else(
    store: &dyn RegistryStore,
    user: &User,
    new_email: &str,
) -> ApiResult<bool> {
    Ok(store
        .find_user_by_email(new_email)
        .await?
        .is_some_and(|owner| owner.id != user.id))
}

fn address_taken() -> ApiError {
    ApiError::InvalidRequest(
        "That email address is now in use by another account. Start a new change with a different address.".to_string(),
    )
}

fn invalid_link() -> ApiError {
    ApiError::InvalidRequest(INVALID_LINK_MESSAGE.to_string())
}

/// Store `new_email` as the user's pending change, replacing any earlier one,
/// and return it together with its raw token.
async fn register_request(
    deps: &EmailChangeDeps<'_>,
    user: &User,
    new_email: String,
) -> ApiResult<(EmailChangeRequest, String)> {
    let raw_token = EmailChangeRequest::generate_token();
    let request = EmailChangeRequest::new(user.id, &new_email, &raw_token, Utc::now());
    deps.store.set_email_change_request(&request).await?;
    Ok((request, raw_token))
}

/// The user's pending change if it can still be confirmed.
async fn live_request(
    store: &dyn RegistryStore,
    user_id: Uuid,
) -> StoreResult<Option<EmailChangeRequest>> {
    let now = Utc::now();
    Ok(store
        .find_email_change_request(user_id)
        .await?
        .filter(|request| request.is_live_at(now)))
}

/// Mail the confirmation link to the new address. Returns whether it went
/// out. The raw token is used here and then dropped: it is not stored.
async fn deliver_confirmation(
    deps: &EmailChangeDeps<'_>,
    user: &User,
    request: &EmailChangeRequest,
    raw_token: &str,
) -> bool {
    if !deps.mailer.is_configured() {
        tracing::warn!(
            user_id = %user.id,
            "Email change requested, but no email provider is configured"
        );
        return false;
    }
    let mail = EmailService::generate_email_change_confirmation_email(
        &user.username,
        &request.new_email,
        raw_token,
    );
    match deps.mailer.send(mail).await {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                user_id = %user.id,
                "Failed to send the email change confirmation: {}",
                error
            );
            false
        }
    }
}

/// Best effort: the current or previous inbox is told what is happening to
/// the account, and a failed notice never fails or undoes the step.
async fn notify_previous_address(deps: &EmailChangeDeps<'_>, mail: EmailMessage) {
    if !deps.mailer.is_configured() {
        return;
    }
    if let Err(error) = deps.mailer.send(mail).await {
        tracing::warn!("Failed to send an email change notice: {}", error);
    }
}

async fn audit(
    state: &AppState,
    user: &User,
    event: AuditEventType,
    entry: AuditEntry,
    headers: &HeaderMap,
) {
    let org_id = audit_org_for_user(state, user.id).await;
    state
        .store
        .record_audit_event(
            org_id,
            Some(user.id),
            event,
            entry.description,
            entry.metadata,
            audit_source_ip(headers).as_deref(),
            None,
        )
        .await;
}

fn mailer() -> ApiResult<EmailService> {
    EmailService::from_env().map_err(|error| {
        ApiError::Internal(anyhow::anyhow!("Failed to create email service: {}", error))
    })
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// `POST /api/v1/auth/email/change`: ask to change the signed-in user's
/// email address.
///
/// The account does not change yet. `200` with `success: false` means the
/// request is registered but the confirmation mail could not be sent; the
/// pending change is in the response and `POST .../resend` tries again.
pub async fn request_email_change(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Json(body): Json<RequestEmailChangeRequest>,
) -> ApiResult<Json<EmailChangeResponse>> {
    let mailer = mailer()?;
    let external_sign_in = StoreExternalSignIn(state.store.as_ref());
    let deps = EmailChangeDeps {
        store: state.store.as_ref(),
        mailer: &mailer,
        external_sign_in: &external_sign_in,
    };
    let outcome = request(&deps, user_id, &body.new_email, &body.current_password).await?;

    let entry = audit_entries::email_change_requested(&outcome.user);
    audit(&state, &outcome.user, AuditEventType::EmailChangeRequested, entry, &headers).await;

    let message = if outcome.delivered {
        format!(
            "We sent a confirmation link to {}. Check your new inbox to confirm the change.",
            outcome.pending.new_email
        )
    } else {
        MAIL_NOT_SENT_MESSAGE.to_string()
    };
    Ok(Json(EmailChangeResponse {
        success: outcome.delivered,
        message,
        pending: outcome.pending,
    }))
}

/// `GET /api/v1/auth/email/change`: the signed-in user's pending change.
pub async fn get_email_change(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
) -> ApiResult<Json<EmailChangeStatus>> {
    let pending = pending(state.store.as_ref(), user_id).await?;
    Ok(Json(EmailChangeStatus { pending }))
}

/// `POST /api/v1/auth/email/change/resend`: mail a fresh confirmation link
/// for the pending change. The link mailed before stops working.
pub async fn resend_email_change(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
) -> ApiResult<Json<EmailChangeResponse>> {
    let mailer = mailer()?;
    let external_sign_in = StoreExternalSignIn(state.store.as_ref());
    let deps = EmailChangeDeps {
        store: state.store.as_ref(),
        mailer: &mailer,
        external_sign_in: &external_sign_in,
    };
    let outcome = resend(&deps, user_id).await?;
    let message = if outcome.delivered {
        format!(
            "We sent a new confirmation link to {}. Check your new inbox to confirm the change.",
            outcome.pending.new_email
        )
    } else {
        MAIL_NOT_SENT_MESSAGE.to_string()
    };
    Ok(Json(EmailChangeResponse {
        success: outcome.delivered,
        message,
        pending: outcome.pending,
    }))
}

/// `DELETE /api/v1/auth/email/change`: withdraw the pending change. The
/// link that was mailed stops working.
pub async fn cancel_email_change(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
) -> ApiResult<Json<CancelEmailChangeResponse>> {
    let (user, cancelled) = cancel(state.store.as_ref(), user_id).await?;
    if cancelled {
        let entry = audit_entries::email_change_cancelled(&user);
        audit(&state, &user, AuditEventType::EmailChangeCancelled, entry, &headers).await;
    }
    Ok(Json(CancelEmailChangeResponse {
        success: true,
        cancelled,
        message: if cancelled {
            "The pending email change was cancelled.".to_string()
        } else {
            "There was no pending email change.".to_string()
        },
    }))
}

/// `POST /api/v1/auth/email/change/confirm`: complete a change with the
/// token from the confirmation link.
///
/// Public on purpose: the link is opened from the new inbox, where there is
/// no session. The token is the credential. It is a POST so that a mail
/// scanner or a preview pane fetching the link confirms nothing.
pub async fn confirm_email_change(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ConfirmEmailChangeRequest>,
) -> ApiResult<Json<ConfirmEmailChangeResponse>> {
    let mailer = mailer()?;
    let external_sign_in = StoreExternalSignIn(state.store.as_ref());
    let deps = EmailChangeDeps {
        store: state.store.as_ref(),
        mailer: &mailer,
        external_sign_in: &external_sign_in,
    };
    let outcome = confirm(&deps, &body.token).await?;

    let entry = audit_entries::email_change_completed(&outcome.user);
    audit(&state, &outcome.user, AuditEventType::EmailChanged, entry, &headers).await;

    Ok(Json(ConfirmEmailChangeResponse {
        success: true,
        message: format!("Your email address is now {}.", outcome.new_email),
        email: outcome.new_email,
    }))
}

#[cfg(test)]
mod tests;
