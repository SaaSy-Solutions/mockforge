//! The mock as a webhook provider: it sends the events of a file of webhooks
//! to the application under test, signed as the provider signs them, sends
//! again what the application does not take, and writes every sending down.
//!
//! `serve --webhooks FILE` starts it ([`Provider::start`]). An event is fired
//! by the mock's start, or by a request of the mock's API that the file names
//! ([`Provider::seen`], which [`watch`] tells of every request the mock
//! answers), or by the inbox ([`router`]). Each sending is one line of the
//! delivery log (`--webhook-log FILE`) and one row of the inbox.
//!
//! The provider sends to the address in the file and nowhere else: it follows
//! no redirect, and nothing that reaches the mock can change the address.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::mcp_mock::{InboxAsk, McpTool, McpToolResult};
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use mockforge_contracts::range::exchange::held;
use mockforge_contracts::webhooks::{signed, Answer, Delivery, Event, Webhooks};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use tokio::time::sleep;

/// How long one sending may take, the application's answer included.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// A file the provider appends one line to per sending.
#[derive(Debug)]
pub struct DeliveryLog {
    file: Mutex<tokio::fs::File>,
}

impl DeliveryLog {
    /// Start the log at `path`. A file that is there is replaced.
    pub async fn create(path: &Path) -> std::io::Result<Self> {
        let file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .await?;
        Ok(Self {
            file: Mutex::new(file),
        })
    }

    /// Write a sending down as the next line.
    async fn record(&self, delivery: &Delivery) -> std::io::Result<()> {
        let mut line = serde_json::to_string(delivery).map_err(std::io::Error::other)?;
        line.push('\n');
        let mut file = self.file.lock().await;
        file.write_all(line.as_bytes()).await?;
        // A write on tokio's file is handed to a thread and reported done
        // before that thread has run. The flush waits for it.
        file.flush().await
    }
}

/// The mock as the provider of a file of webhooks.
pub struct Provider {
    webhooks: Arc<Webhooks>,
    log: Option<DeliveryLog>,
    /// Every sending, in the order they ended.
    inbox: Mutex<Vec<Delivery>>,
    /// The last number handed to a sending.
    sequence: AtomicU64,
    /// How many times a request has fired each event.
    fired: StdMutex<BTreeMap<String, u32>>,
    client: reqwest::Client,
}

impl std::fmt::Debug for Provider {
    /// The file's id, the provider and the address, and never the secret.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider")
            .field("webhooks", &self.webhooks.id)
            .field("provider", &self.webhooks.provider)
            .field("to", &self.webhooks.to)
            .field("sent", &self.sequence.load(Ordering::Relaxed))
            .finish()
    }
}

