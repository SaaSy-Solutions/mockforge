//! Overrides engine with templating helpers.
//!
//! This module provides a comprehensive override system for modifying
//! API responses based on operation IDs, tags, paths, and conditions.

use crate::conditions::{evaluate_condition_within, ConditionContext};
use crate::templating::expand_tokens as core_expand_tokens;
use crate::templating::expand_tokens_sandboxed;
use mockforge_openapi::response_rewriter::RuleError;
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub mod loader;
pub mod models;
pub mod patcher;

// Re-export main types and functions for convenience
pub use loader::{OVERRIDES_GLOB_ENV, OVERRIDES_INLINE_ENV};
pub use models::{OverrideMode, OverrideRule, Overrides, OverridesError, PatchOp, Target};
pub use patcher::*;

/// How long a rule that failed goes without being logged at `WARN` before
/// it is logged again.
///
/// A rule can fail on every response of a busy mock. In a process that
/// serves many tenants, one tenant's broken rule must not write a line per
/// response into the log the operator reads (#1972).
const FAILURE_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// The time a sandboxed rule set may spend deciding which of its rules apply
/// to one response
pub(crate) const SANDBOX_CONDITION_TIME: Duration = Duration::from_millis(10);

/// The most conditions a sandboxed rule set evaluates for one response
pub(crate) const SANDBOX_CONDITIONS: u32 = 64;

/// The most of a request body a sandboxed rule set's conditions are given,
/// in bytes
pub(crate) const SANDBOX_CONDITION_BODY_BYTES: usize = 64 * 1024;

impl Overrides {
    /// Apply overrides to a response body using default condition context
    pub fn apply(&self, operation_id: &str, tags: &[String], path: &str, body: &mut Value) {
        self.apply_with_context(operation_id, tags, path, body, &ConditionContext::new())
    }

    /// Apply overrides with condition evaluation
    ///
    /// A patch that cannot be applied is logged and skipped, and the other
    /// rules still run. Use [`SharedOverrides`] as the router's hook to
    /// also have each failed rule reported.
    pub fn apply_with_context(
        &self,
        operation_id: &str,
        tags: &[String],
        path: &str,
        body: &mut Value,
        context: &ConditionContext,
    ) {
        drop(self.apply_reporting_errors(operation_id, tags, path, body, context, None));
    }

    /// Apply overrides with condition evaluation, and name every rule that
    /// did not run: a patch of it could not be applied, or its condition
    /// could not be evaluated.
    ///
    /// `unreadable_request_body` is the size of a request body the caller
    /// did not parse for the conditions because it is past
    /// [`SANDBOX_CONDITION_BODY_BYTES`], which only a sandboxed set has
    /// imposed on it. A rule whose condition reads the request body is
    /// skipped for such a request, and says so.
    fn apply_reporting_errors(
        &self,
        operation_id: &str,
        tags: &[String],
        path: &str,
        body: &mut Value,
        context: &ConditionContext,
        unreadable_request_body: Option<usize>,
    ) -> Vec<RuleError> {
        let mut unapplied = Vec::new();
        let mut budget = self.condition_budget();
        for (index, (r, targets)) in self.compiled().enumerate() {
            if !r.enabled || !targets.iter().any(|t| t.matches(operation_id, tags, path)) {
                continue;
            }

            if let Some(condition) = r.when.as_deref() {
                let decided = match unreadable_request_body
                    .filter(|_| reads_request_body(condition))
                {
                    Some(bytes) => Err(format!(
                        "its condition reads the request body, which at {bytes} bytes is larger \
                         than the {SANDBOX_CONDITION_BODY_BYTES} bytes conditions are given"
                    )),
                    None => evaluate_condition_within(condition, context, budget.as_mut())
                        .map_err(|error| format!("its condition could not be evaluated: {error}")),
                };
                match decided {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(error) => {
                        self.log_skipped(index, r, operation_id, path, &error);
                        unapplied.push(RuleError {
                            rule: index,
                            name: r.name.clone(),
                            message: error,
                        });
                        continue;
                    }
                }
            }

            for op in &r.patch {
                let expanded = self.with_tokens_expanded(op);
                let op = expanded.as_ref().unwrap_or(op);
                let failed = match r.mode {
                    OverrideMode::Replace => apply_patch(body, op).err(),
                    OverrideMode::Merge => apply_merge_patch(body, op).err(),
                };
                if let Some(error) = failed {
                    self.log_skipped(index, r, operation_id, path, &error.to_string());
                    unapplied.push(RuleError {
                        rule: index,
                        name: r.name.clone(),
                        message: error.to_string(),
                    });
                }
            }

            if r.post_templating {
                if self.is_sandboxed() {
                    expand_tokens_sandboxed(body);
                } else {
                    *body = core_expand_tokens(body);
                }
            }
        }
        unapplied
    }

