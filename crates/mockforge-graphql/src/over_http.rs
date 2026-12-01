//! The GraphQL over HTTP specification's rules for what an answer puts on the wire.
//!
//! The GraphQL specification says what an answer holds, and nothing about the HTTP
//! request that carries it. The GraphQL over HTTP specification does: a status code
//! that says what the body holds, a media type that tells a client the body is a
//! GraphQL answer, and an `Accept` header through which a client from before the
//! specification asks for plain JSON.
//!
//! The rules live here, apart from the endpoint that applies them, so that each can
//! be read and checked on its own.
//!
//! <https://http-spec.graphql.org/draft/>

use async_graphql::{ParseRequestError, Response};
use axum::http::{header::CACHE_CONTROL, header::CONTENT_TYPE, HeaderValue, StatusCode};
use serde_json::Value;

/// `294 Partial Success`: the specification's code for an answer that holds data and errors.
///
/// HTTP has no code for a request that partly worked. The specification defines this
/// one and recommends it; a client that does not know it takes it as `200`, as HTTP
/// asks of a code it does not know.
const PARTIAL_SUCCESS: u16 = 294;

/// `application/graphql-response+json`: the body is a GraphQL answer, whatever the status code.
const SPECIFICATION_MEDIA_TYPE: &str = "application/graphql-response+json; charset=utf-8";

/// `application/json`: the same body, for a client from before the specification.
const JSON_MEDIA_TYPE: &str = "application/json; charset=utf-8";

/// The status code the specification gives an answer.
///
/// An answer with data and no errors is `200 OK`. One with data and errors is `294
/// Partial Success`, and so is one whose data a field error nulled. One with errors
/// and nothing else is a request error: nothing was executed. That is `400 Bad
/// Request` when the document does not parse, and `422` for every other request
/// error, as the specification's examples give them: a document that does not
/// validate, an operation that cannot be chosen, variables that cannot be coerced.
pub fn status_of(answer: &Response, document_parses: bool) -> StatusCode {
    if answer.errors.is_empty() {
        return StatusCode::OK;
    }
    // An error from execution names the field it came from. A request error names
    // no field, and nothing else came back with it.
    let executed = !matches!(answer.data, async_graphql::Value::Null)
        || answer.errors.iter().any(|error| !error.path.is_empty());
    if executed {
        return StatusCode::from_u16(PARTIAL_SUCCESS).unwrap_or(StatusCode::OK);
    }
    if document_parses {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::BAD_REQUEST
    }
}

/// What a client's `Accept` header says it can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    /// It reads `application/graphql-response+json`.
    Spec,
    /// It reads `application/json` only: a client from before the specification.
    JsonOnly,
    /// It reads neither, not even by a wildcard.
    Nothing,
}

impl Client {
    /// The `Content-Type` an answer to this client goes out with.
    pub fn content_type(self, status: StatusCode) -> &'static str {
        match self {
            // A client from before the specification gets plain JSON when the answer
            // succeeded, and the specification's media type when it did not: that
            // one tells it the body is a GraphQL answer and not an error from
            // somewhere else on the way.
            Self::JsonOnly if status.is_success() => JSON_MEDIA_TYPE,
            _ => SPECIFICATION_MEDIA_TYPE,
        }
    }
}

/// Read a client's `Accept` header.
///
/// The media type with the highest weight wins, as HTTP weighs them: by its `q`
/// parameter, then by how closely it is named, a type before a kind before anything
/// at all. Parameters other than `q` are not looked at. With no header the server
/// chooses, and chooses its own media type.
pub fn client_from(accept: Option<&str>) -> Client {
    let Some(accept) = accept else {
        return Client::Spec;
    };
    let mut best: Option<(f32, u8, Client)> = None;
    for range in accept.split(',') {
        let mut parts = range.split(';');
        let name = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
        let quality = quality(parts);
        if quality == 0.0 {
            continue;
        }
        for (client, media_type) in [
            (Client::Spec, "application/graphql-response+json"),
            (Client::JsonOnly, "application/json"),
        ] {
            let Some(how_close) = closeness(&name, media_type) else {
                continue;
            };
            let better = best
                .is_none_or(|(q, before, _)| quality > q || (quality == q && how_close > before));
            if better {
                best = Some((quality, how_close, client));
            }
        }
    }
    best.map(|(_, _, client)| client).unwrap_or(Client::Nothing)
}

/// The weight of a media range: its `q` parameter, or 1 when it has none.
fn quality<'a>(parameters: impl Iterator<Item = &'a str>) -> f32 {
    for parameter in parameters {
        let Some((name, value)) = parameter.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("q") {
            if let Ok(quality) = value.trim().parse::<f32>() {
                return quality;
            }
        }
    }
    1.0
}

