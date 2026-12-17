//! `/api/v1/users/me` — profile, preferences, and notification toggles
//! for the currently-authenticated user.
//!
//! The profile endpoint updates the username only. The email address is an
//! account-recovery identifier, so it has a flow of its own that proves the
//! password and the new inbox: `handlers::email_change` (#1904).

use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};

use crate::{
    error::{ApiError, ApiResult},
    middleware::AuthUser,
    AppState,
};

fn serialize_user(
    user: mockforge_registry_core::models::User,
    default_org_id: Option<uuid::Uuid>,
) -> UserResponse {
    UserResponse {
        user_id: user.id.to_string(),
        username: user.username,
        email: user.email,
        is_verified: user.is_verified,
        is_admin: user.is_admin,
        two_factor_enabled: user.two_factor_enabled,
        email_notifications: user.email_notifications,
        security_alerts: user.security_alerts,
        preferences: user.preferences,
        default_org_id: default_org_id.map(|id| id.to_string()),
        created_at: user.created_at,
        updated_at: user.updated_at,
    }
}

#[derive(Debug, Serialize)]
pub struct UserResponse {
    pub user_id: String,
    pub username: String,
    pub email: String,
    pub is_verified: bool,
    pub is_admin: bool,
    pub two_factor_enabled: bool,
    pub email_notifications: bool,
    pub security_alerts: bool,
    pub preferences: serde_json::Value,
    /// The org header-less requests resolve to: the newest owned org, else
    /// the first-joined membership. UI uses this to call org-scoped routes
    /// without an explicit selector. Null only for users with no orgs.
    #[serde(default)]
    pub default_org_id: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// The org `resolve_org_context` falls back to when no header is supplied,
/// so /me's `default_org_id` always matches the server's own pick. A
/// member-only user gets the org they joined first rather than `None`.
async fn find_default_org_id(state: &AppState, user_id: uuid::Uuid) -> Option<uuid::Uuid> {
    use mockforge_registry_core::models::Organization;
    Organization::find_default_for_user(state.db.pool(), user_id)
        .await
        .ok()
        .flatten()
        .map(|o| o.id)
}

/// `GET /api/v1/users/me`
pub async fn get_me(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
) -> ApiResult<Json<UserResponse>> {
    let user = state
        .store
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("User not found".to_string()))?;
    let default_org_id = find_default_org_id(&state, user_id).await;
    Ok(Json(serialize_user(user, default_org_id)))
}

#[derive(Debug, Deserialize)]
pub struct UpdateProfileRequest {
    pub username: Option<String>,
    /// Still accepted, so that a client which saves the whole profile keeps
    /// working, but it can no longer change anything.
    ///
    /// `PATCH` used to write this straight to the account, on the strength of
    /// a session alone. The address is where password-reset links go, so a
    /// stolen session could move it and then take the account over (#1904).
    /// An `email` equal to the current one is a no-op; one that differs is
    /// refused and nothing in the request is applied.
    pub email: Option<String>,
}

/// What a `PATCH /api/v1/users/me` that tries to change the email is told.
pub const EMAIL_CHANGE_MOVED_MESSAGE: &str = "The email address can't be changed through PATCH /api/v1/users/me. \
Use POST /api/v1/auth/email/change with {\"new_email\",\"current_password\"}, then open the link mailed to the new address.";

/// What `PATCH /api/v1/users/me` does, on any store backend.
///
/// Updates the username. An `email` in the body is ignored when it is the
/// current address (or blank) and refused when it is not, before anything is
/// written: the address changes only through the confirmed email-change flow
/// (`handlers::email_change`).
pub async fn update_profile(
    store: &dyn mockforge_registry_core::store::RegistryStore,
    user_id: uuid::Uuid,
    request: UpdateProfileRequest,
) -> ApiResult<mockforge_registry_core::models::User> {
    let username = request
        .username
        .as_deref()
        .map(str::trim)
        .filter(|username| !username.is_empty())
        .map(str::to_string);
    if username.is_none() && request.email.is_none() {
        return Err(ApiError::InvalidRequest(
            "At least one of `username` or `email` is required".to_string(),
        ));
    }

    let current = store
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("User not found".to_string()))?;
    if let Some(asked_for) = request.email.as_deref().map(str::trim) {
        if !asked_for.is_empty() && asked_for.to_lowercase() != current.email.trim().to_lowercase()
        {
            return Err(ApiError::InvalidRequest(EMAIL_CHANGE_MOVED_MESSAGE.to_string()));
        }
    }

    let Some(username) = username else {
        // Only an unchanged `email` was sent: nothing to write.
        return Ok(current);
    };
    if username.len() < 3 {
        return Err(ApiError::InvalidRequest("Username must be at least 3 characters".to_string()));
    }
    if let Some(existing) = store.find_user_by_username(&username).await? {
        if existing.id != user_id {
            return Err(ApiError::InvalidRequest("Username is already taken".to_string()));
        }
    }

    store.update_user_username(user_id, &username).await.map_err(|error| {
        // Two users can ask for the same name between the check above and
        // the write; the unique index is the last word.
        let taken = matches!(
            &error,
            crate::error::StoreError::Database(sqlx::Error::Database(database))
                if database.is_unique_violation()
        );
        if taken {
            ApiError::InvalidRequest("Username is already taken".to_string())
        } else {
            error.into()
        }
    })
}

