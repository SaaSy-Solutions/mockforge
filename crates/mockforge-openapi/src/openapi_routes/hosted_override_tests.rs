//! The response override rules a hosted router is given. A registry builds
//! a hosted tenant's router itself, so the tenant's rules are handed to the
//! builder; the router takes nothing from the registry or the environment.
//! A rule that cannot be applied is skipped and logged everywhere, and on a
//! hosted router the response names it, where the tenant's log cannot.

use super::*;
use serde_json::json;
use tower::ServiceExt;

/// Sets `overridden` on every response, or reports rule 1 as failed.
struct Hook {
    fail: bool,
}

impl OverrideHook for Hook {
    fn apply(&self, _request: &OverrideRequest<'_>, body: &mut Value) -> Vec<RuleError> {
        if self.fail {
            return vec![RuleError {
                rule: 1,
                name: Some("vip tier".to_string()),
                message: "replace \"/tier\" does not apply to this response".to_string(),
            }];
        }
        body["overridden"] = Value::Bool(true);
        Vec::new()
    }
}

fn hook(fail: bool) -> Arc<dyn OverrideHook> {
    Arc::new(Hook { fail })
}

fn spec() -> OpenApiSpec {
    OpenApiSpec::from_json(json!({
        "openapi": "3.0.0",
        "info": {"title": "Overrides", "version": "1"},
        "paths": {
            "/users": {"get": {"responses": {"200": {"description": "ok", "content": {
                "application/json": {"example": {"tier": "standard"}}
            }}}}},
            "/search": {"get": {
                "x-mockforge-answers": [
                    {"when": {"query": {"status": "OR 1=2"}}, "then": {"status": 200, "body": {"tier": "standard", "injected": true}}}
                ],
                "responses": {"200": {"description": "ok", "content": {
                    "application/json": {"example": {"tier": "standard"}}
                }}}}
            }
        }
    }))
    .expect("a spec")
}

async fn answer(router: Router, path: &str) -> (axum::http::StatusCode, Value, String) {
    let response = router
        .oneshot(
            axum::http::Request::builder()
                .uri(path)
                .body(axum::body::Body::empty())
                .expect("a request"),
        )
        .await
        .expect("the router answers");
    let status = response.status();
    let named = response
        .headers()
        .get(OVERRIDE_ERROR_HEADER)
        .map(|value| value.to_str().unwrap().to_string())
        .unwrap_or_default();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("a body");
    (status, serde_json::from_slice(&bytes).expect("JSON"), named)
}

const NAMED: &str =
    "override rule 1 (\"vip tier\"): replace \"/tier\" does not apply to this response";

#[tokio::test]
async fn a_hosted_router_applies_the_rules_it_is_given_and_nothing_else() {
    let plain = OpenApiRouteRegistry::new_with_options(spec(), ValidationOptions::default())
        .build_hosted_router_with_auth(false);
    assert_eq!(
        answer(plain, "/users").await,
        (axum::http::StatusCode::OK, json!({"tier": "standard"}), String::new())
    );

    let given = OpenApiRouteRegistry::new_with_options(spec(), ValidationOptions::default())
        .build_hosted_router_with_auth_and_overrides(false, Some(hook(false)));
    assert_eq!(
        answer(given.clone(), "/users").await,
        (
            axum::http::StatusCode::OK,
            json!({"tier": "standard", "overridden": true}),
            String::new()
        )
    );
    // An answer the spec gives a request is a response too.
    assert_eq!(
        answer(given, "/search?status=OR%201%3D2").await,
        (
            axum::http::StatusCode::OK,
            json!({"tier": "standard", "injected": true, "overridden": true}),
            String::new()
        )
    );
}

#[tokio::test]
async fn a_hosted_router_takes_no_rules_from_the_registry_it_is_built_from() {
    let inherited = OpenApiRouteRegistry::new_with_options(spec(), ValidationOptions::default())
        .with_overrides(hook(false))
        .build_hosted_router_with_auth(false);
    assert_eq!(
        answer(inherited.clone(), "/users").await,
        (axum::http::StatusCode::OK, json!({"tier": "standard"}), String::new())
    );
    // The builder that takes rules does not read the registry's either.
    let explicit = OpenApiRouteRegistry::new_with_options(spec(), ValidationOptions::default())
        .with_overrides(hook(false))
        .build_hosted_router_with_auth_and_overrides(false, None);
    assert_eq!(answer(explicit, "/users").await.1, json!({"tier": "standard"}));
}

/// A rule is written for one answer of an operation, and the mock answers
/// the operation other ways the rule has nothing to apply to. The response
/// is served without the rule, and names it for the owner.
#[tokio::test]
async fn a_hosted_router_names_a_rule_that_could_not_be_applied_and_answers_all_the_same() {
    for path in ["/users", "/search?status=OR%201%3D2"] {
        let router = OpenApiRouteRegistry::new_with_options(spec(), ValidationOptions::default())
            .build_hosted_router_with_auth_and_overrides(false, Some(hook(true)));
        let (status, body, named) = answer(router, path).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{path}");
        assert!(body.get("overridden").is_none(), "{path}");
        assert_eq!(named, NAMED, "{path}");
    }
}

/// A self-hosted server's owner reads its log, which the engine writes.
#[tokio::test]
async fn a_self_hosted_router_answers_without_a_rule_that_could_not_be_applied() {
    let router = OpenApiRouteRegistry::new_with_options(spec(), ValidationOptions::default())
        .with_overrides(hook(true))
        .build_router();
    assert_eq!(
        answer(router, "/users").await,
        (axum::http::StatusCode::OK, json!({"tier": "standard"}), String::new())
    );
}

/// The header is one printable ASCII line of a bounded length, whatever a
/// rule's name holds.
#[tokio::test]
async fn the_header_holds_every_failed_rule_in_printable_ascii_of_a_bounded_length() {
    let failures = vec![
        RuleError {
            rule: 0,
            name: Some("r\u{e9}sum\u{e9} \u{1f642}".to_string()),
            message: "remove \"/absent\" does not apply to this response".to_string(),
        },
        RuleError {
            rule: 3,
            name: None,
            message: "x".repeat(1000),
        },
    ];
    let named = async move {
        let router = OpenApiRouteRegistry::new_with_options(spec(), ValidationOptions::default())
            .build_hosted_router_with_auth_and_overrides(false, Some(Arc::new(Failures(failures))));
        answer(router, "/users").await.2
    }
    .await;
    assert!(
        named.starts_with("override rule 0 (\"r?sum? ?\"): remove \"/absent\""),
        "{named}"
    );
    assert!(named.contains("; override rule 3: xxxxxxxx"), "{named}");
    assert_eq!(named.len(), MAX_OVERRIDE_ERROR_HEADER);
    assert!(named.ends_with("..."), "{named}");
    assert!(named.is_ascii() && !named.contains(['\n', '\r']), "{named}");
}

/// Reports a fixed list of failed rules and leaves the body alone.
struct Failures(Vec<RuleError>);

impl OverrideHook for Failures {
    fn apply(&self, _request: &OverrideRequest<'_>, _body: &mut Value) -> Vec<RuleError> {
        self.0.clone()
    }
}
