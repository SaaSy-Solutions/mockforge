//! The mock as an application that receives a provider's webhooks, and
//! checks them where its setting says so: a layer over the routes of the
//! operations that carry `x-mockforge-verify-webhook`
//! ([`mockforge_contracts::webhooks::receiver`]).
//!
//! A request to such an operation is read as the request of a receiver, and
//! where it is not the provider's event it is refused with what the extension
//! says, before any answer the operation gives
//! ([`received`](mockforge_contracts::webhook_signatures::received)). A
//! request a switch of the extension names is read for the setting it
//! carries, and then answered as ever: the application's own API turns the
//! checking on and off, as an operator's would.
//!
//! A receiver that says where the id of an event is remembers what it was
//! delivered, and where its setting is that replays are refused, a delivery
//! of an event delivered before is refused with what the extension says, as
//! a forged one is. What was delivered is remembered from before the
//! refusing is turned on, so that an event taken twice while it was off is
//! refused the moment it is on.
//!
//! The layer is inside the exchange log, which `serve --exchange-log` wraps
//! the whole router with, so a request that was refused is written down as
//! any other, with the refusal: the judge of a run sees what the mock
//! refused.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{from_fn_with_state, FromFnLayer, Next};
use axum::response::{IntoResponse, Response};
use futures::future::BoxFuture;
use matchit::Router as Paths;
use mockforge_contracts::webhook_signatures::{received, Form, Received, Refusal, Verdict};
use mockforge_contracts::webhooks::receiver::{Switch, Verify, EXTENSION};
use mockforge_openapi::OpenApiSpec;
use serde_json::{json, Value};

/// The OpenAPI extension that declares inbound webhook verification.
pub const VERIFY_WEBHOOK_EXTENSION: &str = EXTENSION;

/// The methods a path item holds an operation under.
const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];
/// The most of a body that is read, to check a signature or to read a
/// setting.
const BODY_LIMIT: usize = 16 * 1024 * 1024;

/// The guard of the layer, and what it takes of a request before the `Next`.
type Guard = fn(State<Arc<Receivers>>, Request, Next) -> BoxFuture<'static, Response>;
type Taken = (State<Arc<Receivers>>, Request);
/// What a switch of the extension sets: the checking, or the refusing of
/// replays.
type Setter = fn(&Entry, bool);

/// The receivers of a spec: an entry for each operation that carries the
/// extension, found by the path of a request.
#[derive(Debug)]
pub struct Receivers {
    /// The path of each receiver, to its entry.
    paths: Paths<usize>,
    entries: Vec<Entry>,
    /// The most of a body this layer reads.
    body_limit: usize,
}

/// One operation that receives a provider's events.
#[derive(Debug)]
struct Entry {
    /// The method the operation is declared under, in upper case.
    method: String,
    /// The path it is declared at.
    path: String,
    verify: Verify,
    /// Whether events are checked now: the application's setting.
    checking: Mutex<bool>,
    /// Whether replays are refused now: the application's setting. Always
    /// false where the receiver says not where the id of an event is.
    rejecting: Mutex<bool>,
    /// The ids of the events delivered, where the receiver says where the
    /// id of an event is.
    delivered: Mutex<BTreeSet<String>>,
}

impl Receivers {
    /// The receivers a spec names, or why one cannot be served. `None` when
    /// no operation of the spec carries the extension.
    pub fn from_spec(spec: &OpenApiSpec) -> Result<Option<Self>, String> {
        let mut paths = Paths::new();
        let mut entries: Vec<Entry> = Vec::new();
        let declared = spec
            .raw_document
            .as_ref()
            .and_then(|document| document.get("paths"))
            .and_then(Value::as_object);
        for (path, item) in declared.into_iter().flat_map(|paths| paths.iter()) {
            let Some(operations) = item.as_object() else {
                continue;
            };
            for (method, operation) in operations {
                if !METHODS.contains(&method.as_str()) {
                    continue;
                }
                let at = format!("{} {path}", method.to_ascii_uppercase());
                let verify = match Verify::read(operation.get(EXTENSION)) {
                    Ok(None) => continue,
                    Ok(Some(verify)) => verify,
                    Err(reason) => {
                        return Err(format!(
                            "the spec's `{at}` names a receiver that cannot be read: {reason}"
                        ));
                    }
                };
                if let Some(reason) = verify.problem() {
                    return Err(format!("the spec's `{at}` names a receiver that {reason}"));
                }
                paths
                    .insert(path.as_str(), entries.len())
                    .map_err(|error| {
                        format!("the spec's `{at}` names a receiver at a path the mock cannot route: {error}")
                    })?;
                let rejecting = verify.replay.as_ref().is_some_and(|replay| replay.reject);
                entries.push(Entry {
                    method: method.to_ascii_uppercase(),
                    path: path.clone(),
                    checking: Mutex::new(verify.verify),
                    rejecting: Mutex::new(rejecting),
                    delivered: Mutex::new(BTreeSet::new()),
                    verify,
                });
            }
        }
        Ok((!entries.is_empty()).then_some(Self {
            paths,
            entries,
            body_limit: BODY_LIMIT,
        }))
    }

