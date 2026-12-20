//! Explicit, tenant-checked workspace attribution for hosted deployments.
use super::{service_deployment::service_routes_revision, DeploymentResponse, HostedMock};
use crate::{
    error::{ApiError, ApiResult},
    middleware::{
        permission_check::PermissionChecker, permissions::Permission, resolve_org_context, AuthUser,
    },
    AppState,
};
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use uuid::Uuid;

pub(super) async fn validate(
    state: &AppState,
    org: Uuid,
    workspace: Option<Uuid>,
) -> ApiResult<()> {
    let Some(workspace) = workspace else {
        return Ok(());
    };
    let owned: bool = crate::store::with_org_context(state.db.runtime_pool(), org, move |tx| {
        Box::pin(async move {
            Ok(sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM workspaces WHERE id=$1 AND org_id=$2)",
            )
            .bind(workspace)
            .bind(org)
            .fetch_one(&mut **tx)
            .await?)
        })
    })
    .await?;
    if !owned {
        return Err(ApiError::InvalidRequest(
            "Workspace does not belong to this organization".into(),
        ));
    }
    Ok(())
}

type ServiceState = (String, Value);

async fn service_states(
    state: &AppState,
    org: Uuid,
    mut service_ids: Vec<Uuid>,
) -> ApiResult<HashMap<Uuid, ServiceState>> {
    service_ids.sort_unstable();
    service_ids.dedup();
    if service_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String, Value)> =
        crate::store::with_org_context(state.db.runtime_pool(), org, move |tx| {
            Box::pin(async move {
                Ok(sqlx::query_as::<_, (Uuid, String, Value)>(
                    "SELECT id,name,routes FROM services WHERE org_id=$1 AND id = ANY($2::uuid[])",
                )
                .bind(org)
                .bind(service_ids)
                .fetch_all(&mut **tx)
                .await?)
            })
        })
        .await?;
    Ok(rows.into_iter().map(|(id, name, routes)| (id, (name, routes))).collect())
}

fn apply_service_link(
    response: &mut DeploymentResponse,
    service_id: Option<Uuid>,
    service_revision: Option<&str>,
    services: &HashMap<Uuid, ServiceState>,
) {
    let Some(service_id) = service_id else {
        return;
    };
    let Some((name, routes)) = services.get(&service_id) else {
        return;
    };
    response.service_name = Some(name.clone());
    response.service_out_of_date = service_revision
        .and_then(|deployed| {
            service_routes_revision(routes).ok().map(|current| current.as_str() != deployed)
        })
        .unwrap_or(false);
}

pub(super) async fn response(
    state: &AppState,
    org: Uuid,
    deployment: HostedMock,
) -> ApiResult<DeploymentResponse> {
    let service_id = deployment.service_id;
    let service_revision = deployment.service_revision.clone();
    let service_ids = service_id.map_or_else(Vec::new, |id| vec![id]);
    let services = service_states(state, org, service_ids).await?;
    let id = deployment.id;
    let workspace: Option<Uuid> =
        crate::store::with_org_context(state.db.runtime_pool(), org, move |tx| {
            Box::pin(async move {
                Ok(sqlx::query_scalar::<_, Option<Uuid>>(
                    "SELECT workspace_id FROM hosted_mocks WHERE id=$1 AND org_id=$2",
                )
                .bind(id)
                .bind(org)
                .fetch_optional(&mut **tx)
                .await?
                .flatten())
            })
        })
        .await?;
    let mut response = DeploymentResponse::from(deployment);
    response.workspace_id = workspace;
    apply_service_link(&mut response, service_id, service_revision.as_deref(), &services);
    Ok(response)
}

pub(super) async fn responses(
    state: &AppState,
    org: Uuid,
    deployments: Vec<HostedMock>,
) -> ApiResult<Vec<DeploymentResponse>> {
    if deployments.is_empty() {
        return Ok(Vec::new());
    }
    let service_ids = deployments.iter().filter_map(|deployment| deployment.service_id).collect();
    let services = service_states(state, org, service_ids).await?;
    let rows: Vec<(Uuid, Option<Uuid>)> = crate::store::with_org_context(state.db.runtime_pool(), org, move |tx| {
        Box::pin(async move {
            Ok(sqlx::query_as("SELECT id,workspace_id FROM hosted_mocks WHERE org_id=$1 AND deleted_at IS NULL")
                .bind(org).fetch_all(&mut **tx).await?)
        })
    }).await?;
    let workspaces: HashMap<_, _> = rows.into_iter().collect();
    Ok(deployments
        .into_iter()
        .map(|deployment| {
            let service_id = deployment.service_id;
            let service_revision = deployment.service_revision.clone();
            let workspace = workspaces.get(&deployment.id).copied().flatten();
            let mut response = DeploymentResponse::from(deployment);
            response.workspace_id = workspace;
            apply_service_link(&mut response, service_id, service_revision.as_deref(), &services);
            response
        })
        .collect())
}

/// Required field: an explicit null detaches; an omitted key is rejected.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceRequest {
    pub workspace_id: Value,
}

/// Change attribution for future capture ingestion; historical rows retain scope.
pub async fn update(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(request): Json<WorkspaceRequest>,
) -> ApiResult<Json<DeploymentResponse>> {
    let org = resolve_org_context(&state, user, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".into()))?
        .org_id;
    PermissionChecker::new(&state)
        .require_permission(user, org, Permission::HostedMockUpdate)
        .await?;
    let workspace: Option<Uuid> = serde_json::from_value(request.workspace_id)
        .map_err(|_| ApiError::InvalidRequest("workspace_id must be a UUID or null".into()))?;
    validate(&state, org, workspace).await?;
    let deployment = crate::store::with_org_context(state.db.runtime_pool(), org, move |tx| {
        Box::pin(async move {
            Ok(sqlx::query_as::<_, HostedMock>("UPDATE hosted_mocks SET workspace_id=$3,updated_at=NOW() WHERE id=$1 AND org_id=$2 AND deleted_at IS NULL RETURNING *")
                .bind(id).bind(org).bind(workspace).fetch_optional(&mut **tx).await?)
        })
    }).await?.ok_or_else(|| ApiError::InvalidRequest("Deployment not found".into()))?;
    super::log_deployment_event(
        state.db.runtime_pool(),
        org,
        id,
        "info",
        "Workspace attribution updated",
        Some(serde_json::json!({"workspace_id":workspace,"user_id":user})),
    )
    .await?;
    Ok(Json(response(&state, org, deployment).await?))
}
