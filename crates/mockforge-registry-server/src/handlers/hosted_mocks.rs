//! Hosted Mocks deployment handlers
//!
//! Provides endpoints for deploying, managing, and monitoring cloud-hosted mock services

#[cfg(test)]
mod fly_limit_tests;
pub mod service_deployment;
mod spec_security;
pub mod workspace;

use axum::{
    extract::{Multipart, Path, Query, State},
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
    Json,
};
use chrono::{DateTime, Utc};
use futures_util::stream::Stream;
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use uuid::Uuid;

use crate::{
    deployment::flyio::FlyioClient,
    error::{ApiError, ApiResult},
    fly_logs::LogEntry,
    middleware::{
        permission_check::PermissionChecker, permissions::Permission, resolve_org_context, AuthUser,
    },
    models::{
        feature_usage::FeatureType, AuditEventType, DeploymentLog, DeploymentMetrics,
        DeploymentStatus, HostedMock, Subscription, SubscriptionStatus, TestRun,
    },
    AppState,
};
use mockforge_registry_core::models::test_run::EnqueueTestRun;
use tracing::warn;

/// Create a new hosted mock deployment
pub async fn create_deployment(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Json(request): Json<CreateDeploymentRequest>,
) -> ApiResult<Json<DeploymentResponse>> {
    // Resolve org context
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    // Check permission
    let checker = PermissionChecker::new(&state);
    checker
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockCreate)
        .await?;

    workspace::validate(&state, org_ctx.org_id, request.workspace_id).await?;

    // A service-linked deploy is a snapshot of that service at this moment.
    // Verify tenant ownership before the service influences either validation
    // or the stored configuration.
    let service = if let Some(service_id) = request.service_id {
        let service = state
            .store
            .find_cloud_service_by_id(service_id)
            .await?
            .ok_or_else(|| ApiError::InvalidRequest("Service not found".to_string()))?;
        if service.org_id != org_ctx.org_id {
            return Err(ApiError::InvalidRequest(
                "Service does not belong to this organization".to_string(),
            ));
        }
        Some(service)
    } else {
        None
    };
    let service_revision = service
        .as_ref()
        .map(|service| service_deployment::service_routes_revision(&service.routes))
        .transpose()
        .map_err(ApiError::InvalidRequest)?;

    // Block deployment for past_due subscriptions whose payment has been
    // outstanding for >24h — per #449 acceptance criterion. The earlier
    // implementation (PR #479) blocked immediately on the first
    // `invoice.payment_failed` webhook, which was stricter than the spec
    // called for and made customers feel cut off the moment Stripe's first
    // retry failed (often a transient card-network blip). The 24h grace
    // window matches what most SaaS providers do during Stripe's
    // smart-retry sequence.
    //
    // We use `subscription.updated_at` as a proxy for "when the status
    // flipped to past_due" because every state-change webhook
    // (`customer.subscription.updated`, `invoice.payment_failed`,
    // `invoice.payment_succeeded`) calls `Subscription::upsert_from_stripe`
    // which touches `updated_at`. There's a small accuracy gap if an
    // unrelated write happens during the grace window, but for the 24h
    // threshold it's good enough; a future PR can add an explicit
    // `past_due_since` column if billing wants finer control.
    let sub_org_id = org_ctx.org_id;
    let subscription =
        crate::store::with_org_context(state.db.runtime_pool(), sub_org_id, move |tx| {
            Box::pin(async move { Ok(Subscription::find_by_org(&mut **tx, sub_org_id).await?) })
        })
        .await?;
    if let Some(subscription) = subscription {
        if subscription.status() == SubscriptionStatus::PastDue {
            const PAST_DUE_GRACE_SECONDS: i64 = 24 * 60 * 60;
            let elapsed = (Utc::now() - subscription.updated_at).num_seconds();
            if elapsed > PAST_DUE_GRACE_SECONDS {
                // 402 (not 400) — billing-state failure is distinct from a
                // malformed request. Matches #449 acceptance criterion 8.
                return Err(ApiError::PaymentRequired(
                    "Subscription has been past due for over 24 hours. Please update your payment method in the billing portal before deploying new mocks.".to_string(),
                ));
            }
            tracing::info!(
                org_id = %org_ctx.org_id,
                past_due_seconds = elapsed,
                "past_due subscription within 24h grace; allowing deploy"
            );
        }
    }

    // Validate slug format
    let generated_slug;
    let slug = match request.slug.as_deref() {
        Some(s) => s,
        None => {
            let base = request
                .name
                .to_lowercase()
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect::<String>()
                .trim_matches('-')
                .replace("--", "-");
            let base = base.chars().take(40).collect::<String>();
            let base = base.trim_matches('-');
            let base = if base.is_empty() { "mock" } else { base };
            generated_slug = format!("{}-{}", base, &Uuid::new_v4().simple().to_string()[..12]);
            &generated_slug
        }
    };

    let canonical_slug = slug.to_ascii_lowercase();
    let slug = canonical_slug.as_str();
    if slug.is_empty()
        || slug.len() > 63
        || slug.starts_with('-')
        || slug.ends_with('-')
        || !slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(ApiError::InvalidRequest(
            "Slug must be 1–63 ASCII letters, digits or hyphens, without a leading or trailing hyphen".to_string(),
        ));
    }

    // Check if slug is already taken
    if state.store.find_hosted_mock_by_slug(org_ctx.org_id, slug).await?.is_some() {
        return Err(ApiError::InvalidRequest(format!(
            "A deployment with slug '{}' already exists",
            slug
        )));
    }

    // Resolve and plan-gate the protocol set. HTTP is always present and is
    // free; gRPC requires Pro; brokers (SMTP/MQTT/Kafka/AMQP/TCP) require
    // Team. Reject with an explicit error so the UI can surface "upgrade to
    // enable X" rather than a generic 400.
    let mut enabled_protocols = request.enabled_protocols.clone().unwrap_or_default();
    if !enabled_protocols.contains(&crate::models::Protocol::Http) {
        enabled_protocols.insert(0, crate::models::Protocol::Http);
    }
    // Gate protocols on the *effective* plan (#870): a canceled/past-due/
    // unpaid Team org is treated as Free here, so a dropped Stripe webhook
    // can't keep Team-only brokers (and Pro-only gRPC) deployable. This
    // aligns the protocol gate with the past-due deploy block above and with
    // the SSO/AI/RBAC gates. `protocols_allowed_on_plan` takes the plan as a
    // string, so render the effective plan back to its wire form.
    let effective_plan =
        crate::handlers::entitlements::effective_plan(&state, &org_ctx.org).await?;
    let plan = effective_plan.to_string();
    if !crate::models::protocols_allowed_on_plan(&enabled_protocols, &plan) {
        let blocked: Vec<String> = enabled_protocols
            .iter()
            .filter(|p| !crate::models::protocols_allowed_on_plan(&[**p], &plan))
            .map(|p| format!("{:?}", p))
            .collect();
        return Err(ApiError::InvalidRequest(format!(
            "These protocols require a higher plan than '{}': {}",
            plan,
            blocked.join(", ")
        )));
    }

    // Persist enabled protocols and upstream_url into the deployment's
    // config_json so the orchestrator can read them when building the
    // Fly machine. Additive merge preserves any keys the caller supplied.
    let mut config_json = request.config_json.clone();
    if !config_json.is_object() {
        config_json = serde_json::json!({});
    }
    if let Some(obj) = config_json.as_object_mut() {
        obj.insert(
            "enabled_protocols".to_string(),
            serde_json::to_value(&enabled_protocols).unwrap_or(serde_json::Value::Null),
        );
        if let Some(upstream) = request.upstream_url.as_ref() {
            let trimmed = upstream.trim();
            if !trimmed.is_empty() {
                obj.insert(
                    "upstream_url".to_string(),
                    serde_json::Value::String(trimmed.to_string()),
                );
            }
        }
    }
    if let Some(service) = service.as_ref() {
        config_json = service_deployment::service_config_from_routes(config_json, &service.routes)
            .map_err(ApiError::InvalidRequest)?;
    }

    let capabilities = crate::deployment::orchestrator::HostedMockCapabilities::from_env();
    check_hosted_mock_capabilities(
        effective_plan,
        capabilities,
        false,
        false,
        enabled_protocols.iter().any(|protocol| protocol.is_fly_only()),
    )?;
    // Count and insert under one tenant-scoped organization lock. Pending
    // rows reserve capacity immediately, before the deployer starts work.
    // A mock bound for Fly also passes the platform Fly bounds (#1985).
    let on_fly =
        crate::deployment::fly_capacity::will_run_on_fly(effective_plan, &enabled_protocols);
    let deployment = super::hosted_capacity::create(
        &state,
        org_ctx.org_id,
        &request,
        slug,
        config_json,
        service_revision,
        on_fly,
    )
    .await?;

    // Log deployment creation
    log_deployment_event(
        state.db.runtime_pool(),
        org_ctx.org_id,
        deployment.id,
        "info",
        "Deployment created",
        Some(serde_json::json!({
            "name": request.name,
            "slug": slug,
        })),
    )
    .await?;

    // Mark as pending - the deployment orchestrator will pick it up and deploy it
    // The orchestrator polls for pending/deploying deployments every 10 seconds
    state
        .store
        .update_hosted_mock_status(deployment.id, DeploymentStatus::Pending, None)
        .await?;

    // Track feature usage
    state
        .store
        .record_feature_usage(
            org_ctx.org_id,
            Some(user_id),
            FeatureType::HostedMockDeploy,
            Some(serde_json::json!({
                "deployment_id": deployment.id,
                "name": request.name,
                "slug": slug,
            })),
        )
        .await;

    // Record audit log
    let ip_address = headers
        .get("X-Forwarded-For")
        .or_else(|| headers.get("X-Real-IP"))
        .and_then(|h| h.to_str().ok())
        .map(|s| s.split(',').next().unwrap_or(s).trim());
    let user_agent = headers.get("User-Agent").and_then(|h| h.to_str().ok());

    state
        .store
        .record_audit_event(
            org_ctx.org_id,
            Some(user_id),
            AuditEventType::DeploymentCreated,
            format!("Hosted mock deployment '{}' created", request.name),
            Some(serde_json::json!({
                "deployment_id": deployment.id,
                "name": request.name,
                "slug": slug,
                "project_id": request.project_id,
            })),
            ip_address,
            user_agent,
        )
        .await;

    // Return deployment info
    let deployment = state.store.find_hosted_mock_by_id(deployment.id).await?.ok_or_else(|| {
        ApiError::Internal(anyhow::anyhow!("Failed to retrieve created deployment"))
    })?;

    Ok(Json(workspace::response(&state, org_ctx.org_id, deployment).await?))
}

/// List all deployments for the organization
pub async fn list_deployments(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<DeploymentResponse>>> {
    // Resolve org context
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    // Get all deployments
    let deployments = state.store.list_hosted_mocks_by_org(org_ctx.org_id).await?;

    let responses = workspace::responses(&state, org_ctx.org_id, deployments).await?;

    Ok(Json(responses))
}

/// Get deployment details
pub async fn get_deployment(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<Json<DeploymentResponse>> {
    // Resolve org context
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    // Get deployment
    let deployment = state
        .store
        .find_hosted_mock_by_id(deployment_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    // Verify access
    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }

    Ok(Json(workspace::response(&state, org_ctx.org_id, deployment).await?))
}

/// Clear all persisted CRUD rows for a stateful deployment.
pub async fn reset_state(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;
    PermissionChecker::new(&state)
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockUpdate)
        .await?;
    let deployment = state
        .store
        .find_hosted_mock_by_id(deployment_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;
    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }
    if !deployment.stateful {
        return Err(ApiError::InvalidRequest("Deployment is not stateful".to_string()));
    }
    crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
        Box::pin(async move {
            sqlx::query("DELETE FROM hosted_mock_state WHERE deployment_id=$1 AND org_id=$2")
                .bind(deployment_id)
                .bind(org_ctx.org_id)
                .execute(&mut **tx)
                .await?;
            Ok(())
        })
    })
    .await?;
    Ok(Json(serde_json::json!({"reset": true})))
}

/// Update deployment status (internal/admin use)
pub async fn update_deployment_status(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
    Json(request): Json<UpdateStatusRequest>,
) -> ApiResult<Json<DeploymentResponse>> {
    // Resolve org context
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    // Check permission
    let checker = PermissionChecker::new(&state);
    checker
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockUpdate)
        .await?;

    // Get deployment
    let deployment = state
        .store
        .find_hosted_mock_by_id(deployment_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    // Verify access
    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }

    // Update status
    let status = DeploymentStatus::from_str(&request.status)
        .ok_or_else(|| ApiError::InvalidRequest("Invalid status".to_string()))?;

    state
        .store
        .update_hosted_mock_status(deployment_id, status, request.error_message.as_deref())
        .await?;

    // Update URLs if provided
    if request.deployment_url.is_some() || request.internal_url.is_some() {
        state
            .store
            .update_hosted_mock_urls(
                deployment_id,
                request.deployment_url.as_deref(),
                request.internal_url.as_deref(),
            )
            .await?;
    }

    // Get updated deployment
    let deployment = state.store.find_hosted_mock_by_id(deployment_id).await?.ok_or_else(|| {
        ApiError::Internal(anyhow::anyhow!("Failed to retrieve updated deployment"))
    })?;

    // Send deployment status notification email (non-blocking)
    if let Ok(Some(org)) = state.store.find_organization_by_id(deployment.org_id).await {
        if let Ok(Some(owner)) = state.store.find_user_by_id(org.owner_id).await {
            let status_str = format!("{:?}", deployment.status()).to_lowercase();
            let email_msg = crate::email::EmailService::generate_deployment_status_email(
                &owner.username,
                &owner.email,
                &deployment.name,
                &status_str,
                deployment.deployment_url.as_deref(),
                request.error_message.as_deref(),
            );

            tokio::spawn(async move {
                match crate::email::EmailService::from_env() {
                    Ok(email_service) => {
                        if let Err(e) = email_service.send(email_msg).await {
                            tracing::warn!("Failed to send deployment status email: {}", e);
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Failed to create email service: {}", e);
                    }
                }
            });
        }
    }

    Ok(Json(workspace::response(&state, org_ctx.org_id, deployment).await?))
}