    /// The operation with the tokens in its value expanded for this
    /// response, or `None` when its value holds no token.
    ///
    /// A rule saved through the admin API or the dashboard is stored as it
    /// was written, so `"dana-qa-{{uuid}}"` is a template the owner expects
    /// a fresh value from on every response, whether or not the rule asks
    /// for `post_templating`. Rule files have had their tokens expanded once
    /// at load, so this finds nothing left in theirs. A sandboxed set
    /// expands only the tokens that generate a value.
    fn with_tokens_expanded(&self, op: &PatchOp) -> Option<PatchOp> {
        let (path, value) = match op {
            PatchOp::Add { path, value } | PatchOp::Replace { path, value } => (path, value),
            PatchOp::Remove { .. } => return None,
        };
        if !holds_token(value) {
            return None;
        }
        let value = if self.is_sandboxed() {
            let mut value = value.clone();
            expand_tokens_sandboxed(&mut value);
            value
        } else {
            core_expand_tokens(value)
        };
        let path = path.clone();
        Some(match op {
            PatchOp::Add { .. } => PatchOp::Add { path, value },
            _ => PatchOp::Replace { path, value },
        })
    }

    /// Log a rule that did not run on a response.
    ///
    /// Its first failure in [`FAILURE_LOG_INTERVAL`] is logged at `WARN` and
    /// the others at `DEBUG` (#1972): a rule that fails on every response
    /// of a busy mock is reported once a minute, not once a response.
    fn log_skipped(
        &self,
        rule: usize,
        named: &OverrideRule,
        operation_id: &str,
        path: &str,
        error: &str,
    ) {
        macro_rules! skipped {
            ($level:ident) => {
                tracing::$level!(
                    rule,
                    name = ?named.name,
                    operation_id,
                    path,
                    error,
                    "Override rule could not be applied and was skipped"
                )
            };
        }
        if failure_is_due(self.failures_logged.get(rule), unix_seconds()) {
            skipped!(warn);
        } else {
            skipped!(debug);
        }
    }
}

/// Whether a string in the value holds a template token
fn holds_token(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains("{{"),
        Value::Array(items) => items.iter().any(holds_token),
        Value::Object(fields) => fields.values().any(holds_token),
        _ => false,
    }
}

/// Whether a condition looks into the request body
fn reads_request_body(condition: &str) -> bool {
    condition.contains("$.request")
}

/// Whether a failure of a rule is to be logged at `WARN`: the first one, or
/// the first in [`FAILURE_LOG_INTERVAL`] after the last one that was. Saying
/// so marks it, which makes the rest in the interval `DEBUG` events.
fn failure_is_due(last_logged: Option<&AtomicU64>, now: u64) -> bool {
    last_logged.is_none_or(|logged| {
        logged
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |logged| {
                failure_interval_passed(logged, now).then_some(now)
            })
            .is_ok()
    })
}

/// Whether a rule last logged at `logged` is due to be logged again at
/// `now`, both Unix seconds
fn failure_interval_passed(logged: u64, now: u64) -> bool {
    now.saturating_sub(logged) >= FAILURE_LOG_INTERVAL.as_secs()
}

fn unix_seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// A rule set that a running server reads on every response and that the
/// admin API can replace without a restart. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct SharedOverrides {
    inner: Arc<RwLock<Overrides>>,
}

impl SharedOverrides {
    /// Wrap an initial rule set
    pub fn new(initial: Overrides) -> Self {
        Self {
            inner: Arc::new(RwLock::new(initial)),
        }
    }

    /// Start from `config_rules` plus the rules in
    /// `MOCKFORGE_HTTP_OVERRIDES_GLOB` and `MOCKFORGE_HTTP_OVERRIDES`. Rules
    /// that fail to load are logged and the server starts with none, so a bad
    /// rule file never blocks startup.
    pub async fn load(config_rules: Vec<OverrideRule>) -> Self {
        match Overrides::load(config_rules).await {
            Ok(overrides) => {
                if !overrides.rules().is_empty() {
                    tracing::info!("Loaded {} override rules", overrides.rules().len());
                }
                Self::new(overrides)
            }
            Err(e) => {
                tracing::error!("Failed to load override rules, starting with none: {e}");
                Self::default()
            }
        }
    }

