//! Response override rules for a hosted mock.
//!
//! The registry is the source of truth: rules live in the deployment's
//! `metadata_json.override_rules`, reach new machines through the
//! `MOCKFORGE_HTTP_OVERRIDES` env var, and are pushed to a running machine's
//! admin server (`{app}.internal:9080/__mockforge/overrides`, private 6PN)
//! on every save. A mock this registry serves itself has no machine to push
//! to: it compiles the stored rules into the router it builds for the
//! deployment, which every save drops so the next request builds it afresh.

use std::time::Duration;

use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use mockforge_core::{OverrideRule, Overrides, PatchOp};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    error::{ApiError, ApiResult},
    handlers::resilience::{admin_base_url, authorize_deployment},
    middleware::{permission_check::PermissionChecker, permissions::Permission, AuthUser},
    models::HostedMock,
    AppState,
};

const METADATA_KEY: &str = "override_rules";
const PUSH_TIMEOUT: Duration = Duration::from_secs(3);

/// Whether the runtime serving the mock picked up a saved rule set
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeSync {
    /// The mock is answering with the new rules now: this registry serves it
    /// and reads the stored rules on its next request, or its machine took
    /// the push
    Applied,
    /// The machine runs a MockForge version without the overrides API; the
    /// rules apply after the next redeploy
    Outdated,
    /// The machine could not be reached; the rules apply when it restarts
    Unreachable,
}

/// Request and response body for the overrides endpoints
#[derive(Debug, Serialize, Deserialize)]
pub struct OverrideRulesBody {
    /// Rules in application order
    pub rules: Vec<OverrideRule>,
}

/// Response to a save
#[derive(Debug, Serialize)]
pub struct SaveOverridesResponse {
    /// The stored rules
    pub rules: Vec<OverrideRule>,
    /// Whether the runtime serving the mock picked them up
    pub runtime: RuntimeSync,
}

/// The rules stored on a deployment. Malformed data reads as no rules.
pub fn stored_rules(deployment: &HostedMock) -> Vec<OverrideRule> {
    deployment
        .metadata_json
        .get(METADATA_KEY)
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default()
}

/// The `MOCKFORGE_HTTP_OVERRIDES` entry for a machine's env, if it has rules
pub fn overrides_env(deployment: &HostedMock) -> Option<(String, String)> {
    let rules = stored_rules(deployment);
    if rules.is_empty() {
        return None;
    }
    serde_json::to_string(&rules)
        .ok()
        .map(|json| (mockforge_core::overrides::OVERRIDES_INLINE_ENV.to_string(), json))
}

/// The most rules one hosted mock has
pub(crate) const MAX_RULES: usize = 50;
/// The most one rule takes, as JSON
pub(crate) const MAX_RULE_BYTES: usize = 64 * 1024;
/// The most a mock's rules take together, as JSON
pub(crate) const MAX_RULES_BYTES: usize = 512 * 1024;
/// The most a patch path has segments
pub(crate) const MAX_PATH_SEGMENTS: usize = 32;
/// The most a patch value nests
pub(crate) const MAX_PATCH_DEPTH: usize = 32;
/// The most a rule's condition takes, in bytes
pub(crate) const MAX_CONDITION_BYTES: usize = 512;

/// A rule the registry does not run, and what is past a limit
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkippedRule {
    /// Where the rule is in its set, from 0
    pub rule: usize,
    /// Which limit the rule is past
    pub reason: String,
}

impl std::fmt::Display for SkippedRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "rule {}: {}", self.rule, self.reason)
    }
}