/// Delete a deployment
pub async fn delete_deployment(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    // Resolve org context
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    // Check permission
    let checker = PermissionChecker::new(&state);
    checker
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockDelete)
        .await?;

    // Get deployment
    let mut lifecycle = super::hosted_capacity::LifecycleGuard::acquire(
        state.db.runtime_pool(),
        org_ctx.org_id,
        deployment_id,
    )
    .await?;
    let deployment = lifecycle
        .find()
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    // Verify access
    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }

    // Only registry-recorded local deployments can skip remote cleanup. Legacy
    // rows without a backend marker require provider reconciliation as well.
    let local = deployment.metadata_json.get("hosting_backend").and_then(|value| value.as_str())
        == Some("multitenant");
    let on_cloudflare = crate::deployment::cloudflare::is_cloudflare(&deployment);
    let flyio_client = if local || on_cloudflare {
        None
    } else {
        Some(FlyioClient::from_env().ok_or_else(|| {
            ApiError::InvalidRequest(
                "Hosted deployment provider is not configured; cannot confirm cleanup".into(),
            )
        })?)
    };

    // Capture audit context; record completion only after successful cleanup.
    let ip_address = headers
        .get("X-Forwarded-For")
        .or_else(|| headers.get("X-Real-IP"))
        .and_then(|h| h.to_str().ok())
        .map(|s| s.split(',').next().unwrap_or(s).trim());
    let user_agent = headers.get("User-Agent").and_then(|h| h.to_str().ok());

    lifecycle.request_deletion().await?;

    if on_cloudflare {
        let cf = crate::deployment::cloudflare::CloudflareMocks::from_env().ok_or_else(|| {
            ApiError::InvalidRequest("Cloudflare is not configured; cannot confirm cleanup".into())
        })?;
        cf.destroy(&deployment).await.map_err(ApiError::Internal)?;
    } else if let Some(flyio_client) = flyio_client {
        flyio_client
            .delete_app_confirmed(&deployment_app_name(&deployment))
            .await
            .map_err(|error| {
                ApiError::Internal(anyhow::anyhow!("Provider cleanup is unconfirmed: {}", error))
            })?;
    }

    // Soft delete from database
    lifecycle.complete_deletion().await?;

    state
        .store
        .record_audit_event(
            org_ctx.org_id,
            Some(user_id),
            AuditEventType::DeploymentDeleted,
            format!("Hosted mock deployment '{}' deleted", deployment.name),
            Some(serde_json::json!({
                "deployment_id": deployment.id,
                "name": deployment.name,
                "slug": deployment.slug,
            })),
            ip_address,
            user_agent,
        )
        .await;

    log_deployment_event(
        state.db.runtime_pool(),
        org_ctx.org_id,
        deployment_id,
        "info",
        "Deployment deleted successfully",
        None,
    )
    .await
    .ok(); // Log but don't fail on log error

    Ok(Json(serde_json::json!({
        "success": true,
        "message": "Deployment deleted"
    })))
}

/// Request body for redeployment (all fields optional)
#[derive(Debug, Deserialize, Default)]
pub struct RedeployRequest {
    /// Updated OpenAPI spec (replaces existing config)
    pub config_json: Option<serde_json::Value>,
    /// Updated spec URL
    pub openapi_spec_url: Option<String>,
    /// Turn enforcement of the spec's declared credentials on or off. Omitted
    /// keeps the stored choice, which is off for mocks older than the setting.
    pub enforce_auth: Option<bool>,
    /// Turn stateful CRUD on or off. Omitted keeps the stored choice, which
    /// is off for mocks older than the setting. Stored rows are kept when it
    /// is turned off; the state reset endpoint clears them.
    pub stateful: Option<bool>,
    /// Service route hash written when the redeploy was rebuilt from a
    /// service. Internal only: clients cannot supply it in the request body.
    #[serde(skip)]
    pub service_revision: Option<String>,
}

/// Redeploy an existing hosted mock deployment
///
/// Updates the machine image and optionally the spec, then restarts.
pub async fn redeploy_deployment(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
    body: Option<Json<RedeployRequest>>,
) -> ApiResult<Json<serde_json::Value>> {
    // Resolve org context
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    // Check permission (reuse deploy permission)
    let checker = PermissionChecker::new(&state);
    checker
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockCreate)
        .await?;

    // Read the row before locking it so deployment capability failures do
    // not acquire lifecycle state or mutate the row.
    let deployment = state
        .store
        .find_hosted_mock_by_id(deployment_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    // Verify ownership
    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest("Deployment not found".to_string()));
    }

    let request = body.map(|b| b.0).unwrap_or_default();
    let mut capabilities = crate::deployment::orchestrator::HostedMockCapabilities::from_env();
    if capabilities.fly_deploys_disabled
        && deployment
            .metadata_json
            .get("flyio_machine_id")
            .and_then(|v| v.as_str())
            .is_some()
    {
        // Updating a machine that already exists creates none (#1995).
        capabilities.protocols_beyond_http = true;
        capabilities.fly_deploys_disabled = false;
    }
    let plan = crate::handlers::entitlements::effective_plan(&state, &org_ctx.org).await?;
    let requested_fly_protocol =
        request.config_json.as_ref().is_some_and(|config| {
            config
                .get("enabled_protocols")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|protocols| {
                    protocols.iter().any(|protocol| {
                        protocol.as_str().is_some_and(crate::models::Protocol::is_fly_only_name)
                    })
                })
        }) || deployment.enabled_protocols().iter().any(|protocol| protocol.is_fly_only());
    let plugin_deployment_id = deployment.id;
    let plugins_attached =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move {
                Ok(crate::models::HostedMockPlugin::count_active_by_deployment(
                    &mut **tx,
                    plugin_deployment_id,
                )
                .await?)
            })
        })
        .await?
            > 0;
    check_hosted_mock_capabilities(
        plan,
        capabilities,
        plugins_attached,
        crate::deployment::local_runtime::is_local(&deployment),
        requested_fly_protocol,
    )?;

    let mut lifecycle = super::hosted_capacity::LifecycleGuard::acquire(
        state.db.runtime_pool(),
        org_ctx.org_id,
        deployment_id,
    )
    .await?;
    lifecycle.ensure_not_deleting().await?;
    let deployment = lifecycle
        .find()
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    if !crate::deployment::local_runtime::is_local(&deployment) {
        crate::deployment::cloudflare::require_paid_plan(state.db.pool(), deployment.org_id)
            .await?;
    }

    // Only allow redeployment of active or failed deployments
    let status = deployment.status();
    if !matches!(status, DeploymentStatus::Active | DeploymentStatus::Failed) {
        return Err(ApiError::InvalidRequest(format!(
            "Cannot redeploy a deployment with status '{}'. Must be 'active' or 'failed'.",
            status
        )));
    }

    // A change that only flips enforce_auth or stateful leaves the spec
    // alone, so it must not load the spec again: an unreachable URL would
    // fail the mock and an edited document would change its responses
    // without the owner asking.
    let auth_only = is_auth_only(&request);
    let in_place = auth_only && applies_auth_in_place(&deployment);
    if in_place {
        let mut candidate = deployment.clone();
        candidate.enforce_auth = request.enforce_auth.unwrap_or(candidate.enforce_auth);
        candidate.stateful = request.stateful.unwrap_or(candidate.stateful);
        crate::deployment::local_runtime::validate(&candidate).map_err(ApiError::InvalidRequest)?;
    }

    // Update spec if provided. The row change and, when enforce_auth changes,
    // its audit entries commit together or not at all.
    apply_redeploy_update(
        state.db.runtime_pool(),
        &deployment,
        &request,
        AuditActor::from_headers(user_id, &headers),
    )
    .await?;

    // The shared runtime reads enforce_auth from the row on each request and
    // rebuilds its router when `updated_at` moves, so the mock stays active
    // and serves its deployed spec with the new setting at once.
    if in_place {
        return Ok(Json(serde_json::json!({
            "id": deployment_id,
            "status": "active",
            "enforce_auth": request.enforce_auth,
            "stateful": request.stateful,
            "message": "Settings updated"
        })));
    }

    // Update status to deploying
    state
        .store
        .update_hosted_mock_status(deployment_id, DeploymentStatus::Deploying, None)
        .await?;

    log_deployment_event(
        state.db.runtime_pool(),
        org_ctx.org_id,
        deployment_id,
        "info",
        "Redeployment initiated",
        None,
    )
    .await
    .ok();
    let spec_refresh = if auth_only {
        crate::deployment::orchestrator::SpecRefresh::KeepCurrentSnapshot
    } else {
        crate::deployment::orchestrator::SpecRefresh::Fetch
    };

    // Trigger redeployment in background
    let deployment_id_clone = deployment_id;
    // hosted_mocks and deployment_logs are RLS-forced. The spawned task has no
    // request task-local, so it binds the org authorized above explicitly on
    // the runtime pool (#1087).
    let rt_pool = state.db.runtime_pool().clone();
    // The orchestrator updates deployment rows on the owner pool, as its
    // background deploy loop does.
    let owner_pool = std::sync::Arc::new(state.db.pool().clone());
    let bg_org_id = org_ctx.org_id;
    let storage = state.storage.clone();
    tokio::spawn(async move {
        let _lifecycle = lifecycle;
        let rt_pool = &rt_pool;
        let set_status = |status: DeploymentStatus, msg: Option<String>| async move {
            crate::store::with_org_context(rt_pool, bg_org_id, move |tx| {
                Box::pin(async move {
                    HostedMock::update_status(
                        &mut **tx,
                        deployment_id_clone,
                        status,
                        msg.as_deref(),
                    )
                    .await?;
                    Ok(())
                })
            })
            .await
        };

        // Fetch the updated deployment
        let updated_deployment =
            match crate::store::with_org_context(rt_pool, bg_org_id, move |tx| {
                Box::pin(async move {
                    Ok(HostedMock::find_by_id(&mut **tx, deployment_id_clone).await?)
                })
            })
            .await
            {
                Ok(Some(d)) => d,
                Ok(None) => {
                    tracing::error!("Deployment {} not found during redeploy", deployment_id_clone);
                    return;
                }
                Err(e) => {
                    tracing::error!(
                        "Failed to fetch deployment {} for redeploy: {}",
                        deployment_id_clone,
                        e
                    );
                    return;
                }
            };

        // Redeploy through the orchestrator so every backend (Fly machines,
        // Cloudflare Containers) gets the same configuration as a first
        // deploy. The handler retains the lifecycle lock and records completion.
        let orchestrator =
            crate::deployment::orchestrator::DeploymentOrchestrator::from_env(owner_pool)
                .with_storage(storage);
        if let Err(e) =
            orchestrator.redeploy_on_backend_with(&updated_deployment, spec_refresh).await
        {
            tracing::error!("Redeployment failed for {}: {:#}", deployment_id_clone, e);
            let _ =
                set_status(DeploymentStatus::Failed, Some(format!("Redeployment failed: {:#}", e)))
                    .await;
            let _ = log_deployment_event(
                rt_pool,
                bg_org_id,
                deployment_id_clone,
                "error",
                &format!("Redeployment failed: {:#}", e),
                None,
            )
            .await;
            return;
        }

        let _ = set_status(DeploymentStatus::Active, None).await;
        let _ = log_deployment_event(
            rt_pool,
            bg_org_id,
            deployment_id_clone,
            "info",
            "Redeployment completed successfully",
            None,
        )
        .await;
        tracing::info!("Successfully redeployed mock service: {}", deployment_id_clone);
    });

    Ok(Json(serde_json::json!({
        "id": deployment_id,
        "status": "deploying",
        "message": "Redeployment initiated"
    })))
}

/// Whether a redeploy request changes only settings the shared runtime reads
/// per request (`enforce_auth`, `stateful`).
fn is_auth_only(request: &RedeployRequest) -> bool {
    (request.enforce_auth.is_some() || request.stateful.is_some())
        && request.config_json.is_none()
        && request.openapi_spec_url.is_none()
        && request.service_revision.is_none()
}

/// An active shared-runtime mock with a current spec snapshot takes an
/// `enforce_auth` change without redeploying. Other mocks redeploy; isolated
/// backends load their spec on start.
fn applies_auth_in_place(deployment: &HostedMock) -> bool {
    crate::deployment::local_runtime::is_local(deployment)
        && deployment.status() == DeploymentStatus::Active
        && crate::deployment::spec_source::snapshot_is_current(deployment)
}

/// Who made a change, for the audit log.
struct AuditActor {
    user_id: Uuid,
    ip_address: Option<String>,
    user_agent: Option<String>,
}

impl AuditActor {
    fn from_headers(user_id: Uuid, headers: &HeaderMap) -> Self {
        let ip_address = headers
            .get("X-Forwarded-For")
            .or_else(|| headers.get("X-Real-IP"))
            .and_then(|h| h.to_str().ok())
            .map(|s| s.split(',').next().unwrap_or(s).trim().to_string());
        let user_agent =
            headers.get("User-Agent").and_then(|h| h.to_str().ok()).map(str::to_string);
        Self {
            user_id,
            ip_address,
            user_agent,
        }
    }
}

/// Write a redeploy request's changes to the deployment row. Exactly one row
/// must change, or nothing is written. A change to `enforce_auth` is recorded
/// in the org audit log and the mock's event log in the same transaction, so
/// the setting never changes without its audit entry.
async fn apply_redeploy_update(
    pool: &sqlx::PgPool,
    deployment: &HostedMock,
    request: &RedeployRequest,
    actor: AuditActor,
) -> ApiResult<()> {
    if request.config_json.is_none()
        && request.openapi_spec_url.is_none()
        && request.service_revision.is_none()
        && request.enforce_auth.is_none()
        && request.stateful.is_none()
    {
        return Ok(());
    }
    let mut query = String::from("UPDATE hosted_mocks SET updated_at = NOW()");
    let mut param_count = 0;

    if request.config_json.is_some() {
        param_count += 1;
        // The validation overlay (#1924) is edited on its own endpoint and
        // lives in config_json. A redeploy with a new config keeps it
        // unless the new config sets `validation_overlay` itself.
        query.push_str(&format!(
            ", config_json = jsonb_strip_nulls(jsonb_build_object('validation_overlay', \
             config_json->'validation_overlay')) || ${}::jsonb",
            param_count
        ));
    }
    if request.openapi_spec_url.is_some() {
        param_count += 1;
        query.push_str(&format!(", openapi_spec_url = ${}", param_count));
    }
    if request.service_revision.is_some() {
        param_count += 1;
        query.push_str(&format!(", service_revision = ${}", param_count));
    }
    if request.enforce_auth.is_some() {
        param_count += 1;
        query.push_str(&format!(", enforce_auth = ${}", param_count));
    }
    if request.stateful.is_some() {
        param_count += 1;
        query.push_str(&format!(", stateful = ${}", param_count));
    }
    param_count += 1;
    query.push_str(&format!(" WHERE id = ${} AND deleted_at IS NULL", param_count));

    let changes: Vec<EnforceAuthChange> = [
        request
            .enforce_auth
            .filter(|new| *new != deployment.enforce_auth)
            .map(|new| enforce_auth_change(deployment, actor.user_id, new)),
        request
            .stateful
            .filter(|new| *new != deployment.stateful)
            .map(|new| stateful_change(deployment, actor.user_id, new)),
    ]
    .into_iter()
    .flatten()
    .collect();
    let deployment_id = deployment.id;
    let org_id = deployment.org_id;
    let name = deployment.name.clone();
    let config_json = request.config_json.clone();
    let openapi_spec_url = request.openapi_spec_url.clone();
    let service_revision = request.service_revision.clone();
    let enforce_auth = request.enforce_auth;
    let stateful = request.stateful;

    // #832: run under the org GUC so the hosted_mocks RLS policy scopes this
    // UPDATE-by-id to the caller's org even though the WHERE omits org_id.
    crate::store::with_org_transaction::<_, ApiError, _>(pool, org_id, move |tx| {
        Box::pin(async move {
            let mut q = sqlx::query(&query);
            if let Some(ref config) = config_json {
                q = q.bind(config);
            }
            if let Some(ref spec_url) = openapi_spec_url {
                q = q.bind(spec_url);
            }
            if let Some(ref revision) = service_revision {
                q = q.bind(revision);
            }
            if let Some(enforce) = enforce_auth {
                q = q.bind(enforce);
            }
            if let Some(stateful) = stateful {
                q = q.bind(stateful);
            }
            let updated = q.bind(deployment_id).execute(&mut **tx).await?.rows_affected();
            if updated != 1 {
                return Err(ApiError::InvalidRequest("Deployment not found".to_string()));
            }
            for change in changes {
                crate::models::AuditLog::create(
                    tx,
                    org_id,
                    Some(actor.user_id),
                    AuditEventType::DeploymentUpdated,
                    format!("Hosted mock '{}': {}", name, change.message),
                    Some(change.metadata.clone()),
                    actor.ip_address.as_deref(),
                    actor.user_agent.as_deref(),
                )
                .await?;
                DeploymentLog::create(
                    &mut **tx,
                    deployment_id,
                    "info",
                    change.message,
                    Some(change.metadata),
                )
                .await?;
            }
            Ok(())
        })
    })
    .await
}