    /// A copy of the current rules
    pub fn rules(&self) -> Vec<OverrideRule> {
        self.read().rules().to_vec()
    }

    /// Whether any enabled rule has a `when` condition, which is the only
    /// case that needs the request and response in a `ConditionContext`
    pub fn needs_context(&self) -> bool {
        self.read().rules().iter().any(|r| r.enabled && r.when.is_some())
    }

    /// Whether the set has no rules at all
    pub fn is_empty(&self) -> bool {
        self.read().rules().is_empty()
    }

    /// Replace the whole rule set
    pub fn replace(&self, overrides: Overrides) {
        *self.inner.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = overrides;
    }

    /// Apply the current rules to a response body
    pub fn apply_with_context(
        &self,
        operation_id: &str,
        tags: &[String],
        path: &str,
        body: &mut Value,
        context: &ConditionContext,
    ) {
        let overrides = self.read();
        if !overrides.rules().is_empty() {
            overrides.apply_with_context(operation_id, tags, path, body, context);
        }
    }

    /// Apply the current rules to a response body, and name every rule that
    /// did not run
    pub(crate) fn apply_reporting_errors(
        &self,
        operation_id: &str,
        tags: &[String],
        path: &str,
        body: &mut Value,
        context: &ConditionContext,
        unreadable_request_body: Option<usize>,
    ) -> Vec<RuleError> {
        let overrides = self.read();
        if overrides.rules().is_empty() {
            return Vec::new();
        }
        overrides.apply_reporting_errors(
            operation_id,
            tags,
            path,
            body,
            context,
            unreadable_request_body,
        )
    }