/// The rules a hosted mock runs out of a stored set, and each of the others
/// with why it does not (#1972).
///
/// This registry runs a multitenant mock's rules in its own process, on every
/// response of that mock. One tenant's rules must then stay small enough, few
/// enough and shallow enough that they cost the process, and every other
/// tenant in it, nothing: a JSON pointer of a million segments builds an
/// object nothing can serialize without overflowing the stack, and a
/// condition nested a million deep is evaluated the same way. A hosted mock
/// has the same limits on a machine, so the same rules mean the same thing
/// wherever it runs.
///
/// The save API refuses a set with a rule left out here. A set that reaches
/// the registry another way, such as rules stored before the limits existed,
/// is served with the rules within them and without the others: a rule is
/// left out as soon as it is past a limit, and those before it still run.
pub(crate) fn within_limits(rules: &[OverrideRule]) -> (Vec<OverrideRule>, Vec<SkippedRule>) {
    let mut kept = Vec::with_capacity(rules.len());
    let mut skipped = Vec::new();
    let mut bytes = 0_usize;
    for (rule, stored) in rules.iter().enumerate() {
        let past = if kept.len() == MAX_RULES {
            Some(format!("a hosted mock has at most {MAX_RULES} rules"))
        } else {
            match measure(stored) {
                Err(reason) => Some(reason),
                Ok(size) if bytes + size > MAX_RULES_BYTES => Some(format!(
                    "with it a mock's rules are {} bytes; a hosted mock has at most \
                     {MAX_RULES_BYTES} bytes of rules",
                    bytes + size
                )),
                Ok(size) => {
                    bytes += size;
                    None
                }
            }
        };
        match past {
            Some(reason) => skipped.push(SkippedRule { rule, reason }),
            None => kept.push(stored.clone()),
        }
    }
    (kept, skipped)
}

/// A rule's size as JSON
fn rule_bytes(rule: &OverrideRule) -> usize {
    serde_json::to_vec(rule).map_or(usize::MAX, |json| json.len())
}

/// A rule's size as JSON, or the first limit the rule is past.
///
/// Nothing is written out until every depth limit has been checked, so a
/// value that nests past the stack is never serialized.
fn measure(rule: &OverrideRule) -> Result<usize, String> {
    for (index, op) in rule.patch.iter().enumerate() {
        let segments = op.path().bytes().filter(|byte| *byte == b'/').count();
        if segments > MAX_PATH_SEGMENTS {
            return Err(format!(
                "patch {index} has a path of {segments} segments; a hosted mock's paths have at \
                 most {MAX_PATH_SEGMENTS}"
            ));
        }
        let value = match op {
            PatchOp::Add { value, .. } | PatchOp::Replace { value, .. } => value,
            PatchOp::Remove { .. } => continue,
        };
        let nested = nesting(value);
        if nested > MAX_PATCH_DEPTH {
            return Err(format!(
                "patch {index} has a value nested {nested} deep; a hosted mock's patch values \
                 nest at most {MAX_PATCH_DEPTH} deep"
            ));
        }
    }
    if let Some(condition) = rule.when.as_deref().filter(|c| c.len() > MAX_CONDITION_BYTES) {
        return Err(format!(
            "the condition is {} bytes; a hosted mock's conditions have at most \
             {MAX_CONDITION_BYTES}",
            condition.len()
        ));
    }
    let size = rule_bytes(rule);
    if size > MAX_RULE_BYTES {
        return Err(format!(
            "the rule is {size} bytes; a hosted mock's rules have at most {MAX_RULE_BYTES}"
        ));
    }
    Ok(size)
}

/// How many objects and arrays deep a value goes, counted without recursing
/// into it. A value that is neither is 0 deep; `{"a": 1}` is 1 deep.
fn nesting(value: &serde_json::Value) -> usize {
    let mut deepest = 0;
    let mut pending = vec![(value, 0)];
    while let Some((value, at)) = pending.pop() {
        deepest = deepest.max(at);
        match value {
            serde_json::Value::Array(items) => {
                pending.extend(items.iter().map(|item| (item, at + 1)))
            }
            serde_json::Value::Object(fields) => {
                pending.extend(fields.values().map(|field| (field, at + 1)))
            }
            _ => {}
        }
    }
    deepest
}

/// `GET /api/v1/hosted-mocks/{deployment_id}/overrides`
pub async fn get_overrides(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path(deployment_id): Path<Uuid>,
    headers: HeaderMap,
) -> ApiResult<Json<OverrideRulesBody>> {
    let deployment = authorize_deployment(&state, user_id, &headers, deployment_id).await?;
    Ok(Json(OverrideRulesBody {
        rules: stored_rules(&deployment),
    }))
}