struct EnforceAuthChange {
    message: &'static str,
    metadata: serde_json::Value,
}

fn stateful_change(deployment: &HostedMock, actor: Uuid, new: bool) -> EnforceAuthChange {
    EnforceAuthChange {
        message: if new {
            "Stateful CRUD turned on"
        } else {
            "Stateful CRUD turned off"
        },
        metadata: serde_json::json!({
            "deployment_id": deployment.id,
            "field": "stateful",
            "old": deployment.stateful,
            "new": new,
            "actor_user_id": actor,
        }),
    }
}

fn enforce_auth_change(deployment: &HostedMock, actor: Uuid, new: bool) -> EnforceAuthChange {
    EnforceAuthChange {
        message: if new {
            "Auth enforcement turned on"
        } else {
            "Auth enforcement turned off"
        },
        metadata: serde_json::json!({
            "deployment_id": deployment.id,
            "field": "enforce_auth",
            "old": deployment.enforce_auth,
            "new": new,
            "actor_user_id": actor,
        }),
    }
}

/// Rebuild a service-linked deployment from the service's current routes and
/// redeploy it through the ordinary redeploy path.
pub async fn redeploy_deployment_from_service(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;
    PermissionChecker::new(&state)
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockCreate)
        .await?;

    let deployment = state
        .store
        .find_hosted_mock_by_id(deployment_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;
    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest("Deployment not found".to_string()));
    }
    let service_id = deployment.service_id.ok_or_else(|| {
        ApiError::InvalidRequest("Deployment is not linked to a service".to_string())
    })?;
    let service = state
        .store
        .find_cloud_service_by_id(service_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Service not found".to_string()))?;
    if service.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "Service does not belong to this organization".to_string(),
        ));
    }

    let config_json = service_deployment::service_config_from_routes(
        deployment.config_json.clone(),
        &service.routes,
    )
    .map_err(ApiError::InvalidRequest)?;
    let service_revision = service_deployment::service_routes_revision(&service.routes)
        .map_err(ApiError::InvalidRequest)?;

    redeploy_deployment(
        State(state),
        AuthUser(user_id),
        headers,
        Path(deployment_id),
        Some(Json(RedeployRequest {
            config_json: Some(config_json),
            openapi_spec_url: None,
            enforce_auth: None,
            stateful: None,
            service_revision: Some(service_revision),
        })),
    )
    .await
}

#[derive(Serialize)]
pub struct HostedMockCapabilitiesResponse {
    paid: bool,
    plugins: bool,
    protocols_beyond_http: bool,
}

fn check_hosted_mock_capabilities(
    _plan: crate::models::Plan,
    capabilities: crate::deployment::orchestrator::HostedMockCapabilities,
    plugins_attached: bool,
    _multitenant_redeploy: bool,
    fly_protocol_requested: bool,
) -> ApiResult<()> {
    if plugins_attached && !capabilities.plugins {
        return Err(ApiError::ServiceUnavailable(
            "Plugin-enabled hosted mocks are not available yet".into(),
        ));
    }
    if fly_protocol_requested && capabilities.fly_deploys_disabled {
        // Refused before admission or any insert: no Fly request is made.
        return Err(crate::deployment::fly_capacity::deploys_disabled_error());
    }
    if fly_protocol_requested && !capabilities.protocols_beyond_http {
        return Err(ApiError::ServiceUnavailable(
            "This protocol is not available for hosted mocks yet".into(),
        ));
    }
    Ok(())
}

pub async fn get_capabilities(
    AuthUser(_user_id): AuthUser,
) -> Json<HostedMockCapabilitiesResponse> {
    let capabilities = crate::deployment::orchestrator::HostedMockCapabilities::from_env();
    Json(HostedMockCapabilitiesResponse {
        paid: capabilities.paid,
        plugins: capabilities.plugins,
        protocols_beyond_http: capabilities.protocols_beyond_http,
    })
}

#[cfg(test)]
mod enforce_auth_change_tests {
    use super::*;
    use axum::{body::Body, http::Request, http::StatusCode};
    use tower::ServiceExt;

    // The source cannot be fetched: nothing listens on port 1, and the strict
    // SSRF policy refuses loopback anyway. Only the snapshot can serve it.
    const UNREACHABLE: &str = "http://127.0.0.1:1/spec.json";

    fn shared_mock_with_snapshot() -> HostedMock {
        let mut mock = crate::deployment::cloudflare::tests::deployment(
            &["http"],
            serde_json::json!({
                "hosting_backend": "multitenant",
                "runtime_openapi": {
                    "openapi": "3.0.0", "info": {"title": "t", "version": "1"},
                    "components": {"securitySchemes": {"key": {"type": "apiKey", "in": "header", "name": "X-Key"}}},
                    "security": [{"key": []}],
                    "paths": {"/claims": {"get": {"responses": {"200": {"description": "ok"}}}}}
                },
                "runtime_openapi_source_sha256": crate::deployment::spec_source::fingerprint(UNREACHABLE),
            }),
        );
        mock.config_json = serde_json::json!({});
        mock.openapi_spec_url = Some(UNREACHABLE.into());
        mock.enforce_auth = false;
        mock
    }

    fn auth_request(enforce: bool) -> RedeployRequest {
        RedeployRequest {
            enforce_auth: Some(enforce),
            ..RedeployRequest::default()
        }
    }

    async fn status(mock: &HostedMock) -> StatusCode {
        let pool = sqlx::PgPool::connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap();
        let router = crate::deployment::local_runtime::prepare(&pool, mock, 1024).await.unwrap();
        let request = Request::builder().uri("/claims").body(Body::empty()).unwrap();
        router.oneshot(request).await.unwrap().status()
    }

    #[test]
    fn only_a_lone_enforce_auth_counts_as_auth_only() {
        assert!(is_auth_only(&auth_request(true)));
        assert!(!is_auth_only(&RedeployRequest::default()));
        let with_url = RedeployRequest {
            openapi_spec_url: Some("https://specs.example/a.json".into()),
            ..auth_request(true)
        };
        assert!(!is_auth_only(&with_url));
        let with_config = RedeployRequest {
            config_json: Some(serde_json::json!({})),
            ..auth_request(true)
        };
        assert!(!is_auth_only(&with_config));
    }

    #[test]
    fn a_lone_stateful_change_is_applied_in_place_like_auth() {
        let stateful = RedeployRequest {
            stateful: Some(true),
            ..RedeployRequest::default()
        };
        assert!(is_auth_only(&stateful));
        let with_config = RedeployRequest {
            config_json: Some(serde_json::json!({})),
            ..stateful
        };
        assert!(!is_auth_only(&with_config));
    }

    #[test]
    fn stateful_change_records_old_new_and_actor() {
        let mock = shared_mock_with_snapshot();
        let actor = Uuid::new_v4();
        let change = stateful_change(&mock, actor, true);
        assert_eq!(change.message, "Stateful CRUD turned on");
        assert_eq!(change.metadata["field"], "stateful");
        assert_eq!(change.metadata["old"], false);
        assert_eq!(change.metadata["new"], true);
        assert_eq!(change.metadata["actor_user_id"], serde_json::json!(actor));
        assert_eq!(stateful_change(&mock, actor, false).message, "Stateful CRUD turned off");
    }

    #[tokio::test]
    async fn auth_change_applies_to_the_deployed_snapshot_without_fetching() {
        let mock = shared_mock_with_snapshot();
        assert!(applies_auth_in_place(&mock));
        assert_eq!(status(&mock).await, StatusCode::OK);

        // What the handler checks and then writes: same spec, new flag.
        let mut enforced = mock.clone();
        enforced.enforce_auth = true;
        crate::deployment::local_runtime::validate(&enforced).unwrap();
        enforced.updated_at += chrono::Duration::seconds(1);
        assert_eq!(status(&enforced).await, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn mocks_without_a_current_snapshot_or_not_active_redeploy() {
        let mut stale = shared_mock_with_snapshot();
        stale.openapi_spec_url = Some("https://specs.example/other.json".into());
        assert!(!applies_auth_in_place(&stale));

        let mut failed = shared_mock_with_snapshot();
        failed.status = "failed".into();
        assert!(!applies_auth_in_place(&failed));

        let mut isolated = shared_mock_with_snapshot();
        isolated.metadata_json["hosting_backend"] = serde_json::json!("flyio");
        assert!(!applies_auth_in_place(&isolated));
    }

    #[tokio::test]
    #[ignore = "requires isolated PostgreSQL in TEST_DATABASE_URL"]
    async fn auth_change_and_its_audit_commit_together_on_exactly_one_row() {
        let db = crate::database::Database::connect(
            &std::env::var("TEST_DATABASE_URL").expect("owned DB required"),
        )
        .await
        .unwrap();
        db.migrate().await.unwrap();
        let pool = db.runtime_pool();
        let tag = Uuid::new_v4().simple().to_string();
        let owner = Uuid::new_v4();
        let org = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,username,email,password_hash) VALUES($1,$2,$3,'disabled-test-login')")
            .bind(owner).bind(&tag).bind(format!("{tag}@example.invalid")).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO organizations(id,name,slug,owner_id,plan) VALUES($1,'Auth fixture',$2,$3,'free')")
            .bind(org).bind(&tag).bind(owner).execute(db.pool()).await.unwrap();
        let mut mock = shared_mock_with_snapshot();
        mock.org_id = org;
        sqlx::query("INSERT INTO hosted_mocks(id,org_id,name,slug,config_json,status,enforce_auth) VALUES($1,$2,'Auth fixture',$3,'{}','active',false)")
            .bind(mock.id).bind(org).bind(&tag).execute(db.pool()).await.unwrap();
        let audit_rows = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM audit_logs WHERE org_id=$1 AND metadata->>'field'='enforce_auth'",
            )
            .bind(org)
            .fetch_one(db.pool())
            .await
            .unwrap()
        };
        let actor = || AuditActor {
            user_id: owner,
            ip_address: Some("203.0.113.7".into()),
            user_agent: Some("fixture".into()),
        };

        // No such row (deleted, or another org's under RLS): nothing written.
        let mut missing = mock.clone();
        missing.id = Uuid::new_v4();
        assert!(apply_redeploy_update(pool, &missing, &auth_request(true), actor())
            .await
            .is_err());
        assert_eq!(audit_rows().await, 0);

        apply_redeploy_update(pool, &mock, &auth_request(true), actor()).await.unwrap();
        let stored: bool = sqlx::query_scalar("SELECT enforce_auth FROM hosted_mocks WHERE id=$1")
            .bind(mock.id)
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert!(stored);
        let (actor_id, metadata): (Option<Uuid>, serde_json::Value) = sqlx::query_as(
            "SELECT user_id, metadata FROM audit_logs WHERE org_id=$1 AND metadata->>'field'='enforce_auth'",
        )
        .bind(org)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(actor_id, Some(owner));
        assert_eq!((metadata["old"].clone(), metadata["new"].clone()), (false.into(), true.into()));
        let events: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM deployment_logs WHERE hosted_mock_id=$1 AND message='Auth enforcement turned on'",
        )
        .bind(mock.id)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(events, 1);

        // A mock older than stateful mode can turn it on without a redeploy.
        let stateful_on = RedeployRequest {
            stateful: Some(true),
            ..RedeployRequest::default()
        };
        apply_redeploy_update(pool, &mock, &stateful_on, actor()).await.unwrap();
        let (stored_stateful, stored_auth): (bool, bool) =
            sqlx::query_as("SELECT stateful, enforce_auth FROM hosted_mocks WHERE id=$1")
                .bind(mock.id)
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert!(stored_stateful && stored_auth, "only the named setting changes");
        let stateful_audits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE org_id=$1 AND metadata->>'field'='stateful'",
        )
        .bind(org)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(stateful_audits, 1);

        // A soft-deleted row is not updated and leaves no audit entry.
        sqlx::query("UPDATE hosted_mocks SET deleted_at=NOW() WHERE id=$1")
            .bind(mock.id)
            .execute(db.pool())
            .await
            .unwrap();
        mock.enforce_auth = true;
        assert!(apply_redeploy_update(pool, &mock, &auth_request(false), actor()).await.is_err());
        assert_eq!(audit_rows().await, 1);
    }

    #[test]
    fn auth_change_records_old_new_and_actor() {
        let mock = shared_mock_with_snapshot();
        let actor = Uuid::new_v4();
        let change = enforce_auth_change(&mock, actor, true);
        assert_eq!(change.message, "Auth enforcement turned on");
        assert_eq!(change.metadata["old"], false);
        assert_eq!(change.metadata["new"], true);
        assert_eq!(change.metadata["actor_user_id"], serde_json::json!(actor));
        assert_eq!(change.metadata["deployment_id"], serde_json::json!(mock.id));
        assert_eq!(enforce_auth_change(&mock, actor, false).message, "Auth enforcement turned off");
    }
}

#[cfg(test)]
mod hosted_mock_capability_decision_tests {
    use super::*;

    fn check(
        plan: crate::models::Plan,
        paid: bool,
        plugins: bool,
        protocols_beyond_http: bool,
        plugins_attached: bool,
        multitenant_redeploy: bool,
        fly_protocol_requested: bool,
    ) -> ApiResult<()> {
        check_hosted_mock_capabilities(
            plan,
            crate::deployment::orchestrator::HostedMockCapabilities {
                paid,
                plugins,
                protocols_beyond_http,
                fly_deploys_disabled: false,
            },
            plugins_attached,
            multitenant_redeploy,
            fly_protocol_requested,
        )
    }

    #[test]
    fn paid_http_uses_multitenant_without_external_backend() {
        assert!(check(crate::models::Plan::Pro, false, false, false, false, false, false).is_ok());
    }

    #[test]
    fn paid_with_cloudflare_is_available() {
        assert!(check(crate::models::Plan::Pro, true, false, false, false, false, false).is_ok());
    }

    #[test]
    fn free_plan_is_always_available() {
        assert!(check(crate::models::Plan::Free, false, false, false, false, false, false).is_ok());
    }

