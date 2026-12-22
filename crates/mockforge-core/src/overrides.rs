//! Overrides engine with templating helpers.
//!
//! This module provides a comprehensive override system for modifying
//! API responses based on operation IDs, tags, paths, and conditions.

use crate::conditions::{evaluate_condition, ConditionContext};
use crate::templating::expand_tokens as core_expand_tokens;
use mockforge_openapi::response_rewriter::RuleError;
use serde_json::Value;
use std::sync::{Arc, RwLock};

pub mod loader;
pub mod models;
pub mod patcher;

// Re-export main types and functions for convenience
pub use loader::{OVERRIDES_GLOB_ENV, OVERRIDES_INLINE_ENV};
pub use models::{OverrideMode, OverrideRule, Overrides, OverridesError, PatchOp, Target};
pub use patcher::*;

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
        drop(self.apply_reporting_errors(operation_id, tags, path, body, context));
    }

    /// Apply overrides with condition evaluation, and name every patch that
    /// could not be applied.
    fn apply_reporting_errors(
        &self,
        operation_id: &str,
        tags: &[String],
        path: &str,
        body: &mut Value,
        context: &ConditionContext,
    ) -> Vec<RuleError> {
        let mut unapplied = Vec::new();
        for (index, (r, targets)) in self.compiled().enumerate() {
            if !r.enabled || !targets.iter().any(|t| t.matches(operation_id, tags, path)) {
                continue;
            }

            if let Some(ref condition) = r.when {
                match evaluate_condition(condition, context) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(e) => {
                        tracing::warn!("Failed to evaluate condition '{}': {}", condition, e);
                        continue;
                    }
                }
            }

            for op in &r.patch {
                let failed = match r.mode {
                    OverrideMode::Replace => apply_patch(body, op).err(),
                    OverrideMode::Merge => apply_merge_patch(body, op).err(),
                };
                if let Some(error) = failed {
                    tracing::warn!(
                        rule = index,
                        name = ?r.name,
                        operation_id,
                        path,
                        %error,
                        "Override rule could not be applied; that patch was skipped"
                    );
                    unapplied.push(RuleError {
                        rule: index,
                        name: r.name.clone(),
                        message: error.to_string(),
                    });
                }
            }

            if r.post_templating {
                *body = core_expand_tokens(body);
            }
        }
        unapplied
    }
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

    /// Apply the current rules to a response body, and name every patch that
    /// could not be applied
    pub(crate) fn apply_reporting_errors(
        &self,
        operation_id: &str,
        tags: &[String],
        path: &str,
        body: &mut Value,
        context: &ConditionContext,
    ) -> Vec<RuleError> {
        let overrides = self.read();
        if overrides.rules().is_empty() {
            return Vec::new();
        }
        overrides.apply_reporting_errors(operation_id, tags, path, body, context)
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
        let unapplied =
            shared.apply_reporting_errors("op", &[], "/x", &mut body, &ConditionContext::new());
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
            .apply_reporting_errors("op", &[], "/x", &mut body, &ConditionContext::new())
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
}