/// `PATCH /api/v1/users/me`: update the username.
///
/// The email address is not changed here. It changes through
/// `POST /api/v1/auth/email/change`, which needs the current password and a
/// link mailed to the new address (#1904).
pub async fn update_me(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    Json(request): Json<UpdateProfileRequest>,
) -> ApiResult<Json<UserResponse>> {
    let updated = update_profile(state.store.as_ref(), user_id, request).await?;
    let default_org_id = find_default_org_id(&state, user_id).await;

    Ok(Json(serialize_user(updated, default_org_id)))
}

#[derive(Debug, Deserialize)]
pub struct UpdateNotificationsRequest {
    pub email_notifications: Option<bool>,
    pub security_alerts: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct NotificationsResponse {
    pub email_notifications: bool,
    pub security_alerts: bool,
}

/// `PATCH /api/v1/users/me/notifications` — update notification toggles.
pub async fn update_notifications(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    Json(request): Json<UpdateNotificationsRequest>,
) -> ApiResult<Json<NotificationsResponse>> {
    let user = state
        .store
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("User not found".to_string()))?;

    let email_notifications = request.email_notifications.unwrap_or(user.email_notifications);
    let security_alerts = request.security_alerts.unwrap_or(user.security_alerts);

    state
        .store
        .update_user_notification_prefs(user_id, email_notifications, security_alerts)
        .await?;

    Ok(Json(NotificationsResponse {
        email_notifications,
        security_alerts,
    }))
}

#[derive(Debug, Serialize)]
pub struct PreferencesResponse {
    pub preferences: serde_json::Value,
}

/// `GET /api/v1/users/me/preferences`
pub async fn get_preferences(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
) -> ApiResult<Json<PreferencesResponse>> {
    let user = state
        .store
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("User not found".to_string()))?;
    Ok(Json(PreferencesResponse {
        preferences: user.preferences,
    }))
}

#[derive(Debug, Deserialize)]
pub struct UpdatePreferencesRequest {
    /// Partial update — merged into the stored preferences blob at the top
    /// level. Nested objects are replaced, not deep-merged.
    pub preferences: serde_json::Value,
}

