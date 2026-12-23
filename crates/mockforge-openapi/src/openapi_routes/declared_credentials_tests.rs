//! What a hosted mock with auth on requires of routes outside its spec, and
//! how many spec operations it leaves public (#1981).

use super::*;
use serde_json::json;

fn spec(global: Option<Value>, schemes: Value) -> OpenApiSpec {
    let mut document = json!({
        "openapi": "3.0.3",
        "info": { "title": "Doc", "version": "1" },
        "paths": {
            "/secure": { "get": {
                "security": [{ "Key": [] }],
                "responses": { "200": { "description": "ok" } }
            } },
            "/open": { "get": {
                "security": [],
                "responses": { "200": { "description": "ok" } }
            } },
            "/optional": { "get": {
                "security": [{ "Key": [] }, {}],
                "responses": { "200": { "description": "ok" } }
            } },
            "/default": {
                "get": { "responses": { "200": { "description": "ok" } } },
                "post": { "responses": { "200": { "description": "ok" } } }
            }
        },
        "components": { "securitySchemes": schemes }
    });
    if let Some(global) = global {
        document["security"] = global;
    }
    OpenApiSpec::from_json(document).unwrap()
}

fn schemes() -> Value {
    json!({
        "Key": { "type": "apiKey", "in": "header", "name": "X-API-Key" },
        "Bearer": { "type": "http", "scheme": "bearer" }
    })
}

/// The required scheme names, sorted: order carries no meaning in either list.
fn names(requirements: Option<Vec<openapiv3::SecurityRequirement>>) -> Option<Vec<Vec<String>>> {
    requirements.map(|alternatives| {
        let mut alternatives: Vec<Vec<String>> = alternatives
            .into_iter()
            .map(|names| {
                let mut names: Vec<String> = names.into_keys().collect();
                names.sort();
                names
            })
            .collect();
        alternatives.sort();
        alternatives
    })
}

#[test]
fn the_top_level_requirement_is_required_when_it_names_a_scheme() {
    let both = json!([{ "Key": [], "Bearer": [] }]);
    assert_eq!(
        names(declared_credentials(&spec(Some(both), schemes()))),
        Some(vec![vec!["Bearer".to_string(), "Key".to_string()]])
    );
    // An anonymous alternative is dropped, not honoured.
    let optional = json!([{ "Bearer": [] }, {}]);
    assert_eq!(
        names(declared_credentials(&spec(Some(optional), schemes()))),
        Some(vec![vec!["Bearer".to_string()]])
    );
}

#[test]
fn without_a_naming_top_level_requirement_any_declared_scheme_is_required() {
    let any = Some(vec![vec!["Bearer".to_string()], vec!["Key".to_string()]]);
    for global in [None, Some(json!([])), Some(json!([{}]))] {
        assert_eq!(
            names(declared_credentials(&spec(global.clone(), schemes()))),
            any,
            "{global:?}"
        );
    }
}

#[test]
fn nothing_is_required_without_a_declared_scheme() {
    for global in [None, Some(json!([])), Some(json!([{}]))] {
        assert_eq!(declared_credentials(&spec(global.clone(), json!({}))), None, "{global:?}");
    }
}

#[test]
fn public_operations_follow_each_operations_own_security() {
    let count = |global| public_operation_count(Arc::new(spec(global, schemes())));
    // `/open` and `/optional` always; both `/default` operations without a
    // top-level requirement, or with one that lets anyone in.
    assert_eq!(count(None), 4);
    assert_eq!(count(Some(json!([]))), 4);
    assert_eq!(count(Some(json!([{}]))), 4);
    assert_eq!(count(Some(json!([{ "Key": [] }]))), 2);
}
