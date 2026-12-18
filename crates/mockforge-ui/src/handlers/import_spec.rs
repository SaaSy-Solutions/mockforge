//! OpenAPI and Swagger import for the Import page.
//!
//! The routes come from `mockforge_core::import::import_openapi_spec`, the converter
//! that also backs `mockforge import openapi`, the `/specs` import API and the
//! registry's cloud import, so a document turns into the same mock routes wherever
//! it is imported. This module adds what the Import page needs around it:
//!
//! * errors that say where the problem is: a syntax error names its line and column,
//!   a missing or unsupported version field names its JSON pointer, and a structural
//!   problem keeps the converter's pointer;
//! * the preview payload the page shows before an import;
//! * route selection, so routes unticked in the preview are left out of the import.

// The converter lives in `mockforge_core::import`, deprecated in favour of
// mockforge-import. The Import page shares it with the Postman, Insomnia and cURL
// handlers, whose move is waiting on `workspace_import::create_workspace_from_*`
// (see the note at the top of `handlers.rs`).
#![allow(deprecated)]

use mockforge_core::import::{import_openapi_spec, OpenApiImportResult, OpenApiMockForgeRoute};
use serde_json::{json, Value};
use std::collections::HashSet;

/// Which OpenAPI dialect a document declares, read from its root as written.
///
/// A Swagger 2.0 document is up-converted before it is read, after which its version
/// reads "3.0.3". Keeping what the user actually sent lets the page say so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecKind {
    /// `openapi` or `swagger`: the root field that declares the dialect.
    dialect: &'static str,
    /// The version as the document spells it, such as "3.1.0" or "2.0".
    version: String,
}

impl SpecKind {
    /// How the Import page names the dialect, such as "OpenAPI 3.1.0" or "Swagger 2.0".
    fn label(&self) -> String {
        match self.dialect {
            "swagger" => format!("Swagger {}", self.version),
            _ => format!("OpenAPI {}", self.version),
        }
    }
}

/// Parse an OpenAPI 3.0, OpenAPI 3.1 or Swagger 2.0 document given as JSON or YAML.
///
/// The error is worded for the Import page: it names the line and column of a syntax
/// error, or the JSON pointer of the field at fault.
pub fn parse_openapi(
    content: &str,
    base_url: Option<&str>,
) -> Result<(OpenApiImportResult, SpecKind), String> {
    // A byte-order mark left by a Windows editor is not part of the document.
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);

    if content.trim().is_empty() {
        return Err(
            "The specification is empty. Choose a file that holds it, or paste the document."
                .to_string(),
        );
    }

    let document = parse_document(content)?;
    let kind = check_version(&document)?;
    check_info_types(&document)?;

    match import_openapi_spec(content, base_url) {
        Ok(result) => Ok((result, kind)),
        Err(message) => Err(reword_converter_error(&message, &kind)),
    }
}

/// Read the document as JSON or YAML, keeping the position of a syntax error.
///
/// Which reader applies follows the converter: a document that opens with `{` or
/// `[` is JSON, anything else is YAML.
fn parse_document(content: &str) -> Result<Value, String> {
    let trimmed = content.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return serde_json::from_str::<Value>(content)
            .map_err(|error| format!("Invalid JSON: {error}"));
    }

    serde_yaml::from_str::<Value>(content).map_err(|error| format!("Invalid YAML: {error}"))
}

