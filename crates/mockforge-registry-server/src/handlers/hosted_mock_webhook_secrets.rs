//! Per-deployment inbound webhook signing secrets.
//!
//! Values are write-only over this API: they are encrypted before storage,
//! and the list response carries only names and timestamps. The hosted
//! runtime decrypts them inside its tenant-scoped transaction when it builds
//! the deployment's router.

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    error::{ApiError, ApiResult},
    middleware::{
        permission_check::PermissionChecker, permissions::Permission, resolve_org_context, AuthUser,
    },
    models::HostedMock,
    AppState,
};

/// Public metadata for one stored secret. This type deliberately has no
/// secret-value field.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WebhookSecretMetadata {
    /// The secret reference used by the webhook verification extension.
    pub name: String,
    /// When the value was last replaced.
    pub updated_at: DateTime<Utc>,
}

/// Write body for one secret.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutWebhookSecretRequest {
    /// The secret value. It is never echoed back.
    pub secret: String,
}

async fn deployment_for_org(
    state: &AppState,
    user_id: Uuid,
    headers: &HeaderMap,
    deployment_id: Uuid,
) -> ApiResult<(crate::middleware::OrgContext, HostedMock)> {
    let org_ctx = resolve_org_context(state, user_id, headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;
    let deployment = state
        .store
        .find_hosted_mock_by_id(deployment_id)
        .await?
        .filter(|deployment| deployment.org_id == org_ctx.org_id)
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;
    Ok((org_ctx, deployment))
}

/// Secrets are compiled into the deployment's cached router, which each
/// registry replica keys on `hosted_mocks.updated_at`. Bumping it in the same
/// transaction makes every replica rebuild, not only the one that served the
/// write.
async fn touch_deployment(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    deployment_id: Uuid,
    org_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE hosted_mocks SET updated_at = NOW() WHERE id = $1 AND org_id = $2")
        .bind(deployment_id)
        .bind(org_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

fn validate_name(name: &str) -> ApiResult<()> {
    let valid = !name.trim().is_empty()
        && name.chars().count() <= 128
        && !name.contains('/')
        && name.chars().all(|c| !c.is_control());
    if valid {
        Ok(())
    } else {
        Err(ApiError::ValidationFailed(
            "Webhook secret names must be 1 to 128 printable characters and may not contain '/'"
                .to_string(),
        ))
    }
}

fn validate_secret(secret: &str) -> ApiResult<()> {
    if secret.is_empty() {
        return Err(ApiError::ValidationFailed(
            "Webhook secret value may not be empty".to_string(),
        ));
    }
    if secret.len() > 4096 {
        return Err(ApiError::ValidationFailed(
            "Webhook secret value exceeds 4096 bytes".to_string(),
        ));
    }
    Ok(())
}

/// `GET /api/v1/hosted-mocks/{deployment_id}/webhook-secrets`
pub async fn list_webhook_secrets(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<Json<Vec<WebhookSecretMetadata>>> {
    let (org_ctx, deployment) =
        deployment_for_org(&state, user_id, &headers, deployment_id).await?;
    PermissionChecker::new(&state)
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockRead)
        .await?;

    let org_id = org_ctx.org_id;
    let rows = crate::store::with_org_context(state.db.runtime_pool(), org_id, move |tx| {
        Box::pin(async move {
            let rows = sqlx::query_as::<_, (String, DateTime<Utc>)>(
                "SELECT name, updated_at FROM hosted_mock_webhook_secrets \
                 WHERE deployment_id = $1 AND org_id = $2 ORDER BY name",
            )
            .bind(deployment.id)
            .bind(org_id)
            .fetch_all(&mut **tx)
            .await?;
            Ok(rows)
        })
    })
    .await?;

    Ok(Json(
        rows.into_iter()
            .map(|(name, updated_at)| WebhookSecretMetadata { name, updated_at })
            .collect(),
    ))
}

/// `PUT /api/v1/hosted-mocks/{deployment_id}/webhook-secrets/{name}`
pub async fn put_webhook_secret(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path((deployment_id, name)): Path<(Uuid, String)>,
    Json(request): Json<PutWebhookSecretRequest>,
) -> ApiResult<Json<WebhookSecretMetadata>> {
    validate_name(&name)?;
    validate_secret(&request.secret)?;
    let (org_ctx, deployment) =
        deployment_for_org(&state, user_id, &headers, deployment_id).await?;
    PermissionChecker::new(&state)
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockUpdate)
        .await?;

    let encrypted = crate::secret_crypto::encrypt_api_key(&request.secret)?;
    let org_id = org_ctx.org_id;
    let deployment_id = deployment.id;
    let stored_name = name.clone();
    let updated_at = crate::store::with_org_context(state.db.runtime_pool(), org_id, move |tx| {
        Box::pin(async move {
            let updated_at = sqlx::query_scalar::<_, DateTime<Utc>>(
                "INSERT INTO hosted_mock_webhook_secrets \
                 (deployment_id, org_id, name, secret_encrypted) \
                 VALUES ($1, $2, $3, $4) \
                 ON CONFLICT (deployment_id, name) DO UPDATE SET \
                 secret_encrypted = EXCLUDED.secret_encrypted, updated_at = NOW() \
                 RETURNING updated_at",
            )
            .bind(deployment_id)
            .bind(org_id)
            .bind(stored_name)
            .bind(encrypted)
            .fetch_one(&mut **tx)
            .await?;
            touch_deployment(tx, deployment_id, org_id).await?;
            Ok(updated_at)
        })
    })
    .await?;

    crate::deployment::local_runtime::invalidate(deployment.org_id, deployment.id);
    Ok(Json(WebhookSecretMetadata { name, updated_at }))
}

/// `DELETE /api/v1/hosted-mocks/{deployment_id}/webhook-secrets/{name}`
pub async fn delete_webhook_secret(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path((deployment_id, name)): Path<(Uuid, String)>,
) -> ApiResult<StatusCode> {
    validate_name(&name)?;
    let (org_ctx, deployment) =
        deployment_for_org(&state, user_id, &headers, deployment_id).await?;
    PermissionChecker::new(&state)
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockUpdate)
        .await?;

    let org_id = org_ctx.org_id;
    let deployment_id = deployment.id;
    let deleted = crate::store::with_org_context(state.db.runtime_pool(), org_id, move |tx| {
        Box::pin(async move {
            let deleted = sqlx::query(
                "DELETE FROM hosted_mock_webhook_secrets \
                 WHERE deployment_id = $1 AND org_id = $2 AND name = $3",
            )
            .bind(deployment_id)
            .bind(org_id)
            .bind(name)
            .execute(&mut **tx)
            .await?
            .rows_affected();
            if deleted > 0 {
                touch_deployment(tx, deployment_id, org_id).await?;
            }
            Ok(deleted)
        })
    })
    .await?;

    if deleted == 0 {
        return Err(ApiError::InvalidRequest("Webhook secret not found".to_string()));
    }
    crate::deployment::local_runtime::invalidate(deployment.org_id, deployment.id);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_secret_listing_serializes_only_names_and_timestamps() {
        let listed = vec![WebhookSecretMetadata {
            name: "github".to_string(),
            updated_at: DateTime::parse_from_rfc3339("2026-12-20T12:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        }];

        let json = serde_json::to_value(listed).unwrap();

        assert_eq!(
            json,
            serde_json::json!([{ "name": "github", "updated_at": "2026-12-20T12:00:00Z" }])
        );
        let wire = json.to_string();
        assert!(!wire.contains("secret"));
        assert!(!wire.contains("whsec"));
    }
}