    #[test]
    fn unavailable_plugins_reject_attached_plugins() {
        assert!(check(crate::models::Plan::Free, true, false, true, true, false, false).is_err());
    }

    #[test]
    fn fly_only_protocol_without_fly_is_unavailable() {
        assert!(check(crate::models::Plan::Free, true, false, false, false, false, true).is_err());
    }

    fn fly_deploys_disabled() -> crate::deployment::orchestrator::HostedMockCapabilities {
        crate::deployment::orchestrator::HostedMockCapabilities {
            paid: true,
            plugins: false,
            protocols_beyond_http: false,
            fly_deploys_disabled: true,
        }
    }

    #[test]
    fn fly_deploys_disabled_refuses_a_new_fly_machine_with_a_503() {
        use axum::response::IntoResponse;
        let refused = check_hosted_mock_capabilities(
            crate::models::Plan::Team,
            fly_deploys_disabled(),
            false,
            false,
            true,
        )
        .unwrap_err();
        assert!(
            matches!(&refused, ApiError::ServiceUnavailable(message) if message.starts_with("Hosted capacity is paused")),
            "{refused:?}"
        );
        assert_eq!(refused.into_response().status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
        // HTTP-only mocks are not refused: they go to the shared runtime.
        assert!(check_hosted_mock_capabilities(
            crate::models::Plan::Team,
            fly_deploys_disabled(),
            false,
            false,
            false,
        )
        .is_ok());
    }

    #[test]
    fn multitenant_redeploy_does_not_require_paid_backend() {
        assert!(check(crate::models::Plan::Pro, false, false, false, false, true, false).is_ok());
    }
}

/// Append a `deployment_logs` row bound to `org_id`.
///
/// `deployment_logs` is RLS-forced through `hosted_mocks.org_id` (#1087), so
/// the insert runs on the runtime pool with the GUC bound to the org the
/// caller already verified owns `deployment_id`. The org is bound explicitly
/// (not via the request task-local), so this also works from spawned tasks.
/// A soft-deleted deployment keeps its `org_id`, so logging after
/// `delete_hosted_mock` still passes the policy's WITH CHECK.
async fn log_deployment_event(
    rt_pool: &sqlx::PgPool,
    org_id: Uuid,
    deployment_id: Uuid,
    level: &'static str,
    message: impl Into<String>,
    metadata: Option<serde_json::Value>,
) -> crate::error::StoreResult<()> {
    let message = message.into();
    crate::store::with_org_context(rt_pool, org_id, move |tx| {
        Box::pin(async move {
            DeploymentLog::create(&mut **tx, deployment_id, level, &message, metadata).await?;
            Ok(())
        })
    })
    .await
}

fn deployment_app_name(deployment: &HostedMock) -> String {
    format!(
        "mockforge-{}-{}",
        deployment
            .org_id
            .to_string()
            .replace('-', "")
            .chars()
            .take(8)
            .collect::<String>(),
        deployment.slug
    )
}

/// Stop a running hosted mock deployment.
///
/// Gracefully stops the Fly.io machine (without deleting it) and marks
/// the deployment as `stopped`. Only active deployments can be stopped.
pub async fn stop_deployment(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<Json<DeploymentResponse>> {
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    let checker = PermissionChecker::new(&state);
    checker
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockUpdate)
        .await?;

    let mut lifecycle = super::hosted_capacity::LifecycleGuard::acquire(
        state.db.runtime_pool(),
        org_ctx.org_id,
        deployment_id,
    )
    .await?;
    lifecycle.ensure_not_deleting().await?;
    let deployment = lifecycle
        .find()
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest("Deployment not found".to_string()));
    }

    let status = deployment.status();
    if !matches!(status, DeploymentStatus::Active) {
        return Err(ApiError::InvalidRequest(format!(
            "Cannot stop a deployment with status '{}'. Must be 'active'.",
            status
        )));
    }

    if crate::deployment::cloudflare::is_cloudflare(&deployment) {
        let cf = crate::deployment::cloudflare::CloudflareMocks::from_env().ok_or_else(|| {
            ApiError::InvalidRequest("Cloudflare is not configured; cannot confirm stop".into())
        })?;
        cf.destroy(&deployment).await.map_err(ApiError::Internal)?;
    } else if !crate::deployment::local_runtime::is_local(&deployment) {
        let machine_id = deployment
            .metadata_json
            .get("flyio_machine_id")
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ApiError::InvalidRequest(
                    "No Fly.io machine ID found in deployment metadata; cannot stop".into(),
                )
            })?;
        let flyio_client = FlyioClient::from_env().ok_or_else(|| {
            ApiError::InvalidRequest("Hosted deployment provider is not configured".into())
        })?;
        flyio_client
            .stop_machine_confirmed(&deployment_app_name(&deployment), machine_id)
            .await
            .map_err(|error| {
                ApiError::Internal(anyhow::anyhow!("Failed to confirm machine stopped: {}", error))
            })?;
    }

    state
        .store
        .update_hosted_mock_status(deployment_id, DeploymentStatus::Stopped, None)
        .await?;

    log_deployment_event(
        state.db.runtime_pool(),
        org_ctx.org_id,
        deployment_id,
        "info",
        "Deployment stopped",
        None,
    )
    .await
    .ok();

    let updated = state.store.find_hosted_mock_by_id(deployment_id).await?.ok_or_else(|| {
        ApiError::Internal(anyhow::anyhow!("Failed to retrieve updated deployment"))
    })?;

    Ok(Json(workspace::response(&state, org_ctx.org_id, updated).await?))
}

/// Start a stopped hosted mock deployment.
pub async fn start_deployment(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<Json<DeploymentResponse>> {
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    let checker = PermissionChecker::new(&state);
    checker
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockUpdate)
        .await?;

    super::entitlements::require_verified_free_owner(&state, &org_ctx.org).await?;

    let mut lifecycle = super::hosted_capacity::LifecycleGuard::acquire(
        state.db.runtime_pool(),
        org_ctx.org_id,
        deployment_id,
    )
    .await?;
    lifecycle.ensure_not_deleting().await?;
    let deployment = lifecycle
        .find()
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest("Deployment not found".to_string()));
    }

    let status = deployment.status();
    // A canceled or uncertain start retains its committed pending reservation.
    // Only already-provisioned pending deployments may retry this operation.
    if !matches!(status, DeploymentStatus::Stopped | DeploymentStatus::Pending)
        || deployment.deployment_url.is_none()
    {
        return Err(ApiError::InvalidRequest(format!(
            "Cannot start a deployment with status '{}'. Must be stopped or awaiting restart with an existing deployment.",
            status
        )));
    }

    if crate::deployment::local_runtime::is_local(&deployment) {
        lifecycle.reserve_restart(None).await?;
        let refreshed = crate::deployment::spec_source::refresh(
            state.db.runtime_pool(),
            &state.storage,
            &deployment,
        )
        .await
        .map_err(|error| ApiError::InvalidRequest(error.to_string()))?;
        crate::deployment::local_runtime::validate(&refreshed).map_err(ApiError::InvalidRequest)?;
    } else if crate::deployment::cloudflare::is_cloudflare(&deployment) {
        crate::deployment::cloudflare::require_paid_plan(state.db.pool(), deployment.org_id)
            .await?;
        lifecycle.reserve_restart(None).await?;
    } else {
        crate::deployment::cloudflare::require_paid_plan(state.db.pool(), deployment.org_id)
            .await?;
        let flyio_client = FlyioClient::from_env().ok_or_else(|| {
            ApiError::InvalidRequest("Hosted deployment provider is not configured".into())
        })?;
        let machine_id = deployment
            .metadata_json
            .get("flyio_machine_id")
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ApiError::InvalidRequest(
                    "No Fly.io machine ID found in deployment metadata; cannot start".into(),
                )
            })?;
        lifecycle.reserve_restart(Some(state.db.pool())).await?;
        let app_name = deployment_app_name(&deployment);
        // An error may follow an accepted remote start. Leave the pending intent
        // and capacity reservation intact until confirmation or reconciliation.
        flyio_client
            .start_machine_confirmed(&app_name, machine_id)
            .await
            .map_err(|error| {
                ApiError::Internal(anyhow::anyhow!("Failed to confirm machine started: {}", error))
            })?;
    }

    state
        .store
        .update_hosted_mock_status(deployment_id, DeploymentStatus::Active, None)
        .await?;

    log_deployment_event(
        state.db.runtime_pool(),
        org_ctx.org_id,
        deployment_id,
        "info",
        "Deployment started",
        None,
    )
    .await
    .ok();

    let updated = state.store.find_hosted_mock_by_id(deployment_id).await?.ok_or_else(|| {
        ApiError::Internal(anyhow::anyhow!("Failed to retrieve updated deployment"))
    })?;

    Ok(Json(workspace::response(&state, org_ctx.org_id, updated).await?))
}

/// Get deployment logs
pub async fn get_deployment_logs(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<Json<Vec<LogResponse>>> {
    // Resolve org context
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    // Get deployment
    let deployment =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move { Ok(HostedMock::find_by_id(&mut **tx, deployment_id).await?) })
        })
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    // Verify access
    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }

    // Get logs
    let logs = crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
        Box::pin(async move {
            Ok(DeploymentLog::find_by_mock(&mut **tx, deployment_id, Some(100)).await?)
        })
    })
    .await?;

    let responses: Vec<LogResponse> = logs.into_iter().map(LogResponse::from).collect();

    Ok(Json(responses))
}

/// Query parameters for the runtime-logs endpoint.
#[derive(Debug, Deserialize)]
pub struct RuntimeLogsQuery {
    /// Maximum entries to return. Falls back to the env-configured default.
    pub limit: Option<u32>,
    /// RFC3339 timestamp; only entries strictly newer than this are returned.
    pub since: Option<String>,
}

/// Get runtime logs for a deployment by polling the Fly logs API.
///
/// This is the new "logs" surface (#224). The historical
/// `GET /api/v1/hosted-mocks/{id}/logs` endpoint stays as deployment events
/// (lifecycle entries from the local `deployment_logs` table) so the UI can
/// surface both views: an "Events" tab from the existing endpoint and a
/// "Logs" tab backed by this one.
pub async fn get_runtime_logs(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
    Query(params): Query<RuntimeLogsQuery>,
) -> ApiResult<Json<Vec<LogEntry>>> {
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    let deployment =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move { Ok(HostedMock::find_by_id(&mut **tx, deployment_id).await?) })
        })
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }

    let Some(client) = crate::fly_logs::global() else {
        // No Fly token configured — return empty rather than 500. Operators
        // see this in self-hosted / dev; the UI shows a "not configured"
        // hint when the list is empty and the configured flag (sent in a
        // header below) is false.
        return Ok(Json(Vec::new()));
    };

    let since = params
        .since
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc));

    let app_name = deployment.fly_app_name();
    let entries = client.fetch_recent(&app_name, since, params.limit).await.map_err(|e| {
        warn!(error = %e, app_name = %app_name, "Fly runtime logs fetch failed");
        ApiError::Internal(anyhow::anyhow!("Fly logs query failed: {}", e))
    })?;

    Ok(Json(entries))
}

/// SSE stream of runtime logs. Polls the Fly logs API every few seconds and
/// emits new entries as `data:` events. Closes on the first transient error
/// after surfacing it as a `data:` event so the browser can render a banner.
pub async fn stream_runtime_logs(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    let deployment =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move { Ok(HostedMock::find_by_id(&mut **tx, deployment_id).await?) })
        })
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }

    let app_name = deployment.fly_app_name();
    let stream = build_runtime_logs_stream(app_name);

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/// Build the SSE event stream for runtime logs.
///
/// Tries the real-time NATS subscription first (#556 / `fly_nats`).
/// If `FLY_ORG_SLUG` + `FLYIO_API_TOKEN` are both set AND the NATS
/// connection succeeds within `FLY_NATS_CONNECT_TIMEOUT_MS` (default
/// 1.5s), each incoming log message is forwarded as an SSE event the
/// moment it arrives — sub-second delivery instead of the 2s poll
/// floor.
///
/// Falls back to the historical REST poll loop when:
/// - `FLY_ORG_SLUG` is unset (local-dev / self-hosted), or
/// - the connect call fails (no route to `[fdaa::3]:4223` outside Fly,
///   bad credentials, NATS proxy unavailable), or
/// - any subsequent NATS error closes the subscription mid-stream.
///
/// The fallback preserves the user-visible "Fly runtime logs are not
/// configured" hint when no `FLYIO_API_TOKEN` is set at all — both
/// paths agree on that surface.
fn build_runtime_logs_stream(app_name: String) -> impl Stream<Item = Result<Event, Infallible>> {
    use async_stream::stream;
    use futures_util::StreamExt;

    stream! {
        // Phase 1: try NATS subscription. Silent failure here is fine —
        // most installs (local-dev, self-hosted off Fly) can't reach the
        // proxy and shouldn't see a banner about it.
        let nats_sub = match crate::fly_nats::FlyNatsConfig::from_env() {
            Some(cfg) => {
                match crate::fly_nats::subscribe_app(&cfg, &app_name).await {
                    Ok(sub) => {
                        tracing::debug!(
                            app = %app_name,
                            "runtime-logs SSE using NATS subscription",
                        );
                        Some(sub)
                    }
                    Err(err) => {
                        // Likely "no route to host" off Fly. Drop to
                        // polling without telling the operator — the
                        // poll loop is the documented user-facing path
                        // and we don't want to surface internal-network
                        // noise.
                        tracing::debug!(
                            app = %app_name,
                            error = %err,
                            "Fly NATS subscribe failed; falling back to polling",
                        );
                        None
                    }
                }
            }
            None => None,
        };

        if let Some(mut sub) = nats_sub {
            // NATS path: forward each incoming message as it arrives.
            while let Some(msg) = sub.subscriber.next().await {
                let Some(entry) = crate::fly_nats::parse_message(&msg.payload) else {
                    continue;
                };
                // Wrap as a single-element list so the SSE payload shape
                // matches the polling path (always a JSON array). That
                // way the UI doesn't need to branch on transport.
                let payload =
                    serde_json::to_string(&vec![entry]).unwrap_or_else(|_| "[]".to_string());
                yield Ok(Event::default().event("logs").data(payload));
            }
            // Subscription closed (connection lost or NATS proxy went
            // away). Surface as an SSE error event then drop into the
            // poll fallback so the user still gets logs.
            yield Ok(Event::default().event("info").data(
                r#"{"message":"Real-time NATS subscription ended, switching to polling"}"#,
            ));
        }

        // Phase 2: polling fallback. Either we never had NATS or the
        // subscription ended.
        let client = crate::fly_logs::global();
        let mut cursor: DateTime<Utc> = Utc::now() - chrono::Duration::seconds(30);
        let mut emitted_unconfigured = false;

        loop {
            if client.is_none() && !emitted_unconfigured {
                emitted_unconfigured = true;
                yield Ok(Event::default()
                    .event("config")
                    .data("Fly runtime logs are not configured (FLYIO_API_TOKEN unset)"));
                continue;
            }

            tokio::time::sleep(std::time::Duration::from_secs(2)).await;

            let Some(c) = client else {
                yield Ok(Event::default().comment("idle"));
                continue;
            };

            match c.fetch_recent(&app_name, Some(cursor), None).await {
                Ok(entries) if entries.is_empty() => {
                    yield Ok(Event::default().comment("no-new-logs"));
                }
                Ok(entries) => {
                    if let Some(latest) = entries.iter().map(|e| e.timestamp).max() {
                        cursor = latest;
                    }
                    let payload =
                        serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string());
                    yield Ok(Event::default().event("logs").data(payload));
                }
                Err(err) => {
                    let payload = serde_json::json!({ "error": err.to_string() }).to_string();
                    yield Ok(Event::default().event("error").data(payload));
                }
            }
        }
    }
}

