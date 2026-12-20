use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use uuid::Uuid;

use crate::{
    deployment::validation_overlay::{
        entries_from_config, validate_entries, ValidationOverlayEntry,
    },
    error::{ApiError, ApiResult},
    handlers::resilience::authorize_deployment,
    middleware::{permission_check::PermissionChecker, permissions::Permission, AuthUser},
    AppState,
};

pub async fn get_validation_overlay(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path(deployment_id): Path<Uuid>,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<ValidationOverlayEntry>>> {
    let deployment = authorize_deployment(&state, user_id, &headers, deployment_id).await?;
    PermissionChecker::new(&state)
        .require_permission(user_id, deployment.org_id, Permission::HostedMockRead)
        .await?;
    let entries = entries_from_config(&deployment.config_json)
        .map_err(|error| ApiError::Internal(anyhow::anyhow!(error)))?;
    Ok(Json(entries))
}

pub async fn put_validation_overlay(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path(deployment_id): Path<Uuid>,
    headers: HeaderMap,
    Json(entries): Json<Vec<ValidationOverlayEntry>>,
) -> ApiResult<Json<Vec<ValidationOverlayEntry>>> {
    let deployment = authorize_deployment(&state, user_id, &headers, deployment_id).await?;
    PermissionChecker::new(&state)
        .require_permission(user_id, deployment.org_id, Permission::HostedMockUpdate)
        .await?;

    let snapshot = deployment.metadata_json.get("runtime_openapi").cloned().ok_or_else(|| {
        ApiError::ValidationFailed(
            "validation overlay requires a deployed OpenAPI specification".to_string(),
        )
    })?;
    let spec = mockforge_openapi::OpenApiSpec::from_json(snapshot).map_err(|error| {
        ApiError::Internal(anyhow::anyhow!("stored OpenAPI snapshot is invalid: {error}"))
    })?;
    let document = spec.raw_document.as_ref().ok_or_else(|| {
        ApiError::Internal(anyhow::anyhow!("stored OpenAPI snapshot has no document"))
    })?;
    validate_entries(&entries, document).map_err(ApiError::ValidationFailed)?;

    let overlay_json = serde_json::to_value(&entries).map_err(|error| {
        ApiError::Internal(anyhow::anyhow!("validation overlay could not be serialized: {error}"))
    })?;
    let org_id = deployment.org_id;
    let deployment_id = deployment.id;
    let stored = crate::store::with_org_context(state.db.runtime_pool(), org_id, move |tx| {
        Box::pin(async move {
            let stored = sqlx::query_scalar::<_, serde_json::Value>(
                "UPDATE hosted_mocks \
                 SET config_json = jsonb_set(\
                     COALESCE(config_json, '{}'::jsonb), '{validation_overlay}', $1::jsonb, true), \
                     updated_at = NOW() \
                 WHERE id = $2 AND org_id = $3 \
                 RETURNING config_json->'validation_overlay'",
            )
            .bind(overlay_json)
            .bind(deployment_id)
            .bind(org_id)
            .fetch_one(&mut **tx)
            .await?;
            Ok(stored)
        })
    })
    .await?;
    let stored_entries: Vec<ValidationOverlayEntry> =
        serde_json::from_value(stored).map_err(|error| {
            ApiError::Internal(anyhow::anyhow!("stored validation overlay is invalid: {error}"))
        })?;

    crate::deployment::local_runtime::invalidate(deployment.org_id, deployment.id);
    Ok(Json(stored_entries))
}