/// `PATCH /api/v1/users/me/preferences` — merge-update the preferences blob.
pub async fn update_preferences(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    Json(request): Json<UpdatePreferencesRequest>,
) -> ApiResult<Json<PreferencesResponse>> {
    let mut current = state
        .store
        .find_user_by_id(user_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("User not found".to_string()))?
        .preferences;

    if !current.is_object() {
        current = serde_json::Value::Object(serde_json::Map::new());
    }

    match request.preferences {
        serde_json::Value::Object(patch) => {
            if let Some(obj) = current.as_object_mut() {
                for (k, v) in patch {
                    obj.insert(k, v);
                }
            }
        }
        other => {
            // Non-object body overwrites the blob outright.
            current = other;
        }
    }

    state.store.update_user_preferences(user_id, &current).await?;
    Ok(Json(PreferencesResponse {
        preferences: current,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{RegistryStore, SqliteRegistryStore};

    const CURRENT: &str = "owner@example.com";
    const NEW: &str = "new-address@example.com";

    async fn fixture() -> (SqliteRegistryStore, mockforge_registry_core::models::User) {
        let store = SqliteRegistryStore::connect("sqlite::memory:").await.expect("in-memory store");
        let user = store
            .create_user("original_name", CURRENT, "fixture-hash")
            .await
            .expect("create account");
        (store, user)
    }

    fn patch(username: Option<&str>, email: Option<&str>) -> UpdateProfileRequest {
        UpdateProfileRequest {
            username: username.map(str::to_string),
            email: email.map(str::to_string),
        }
    }

    async fn stored(
        store: &SqliteRegistryStore,
        user: &mockforge_registry_core::models::User,
    ) -> mockforge_registry_core::models::User {
        store.find_user_by_id(user.id).await.unwrap().unwrap()
    }

    /// The body the UI used to send when only the name was edited.
    fn json(value: serde_json::Value) -> UpdateProfileRequest {
        serde_json::from_value(value).expect("the body still parses")
    }

    #[tokio::test]
    async fn a_username_only_patch_updates_the_username_and_nothing_else() {
        let (store, user) = fixture().await;

        let updated = update_profile(&store, user.id, patch(Some("  new_name  "), None))
            .await
            .expect("the username is accepted");

        assert_eq!(updated.username, "new_name");
        assert_eq!(updated.email, CURRENT);
        let stored = stored(&store, &user).await;
        assert_eq!(stored.username, "new_name");
        assert_eq!(stored.email, CURRENT);
        assert!(!stored.is_verified);
    }

    #[tokio::test]
    async fn the_whole_profile_body_a_client_already_sends_still_saves_the_username() {
        let (store, user) = fixture().await;

        // The shape ProfileSettings sent: every field, the email untouched.
        let updated = update_profile(
            &store,
            user.id,
            json(serde_json::json!({ "username": "new_name", "email": CURRENT })),
        )
        .await
        .expect("an unchanged email is not a change");

        assert_eq!(updated.username, "new_name");
        assert_eq!(updated.email, CURRENT);
    }

    #[tokio::test]
    async fn an_email_in_the_patch_body_cannot_change_the_address() {
        let (store, user) = fixture().await;

        // Alone, in any casing or padding, uppercase or blank-adjacent.
        for asked_for in [NEW, "  New-Address@Example.COM "] {
            let result = update_profile(&store, user.id, patch(None, Some(asked_for))).await;
            assert!(
                matches!(result, Err(ApiError::InvalidRequest(ref message)) if message == EMAIL_CHANGE_MOVED_MESSAGE),
                "{asked_for:?}: {result:?}"
            );
        }

        // Together with a username: the name is not applied either.
        let result = update_profile(&store, user.id, patch(Some("new_name"), Some(NEW))).await;
        assert!(
            matches!(result, Err(ApiError::InvalidRequest(ref message)) if message == EMAIL_CHANGE_MOVED_MESSAGE)
        );

        let stored = stored(&store, &user).await;
        assert_eq!(stored.email, CURRENT);
        assert_eq!(stored.username, "original_name");
        assert!(store.find_user_by_email(NEW).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn the_refusal_points_at_the_flow_that_does_change_the_address() {
        let (store, user) = fixture().await;

        let result = update_profile(&store, user.id, patch(None, Some(NEW))).await;

        let message = match result {
            Err(ApiError::InvalidRequest(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert_eq!(message, EMAIL_CHANGE_MOVED_MESSAGE);
        assert!(message.contains("POST /api/v1/auth/email/change"));
        assert!(message.contains("current_password"));
        // A refusal is not a silent detour: nothing was started either.
        assert!(store.find_email_change_request(user.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn an_unchanged_or_blank_email_in_the_body_changes_nothing() {
        let (store, user) = fixture().await;

        for same in [CURRENT, "  OWNER@Example.COM ", "", "   "] {
            let updated = update_profile(&store, user.id, patch(None, Some(same)))
                .await
                .expect("nothing is asked for");
            assert_eq!(updated.email, CURRENT);
            assert_eq!(updated.username, "original_name");
        }
        let stored = stored(&store, &user).await;
        assert_eq!(stored.email, CURRENT);
    }

    #[tokio::test]
    async fn an_empty_patch_is_refused() {
        let (store, user) = fixture().await;

        let result = update_profile(&store, user.id, patch(None, None)).await;

        match result {
            Err(ApiError::InvalidRequest(message)) => {
                assert!(message.contains("At least one of"), "{message}")
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_username_another_account_has_is_refused() {
        let (store, user) = fixture().await;
        let other = store
            .create_user("taken_name", "other@example.com", "fixture-hash")
            .await
            .unwrap();

        let result = update_profile(&store, user.id, patch(Some("taken_name"), None)).await;

        match result {
            Err(ApiError::InvalidRequest(message)) => {
                assert_eq!(message, "Username is already taken")
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(stored(&store, &user).await.username, "original_name");
        assert_eq!(stored(&store, &other).await.username, "taken_name");

        // Keeping one's own name is not a conflict.
        update_profile(&store, other.id, patch(Some("taken_name"), None))
            .await
            .expect("the same name is fine");
    }

    #[tokio::test]
    async fn a_username_under_three_characters_is_refused() {
        let (store, user) = fixture().await;

        let result = update_profile(&store, user.id, patch(Some("ab"), None)).await;

        match result {
            Err(ApiError::InvalidRequest(message)) => {
                assert_eq!(message, "Username must be at least 3 characters")
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(stored(&store, &user).await.username, "original_name");
    }

    #[tokio::test]
    async fn an_unknown_user_is_refused() {
        let (store, _user) = fixture().await;

        let result =
            update_profile(&store, uuid::Uuid::new_v4(), patch(Some("new_name"), None)).await;

        match result {
            Err(ApiError::InvalidRequest(message)) => assert_eq!(message, "User not found"),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
}