    /// Whether the set runs with the bounds of [`Overrides::new_sandboxed`]
    pub(crate) fn is_sandboxed(&self) -> bool {
        self.read().is_sandboxed()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Overrides> {
        self.inner.read().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockforge_openapi::response_rewriter::{OverrideHook, OverrideRequest};
    use serde_json::json;

    #[test]
    fn test_overrides_apply_basic() {
        let overrides = Overrides::new(vec![OverrideRule {
            name: None,
            enabled: true,
            targets: vec!["operation:test_op".to_string()],
            mode: OverrideMode::Replace,
            patch: vec![PatchOp::Replace {
                path: "/value".to_string(),
                value: json!("replaced"),
            }],
            when: None,
            post_templating: false,
        }])
        .unwrap();

        let mut body = json!({"value": "original"});
        overrides.apply("test_op", &[], "/test", &mut body);

        assert_eq!(body["value"], "replaced");
    }

    #[test]
    fn test_overrides_apply_no_match() {
        let overrides = Overrides::new(vec![OverrideRule {
            name: None,
            enabled: true,
            targets: vec!["operation:other_op".to_string()],
            mode: OverrideMode::Replace,
            patch: vec![PatchOp::Replace {
                path: "/value".to_string(),
                value: json!("replaced"),
            }],
            when: None,
            post_templating: false,
        }])
        .unwrap();

        let mut body = json!({"value": "original"});
        overrides.apply("test_op", &[], "/test", &mut body);

        assert_eq!(body["value"], "original");
    }

    #[test]
    fn test_overrides_apply_with_tag() {
        let overrides = Overrides::new(vec![OverrideRule {
            name: None,
            enabled: true,
            targets: vec!["tag:test_tag".to_string()],
            mode: OverrideMode::Replace,
            patch: vec![PatchOp::Replace {
                path: "/status".to_string(),
                value: json!("tagged"),
            }],
            when: None,
            post_templating: false,
        }])
        .unwrap();

        let mut body = json!({"status": "normal"});
        overrides.apply("any_op", &["test_tag".to_string()], "/test", &mut body);

        assert_eq!(body["status"], "tagged");
    }

    #[test]
    fn test_overrides_apply_merge_mode() {
        let overrides = Overrides::new(vec![OverrideRule {
            name: None,
            enabled: true,
            targets: vec!["operation:test_op".to_string()],
            mode: OverrideMode::Merge,
            patch: vec![PatchOp::Add {
                path: "/extra".to_string(),
                value: json!("added"),
            }],
            when: None,
            post_templating: false,
        }])
        .unwrap();

        let mut body = json!({"value": "original"});
        overrides.apply("test_op", &[], "/test", &mut body);

        assert_eq!(body["value"], "original");
        assert_eq!(body["extra"], "added");
    }

    #[test]
    fn test_overrides_apply_with_context() {
        // Test that the with_context method is callable
        let overrides = Overrides::new(vec![OverrideRule {
            name: None,
            enabled: true,
            targets: vec!["operation:test_op".to_string()],
            mode: OverrideMode::Replace,
            patch: vec![PatchOp::Replace {
                path: "/value".to_string(),
                value: json!("replaced"),
            }],
            when: None, // No condition for simplicity
            post_templating: false,
        }])
        .unwrap();

        let mut body = json!({"value": "original"});
        let context = ConditionContext::new();
        overrides.apply_with_context("test_op", &[], "/test", &mut body, &context);

        assert_eq!(body["value"], "replaced");
    }

    #[test]
    fn test_overrides_apply_multiple_patches() {
        let overrides = Overrides::new(vec![OverrideRule {
            name: None,
            enabled: true,
            targets: vec!["operation:test_op".to_string()],
            mode: OverrideMode::Replace,
            patch: vec![
                PatchOp::Add {
                    path: "/field1".to_string(),
                    value: json!("value1"),
                },
                PatchOp::Add {
                    path: "/field2".to_string(),
                    value: json!("value2"),
                },
            ],
            when: None,
            post_templating: false,
        }])
        .unwrap();

        let mut body = json!({"existing": "value"});
        overrides.apply("test_op", &[], "/test", &mut body);

        assert_eq!(body["field1"], "value1");
        assert_eq!(body["field2"], "value2");
    }

    #[test]
    fn test_overrides_apply_multiple_rules() {
        let overrides = Overrides::new(vec![
            OverrideRule {
                name: None,
                enabled: true,
                targets: vec!["operation:test_op".to_string()],
                mode: OverrideMode::Replace,
                patch: vec![PatchOp::Add {
                    path: "/first".to_string(),
                    value: json!("first_rule"),
                }],
                when: None,
                post_templating: false,
            },
            OverrideRule {
                name: None,
                enabled: true,
                targets: vec!["operation:test_op".to_string()],
                mode: OverrideMode::Replace,
                patch: vec![PatchOp::Add {
                    path: "/second".to_string(),
                    value: json!("second_rule"),
                }],
                when: None,
                post_templating: false,
            },
        ])
        .unwrap();

        let mut body = json!({"existing": "value"});
        overrides.apply("test_op", &[], "/test", &mut body);

        assert_eq!(body["first"], "first_rule");
        assert_eq!(body["second"], "second_rule");
    }

    #[test]
    fn test_overrides_replace_root_object() {
        let overrides = Overrides::new(vec![OverrideRule {
            name: None,
            enabled: true,
            targets: vec!["operation:testReplace".to_string()],
            mode: OverrideMode::Replace,
            patch: vec![PatchOp::Replace {
                path: "".to_string(),
                value: json!({"id": "1234", "kind": "replaced"}),
            }],
            when: None,
            post_templating: false,
        }])
        .unwrap();

        let mut body = json!({"existing": true});
        overrides.apply("testReplace", &[], "/test-replace", &mut body);

        assert_eq!(body["kind"], "replaced");
        assert_eq!(body["id"], "1234");
        assert!(body.get("existing").is_none());
    }

    fn rule(targets: &[&str], patch: Vec<PatchOp>) -> OverrideRule {
        OverrideRule {
            name: None,
            enabled: true,
            targets: targets.iter().map(|t| t.to_string()).collect(),
            patch,
            when: None,
            mode: OverrideMode::Replace,
            post_templating: false,
        }
    }

    fn set_status(value: &str) -> Vec<PatchOp> {
        vec![PatchOp::Replace {
            path: "/status".to_string(),
            value: json!(value),
        }]
    }

    #[test]
    fn new_rejects_rules_that_could_never_apply_correctly() {
        assert_eq!(
            Overrides::new(vec![rule(&[], set_status("x"))]).unwrap_err(),
            OverridesError::NoTargets { rule: 0 }
        );
        assert!(matches!(
            Overrides::new(vec![rule(&["*"], vec![]), rule(&["path:(unclosed"], vec![])]),
            Err(OverridesError::InvalidTarget { rule: 1, .. })
        ));
        assert!(matches!(
            Overrides::new(vec![rule(&["users"], vec![])]),
            Err(OverridesError::InvalidTarget { rule: 0, .. })
        ));
        assert_eq!(
            Overrides::new(vec![rule(
                &["*"],
                vec![PatchOp::Remove {
                    path: "status".to_string()
                }]
            )])
            .unwrap_err(),
            OverridesError::InvalidPointer {
                rule: 0,
                path: "status".to_string()
            }
        );
    }

    #[test]
    fn disabled_rules_are_kept_but_not_applied() {
        let mut off = rule(&["*"], set_status("patched"));
        off.enabled = false;
        let overrides = Overrides::new(vec![off]).unwrap();
        let mut body = json!({"status": "original"});
        overrides.apply("op", &[], "/x", &mut body);
        assert_eq!(body["status"], "original");
        assert_eq!(overrides.rules().len(), 1);
    }

    #[test]
    fn deserialized_rule_sets_compile_their_regex_targets() {
        let overrides: Overrides = serde_json::from_value(json!({
            "rules": [{
                "targets": ["path:^/users/"],
                "patch": [{"op": "replace", "path": "/status", "value": "patched"}]
            }]
        }))
        .unwrap();
        let mut body = json!({"status": "original"});
        overrides.apply("getUser", &[], "/users/{id}", &mut body);
        assert_eq!(body["status"], "patched");
        assert!(overrides.rules()[0].enabled);

        let invalid = serde_json::from_value::<Overrides>(json!({
            "rules": [{"targets": ["regex:("], "patch": []}]
        }));
        assert!(invalid.is_err());
    }

    #[test]
    fn shared_overrides_apply_the_latest_replacement() {
        let shared = SharedOverrides::default();
        let mut body = json!({"status": "original"});
        shared.apply_with_context("op", &[], "/x", &mut body, &ConditionContext::new());
        assert_eq!(body["status"], "original");

        shared.replace(Overrides::new(vec![rule(&["operation:op"], set_status("live"))]).unwrap());
        shared.apply_with_context("op", &[], "/x", &mut body, &ConditionContext::new());
        assert_eq!(body["status"], "live");
        assert_eq!(shared.rules().len(), 1);
    }

    /// A rule set whose first two rules replace and remove fields the
    /// response does not have, and whose third rule adds one it can.
    fn partly_applicable() -> SharedOverrides {
        let mut missing = rule(
            &["operation:op"],
            vec![PatchOp::Replace {
                path: "/status".to_string(),
                value: json!("patched"),
            }],
        );
        missing.name = Some("no such field".to_string());
        let remove = rule(
            &["operation:op"],
            vec![PatchOp::Remove {
                path: "/absent".to_string(),
            }],
        );
        let applies = rule(
            &["*"],
            vec![PatchOp::Add {
                path: "/extra".to_string(),
                value: json!(true),
            }],
        );
        SharedOverrides::new(Overrides::new(vec![missing, remove, applies]).unwrap())
    }

    /// The request a rule set is applied to: `operation_id` on `/x`.
    fn request_for<'a>(
        operation_id: &'a str,
        headers: &'a axum::http::HeaderMap,
    ) -> OverrideRequest<'a> {
        OverrideRequest {
            method: "GET",
            path_template: "/x",
            operation_id,
            tags: &[],
            headers,
            query: None,
            body: &[],
        }
    }