/// Check that the document declares a dialect and a version the converter reads.
fn check_version(document: &Value) -> Result<SpecKind, String> {
    if !document.is_object() {
        return Err(format!(
            "The document must be an object with an `openapi` or `swagger` field at its \
             root, not {}.",
            describe_json_type(document)
        ));
    }

    // The converter reads `swagger` first, so a document carrying both fields is
    // treated as Swagger 2.0 here as well.
    if let Some(version) = document.get("swagger") {
        let version = version_string(version, "swagger", "2.0")?;
        if !version.starts_with("2.") {
            return Err(format!(
                "Unsupported Swagger version \"{version}\" at /swagger. Swagger 2.0 is the \
                 only Swagger release that imports; an OpenAPI 3 document declares \
                 `openapi: \"3.0.3\"` at its root instead."
            ));
        }
        return Ok(SpecKind {
            dialect: "swagger",
            version: version.to_string(),
        });
    }

    let version = document.get("openapi").ok_or_else(|| describe_foreign_document(document))?;
    let version = version_string(version, "openapi", "3.0.3")?;
    if version.starts_with("3.0") || version.starts_with("3.1") {
        Ok(SpecKind {
            dialect: "openapi",
            version: version.to_string(),
        })
    } else if version.starts_with("2.") {
        Err(format!(
            "Unsupported OpenAPI version \"{version}\" at /openapi. A Swagger 2.0 document \
             declares `swagger: \"2.0\"` at its root; OpenAPI 3 documents use 3.0.x or 3.1.x."
        ))
    } else {
        Err(format!(
            "Unsupported OpenAPI version \"{version}\" at /openapi. MockForge imports \
             OpenAPI 3.0.x and 3.1.x."
        ))
    }
}

/// Read a root version field as the string every OpenAPI release requires it to be.
fn version_string<'a>(version: &'a Value, field: &str, example: &str) -> Result<&'a str, String> {
    version.as_str().ok_or_else(|| {
        format!(
            "The `{field}` field at /{field} must be a string such as \"{example}\", not {}. \
             Quote the value: `{field}: \"{example}\"`.",
            describe_json_type(version)
        )
    })
}

/// `info.title` and `info.version` are strings in every OpenAPI release. An unquoted
/// YAML value such as `version: 1.0` gets past the converter's validator and then
/// fails in its typed reader, which does not say which field is wrong.
fn check_info_types(document: &Value) -> Result<(), String> {
    let info = document.get("info");
    for (field, example) in [("title", "Claims Processing API"), ("version", "1.0.0")] {
        let Some(value) = info.and_then(|info| info.get(field)) else {
            continue;
        };
        if !value.is_string() {
            return Err(format!(
                "The `info.{field}` field at /info/{field} must be a string such as \
                 \"{example}\", not {}. Quote the value: `{field}: \"{example}\"`.",
                describe_json_type(value)
            ));
        }
    }
    Ok(())
}

/// Keep the converter's validation errors, which already carry a JSON pointer, and
/// reword the two failures that do not: its typed reader always says "JSON", also
/// for a YAML document, and wraps its cause in two prefixes a reader cannot act on.
fn reword_converter_error(message: &str, kind: &SpecKind) -> String {
    // "Invalid OpenAPI specification: Validation error: ..." says "error" twice.
    let message = message.replace(
        "Invalid OpenAPI specification: Validation error: ",
        "Invalid OpenAPI specification: ",
    );
    const TYPED_READER: &str = "Failed to parse JSON OpenAPI spec: ";
    let Some((_, cause)) = message.split_once(TYPED_READER) else {
        return message;
    };

    let mut error = format!("The {} document could not be read: {cause}", kind.label());
    if kind.dialect == "openapi" && kind.version.starts_with("3.1") {
        error.push_str(
            " OpenAPI 3.1 has a few forms MockForge does not read yet: `examples` as a list \
             instead of a map, or a number instead of a boolean for `exclusiveMinimum` and \
             `exclusiveMaximum`. The OpenAPI 3.0 form of that field imports.",
        );
    }
    error
}