/// `PUT /api/v1/hosted-mocks/{deployment_id}/overrides`
pub async fn put_overrides(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path(deployment_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<OverrideRulesBody>,
) -> ApiResult<Json<SaveOverridesResponse>> {
    let deployment = authorize_deployment(&state, user_id, &headers, deployment_id).await?;
    PermissionChecker::new(&state)
        .require_permission(user_id, deployment.org_id, Permission::HostedMockUpdate)
        .await?;

    let validated =
        Overrides::new(body.rules).map_err(|e| ApiError::ValidationFailed(e.to_string()))?;
    let rules = validated.rules().to_vec();
    // The rules run on every response of the mock, in a machine or in this
    // registry's own process, so they are bounded wherever the mock runs.
    if let Some(skipped) = within_limits(&rules).1.first() {
        return Err(ApiError::ValidationFailed(skipped.to_string()));
    }
    let rules_json = serde_json::to_value(&rules)
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("serialize override rules: {e}")))?;

    // #832: write under the org GUC so the hosted_mocks RLS policy scopes the
    // UPDATE to the caller's org on the runtime (NOBYPASSRLS) pool.
    let deployment_id_c = deployment.id;
    let updated =
        crate::store::with_org_context(state.db.runtime_pool(), deployment.org_id, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "UPDATE hosted_mocks SET metadata_json = jsonb_set(\
                     COALESCE(metadata_json, '{}'::jsonb), '{override_rules}', $1, true), \
                     updated_at = NOW() WHERE id = $2",
                )
                .bind(&rules_json)
                .bind(deployment_id_c)
                .execute(&mut **tx)
                .await
                .map(|result| result.rows_affected())
                .map_err(Into::into)
            })
        })
        .await?;
    if updated == 0 {
        return Err(ApiError::InvalidRequest("Deployment not found".into()));
    }

    let runtime = deliver_to_runtime(&deployment, &rules).await;
    tracing::info!(%deployment_id, rules = rules.len(), ?runtime, "saved hosted-mock override rules");
    Ok(Json(SaveOverridesResponse { rules, runtime }))
}

/// Bring the runtime that serves the mock onto the rules just stored.
///
/// This registry compiles a locally hosted mock's rules into its router and
/// caches that router by the deployment row's `updated_at`, which the save
/// bumped in the same statement. So every replica serves the new rules from
/// its next request without a redeploy, and dropping the cached router here
/// frees the one this replica held. There is nothing to reach, so the rules
/// are applied, not merely stored. A mock on a machine has its rules pushed.
pub(crate) async fn deliver_to_runtime(
    deployment: &HostedMock,
    rules: &[OverrideRule],
) -> RuntimeSync {
    if crate::deployment::local_runtime::is_local(deployment) {
        crate::deployment::local_runtime::invalidate(deployment.org_id, deployment.id);
        return RuntimeSync::Applied;
    }
    push_to_runtime(deployment, rules).await
}