    /// Every patch that could not be applied is reported with its rule, and
    /// the rules that could be are still applied around it.
    #[test]
    fn a_patch_that_cannot_apply_is_reported_and_the_other_rules_still_run() {
        let shared = partly_applicable();
        let mut body = json!({"other": "original"});
        let unapplied = shared.apply_reporting_errors(
            "op",
            &[],
            "/x",
            &mut body,
            &ConditionContext::new(),
            None,
        );
        assert_eq!(unapplied.len(), 2);
        assert_eq!(unapplied[0].rule, 0);
        assert_eq!(unapplied[0].name.as_deref(), Some("no such field"));
        assert_eq!(unapplied[0].message, "replace \"/status\" does not apply to this response");
        assert_eq!(unapplied[1].rule, 1);
        assert!(unapplied[1].name.is_none());
        assert_eq!(unapplied[1].message, "remove \"/absent\" does not apply to this response");
        assert_eq!(body, json!({"other": "original", "extra": true}));
        assert_eq!(
            unapplied[0].to_string(),
            "override rule 0 (\"no such field\"): replace \"/status\" does not apply to this response"
        );

        // The hook a router calls reports the same failures and leaves the
        // same body.
        let mut through_hook = json!({"other": "original"});
        let headers = axum::http::HeaderMap::new();
        let reported = shared.apply(&request_for("op", &headers), &mut through_hook);
        assert_eq!(reported, unapplied);
        assert_eq!(through_hook, body);
        // A rule that matches another operation is not attempted, so it is
        // not reported.
        assert!(shared.apply(&request_for("anotherOp", &headers), &mut through_hook).is_empty());
    }