/// One captured request/response event. Mirrors `RequestLogEvent` in
/// `mockforge-observability::log_shipper` — both sides serialize via serde
/// so the wire format is the canonical contract.
#[derive(Debug, Deserialize, Serialize)]
pub struct RuntimeRequestEvent {
    pub timestamp: DateTime<Utc>,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub latency_ms: u32,
    #[serde(default)]
    pub matched_route: Option<String>,
    #[serde(default)]
    pub client_ip: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub bytes_in: Option<i64>,
    #[serde(default)]
    pub bytes_out: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct IngestPayload {
    pub events: Vec<RuntimeRequestEvent>,
}

#[derive(Debug, Serialize)]
pub struct IngestResponse {
    pub accepted: usize,
}

/// Ingest a batch of structured request logs from a hosted-mock container.
///
/// This endpoint is **not** behind the user-scoped `auth_middleware` — it
/// authenticates with a deployment-scoped JWT minted by the orchestrator
/// at deploy time and passed to the container as `MOCKFORGE_LOG_INGEST_TOKEN`.
/// The token's subject embeds the deployment_id; we reject mismatches.
pub async fn ingest_runtime_logs(
    State(state): State<AppState>,
    Path(deployment_id): Path<Uuid>,
    headers: HeaderMap,
    Json(payload): Json<IngestPayload>,
) -> ApiResult<Json<IngestResponse>> {
    // Bearer token from the in-container shipper.
    let auth = headers
        .get("Authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or_else(|| ApiError::InvalidRequest("Missing deployment ingest token".to_string()))?;

    let token_deployment_id = mockforge_registry_core::auth::verify_deployment_ingest_token(
        auth,
        &state.config.jwt_secret,
    )
    .map_err(|e| {
        tracing::warn!(error = %e, "Deployment ingest token rejected");
        ApiError::InvalidRequest("Invalid deployment ingest token".to_string())
    })?;

    if token_deployment_id != deployment_id {
        return Err(ApiError::InvalidRequest(
            "Token deployment id does not match URL path".to_string(),
        ));
    }

    if payload.events.is_empty() {
        return Ok(Json(IngestResponse { accepted: 0 }));
    }

    // Cap accepted batch size as a defence against runaway shippers — a
    // misbehaving container shouldn't be able to flood the table with one
    // request. Matches the shipper's default flush size.
    const MAX_BATCH: usize = 500;
    let events: Vec<RuntimeRequestEvent> = payload.events.into_iter().take(MAX_BATCH).collect();
    let accepted = events.len();

    // Bulk insert. Building one INSERT with many VALUES rows would be
    // marginally faster but uglier with sqlx; the row count per batch is
    // small (50 by default), so per-row inserts in a transaction is fine.
    let pool = state.db.pool();
    let mut tx = pool.begin().await.map_err(ApiError::Database)?;
    for evt in &events {
        sqlx::query(
            r#"
            INSERT INTO runtime_request_logs (
                deployment_id, occurred_at, method, path, status, latency_ms,
                matched_route, client_ip, user_agent, request_id, bytes_in, bytes_out
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
            "#,
        )
        .bind(deployment_id)
        .bind(evt.timestamp)
        .bind(&evt.method)
        .bind(&evt.path)
        .bind(evt.status as i16)
        .bind(evt.latency_ms as i32)
        .bind(evt.matched_route.as_ref())
        .bind(evt.client_ip.as_ref())
        .bind(evt.user_agent.as_ref())
        .bind(evt.request_id.as_ref())
        .bind(evt.bytes_in)
        .bind(evt.bytes_out)
        .execute(&mut *tx)
        .await
        .map_err(ApiError::Database)?;
    }
    tx.commit().await.map_err(ApiError::Database)?;

    Ok(Json(IngestResponse { accepted }))
}

// === Capture ingest (#234 part 2) ===
//
// The recorder ships completed exchanges (request + response) here. The
// wire format mirrors `mockforge_recorder::models::RecordedExchange` —
// we duplicate just the fields rather than depend on the recorder crate
// directly, since the registry server doesn't need any of the recorder's
// behaviour. Both sides round-trip through serde, so renames on the
// recorder side stay compatible as long as the JSON field names match.

#[derive(Debug, Deserialize)]
pub struct CaptureIngestRequest {
    pub id: String,
    pub protocol: String,
    pub timestamp: DateTime<Utc>,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub query_params: Option<String>,
    pub headers: String,
    #[serde(default)]
    pub body: Option<String>,
    pub body_encoding: String,
    #[serde(default)]
    pub client_ip: Option<String>,
    #[serde(default)]
    pub trace_id: Option<String>,
    #[serde(default)]
    pub span_id: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<i64>,
    #[serde(default)]
    pub status_code: Option<i32>,
    #[serde(default)]
    pub tags: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CaptureIngestResponse {
    pub status_code: i32,
    pub headers: String,
    #[serde(default)]
    pub body: Option<String>,
    pub body_encoding: String,
    pub size_bytes: i64,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct CaptureIngestExchange {
    pub request: CaptureIngestRequest,
    #[serde(default)]
    pub response: Option<CaptureIngestResponse>,
}

#[derive(Debug, Deserialize)]
pub struct CaptureIngestPayload {
    pub exchanges: Vec<CaptureIngestExchange>,
}

/// Persist a batch of recorder captures shipped by an in-container
/// `CaptureCloudSyncHandle`. Same deployment-scoped JWT contract as the
/// log and OTLP ingest endpoints. Inserts use ON CONFLICT DO NOTHING so
/// that re-shipped exchanges (retries, container restarts with cached
/// buffer) don't produce duplicates.
pub async fn ingest_runtime_captures(
    State(state): State<AppState>,
    Path(deployment_id): Path<Uuid>,
    headers: HeaderMap,
    Json(payload): Json<CaptureIngestPayload>,
) -> ApiResult<Json<IngestResponse>> {
    let auth = headers
        .get("Authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or_else(|| ApiError::InvalidRequest("Missing deployment ingest token".to_string()))?;

    let token_deployment_id = mockforge_registry_core::auth::verify_deployment_ingest_token(
        auth,
        &state.config.jwt_secret,
    )
    .map_err(|e| {
        tracing::warn!(error = %e, "Capture ingest token rejected");
        ApiError::InvalidRequest("Invalid deployment ingest token".to_string())
    })?;

    if token_deployment_id != deployment_id {
        return Err(ApiError::InvalidRequest(
            "Token deployment id does not match URL path".to_string(),
        ));
    }

    if payload.exchanges.is_empty() {
        return Ok(Json(IngestResponse { accepted: 0 }));
    }

    // Capture rows are larger than log rows (full request + response
    // bodies), so the cap is tighter — a runaway shipper shouldn't fill
    // a single transaction with megabytes of payload.
    const MAX_BATCH: usize = 100;
    // The recorder's capture id is a UUID; replay and session membership
    // key on it as one. Drop malformed ids (rather than failing the batch,
    // which the shipper would retry forever) and store the canonical form.
    let exchanges: Vec<(String, CaptureIngestExchange)> = payload
        .exchanges
        .into_iter()
        .take(MAX_BATCH)
        .filter_map(|exchange| match Uuid::parse_str(&exchange.request.id) {
            Ok(id) => Some((id.to_string(), exchange)),
            Err(_) => {
                tracing::warn!(%deployment_id, "dropping capture with non-UUID id");
                None
            }
        })
        .collect();
    let accepted = exchanges.len();

    let pool = state.db.pool();
    let mut tx = pool.begin().await.map_err(ApiError::Database)?;
    // One verified attribution for this entire batch. A concurrent reassignment
    // waits until ingestion commits; an unavailable deployment cannot ingest.
    let workspace_id = sqlx::query_scalar::<_, Option<Uuid>>(
        "SELECT workspace_id FROM hosted_mocks WHERE id=$1 AND deleted_at IS NULL FOR SHARE",
    )
    .bind(deployment_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(ApiError::Database)?
    .ok_or_else(|| ApiError::InvalidRequest("Deployment unavailable".into()))?;

    for (capture_id, exchange) in &exchanges {
        let req = &exchange.request;
        let resp = exchange.response.as_ref();
        // A form's body is a query string: its credentials are redacted as a
        // query's are (#1972).
        let request_body = match req.body.as_deref() {
            Some(body) if req.body_encoding == "utf8" => {
                Some(crate::hosted_capture::redact_stored_form_body(&req.headers, body))
            }
            other => other.map(str::to_string),
        };
        sqlx::query(
            r#"
            INSERT INTO runtime_captures (
                deployment_id, capture_id, protocol, occurred_at, method, path,
                query_params, request_headers, request_body, request_body_encoding,
                client_ip, trace_id, span_id, duration_ms, status_code, tags,
                response_status_code, response_headers, response_body,
                response_body_encoding, response_size_bytes, response_timestamp, workspace_id
            )
            VALUES (
                $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14,
                $15, $16, $17, $18, $19, $20, $21, $22, $23
            )
            ON CONFLICT (deployment_id, capture_id) DO NOTHING
            "#,
        )
        .bind(deployment_id)
        .bind(capture_id)
        .bind(&req.protocol)
        .bind(req.timestamp)
        .bind(&req.method)
        .bind(&req.path)
        .bind(req.query_params.as_deref().map(crate::hosted_capture::redact_query))
        .bind(crate::hosted_capture::redact_stored_headers(&req.headers))
        .bind(request_body)
        .bind(&req.body_encoding)
        .bind(req.client_ip.as_ref())
        .bind(req.trace_id.as_ref())
        .bind(req.span_id.as_ref())
        .bind(req.duration_ms)
        .bind(req.status_code)
        .bind(req.tags.as_ref())
        .bind(resp.map(|r| r.status_code))
        .bind(resp.map(|r| crate::hosted_capture::redact_stored_headers(&r.headers)))
        .bind(resp.and_then(|r| r.body.as_deref()))
        .bind(resp.map(|r| r.body_encoding.as_str()))
        .bind(resp.map(|r| r.size_bytes))
        .bind(resp.map(|r| r.timestamp))
        .bind(workspace_id)
        .execute(&mut *tx)
        .await
        .map_err(ApiError::Database)?;
    }
    tx.commit().await.map_err(ApiError::Database)?;

    Ok(Json(IngestResponse { accepted }))
}

#[derive(Debug, Deserialize)]
pub struct RuntimeRequestsQuery {
    /// Maximum entries to return. Capped at 500 server-side.
    pub limit: Option<u32>,
    /// RFC3339 timestamp; only entries strictly newer than this are returned.
    pub since: Option<String>,
}

/// Read back recent runtime request logs for a deployment. Powers the
/// admin UI's "Requests" tab.
pub async fn get_runtime_requests(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
    Query(params): Query<RuntimeRequestsQuery>,
) -> ApiResult<Json<Vec<RuntimeRequestEvent>>> {
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    let deployment =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move { Ok(HostedMock::find_by_id(&mut **tx, deployment_id).await?) })
        })
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }

    let limit = params.limit.unwrap_or(100).min(500) as i64;
    let since = params
        .since
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc));

    type RuntimeRequestRow = (
        DateTime<Utc>,
        String,
        String,
        i16,
        i32,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i64>,
    );

    // The deployment was verified to belong to `org_ctx.org_id` above.
    let rows: Vec<RuntimeRequestRow> =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move {
                let rows = if let Some(since) = since {
                    sqlx::query_as(
                        r#"
                        SELECT occurred_at, method, path, status, latency_ms,
                               matched_route, client_ip, user_agent, request_id,
                               bytes_in, bytes_out
                        FROM runtime_request_logs
                        WHERE deployment_id = $1 AND occurred_at > $2
                        ORDER BY occurred_at DESC
                        LIMIT $3
                        "#,
                    )
                    .bind(deployment_id)
                    .bind(since)
                    .bind(limit)
                    .fetch_all(&mut **tx)
                    .await?
                } else {
                    sqlx::query_as(
                        r#"
                        SELECT occurred_at, method, path, status, latency_ms,
                               matched_route, client_ip, user_agent, request_id,
                               bytes_in, bytes_out
                        FROM runtime_request_logs
                        WHERE deployment_id = $1
                        ORDER BY occurred_at DESC
                        LIMIT $2
                        "#,
                    )
                    .bind(deployment_id)
                    .bind(limit)
                    .fetch_all(&mut **tx)
                    .await?
                };
                Ok(rows)
            })
        })
        .await?;

    let events: Vec<RuntimeRequestEvent> = rows
        .into_iter()
        .map(|row| RuntimeRequestEvent {
            timestamp: row.0,
            method: row.1,
            path: row.2,
            status: row.3 as u16,
            latency_ms: row.4 as u32,
            matched_route: row.5,
            client_ip: row.6,
            user_agent: row.7,
            request_id: row.8,
            bytes_in: row.9,
            bytes_out: row.10,
        })
        .collect();

    Ok(Json(events))
}

/// Proxy a request to the deployment's local recorder API.
///
/// The mockforge-recorder library is mounted on the deployed `http_app` at
/// `/api/recorder/*` (#234), but the deployed instance has no per-user auth
/// on those routes. This handler is the cloud-side gate: it verifies the
/// caller has access to the deployment, then forwards the request to the
/// deployment's internal URL.
///
/// Captures stay ephemeral on the deployment's local SQLite (Fly machines
/// don't have a persistent volume mounted by default). For long-term
/// retention we'd want either a Fly volume mount or a forwarder pattern
/// like the log shipper — both bigger and tracked separately.
async fn proxy_to_deployment_recorder(
    deployment: &HostedMock,
    path_and_query: &str,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let base = deployment.internal_url.as_deref().or(deployment.deployment_url.as_deref());
    let Some(base) = base else {
        return Err(ApiError::InvalidRequest("Deployment has no resolved URL yet".to_string()));
    };
    let url = format!("{}{}", base.trim_end_matches('/'), path_and_query);

    let client = crate::handlers::management_token::proxy_client(
        deployment.id,
        std::time::Duration::from_secs(10),
    )
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("HTTP client init failed: {}", e)))?;

    let resp =
        client.get(&url).send().await.map_err(|e| {
            ApiError::Internal(anyhow::anyhow!("Recorder proxy fetch failed: {}", e))
        })?;

    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.bytes().await.map_err(|e| {
        ApiError::Internal(anyhow::anyhow!("Recorder proxy read body failed: {}", e))
    })?;

    let mut builder = axum::http::Response::builder().status(status);
    if let Some(content_type) = headers.get(axum::http::header::CONTENT_TYPE) {
        builder = builder.header(axum::http::header::CONTENT_TYPE, content_type);
    }
    builder.body(axum::body::Body::from(body)).map_err(|e| {
        ApiError::Internal(anyhow::anyhow!("Recorder proxy response build failed: {}", e))
    })
}

