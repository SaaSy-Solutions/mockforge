//! Whether a deployed spec asks for credentials, so the UI can point out a
//! mock that serves such a spec with `enforce_auth` off.
use super::HostedMock;
use serde_json::Value;

const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

/// `None` when the mock has a spec the registry holds no current snapshot of.
/// Only the shared runtime snapshots it; an isolated one loads the URL itself.
pub(super) fn declared(mock: &HostedMock) -> Option<bool> {
    let Some(source) = mock.openapi_spec_url.as_deref() else {
        return Some(false);
    };
    let digest = mock.metadata_json.get("runtime_openapi_source_sha256")?.as_str()?;
    if digest != crate::deployment::spec_source::fingerprint(source) {
        return None;
    }
    mock.metadata_json.get("runtime_openapi").map(requires_credentials)
}

/// The rule the runtime enforces: an operation's own `security` replaces the
/// document's, and an empty list or an empty alternative lets anyone in.
fn requires_credentials(document: &Value) -> bool {
    let global = document.get("security");
    document
        .get("paths")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|paths| paths.values())
        .flat_map(|item| METHODS.iter().filter_map(|method| item.get(*method)))
        .filter_map(|operation| operation.get("security").or(global)?.as_array())
        .any(|alternatives| {
            !alternatives.is_empty()
                && alternatives
                    .iter()
                    .all(|scheme| scheme.as_object().is_some_and(|names| !names.is_empty()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(global: Value, operation: Value) -> Value {
        let mut document = json!({"openapi": "3.0.0", "paths": {"/pets": {"get": operation}}});
        if !global.is_null() {
            document["security"] = global;
        }
        document
    }

    #[test]
    fn spec_security_follows_the_rule_the_runtime_enforces() {
        let key = json!([{"apiKey": []}]);
        assert!(requires_credentials(&spec(key.clone(), json!({}))));
        assert!(requires_credentials(&spec(Value::Null, json!({"security": key.clone()}))));
        assert!(!requires_credentials(&spec(Value::Null, json!({}))));
        // The operation opts out of the document's requirement.
        assert!(!requires_credentials(&spec(key, json!({"security": []}))));
        // An empty alternative makes the credentials optional.
        assert!(!requires_credentials(&spec(json!([{"apiKey": []}, {}]), json!({}))));
    }

    #[test]
    fn spec_security_is_unknown_without_a_current_snapshot() {
        let mut mock = crate::deployment::cloudflare::tests::deployment(&["http"], json!({}));
        mock.openapi_spec_url = None;
        assert_eq!(declared(&mock), Some(false));

        let source = "https://specs.example.test/pets.json";
        mock.openapi_spec_url = Some(source.into());
        assert_eq!(declared(&mock), None);

        mock.metadata_json = json!({
            "runtime_openapi": spec(json!([{"apiKey": []}]), json!({})),
            "runtime_openapi_source_sha256": crate::deployment::spec_source::fingerprint(source),
        });
        assert_eq!(declared(&mock), Some(true));

        mock.openapi_spec_url = Some("https://specs.example.test/other.json".into());
        assert_eq!(declared(&mock), None);
    }

    #[test]
    fn redeploy_request_carries_the_auth_choice_only_when_sent() {
        let parse = |body| serde_json::from_value::<super::super::RedeployRequest>(body).unwrap();
        assert_eq!(parse(json!({"enforce_auth": true})).enforce_auth, Some(true));
        assert_eq!(parse(json!({})).enforce_auth, None);
    }

    #[test]
    fn deployment_response_reports_auth_enforcement() {
        let mut mock = crate::deployment::cloudflare::tests::deployment(&["http"], json!({}));
        mock.enforce_auth = false;
        let body = serde_json::to_value(super::super::DeploymentResponse::from(mock)).unwrap();
        assert_eq!(body["enforce_auth"], json!(false));
        assert!(body.get("spec_declares_security").is_some());
    }
}