impl Provider {
    /// Start playing the provider of `webhooks`, writing every sending to
    /// `log` where one is given. The events a request does not fire are
    /// scheduled from now, each after the wait the file names. The file is
    /// one the mock can send from ([`Webhooks::problem`] said nothing).
    pub async fn start(webhooks: Arc<Webhooks>, log: Option<&Path>) -> Result<Arc<Self>, String> {
        let client = reqwest::Client::builder()
            .timeout(SEND_TIMEOUT)
            // The address in the file is the one place the provider sends to.
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|error| format!("the provider has no way to send: {error}"))?;
        let log = match log {
            Some(path) => Some(
                DeliveryLog::create(path)
                    .await
                    .map_err(|error| format!("--webhook-log {}: {error}", path.display()))?,
            ),
            None => None,
        };
        let provider = Arc::new(Self {
            webhooks,
            log,
            inbox: Mutex::new(Vec::new()),
            sequence: AtomicU64::new(0),
            fired: StdMutex::new(BTreeMap::new()),
            client,
        });
        for event in provider.webhooks.events.iter().filter(|event| event.on.when.is_none()) {
            let provider = provider.clone();
            let id = event.id.clone();
            tokio::spawn(async move { provider.fire_after(&id, "start").await });
        }
        Ok(provider)
    }

    /// The file the provider plays.
    pub fn webhooks(&self) -> &Webhooks {
        &self.webhooks
    }

    /// Every sending, in the order they ended.
    pub async fn deliveries(&self) -> Vec<Delivery> {
        self.inbox.lock().await.clone()
    }

    /// The sending with the number, if the inbox holds it.
    async fn sending(&self, seq: u64) -> Option<Delivery> {
        self.inbox.lock().await.iter().find(|delivery| delivery.seq == seq).cloned()
    }

    /// Send the sending with the number again, as it was recorded, or say
    /// why it cannot be.
    pub async fn replay(self: &Arc<Self>, seq: Option<u64>) -> Result<u64, String> {
        let seq = seq.ok_or_else(|| "give the sending's number as `seq`".to_string())?;
        let delivery = self
            .sending(seq)
            .await
            .ok_or_else(|| format!("no sending has the number {seq}"))?;
        if delivery.body_truncated {
            return Err(format!(
                "the body of sending {seq} was cut in the log; it cannot be sent again whole"
            ));
        }
        let event = self
            .webhooks
            .event(&delivery.event)
            .cloned()
            .ok_or_else(|| format!("the file has no event `{}`", delivery.event))?;
        self.send(event, "replay", Some(delivery));
        Ok(seq)
    }

    /// The events of the file, with how each is fired.
    pub fn events(&self) -> Vec<Value> {
        self.webhooks
            .events
            .iter()
            .map(|event| {
                let mut shown = json!({ "id": event.id, "on": event.on });
                if !event.title.is_empty() {
                    shown["title"] = json!(event.title);
                }
                shown
            })
            .collect()
    }

    /// Wait as the file says, then send `id`.
    async fn fire_after(self: Arc<Self>, id: &str, fired_by: &'static str) {
        let Some(event) = self.webhooks.event(id) else {
            return;
        };
        if let Some(wait) = mockforge_contracts::webhooks::duration(&event.on.after) {
            sleep(wait).await;
        }
        self.send(event.clone(), fired_by, None);
    }

    /// Send `event` now. A `recorded` sending is sent again as it was
    /// recorded, once; otherwise the event is signed now and sent until the
    /// application takes it.
    pub fn send(
        self: &Arc<Self>,
        event: Event,
        fired_by: &'static str,
        recorded: Option<Delivery>,
    ) {
        let provider = self.clone();
        tokio::spawn(async move { provider.deliver(event, fired_by, recorded).await });
    }

    /// Tell the provider of a request the mock answered with `status`. A
    /// request the file names fires its event, the most `on.at_most` times.
    pub fn seen(self: &Arc<Self>, method: &str, path: &str, status: u16) {
        let mut fired = self.fired.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        for event in &self.webhooks.events {
            let Some(when) = &event.on.when else { continue };
            if !when.matches(method, path, status) {
                continue;
            }
            let times = fired.entry(event.id.clone()).or_insert(0);
            if *times >= event.on.at_most {
                continue;
            }
            *times += 1;
            let provider = self.clone();
            let id = event.id.clone();
            tokio::spawn(async move { provider.fire_after(&id, "request").await });
        }
    }

    /// Send `event` until the application takes it or the file's attempts
    /// are spent. A `recorded` sending is sent once, as it was recorded.
    async fn deliver(
        self: Arc<Self>,
        event: Event,
        fired_by: &'static str,
        recorded: Option<Delivery>,
    ) {
        let replay_of = recorded.as_ref().map(|delivery| delivery.seq);
        let attempts = if replay_of.is_some() {
            1
        } else {
            self.webhooks.retry.attempts
        };
        let mut attempt = 1;
        loop {
            let (body, headers) = match &recorded {
                // As it was recorded: the same bytes, the same signature.
                Some(delivery) => (delivery.body.as_bytes().to_vec(), delivery.headers.clone()),
                None => {
                    let at = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |since| since.as_secs());
                    let sending = match signed(&self.webhooks, &event, at) {
                        Ok(sending) => sending,
                        Err(why) => {
                            tracing::error!("event `{}` cannot be signed: {why}", event.id);
                            return;
                        }
                    };
                    (sending.body, sending.headers)
                }
            };
            let mut headers_sent = HeaderMap::new();
            for (name, value) in &headers {
                if let (Ok(name), Ok(value)) = (
                    http::HeaderName::from_bytes(name.as_bytes()),
                    http::HeaderValue::from_str(value),
                ) {
                    headers_sent.insert(name, value);
                }
            }
            let mut delivery =
                Delivery::begun(&body, &headers, &self.webhooks, &event, attempt, fired_by);
            delivery.replay_of = replay_of;
            let started = Instant::now();
            let answer = {
                let mut request = self.client.post(&self.webhooks.to);
                for (name, value) in &headers_sent {
                    request = request.header(name, value);
                }
                request.body(body).send().await
            };
            match answer {
                Ok(response) => {
                    delivery.status = Some(response.status().as_u16());
                    let bytes = response.bytes().await.unwrap_or_default();
                    let (answered, answered_truncated) = held(&bytes);
                    delivery.answered = answered;
                    delivery.answered_truncated = answered_truncated;
                }
                Err(error) => {
                    delivery.status = None;
                    tracing::debug!("event `{}` reached nothing: {error}", event.id);
                }
            }
            delivery.duration_ms = started.elapsed().as_millis() as u64;
            delivery.outcome = Answer::of(delivery.status);
            // A replay is sent once. Otherwise what is not taken is sent
            // again, while the file has attempts left and says to.
            let again = replay_of.is_none()
                && attempt < attempts
                && self.webhooks.retry.again_on.sends_again(delivery.status);
            self.record(delivery).await;
            if !again {
                break;
            }
            let Some(wait) = self.webhooks.retry.wait_before(attempt + 1) else {
                break;
            };
            sleep(wait).await;
            attempt += 1;
        }
    }

    /// Number a sending, write it to the log, and keep it in the inbox.
    async fn record(&self, mut delivery: Delivery) {
        delivery.seq = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(log) = &self.log {
            if let Err(error) = log.record(&delivery).await {
                tracing::warn!("the delivery log could not be written: {error}");
            }
        }
        self.inbox.lock().await.push(delivery);
    }
}