fn describe_json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// Say what a document that declares neither `openapi` nor `swagger` looks like.
fn describe_foreign_document(document: &Value) -> String {
    let info = document.get("info");
    let postman = info.is_some_and(|info| info.get("_postman_id").is_some())
        || info
            .and_then(|info| info.get("schema"))
            .and_then(Value::as_str)
            .is_some_and(|schema| schema.contains("postman"));

    if document.get("asyncapi").is_some() {
        "This is an AsyncAPI document. The Import page reads OpenAPI and Swagger; import \
         AsyncAPI with `mockforge import asyncapi`."
            .to_string()
    } else if document.get("item").is_some() && postman {
        "This looks like a Postman collection, not an OpenAPI or Swagger document: neither \
         `openapi` nor `swagger` is set at the root. Use the Postman tab instead."
            .to_string()
    } else if document.get("__export_format").is_some() || document.get("_type").is_some() {
        "This looks like an Insomnia export, not an OpenAPI or Swagger document: neither \
         `openapi` nor `swagger` is set at the root. Use the Insomnia tab instead."
            .to_string()
    } else {
        "Not an OpenAPI or Swagger document: neither `openapi` nor `swagger` is set at the \
         root. An OpenAPI 3 document starts with `openapi: 3.0.3`, a Swagger 2.0 document \
         with `swagger: \"2.0\"`."
            .to_string()
    }
}

/// The Import page's preview of a parsed document: the route fields the Postman,
/// Insomnia and cURL previews send, plus the title and version the document
/// declares, so the user can tell they picked the right file.
pub fn preview_payload(result: &OpenApiImportResult, kind: &SpecKind) -> Value {
    let routes: Vec<Value> = result.routes.iter().map(preview_route).collect();
    json!({
        "success": true,
        "routes": routes,
        "variables": {},
        "warnings": result.warnings,
        "spec": {
            "title": result.spec_info.title,
            "version": result.spec_info.version,
            "spec_type": kind.label(),
        }
    })
}

fn preview_route(route: &OpenApiMockForgeRoute) -> Value {
    json!({
        "method": route.method,
        "path": route.path,
        "headers": &route.headers,
        "body": &route.body,
        "status_code": route.response.status,
        "response": {
            "status": route.response.status,
            "headers": &route.response.headers,
            "body": &route.response.body,
        }
    })
}

