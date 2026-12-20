//! Workspace import preview/execute + autocomplete for environment variables.
//!
//! The mockforge-core importers are marked deprecated (they're slated to move into their
//! own crate). Silence those warnings at the module level — we're intentionally using them.
#![allow(deprecated)]

use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::FromRow;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

use crate::{
    error::{ApiError, ApiResult},
    middleware::{resolve_org_context, AuthUser},
    models::{
        cloud_service::CloudService,
        workspace_environment::{WorkspaceEnvVariable, WorkspaceEnvironment},
        workspace_folder::WorkspaceFolder,
        workspace_request::WorkspaceRequest,
        CloudWorkspace,
    },
    store::with_org_context,
    AppState,
};

async fn require_workspace(
    state: &AppState,
    user_id: Uuid,
    headers: &HeaderMap,
    workspace_id: Uuid,
) -> ApiResult<Uuid> {
    let org_ctx = resolve_org_context(state, user_id, headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;
    let workspace = with_org_context(state.db.runtime_pool(), org_ctx.org_id, |tx| {
        Box::pin(async move { Ok(CloudWorkspace::find_by_id(&mut **tx, workspace_id).await?) })
    })
    .await?
    .ok_or_else(|| ApiError::InvalidRequest("Workspace not found".to_string()))?;
    if workspace.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest(
            "Workspace does not belong to this organization".to_string(),
        ));
    }
    Ok(org_ctx.org_id)
}

// ---------- Parsed-route IR ----------
//
// All four importers produce subtly different shapes. We normalize to a single flat
// representation so preview + execute share code.

#[derive(Debug, Clone, Serialize)]
pub struct ParsedRoute {
    pub method: String,
    pub path: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub headers: HashMap<String, String>,
    pub body: Option<String>,
    pub status_code: u16,
    pub response: ParsedResponse,
}

#[derive(Debug, Clone, Serialize)]
pub struct ParsedResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: String,
}

#[derive(Debug, Serialize)]
pub struct ImportSpecInfo {
    pub title: String,
    pub version: String,
    pub spec_type: String,
}

#[derive(Debug, Serialize)]
pub struct PreviewResponse {
    pub success: bool,
    pub routes: Vec<ParsedRoute>,
    pub variables: HashMap<String, String>,
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec: Option<ImportSpecInfo>,
}

#[derive(Debug, Deserialize)]
pub struct ImportRequestBody {
    pub format: String,
    pub data: String,
    #[serde(default)]
    pub folder_id: Option<Uuid>,
    #[serde(default)]
    pub create_folders: bool,
    #[serde(default)]
    pub selected_routes: Option<Vec<usize>>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub service_id: Option<Uuid>,
    #[serde(default)]
    pub new_service_name: Option<String>,
}

fn openapi_spec_type(data: &str) -> Option<String> {
    let root: serde_json::Value =
        serde_json::from_str(data).or_else(|_| serde_yaml::from_str(data)).ok()?;
    if let Some(version) = root.get("openapi").and_then(|value| value.as_str()) {
        return Some(format!("OpenAPI {version}"));
    }
    if let Some(version) = root.get("swagger").and_then(|value| value.as_str()) {
        return Some(format!("Swagger {version}"));
    }
    None
}