/// The inbox as tools of the mock's MCP server, for `serve --mcp-mock` with
/// `--webhooks`: what the mock has sent, one sending, an event sent now,
/// and a sending sent again as it was recorded.
pub fn mcp_tools() -> Vec<McpTool> {
    let sending = |what: &str| {
        json!({
            "type": "object",
            "properties": {
                "seq": { "type": "integer", "description": what }
            },
            "required": ["seq"]
        })
    };
    vec![
        McpTool::new(
            "webhooks_list_deliveries",
            "Every webhook the mock has sent as the provider so far, earliest first: its number, \
             the event, the attempt, what became of it, what fired it, and when. Give `event` to \
             see one event's only.",
            json!({
                "type": "object",
                "properties": {
                    "event": { "type": "string", "description": "An event's id in the file." }
                }
            }),
            McpToolResult::Inbox(InboxAsk::List),
        ),
        McpTool::new(
            "webhooks_get_delivery",
            "One sending by its number: the event, the attempt, the headers as sent, the start \
             of the body, and what the application answered.",
            sending("The sending's number, as `webhooks_list_deliveries` gives it."),
            McpToolResult::Inbox(InboxAsk::Get),
        ),
        McpTool::new(
            "webhooks_send_event",
            "Send an event of the file to the application now, signed as the file says, and \
             again until the application takes it.",
            json!({
                "type": "object",
                "properties": {
                    "event": { "type": "string", "description": "The event's id in the file." }
                },
                "required": ["event"]
            }),
            McpToolResult::Inbox(InboxAsk::Send),
        ),
        McpTool::new(
            "webhooks_replay_delivery",
            "Send a sending again as it was recorded: the same bytes under the same signature, \
             so the application sees a delivery it has had already.",
            sending("The sending's number, as `webhooks_list_deliveries` gives it."),
            McpToolResult::Inbox(InboxAsk::Replay),
        ),
    ]
}

/// What a tool of the inbox answers, and whether it is an error.
pub(crate) async fn ask_inbox(
    provider: Option<&Arc<Provider>>,
    ask: InboxAsk,
    args: Option<&Value>,
) -> (String, bool) {
    let Some(provider) = provider else {
        return (
            "the mock is not playing a webhook provider: start it with `serve --webhooks FILE`"
                .to_string(),
            true,
        );
    };
    let argument =
        |name: &str| args.and_then(|args| args.get(name)).filter(|value| !value.is_null()).cloned();
    let named = |name: &str| argument(name).and_then(|value| value.as_str().map(str::to_string));
    let numbered = || argument("seq").and_then(|value| value.as_u64());
    match ask {
        InboxAsk::List => {
            let event = named("event");
            let shown: Vec<String> = provider
                .deliveries()
                .await
                .iter()
                .filter(|delivery| event.as_deref().is_none_or(|event| delivery.event == event))
                .map(|delivery| {
                    format!(
                        "{}  {}  attempt {}  {}{}  fired by {}  at {}\n",
                        delivery.seq,
                        delivery.event,
                        delivery.attempt,
                        said(delivery.outcome),
                        delivery.status.map_or_else(String::new, |status| format!(" {status}")),
                        delivery.fired_by,
                        delivery.at
                    )
                })
                .collect();
            if shown.is_empty() {
                ("nothing has been sent yet".to_string(), false)
            } else {
                (shown.concat(), false)
            }
        }
        InboxAsk::Get => {
            let Some(seq) = numbered() else {
                return ("give the sending's number as `seq`".to_string(), true);
            };
            match provider.sending(seq).await {
                Some(delivery) => {
                    (serde_json::to_string_pretty(&delivery).unwrap_or_default(), false)
                }
                None => (format!("no sending has the number {seq}"), true),
            }
        }
        InboxAsk::Send => {
            let Some(id) = named("event") else {
                return ("give the event's id as `event`".to_string(), true);
            };
            match provider.webhooks().event(&id) {
                Some(event) => {
                    provider.send(event.clone(), "send", None);
                    (format!("sent `{id}` now"), false)
                }
                None => (format!("no event has the id `{id}`"), true),
            }
        }
        InboxAsk::Replay => match provider.replay(numbered()).await {
            Ok(seq) => (format!("sent sending {seq} again as it was recorded"), false),
            Err(why) => (why, true),
        },
    }
}

