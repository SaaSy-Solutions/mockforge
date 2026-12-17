//! A hosted mock is deployed into the workspace the caller selected, and only
//! into one the caller may deploy into (#1905).
//!
//! The picker in the deploy dialog sends `workspace_id` with
//! `POST /api/v1/hosted-mocks`. These tests follow it from the handler to the
//! stored row, and then through the reads the deployments page uses.

use super::{organization, state};

use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use mockforge_registry_server::{
    error::ApiError,
    handlers::hosted_mocks::{
        create_deployment, get_deployment, list_deployments, CreateDeploymentRequest,
        DeploymentResponse,
    },
    middleware::AuthUser,
    models::{Organization, Plan},
    store::{PgRegistryStore, RegistryStore, CURRENT_ORG},
    AppState,
};
use serde_json::json;
use uuid::Uuid;

fn headers(org: &Organization) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("X-Organization-Id", org.id.to_string().parse().unwrap());
    headers
}

fn deploy_into(workspace: Option<Uuid>) -> CreateDeploymentRequest {
    serde_json::from_value(json!({
        "name": "Workspace fixture",
        "config_json": {},
        "workspace_id": workspace,
    }))
    .unwrap()
}

async fn workspace(state: &AppState, org: &Organization, name: &str, active: bool) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO workspaces (org_id, name, created_by, is_active) VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(org.id)
    .bind(name)
    .bind(org.owner_id)
    .bind(active)
    .fetch_one(state.db.pool())
    .await
    .unwrap()
}

async fn deployments(state: &AppState, org: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM hosted_mocks WHERE org_id = $1 AND deleted_at IS NULL")
        .bind(org)
        .fetch_one(state.db.pool())
        .await
        .unwrap()
}

async fn create(
    state: &AppState,
    caller: Uuid,
    org: &Organization,
    workspace: Option<Uuid>,
) -> Result<DeploymentResponse, ApiError> {
    CURRENT_ORG
        .scope(
            org.id,
            create_deployment(
                State(state.clone()),
                AuthUser(caller),
                headers(org),
                Json(deploy_into(workspace)),
            ),
        )
        .await
        .map(|Json(response)| response)
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn deploy_lands_in_the_workspace_the_caller_selected() {
    let state = state().await;
    let org = organization(&state, Plan::Pro).await;
    // The organization's active workspace is not the one being chosen, so a
    // handler that fell back to a default would be caught here.
    workspace(&state, &org, "Active", true).await;
    let selected = workspace(&state, &org, "Selected", false).await;

    let created = create(&state, org.owner_id, &org, Some(selected)).await.unwrap();

    assert_eq!(created.workspace_id, Some(selected));
    let stored: Option<Uuid> =
        sqlx::query_scalar("SELECT workspace_id FROM hosted_mocks WHERE id = $1")
            .bind(created.id)
            .fetch_one(state.db.pool())
            .await
            .unwrap();
    assert_eq!(
        stored,
        Some(selected),
        "the row must carry the workspace that was sent, not the active one"
    );

    // What the page reads back: the list, and the deployment's own detail.
    let listed = CURRENT_ORG
        .scope(
            org.id,
            list_deployments(State(state.clone()), AuthUser(org.owner_id), headers(&org)),
        )
        .await
        .unwrap()
        .0;
    assert_eq!(
        listed.iter().find(|row| row.id == created.id).unwrap().workspace_id,
        Some(selected)
    );
    let fetched = CURRENT_ORG
        .scope(
            org.id,
            get_deployment(
                State(state.clone()),
                AuthUser(org.owner_id),
                headers(&org),
                Path(created.id),
            ),
        )
        .await
        .unwrap()
        .0;
    assert_eq!(fetched.workspace_id, Some(selected));

    // Left unset, a deployment stays outside every workspace.
    let unassigned = create(&state, org.owner_id, &org, None).await.unwrap();
    assert_eq!(unassigned.workspace_id, None);
    assert_eq!(deployments(&state, org.id).await, 2);
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn deploy_is_refused_for_a_workspace_the_caller_cannot_deploy_into() {
    let state = state().await;
    let org = organization(&state, Plan::Pro).await;
    let other = organization(&state, Plan::Pro).await;
    let own = workspace(&state, &org, "Own", false).await;
    let foreign = workspace(&state, &other, "Foreign", false).await;

    // Another organization's workspace, and one that does not exist.
    for inaccessible in [foreign, Uuid::new_v4()] {
        let refused = create(&state, org.owner_id, &org, Some(inaccessible)).await.unwrap_err();
        assert!(
            matches!(refused, ApiError::InvalidRequest(_)),
            "a workspace outside the organization was accepted"
        );
    }

    // A member may read the organization, but may not create hosted mocks.
    let tag = Uuid::new_v4().simple().to_string();
    let member = PgRegistryStore::new(state.db.pool().clone())
        .create_user(&tag, &format!("{tag}@example.invalid"), "disabled-test-account")
        .await
        .unwrap();
    sqlx::query("INSERT INTO org_members (org_id, user_id, role) VALUES ($1, $2, 'member')")
        .bind(org.id)
        .bind(member.id)
        .execute(state.db.pool())
        .await
        .unwrap();
    let refused = create(&state, member.id, &org, Some(own)).await.unwrap_err();
    assert!(
        matches!(refused, ApiError::PermissionDenied),
        "a member without hosted mock create was accepted"
    );

    // Someone who is not in the organization at all.
    let outsider = organization(&state, Plan::Pro).await;
    let refused = create(&state, outsider.owner_id, &org, Some(own)).await.unwrap_err();
    assert!(
        matches!(refused, ApiError::InvalidRequest(_)),
        "a caller outside the organization was accepted"
    );

    assert_eq!(
        deployments(&state, org.id).await,
        0,
        "a refused deploy must leave no deployment behind"
    );

    // The owner may deploy into the workspace the others were refused for.
    let created = create(&state, org.owner_id, &org, Some(own)).await.unwrap();
    assert_eq!(created.workspace_id, Some(own));
    assert_eq!(deployments(&state, org.id).await, 1);
}