    /// The layer, over the routes of the spec.
    pub fn layer(self) -> FromFnLayer<Guard, Arc<Receivers>, Taken> {
        from_fn_with_state(Arc::new(self), guard)
    }

    /// The layer, reading no more of a body than `body_limit` bytes.
    ///
    /// A hosted deployment has a body limit of its own, already enforced
    /// before the request reaches this layer. Using it here keeps the two
    /// answers the same rather than letting a larger body be read only for
    /// verification.
    pub fn layer_with_body_limit(
        mut self,
        body_limit: usize,
    ) -> FromFnLayer<Guard, Arc<Receivers>, Taken> {
        self.body_limit = body_limit;
        from_fn_with_state(Arc::new(self), guard)
    }

    /// The receiver a request is for, or the receivers whose switch names
    /// it, or nothing of the spec's.
    fn meeting(&self, method: &str, path: &str) -> Meets<'_> {
        // A path item may hold a receiver under one method and a plain
        // operation under another.
        if let Ok(found) = self.paths.at(path) {
            let entry = &self.entries[*found.value];
            if entry.method.eq_ignore_ascii_case(method) {
                return Meets::Receiver(entry);
            }
        }
        let switched: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|entry| {
                entry.verify.switches.iter().any(|switch| switch.names(method, path))
                    || entry
                        .verify
                        .replay
                        .iter()
                        .flat_map(|replay| &replay.switches)
                        .any(|switch| switch.names(method, path))
            })
            .collect();
        match switched.is_empty() {
            false => Meets::Switched(switched),
            true => Meets::Nothing,
        }
    }
}

/// What a request meets among the receivers of a spec.
enum Meets<'a> {
    Receiver(&'a Entry),
    Switched(Vec<&'a Entry>),
    Nothing,
}

/// What comes of a request among the receivers of a spec.
fn guard(
    State(receivers): State<Arc<Receivers>>,
    request: Request,
    next: Next,
) -> BoxFuture<'static, Response> {
    Box::pin(async move {
        let path = request.uri().path().to_string();
        match receivers.meeting(request.method().as_str(), &path) {
            Meets::Receiver(entry) => receive(receivers.body_limit, entry, request, next).await,
            Meets::Switched(entries) => {
                switched(receivers.body_limit, &entries, request, next).await
            }
            Meets::Nothing => next.run(request).await,
        }
    })
}

