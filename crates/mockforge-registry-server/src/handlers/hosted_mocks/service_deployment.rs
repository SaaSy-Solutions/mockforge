//! Build hosted-mock configuration from a cloud service's stored routes.

use mockforge_core::config::RouteConfig;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

/// Hash the service routes exactly as stored. Canonical JSON keeps object key
/// order and insignificant whitespace out of the comparison.
pub(crate) fn service_routes_revision(routes: &Value) -> Result<String, String> {
    let canonical = serde_jcs::to_vec(routes)
        .map_err(|error| format!("Service routes cannot be canonicalized: {error}"))?;
    Ok(hex::encode(Sha256::digest(canonical.as_slice())))
}

/// Replace the hosted configuration's `routes` array with the service's
/// enabled routes, converted into the configured-routes shape the hosted
/// runtime already serves.
pub(crate) fn service_config_from_routes(
    base_config: Value,
    service_routes: &Value,
) -> Result<Value, String> {
    let service_routes = service_routes
        .as_array()
        .ok_or_else(|| "Service routes must be a JSON array".to_string())?;
    let mut routes = Vec::new();
    for (index, route) in service_routes.iter().enumerate() {
        if route.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        routes.push(configured_route(route, index)?);
    }

    // The shared runtime consumes exactly these `RouteConfig` values. Compile
    // them through the same router builder now so a service deploy is refused
    // for the same path, method, duplicate or response errors that would
    // otherwise only surface after the deployment was created.
    let _router =
        mockforge_http::configured_routes::build_configured_routes_router(routes.clone(), false)?;

    let mut config = if base_config.is_object() {
        base_config
    } else {
        json!({})
    };
    let serialized = serde_json::to_value(routes)
        .map_err(|error| format!("Service routes cannot be serialized: {error}"))?;
    config
        .as_object_mut()
        .ok_or_else(|| "Hosted configuration must be a JSON object".to_string())?
        .insert("routes".to_string(), serialized);
    Ok(config)
}

/// Normalize the two service-route wire shapes into the one configured-route
/// shape. Imported routes already carry a nested `response`; hand-added
/// routes carry `status_code` and `response_body` at the top level. Both end
/// up deserialized as `RouteConfig`, the same conversion the configured-routes
/// runtime uses for persisted configuration.
fn configured_route(route: &Value, index: usize) -> Result<RouteConfig, String> {
    let mut normalized = if route.get("response").is_some() {
        route.clone()
    } else {
        hand_added_route_as_configured_shape(route, index)?
    };

    if let Some(path) = normalized.get("path").and_then(Value::as_str) {
        let path = normalize_colon_path_parameters(path);
        normalized["path"] = Value::String(path);
    }
    if let Some(body) = normalized
        .get_mut("response")
        .and_then(Value::as_object_mut)
        .and_then(|response| response.get_mut("body"))
    {
        let parsed = json_body_value(std::mem::take(body));
        *body = parsed;
    }

    serde_json::from_value(normalized)
        .map_err(|error| format!("Invalid service route {}: {}", index + 1, error))
}

fn hand_added_route_as_configured_shape(route: &Value, index: usize) -> Result<Value, String> {
    let object = route
        .as_object()
        .ok_or_else(|| format!("Invalid service route {}: expected an object", index + 1))?;
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .filter(|method| !method.trim().is_empty())
        .ok_or_else(|| format!("Invalid service route {}: method is required", index + 1))?;
    let path = object
        .get("path")
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| format!("Invalid service route {}: path is required", index + 1))?;
    let status = object
        .get("status_code")
        .or_else(|| object.get("statusCode"))
        .or_else(|| object.get("status"))
        .and_then(Value::as_u64)
        .unwrap_or(200);
    let status = u16::try_from(status)
        .map_err(|_| format!("Invalid service route {}: status is out of range", index + 1))?;

    let mut response = Map::new();
    response.insert("status".to_string(), json!(status));
    if let Some(headers) = object.get("response_headers").and_then(Value::as_object) {
        response.insert(
            "headers".to_string(),
            Value::Object(
                headers
                    .iter()
                    .filter_map(|(name, value)| {
                        value.as_str().map(|value| (name.clone(), Value::String(value.to_string())))
                    })
                    .collect(),
            ),
        );
    }
    if let Some(body) = object.get("response_body").or_else(|| object.get("responseBody")) {
        if !body.as_str().is_some_and(|body| body.trim().is_empty()) {
            response.insert("body".to_string(), json_body_value(body.clone()));
        }
    }

    Ok(json!({
        "method": method,
        "path": path,
        "response": Value::Object(response),
    }))
}

/// A hand-entered body is text at the service boundary. Valid JSON is served
/// as that JSON value; anything else remains a JSON string.
fn json_body_value(body: Value) -> Value {
    match body {
        Value::String(text) => match serde_json::from_str(&text) {
            Ok(parsed) => parsed,
            Err(_) => Value::String(text),
        },
        other => other,
    }
}

/// Imported OpenAPI routes historically use Express-style `:id` segments.
/// The configured-routes runtime registers Axum-style `{id}` segments.
fn normalize_colon_path_parameters(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            segment
                .strip_prefix(':')
                .filter(|name| !name.is_empty())
                .map(|name| format!("{{{name}}}"))
                .unwrap_or_else(|| segment.to_string())
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hand_added_service_route_produces_a_served_configured_route() {
        let service_routes = json!([
            {
                "id": "hand-added",
                "method": "POST",
                "path": "/hand-added/{id}",
                "enabled": true,
                "status_code": 201,
                "response_body": "{\"created\":true}"
            }
        ]);

        let config = service_config_from_routes(json!({}), &service_routes).unwrap();
        let routes = config["routes"].as_array().unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0]["method"], "POST");
        assert_eq!(routes[0]["path"], "/hand-added/{id}");
        assert_eq!(routes[0]["response"]["status"], 201);
        assert_eq!(routes[0]["response"]["body"], json!({"created": true}));
    }

    #[test]
    fn imported_service_route_uses_its_nested_response_and_axum_path_shape() {
        let service_routes = json!([
            {
                "method": "GET",
                "path": "/users/:id",
                "enabled": true,
                "status_code": 200,
                "response": {
                    "status": 200,
                    "headers": {"content-type": "application/json"},
                    "body": "{\"id\":7}"
                }
            },
            {
                "method": "DELETE",
                "path": "/users/:id",
                "enabled": false,
                "status_code": 204,
                "response": {"status": 204, "headers": {}, "body": ""}
            }
        ]);

        let config = service_config_from_routes(json!({}), &service_routes).unwrap();
        let routes = config["routes"].as_array().unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0]["path"], "/users/{id}");
        assert_eq!(routes[0]["response"]["status"], 200);
        assert_eq!(routes[0]["response"]["body"], json!({"id": 7}));
    }

    #[test]
    fn service_revision_is_stable_and_changes_when_a_route_changes() {
        let routes = json!([
            {"method":"GET","path":"/users","status_code":200,"enabled":true}
        ]);
        let same_routes_different_key_order = json!([
            {"enabled":true,"status_code":200,"path":"/users","method":"GET"}
        ]);
        let revision = service_routes_revision(&routes).unwrap();

        assert_eq!(revision, service_routes_revision(&same_routes_different_key_order).unwrap());
        assert_eq!(revision.len(), 64);

        let changed = json!([
            {"method":"GET","path":"/users","status_code":201,"enabled":true}
        ]);
        assert_ne!(revision, service_routes_revision(&changed).unwrap());
    }
}