/// Proxy a list/get to the deployment's state-machine API. Mirrors
/// `proxy_to_deployment_recorder` exactly — the only difference is the
/// upstream path is `/__mockforge/api/state-machines/*`. Kept as a thin
/// wrapper so the call sites read the same way as the recorder ones.
async fn proxy_to_deployment_state_machines(
    deployment: &HostedMock,
    path_and_query: &str,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let base = deployment.internal_url.as_deref().or(deployment.deployment_url.as_deref());
    let Some(base) = base else {
        return Err(ApiError::InvalidRequest("Deployment has no resolved URL yet".to_string()));
    };
    let url = format!("{}{}", base.trim_end_matches('/'), path_and_query);

    let client = crate::handlers::management_token::proxy_client(
        deployment.id,
        std::time::Duration::from_secs(10),
    )
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("HTTP client init failed: {}", e)))?;

    let resp = client.get(&url).send().await.map_err(|e| {
        ApiError::Internal(anyhow::anyhow!("State-machine proxy fetch failed: {}", e))
    })?;
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.bytes().await.map_err(|e| {
        ApiError::Internal(anyhow::anyhow!("State-machine proxy read body failed: {}", e))
    })?;

    let mut builder = axum::http::Response::builder().status(status);
    if let Some(ct) = headers.get(axum::http::header::CONTENT_TYPE) {
        builder = builder.header(axum::http::header::CONTENT_TYPE, ct);
    }
    builder.body(axum::body::Body::from(body)).map_err(|e| {
        ApiError::Internal(anyhow::anyhow!("State-machine proxy response build failed: {}", e))
    })
}

/// List state machines configured on a hosted-mock deployment. Proxies
/// `GET /__mockforge/api/state-machines` on the deployed instance.
pub async fn list_deployment_state_machines(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let deployment = check_org_access(&state, user_id, &headers, deployment_id).await?;
    proxy_to_deployment_state_machines(&deployment, "/__mockforge/api/state-machines").await
}

/// Get a single state machine definition. Proxies the deployment's
/// `GET /__mockforge/api/state-machines/{resource_type}`.
pub async fn get_deployment_state_machine(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path((deployment_id, resource_type)): Path<(Uuid, String)>,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let deployment = check_org_access(&state, user_id, &headers, deployment_id).await?;
    if resource_type.contains('/') || resource_type.contains('?') || resource_type.contains('#') {
        return Err(ApiError::InvalidRequest("Invalid resource type".to_string()));
    }
    let path = format!("/__mockforge/api/state-machines/{}", urlencoding::encode(&resource_type));
    proxy_to_deployment_state_machines(&deployment, &path).await
}

/// List instances of state machines on the deployment. Proxies
/// `GET /__mockforge/api/state-machines/instances`.
pub async fn list_deployment_state_machine_instances(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let deployment = check_org_access(&state, user_id, &headers, deployment_id).await?;
    proxy_to_deployment_state_machines(&deployment, "/__mockforge/api/state-machines/instances")
        .await
}

#[derive(Debug, Deserialize)]
pub struct RecorderCapturesQuery {
    pub limit: Option<u32>,
    pub since: Option<String>,
}

/// List recently captured request/response pairs for a deployment.
///
/// Reads from the cloud-side `runtime_captures` mirror (#234 part 2)
/// when the deployment has any synced rows; falls back to proxying the
/// deployment's `/api/recorder/requests` for older deployments that
/// haven't been redeployed onto the cloud-sync image. Once a deployment
/// has shipped at least one capture, we never proxy again — the
/// Postgres path is faster (no extra hop) and durable across restart.
pub async fn list_recorder_captures(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
    Query(params): Query<RecorderCapturesQuery>,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    let deployment =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move { Ok(HostedMock::find_by_id(&mut **tx, deployment_id).await?) })
        })
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }

    // If this deployment has synced any captures, always serve from
    // Postgres. The EXISTS check is index-bound (single row probe on
    // the `(deployment_id, occurred_at DESC)` index) and adds <1ms.
    //
    // Both reads are bound to `org_ctx.org_id`, which was verified to own the
    // deployment above (runtime_captures is RLS-forced via hosted_mocks).
    let limit = params.limit.unwrap_or(100).min(500) as i64;
    let since = params
        .since
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc));
    let synced =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move {
                let has_synced: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM runtime_captures WHERE deployment_id = $1 LIMIT 1)",
                )
                .bind(deployment_id)
                .fetch_one(&mut **tx)
                .await?;
                if !has_synced {
                    return Ok(None);
                }
                Ok(Some(list_cloud_captures(tx, deployment_id, limit, since).await?))
            })
        })
        .await?;

    if let Some(captures) = synced {
        let body = serde_json::to_vec(&captures).map_err(|e| {
            ApiError::InvalidRequest(format!("Failed to serialize captures: {}", e))
        })?;
        return Ok(axum::http::Response::builder()
            .status(axum::http::StatusCode::OK)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body))
            .unwrap());
    }

    let mut qs = String::from("/api/recorder/requests");
    let mut sep = '?';
    if let Some(limit) = params.limit {
        qs.push(sep);
        qs.push_str(&format!("limit={}", limit));
        sep = '&';
    }
    if let Some(since) = params.since.as_deref() {
        qs.push(sep);
        qs.push_str(&format!("since={}", urlencoding::encode(since)));
    }

    let _ = state;
    proxy_to_deployment_recorder(&deployment, &qs).await
}

/// Cloud-Postgres list query mapped into the same shape the recorder
/// proxy emits. Kept private — callers go through `list_recorder_captures`.
async fn list_cloud_captures(
    executor: &mut sqlx::PgConnection,
    deployment_id: Uuid,
    limit: i64,
    since: Option<DateTime<Utc>>,
) -> sqlx::Result<Vec<serde_json::Value>> {
    type Row = (
        String,         // capture_id
        String,         // protocol
        DateTime<Utc>,  // occurred_at
        String,         // method
        String,         // path
        Option<String>, // query_params
        String,         // request_headers
        Option<String>, // request_body
        String,         // request_body_encoding
        Option<String>, // client_ip
        Option<String>, // trace_id
        Option<String>, // span_id
        Option<i64>,    // duration_ms
        Option<i32>,    // status_code
        Option<String>, // tags
    );

    let rows: Vec<Row> = if let Some(since) = since {
        sqlx::query_as(
            r#"
            SELECT capture_id, protocol, occurred_at, method, path, query_params,
                   request_headers, request_body, request_body_encoding,
                   client_ip, trace_id, span_id, duration_ms, status_code, tags
            FROM runtime_captures
            WHERE deployment_id = $1 AND occurred_at > $2
            ORDER BY occurred_at DESC
            LIMIT $3
            "#,
        )
        .bind(deployment_id)
        .bind(since)
        .bind(limit)
        .fetch_all(&mut *executor)
        .await?
    } else {
        sqlx::query_as(
            r#"
            SELECT capture_id, protocol, occurred_at, method, path, query_params,
                   request_headers, request_body, request_body_encoding,
                   client_ip, trace_id, span_id, duration_ms, status_code, tags
            FROM runtime_captures
            WHERE deployment_id = $1
            ORDER BY occurred_at DESC
            LIMIT $2
            "#,
        )
        .bind(deployment_id)
        .bind(limit)
        .fetch_all(&mut *executor)
        .await?
    };

    let captures = rows
        .into_iter()
        .map(|r| {
            serde_json::json!({
                "id": r.0,
                "protocol": r.1,
                "timestamp": r.2,
                "method": r.3,
                "path": r.4,
                "query_params": r.5,
                "headers": r.6,
                "body": r.7,
                "body_encoding": r.8,
                "client_ip": r.9,
                "trace_id": r.10,
                "span_id": r.11,
                "duration_ms": r.12,
                "status_code": r.13,
                "tags": r.14,
            })
        })
        .collect();
    Ok(captures)
}

/// Get a single capture by id. Cloud-Postgres-first; falls through to
/// the deployment proxy when the row hasn't synced.
pub async fn get_recorder_capture(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path((deployment_id, capture_id)): Path<(Uuid, String)>,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    let deployment =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move { Ok(HostedMock::find_by_id(&mut **tx, deployment_id).await?) })
        })
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }

    // Validate the capture id is path-safe — defence in depth even though
    // we already URL-encode below.
    if capture_id.contains('/') || capture_id.contains('?') || capture_id.contains('#') {
        return Err(ApiError::InvalidRequest("Invalid capture id".to_string()));
    }

    // Bound to the org verified to own the deployment above.
    let capture_id_c = capture_id.clone();
    let cloud_row =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move {
                Ok(fetch_cloud_capture(&mut **tx, deployment_id, &capture_id_c).await?)
            })
        })
        .await?;
    if let Some(row) = cloud_row {
        let body = serde_json::to_vec(&row)
            .map_err(|e| ApiError::InvalidRequest(format!("Failed to serialize capture: {}", e)))?;
        return Ok(axum::http::Response::builder()
            .status(axum::http::StatusCode::OK)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body))
            .unwrap());
    }

    let path = format!("/api/recorder/requests/{}", urlencoding::encode(&capture_id));
    let _ = state;
    proxy_to_deployment_recorder(&deployment, &path).await
}

/// Single-row counterpart to `list_cloud_captures`. Returns None when
/// the capture isn't in cloud Postgres — caller can then proxy.
async fn fetch_cloud_capture(
    executor: impl sqlx::PgExecutor<'_>,
    deployment_id: Uuid,
    capture_id: &str,
) -> sqlx::Result<Option<serde_json::Value>> {
    type Row = (
        String,
        String,
        DateTime<Utc>,
        String,
        String,
        Option<String>,
        String,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i32>,
        Option<String>,
    );
    let row: Option<Row> = sqlx::query_as(
        r#"
        SELECT capture_id, protocol, occurred_at, method, path, query_params,
               request_headers, request_body, request_body_encoding,
               client_ip, trace_id, span_id, duration_ms, status_code, tags
        FROM runtime_captures
        WHERE deployment_id = $1 AND capture_id = $2
        LIMIT 1
        "#,
    )
    .bind(deployment_id)
    .bind(capture_id)
    .fetch_optional(executor)
    .await?;
    Ok(row.map(|r| {
        serde_json::json!({
            "id": r.0,
            "protocol": r.1,
            "timestamp": r.2,
            "method": r.3,
            "path": r.4,
            "query_params": r.5,
            "headers": r.6,
            "body": r.7,
            "body_encoding": r.8,
            "client_ip": r.9,
            "trace_id": r.10,
            "span_id": r.11,
            "duration_ms": r.12,
            "status_code": r.13,
            "tags": r.14,
        })
    }))
}

/// Get the response body associated with a capture. Recorder splits the
/// request and response on separate endpoints so callers can paginate
/// requests cheaply without dragging response payloads along.
pub async fn get_recorder_capture_response(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path((deployment_id, capture_id)): Path<(Uuid, String)>,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    let deployment =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move { Ok(HostedMock::find_by_id(&mut **tx, deployment_id).await?) })
        })
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }

    if capture_id.contains('/') || capture_id.contains('?') || capture_id.contains('#') {
        return Err(ApiError::InvalidRequest("Invalid capture id".to_string()));
    }

    // Bound to the org verified to own the deployment above.
    let capture_id_c = capture_id.clone();
    let cloud_row =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move {
                Ok(fetch_cloud_capture_response(&mut **tx, deployment_id, &capture_id_c).await?)
            })
        })
        .await?;
    if let Some(row) = cloud_row {
        let body = serde_json::to_vec(&row).map_err(|e| {
            ApiError::InvalidRequest(format!("Failed to serialize response: {}", e))
        })?;
        return Ok(axum::http::Response::builder()
            .status(axum::http::StatusCode::OK)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body))
            .unwrap());
    }

    let path = format!("/api/recorder/requests/{}/response", urlencoding::encode(&capture_id));
    let _ = state;
    proxy_to_deployment_recorder(&deployment, &path).await
}

/// Fetch the response side of a capture from cloud Postgres. Returns
/// None when the row isn't synced or the response side hasn't been
/// recorded yet (request-only exchanges).
async fn fetch_cloud_capture_response(
    executor: impl sqlx::PgExecutor<'_>,
    deployment_id: Uuid,
    capture_id: &str,
) -> sqlx::Result<Option<serde_json::Value>> {
    type Row = (Option<i32>, Option<String>, Option<String>, Option<String>, Option<i64>);
    let row: Option<Row> = sqlx::query_as(
        r#"
        SELECT response_status_code, response_headers, response_body,
               response_body_encoding, response_size_bytes
        FROM runtime_captures
        WHERE deployment_id = $1 AND capture_id = $2
        LIMIT 1
        "#,
    )
    .bind(deployment_id)
    .bind(capture_id)
    .fetch_optional(executor)
    .await?;
    Ok(row.and_then(|r| {
        let status_code = r.0?;
        Some(serde_json::json!({
            "status_code": status_code,
            "headers": r.1.unwrap_or_else(|| "{}".to_string()),
            "body": r.2,
            "body_encoding": r.3.unwrap_or_else(|| "utf8".to_string()),
            "size_bytes": r.4.unwrap_or(0),
        }))
    }))
}

/// Proxy a POST to the deployment's recorder API. Used by the
/// enable/disable/clear mutations below — same auth model as the GET
/// proxies (user JWT gates access; the deployment itself has no
/// per-user auth on `/api/recorder/*`).
async fn proxy_post_to_deployment_recorder(
    deployment: &HostedMock,
    path: &str,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let base = deployment.internal_url.as_deref().or(deployment.deployment_url.as_deref());
    let Some(base) = base else {
        return Err(ApiError::InvalidRequest("Deployment has no resolved URL yet".to_string()));
    };
    let url = format!("{}{}", base.trim_end_matches('/'), path);

    let client = crate::handlers::management_token::proxy_client(
        deployment.id,
        std::time::Duration::from_secs(10),
    )
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("HTTP client init failed: {}", e)))?;

    let resp =
        client.post(&url).send().await.map_err(|e| {
            ApiError::Internal(anyhow::anyhow!("Recorder proxy POST failed: {}", e))
        })?;

    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.bytes().await.map_err(|e| {
        ApiError::Internal(anyhow::anyhow!("Recorder proxy read body failed: {}", e))
    })?;

    let mut builder = axum::http::Response::builder().status(status);
    if let Some(content_type) = headers.get(axum::http::header::CONTENT_TYPE) {
        builder = builder.header(axum::http::header::CONTENT_TYPE, content_type);
    }
    builder.body(axum::body::Body::from(body)).map_err(|e| {
        ApiError::Internal(anyhow::anyhow!("Recorder proxy response build failed: {}", e))
    })
}

async fn check_org_access(
    state: &AppState,
    user_id: Uuid,
    headers: &HeaderMap,
    deployment_id: Uuid,
) -> ApiResult<HostedMock> {
    let org_ctx = resolve_org_context(state, user_id, headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    let deployment =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move { Ok(HostedMock::find_by_id(&mut **tx, deployment_id).await?) })
        })
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }
    Ok(deployment)
}