/// How closely a media range names a media type: 2 for the type itself, 1 for its
/// kind or its syntax suffix, 0 for anything at all, and `None` when it names
/// something else.
fn closeness(range: &str, media_type: &str) -> Option<u8> {
    let (kind, subtype) = media_type.split_once('/')?;
    let (range_kind, range_subtype) = range.split_once('/')?;
    match (range_kind, range_subtype) {
        ("*", "*") => Some(0),
        _ if range_kind != kind => None,
        (_, "*") => Some(1),
        _ if range_subtype.starts_with("*+") && subtype.ends_with(&range_subtype[1..]) => Some(1),
        _ if range_subtype == subtype => Some(2),
        _ => None,
    }
}

/// The status for a request the endpoint could not read.
///
/// A body that is too large is `413`. A body that is not JSON at all is `400`.
/// JSON that is not a request is `422`: the specification's example is a
/// `variables` entry of the wrong shape, and a batch of requests is not a request
/// either.
pub fn status_of_unreadable(error: &ParseRequestError) -> StatusCode {
    match error {
        ParseRequestError::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        ParseRequestError::InvalidRequest(cause) => {
            match cause.downcast_ref::<serde_json::Error>() {
                Some(json)
                    if matches!(
                        json.classify(),
                        serde_json::error::Category::Syntax | serde_json::error::Category::Eof
                    ) =>
                {
                    StatusCode::BAD_REQUEST
                }
                _ => StatusCode::UNPROCESSABLE_ENTITY,
            }
        }
        ParseRequestError::Io(_) => StatusCode::BAD_REQUEST,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    }
}

/// Whether a request's `Content-Type` names a way the endpoint reads a request:
/// JSON, the specification's own media type, or multipart for an upload. A request
/// without the header is not read either.
pub fn reads(content_type: Option<&str>) -> bool {
    let Some(content_type) = content_type else {
        return false;
    };
    let name = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    matches!(
        name.as_str(),
        "application/json" | "application/graphql-response+json" | "multipart/form-data"
    )
}

/// The body of an answer as it goes out.
///
/// A request error carries no `data` entry: nothing was executed, and the GraphQL
/// specification says the entry should not be there.
fn body_of(answer: &Response, status: StatusCode) -> Value {
    let mut value = serde_json::to_value(answer).unwrap_or(Value::Null);
    if status.is_client_error() {
        if let Some(entries) = value.as_object_mut() {
            entries.remove("data");
        }
    }
    value
}