    /// A disabled rule and a rule whose condition is not met are not
    /// attempted, so a patch that could never apply is not reported.
    #[test]
    fn rules_that_do_not_match_are_not_reported() {
        let mut off = rule(&["*"], set_status("patched"));
        off.enabled = false;
        let mut conditional = rule(&["*"], set_status("patched"));
        conditional.when = Some("header[x-tier]=gold".to_string());
        let shared = SharedOverrides::new(Overrides::new(vec![off, conditional]).unwrap());
        let mut body = json!({"status": "original"});
        assert!(shared
            .apply_reporting_errors("op", &[], "/x", &mut body, &ConditionContext::new(), None)
            .is_empty());
        let headers = axum::http::HeaderMap::new();
        assert!(shared.apply(&request_for("op", &headers), &mut body).is_empty());
        assert_eq!(body, json!({"status": "original"}));
    }

    #[test]
    fn when_conditions_see_request_headers() {
        let mut vip = rule(&["*"], set_status("vip"));
        vip.when = Some("header[x-tier]=gold".to_string());
        let overrides = Overrides::new(vec![vip]).unwrap();

        let mut body = json!({"status": "standard"});
        overrides.apply_with_context("op", &[], "/x", &mut body, &ConditionContext::new());
        assert_eq!(body["status"], "standard");

        let ctx = ConditionContext::new()
            .with_headers([("x-tier".to_string(), "gold".to_string())].into_iter().collect());
        overrides.apply_with_context("op", &[], "/x", &mut body, &ctx);
        assert_eq!(body["status"], "vip");
    }

    #[tokio::test]
    async fn load_from_env_reads_inline_json_rules() {
        std::env::remove_var(OVERRIDES_GLOB_ENV);
        std::env::set_var(
            OVERRIDES_INLINE_ENV,
            r#"[{"name":"hosted","targets":["*"],"patch":[{"op":"add","path":"/src","value":"env"}]}]"#,
        );
        let overrides = Overrides::load(Vec::new()).await.unwrap();
        std::env::remove_var(OVERRIDES_INLINE_ENV);
        assert_eq!(overrides.rules()[0].name.as_deref(), Some("hosted"));

        let mut body = json!({});
        overrides.apply("op", &[], "/x", &mut body);
        assert_eq!(body["src"], "env");
    }

    /// A rule's failure is logged again once the interval has passed since
    /// the last time it was logged, and not before. That a rule failing on
    /// every response is logged once at `WARN` and then at `DEBUG` is said
    /// end to end by `tests/overrides_failure_log.rs`, in a process of its
    /// own.
    #[test]
    fn a_failure_is_logged_again_once_the_interval_has_passed() {
        assert!(failure_is_due(None, 1_000), "never logged");
        let logged = AtomicU64::new(1_000);
        assert!(!failure_is_due(Some(&logged), 1_059));
        assert_eq!(logged.load(Ordering::Relaxed), 1_000, "a quiet failure is not logged");
        assert!(failure_is_due(Some(&logged), 1_060));
        assert_eq!(logged.load(Ordering::Relaxed), 1_060);
        // A clock that went back is not an interval, and neither is the last second there is.
        assert!(!failure_is_due(Some(&logged), 900));
        assert!(!failure_interval_passed(u64::MAX, u64::MAX));
    }

    /// Three rules with a condition, all true, and one without
    fn conditional_rules() -> Vec<OverrideRule> {
        let mut rules: Vec<OverrideRule> = (0..3)
            .map(|index| {
                let mut conditional = rule(
                    &["operation:op"],
                    vec![PatchOp::Add {
                        path: format!("/c{index}"),
                        value: json!(true),
                    }],
                );
                conditional.when = Some("operation=op".to_string());
                conditional
            })
            .collect();
        rules.push(rule(
            &["operation:op"],
            vec![PatchOp::Add {
                path: "/u".to_string(),
                value: json!(true),
            }],
        ));
        rules
    }