/// Get current recorder enabled state. Proxies GET /api/recorder/status so
/// the UI's Captures tab can render the toggle as a real read+write — the
/// Enable/Disable buttons used to be fire-and-forget with no read side.
pub async fn get_recorder_status(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let deployment = check_org_access(&state, user_id, &headers, deployment_id).await?;
    proxy_to_deployment_recorder(&deployment, "/api/recorder/status").await
}

/// Enable recording on the deployment. Proxies POST /api/recorder/enable.
pub async fn enable_recorder(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let deployment = check_org_access(&state, user_id, &headers, deployment_id).await?;
    proxy_post_to_deployment_recorder(&deployment, "/api/recorder/enable").await
}

/// Disable recording on the deployment. Proxies POST /api/recorder/disable.
pub async fn disable_recorder(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let deployment = check_org_access(&state, user_id, &headers, deployment_id).await?;
    proxy_post_to_deployment_recorder(&deployment, "/api/recorder/disable").await
}

/// Clear all captures on the deployment. Proxies DELETE /api/recorder/clear.
/// Note: the deployment's clear endpoint is DELETE; we POST through to it
/// here because typing the verb at the cloud layer doesn't change much
/// and POST is friendlier for browser fetch without preflight.
pub async fn clear_recorder(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let deployment = check_org_access(&state, user_id, &headers, deployment_id).await?;
    // Build a DELETE on the wire since that's what the recorder defines.
    let base = deployment.internal_url.as_deref().or(deployment.deployment_url.as_deref());
    let Some(base) = base else {
        return Err(ApiError::InvalidRequest("Deployment has no resolved URL yet".to_string()));
    };
    let url = format!("{}/api/recorder/clear", base.trim_end_matches('/'));
    let client = crate::handlers::management_token::proxy_client(
        deployment.id,
        std::time::Duration::from_secs(10),
    )
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("HTTP client init failed: {}", e)))?;
    let resp =
        client.delete(&url).send().await.map_err(|e| {
            ApiError::Internal(anyhow::anyhow!("Recorder clear proxy failed: {}", e))
        })?;
    let status = resp.status();
    let headers_resp = resp.headers().clone();
    let body = resp.bytes().await.map_err(|e| {
        ApiError::Internal(anyhow::anyhow!("Recorder clear read body failed: {}", e))
    })?;
    let mut builder = axum::http::Response::builder().status(status);
    if let Some(content_type) = headers_resp.get(axum::http::header::CONTENT_TYPE) {
        builder = builder.header(axum::http::header::CONTENT_TYPE, content_type);
    }
    builder.body(axum::body::Body::from(body)).map_err(|e| {
        ApiError::Internal(anyhow::anyhow!("Recorder clear response build failed: {}", e))
    })
}

/// Replay a captured request against the deployment. The recorder
/// records the request envelope; replay re-executes it and returns the
/// fresh response — useful for "did the bug we captured get fixed yet"
/// or "check whether a chaos rule still triggers."
pub async fn replay_recorder_capture(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path((deployment_id, capture_id)): Path<(Uuid, String)>,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let deployment = check_org_access(&state, user_id, &headers, deployment_id).await?;
    if capture_id.contains('/') || capture_id.contains('?') || capture_id.contains('#') {
        return Err(ApiError::InvalidRequest("Invalid capture id".to_string()));
    }
    let path = format!("/api/recorder/replay/{}", urlencoding::encode(&capture_id));
    proxy_post_to_deployment_recorder(&deployment, &path).await
}

/// Export the deployment's recorder captures as HAR. Proxies the
/// recorder's existing `/api/recorder/export/har` endpoint and forwards
/// the response unchanged. The browser handles the download via a blob
/// URL on the UI side.
pub async fn export_recorder_captures_har(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    let deployment =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move { Ok(HostedMock::find_by_id(&mut **tx, deployment_id).await?) })
        })
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }

    let _ = state;
    proxy_to_deployment_recorder(&deployment, "/api/recorder/export/har").await
}

/// Export the deployment's recorder captures as JSONL — one
/// `RecordedExchange` per line, all protocols. Companion to the HAR
/// export. JSONL is the format the local `mockforge-cli replay` reads,
/// so this is the round-trip path: capture in cloud → download → replay
/// locally.
pub async fn export_recorder_captures_jsonl(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<axum::http::Response<axum::body::Body>> {
    let deployment = check_org_access(&state, user_id, &headers, deployment_id).await?;
    proxy_to_deployment_recorder(&deployment, "/api/recorder/export/jsonl").await
}

/// Get deployment metrics
pub async fn get_deployment_metrics(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<Json<MetricsResponse>> {
    // Resolve org context
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    // Get deployment
    let deployment =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move { Ok(HostedMock::find_by_id(&mut **tx, deployment_id).await?) })
        })
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    // Verify access
    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "You don't have access to this deployment".to_string(),
        ));
    }

    // Prefer live metrics from Fly Managed Prometheus when configured.
    // Falls back to the local `deployment_metrics` table when:
    //   * Fly Prometheus env vars aren't set (dev / self-hosted), or
    //   * the query fails (transient network / auth error).
    if let Some(client) = crate::fly_metrics::global() {
        let app_name = deployment.fly_app_name();
        match client.snapshot_for_app(&app_name).await {
            Ok(snap) => {
                use chrono::Datelike;
                let now = Utc::now().date_naive();
                let period_start =
                    chrono::NaiveDate::from_ymd_opt(now.year(), now.month(), 1).unwrap_or(now);
                return Ok(Json(MetricsResponse {
                    requests: snap.requests,
                    requests_2xx: snap.requests_2xx,
                    requests_4xx: snap.requests_4xx,
                    requests_5xx: snap.requests_5xx,
                    egress_bytes: snap.egress_bytes,
                    avg_response_time_ms: snap.avg_response_time_ms,
                    period_start,
                }));
            }
            Err(err) => {
                tracing::warn!(
                    app_name = %app_name,
                    error = %err,
                    "Fly Prometheus metrics query failed; falling back to local counters"
                );
            }
        }
    }

    // Fallback: return the local aggregate counters. Until the in-container
    // log shipper lands (#232) this table has no writer and returns zeros.
    let metrics =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move {
                Ok(DeploymentMetrics::get_or_create_current(tx, deployment_id).await?)
            })
        })
        .await?;

    Ok(Json(MetricsResponse::from(metrics)))
}

/// Upload an OpenAPI spec file for use in a hosted mock deployment
pub async fn upload_spec(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> ApiResult<Json<SpecUploadResponse>> {
    // Resolve org context
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    // Check permission
    let checker = PermissionChecker::new(&state);
    checker
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockCreate)
        .await?;

    // Extract file from multipart
    let mut file_data: Option<Vec<u8>> = None;
    let mut file_name = String::from("spec");

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::InvalidRequest(format!("Failed to read multipart field: {}", e)))?
    {
        if field.name() == Some("file") || field.name() == Some("spec") {
            if let Some(name) = field.file_name() {
                file_name =
                    name.to_string().replace(".yaml", "").replace(".yml", "").replace(".json", "");
            }
            let data = field.bytes().await.map_err(|e| {
                ApiError::InvalidRequest(format!("Failed to read file data: {}", e))
            })?;

            // Validate it's valid JSON or YAML OpenAPI spec
            let content = String::from_utf8(data.to_vec()).map_err(|_| {
                ApiError::InvalidRequest("File must be valid UTF-8 text".to_string())
            })?;

            // Try to parse as JSON first, then YAML
            let spec_value: serde_json::Value =
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) {
                    v
                } else if let Ok(v) = serde_yaml::from_str::<serde_json::Value>(&content) {
                    v
                } else {
                    return Err(ApiError::InvalidRequest(
                        "File must be a valid JSON or YAML OpenAPI specification".to_string(),
                    ));
                };

            // Basic OpenAPI validation - check for required fields
            if spec_value.get("openapi").is_none() && spec_value.get("swagger").is_none() {
                return Err(ApiError::InvalidRequest(
                    "File must contain an 'openapi' or 'swagger' field".to_string(),
                ));
            }

            // Always store as JSON
            let json_data = serde_json::to_vec_pretty(&spec_value).map_err(|e| {
                ApiError::Internal(anyhow::anyhow!("Failed to serialize spec: {}", e))
            })?;

            file_data = Some(json_data);
        }
    }

    let data = file_data.ok_or_else(|| {
        ApiError::InvalidRequest("No 'file' or 'spec' field in upload".to_string())
    })?;

    // Upload to storage
    let url = state
        .storage
        .upload_spec(&org_ctx.org_id.to_string(), &file_name, data)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("Failed to upload spec: {}", e)))?;

    Ok(Json(SpecUploadResponse { url }))
}

#[derive(Debug, Serialize)]
pub struct SpecUploadResponse {
    pub url: String,
}

// Request/Response types

#[derive(Debug, Deserialize)]
pub struct CreateDeploymentRequest {
    pub name: String,
    pub slug: Option<String>,
    pub description: Option<String>,
    pub project_id: Option<Uuid>,
    /// Explicit tenant-owned attribution; omitted means unassigned.
    pub workspace_id: Option<Uuid>,
    /// Snapshot this service's routes into the hosted configuration.
    #[serde(default)]
    pub service_id: Option<Uuid>,
    #[serde(default)]
    pub enforce_auth: Option<bool>,
    pub config_json: serde_json::Value,
    pub openapi_spec_url: Option<String>,
    pub region: Option<String>,
    /// Protocols to expose on the deployment. HTTP is implicit and always
    /// included. Items beyond Free-tier (gRPC, brokers) require a higher
    /// plan and are rejected at create time if the org isn't entitled.
    /// Persisted into `config_json["enabled_protocols"]`.
    #[serde(default)]
    pub enabled_protocols: Option<Vec<crate::models::Protocol>>,
    /// Optional upstream URL the deployment proxies to when the reality
    /// slider is > 0 (#222). When unset, the slider is a no-op and
    /// responses always come from the mock. Persisted into
    /// `config_json["upstream_url"]`.
    #[serde(default)]
    pub upstream_url: Option<String>,
    /// Persist successful CRUD mutations across hosted runtime requests.
    #[serde(default)]
    pub stateful: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateStatusRequest {
    pub status: String,
    pub error_message: Option<String>,
    pub deployment_url: Option<String>,
    pub internal_url: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DeploymentResponse {
    pub workspace_id: Option<Uuid>,
    pub service_id: Option<Uuid>,
    pub service_revision: Option<String>,
    pub service_name: Option<String>,
    pub service_out_of_date: bool,
    pub id: Uuid,
    pub org_id: Uuid,
    pub project_id: Option<Uuid>,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub status: String,
    pub deployment_url: Option<String>,
    pub openapi_spec_url: Option<String>,
    pub region: String,
    pub instance_type: String,
    pub health_status: String,
    pub error_message: Option<String>,
    pub enabled_protocols: Vec<crate::models::Protocol>,
    /// Upstream URL the deployment proxies to when the reality slider is > 0.
    /// Persisted inside `config_json["upstream_url"]`; surfaced here so the
    /// UI can display and (eventually) edit it without reparsing config_json.
    pub upstream_url: Option<String>,
    pub stateful: bool,
    /// Whether calls must carry the credentials the spec declares.
    pub enforce_auth: bool,
    /// Whether the deployed spec requires credentials on any operation.
    /// `null` when the registry holds no copy of the spec to read.
    pub spec_declares_security: Option<bool>,
    /// Whether `enforce_auth` protects anything: true only when the served
    /// spec snapshot declares a credential to require (#1981). False with
    /// auth on means the mock is publicly reachable. `null` when unknown: a
    /// mock outside the shared runtime, or a snapshot that doesn't match the
    /// spec source until the next deploy.
    pub auth_effective: Option<bool>,
    /// With auth on, how many of the served spec's operations still answer
    /// without credentials because the spec marks them public (#1981).
    /// 0 with auth off; `null` when `auth_effective` is.
    pub public_operation_count: Option<usize>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<HostedMock> for DeploymentResponse {
    fn from(mock: HostedMock) -> Self {
        let status = mock.status().to_string();
        let health_status = mock.health_status().to_string();
        let enabled_protocols = mock.enabled_protocols();
        let upstream_url = mock.upstream_url();
        let stateful = mock.stateful;
        let enforce_auth = mock.enforce_auth;
        let spec_declares_security = spec_security::declared(&mock);
        let auth = crate::deployment::local_runtime::auth_report(&mock);
        Self {
            workspace_id: None,
            service_id: mock.service_id,
            service_revision: mock.service_revision,
            service_name: None,
            service_out_of_date: false,
            id: mock.id,
            org_id: mock.org_id,
            project_id: mock.project_id,
            name: mock.name,
            slug: mock.slug,
            description: mock.description,
            status,
            deployment_url: mock.deployment_url,
            openapi_spec_url: mock.openapi_spec_url,
            region: mock.region,
            instance_type: mock.instance_type,
            health_status,
            error_message: mock.error_message,
            enabled_protocols,
            upstream_url,
            stateful,
            enforce_auth,
            spec_declares_security,
            auth_effective: auth.effective,
            public_operation_count: auth.public_operations,
            created_at: mock.created_at,
            updated_at: mock.updated_at,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct LogResponse {
    pub id: Uuid,
    pub level: String,
    pub message: String,
    pub metadata: serde_json::Value,
    pub created_at: DateTime<Utc>,
}

impl From<DeploymentLog> for LogResponse {
    fn from(log: DeploymentLog) -> Self {
        Self {
            id: log.id,
            level: log.level,
            message: log.message,
            metadata: log.metadata_json,
            created_at: log.created_at,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct MetricsResponse {
    pub requests: i64,
    pub requests_2xx: i64,
    pub requests_4xx: i64,
    pub requests_5xx: i64,
    pub egress_bytes: i64,
    pub avg_response_time_ms: i64,
    pub period_start: chrono::NaiveDate,
}

impl From<DeploymentMetrics> for MetricsResponse {
    fn from(metrics: DeploymentMetrics) -> Self {
        Self {
            requests: metrics.requests,
            requests_2xx: metrics.requests_2xx,
            requests_4xx: metrics.requests_4xx,
            requests_5xx: metrics.requests_5xx,
            egress_bytes: metrics.egress_bytes,
            avg_response_time_ms: metrics.avg_response_time_ms,
            period_start: metrics.period_start,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct SetDomainRequest {
    pub domain: String,
}

/// Set a custom domain for a deployment.
///
/// Adds a TLS certificate on the registry server Fly.io app so that
/// `<slug>.<domain>` terminates TLS here, then the proxy fallback
/// handler forwards traffic to the deployment's internal URL.
pub async fn set_domain(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
    Json(request): Json<SetDomainRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    // Resolve org context
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    // Check permission
    let checker = PermissionChecker::new(&state);
    checker
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockCreate)
        .await?;

    // Get deployment
    let deployment =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move { Ok(HostedMock::find_by_id(&mut **tx, deployment_id).await?) })
        })
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;

    // Verify ownership
    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest("Deployment not found".to_string()));
    }

    let hostname = format!("{}.{}", deployment.slug, request.domain);

    // Update deployment URL to use the custom domain. A wildcard TLS cert
    // on the registry app covers all subdomains, so no per-deployment
    // certificate management is needed. Persist `custom_domain` in
    // metadata_json so we have an authoritative read-side for the lifecycle
    // endpoints below — `deployment_url` alone is ambiguous (it could be a
    // MOCKFORGE_MOCKS_DOMAIN-based default).
    let new_url = format!("https://{}", hostname);
    // #832: UPDATE-by-id under the org GUC so the hosted_mocks RLS policy
    // scopes it to the caller's org. Clone the bound values (both are reused
    // in the response below).
    let new_url_c = new_url.clone();
    let hostname_c = hostname.clone();
    crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
        Box::pin(async move {
            sqlx::query(
                r#"
        UPDATE hosted_mocks
        SET deployment_url = $1,
            metadata_json = jsonb_set(
                COALESCE(metadata_json, '{}'::jsonb),
                '{custom_domain}',
                to_jsonb($2::text)
            ),
            updated_at = NOW()
        WHERE id = $3
        "#,
            )
            .bind(&new_url_c)
            .bind(&hostname_c)
            .bind(deployment_id)
            .execute(&mut **tx)
            .await
            .map(|_| ())
            .map_err(Into::into)
        })
    })
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("Failed to update deployment URL: {}", e)))?;

    log_deployment_event(
        state.db.runtime_pool(),
        org_ctx.org_id,
        deployment_id,
        "info",
        &format!("Custom domain set: {}", hostname),
        None,
    )
    .await
    .ok();

    Ok(Json(serde_json::json!({
        "hostname": hostname,
        "deployment_url": new_url,
    })))
}

/// Read the currently bound custom domain for a deployment, if any. Returns
/// `{ "hostname": null }` when the deployment is on its default URL.
pub async fn get_custom_domain(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let deployment = check_org_access(&state, user_id, &headers, deployment_id).await?;
    let hostname = deployment
        .metadata_json
        .get("custom_domain")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    Ok(Json(serde_json::json!({
        "hostname": hostname,
        "deployment_url": deployment.deployment_url,
    })))
}

/// Remove the custom domain mapping. Reverts `deployment_url` to the
/// MOCKFORGE_MOCKS_DOMAIN-based default if configured, or the Fly.io
/// default `https://<fly_app>.fly.dev` otherwise. The wildcard TLS cert
/// on the registry app stays — there is no per-deployment cert to clean
/// up because the set path never created one.
pub async fn clear_custom_domain(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    let checker = PermissionChecker::new(&state);
    checker
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockCreate)
        .await?;

    let deployment =
        crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
            Box::pin(async move { Ok(HostedMock::find_by_id(&mut **tx, deployment_id).await?) })
        })
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;
    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest("Deployment not found".to_string()));
    }

    let app_name = deployment.fly_app_name();
    let default_url = if let Ok(domain) = std::env::var("MOCKFORGE_MOCKS_DOMAIN") {
        format!("https://{}.{}", deployment.slug, domain)
    } else {
        format!("https://{}.fly.dev", app_name)
    };

    // #832: UPDATE-by-id under the org GUC so the hosted_mocks RLS policy
    // scopes it to the caller's org. Clone default_url (reused in the response).
    let default_url_c = default_url.clone();
    crate::store::with_org_context(state.db.runtime_pool(), org_ctx.org_id, move |tx| {
        Box::pin(async move {
            sqlx::query(
                r#"
        UPDATE hosted_mocks
        SET deployment_url = $1,
            metadata_json = COALESCE(metadata_json, '{}'::jsonb) - 'custom_domain',
            updated_at = NOW()
        WHERE id = $2
        "#,
            )
            .bind(&default_url_c)
            .bind(deployment_id)
            .execute(&mut **tx)
            .await
            .map(|_| ())
            .map_err(Into::into)
        })
    })
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("Failed to clear custom domain: {}", e)))?;

    log_deployment_event(
        state.db.runtime_pool(),
        org_ctx.org_id,
        deployment_id,
        "info",
        "Custom domain removed",
        None,
    )
    .await
    .ok();

    Ok(Json(serde_json::json!({
        "hostname": serde_json::Value::Null,
        "deployment_url": default_url,
    })))
}