/// Write an answer the way the specification has it written.
///
/// The cache control and the headers the schema asked for are kept.
pub fn put_on_the_wire(
    answer: Response,
    status: StatusCode,
    content_type: &'static str,
) -> axum::response::Response {
    let body = serde_json::to_vec(&body_of(&answer, status)).unwrap_or_default();
    let mut response = axum::response::Response::new(axum::body::Body::from(body));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    if answer.is_ok() {
        if let Some(cache_control) = answer.cache_control.value() {
            if let Ok(value) = HeaderValue::from_str(&cache_control) {
                response.headers_mut().insert(CACHE_CONTROL, value);
            }
        }
    }
    response.headers_mut().extend(answer.http_headers.clone());
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_graphql::{PathSegment, Pos, ServerError};

    fn request_error() -> Response {
        let mut error = ServerError::new("Unknown field \"nope\" on type \"Query\".", None);
        error.locations.push(Pos { line: 1, column: 3 });
        Response::from_errors(vec![error])
    }

    fn field_error() -> ServerError {
        let mut error = ServerError::new("boom", None);
        error.path.push(PathSegment::Field("user".into()));
        error
    }

    /// An answer holding `data`, as the executor hands it over.
    fn answer_with(data: Value) -> Response {
        Response::new(async_graphql::Value::from_json(data).unwrap())
    }

    #[test]
    fn data_without_errors_is_ok() {
        let answer = answer_with(serde_json::json!({ "__typename": "Query" }));
        assert_eq!(status_of(&answer, true), StatusCode::OK);
    }

    #[test]
    fn data_with_errors_is_partial_success() {
        let mut answer = answer_with(serde_json::json!({ "user": null }));
        answer.errors.push(field_error());
        assert_eq!(status_of(&answer, true).as_u16(), 294);
    }

    #[test]
    fn a_field_error_that_nulled_everything_is_still_partial_success() {
        let answer = Response::from_errors(vec![field_error()]);
        assert_eq!(status_of(&answer, true).as_u16(), 294);
    }

    #[test]
    fn errors_on_their_own_are_a_request_error() {
        let answer = request_error();
        assert_eq!(status_of(&answer, true), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(status_of(&answer, false), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn the_accept_header_says_what_a_client_reads() {
        for (accept, client) in [
            (None, Client::Spec),
            (Some("application/graphql-response+json"), Client::Spec),
            (Some("application/graphql-response+json, application/json;q=0.9"), Client::Spec),
            (Some("application/json"), Client::JsonOnly),
            (Some("application/json, text/plain, */*"), Client::JsonOnly),
            (Some("APPLICATION/JSON; charset=utf-8"), Client::JsonOnly),
            (Some("application/*"), Client::Spec),
            (Some("*/*"), Client::Spec),
            (Some("application/*+json;q=0.5, application/json"), Client::JsonOnly),
            (Some("application/json;q=0, */*;q=0.1"), Client::Spec),
            (Some("text/html"), Client::Nothing),
            (Some(""), Client::Nothing),
        ] {
            assert_eq!(client_from(accept), client, "Accept: {accept:?}");
        }
    }

    #[test]
    fn a_client_from_before_the_specification_gets_json_when_the_answer_succeeded() {
        let partial = StatusCode::from_u16(294).unwrap();
        assert_eq!(Client::JsonOnly.content_type(StatusCode::OK), JSON_MEDIA_TYPE);
        assert_eq!(Client::JsonOnly.content_type(partial), JSON_MEDIA_TYPE);
        assert_eq!(
            Client::JsonOnly.content_type(StatusCode::UNPROCESSABLE_ENTITY),
            SPECIFICATION_MEDIA_TYPE
        );
        assert_eq!(
            Client::Spec.content_type(StatusCode::UNPROCESSABLE_ENTITY),
            SPECIFICATION_MEDIA_TYPE
        );
    }

    #[test]
    fn an_unreadable_request_is_refused_with_its_cause() {
        assert_eq!(
            status_of_unreadable(&ParseRequestError::PayloadTooLarge),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let not_json = ParseRequestError::InvalidRequest(Box::new(
            serde_json::from_str::<Value>("{").unwrap_err(),
        ));
        assert_eq!(status_of_unreadable(&not_json), StatusCode::BAD_REQUEST);
        let not_a_request = ParseRequestError::InvalidRequest(Box::new(
            serde_json::from_str::<Vec<u8>>(r#"{"query":"{ __typename }"}"#).unwrap_err(),
        ));
        assert_eq!(status_of_unreadable(&not_a_request), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            status_of_unreadable(&ParseRequestError::UnsupportedBatch),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    #[test]
    fn only_json_and_uploads_are_read() {
        assert!(reads(Some("application/json")));
        assert!(reads(Some("application/json; charset=utf-8")));
        assert!(reads(Some("Application/GraphQL-Response+JSON")));
        assert!(reads(Some("multipart/form-data; boundary=x")));
        assert!(!reads(Some("text/plain")));
        assert!(!reads(Some("application/x-www-form-urlencoded")));
        assert!(!reads(None));
    }

    #[test]
    fn a_request_error_goes_out_without_a_data_entry() {
        let body = body_of(&request_error(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["errors"][0]["message"], "Unknown field \"nope\" on type \"Query\".");
        assert_eq!(body["errors"][0]["locations"][0]["line"], 1);
        assert!(body.get("data").is_none());
    }

    #[test]
    fn an_answer_that_was_executed_keeps_its_data_entry() {
        let mut answer = answer_with(serde_json::json!({ "user": null }));
        answer.errors.push(field_error());
        let body = body_of(&answer, StatusCode::from_u16(294).unwrap());
        assert_eq!(body["data"]["user"], Value::Null);
        assert_eq!(body["errors"][0]["path"][0], "user");
    }

    #[test]
    fn an_answer_keeps_its_cache_control_and_its_headers() {
        let mut answer = answer_with(serde_json::json!({ "ok": true }));
        answer.cache_control.max_age = 60;
        answer.http_headers.insert("x-graphql", HeaderValue::from_static("yes"));
        let response = put_on_the_wire(answer, StatusCode::OK, SPECIFICATION_MEDIA_TYPE);
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers[CONTENT_TYPE].to_str().unwrap(), SPECIFICATION_MEDIA_TYPE);
        assert_eq!(headers[CACHE_CONTROL].to_str().unwrap(), "max-age=60");
        assert_eq!(headers["x-graphql"].to_str().unwrap(), "yes");
    }
}