fn body_to_string(body: &serde_json::Value) -> String {
    match body {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn parse(
    format: &str,
    data: &str,
    base_url: Option<&str>,
    environment: Option<&str>,
) -> ApiResult<PreviewResponse> {
    use mockforge_core::import::{
        import_curl_commands, import_insomnia_export, import_openapi_spec,
        import_postman_collection,
    };

    match format.to_lowercase().as_str() {
        "postman" => {
            #[allow(deprecated)]
            let result = import_postman_collection(data, base_url)
                .map_err(|e| ApiError::InvalidRequest(format!("Postman import failed: {e}")))?;
            let routes = result
                .routes
                .into_iter()
                .map(|r| ParsedRoute {
                    method: r.method,
                    path: r.path,
                    name: None,
                    description: None,
                    headers: r.headers,
                    body: r.body,
                    status_code: r.response.status,
                    response: ParsedResponse {
                        status: r.response.status,
                        headers: r.response.headers,
                        body: body_to_string(&r.response.body),
                    },
                })
                .collect();
            Ok(PreviewResponse {
                success: true,
                routes,
                variables: result.variables,
                warnings: result.warnings,
                spec: None,
            })
        }
        "insomnia" => {
            #[allow(deprecated)]
            let result = import_insomnia_export(data, environment)
                .map_err(|e| ApiError::InvalidRequest(format!("Insomnia import failed: {e}")))?;
            let routes = result
                .routes
                .into_iter()
                .map(|r| ParsedRoute {
                    method: r.method,
                    path: r.path,
                    name: None,
                    description: None,
                    headers: r.headers,
                    body: r.body,
                    status_code: r.response.status,
                    response: ParsedResponse {
                        status: r.response.status,
                        headers: r.response.headers,
                        body: body_to_string(&r.response.body),
                    },
                })
                .collect();
            Ok(PreviewResponse {
                success: true,
                routes,
                variables: result.variables,
                warnings: result.warnings,
                spec: None,
            })
        }
        "curl" => {
            #[allow(deprecated)]
            let result = import_curl_commands(data, base_url)
                .map_err(|e| ApiError::InvalidRequest(format!("cURL import failed: {e}")))?;
            let routes = result
                .routes
                .into_iter()
                .map(|r| ParsedRoute {
                    method: r.method,
                    path: r.path,
                    name: None,
                    description: None,
                    headers: r.headers,
                    body: r.body,
                    status_code: r.response.status,
                    response: ParsedResponse {
                        status: r.response.status,
                        headers: r.response.headers,
                        body: body_to_string(&r.response.body),
                    },
                })
                .collect();
            Ok(PreviewResponse {
                success: true,
                routes,
                variables: HashMap::new(),
                warnings: result.warnings,
                spec: None,
            })
        }
        "openapi" | "swagger" => {
            let result = import_openapi_spec(data, base_url)
                .map_err(|e| ApiError::InvalidRequest(format!("OpenAPI import failed: {e}")))?;
            let spec = ImportSpecInfo {
                title: result.spec_info.title.clone(),
                version: result.spec_info.version.clone(),
                spec_type: openapi_spec_type(data)
                    .unwrap_or_else(|| format!("OpenAPI {}", result.spec_info.openapi_version)),
            };
            let routes = result
                .routes
                .into_iter()
                .map(|r| ParsedRoute {
                    method: r.method,
                    path: r.path,
                    name: None,
                    description: None,
                    headers: r.headers,
                    body: r.body,
                    status_code: r.response.status,
                    response: ParsedResponse {
                        status: r.response.status,
                        headers: r.response.headers,
                        body: body_to_string(&r.response.body),
                    },
                })
                .collect();
            Ok(PreviewResponse {
                success: true,
                routes,
                variables: HashMap::new(),
                warnings: result.warnings,
                spec: Some(spec),
            })
        }
        other => Err(ApiError::InvalidRequest(format!(
            "Unsupported import format '{other}'. Expected one of: postman, insomnia, curl, openapi"
        ))),
    }
}

fn service_route_from_parsed(route: &ParsedRoute) -> serde_json::Value {
    json!({
        "id": Uuid::new_v4().to_string(),
        "method": route.method.to_uppercase(),
        "path": route.path,
        "enabled": true,
        "response": {
            "status": route.response.status,
            "headers": route.response.headers,
            "body": route.response.body,
        }
    })
}

fn append_service_routes(
    existing: &serde_json::Value,
    parsed_routes: &[ParsedRoute],
    selected: Option<&[usize]>,
) -> ApiResult<(serde_json::Value, usize, usize)> {
    let routes = existing
        .as_array()
        .ok_or_else(|| ApiError::InvalidRequest("Service routes are malformed".to_string()))?
        .clone();
    Ok(append_service_routes_to(routes, parsed_routes, selected))
}

/// Append the selected parsed routes, skipping any whose method and path the
/// service already has. Returns the new list and the added and skipped counts.
fn append_service_routes_to(
    mut routes: Vec<serde_json::Value>,
    parsed_routes: &[ParsedRoute],
    selected: Option<&[usize]>,
) -> (serde_json::Value, usize, usize) {
    let mut seen: HashSet<(String, String)> = routes
        .iter()
        .filter_map(|route| {
            Some((
                route.get("method")?.as_str()?.to_uppercase(),
                route.get("path")?.as_str()?.to_string(),
            ))
        })
        .collect();
    let mut added = 0usize;
    let mut skipped = 0usize;

    for (idx, route) in parsed_routes.iter().enumerate() {
        if let Some(selected) = selected {
            if !selected.contains(&idx) {
                continue;
            }
        }
        let key = (route.method.to_uppercase(), route.path.clone());
        if !seen.insert(key) {
            skipped += 1;
            continue;
        }
        routes.push(service_route_from_parsed(route));
        added += 1;
    }

    (serde_json::Value::Array(routes), added, skipped)
}

/// POST /api/v1/import/preview
pub async fn preview_import(
    State(_state): State<AppState>,
    AuthUser(_user_id): AuthUser,
    _headers: HeaderMap,
    Json(request): Json<ImportRequestBody>,
) -> ApiResult<Json<PreviewResponse>> {
    let preview = parse(
        &request.format,
        &request.data,
        request.base_url.as_deref(),
        request.environment.as_deref(),
    )?;
    Ok(Json(preview))
}

/// POST /api/v1/workspaces/{workspace_id}/import
pub async fn import_to_workspace(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(workspace_id): Path<Uuid>,
    Json(request): Json<ImportRequestBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let org_id = require_workspace(&state, user_id, &headers, workspace_id).await?;

    // Parent folder check (if caller specified one)
    if let Some(folder_id) = request.folder_id {
        let folder = with_org_context(state.db.runtime_pool(), org_id, |tx| {
            Box::pin(async move { Ok(WorkspaceFolder::find_by_id(&mut **tx, folder_id).await?) })
        })
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Folder not found".to_string()))?;
        if folder.workspace_id != workspace_id {
            return Err(ApiError::InvalidRequest(
                "Folder does not belong to this workspace".to_string(),
            ));
        }
    }

    let create_folders = request.create_folders;
    let selected = request.selected_routes.clone();
    let parsed = parse(
        &request.format,
        &request.data,
        request.base_url.as_deref(),
        request.environment.as_deref(),
    )?;

    if request.service_id.is_some() && request.new_service_name.is_some() {
        return Err(ApiError::InvalidRequest(
            "Specify either service_id or new_service_name, not both".to_string(),
        ));
    }
    let new_service_name = request
        .new_service_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    if request.new_service_name.is_some() && new_service_name.is_none() {
        return Err(ApiError::InvalidRequest("New service name is required".to_string()));
    }

    let service_target = if let Some(service_id) = request.service_id {
        let service = state
            .store
            .find_cloud_service_by_id(service_id)
            .await?
            .ok_or_else(|| ApiError::InvalidRequest("Service not found".to_string()))?;
        if service.org_id != org_id {
            return Err(ApiError::InvalidRequest(
                "Service does not belong to this organization".to_string(),
            ));
        }
        Some(service)
    } else if let Some(name) = new_service_name {
        Some(
            state
                .store
                .create_cloud_service(org_id, Some(workspace_id), user_id, &name, "", "")
                .await?,
        )
    } else {
        None
    };
    // Reject a service whose stored routes are not a list before touching it.
    // The routes are read again under a row lock inside the transaction below,
    // so a concurrent edit to the service is merged with, not overwritten.
    if let Some(service) = service_target.as_ref() {
        append_service_routes(&service.routes, &[], None)?;
    }
    let service_target_id = service_target.as_ref().map(|service| service.id);
    let selected_for_service = request.selected_routes.clone();
    let filename = request
        .filename
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    let source_format = request.format.to_lowercase();

    let parent_folder_id = request.folder_id;
    // All rows of one import share a single org-bound transaction.
    let import_outcome = with_org_context(state.db.runtime_pool(), org_id, |tx| {
        Box::pin(async move {
            // Optionally bucket routes into one folder per HTTP method.
            let method_folder_cache: HashMap<String, Uuid> = if create_folders {
                let mut cache = HashMap::new();
                let mut unique_methods: Vec<String> =
                    parsed.routes.iter().map(|r| r.method.to_uppercase()).collect();
                unique_methods.sort();
                unique_methods.dedup();
                for method in unique_methods {
                    let folder = WorkspaceFolder::create(
                        &mut **tx,
                        workspace_id,
                        parent_folder_id,
                        &method,
                        &format!("Imported {method} routes"),
                    )
                    .await?;
                    cache.insert(method, folder.id);
                }
                cache
            } else {
                HashMap::new()
            };

            let mut service_update = None;
            if let Some(service_id) = service_target_id {
                let current: serde_json::Value = sqlx::query_scalar(
                    "SELECT routes FROM services WHERE id = $1 AND org_id = $2 FOR UPDATE",
                )
                .bind(service_id)
                .bind(org_id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(crate::error::StoreError::NotFound)?;
                let (routes, added, skipped) = append_service_routes_to(
                    current.as_array().cloned().unwrap_or_default(),
                    &parsed.routes,
                    selected_for_service.as_deref(),
                );
                if added > 0 {
                    CloudService::update(
                        &mut **tx,
                        service_id,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(&routes),
                        None,
                    )
                    .await?
                    .ok_or(crate::error::StoreError::NotFound)?;
                }
                service_update = Some((service_id, added, skipped));
            }

            let mut imported = 0usize;
            for (idx, route) in parsed.routes.iter().enumerate() {
                if let Some(ref sel) = selected {
                    if !sel.contains(&idx) {
                        continue;
                    }
                }

                let method_upper = route.method.to_uppercase();
                let target_folder = if create_folders {
                    method_folder_cache.get(&method_upper).copied()
                } else {
                    parent_folder_id
                };

                let name = route
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("{} {}", method_upper, route.path));
                let req_headers = serde_json::to_value(&route.headers).unwrap_or(json!({}));
                let resp_headers =
                    serde_json::to_value(&route.response.headers).unwrap_or(json!({}));

                WorkspaceRequest::create(
                    &mut **tx,
                    workspace_id,
                    target_folder,
                    &name,
                    route.description.as_deref().unwrap_or(""),
                    &method_upper,
                    &route.path,
                    route.response.status as i32,
                    &route.response.body,
                    &req_headers,
                    &resp_headers,
                )
                .await?;
                imported += 1;
            }

            let (service_id, routes_added, routes_skipped) = service_update
                .map(|(service_id, added, skipped)| (Some(service_id), added, skipped))
                .unwrap_or((None, 0, 0));
            sqlx::query(
                r#"
                INSERT INTO import_history
                    (org_id, workspace_id, service_id, source_format, filename, routes_imported, routes_skipped, created_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                "#,
            )
            .bind(org_id)
            .bind(workspace_id)
            .bind(service_id)
            .bind(&source_format)
            .bind(&filename)
            .bind(imported as i32)
            .bind(routes_skipped as i32)
            .bind(user_id)
            .execute(&mut **tx)
            .await?;

            Ok((
                imported,
                parsed.warnings,
                service_id,
                routes_added,
                routes_skipped,
            ))
        })
    })
    .await?;
    let (imported, warnings, response_service_id, routes_added, routes_skipped) = import_outcome;

    Ok(Json(json!({
        "success": true,
        "imported": imported,
        "service_id": response_service_id,
        "routes_added": routes_added,
        "routes_skipped": routes_skipped,
        "warnings": warnings,
    })))
}

#[derive(Debug, Serialize, FromRow)]
pub struct ImportHistoryRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub workspace_id: Option<Uuid>,
    pub service_id: Option<Uuid>,
    pub source_format: String,
    pub filename: Option<String>,
    pub routes_imported: i32,
    pub routes_skipped: i32,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

/// GET /api/v1/workspaces/{workspace_id}/import-history
pub async fn list_import_history(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(workspace_id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let org_id = require_workspace(&state, user_id, &headers, workspace_id).await?;
    let rows: Vec<ImportHistoryRow> = with_org_context(state.db.runtime_pool(), org_id, |tx| {
        Box::pin(async move {
            Ok(sqlx::query_as::<_, ImportHistoryRow>(
                r#"
                SELECT id, org_id, workspace_id, service_id, source_format, filename,
                       routes_imported, routes_skipped, created_by, created_at
                FROM import_history
                WHERE org_id = $1 AND workspace_id = $2
                ORDER BY created_at DESC
                LIMIT 50
                "#,
            )
            .bind(org_id)
            .bind(workspace_id)
            .fetch_all(&mut **tx)
            .await?)
        })
    })
    .await?;
    let total = rows.len();

    Ok(Json(json!({
        "imports": rows,
        "total": total,
    })))
}

// ---------- Autocomplete ----------

#[derive(Debug, Deserialize)]
pub struct AutocompleteRequest {
    pub input: String,
    pub cursor_position: usize,
    #[serde(default)]
    pub context: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AutocompleteSuggestion {
    pub text: String,
    pub display_text: String,
    pub kind: String,
    pub documentation: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AutocompleteResponse {
    pub suggestions: Vec<AutocompleteSuggestion>,
    pub start_position: usize,
    pub end_position: usize,
}

/// Find the `{{` before cursor and the `}}` after it (if any).
fn detect_template_span(input: &str, cursor: usize) -> Option<(usize, usize, String)> {
    let chars: Vec<char> = input.chars().collect();
    let cursor = cursor.min(chars.len());

    // Walk left looking for `{{` that isn't already closed before the cursor.
    let mut i = cursor;
    while i >= 2 {
        if chars[i - 1] == '{' && chars[i - 2] == '{' {
            let start = i - 2;
            // Find matching close after cursor, if any.
            let mut end = cursor;
            let mut j = cursor;
            while j + 1 < chars.len() {
                if chars[j] == '}' && chars[j + 1] == '}' {
                    end = j + 2;
                    break;
                }
                j += 1;
            }
            let fragment: String = chars[start + 2..cursor].iter().collect();
            return Some((start, end.max(cursor), fragment));
        }
        if chars[i - 1] == '}' && i >= 2 && chars[i - 2] == '}' {
            // Just passed the end of a template.
            return None;
        }
        i -= 1;
    }
    None
}

/// POST /api/v1/workspaces/{workspace_id}/autocomplete
pub async fn autocomplete(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(workspace_id): Path<Uuid>,
    Json(request): Json<AutocompleteRequest>,
) -> ApiResult<Json<AutocompleteResponse>> {
    let org_id = require_workspace(&state, user_id, &headers, workspace_id).await?;

    let span = detect_template_span(&request.input, request.cursor_position);
    let (start, end, prefix) = match span {
        Some(s) => s,
        None => {
            return Ok(Json(AutocompleteResponse {
                suggestions: Vec::new(),
                start_position: request.cursor_position,
                end_position: request.cursor_position,
            }));
        }
    };

    // Collect variable names from the active environment (fallback: every env in the workspace).
    // Load the candidate environments and their variables in one org-bound
    // transaction; the prefix filtering below is pure.
    let env_vars: Vec<(WorkspaceEnvironment, Vec<WorkspaceEnvVariable>)> =
        with_org_context(state.db.runtime_pool(), org_id, |tx| {
            Box::pin(async move {
                let envs = WorkspaceEnvironment::list_by_workspace(&mut **tx, workspace_id).await?;
                let active = envs.iter().position(|e| e.is_active);
                let source_envs: Vec<WorkspaceEnvironment> = match active {
                    Some(idx) => vec![envs[idx].clone()],
                    None => envs,
                };
                let mut out = Vec::with_capacity(source_envs.len());
                for env in source_envs {
                    let vars = WorkspaceEnvVariable::list_by_environment(&mut **tx, env.id).await?;
                    out.push((env, vars));
                }
                Ok(out)
            })
        })
        .await?;

    let mut seen = HashSet::new();
    let mut suggestions: Vec<AutocompleteSuggestion> = Vec::new();

    for (env, vars) in env_vars {
        for var in vars {
            if !var.name.starts_with(&prefix) {
                continue;
            }
            if !seen.insert(var.name.clone()) {
                continue;
            }
            suggestions.push(AutocompleteSuggestion {
                text: var.name.clone(),
                display_text: var.name.clone(),
                kind: "variable".to_string(),
                documentation: Some(format!("From environment '{}'", env.name)),
            });
        }
    }

    Ok(Json(AutocompleteResponse {
        suggestions,
        start_position: start + 2,
        end_position: end.saturating_sub(2).max(start + 2),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parsed_route(method: &str, path: &str, status: u16, body: &str) -> ParsedRoute {
        ParsedRoute {
            method: method.to_string(),
            path: path.to_string(),
            name: None,
            description: None,
            headers: HashMap::new(),
            body: None,
            status_code: status,
            response: ParsedResponse {
                status,
                headers: HashMap::from([(
                    "content-type".to_string(),
                    "application/json".to_string(),
                )]),
                body: body.to_string(),
            },
        }
    }

    #[test]
    fn openapi_preview_carries_spec_metadata_for_the_service_name_default() {
        let preview = parse(
            "openapi",
            "openapi: 3.0.3\ninfo:\n  title: Claims Processing API\n  version: 2.4.1\npaths:\n  /claims:\n    get:\n      responses:\n        '200':\n          description: OK\n",
            None,
            None,
        )
        .unwrap();
        let spec = preview.spec.as_ref().unwrap();

        assert_eq!(spec.title, "Claims Processing API");
        assert_eq!(spec.version, "2.4.1");
        assert_eq!(spec.spec_type, "OpenAPI 3.0.3");
    }

    #[test]
    fn parsed_route_becomes_an_enabled_service_route_with_its_nested_response() {
        let converted = service_route_from_parsed(&parsed_route(
            "post",
            "/claims/:claimId",
            201,
            "{\"claimId\":\"c-1\"}",
        ));

        assert!(Uuid::parse_str(converted["id"].as_str().unwrap()).is_ok());
        assert_eq!(converted["method"], "POST");
        assert_eq!(converted["path"], "/claims/:claimId");
        assert_eq!(converted["enabled"], true);
        assert_eq!(converted["response"]["status"], 201);
        assert_eq!(converted["response"]["headers"], json!({"content-type": "application/json"}));
        assert_eq!(converted["response"]["body"], "{\"claimId\":\"c-1\"}");
    }

    #[test]
    fn appending_service_routes_skips_duplicate_method_and_path() {
        let existing = json!([
            {"id": "existing", "method": "GET", "path": "/claims", "enabled": true}
        ]);
        let parsed = vec![
            parsed_route("GET", "/claims", 200, "[]"),
            parsed_route("post", "/claims", 201, "{}"),
            parsed_route("get", "/claims", 200, "[]"),
        ];

        let (routes, added, skipped) = append_service_routes(&existing, &parsed, None).unwrap();

        assert_eq!(added, 1);
        assert_eq!(skipped, 2);
        assert_eq!(routes.as_array().unwrap().len(), 2);
        assert_eq!(routes[0]["id"], "existing");
        assert_eq!(routes[1]["method"], "POST");
        assert_eq!(routes[1]["path"], "/claims");
    }
}