// ─── Smoke-test trigger (Issue #392) ─────────────────────────────────

/// Optional overrides on the smoke run. Both fields fall back to the
/// runner's executor defaults when omitted (5s latency budget, GET-only).
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TriggerSmokeRunRequest {
    /// Per-route latency assertion ceiling, in milliseconds.
    pub latency_budget_ms: Option<u64>,
    /// HTTP methods to probe. Defaults to `["GET"]` at the executor.
    /// Currently only GET has been thought through — POST/PUT/PATCH need
    /// a body source which v1 doesn't have.
    pub methods: Option<Vec<String>>,
}

/// `POST /api/v1/hosted-mocks/{deployment_id}/smoke-runs`
///
/// Triggers a smoke test against a hosted-mock deployment. Reuses the
/// existing `test_runs` lifecycle with `kind = "smoke"` so smokes share
/// the runner pool, concurrency cap, and runner_seconds metering with
/// every other run kind. The runner-side `SmokeTestExecutor` (see
/// `crates/mockforge-test-runner/src/executors/smoke.rs`) walks the
/// deployment's OpenAPI spec, probes each declared route against the
/// deployment's public URL, and reports `route_pass` / `route_fail`
/// events back via the internal callbacks.
///
/// Authorization: caller must hold `Permission::HostedMockUpdate` on
/// the deployment's org. Cross-org access surfaces as
/// "Deployment not found" rather than "forbidden" (matches the
/// convention in `delete_deployment`).
///
/// Failure modes (all 400 InvalidRequest):
///   - Deployment not found / not in caller's org.
///   - Deployment is not in `running` status — running smoke against a
///     deployment that's still provisioning or has crashed gives
///     misleading red routes that aren't actually regressions.
///   - Deployment has no `deployment_url` (still being provisioned).
///   - Deployment has no `openapi_spec_url` (no spec uploaded yet).
pub async fn trigger_smoke_run(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path(deployment_id): Path<Uuid>,
    headers: HeaderMap,
    body: Option<Json<TriggerSmokeRunRequest>>,
) -> ApiResult<Json<TestRun>> {
    let req = body.map(|Json(r)| r).unwrap_or_default();

    // ─── Auth + deployment lookup ────────────────────────────────
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;

    let checker = PermissionChecker::new(&state);
    checker
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockUpdate)
        .await?;

    let deployment = state
        .store
        .find_hosted_mock_by_id(deployment_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;
    if deployment.org_id != org_ctx.org_id {
        // Hide existence from non-members of the deployment's org.
        return Err(ApiError::InvalidRequest("Deployment not found".to_string()));
    }
    if deployment.status != "active" {
        // `active` is the canonical "deployment is up + serving" status
        // (see `DeploymentStatus::Active` in mockforge-registry-core).
        // Anything else (`pending`, `deploying`, `stopped`, `failed`,
        // `deleting`) means we'd be probing a deployment that isn't
        // actually serving traffic — every route would surface as a
        // misleading red.
        return Err(ApiError::InvalidRequest(format!(
            "Deployment is in '{}' status; smoke runs require 'active'",
            deployment.status,
        )));
    }

    // ─── Plan-limit gate (shared with every other test_run kind) ──
    let limits = crate::handlers::usage::effective_limits(&state, &org_ctx.org).await?;
    let max_concurrent = limits.get("max_concurrent_runs").and_then(|v| v.as_i64()).unwrap_or(0);
    if max_concurrent == 0 {
        return Err(ApiError::ResourceLimitExceeded(
            "Test execution is not enabled on this plan".into(),
        ));
    }
    if max_concurrent > 0 {
        let org_id = org_ctx.org_id;
        let inflight = crate::store::with_org_context(state.db.runtime_pool(), org_id, move |tx| {
            Box::pin(async move { Ok(TestRun::count_inflight(tx, org_id).await?) })
        })
        .await?;
        if inflight.total() >= max_concurrent {
            return Err(ApiError::ResourceLimitExceeded(format!(
                "Concurrent run limit reached ({}/{}).",
                inflight.total(),
                max_concurrent,
            )));
        }
    }

    // ─── Build the runner payload ────────────────────────────────
    let mut payload = build_smoke_payload(&deployment, &req)?;
    if let Some(spec_url) = payload["openapi_spec_url"].as_str() {
        let spec_url = state
            .storage
            .fetch_spec_url(spec_url, deployment.org_id, crate::storage::RUNNER_FETCH_TTL)
            .await;
        payload["openapi_spec_url"] = spec_url.into();
    }

    // ─── Enqueue test_runs row ───────────────────────────────────
    let (run_org_id, suite_id) = (org_ctx.org_id, deployment.id);
    let run = crate::store::with_org_context(state.db.runtime_pool(), run_org_id, move |tx| {
        Box::pin(async move {
            Ok(TestRun::enqueue(
                &mut **tx,
                EnqueueTestRun {
                    suite_id,
                    org_id: run_org_id,
                    kind: "smoke",
                    triggered_by: "manual",
                    triggered_by_user: Some(user_id),
                    git_ref: None,
                    git_sha: None,
                },
            )
            .await?)
        })
    })
    .await?;

    // ─── Push onto the Redis queue for the runner ────────────────
    if let Err(e) = crate::run_queue::enqueue(
        state.redis.as_ref(),
        crate::run_queue::EnqueuedJob {
            run_id: run.id,
            org_id: run.org_id,
            source_id: deployment.id,
            kind: "smoke",
            payload,
        },
    )
    .await
    {
        // Match the chaos handler's behaviour: log the failure but still
        // return the queued row. The runner will pick it up when the
        // queue is healthy again, and the test_runs status reflects that
        // it never left 'queued' in the meantime.
        tracing::error!(run_id = %run.id, error = %e, "failed to enqueue smoke run");
    }

    Ok(Json(run))
}

/// Build the JSON payload the runner's `SmokeTestExecutor` consumes.
/// Pre-flight validates that the deployment has the URLs the executor
/// needs (base + spec) so a "missing field" doesn't surface as a
/// runner-side `errored` run after queueing.
fn build_smoke_payload(
    deployment: &HostedMock,
    req: &TriggerSmokeRunRequest,
) -> ApiResult<serde_json::Value> {
    let base_url =
        deployment.deployment_url.as_deref().filter(|s| !s.is_empty()).ok_or_else(|| {
            ApiError::InvalidRequest(
                "Deployment has no public URL — wait for the deploy to finish before running smoke"
                    .to_string(),
            )
        })?;
    let spec_url =
        deployment
            .openapi_spec_url
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ApiError::InvalidRequest(
                    "Deployment has no OpenAPI spec — upload one before running smoke".to_string(),
                )
            })?;

    let mut payload = serde_json::json!({
        "deployment_id": deployment.id,
        "base_url": base_url,
        "openapi_spec_url": spec_url,
    });
    let obj = payload
        .as_object_mut()
        .expect("payload was constructed as an object on the line above");

    if let Some(budget) = req.latency_budget_ms {
        obj.insert("latency_budget_ms".into(), budget.into());
    }
    if let Some(methods) = req.methods.as_ref() {
        // `to_value` on a Vec<String> is infallible in practice, but
        // bail with a clean error rather than panic if it ever isn't.
        let v = serde_json::to_value(methods)
            .map_err(|e| ApiError::InvalidRequest(format!("invalid methods array: {e}")))?;
        obj.insert("methods".into(), v);
    }

    Ok(payload)
}

#[cfg(test)]
mod smoke_trigger_tests {
    use super::*;

    fn deployment_with(
        status: &str,
        deployment_url: Option<&str>,
        spec_url: Option<&str>,
    ) -> HostedMock {
        // Construct the full struct rather than `..Default::default()`:
        // HostedMock doesn't impl Default, and listing every field
        // explicitly means a future schema column addition triggers a
        // compile error here so the test gets a chance to opt in.
        HostedMock {
            id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            project_id: None,
            workspace_id: None,
            service_id: None,
            service_revision: None,
            name: "test".to_string(),
            slug: "test".to_string(),
            description: None,
            config_json: serde_json::json!({}),
            stateful: false,
            openapi_spec_url: spec_url.map(String::from),
            enforce_auth: true,
            status: status.to_string(),
            deployment_url: deployment_url.map(String::from),
            internal_url: None,
            region: "iad".to_string(),
            instance_type: "shared-cpu-1x".to_string(),
            health_check_url: None,
            last_health_check: None,
            health_status: "unknown".to_string(),
            error_message: None,
            metadata_json: serde_json::json!({}),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            deleted_at: None,
        }
    }

    #[test]
    fn build_smoke_payload_uses_deployment_urls() {
        let dep = deployment_with(
            "running",
            Some("https://my-mock.fly.dev"),
            Some("https://specs.example.com/abc.json"),
        );
        let req = TriggerSmokeRunRequest::default();
        let payload = build_smoke_payload(&dep, &req).unwrap();
        assert_eq!(payload["base_url"], "https://my-mock.fly.dev");
        assert_eq!(payload["openapi_spec_url"], "https://specs.example.com/abc.json");
        assert_eq!(payload["deployment_id"], serde_json::json!(dep.id));
        assert!(payload.get("latency_budget_ms").is_none());
        assert!(payload.get("methods").is_none());
    }

    #[test]
    fn build_smoke_payload_passes_overrides() {
        let dep = deployment_with("running", Some("https://x"), Some("https://y"));
        let req = TriggerSmokeRunRequest {
            latency_budget_ms: Some(2000),
            methods: Some(vec!["GET".into(), "HEAD".into()]),
        };
        let payload = build_smoke_payload(&dep, &req).unwrap();
        assert_eq!(payload["latency_budget_ms"], 2000);
        assert_eq!(payload["methods"], serde_json::json!(["GET", "HEAD"]));
    }

    #[test]
    fn build_smoke_payload_rejects_missing_deployment_url() {
        let dep = deployment_with("running", None, Some("https://y"));
        let err = build_smoke_payload(&dep, &TriggerSmokeRunRequest::default()).unwrap_err();
        match err {
            ApiError::InvalidRequest(msg) => assert!(msg.contains("public URL")),
            other => panic!("expected InvalidRequest, got {other:?}"),
        }
    }

    #[test]
    fn build_smoke_payload_rejects_empty_deployment_url() {
        let dep = deployment_with("running", Some(""), Some("https://y"));
        assert!(matches!(
            build_smoke_payload(&dep, &TriggerSmokeRunRequest::default()),
            Err(ApiError::InvalidRequest(_))
        ));
    }

    #[test]
    fn build_smoke_payload_rejects_missing_spec_url() {
        let dep = deployment_with("running", Some("https://x"), None);
        let err = build_smoke_payload(&dep, &TriggerSmokeRunRequest::default()).unwrap_err();
        match err {
            ApiError::InvalidRequest(msg) => assert!(msg.contains("OpenAPI spec")),
            other => panic!("expected InvalidRequest, got {other:?}"),
        }
    }
}