/// Keep the routes at the given indexes of the preview's `routes` array.
pub fn retain_selected_routes(routes: &mut Vec<OpenApiMockForgeRoute>, selected: &[usize]) {
    let selected: HashSet<usize> = selected.iter().copied().collect();
    let mut index = 0;
    routes.retain(|_| {
        let keep = selected.contains(&index);
        index += 1;
        keep
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::{import_openapi, preview_import, AdminState};
    use axum::extract::State;
    use axum::Json;
    use mockforge_core::{
        workspace_persistence::WorkspacePersistence, Folder, HttpMethod, MockRequest, Workspace,
    };
    use std::path::Path;
    use std::sync::Arc;

    const CLAIMS_YAML: &str = include_str!("../../tests/fixtures/openapi/claims-api.yaml");
    const CLAIMS_SWAGGER: &str =
        include_str!("../../tests/fixtures/openapi/claims-api.swagger2.yaml");
    const CLAIMS_31_JSON: &str = include_str!("../../tests/fixtures/openapi/claims-api-3.1.json");

    /// Every operation of the claims API as the preview lists it: (method, path, status).
    const CLAIMS_ROUTES: [(&str, &str, u16); 9] = [
        ("GET", "/claims", 200),
        ("POST", "/claims", 201),
        ("GET", "/claims/:claimId", 200),
        ("DELETE", "/claims/:claimId", 204),
        ("PATCH", "/claims/:claimId", 200),
        ("GET", "/claims/:claimId/documents", 200),
        ("POST", "/claims/:claimId/documents", 201),
        ("POST", "/claims/:claimId/status", 200),
        ("GET", "/policies/:policyId/claims", 200),
    ];

    fn parse(content: &str) -> Result<(OpenApiImportResult, SpecKind), String> {
        parse_openapi(content, None)
    }

    fn route_lines(result: &OpenApiImportResult) -> Vec<(&str, &str, u16)> {
        result
            .routes
            .iter()
            .map(|route| (route.method.as_str(), route.path.as_str(), route.response.status))
            .collect()
    }

    /// The constant as owned strings, to compare with what was saved to disk.
    fn owned(routes: &[(&str, &str, u16)]) -> Vec<(String, String, u16)> {
        routes
            .iter()
            .map(|(method, path, status)| (method.to_string(), path.to_string(), *status))
            .collect()
    }

    fn spec_kind(dialect: &'static str, version: &str) -> SpecKind {
        SpecKind {
            dialect,
            version: version.to_string(),
        }
    }

    #[test]
    fn claims_api_yaml_imports_every_operation() {
        let (result, kind) = parse(CLAIMS_YAML).unwrap();

        assert_eq!(kind, spec_kind("openapi", "3.0.3"));
        assert_eq!(route_lines(&result), CLAIMS_ROUTES);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert_eq!(result.spec_info.title, "Claims Processing API");
        assert_eq!(result.spec_info.version, "2.4.1");
    }

    #[test]
    fn path_parameters_become_mockforge_path_parameters() {
        let (result, _) = parse(CLAIMS_YAML).unwrap();

        let get_claim =
            result.routes.iter().find(|route| route.path == "/claims/:claimId").unwrap();
        assert_eq!(get_claim.method, "GET");
        assert_eq!(get_claim.response.status, 200);
    }

    #[test]
    fn request_bodies_come_from_the_document_examples() {
        let (result, _) = parse(CLAIMS_YAML).unwrap();
        let body_of = |path: &str, method: &str| {
            result
                .routes
                .iter()
                .find(|route| route.path == path && route.method == method)
                .unwrap()
                .body
                .clone()
        };

        let created: Value = serde_json::from_str(&body_of("/claims", "POST").unwrap()).unwrap();
        assert_eq!(created["policyNumber"], "POL-778812");
        assert_eq!(created["claimant"]["firstName"], "Dana");
        assert_eq!(created["amount"]["value"], 1250.5);
        assert_eq!(created["items"][0]["description"], "Rear bumper replacement");

        let status: Value =
            serde_json::from_str(&body_of("/claims/:claimId/status", "POST").unwrap()).unwrap();
        assert_eq!(status["status"], "under_review");

        // A multipart upload has no JSON body to show, and a GET sends none.
        assert_eq!(body_of("/claims/:claimId/documents", "POST"), None);
        assert_eq!(body_of("/claims", "GET"), None);
    }

    #[test]
    fn the_same_document_as_json_imports_the_same_routes() {
        let yaml: Value = serde_yaml::from_str(CLAIMS_YAML).unwrap();
        let (from_yaml, _) = parse(CLAIMS_YAML).unwrap();
        let (from_json, kind) = parse(&serde_json::to_string(&yaml).unwrap()).unwrap();

        assert_eq!(kind, spec_kind("openapi", "3.0.3"));
        assert_eq!(route_lines(&from_json), route_lines(&from_yaml));
    }

    #[test]
    fn swagger_2_document_imports_and_is_named_as_such() {
        let (result, kind) = parse(CLAIMS_SWAGGER).unwrap();

        assert_eq!(kind, spec_kind("swagger", "2.0"));
        assert_eq!(
            route_lines(&result),
            [
                ("GET", "/claims", 200),
                ("POST", "/claims", 201),
                ("GET", "/claims/:claimId", 200),
                ("DELETE", "/claims/:claimId", 204),
            ]
        );
    }

    #[test]
    fn openapi_3_1_document_imports() {
        let (result, kind) = parse(CLAIMS_31_JSON).unwrap();

        assert_eq!(kind, spec_kind("openapi", "3.1.0"));
        assert_eq!(
            route_lines(&result),
            [
                ("PUT", "/claims/:claimId/reserve", 200),
                ("GET", "/claims/:claimId/reserve/history", 200),
            ]
        );
        let body: Value = serde_json::from_str(&result.routes[0].body.clone().unwrap()).unwrap();
        assert_eq!(body["reason"], "Initial estimate");
    }

    #[test]
    fn empty_document_says_so() {
        let error = parse("   \n\t").unwrap_err();
        assert!(error.contains("The specification is empty"), "{error}");
    }

    #[test]
    fn json_syntax_error_names_line_and_column() {
        let error =
            parse(r#"{"openapi": "3.0.3", "info": {"title": "X", "version": "1"},}"#).unwrap_err();

        assert!(error.starts_with("Invalid JSON: "), "{error}");
        assert!(error.contains("line 1 column "), "{error}");
    }

    #[test]
    fn yaml_syntax_error_names_line_and_column() {
        let error =
            parse("openapi: 3.0.3\ninfo:\n  title: X\n  version: \"1\"\npaths: [\n").unwrap_err();

        assert!(error.starts_with("Invalid YAML: "), "{error}");
        assert!(error.contains("line "), "{error}");
    }

    #[test]
    fn byte_order_mark_is_ignored() {
        let (result, _) = parse(&format!("\u{feff}{CLAIMS_31_JSON}")).unwrap();

        assert_eq!(result.routes.len(), 2);
    }

    #[test]
    fn postman_collection_points_at_the_postman_tab() {
        let error = parse(
            r#"{"info": {"_postman_id": "1", "name": "T", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"}, "item": []}"#,
        )
        .unwrap_err();

        assert!(error.contains("looks like a Postman collection"), "{error}");
        assert!(error.contains("Postman tab"), "{error}");
    }

    #[test]
    fn asyncapi_document_is_named() {
        let error = parse(r#"{"asyncapi": "2.6.0", "info": {}}"#).unwrap_err();

        assert!(error.contains("AsyncAPI document"), "{error}");
    }

    #[test]
    fn document_without_a_version_field_is_not_an_openapi_document() {
        let error = parse(r#"{"info": {"title": "X", "version": "1"}, "paths": {}}"#).unwrap_err();

        assert!(error.contains("neither `openapi` nor `swagger` is set at the root"), "{error}");
    }

    #[test]
    fn root_that_is_not_an_object_is_rejected() {
        let error = parse(r#"[{"openapi": "3.0.3"}]"#).unwrap_err();

        assert!(error.contains("must be an object"), "{error}");
        assert!(error.ends_with("not an array."), "{error}");
    }

    #[test]
    fn openapi_2_is_told_apart_from_swagger_2() {
        let error =
            parse(r#"{"openapi": "2.0", "info": {"title": "X", "version": "1"}, "paths": {}}"#)
                .unwrap_err();

        assert!(error.contains("Unsupported OpenAPI version \"2.0\" at /openapi"), "{error}");
        assert!(error.contains("Swagger 2.0 document declares `swagger: \"2.0\"`"), "{error}");
    }

    #[test]
    fn openapi_3_2_is_unsupported() {
        let error =
            parse(r#"{"openapi": "3.2.0", "info": {"title": "X", "version": "1"}, "paths": {}}"#)
                .unwrap_err();

        assert!(error.contains("Unsupported OpenAPI version \"3.2.0\" at /openapi"), "{error}");
    }

    #[test]
    fn swagger_3_is_unsupported() {
        let error = parse("swagger: \"3.0.1\"\ninfo:\n  title: X\n  version: \"1\"\npaths: {}\n")
            .unwrap_err();

        assert!(error.contains("Unsupported Swagger version \"3.0.1\" at /swagger"), "{error}");
    }

    #[test]
    fn unquoted_version_field_is_pointed_at() {
        let error =
            parse("openapi: 3.0\ninfo:\n  title: X\n  version: \"1\"\npaths: {}\n").unwrap_err();

        assert!(
            error.contains(
                "The `openapi` field at /openapi must be a string such as \"3.0.3\", not a number"
            ),
            "{error}"
        );
    }

    #[test]
    fn numeric_info_version_is_pointed_at() {
        let error =
            parse("swagger: \"2.0\"\ninfo:\n  title: X\n  version: 1.0\npaths: {}\n").unwrap_err();

        assert!(
            error.contains("The `info.version` field at /info/version must be a string such as \"1.0.0\", not a number"),
            "{error}"
        );
    }

    #[test]
    fn missing_title_keeps_the_validators_pointer() {
        let error = parse(r#"{"openapi": "3.0.3", "info": {"version": "1"}, "paths": {"/a": {"get": {"responses": {}}}}}"#)
            .unwrap_err();

        assert!(error.contains("Invalid OpenAPI specification"), "{error}");
        assert!(error.contains("(at /info/title)"), "{error}");
    }

    #[test]
    fn document_without_paths_keeps_the_validators_pointer() {
        let error =
            parse(r#"{"openapi": "3.0.3", "info": {"title": "X", "version": "1"}}"#).unwrap_err();

        assert!(error.contains("(at /paths)"), "{error}");
    }

    #[test]
    fn construct_the_reader_rejects_is_explained() {
        // OpenAPI 3.1 lets a media type list its examples; the reader takes the 3.0
        // form, a map of named examples.
        let error = parse(
            r#"{"openapi": "3.1.0", "info": {"title": "X", "version": "1"}, "paths": {"/a": {"get": {"responses": {"200": {"description": "ok", "content": {"application/json": {"examples": [{"value": 1}]}}}}}}}}"#,
        )
        .unwrap_err();

        assert!(
            error.starts_with("The OpenAPI 3.1.0 document could not be read: invalid type: sequence, expected a map"),
            "{error}"
        );
    }

    #[test]
    fn preview_payload_carries_success_routes_and_spec() {
        let (result, kind) = parse(CLAIMS_YAML).unwrap();
        let payload = preview_payload(&result, &kind);

        assert_eq!(payload["success"], true);
        assert_eq!(payload["variables"], json!({}));
        assert_eq!(payload["warnings"], json!([]));
        assert_eq!(
            payload["spec"],
            json!({"title": "Claims Processing API", "version": "2.4.1", "spec_type": "OpenAPI 3.0.3"})
        );

        let routes = payload["routes"].as_array().unwrap();
        assert_eq!(routes.len(), 9);
        let create = &routes[1];
        assert_eq!(create["method"], "POST");
        assert_eq!(create["path"], "/claims");
        assert_eq!(create["status_code"], 201);
        assert_eq!(create["response"]["status"], 201);
        assert_eq!(create["response"]["headers"]["Content-Type"], "application/json");
        assert!(create["response"]["body"].is_object());
        let body: Value = serde_json::from_str(create["body"].as_str().unwrap()).unwrap();
        assert_eq!(body["policyNumber"], "POL-778812");

        assert!(routes[0]["body"].is_null());
    }

    #[test]
    fn preview_payload_names_a_swagger_document_as_written() {
        let (result, kind) = parse(CLAIMS_SWAGGER).unwrap();

        assert_eq!(preview_payload(&result, &kind)["spec"]["spec_type"], "Swagger 2.0");
    }

    #[test]
    fn selected_routes_keep_their_order_and_drop_the_rest() {
        let (mut result, _) = parse(CLAIMS_YAML).unwrap();
        retain_selected_routes(&mut result.routes, &[4, 0, 99, 0]);

        assert_eq!(
            route_lines(&result),
            [("GET", "/claims", 200), ("PATCH", "/claims/:claimId", 200)]
        );
    }

    /// Admin state as the admin router builds it, without any servers attached.
    fn bare_state() -> AdminState {
        AdminState::new(
            None, None, None, None, true, 0, None, None, None, None, None, None, None, None,
        )
    }

    /// Admin state whose workspaces are saved under `dir` instead of the server's.
    fn state_saving_to(dir: &Path) -> AdminState {
        let mut state = bare_state();
        state.workspace_persistence = Arc::new(WorkspacePersistence::new(dir));
        state
    }

    /// Every request of a workspace, root level and folders alike, as
    /// (method, path, status).
    fn request_lines(workspace: &Workspace) -> Vec<(String, String, u16)> {
        fn folder_requests(folder: &Folder, out: &mut Vec<(String, String, u16)>) {
            out.extend(folder.requests.iter().map(request_line));
            for child in &folder.folders {
                folder_requests(child, out);
            }
        }
        fn request_line(request: &MockRequest) -> (String, String, u16) {
            (
                format!("{:?}", request.method),
                request.path.clone(),
                request.response.status_code,
            )
        }

        let mut lines: Vec<_> = workspace.requests.iter().map(request_line).collect();
        for folder in &workspace.folders {
            folder_requests(folder, &mut lines);
        }
        lines
    }

    /// The workspace files saved under `dir`.
    fn saved_files(dir: &Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "yaml"))
            .collect()
    }

    /// The one workspace file saved under `dir`, read back.
    async fn saved_workspace(state: &AdminState, dir: &Path) -> Workspace {
        let saved = saved_files(dir);
        assert_eq!(saved.len(), 1, "exactly one workspace file under {}", dir.display());
        let id = saved[0].file_stem().unwrap().to_string_lossy().to_string();

        // What is on disk reloads as the same workspace.
        state.workspace_persistence.load_workspace(&id).await.unwrap()
    }

    #[tokio::test]
    async fn preview_import_uses_the_requested_format() {
        let state = bare_state();
        let response = preview_import(
            State(state),
            Json(
                json!({"content": CLAIMS_YAML, "format": "openapi", "filename": "claims-api.yaml"}),
            ),
        )
        .await
        .0;

        assert!(response.success);
        let data = response.data.unwrap();
        assert_eq!(data["success"], true, "the page enables Import on this flag");
        let routes = data["routes"].as_array().unwrap();
        let listed: Vec<(&str, &str, u16)> = routes
            .iter()
            .map(|route| {
                (
                    route["method"].as_str().unwrap(),
                    route["path"].as_str().unwrap(),
                    route["response"]["status"].as_u64().unwrap() as u16,
                )
            })
            .collect();
        assert_eq!(listed, CLAIMS_ROUTES);
        assert_eq!(data["spec"]["title"], "Claims Processing API");
    }

    #[tokio::test]
    async fn preview_import_reports_an_invalid_spec_with_its_position() {
        let state = bare_state();
        let broken = "openapi: 3.0.3\ninfo:\n  title: X\n  version: \"1\"\npaths: [\n";
        let response =
            preview_import(State(state), Json(json!({"content": broken, "format": "openapi"})))
                .await
                .0;

        assert!(!response.success);
        let error = response.error.unwrap();
        assert!(error.contains("Invalid YAML"), "{error}");
        assert!(error.contains("line "), "{error}");
    }

    #[tokio::test]
    async fn preview_import_rejects_an_unknown_requested_format() {
        let state = bare_state();
        let response =
            preview_import(State(state), Json(json!({"content": "{}", "format": "har"})))
                .await
                .0;

        assert!(!response.success);
        let error = response.error.unwrap();
        assert!(error.contains("Unsupported import format 'har'"), "{error}");
        assert!(error.contains("postman, insomnia, curl, openapi"), "{error}");
    }

    #[tokio::test]
    async fn preview_import_still_reads_postman_from_the_file_name() {
        // A caller that sends no `format` keeps the file-name detection, and the
        // payload must say it succeeded: the page enables its Import button on it.
        let collection = r#"{
            "info": {"_postman_id": "1", "name": "T", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
            "item": [{"name": "Get users", "request": {"method": "GET", "url": {"raw": "https://api.example.com/users"}}}]
        }"#;
        let state = bare_state();
        let response = preview_import(
            State(state),
            Json(json!({"content": collection, "filename": "collection.postman_collection.json"})),
        )
        .await
        .0;

        assert!(response.success, "{:?}", response.error);
        let data = response.data.unwrap();
        assert_eq!(data["success"], true);
        assert_eq!(data["routes"][0]["method"], "GET");
        assert_eq!(data["routes"][0]["path"], "/users");
    }

    #[tokio::test]
    async fn import_openapi_saves_a_workspace_and_records_history() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_saving_to(dir.path());
        let response = import_openapi(
            State(state.clone()),
            Json(json!({"content": CLAIMS_YAML, "filename": "claims-api.yaml", "base_url": "https://ignored.example.com"})),
        )
        .await
        .0;

        assert!(response.success, "{:?}", response.error);
        assert!(response.data.unwrap().contains("imported 9 routes into workspace 'claims-api'"),);

        let workspace = saved_workspace(&state, dir.path()).await;
        assert_eq!(workspace.name, "claims-api");
        let mut saved = request_lines(&workspace);
        saved.sort();
        let mut expected = owned(&CLAIMS_ROUTES);
        expected.sort();
        assert_eq!(saved, expected);

        let history = state.import_history.read().await;
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].format, "openapi");
        assert!(history[0].success);
        assert_eq!(history[0].routes_count, 9);
        assert_eq!(history[0].filename.as_deref(), Some("claims-api.yaml"));
        assert!(history[0].error_message.is_none());
    }

    #[tokio::test]
    async fn import_openapi_imports_only_the_selected_routes() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_saving_to(dir.path());
        let response = import_openapi(
            State(state.clone()),
            Json(json!({"content": CLAIMS_YAML, "filename": "claims-api.yaml", "selected_routes": [7, 1]})),
        )
        .await
        .0;

        assert!(response.success, "{:?}", response.error);
        assert!(response.data.unwrap().contains("imported 2 routes"));

        let workspace = saved_workspace(&state, dir.path()).await;
        let mut saved = request_lines(&workspace);
        saved.sort();
        assert_eq!(
            saved,
            owned(&[
                ("POST", "/claims", 201),
                ("POST", "/claims/:claimId/status", 200)
            ])
        );
        assert_eq!(state.import_history.read().await[0].routes_count, 2);
    }

    #[tokio::test]
    async fn import_openapi_names_a_pasted_spec_after_its_title() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_saving_to(dir.path());
        // The page sends an empty name for text that was pasted.
        let response = import_openapi(
            State(state.clone()),
            Json(json!({"content": CLAIMS_SWAGGER, "filename": ""})),
        )
        .await
        .0;

        assert!(response.success, "{:?}", response.error);
        assert!(response.data.unwrap().contains("workspace 'Claims Processing API (legacy)'"));

        let workspace = saved_workspace(&state, dir.path()).await;
        assert_eq!(workspace.name, "Claims Processing API (legacy)");
        let history = state.import_history.read().await;
        assert_eq!(history[0].filename.as_deref(), Some("Claims Processing API (legacy)"));
    }

    #[tokio::test]
    async fn import_openapi_records_an_invalid_spec_and_saves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_saving_to(dir.path());
        let response = import_openapi(
            State(state.clone()),
            Json(json!({"content": "{\"openapi\": \"3.0.3\", \"info\": {\"title\": \"X\", \"version\": \"1\"},}", "filename": "claims.json"})),
        )
        .await
        .0;

        assert!(!response.success);
        let error = response.error.unwrap();
        assert!(error.contains("Invalid JSON"), "{error}");
        assert!(error.contains("line 1 column"), "{error}");
        assert_eq!(saved_files(dir.path()).len(), 0, "no workspace is saved for a rejected spec");

        // As with the other formats, the history keeps the cause and the response names it.
        let history = state.import_history.read().await;
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].format, "openapi");
        assert!(!history[0].success);
        let cause = history[0].error_message.clone().unwrap();
        assert_eq!(error, format!("OpenAPI import failed: {cause}"));
    }

    #[tokio::test]
    async fn import_openapi_refuses_an_empty_selection() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_saving_to(dir.path());
        let response = import_openapi(
            State(state.clone()),
            Json(json!({"content": CLAIMS_YAML, "filename": "claims-api.yaml", "selected_routes": []})),
        )
        .await
        .0;

        assert!(!response.success);
        assert_eq!(response.error.as_deref(), Some("Select at least one route to import"));
        assert_eq!(saved_files(dir.path()).len(), 0);
        assert!(state.import_history.read().await.is_empty());
    }

    #[test]
    fn http_method_debug_names_match_the_preview() {
        // `request_lines` reads the method off the saved request with `Debug`.
        assert_eq!(format!("{:?}", HttpMethod::PATCH), "PATCH");
    }
}