    /// A sandboxed rule set stops deciding once its conditions have used
    /// their budget, by count or by time (#1972). The rules whose conditions
    /// were not evaluated are skipped and reported, and a rule without a
    /// condition still runs. The operator's own rule set has no budget.
    #[test]
    fn a_sandboxed_rule_set_stops_evaluating_conditions_once_their_budget_is_spent() {
        let context = ConditionContext::new().with_operation_id("op".to_string());
        let decide = |shared: &SharedOverrides, body: &mut Value| {
            shared.apply_reporting_errors("op", &[], "/x", body, &context, None)
        };

        let mut body = json!({});
        let by_count = SharedOverrides::new(
            Overrides::new_sandboxed(conditional_rules())
                .unwrap()
                .with_condition_budget(2, Duration::from_secs(60)),
        );
        let unapplied = decide(&by_count, &mut body);
        assert_eq!(body, json!({"c0": true, "c1": true, "u": true}));
        assert_eq!(unapplied.len(), 1);
        assert_eq!(unapplied[0].rule, 2);
        assert_eq!(
            unapplied[0].message,
            "its condition could not be evaluated: Condition evaluation ran out of its budget"
        );

        let mut body = json!({});
        let by_time = SharedOverrides::new(
            Overrides::new_sandboxed(conditional_rules())
                .unwrap()
                .with_condition_budget(SANDBOX_CONDITIONS, Duration::ZERO),
        );
        let unapplied = decide(&by_time, &mut body);
        assert_eq!(body, json!({"u": true}));
        assert_eq!(unapplied.iter().map(|error| error.rule).collect::<Vec<_>>(), vec![0, 1, 2]);

        let mut body = json!({});
        let own = SharedOverrides::new(Overrides::new(conditional_rules()).unwrap());
        assert!(decide(&own, &mut body).is_empty());
        assert_eq!(body, json!({"c0": true, "c1": true, "c2": true, "u": true}));
    }

    /// A rule that asks for templating after its patch, and adds what the
    /// templating makes of four tokens
    fn templating_rule() -> OverrideRule {
        let mut templating = rule(
            &["operation:op"],
            vec![PatchOp::Add {
                path: "/made".to_string(),
                value: json!({
                    "id": "{{uuid}}",
                    "fixed": "{{randInt 7 7}}",
                    "from_file": "{{fs.readFile \"secret.txt\"}}",
                    "sealed": "{{encrypt \"hello\"}}"
                }),
            }],
        );
        templating.post_templating = true;
        templating
    }

    /// The templating a sandboxed rule set runs after a patch generates
    /// values and nothing else (#1972): whatever this process has
    /// configured, a tenant's rule cannot read a file through it or use its
    /// key store. The tokens that generate a value work as they do for the
    /// operator's own rules, so the same rule means the same thing on a
    /// machine.
    #[test]
    fn a_sandboxed_rule_sets_templating_generates_values_and_reaches_nothing_else() {
        let mut body = json!({});
        let unapplied =
            SharedOverrides::new(Overrides::new_sandboxed(vec![templating_rule()]).unwrap())
                .apply_reporting_errors("op", &[], "/x", &mut body, &ConditionContext::new(), None);
        let made = &body["made"];
        assert!(unapplied.is_empty(), "{unapplied:?}");
        assert!(uuid::Uuid::parse_str(made["id"].as_str().unwrap()).is_ok(), "{body}");
        assert_eq!(made["fixed"], "7");
        assert_eq!(made["from_file"], "{{fs.readFile \"secret.txt\"}}", "{body}");
        assert_eq!(made["sealed"], "{{encrypt \"hello\"}}", "{body}");

        // The operator's own rule set reaches what the process has: the
        // file token is answered, with the file or with a refusal, and the
        // encryption token with ciphertext or an error.
        let mut body = json!({});
        SharedOverrides::new(Overrides::new(vec![templating_rule()]).unwrap())
            .apply_reporting_errors("op", &[], "/x", &mut body, &ConditionContext::new(), None);
        let made = &body["made"];
        assert_eq!(made["fixed"], "7");
        assert_ne!(made["from_file"], "{{fs.readFile \"secret.txt\"}}", "{body}");
        assert_ne!(made["sealed"], "{{encrypt \"hello\"}}", "{body}");
    }