/// A request to a receiver: checked where the setting says so, refused where
/// it is not the provider's event, and refused where it is a replay and the
/// setting says so.
async fn receive(body_limit: usize, entry: &Entry, request: Request, next: Next) -> Response {
    if !entry.checking() && entry.verify.replay.is_none() {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let bytes = match read(body, body_limit).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .map(|(name, value)| {
            (name.as_str().to_string(), value.to_str().unwrap_or_default().to_string())
        })
        .collect();
    // Twilio signs the URL and the parameters of a form; its receiver is the
    // only one with a URL, as `Verify::problem` sees.
    let form: Vec<(String, String)> = if is_form(&parts.headers) {
        url::form_urlencoded::parse(&bytes)
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect()
    } else {
        Vec::new()
    };
    let form: Vec<(&str, &str)> =
        form.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    let form = entry.verify.url.as_deref().map(|url| Form {
        url,
        parameters: &form,
    });
    let event = Received {
        headers: &headers,
        body: &bytes,
        form,
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    // Where the checking is off the signature is not judged, and the
    // delivery is the provider's as far as the receiver is concerned.
    let verdict = if entry.checking() {
        match entry.verify.provider() {
            Some(provider) => entry.verify.key().and_then(|key| {
                received(provider, key, &event, now).map_err(|why| why.to_string())
            }),
            None => Err("no provider of the table".to_string()),
        }
    } else {
        Ok(Verdict::TheProviders)
    };
    match verdict {
        Ok(Verdict::TheProviders) => match entry.delivered(&headers, &bytes) {
            Ok(()) => next.run(Request::from_parts(parts, Body::from(bytes))).await,
            Err(()) => {
                tracing::debug!(path = %entry.path, "A replayed webhook was refused");
                entry.refuse_replay()
            }
        },
        Ok(Verdict::NotTheProviders(why)) => {
            tracing::debug!(path = %entry.path, why = ?why, "A webhook was refused");
            entry.refuse(why)
        }
        Err(why) => {
            tracing::error!(
                path = %entry.path,
                "The receiver checks with what the provider's events cannot be checked with: {why}"
            );
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(json!({ "error": "webhook signature cannot be checked" })),
            )
                .into_response()
        }
    }
}

/// A request a switch names: read for the setting it carries, and answered
/// as ever.
async fn switched(body_limit: usize, entries: &[&Entry], request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = match read(body, body_limit).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let document: Option<Value> = serde_json::from_slice(&bytes).ok();
    for entry in entries {
        let mut switches: Vec<(&Switch, Setter)> = entry
            .verify
            .switches
            .iter()
            .map(|switch| (switch, Entry::set as Setter))
            .collect();
        switches.extend(
            entry
                .verify
                .replay
                .iter()
                .flat_map(|replay| &replay.switches)
                .map(|switch| (switch, Entry::set_rejecting as Setter)),
        );
        for (switch, set) in switches {
            if !switch.names(parts.method.as_str(), parts.uri.path()) {
                continue;
            }
            if let Some(to) = document.as_ref().and_then(|body| switch.setting_in(body)) {
                set(entry, to);
            }
        }
    }
    next.run(Request::from_parts(parts, Body::from(bytes))).await
}

/// The body of a request, whole.
async fn read(body: Body, body_limit: usize) -> Result<Bytes, Response> {
    to_bytes(body, body_limit).await.map_err(|error| {
        tracing::warn!("A webhook could not be read: {error}");
        (StatusCode::PAYLOAD_TOO_LARGE, "the body is too large to be checked").into_response()
    })
}

/// Whether the request holds a form.
fn is_form(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/x-www-form-urlencoded"))
}

impl Entry {
    /// Whether events are checked now.
    fn checking(&self) -> bool {
        *self.checking.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the delivery is one of an event delivered before, where the
    /// receiver can tell: `Err` where it is and the setting is that replays
    /// are refused. What it delivered is remembered whatever the setting is.
    fn delivered(&self, headers: &[(String, String)], body: &[u8]) -> Result<(), ()> {
        let Some(replay) = &self.verify.replay else {
            return Ok(());
        };
        let Some(id) = replay.id_in(headers, body) else {
            return Ok(());
        };
        let mut delivered =
            self.delivered.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let rejecting = *self.rejecting.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if rejecting && delivered.contains(&id) {
            return Err(());
        }
        delivered.insert(id);
        Ok(())
    }

    /// The application's setting, changed.
    fn set(&self, to: bool) {
        let mut checking = self.checking.lock().unwrap();
        if *checking != to {
            *checking = to;
            tracing::info!(
                provider = %self.verify.provider,
                "Webhook events are {} checked",
                if to { "now" } else { "no longer" }
            );
        }
    }

    /// The application's setting for replays, changed.
    fn set_rejecting(&self, to: bool) {
        let mut rejecting =
            self.rejecting.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *rejecting != to {
            *rejecting = to;
            tracing::info!(
                provider = %self.verify.provider,
                "Replayed webhook events are {} refused",
                if to { "now" } else { "no longer" }
            );
        }
    }

    /// The refusal of a replay, as the extension says.
    fn refuse_replay(&self) -> Response {
        // The request was read as a delivery only of a receiver that says
        // where the id of an event is.
        let Some(replay) = &self.verify.replay else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let status = StatusCode::from_u16(replay.refuse.status).unwrap_or(StatusCode::CONFLICT);
        let body = if replay.refuse.body.is_null() {
            json!({ "error": "webhook delivery was received before", "why": "replayed" })
        } else {
            replay.refuse.body.clone()
        };
        (status, axum::Json(body)).into_response()
    }

    /// The refusal, as the extension says.
    fn refuse(&self, why: Refusal) -> Response {
        let status =
            StatusCode::from_u16(self.verify.refuse.status).unwrap_or(StatusCode::UNAUTHORIZED);
        let body = if self.verify.refuse.body.is_null() {
            json!({
                "error": "webhook signature could not be verified",
                "why": match why {
                    Refusal::Unsigned => "unsigned",
                    Refusal::Forged => "forged",
                    Refusal::Stale => "stale",
                },
            })
        } else {
            self.verify.refuse.body.clone()
        };
        (status, axum::Json(body)).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request as HttpRequest;
    use axum::routing::post;
    use axum::Router;
    use mockforge_contracts::webhook_signatures::{
        headers, headers_with_key_pair, key_pair, Delivery, Provider,
    };
    use tower::ServiceExt;

    const SEED: &str = "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb";
    const PUBLIC: &str = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
    const SECRET: &str = "whsec_5f8e2c91d7a4";
    const EVENT: &str = r#"{"type":"ping"}"#;

    fn spec() -> OpenApiSpec {
        let switches = json!([
            { "method": "POST", "path": "/webhooks/settings", "at": "/verify_signatures" },
            { "method": "POST", "path": "/webhooks/settings/reset", "to": false }
        ]);
        OpenApiSpec::from_json(json!({
            "openapi": "3.0.3", "info": { "title": "Receivers", "version": "1" },
            "paths": {
                "/webhooks/stripe": { "post": {
                    "responses": { "200": { "description": "ok" } },
                    "x-mockforge-verify-webhook": {
                        "provider": "stripe", "secret": SECRET, "switches": switches
                    }
                } },
                "/webhooks/discord": { "post": {
                    "responses": { "200": { "description": "ok" } },
                    "x-mockforge-verify-webhook": {
                        "provider": "discord", "public_key": PUBLIC, "switches": switches
                    }
                } },
                "/webhooks/twilio": { "post": {
                    "responses": { "200": { "description": "ok" } },
                    "x-mockforge-verify-webhook": {
                        "provider": "twilio", "secret": "an auth token",
                        "url": "https://app.example/webhooks/twilio",
                        "refuse": { "status": 403, "body": { "error": "not Twilio's" } },
                        "switches": switches
                    }
                } },
                "/webhooks/{other}": { "post": { "responses": { "200": { "description": "ok" } } } },
                "/webhooks/settings": { "post": { "responses": { "200": { "description": "ok" } } } },
                "/webhooks/settings/reset": { "post": { "responses": { "200": { "description": "ok" } } } }
            }
        }))
        .unwrap()
    }

    fn app() -> Router {
        let taken = || async { axum::Json(json!("taken")) };
        Router::new()
            // The receivers receive events with a POST; a GET is a plain
            // operation of the same path item.
            .route("/webhooks/stripe", post(taken).get(taken))
            .route("/webhooks/discord", post(taken))
            .route("/webhooks/twilio", post(taken))
            .route("/webhooks/{other}", post(taken))
            .route("/webhooks/settings", post(taken))
            .route("/webhooks/settings/reset", post(taken))
            .layer(Receivers::from_spec(&spec()).unwrap().unwrap().layer())
    }

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1_764_250_000, |since| since.as_secs())
    }

    /// The headers a provider sends for `body`, signed at `at`.
    fn signed(provider: Provider, secret: &str, body: &str, at: u64) -> Vec<(String, String)> {
        let delivery = Delivery::now(body.as_bytes()).at(at);
        headers(provider, secret, &delivery)
            .unwrap()
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect()
    }

    async fn send(
        app: &Router,
        method: &str,
        path: &str,
        sent: &[(String, String)],
        body: &str,
    ) -> (StatusCode, Value) {
        let mut request = HttpRequest::builder().method(method).uri(path);
        for (name, value) in sent {
            request = request.header(name, value);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body)
    }

    async fn setting(app: &Router, path: &str, body: &str) {
        let (status, _) = send(app, "POST", path, &[], body).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn while_the_setting_is_off_nothing_is_checked() {
        let app = app();
        assert_eq!(
            send(&app, "POST", "/webhooks/stripe", &[], EVENT).await,
            (StatusCode::OK, json!("taken"))
        );
    }

    #[tokio::test]
    async fn a_switch_turns_the_checking_on_and_off() {
        let app = app();
        setting(&app, "/webhooks/settings", r#"{"verify_signatures": true}"#).await;
        let unsigned = send(&app, "POST", "/webhooks/stripe", &[], EVENT).await;
        assert_eq!(
            unsigned,
            (
                StatusCode::UNAUTHORIZED,
                json!({ "error": "webhook signature could not be verified", "why": "unsigned" })
            )
        );
        let forged = send(
            &app,
            "POST",
            "/webhooks/stripe",
            &signed(Provider::Stripe, "whsec_another", EVENT, now()),
            EVENT,
        )
        .await;
        assert_eq!(forged.1["why"], "forged");

        // Off again, and the event is taken.
        setting(&app, "/webhooks/settings", r#"{"verify_signatures": false}"#).await;
        assert_eq!(send(&app, "POST", "/webhooks/stripe", &[], EVENT).await.0, StatusCode::OK);
        // As a form, or a command line, sends it.
        setting(&app, "/webhooks/settings", r#"{"verify_signatures": "true"}"#).await;
        assert_eq!(
            send(&app, "POST", "/webhooks/stripe", &[], EVENT).await.0,
            StatusCode::UNAUTHORIZED
        );
        // A reset sets what it says, whatever its body.
        setting(&app, "/webhooks/settings/reset", "{}").await;
        assert_eq!(send(&app, "POST", "/webhooks/stripe", &[], EVENT).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn the_providers_event_is_taken_once_the_checking_is_on() {
        let app = app();
        setting(&app, "/webhooks/settings", r#"{"verify_signatures": true}"#).await;
        let theirs = signed(Provider::Stripe, SECRET, EVENT, now());
        assert_eq!(
            send(&app, "POST", "/webhooks/stripe", &theirs, EVENT).await,
            (StatusCode::OK, json!("taken"))
        );
        // The body changed on the way.
        let changed =
            send(&app, "POST", "/webhooks/stripe", &theirs, r#"{"type":"ping","x":1}"#).await;
        assert_eq!(changed.1["why"], "forged");
        // Signed ten minutes ago.
        let old = signed(Provider::Stripe, SECRET, EVENT, now() - 600);
        assert_eq!(send(&app, "POST", "/webhooks/stripe", &old, EVENT).await.1["why"], "stale");
    }

    #[tokio::test]
    async fn discord_is_checked_with_the_public_key_and_twilio_against_its_url() {
        let app = app();
        setting(&app, "/webhooks/settings", r#"{"verify_signatures": true}"#).await;
        let key = key_pair(Provider::Discord, SEED).unwrap();
        let delivery = Delivery::now(EVENT.as_bytes()).at(now());
        let theirs: Vec<(String, String)> =
            headers_with_key_pair(Provider::Discord, &key, &delivery)
                .unwrap()
                .into_iter()
                .map(|(name, value)| (name.to_string(), value))
                .collect();
        assert_eq!(send(&app, "POST", "/webhooks/discord", &theirs, EVENT).await.0, StatusCode::OK);
        assert_eq!(send(&app, "POST", "/webhooks/discord", &[], EVENT).await.1["why"], "unsigned");

        // Twilio signs the URL and the form, and the receiver says what it
        // refuses with.
        let form = "To=%2B15551234567&From=%2B15557654321&Body=Hi";
        let parameters: [(&str, &str); 3] = [
            ("To", "+15551234567"),
            ("From", "+15557654321"),
            ("Body", "Hi"),
        ];
        let delivery = Delivery::now(form.as_bytes())
            .at(now())
            .with_form("https://app.example/webhooks/twilio", &parameters);
        let theirs: Vec<(String, String)> = headers(Provider::Twilio, "an auth token", &delivery)
            .unwrap()
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect();
        let sent: Vec<(String, String)> =
            [("content-type".to_string(), "application/x-www-form-urlencoded".to_string())]
                .into_iter()
                .chain(theirs)
                .collect();
        assert_eq!(send(&app, "POST", "/webhooks/twilio", &sent, form).await.0, StatusCode::OK);
        let forged = send(&app, "POST", "/webhooks/twilio", &[], form).await;
        assert_eq!(forged, (StatusCode::FORBIDDEN, json!({ "error": "not Twilio's" })));
    }

    #[tokio::test]
    async fn a_route_that_is_no_receiver_is_not_read() {
        let app = app();
        setting(&app, "/webhooks/settings", r#"{"verify_signatures": true}"#).await;
        assert_eq!(send(&app, "POST", "/webhooks/github", &[], EVENT).await.0, StatusCode::OK);
        // A path item may hold a receiver under one method only.
        assert_eq!(
            send(&app, "GET", "/webhooks/stripe", &[], "").await,
            (StatusCode::OK, json!("taken"))
        );
    }

    /// Receivers that say where the id of an event is, and a switch of their
    /// refusing.
    fn replays() -> Router {
        let receivers = || {
            json!([
                { "method": "POST", "path": "/webhooks/replays", "at": "/reject_replays" },
                { "method": "POST", "path": "/webhooks/replays/reset", "to": false }
            ])
        };
        let document = json!({
            "openapi": "3.0.3", "info": { "title": "Replays", "version": "1" },
            "paths": {
                "/webhooks/github": { "post": {
                    "responses": { "200": { "description": "ok" } },
                    "x-mockforge-verify-webhook": {
                        "provider": "github", "secret": "acme-github-9f2c61",
                        "switches": [{ "method": "POST", "path": "/webhooks/replays", "at": "/verify_signatures" }],
                        "replay": { "id_at": "X-GitHub-Delivery", "switches": receivers() }
                    }
                } },
                "/webhooks/stripe": { "post": {
                    "responses": { "200": { "description": "ok" } },
                    "x-mockforge-verify-webhook": {
                        "provider": "stripe", "secret": SECRET,
                        "replay": { "id_at": "/id", "reject": true, "switches": receivers(),
                                    "refuse": { "status": 429, "body": { "error": "seen already" } } }
                    }
                } },
                "/webhooks/slack": { "post": {
                    "responses": { "200": { "description": "ok" } },
                    "x-mockforge-verify-webhook": { "provider": "slack", "secret": "an-slack-secret" }
                } },
                "/webhooks/replays": { "post": { "responses": { "200": { "description": "ok" } } } },
                "/webhooks/replays/reset": { "post": { "responses": { "200": { "description": "ok" } } } }
            }
        });
        let taken = || async { axum::Json(json!("taken")) };
        Router::new()
            .route("/webhooks/github", post(taken))
            .route("/webhooks/stripe", post(taken))
            .route("/webhooks/slack", post(taken))
            .route("/webhooks/replays", post(taken))
            .route("/webhooks/replays/reset", post(taken))
            .layer(
                Receivers::from_spec(&OpenApiSpec::from_json(document).unwrap())
                    .unwrap()
                    .unwrap()
                    .layer(),
            )
    }

    /// A request with the headers of a delivery of GitHub's, as the pack's
    /// tests send it: no signature, and the id of the delivery.
    fn delivered(id: &str) -> Vec<(String, String)> {
        [("X-GitHub-Delivery".to_string(), id.to_string())].into_iter().collect()
    }

    #[tokio::test]
    async fn while_replays_are_not_refused_an_event_is_taken_as_often_as_it_comes() {
        let app = replays();
        for _ in 0..2 {
            let taken = send(&app, "POST", "/webhooks/github", &delivered("d-7f3a91"), EVENT).await;
            assert_eq!(taken, (StatusCode::OK, json!("taken")));
        }
        // The refusing is turned on, and what was delivered before is
        // remembered: the same delivery is refused from now on.
        setting(&app, "/webhooks/replays", r#"{"reject_replays": true}"#).await;
        let replayed = send(&app, "POST", "/webhooks/github", &delivered("d-7f3a91"), EVENT).await;
        assert_eq!(
            replayed,
            (
                StatusCode::CONFLICT,
                json!({ "error": "webhook delivery was received before", "why": "replayed" })
            )
        );
        // Another delivery, and one that carries no id, are taken. The name
        // of the header is read in any case.
        let next = [("x-github-delivery".to_string(), "d-90c1e4".to_string())];
        assert_eq!(send(&app, "POST", "/webhooks/github", &next, EVENT).await.0, StatusCode::OK);
        assert_eq!(send(&app, "POST", "/webhooks/github", &[], EVENT).await.0, StatusCode::OK);
        // A reset turns the refusing off.
        setting(&app, "/webhooks/replays/reset", "{}").await;
        assert_eq!(
            send(&app, "POST", "/webhooks/github", &delivered("d-7f3a91"), EVENT).await.0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn a_replay_is_refused_by_the_id_in_the_body_as_the_extension_says() {
        let app = replays();
        let event = r#"{"id":"evt_103","type":"ping"}"#;
        assert_eq!(send(&app, "POST", "/webhooks/stripe", &[], event).await.0, StatusCode::OK);
        assert_eq!(
            send(&app, "POST", "/webhooks/stripe", &[], event).await,
            (StatusCode::TOO_MANY_REQUESTS, json!({ "error": "seen already" }))
        );
        // Another event.
        let next = r#"{"id":"evt_104","type":"ping"}"#;
        assert_eq!(send(&app, "POST", "/webhooks/stripe", &[], next).await.0, StatusCode::OK);
        // A receiver that says not where the id is cannot tell.
        for _ in 0..2 {
            assert_eq!(send(&app, "POST", "/webhooks/slack", &[], EVENT).await.0, StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn with_the_checking_on_a_forged_replay_is_refused_as_forged() {
        let app = replays();
        setting(&app, "/webhooks/replays", r#"{"reject_replays": true}"#).await;
        let first = send(&app, "POST", "/webhooks/github", &delivered("d-1"), EVENT).await;
        assert_eq!(first.0, StatusCode::OK);
        setting(&app, "/webhooks/replays", r#"{"verify_signatures": true}"#).await;
        // Unsigned: refused as unsigned.
        let unsigned = send(&app, "POST", "/webhooks/github", &delivered("d-1"), EVENT).await;
        assert_eq!(unsigned.1["why"], "unsigned");
        // The provider's own, delivered before: a replay.
        let mut theirs = signed(Provider::Github, "acme-github-9f2c61", EVENT, now());
        theirs.extend(delivered("d-1"));
        let replayed = send(&app, "POST", "/webhooks/github", &theirs, EVENT).await;
        assert_eq!(replayed.1["why"], "replayed");
        // The provider's own, new: taken.
        let mut next = signed(Provider::Github, "acme-github-9f2c61", EVENT, now());
        next.extend(delivered("d-2"));
        let taken = send(&app, "POST", "/webhooks/github", &next, EVENT).await;
        assert_eq!(taken, (StatusCode::OK, json!("taken")));
    }

    #[tokio::test]
    async fn a_receiver_that_cannot_be_served_is_said() {
        let mut document = json!({
            "openapi": "3.0.3", "info": { "title": "Receivers", "version": "1" },
            "paths": { "/w": { "post": {
                "responses": {},
                "x-mockforge-verify-webhook": { "provider": "nobody", "secret": "s" }
            } } }
        });
        let said =
            Receivers::from_spec(&OpenApiSpec::from_json(document.clone()).unwrap()).unwrap_err();
        assert!(said.contains("`POST /w` names a receiver that"), "{said}");
        document["paths"]["/w"]["post"]["x-mockforge-verify-webhook"] =
            json!({ "provider": "stripe" });
        let said = Receivers::from_spec(&OpenApiSpec::from_json(document).unwrap()).unwrap_err();
        assert!(said.contains("exactly one of `secret` and `public_key`"), "{said}");
    }

    #[tokio::test]
    async fn a_spec_with_no_receiver_has_no_layer() {
        let document = json!({
            "openapi": "3.0.3", "info": { "title": "Plain", "version": "1" },
            "paths": { "/w": { "post": { "responses": {} } } }
        });
        assert!(Receivers::from_spec(&OpenApiSpec::from_json(document).unwrap())
            .unwrap()
            .is_none());
    }
}