/// What became of a sending, as the inbox names it.
fn said(answer: Answer) -> &'static str {
    match answer {
        Answer::Taken => "taken",
        Answer::Refused => "refused",
        Answer::Unreachable => "unreachable",
    }
}

/// Tell the provider of every request the mock answers, once it has answered
/// it. The request itself is not read: the answer goes back as it was.
pub async fn watch(provider: Arc<Provider>, request: Request, next: Next) -> Response {
    let method = request.method().as_str().to_string();
    let path = request.uri().path().to_string();
    let response = next.run(request).await;
    provider.seen(&method, &path, response.status().as_u16());
    response
}

/// The inbox of the provider, under `/__mockforge/api/webhooks`:
///
/// - `GET /events`: the events of the file.
/// - `POST /events/{id}/send`: send an event now.
/// - `GET /deliveries`: every sending, the earliest first.
/// - `GET /deliveries/{seq}`: one sending.
/// - `POST /deliveries/{seq}/replay`: send a sending again as it was recorded.
pub fn router(provider: Arc<Provider>) -> Router {
    Router::new()
        .route("/events", get(list_events))
        .route("/events/{id}/send", post(send_event))
        .route("/deliveries", get(list_deliveries))
        .route("/deliveries/{seq}", get(one_delivery))
        .route("/deliveries/{seq}/replay", post(replay))
        .with_state(provider)
}

async fn list_events(State(provider): State<Arc<Provider>>) -> impl IntoResponse {
    Json(provider.events())
}

async fn send_event(
    State(provider): State<Arc<Provider>>,
    AxumPath(id): AxumPath<String>,
) -> impl IntoResponse {
    match provider.webhooks().event(&id) {
        Some(event) => {
            provider.send(event.clone(), "send", None);
            (StatusCode::ACCEPTED, Json(json!({ "event": id, "sent": "now" })))
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("no event has the id `{id}`") })),
        ),
    }
}

async fn list_deliveries(State(provider): State<Arc<Provider>>) -> impl IntoResponse {
    Json(provider.deliveries().await)
}

async fn one_delivery(
    State(provider): State<Arc<Provider>>,
    AxumPath(seq): AxumPath<u64>,
) -> impl IntoResponse {
    match provider.sending(seq).await {
        Some(delivery) => Json(delivery).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("no sending has the number {seq}") })),
        )
            .into_response(),
    }
}