async fn push_to_runtime(deployment: &HostedMock, rules: &[OverrideRule]) -> RuntimeSync {
    let url = format!("{}/__mockforge/overrides", admin_base_url(deployment));
    // The admin server requires the deployment's management token (#1019).
    let client = match super::management_token::proxy_client(deployment.id, PUSH_TIMEOUT) {
        Ok(client) => client,
        Err(e) => {
            tracing::warn!(error = %e, "override push client build failed");
            return RuntimeSync::Unreachable;
        }
    };
    match client.put(&url).json(&serde_json::json!({ "rules": rules })).send().await {
        Ok(r) if r.status().is_success() => RuntimeSync::Applied,
        Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => RuntimeSync::Outdated,
        Ok(r) => {
            tracing::warn!(url, status = %r.status(), "override push rejected by runtime");
            RuntimeSync::Unreachable
        }
        Err(e) => {
            tracing::warn!(url, error = %e, "override push failed");
            RuntimeSync::Unreachable
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn deployment(metadata: serde_json::Value) -> HostedMock {
        let now = chrono::Utc::now();
        HostedMock {
            id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            project_id: None,
            workspace_id: None,
            service_id: None,
            service_revision: None,
            name: "demo".into(),
            slug: "demo".into(),
            description: None,
            config_json: json!({}),
            stateful: false,
            openapi_spec_url: None,
            enforce_auth: true,
            status: "active".into(),
            deployment_url: None,
            internal_url: None,
            region: "iad".into(),
            instance_type: "shared-cpu-1x".into(),
            health_check_url: None,
            last_health_check: None,
            health_status: "unknown".into(),
            error_message: None,
            metadata_json: metadata,
            created_at: now,
            updated_at: now,
            deleted_at: None,
        }
    }

    #[test]
    fn stored_rules_become_the_machine_env() {
        let with_rules = deployment(json!({
            "flyio_machine_id": "m1",
            "override_rules": [{"targets": ["*"], "patch": [{"op": "add", "path": "/x", "value": 1}]}]
        }));
        assert_eq!(stored_rules(&with_rules).len(), 1);
        let (key, value) = overrides_env(&with_rules).unwrap();
        assert_eq!(key, "MOCKFORGE_HTTP_OVERRIDES");
        let parsed: Vec<OverrideRule> = serde_json::from_str(&value).unwrap();
        assert!(Overrides::new(parsed).is_ok());
    }

    #[test]
    fn no_or_malformed_rules_mean_no_env() {
        assert!(overrides_env(&deployment(json!({}))).is_none());
        assert!(overrides_env(&deployment(json!({"override_rules": "nope"}))).is_none());
    }

    #[test]
    fn runtime_sync_serializes_snake_case() {
        assert_eq!(serde_json::to_value(RuntimeSync::Outdated).unwrap(), json!("outdated"));
    }

    /// A rule whose one patch operation is given
    fn patching(op: &str, path: &str, value: serde_json::Value) -> OverrideRule {
        serde_json::from_value(json!({
            "targets": ["*"],
            "patch": [{"op": op, "path": path, "value": value}]
        }))
        .unwrap()
    }

    /// A value of `depth` objects, each around the last, around a number
    fn nested(depth: usize) -> serde_json::Value {
        let mut value = json!(1);
        for _ in 0..depth {
            value = json!({ "n": value });
        }
        value
    }

    fn left_out(rules: &[OverrideRule]) -> Vec<SkippedRule> {
        within_limits(rules).1
    }

    #[test]
    fn a_rule_set_within_the_limits_is_kept_whole() {
        let rules: Vec<OverrideRule> =
            (0..MAX_RULES).map(|_| patching("add", "/x", json!(1))).collect();
        let (kept, left_out) = within_limits(&rules);
        assert_eq!(kept, rules);
        assert!(left_out.is_empty());
    }

    /// A rule past any one limit is left out with a reason that says which.
    #[test]
    fn each_limit_leaves_out_the_rule_past_it_and_says_which() {
        let one = || patching("add", "/x", json!(1));
        let path = |segments: usize| "/a".repeat(segments);

        // Count: the 51st rule of a set.
        let (kept, skipped) = within_limits(&vec![one(); MAX_RULES + 1]);
        assert_eq!(kept.len(), MAX_RULES);
        assert_eq!(
            skipped,
            vec![SkippedRule {
                rule: 50,
                reason: "a hosted mock has at most 50 rules".to_string(),
            }]
        );

        // One rule's size: up to the last byte, and one past it.
        let base = rule_bytes(&one());
        let fill = MAX_RULE_BYTES - base - 1;
        let filling = || patching("add", "/x", json!("x".repeat(fill)));
        assert_eq!(rule_bytes(&filling()), MAX_RULE_BYTES);
        assert!(left_out(&[filling()]).is_empty());
        let skipped = left_out(&[patching("add", "/x", json!("x".repeat(fill + 1)))]);
        assert_eq!(skipped.len(), 1);
        assert_eq!(
            skipped[0].reason,
            format!(
                "the rule is {} bytes; a hosted mock's rules have at most {MAX_RULE_BYTES}",
                MAX_RULE_BYTES + 1
            )
        );
        assert_eq!(skipped[0].to_string(), format!("rule 0: {}", skipped[0].reason));

        // The set's size: eight such rules fit, the ninth does not, and a
        // small tenth fits in what is left.
        let pad = || patching("add", "/x", json!("x".repeat(MAX_RULE_BYTES - base - 36)));
        let size = rule_bytes(&pad());
        assert!(size * 8 <= MAX_RULES_BYTES && size * 9 > MAX_RULES_BYTES);
        let mut rules: Vec<OverrideRule> = (0..9).map(|_| pad()).collect();
        rules.push(one());
        let (kept, skipped) = within_limits(&rules);
        assert_eq!(kept.len(), 9, "eight pads and the small rule");
        assert_eq!(
            skipped,
            vec![SkippedRule {
                rule: 8,
                reason: format!(
                    "with it a mock's rules are {} bytes; a hosted mock has at most \
                     {MAX_RULES_BYTES} bytes of rules",
                    size * 9
                ),
            }]
        );

        // Path depth, of an operation that adds and of one that removes.
        assert!(left_out(&[patching("add", &path(MAX_PATH_SEGMENTS), json!(1))]).is_empty());
        let removing: OverrideRule = serde_json::from_value(json!({
            "targets": ["*"],
            "patch": [{"op": "remove", "path": path(MAX_PATH_SEGMENTS + 1)}]
        }))
        .unwrap();
        for rule in [
            patching("add", &path(MAX_PATH_SEGMENTS + 1), json!(1)),
            removing,
        ] {
            assert_eq!(
                left_out(&[rule])[0].reason,
                format!(
                    "patch 0 has a path of {} segments; a hosted mock's paths have at most \
                     {MAX_PATH_SEGMENTS}",
                    MAX_PATH_SEGMENTS + 1
                )
            );
        }

        // Value depth, of an object and of an array.
        assert!(left_out(&[patching("add", "/x", nested(MAX_PATCH_DEPTH))]).is_empty());
        let mut arrays = json!(1);
        for _ in 0..=MAX_PATCH_DEPTH {
            arrays = json!([arrays]);
        }
        for value in [nested(MAX_PATCH_DEPTH + 1), arrays] {
            assert_eq!(
                left_out(&[patching("add", "/x", value)])[0].reason,
                format!(
                    "patch 0 has a value nested {} deep; a hosted mock's patch values nest at \
                     most {MAX_PATCH_DEPTH} deep",
                    MAX_PATCH_DEPTH + 1
                )
            );
        }

        // Condition length.
        let mut conditional = one();
        conditional.when = Some("c".repeat(MAX_CONDITION_BYTES));
        assert!(left_out(&[conditional.clone()]).is_empty());
        conditional.when = Some("c".repeat(MAX_CONDITION_BYTES + 1));
        assert_eq!(
            left_out(&[conditional])[0].reason,
            format!(
                "the condition is {} bytes; a hosted mock's conditions have at most \
                 {MAX_CONDITION_BYTES}",
                MAX_CONDITION_BYTES + 1
            )
        );
    }

    /// A rule past a limit is left out on its own: the rules around it run.
    #[test]
    fn a_rule_past_a_limit_does_not_keep_the_others_out() {
        let mut rules = vec![patching(
            "add",
            &"/a".repeat(MAX_PATH_SEGMENTS + 1),
            json!(1),
        )];
        rules.push(patching("add", "/x", json!(1)));
        let (kept, skipped) = within_limits(&rules);
        assert_eq!(kept, vec![patching("add", "/x", json!(1))]);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].rule, 0);
    }

    #[test]
    fn nesting_counts_containers_and_nothing_else() {
        for leaf in [json!(1), json!("x"), json!(null), json!(true)] {
            assert_eq!(nesting(&leaf), 0);
        }
        assert_eq!(nesting(&json!({"a": 1})), 1);
        assert_eq!(nesting(&json!([1])), 1);
        assert_eq!(nesting(&json!({"a": 1, "b": [2]})), 2);
        assert_eq!(nesting(&json!({"a": [{"b": []}]})), 3);
        assert_eq!(nesting(&json!([[], [], [[[]]]])), 3);
        assert_eq!(nesting(&json!([[[[1]]]])), 4);
    }
}