    /// A rule saved through the dashboard keeps `post_templating` off, its
    /// default, and still answers its `{{uuid}}` template with a fresh value
    /// on every response: Dana's `dana-qa-{{uuid}}` came back as the
    /// spec's `"example string"` and then as the literal template. The
    /// rest of the generated body is left as it was.
    #[test]
    fn a_patch_value_template_is_expanded_on_every_response_without_post_templating() {
        let claim_id = || {
            rule(
                &["operation:createClaim"],
                vec![PatchOp::Replace {
                    path: "/claimId".to_string(),
                    value: json!("dana-qa-{{uuid}}"),
                }],
            )
        };
        assert!(!claim_id().post_templating);
        for overrides in [
            Overrides::new_sandboxed(vec![claim_id()]).unwrap(),
            Overrides::new(vec![claim_id()]).unwrap(),
        ] {
            let shared = SharedOverrides::new(overrides);
            let answer = || {
                let mut body = json!({"claimId": "example string", "note": "{{uuid}}"});
                let unapplied = shared.apply_reporting_errors(
                    "createClaim",
                    &[],
                    "/claims",
                    &mut body,
                    &ConditionContext::new(),
                    None,
                );
                assert!(unapplied.is_empty(), "{unapplied:?}");
                assert_eq!(body["note"], "{{uuid}}", "only the rule's own value is expanded");
                body["claimId"].as_str().unwrap().to_string()
            };
            let (first, second) = (answer(), answer());
            for made in [&first, &second] {
                let id = made.strip_prefix("dana-qa-").unwrap_or_else(|| panic!("{made}"));
                assert!(uuid::Uuid::parse_str(id).is_ok(), "{made}");
            }
            assert_ne!(first, second, "each response gets its own value");
        }
    }

    /// The request a rule that reads the request body is applied to
    fn asking_with<'a>(headers: &'a axum::http::HeaderMap, body: &'a [u8]) -> OverrideRequest<'a> {
        OverrideRequest {
            method: "POST",
            path_template: "/x",
            operation_id: "op",
            tags: &[],
            headers,
            query: None,
            body,
        }
    }

    /// A request body with `pad` bytes of padding around a plan
    fn request_body(pad: usize) -> String {
        format!("{{\"plan\":\"pro\",\"pad\":\"{}\"}}", "x".repeat(pad))
    }

    /// A sandboxed rule set's conditions are not given a request body past
    /// their limit, since parsing one costs by its size (#1972). A rule whose
    /// condition reads it is skipped for that request and says why, while a
    /// rule whose condition reads a header still applies. The operator's own
    /// rule set reads any body.
    #[test]
    fn a_sandboxed_rule_set_does_not_read_a_request_body_past_its_limit() {
        let mut by_body = rule(
            &["operation:op"],
            vec![PatchOp::Add {
                path: "/c".to_string(),
                value: json!(true),
            }],
        );
        by_body.when = Some("$.request.body.plan == 'pro'".to_string());
        let mut by_header = by_body.clone();
        by_header.when = Some("header[x-tier]=gold".to_string());
        by_header.patch = vec![PatchOp::Add {
            path: "/h".to_string(),
            value: json!(true),
        }];
        let sandboxed = SharedOverrides::new(
            Overrides::new_sandboxed(vec![by_body.clone(), by_header]).unwrap(),
        );
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("x-tier", "gold".parse().unwrap());

        // Within the limit both conditions are evaluated against the request.
        let small = request_body(1024);
        let mut body = json!({});
        assert!(
            sandboxed.apply(&asking_with(&headers, small.as_bytes()), &mut body).is_empty(),
            "both rules were decided"
        );
        assert_eq!(body["h"], true, "the header condition was evaluated");

        // Past it, the rule that reads the body is skipped and says why.
        let large = request_body(SANDBOX_CONDITION_BODY_BYTES);
        assert!(large.len() > SANDBOX_CONDITION_BODY_BYTES);
        let mut body = json!({});
        let unapplied = sandboxed.apply(&asking_with(&headers, large.as_bytes()), &mut body);
        assert_eq!(body, json!({"h": true}), "the header is still read");
        assert_eq!(unapplied.len(), 1);
        assert_eq!(unapplied[0].rule, 0);
        assert_eq!(
            unapplied[0].message,
            format!(
                "its condition reads the request body, which at {} bytes is larger than the \
                 {SANDBOX_CONDITION_BODY_BYTES} bytes conditions are given",
                large.len()
            )
        );

        let own = SharedOverrides::new(Overrides::new(vec![by_body]).unwrap());
        let mut body = json!({});
        assert!(own.apply(&asking_with(&headers, large.as_bytes()), &mut body).is_empty());
    }
}