async fn replay(
    State(provider): State<Arc<Provider>>,
    AxumPath(seq): AxumPath<u64>,
) -> impl IntoResponse {
    match provider.replay(Some(seq)).await {
        Ok(seq) => (StatusCode::ACCEPTED, Json(json!({ "replay_of": seq, "sent": "now" }))),
        Err(error) => {
            let status = if error.starts_with("the body of sending") {
                StatusCode::CONFLICT
            } else {
                StatusCode::NOT_FOUND
            };
            (status, Json(json!({ "error": error })))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body, Bytes};
    use mockforge_contracts::webhooks::{read_deliveries, Sending};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;
    use tower::ServiceExt;

    /// The application under test: what it was sent, and what it answers.
    #[derive(Default)]
    struct Application {
        /// The status of each answer in turn. The last one repeats.
        answers: StdMutex<Vec<u16>>,
        /// Each request's headers and body.
        got: StdMutex<Vec<(HeaderMap, Vec<u8>)>>,
    }

    impl Application {
        fn taken(&self) -> Vec<(HeaderMap, Vec<u8>)> {
            self.got.lock().unwrap().clone()
        }
    }

    /// An application on a port of its own: it writes down what it is sent
    /// and answers as told. Where it is, the application, and its server.
    async fn an_application(answers: Vec<u16>) -> (String, Arc<Application>, JoinHandle<()>) {
        let application = Arc::new(Application {
            answers: StdMutex::new(answers),
            got: StdMutex::new(Vec::new()),
        });
        let answering = application.clone();
        let router = Router::new().fallback(move |headers: HeaderMap, body: Bytes| {
            let application = answering.clone();
            async move {
                let status = {
                    let mut answers = application.answers.lock().unwrap();
                    if answers.len() > 1 {
                        answers.remove(0)
                    } else {
                        answers[0]
                    }
                };
                application.got.lock().unwrap().push((headers, body.to_vec()));
                StatusCode::from_u16(status).unwrap()
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/webhooks", listener.local_addr().unwrap());
        let served = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (url, application, served)
    }

    /// A port nobody listens on.
    async fn a_closed_port() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}/webhooks", listener.local_addr().unwrap())
    }

    /// A file of webhooks for Stripe, with `events`, sent to `to`, with a
    /// schedule short enough for a test.
    fn webhooks(to: &str, events: Value) -> Arc<Webhooks> {
        let document = json!({
            "kind": "mockforge-webhooks", "schema_version": 1, "id": "stripe", "provider": "stripe",
            "to": to, "secret": "whsec_demo",
            "retry": { "attempts": 5, "first": "20ms", "multiplier": 2, "max": "50ms" },
            "events": events
        });
        Arc::new(Webhooks::from_json(&document.to_string(), "stripe.webhooks.json").unwrap())
    }

    /// An event as Stripe sends one.
    fn payment_succeeded() -> Value {
        json!({
        "id": "payment-succeeded", "title": "A payment succeeded",
            "body": {
                "id": "evt_1",
                "type": "payment_intent.succeeded",
                "data": { "object": { "id": "pi_1" } }
            }
        })
    }

    /// Wait until the inbox holds `count` sendings, and give them.
    async fn arrived(provider: &Provider, count: usize) -> Vec<Delivery> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let deliveries = provider.deliveries().await;
            if deliveries.len() >= count {
                return deliveries;
            }
            assert!(
                Instant::now() < deadline,
                "the inbox holds {} sendings, not {count}, in time",
                deliveries.len()
            );
            sleep(Duration::from_millis(10)).await;
        }
    }

    /// A moment, for what should not come.
    async fn a_moment() {
        sleep(Duration::from_millis(120)).await;
    }

    /// The headers of a request as the provider names them: in lower case.
    fn lower(headers: &HeaderMap) -> BTreeMap<String, String> {
        headers
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_ascii_lowercase(),
                    value.to_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }

    /// What the application checks the signature against, as it received it.
    fn received(got: &(HeaderMap, Vec<u8>)) -> (Sending, u64) {
        let headers = lower(&got.0);
        // Stripe's header carries the time of signing: `t=<time>,v1=<hex>`.
        let at = headers["stripe-signature"]
            .split(',')
            .next()
            .and_then(|first| first.strip_prefix("t="))
            .and_then(|time| time.parse().ok())
            .unwrap_or_default();
        (
            Sending {
                body: got.1.clone(),
                headers,
                form: None,
            },
            at,
        )
    }

    /// What a request to the inbox answered, as JSON where it is one.
    async fn answered(answer: Response) -> (StatusCode, Value) {
        let status = answer.status();
        let text = to_bytes(answer.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(text.to_vec()).unwrap();
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        (status, value)
    }

    fn request(method: &str, uri: &str) -> Request {
        Request::builder().method(method).uri(uri).body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn an_event_is_sent_signed_taken_and_written_down() {
        let (to, application, served) = an_application(vec![200]).await;
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("deliveries.jsonl");
        let webhooks = webhooks(
            &to,
            json!([{ "id": "payment-succeeded", "title": "A payment succeeded",
                      "body": payment_succeeded()["body"].clone(), "on": { "after": "0s" } }]),
        );
        let provider = Provider::start(webhooks.clone(), Some(&log)).await.unwrap();
        let deliveries = arrived(&provider, 1).await;
        served.abort();

        // The application's own check of the signature passes.
        let got = application.taken();
        assert_eq!(got.len(), 1);
        let (sending, at) = received(&got[0]);
        assert!(sending.is_signed_as_the_provider(&webhooks, &webhooks.events[0], at).unwrap());
        assert_eq!(sending.headers["content-type"], "application/json");
        assert_eq!(
            sending.body,
            br#"{"data":{"object":{"id":"pi_1"}},"id":"evt_1","type":"payment_intent.succeeded"}"#
        );

        let delivery = &deliveries[0];
        assert_eq!(
            (delivery.seq, delivery.event.as_str(), delivery.attempt),
            (1, "payment-succeeded", 1)
        );
        assert_eq!(
            (delivery.outcome, delivery.status, delivery.fired_by.as_str()),
            (Answer::Taken, Some(200), "start")
        );
        assert!(
            delivery
                .headers
                .iter()
                .all(|(name, value)| sending.headers.get(name) == Some(value)),
            "{:?}",
            sending.headers
        );
        assert_eq!(delivery.body.as_bytes(), sending.body.as_slice());
        assert!(delivery.at.ends_with('Z'));

        // The log holds the sending, and not the secret.
        let text = std::fs::read_to_string(&log).unwrap();
        let written = read_deliveries(&text, "deliveries.jsonl").unwrap();
        assert_eq!(written, deliveries);
        assert!(!text.contains("whsec_demo"));
    }

    #[tokio::test]
    async fn what_is_not_taken_is_sent_again_on_the_schedule() {
        let (to, application, served) = an_application(vec![500, 500, 200]).await;
        let webhooks = webhooks(
            &to,
            json!([{ "id": "payment-succeeded", "body": payment_succeeded()["body"].clone(), "on": { "after": "0s" } }]),
        );
        let provider = Provider::start(webhooks, None).await.unwrap();
        let started = Instant::now();
        arrived(&provider, 3).await;
        // Two waits: 20 ms, then 40 ms.
        assert!(started.elapsed() >= Duration::from_millis(55), "{:?}", started.elapsed());
        // Nothing more comes.
        a_moment().await;
        served.abort();
        assert_eq!(application.taken().len(), 3);
        let deliveries = provider.deliveries().await;
        assert_eq!(
            deliveries.iter().map(|delivery| delivery.attempt).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(
            deliveries
                .iter()
                .map(|delivery| (delivery.outcome, delivery.status))
                .collect::<Vec<_>>(),
            [
                (Answer::Refused, Some(500)),
                (Answer::Refused, Some(500)),
                (Answer::Taken, Some(200))
            ]
        );
        assert_eq!(deliveries.iter().map(|delivery| delivery.seq).collect::<Vec<_>>(), [1, 2, 3]);
    }

    #[tokio::test]
    async fn the_attempts_are_spent_and_each_one_is_written_down() {
        let to = a_closed_port().await;
        let mut closed = webhooks(
            &to,
            json!([{ "id": "payment-succeeded", "body": payment_succeeded()["body"].clone(), "on": { "after": "0s" } }]),
        );
        Arc::make_mut(&mut closed).retry.attempts = 3;
        let provider = Provider::start(closed, None).await.unwrap();
        let deliveries = arrived(&provider, 3).await;
        a_moment().await;
        assert_eq!(provider.deliveries().await.len(), 3);
        assert!(deliveries
            .iter()
            .all(|delivery| delivery.outcome == Answer::Unreachable && delivery.status.is_none()));
        assert_eq!(
            deliveries.iter().map(|delivery| delivery.attempt).collect::<Vec<_>>(),
            [1, 2, 3]
        );

        // An answer the provider takes as final, where only a server's own
        // error has it send again.
        let (to, application, served) = an_application(vec![400]).await;
        let mut final_answer = webhooks(
            &to,
            json!([{ "id": "payment-succeeded", "body": payment_succeeded()["body"].clone(), "on": { "after": "0s" } }]),
        );
        Arc::make_mut(&mut final_answer).retry.again_on =
            mockforge_contracts::webhooks::AgainOn::ServerError;
        let provider = Provider::start(final_answer, None).await.unwrap();
        let deliveries = arrived(&provider, 1).await;
        a_moment().await;
        served.abort();
        assert_eq!(application.taken().len(), 1);
        assert_eq!((deliveries[0].outcome, deliveries[0].status), (Answer::Refused, Some(400)));
    }

    #[tokio::test]
    async fn a_request_of_the_api_fires_an_event_as_many_times_as_named() {
        let (to, application, served) = an_application(vec![200]).await;
        let webhooks = webhooks(
            &to,
            json!([{ "id": "payment-succeeded", "body": payment_succeeded()["body"].clone(),
                      "on": { "after": "0s", "when": { "method": "POST", "path": "/v1/payment_intents", "answered": 200 }, "at_most": 2 } }]),
        );
        let provider = Provider::start(webhooks.clone(), None).await.unwrap();
        a_moment().await;
        assert!(provider.deliveries().await.is_empty(), "the start fired it");

        // The mock's own API with the provider told of each request it answers.
        let told = provider.clone();
        let api = Router::new()
            .route("/v1/payment_intents", post(|| async { StatusCode::OK }))
            .route("/v1/charges", post(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn(move |request, next| {
                let told = told.clone();
                async move { watch(told, request, next).await }
            }));
        let call = |uri: &str| {
            api.clone()
                .oneshot(Request::builder().method("POST").uri(uri).body(Body::empty()).unwrap())
        };
        call("/v1/charges").await.unwrap();
        provider.seen("GET", "/v1/payment_intents", 200);
        provider.seen("POST", "/v1/payment_intents", 500);
        a_moment().await;
        assert!(provider.deliveries().await.is_empty(), "another request fired it");

        call("/v1/payment_intents").await.unwrap();
        let deliveries = arrived(&provider, 1).await;
        assert_eq!(deliveries[0].fired_by, "request");
        call("/v1/payment_intents").await.unwrap();
        arrived(&provider, 2).await;
        // A third request is past what the file names.
        call("/v1/payment_intents").await.unwrap();
        a_moment().await;
        served.abort();
        assert_eq!(application.taken().len(), 2);
        assert_eq!(provider.deliveries().await.len(), 2);
    }

    #[tokio::test]
    async fn the_inbox_lists_sends_and_replays() {
        let (to, application, served) = an_application(vec![200, 200]).await;
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("deliveries.jsonl");
        // Fired by nothing: an hour after the start.
        let webhooks = webhooks(
            &to,
            json!([{ "id": "payment-succeeded", "title": "A payment succeeded",
                      "body": payment_succeeded()["body"].clone(), "on": { "after": "1h" } }]),
        );
        let provider = Provider::start(webhooks, Some(&log)).await.unwrap();
        let inbox = router(provider.clone());
        a_moment().await;
        assert!(provider.deliveries().await.is_empty());

        let (status, shown) =
            answered(inbox.clone().oneshot(request("GET", "/events")).await.unwrap()).await;
        assert_eq!(
            (status, shown),
            (
                StatusCode::OK,
                json!([{ "id": "payment-succeeded", "title": "A payment succeeded", "on": { "after": "1h" } }])
            )
        );

        let (status, shown) =
            answered(inbox.clone().oneshot(request("POST", "/events/no-such/send")).await.unwrap())
                .await;
        assert_eq!(
            (status, shown["error"].clone()),
            (StatusCode::NOT_FOUND, json!("no event has the id `no-such`"))
        );
        let (status, _) = answered(
            inbox
                .clone()
                .oneshot(request("POST", "/events/payment-succeeded/send"))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let first = arrived(&provider, 1).await.remove(0);
        assert_eq!((first.seq, first.fired_by.as_str(), first.status), (1, "send", Some(200)));

        let (status, shown) =
            answered(inbox.clone().oneshot(request("GET", "/deliveries")).await.unwrap()).await;
        assert_eq!((status, shown.as_array().map(Vec::len)), (StatusCode::OK, Some(1)));
        let (status, shown) =
            answered(inbox.clone().oneshot(request("GET", "/deliveries/1")).await.unwrap()).await;
        assert_eq!((status, shown["seq"].clone()), (StatusCode::OK, json!(1)));
        let (status, _) =
            answered(inbox.clone().oneshot(request("GET", "/deliveries/9")).await.unwrap()).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // A replay is the same request again: the same bytes, the same signature.
        let (status, shown) =
            answered(inbox.clone().oneshot(request("POST", "/deliveries/1/replay")).await.unwrap())
                .await;
        assert_eq!((status, shown["replay_of"].clone()), (StatusCode::ACCEPTED, json!(1)));
        let replay = arrived(&provider, 2).await.remove(1);
        let (status, _) =
            answered(inbox.clone().oneshot(request("POST", "/deliveries/9/replay")).await.unwrap())
                .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        served.abort();
        assert_eq!(
            (replay.seq, replay.replay_of, replay.fired_by.as_str()),
            (2, Some(1), "replay")
        );
        let got = application.taken();
        assert_eq!(got.len(), 2);
        assert_eq!((lower(&got[0].0), &got[0].1), (lower(&got[1].0), &got[1].1));
        let text = std::fs::read_to_string(&log).unwrap();
        let written = read_deliveries(&text, "deliveries.jsonl").unwrap();
        assert_eq!(written.iter().map(|delivery| delivery.seq).collect::<Vec<_>>(), [1, 2]);
        assert!(!text.contains("whsec_demo"));
    }
    /// A JSON-RPC request to the mock's MCP server, as the handshake era
    /// sends one.
    fn rpc(id: u64, method: &str, params: Value) -> Request {
        let body =
            format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{}}}"#, params);
        Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(Body::from(body))
            .unwrap()
    }

    /// What a tool of the mock's MCP server answers: its text, and whether
    /// it is an error.
    async fn the_tool(server: &Router, id: u64, name: &str, arguments: Value) -> (String, bool) {
        let answer = server
            .clone()
            .oneshot(rpc(id, "tools/call", json!({ "name": name, "arguments": arguments })))
            .await
            .unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        let text = to_bytes(answer.into_body(), usize::MAX).await.unwrap();
        let answer: Value = serde_json::from_slice(&text).unwrap();
        (
            answer["result"]["content"][0]["text"].as_str().unwrap_or_default().to_string(),
            answer["result"]["isError"].as_bool().unwrap_or(false),
        )
    }

    #[tokio::test]
    async fn the_inbox_is_a_set_of_tools_of_the_mcp_server() {
        let (to, application, served) = an_application(vec![200, 200]).await;
        let webhooks = webhooks(
            &to,
            json!([{ "id": "payment-succeeded", "body": payment_succeeded()["body"].clone(), "on": { "after": "1h" } }]),
        );
        let provider = Provider::start(webhooks, None).await.unwrap();

        let mut config = crate::mcp_mock::McpMockConfig {
            tools: mcp_tools(),
            ..Default::default()
        };
        let bare = crate::mcp_mock::router(config.clone());
        config.inbox = Some(provider.clone());
        let server = crate::mcp_mock::router(config);

        // A server that plays no provider says so.
        assert_eq!(
            the_tool(&bare, 1, "webhooks_list_deliveries", json!({})).await,
            (
                "the mock is not playing a webhook provider: start it with `serve --webhooks FILE`"
                    .to_string(),
                true
            )
        );

        let listed = server.clone().oneshot(rpc(2, "tools/list", json!({}))).await.unwrap();
        let listed = to_bytes(listed.into_body(), usize::MAX).await.unwrap();
        let listed: Value = serde_json::from_slice(&listed).unwrap();
        let names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "webhooks_list_deliveries",
                "webhooks_get_delivery",
                "webhooks_send_event",
                "webhooks_replay_delivery"
            ]
        );

        assert_eq!(
            the_tool(&server, 3, "webhooks_list_deliveries", json!({})).await,
            ("nothing has been sent yet".to_string(), false)
        );
        assert!(
            the_tool(&server, 4, "webhooks_send_event", json!({ "event": "no-such" }))
                .await
                .1
        );
        assert_eq!(
            the_tool(&server, 5, "webhooks_send_event", json!({ "event": "payment-succeeded" }))
                .await,
            ("sent `payment-succeeded` now".to_string(), false)
        );
        let first = arrived(&provider, 1).await.remove(0);
        assert_eq!(
            the_tool(&server, 6, "webhooks_list_deliveries", json!({ "event": "payout-paid" }))
                .await
                .0,
            "nothing has been sent yet"
        );
        assert_eq!(
            the_tool(&server, 7, "webhooks_list_deliveries", json!({})).await,
            (
                format!(
                    "1  payment-succeeded  attempt 1  taken 200  fired by send  at {}\n",
                    first.at
                ),
                false
            )
        );
        let (text, is_error) =
            the_tool(&server, 8, "webhooks_get_delivery", json!({ "seq": 1 })).await;
        assert!(!is_error);
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["event"], "payment-succeeded");
        assert_eq!(
            the_tool(&server, 9, "webhooks_get_delivery", json!({ "seq": 9 })).await,
            ("no sending has the number 9".to_string(), true)
        );
        assert_eq!(
            the_tool(&server, 10, "webhooks_replay_delivery", json!({ "seq": 1 })).await,
            ("sent sending 1 again as it was recorded".to_string(), false)
        );
        arrived(&provider, 2).await;
        served.abort();
        let got = application.taken();
        assert_eq!(got.len(), 2);
        assert_eq!((lower(&got[0].0), &got[0].1), (lower(&got[1].0), &got[1].1));

        // A catalog says a tool answers from the inbox too.
        let catalog = crate::mcp_mock::McpMockConfig::from_json(
            r#"{"kind":"mockforge-mcp-catalog","schema_version":1,"server":{"name":"s","version":"1"},
                "tools":[{"name":"inbox","inputSchema":{"type":"object"},"result":{"inbox":"list"}}]}"#,
            "catalog.json",
        )
        .unwrap();
        assert!(matches!(catalog.tools[0].result, McpToolResult::Inbox(InboxAsk::List)));
        let refused = crate::mcp_mock::McpMockConfig::from_json(
            r#"{"kind":"mockforge-mcp-catalog","schema_version":1,"server":{"name":"s","version":"1"},
                "tools":[{"name":"inbox","inputSchema":{"type":"object"},"result":{"inbox":"soon"}}]}"#,
            "catalog.json",
        )
        .unwrap_err();
        assert!(refused.to_string().contains("`result.inbox` is not one of"), "{refused}");
    }
}
