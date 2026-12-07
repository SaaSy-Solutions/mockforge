//! `mockforge webhooks` end to end, against the real binary: the mock plays
//! a webhook provider beside an API, an application takes what it sends and
//! reacts, and the judge reads both logs.
#![allow(deprecated)]
mod support;
use assert_cmd::prelude::*;
use mockforge_contracts::webhooks::{Sending, Webhooks};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The control plane's token for the run: the inbox is the control plane's.
const TOKEN: &str = "a-token-made-up-for-this-test-000000";

fn run(args: &[&str]) -> (i32, String, String) {
    let output = Command::cargo_bin("mockforge").unwrap().args(args).output().unwrap();
    (
        output.status.code().unwrap(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

fn document(args: &[&str]) -> (i32, Value) {
    let (code, stdout, stderr) = run(args);
    let document = serde_json::from_str(&stdout).unwrap_or_else(|error| {
        panic!("stdout is not one JSON document ({error}): {stdout}\n{stderr}")
    });
    (code, document)
}

/// Wait until `done`, for a moment.
fn wait_until(done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "not done in time");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The real `mockforge serve`, started in `workspace` with `extra`, and the
/// control plane's token set. It is stopped when dropped.
struct Mockserve {
    child: Child,
    /// The port its HTTP listener was given.
    port: u16,
    /// The port of the admin UI's listener, once the server has printed it.
    admin: Arc<Mutex<Option<u16>>>,
}

impl Mockserve {
    /// Start the server, or return what it said when it stopped instead.
    fn start(workspace: &Path, extra: &[&str]) -> Result<Self, String> {
        let mut command = Command::cargo_bin("mockforge").unwrap();
        support::isolated(&mut command, workspace)
            .env("MOCKFORGE_MANAGEMENT_TOKEN", TOKEN)
            .current_dir(workspace)
            .args([
                "serve",
                "--no-config",
                "--http-port",
                "0",
                "--ws-port",
                "0",
                "--grpc-port",
                "0",
                "--admin-port",
                "0",
                "--metrics-port",
                "0",
            ])
            .args(extra)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let admin = Arc::new(Mutex::new(None));
        let admin_bound = admin.clone();
        // What the server prints is read to the end and let go of: a server
        // whose pipe fills up stops serving.
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(port) = line
                    .split("Admin UI listening on http://")
                    .nth(1)
                    .and_then(|rest| rest.trim().rsplit(':').next())
                    .and_then(|port| port.parse().ok())
                {
                    *admin_bound.lock().unwrap() = Some(port);
                }
                let port = line
                    .split("HTTP server listening on http://localhost:")
                    .nth(1)
                    .and_then(|rest| rest.trim().parse::<u16>().ok());
                if let Some(port) = port {
                    let _ = ready_tx.send(Ok(port));
                }
            }
            let mut error = String::new();
            let _ = BufReader::new(stderr).read_to_string(&mut error);
            let _ = ready_tx.send(Err(error));
        });
        let port = match ready_rx.recv_timeout(Duration::from_secs(120)) {
            Ok(Ok(port)) => port,
            Ok(Err(error)) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the server did not listen within two minutes");
            }
        };
        Ok(Self { child, port, admin })
    }

    /// The port of the admin UI's listener, once the server has printed it.
    fn admin_port(&self) -> Option<u16> {
        *self.admin.lock().unwrap()
    }
}

impl Drop for Mockserve {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A request as an HTTP client sends it, over a connection that is closed
/// after the answer. Returns the status and the body as text.
fn asked(port: u16, request: impl AsRef<[u8]>) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    stream.write_all(request.as_ref()).unwrap();
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    let text = String::from_utf8_lossy(&answer).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or(0);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or(("", ""));
    let body = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        unchunked(body)
    } else {
        body.to_string()
    };
    (status, body)
}

/// What a body sent in chunks holds.
fn unchunked(body: &str) -> String {
    let mut text = String::new();
    let mut rest = body;
    while let Some((size, after)) = rest.split_once("\r\n") {
        let Ok(size) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if size == 0 {
            break;
        }
        text.push_str(&after[..size.min(after.len())]);
        rest = after.get(size + 2..).unwrap_or("");
    }
    text
}

/// A request to `path` of the mock's control plane, with the token or without.
fn management(method: &str, path: &str, token: bool) -> Vec<u8> {
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    if token {
        request.push_str(&format!("X-MockForge-Management-Token: {TOKEN}\r\n"));
    }
    request.push_str("\r\n");
    request.into_bytes()
}

/// The application under test: it takes a webhook, checks the signature as
/// the provider says to, writes it down, and, for a payment, asks the
/// provider's API for the event.
struct Application {
    /// Where it listens, `http://127.0.0.1:<port>`.
    url: String,
    /// What it took: the event's id in the body, and whether the signature held.
    taken: Arc<Mutex<Vec<(String, bool)>>>,
    /// The mock's port, once it listens.
    mock: Arc<Mutex<Option<u16>>>,
}

impl Application {
    fn start(webhooks: &Path) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let taken = Arc::new(Mutex::new(Vec::new()));
        let mock = Arc::new(Mutex::new(None));
        let (record, provider, file) = (taken.clone(), mock.clone(), webhooks.to_path_buf());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (record, provider, file) = (record.clone(), provider.clone(), file.clone());
                std::thread::spawn(move || {
                    let mut stream = stream;
                    take(&mut stream, &file, &record, &provider);
                });
            }
        });
        Self { url, taken, mock }
    }

    fn taken(&self) -> Vec<(String, bool)> {
        self.taken.lock().unwrap().clone()
    }
}

/// Read one webhook, answer it, and react to it.
fn take(
    stream: &mut TcpStream,
    webhooks: &Path,
    record: &Mutex<Vec<(String, bool)>>,
    provider: &Mutex<Option<u16>>,
) {
    let (headers, body) = read_request(stream);
    let Ok(text) = fs::read_to_string(webhooks) else {
        return;
    };
    let Ok(webhooks) = Webhooks::from_json(&text, "stripe.webhooks.json") else {
        return;
    };
    let Ok(event) = serde_json::from_slice::<Value>(&body) else {
        return;
    };
    let Some(named) = webhooks.events.iter().find(|event_of| event_of.body == event) else {
        return;
    };
    // Stripe's signature header carries the time of signing, `t=<time>`;
    // Discord's and SendGrid's are headers of their own.
    let at = if webhooks.provider == "stripe" {
        headers
            .get("stripe-signature")
            .map(String::as_str)
            .unwrap_or("")
            .split(',')
            .next()
            .and_then(|first| first.strip_prefix("t="))
            .and_then(|time| time.parse().ok())
            .unwrap_or_default()
    } else {
        let time_header =
            mockforge_contracts::webhook_signatures::Provider::named(&webhooks.provider)
                .and_then(|provider| provider.time_header())
                .expect("a provider of the table, signing the time")
                .to_ascii_lowercase();
        headers.get(&time_header).and_then(|time| time.parse().ok()).unwrap_or_default()
    };
    let sending = Sending {
        body,
        headers,
        form: None,
    };
    let signed = sending.is_signed_as_the_provider(&webhooks, named, at).unwrap_or(false);
    // The time of signing has to be recent as well: one signed for an hour
    // before is refused, as every provider's own tolerance has it.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let fresh = now.saturating_sub(at) < 300;
    let id = event["id"].as_str().filter(|id| !id.is_empty()).unwrap_or(&named.id);
    record.lock().unwrap().push((id.to_string(), signed));
    // A sending whose signature does not hold is refused, as an application
    // that checks the signature refuses it.
    answer(stream, if signed && fresh { 200 } else { 400 }, "{\"received\":true}");
    if signed && fresh && event["type"] == "payment_intent.succeeded" {
        if let Some(port) = *provider.lock().unwrap() {
            let _ = asked(
                port,
                "GET /v1/events/evt_1 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            );
        }
    }
}

/// A request's headers, in lower case, and its body.
fn read_request(stream: &mut TcpStream) -> (BTreeMap<String, String>, Vec<u8>) {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 4096];
    let head_end = loop {
        if let Some(at) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break at;
        }
        let read = stream.read(&mut buffer).unwrap_or(0);
        if read == 0 {
            return (BTreeMap::new(), Vec::new());
        }
        bytes.extend_from_slice(&buffer[..read]);
    };
    let head = String::from_utf8_lossy(&bytes[..head_end]).to_string();
    let mut headers = BTreeMap::new();
    for line in head.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|length| length.parse().ok())
        .unwrap_or(0);
    while bytes.len() < head_end + 4 + length {
        let read = stream.read(&mut buffer).unwrap_or(0);
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    let body = bytes.get(head_end + 4..head_end + 4 + length).unwrap_or_default().to_vec();
    (headers, body)
}

/// Answer a request and close the connection.
fn answer(stream: &mut TcpStream, status: u16, body: &str) {
    let text = format!(
        "HTTP/1.1 {status} Answer\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(text.as_bytes());
    let _ = stream.flush();
}

/// The provider's API, as the mock serves it.
fn provider_api() -> Value {
    json!({
        "openapi": "3.0.3", "info": { "title": "A payment provider", "version": "1" },
        "paths": {
            "/v1/payment_intents": { "post": { "responses": { "200": {
                "description": "A payment intent",
                "content": { "application/json": { "example": { "id": "pi_1", "status": "requires_confirmation" } } }
            } } } },
            "/v1/events/{id}": { "get": { "responses": { "200": {
                "description": "An event",
                "content": { "application/json": { "example": { "id": "evt_1", "type": "payment_intent.succeeded" } } }
            } } } }
        }
    })
}

/// A file of webhooks for Stripe, sent to `to`: a payment that a request of
/// the API fires and the application is to react to, and a payout fired by
/// the mock's start.
fn webhooks_of(to: &str) -> Value {
    json!({
        "kind": "mockforge-webhooks", "schema_version": 1, "id": "stripe", "title": "A shop's payments",
        "provider": "stripe", "to": to, "secret": "whsec_demo",
        "retry": { "attempts": 3, "first": "100ms", "multiplier": 2, "max": "400ms" },
        "events": [{
            "id": "payment-intent-succeeded", "title": "A payment succeeded",
            "body": { "id": "evt_1", "type": "payment_intent.succeeded", "data": { "object": { "id": "pi_1" } } },
            "on": { "after": "100ms", "when": { "method": "POST", "path": "/v1/payment_intents", "answered": 200 } },
            "reacts": { "method": "GET", "path": "/v1/events/evt_1", "within": "5s" }
        }, {
            "id": "payout-paid", "body": { "id": "evt_2", "type": "payout.paid" }, "on": { "after": "0s" }
        }]
    })
}

#[test]
fn the_mock_sends_a_providers_webhooks_and_the_judge_reads_what_became_of_them() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    fs::write(root.join(".env"), "").unwrap();
    let webhooks = root.join("stripe.webhooks.json");
    let application = Application::start(&webhooks);
    let api = root.join("provider.json");
    fs::write(&api, provider_api().to_string()).unwrap();
    fs::write(
        &webhooks,
        webhooks_of(&format!("{}/webhooks/stripe", application.url)).to_string(),
    )
    .unwrap();
    let (deliveries, exchanges) = (root.join("deliveries.jsonl"), root.join("exchanges.jsonl"));
    let mock = Mockserve::start(
        root,
        &[
            "--spec",
            &shown(&api),
            "--webhooks",
            &shown(&webhooks),
            "--webhook-log",
            &shown(&deliveries),
            "--exchange-log",
            &shown(&exchanges),
        ],
    )
    .unwrap();
    *application.mock.lock().unwrap() = Some(mock.port);

    // The application asks the provider's API for a payment. The mock's
    // answer fires the event, and the mock's start has fired the payout.
    let (status, body) = asked(
        mock.port,
        "POST /v1/payment_intents HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    );
    assert_eq!(
        (status, body.as_str()),
        (200, "{\"id\":\"pi_1\",\"status\":\"requires_confirmation\"}")
    );
    wait_until(|| application.taken().len() == 2);

    // The inbox is the control plane's: closed without the token.
    let (status, _) =
        asked(mock.port, management("GET", "/__mockforge/api/webhooks/deliveries", false));
    assert_eq!(status, 401);
    let (status, body) =
        asked(mock.port, management("GET", "/__mockforge/api/webhooks/deliveries", true));
    assert_eq!(status, 200, "{body}");
    let listed: Vec<Value> =
        serde_json::from_str(&body).unwrap_or_else(|error| panic!("{error}: {body}"));
    let mut held: Vec<(String, String, String)> = listed
        .iter()
        .map(|delivery| {
            (
                delivery["event"].as_str().unwrap().to_string(),
                delivery["outcome"].as_str().unwrap().to_string(),
                delivery["fired_by"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    held.sort();
    let mut both = vec![
        ("payout-paid".to_string(), "taken".to_string(), "start".to_string()),
        (
            "payment-intent-succeeded".to_string(),
            "taken".to_string(),
            "request".to_string(),
        ),
    ];
    both.sort();
    assert_eq!(held, both, "{body}");
    // The first sending goes again, as it was recorded.
    let (status, body) = asked(
        mock.port,
        management("POST", "/__mockforge/api/webhooks/deliveries/1/replay", true),
    );
    assert_eq!((status, body.as_str()), (202, "{\"replay_of\":1,\"sent\":\"now\"}"));
    // The application has taken the replay; the mock writes the sending down
    // once it has read the answer to it, and the judge reads what was written.
    wait_until(|| {
        fs::read_to_string(&deliveries)
            .map(|written| written.lines().count() == 3)
            .unwrap_or(false)
    });
    drop(mock);

    // Each was taken with a signature that holds.
    assert!(
        application.taken().iter().all(|(_, signed)| *signed),
        "{:?}",
        application.taken()
    );
    let (webhooks, deliveries, exchanges) =
        (shown(&webhooks), shown(&deliveries), shown(&exchanges));
    let (code, stdout, stderr) = run(&[
        "webhooks",
        "judge",
        "--webhooks",
        &webhooks,
        "--deliveries",
        &deliveries,
        "--exchanges",
        &exchanges,
    ]);
    assert_eq!((code, stderr.as_str()), (0, ""), "{stdout}");
    let lines: Vec<&str> = stdout.lines().collect();
    let said = |label: &str, id: &str, why: &str| format!("  {label:<11} {id:<26} {why}");
    assert_eq!(lines[0], "webhooks `stripe`: A shop's payments");
    assert_eq!(lines[1], format!("deliveries {deliveries}, with {exchanges}"));
    assert_eq!(lines[2], "events");
    let payment = lines[3]
        .strip_prefix(&said("taken", "payment-intent-succeeded", ""))
        .unwrap_or("");
    // Which exchange the reaction is depends on what else reached the mock first.
    assert!(
        payment.starts_with("attempt 1 answered 200; exchange ")
            && payment.contains(" asked for it ")
            && payment.ends_with(" after"),
        "{}",
        lines[3]
    );
    assert_eq!(lines[4], said("taken", "payout-paid", "attempt 1 answered 200"));
    assert_eq!(
        lines[5],
        "2 of 2 event(s) ended as the file expects: 2 taken; reacted: 1 of 1 named; 1 replay(s) left out"
    );
    assert_eq!(lines.len(), 6);

    // As one JSON document.
    let (code, judged) = document(&[
        "webhooks",
        "judge",
        "--webhooks",
        &webhooks,
        "--deliveries",
        &deliveries,
        "--exchanges",
        &exchanges,
        "--format",
        "json",
    ]);
    assert_eq!(code, 0);
    assert_eq!(
        (
            judged["kind"].as_str(),
            judged["webhooks"].as_str(),
            judged["deliveries"].as_str()
        ),
        (Some("mockforge-webhooks-judgement"), Some("stripe"), Some(deliveries.as_str()))
    );
    assert_eq!(judged["replays"], json!(1));
    let payment = &judged["events"][0];
    assert_eq!(
        (
            payment["outcome"].as_str(),
            payment["reacted"].clone(),
            payment["reaction"].as_u64().is_some(),
            payment["delivery"].as_u64().is_some(),
        ),
        (Some("taken"), json!(true), true, true)
    );
    assert_eq!(judged["events"][1]["outcome"], "taken");

    // The secret is nowhere in what was written.
    let written = fs::read_to_string(&deliveries).unwrap();
    assert!(!written.contains("whsec_demo"));
}

/// Three events sent as a forger would send them: with no signature, with
/// a secret that is not the file's, and signed for an hour before.
fn forged_events() -> Vec<Value> {
    [
        ("forged-unsigned", "evt_3", "none"),
        ("forged-another-secret", "evt_4", "another-secret"),
        ("forged-stale", "evt_5", "stale"),
    ]
    .into_iter()
    .map(|(id, event, signature)| {
        json!({
            "id": id,
            "body": { "id": event, "type": "payout.failed" },
            "on": { "after": "0s" },
            "signature": signature
        })
    })
    .collect()
}

#[test]
fn forged_sendings_are_refused_as_the_file_expects_and_the_judge_agrees() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    fs::write(root.join(".env"), "").unwrap();
    let webhooks = root.join("stripe.webhooks.json");
    let application = Application::start(&webhooks);
    let api = root.join("provider.json");
    fs::write(&api, provider_api().to_string()).unwrap();
    let mut file = webhooks_of(&format!("{}/webhooks/stripe", application.url));
    file["events"].as_array_mut().unwrap().extend(forged_events());
    fs::write(&webhooks, file.to_string()).unwrap();
    let (deliveries, exchanges) = (root.join("deliveries.jsonl"), root.join("exchanges.jsonl"));
    let mock = Mockserve::start(
        root,
        &[
            "--spec",
            &shown(&api),
            "--webhooks",
            &shown(&webhooks),
            "--webhook-log",
            &shown(&deliveries),
            "--exchange-log",
            &shown(&exchanges),
        ],
    )
    .unwrap();
    *application.mock.lock().unwrap() = Some(mock.port);

    // The payment is asked for, which fires its event. The mock's start
    // fired the other four.
    let _ = asked(
        mock.port,
        "POST /v1/payment_intents HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    );
    // Each forged sending is refused, so the provider sends it again until
    // the file's attempts are spent: three sendings of each.
    wait_until(|| {
        fs::read_to_string(&deliveries)
            .map(|written| written.lines().count() == 11)
            .unwrap_or(false)
    });
    drop(mock);

    // What the application saw: the two of the file taken with signatures
    // that hold, and each forged one refused three times. The stale one
    // holds, for the hour-old time it was made for, and is refused for that.
    // What the application wrote down is the body's id: `evt_1` the
    // payment, `evt_2` the payout, and `evt_3` to `evt_5` the forged ones.
    let taken = application.taken();
    let sendings = |id: &str| taken.iter().filter(|(seen, _)| seen == id).count();
    assert_eq!((sendings("evt_1"), sendings("evt_2")), (1, 1), "{taken:?}");
    for forged in ["evt_3", "evt_4", "evt_5"] {
        assert_eq!(sendings(forged), 3, "{taken:?}");
    }
    let holds = |id: &str| taken.iter().find(|(seen, _)| seen == id).map(|(_, signed)| *signed);
    assert_eq!(
        (holds("evt_1"), holds("evt_3"), holds("evt_4"), holds("evt_5")),
        (Some(true), Some(false), Some(false), Some(true)),
        "{taken:?}"
    );

    // The judge finds the run kept: every event ended as the file expects.
    let (webhooks, deliveries, exchanges) =
        (shown(&webhooks), shown(&deliveries), shown(&exchanges));
    let (code, stdout, stderr) = run(&[
        "webhooks",
        "judge",
        "--webhooks",
        &webhooks,
        "--deliveries",
        &deliveries,
        "--exchanges",
        &exchanges,
    ]);
    assert_eq!((code, stderr.as_str()), (0, ""), "{stdout}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 9, "{stdout}");
    assert_eq!(lines[2], "events");
    // Which exchange the reaction is depends on what else reached the mock first.
    assert!(
        lines[3].starts_with(
            "  taken       payment-intent-succeeded   attempt 1 answered 200; exchange "
        ) && lines[3].ends_with(" after"),
        "{stdout}"
    );
    assert_eq!(
        &lines[4..],
        [
            "  taken       payout-paid                attempt 1 answered 200",
            "  refused     forged-unsigned            3 attempt(s), answered 400, 400, 400",
            "  refused     forged-another-secret      3 attempt(s), answered 400, 400, 400",
            "  refused     forged-stale               3 attempt(s), answered 400, 400, 400",
            "5 of 5 event(s) ended as the file expects: 2 taken, 3 refused; reacted: 1 of 1 named",
        ]
    );

    // The log says how each sending was signed and what answered it.
    let written: Vec<Value> = fs::read_to_string(&deliveries)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let of = |event: &str| written.iter().filter(|line| line["event"] == event).collect::<Vec<_>>();
    let (unsigned, stale) = (of("forged-unsigned"), of("forged-stale"));
    assert_eq!((unsigned.len(), stale.len()), (3, 3));
    assert!(
        unsigned.iter().all(|line| line["signature"] == "none"
            && line["status"] == 400
            && line["headers"].get("stripe-signature").is_none()),
        "{unsigned:?}"
    );
    assert!(
        stale.iter().all(|line| line["signature"] == "stale" && line["status"] == 400),
        "{stale:?}"
    );
    assert!(!written.iter().any(|line| line.to_string().contains("whsec_")));

    // An application that took a forged sending fails the run: the same
    // log with the stale one's answers put to successes.
    let mut lax = String::new();
    for line in fs::read_to_string(&deliveries).unwrap().lines() {
        let mut line: Value = serde_json::from_str(line).unwrap();
        if line["event"] == "forged-stale" {
            line["status"] = json!(200);
            line["outcome"] = json!("taken");
        }
        lax.push_str(&line.to_string());
        lax.push('\n');
    }
    let lax_log = root.join("lax.jsonl");
    fs::write(&lax_log, lax).unwrap();
    let (code, stdout, stderr) = run(&[
        "webhooks",
        "judge",
        "--webhooks",
        &webhooks,
        "--deliveries",
        &shown(&lax_log),
    ]);
    assert_eq!((code, stderr.as_str()), (1, ""), "{stdout}");
    assert!(
        stdout.contains(
            "  taken       forged-stale               attempt 1 answered 200; the file expects it refused\n"
        ),
        "{stdout}"
    );
    assert!(
        stdout.ends_with("4 of 5 event(s) ended as the file expects: 3 taken, 2 refused\n")
            && stdout.contains("attempt 1 answered 200; no exchange log was given"),
        "{stdout}"
    );
}

#[test]
fn the_two_who_sign_with_a_key_pair_are_sent_as_their_providers_sign() {
    // For each: its two events, the title of its file, the public key its
    // starter's key gives, as the check names it, and the headers its
    // signature and its time are sent in.
    for (provider, events, title, public, headers) in [
        (
            "discord",
            ("application-authorized", "entitlement-create"),
            "An app's events",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            ("X-Signature-Ed25519", "X-Signature-Timestamp"),
        ),
        (
            "sendgrid",
            ("delivered", "deferred"),
            "A sending's events",
            "MFYwEAYHKoZIzj0CAQYFK4EEAAoDQgAEBRP1OVTkbkzFJHSqLWk20zbOvAotz4q2Jkx414p9ddxLrdTzqCmL873XPq2z16bbXWZfmUHaNqWDeQhhQN/I0Q==",
            (
                "X-Twilio-Email-Event-Webhook-Signature",
                "X-Twilio-Email-Event-Webhook-Timestamp",
            ),
        ),
    ] {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        fs::write(root.join(".env"), "").unwrap();
        let webhooks = root.join(format!("{provider}.webhooks.json"));
        let application = Application::start(&webhooks);
        let api = root.join("api.json");
        fs::write(&api, provider_api().to_string()).unwrap();

        // The file MockForge begins the provider's webhooks with, as it is
        // written, sent to the application, and an event signed with another
        // key beside.
        let (code, stdout, stderr) = run(&[
            "webhooks",
            "write",
            provider,
            "--output",
            &shown(&webhooks),
        ]);
        assert_eq!((code, stderr.as_str()), (0, ""), "{stdout}");
        let mut file: Value =
            serde_json::from_str(&fs::read_to_string(&webhooks).unwrap()).unwrap();
        assert_eq!(file["provider"], json!(provider));
        file["to"] = json!(format!("{}/webhooks/{provider}", application.url));
        file["events"].as_array_mut().unwrap().push(json!({
            "id": "forged-another-key",
            "body": { "forged": true },
            "on": { "after": "0s" },
            "signature": "another-secret",
            "expect": "refused"
        }));
        fs::write(&webhooks, file.to_string()).unwrap();
        let deliveries = root.join("deliveries.jsonl");
        let mock = Mockserve::start(
            root,
            &[
                "--spec",
                &shown(&api),
                "--webhooks",
                &shown(&webhooks),
                "--webhook-log",
                &shown(&deliveries),
            ],
        )
        .unwrap();
        // The two of the file are taken at once; the forged one is refused
        // and so sent three times.
        wait_until(|| {
            fs::read_to_string(&deliveries)
                .map(|written| written.lines().count() == 5)
                .unwrap_or(false)
        });
        drop(mock);

        // Each signature is held to the public key of the file's key: the
        // two of the file hold, and the one signed with another key does not.
        let taken = application.taken();
        let of = |id: &str| taken.iter().filter(|(seen, _)| seen == id).count();
        assert_eq!(
            (of(events.0), of(events.1), of("forged-another-key")),
            (1, 1, 3),
            "{provider}: {taken:?}"
        );
        let holds =
            |id: &str| taken.iter().find(|(seen, _)| seen == id).map(|(_, signed)| *signed);
        assert_eq!(
            (
                holds(events.0),
                holds(events.1),
                holds("forged-another-key")
            ),
            (Some(true), Some(true), Some(false)),
            "{provider}: {taken:?}"
        );

        let (code, stdout, stderr) = run(&[
            "webhooks",
            "judge",
            "--webhooks",
            &shown(&webhooks),
            "--deliveries",
            &shown(&deliveries),
        ]);
        assert_eq!((code, stderr.as_str()), (0, ""), "{stdout}");
        assert_eq!(
            stdout,
            format!(
                "webhooks `{provider}`: {title}\ndeliveries {}\nevents\n  {:<11} {:<26} attempt 1 answered 200\n  {:<11} {:<26} attempt 1 answered 200\n  {:<11} {:<26} 3 attempt(s), answered 400, 400, 400\n3 of 3 event(s) ended as the file expects: 2 taken, 1 refused\n",
                shown(&deliveries),
                "taken",
                events.0,
                "taken",
                events.1,
                "refused",
                "forged-another-key"
            )
        );
        // What was sent carried the provider's headers, and never the key.
        let written = fs::read_to_string(&deliveries).unwrap();
        for header in [headers.0, headers.1] {
            assert!(
                written.contains(&format!("\"{}\"", header.to_ascii_lowercase())),
                "{written}"
            );
        }
        assert!(!written.contains(file["secret"].as_str().unwrap()), "{written}");

        // The check names the public key the application checks with.
        let (code, checked) = document(&[
            "webhooks",
            "check",
            "--webhooks",
            &shown(&webhooks),
            "--format",
            "json",
        ]);
        assert_eq!(code, 0);
        assert_eq!(checked["public_key"], json!(public));
    }
}

#[test]
fn the_admin_server_serves_the_inbox_behind_its_access_check() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    fs::write(root.join(".env"), "").unwrap();
    let webhooks = root.join("stripe.webhooks.json");
    let application = Application::start(&webhooks);
    let api = root.join("provider.json");
    fs::write(&api, provider_api().to_string()).unwrap();
    fs::write(
        &webhooks,
        webhooks_of(&format!("{}/webhooks/stripe", application.url)).to_string(),
    )
    .unwrap();
    let deliveries = root.join("deliveries.jsonl");
    // The admin UI is asked for: without a configuration file it is off.
    let mock = Mockserve::start(
        root,
        &[
            "--spec",
            &shown(&api),
            "--webhooks",
            &shown(&webhooks),
            "--webhook-log",
            &shown(&deliveries),
            "--admin",
        ],
    )
    .unwrap();
    *application.mock.lock().unwrap() = Some(mock.port);
    // The admin UI's server has a listener of its own.
    wait_until(|| mock.admin_port().is_some());
    let admin = mock.admin_port().unwrap();
    let payouts = || application.taken().iter().filter(|(id, _)| id == "evt_2").count();

    // The inbox's paths are the mock's own there, and none answers without
    // a credential.
    let (status, body) = asked(
        admin,
        "GET /__mockforge/api/webhooks/events HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(status, 401, "{body}");
    let (status, body) = asked(
        admin,
        "POST /__mockforge/api/webhooks/events/payout-paid/send HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(status, 401, "{body}");
    wait_until(|| payouts() == 1);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(payouts(), 1, "a request without the credential sent one");

    // With the management credential, the events of the file are listed and
    // an event is sent now, to the application.
    let (status, body) = asked(admin, management("GET", "/__mockforge/api/webhooks/events", true));
    assert_eq!(status, 200, "{body}");
    let events: Vec<Value> =
        serde_json::from_str(&body).unwrap_or_else(|error| panic!("{error}: {body}"));
    assert_eq!(
        events.iter().map(|event| event["id"].as_str()).collect::<Vec<_>>(),
        [Some("payment-intent-succeeded"), Some("payout-paid")]
    );
    let (status, body) = asked(
        admin,
        management("POST", "/__mockforge/api/webhooks/events/payout-paid/send", true),
    );
    assert_eq!(
        (status, body.as_str()),
        (202, "{\"event\":\"payout-paid\",\"sent\":\"now\"}"),
        "{body}"
    );
    wait_until(|| payouts() == 2);

    // The sendings are listed there, and one is read by its number.
    wait_until(|| {
        asked(admin, management("GET", "/__mockforge/api/webhooks/deliveries", true))
            .1
            .contains("payout-paid")
    });
    let (status, body) =
        asked(admin, management("GET", "/__mockforge/api/webhooks/deliveries/1", true));
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"event\":\"payout-paid\""), "{body}");
}

#[test]
fn a_file_the_provider_cannot_send_from_stops_the_mock_before_it_listens() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    fs::write(root.join(".env"), "").unwrap();
    let bad = root.join("bad.webhooks.json");
    fs::write(
        &bad,
        json!({
            "kind": "mockforge-webhooks", "schema_version": 1, "id": "visa", "provider": "visa",
            "to": "http://127.0.0.1:1/webhooks", "secret": "s",
            "events": [{ "id": "paid", "body": {}, "on": { "after": "0s" } }]
        })
        .to_string(),
    )
    .unwrap();
    let error = Mockserve::start(root, &["--webhooks", &shown(&bad)]).err().unwrap();
    assert!(
        error.contains("--webhooks") && error.contains("no provider of the table"),
        "{error}"
    );
    // A log is for webhooks alone.
    let (code, _, stderr) = run(&["serve", "--no-config", "--webhook-log", "x.jsonl"]);
    assert_eq!(code, 2);
    assert!(stderr.contains("--webhooks"), "{stderr}");
}

#[test]
fn the_judge_refuses_what_it_cannot_read_and_names_what_was_not_taken() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let webhooks = root.join("stripe.webhooks.json");
    fs::write(
        &webhooks,
        json!({
            "kind": "mockforge-webhooks", "schema_version": 1, "id": "stripe", "provider": "stripe",
            "to": "http://127.0.0.1:1/webhooks", "secret": "whsec_demo",
            "events": [{ "id": "payout-paid", "body": { "id": "evt_2", "type": "payout.paid" }, "on": { "after": "0s" } }]
        })
        .to_string(),
    )
    .unwrap();
    let judge = |deliveries: &Path| {
        run(&[
            "webhooks",
            "judge",
            "--webhooks",
            &shown(&webhooks),
            "--deliveries",
            &shown(deliveries),
        ])
    };

    let missing = root.join("no-such.jsonl");
    let (code, stdout, stderr) = judge(&missing);
    assert_eq!((code, stdout.as_str()), (2, ""));
    assert!(stderr.contains("no-such.jsonl"), "{stderr}");

    let empty = root.join("empty.jsonl");
    fs::write(&empty, "").unwrap();
    let (code, _, stderr) = judge(&empty);
    assert_eq!(code, 2);
    assert!(stderr.contains("holds no sending"), "{stderr}");

    let broken = root.join("broken.jsonl");
    fs::write(&broken, "{\"seq\": 1}\n").unwrap();
    let (code, _, stderr) = judge(&broken);
    assert_eq!(code, 2);
    assert!(stderr.contains("broken.jsonl: line 1: not a delivery"), "{stderr}");

    // A sending the application refused, three times.
    let refused = root.join("refused.jsonl");
    let mut text = String::new();
    for (seq, status) in [(1_i64, Some(400)), (2, Some(400)), (3, None)] {
        text.push_str(
            &json!({
                "seq": seq, "at": format!("2026-11-28T12:00:0{seq}.000000Z"), "event": "payout-paid",
                "attempt": seq, "provider": "stripe", "method": "POST", "url": "http://127.0.0.1:1/webhooks",
                "headers": {}, "body": "{}", "status": status, "duration_ms": 2,
                "outcome": if status == Some(400) { "refused" } else { "unreachable" }, "fired_by": "start"
            })
            .to_string(),
        );
        text.push('\n');
    }
    fs::write(&refused, text).unwrap();
    let (code, stdout, stderr) = judge(&refused);
    assert_eq!((code, stderr.as_str()), (1, ""), "{stdout}");
    assert_eq!(
        stdout,
        format!(
            "webhooks `stripe`\ndeliveries {}\nevents\n  {:<11} {:<26} {}\n0 of 1 event(s) ended as the file expects: 0 taken\n",
            shown(&refused),
            "unreachable",
            "payout-paid",
            "3 attempt(s), answered 400, 400, nothing; the file expects it taken"
        )
    );
}

#[test]
fn the_judgement_is_given_as_junit_and_as_sarif_for_other_tools() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let webhooks = root.join("stripe.webhooks.json");
    fs::write(
        &webhooks,
        json!({
            "kind": "mockforge-webhooks", "schema_version": 1, "id": "stripe", "provider": "stripe",
            "to": "http://127.0.0.1:1/webhooks", "secret": "whsec_demo",
            "events": [
                { "id": "payout-paid", "body": { "id": "evt_2", "type": "payout.paid" }, "on": { "after": "0s" } },
                { "id": "forged-unsigned", "body": { "id": "evt_2", "type": "payout.paid" }, "on": { "after": "0s" },
                  "signature": "none" }
            ]
        })
        .to_string(),
    )
    .unwrap();
    // An application that took both: what the provider signed and what a
    // forger sent.
    let deliveries = root.join("deliveries.jsonl");
    let mut text = String::new();
    for (seq, event) in [(1_i64, "payout-paid"), (2, "forged-unsigned")] {
        text.push_str(
            &json!({
                "seq": seq, "at": format!("2026-11-28T12:00:0{seq}.000000Z"), "event": event,
                "attempt": 1, "provider": "stripe", "method": "POST", "url": "http://127.0.0.1:1/webhooks",
                "headers": {}, "body": "{}", "status": 200, "duration_ms": 2,
                "outcome": "taken", "fired_by": "start"
            })
            .to_string(),
        );
        text.push('\n');
    }
    fs::write(&deliveries, text).unwrap();
    let judge = |format: &str| {
        run(&[
            "webhooks",
            "judge",
            "--webhooks",
            &shown(&webhooks),
            "--deliveries",
            &shown(&deliveries),
            "--format",
            format,
        ])
    };
    // The exit code is the judge's, whatever the form.
    let last = "1 of 2 event(s) ended as the file expects: 2 taken\n";

    let (code, stdout, stderr) = judge("junit");
    assert_eq!((code, stderr.as_str()), (1, last), "{stdout}");
    assert!(
        stdout.starts_with(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <testsuites name=\"mockforge-webhooks\" tests=\"2\" failures=\"1\" errors=\"0\" skipped=\"0\">\n\
             \x20 <testsuite name=\"stripe\" tests=\"2\" failures=\"1\" errors=\"0\" skipped=\"0\">\n\
             \x20   <properties>\n\
             \x20     <property name=\"deliveries\" value=\""
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "<testcase classname=\"mockforge-webhooks.stripe.events\" name=\"forged-unsigned\">\n\
             \x20     <properties>\n\
             \x20       <property name=\"expect\" value=\"refused\"/>\n\
             \x20       <property name=\"outcome\" value=\"taken\"/>\n\
             \x20       <property name=\"attempts\" value=\"1\"/>\n\
             \x20     </properties>\n\
             \x20     <failure message=\"attempt 1 answered 200; the file expects it refused\" type=\"event-taken\"/>\n\
             \x20   </testcase>\n"
        ),
        "{stdout}"
    );
    assert!(stdout.ends_with("</testsuite>\n</testsuites>\n"), "{stdout}");

    let (code, stdout, stderr) = judge("sarif");
    assert_eq!((code, stderr.as_str()), (1, last), "{stdout}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    let run = &report["runs"][0];
    assert_eq!(run["tool"]["driver"]["name"], "mockforge-webhooks");
    assert_eq!(run["tool"]["driver"]["rules"][0]["id"], "event-taken");
    let results = run["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0]["ruleId"], "event-taken");
    assert_eq!(results[0]["level"], "error");
    assert_eq!(results[0]["properties"]["cwe"], "CWE-347");
    assert_eq!(
        results[0]["message"]["text"],
        "forged-unsigned: attempt 1 answered 200; the file expects it refused"
    );
    // Placed at the line of the delivery log where the forged event was taken.
    let place = &results[0]["locations"][0]["physicalLocation"];
    assert_eq!(place["region"]["startLine"], 2);
    assert_eq!(place["artifactLocation"]["uri"], shown(&deliveries).replace('\\', "/"));
    assert_eq!(run["properties"]["kept"], false);
}

/// A JSON-RPC request to the mock's MCP server, as the handshake era sends
/// one.
fn rpc(id: u64, method: &str, params: &str) -> Vec<u8> {
    let body = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#);
    format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// What a tool of the mock's MCP server answers: its text, and whether it is
/// an error.
fn tool(port: u16, id: u64, name: &str, arguments: &str) -> (String, bool) {
    let (status, body) = asked(
        port,
        rpc(id, "tools/call", &format!(r#"{{"name":"{name}","arguments":{arguments}}}"#)),
    );
    assert_eq!(status, 200, "{body}");
    let answer: Value =
        serde_json::from_str(&body).unwrap_or_else(|error| panic!("{error}: {body}"));
    (
        answer["result"]["content"][0]["text"].as_str().unwrap_or_default().to_string(),
        answer["result"]["isError"].as_bool().unwrap_or(false),
    )
}

#[test]
fn the_inbox_is_a_set_of_tools_of_the_mcp_server() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    fs::write(root.join(".env"), "").unwrap();
    let webhooks = root.join("stripe.webhooks.json");
    let application = Application::start(&webhooks);
    // Fired by nothing: an hour after the start, so that the tools send it.
    fs::write(
        &webhooks,
        json!({
            "kind": "mockforge-webhooks", "schema_version": 1, "id": "stripe", "provider": "stripe",
            "to": format!("{}/webhooks/stripe", application.url), "secret": "whsec_demo",
            "events": [{ "id": "payout-paid", "body": { "id": "evt_2", "type": "payout.paid" }, "on": { "after": "1h" } }]
        })
        .to_string(),
    )
    .unwrap();
    let mock = Mockserve::start(root, &["--webhooks", &shown(&webhooks), "--mcp-mock"]).unwrap();

    let (status, body) = asked(mock.port, rpc(1, "tools/list", "{}"));
    assert_eq!(status, 200, "{body}");
    let listed: Value = serde_json::from_str(&body).unwrap();
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    for tool in [
        "webhooks_list_deliveries",
        "webhooks_get_delivery",
        "webhooks_send_event",
        "webhooks_replay_delivery",
    ] {
        assert!(names.contains(&tool), "{names:?}");
    }

    assert_eq!(
        tool(mock.port, 2, "webhooks_list_deliveries", "{}"),
        ("nothing has been sent yet".to_string(), false)
    );
    assert!(tool(mock.port, 3, "webhooks_send_event", r#"{"event":"no-such"}"#).1);
    assert_eq!(
        tool(mock.port, 4, "webhooks_send_event", r#"{"event":"payout-paid"}"#),
        ("sent `payout-paid` now".to_string(), false)
    );
    wait_until(|| application.taken().len() == 1);
    let (text, is_error) = tool(mock.port, 5, "webhooks_list_deliveries", "{}");
    assert!(!is_error);
    assert!(
        text.starts_with("1  payout-paid  attempt 1  taken 200  fired by send  at ")
            && text.ends_with('\n')
            && text.lines().count() == 1,
        "{text}"
    );
    let (text, is_error) = tool(mock.port, 6, "webhooks_get_delivery", r#"{"seq":1}"#);
    assert!(!is_error);
    let shown: Value = serde_json::from_str(&text).unwrap();
    assert!(shown["headers"]["stripe-signature"].is_string(), "{text}");
    assert_eq!(
        tool(mock.port, 7, "webhooks_replay_delivery", r#"{"seq":1}"#),
        ("sent sending 1 again as it was recorded".to_string(), false)
    );
    wait_until(|| application.taken().len() == 2);

    // Each was taken with a signature that holds.
    assert!(
        application.taken().iter().all(|(_, signed)| *signed),
        "{:?}",
        application.taken()
    );
}

#[test]
fn the_check_says_whether_the_provider_can_send_from_a_file() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let webhooks = root.join("stripe.webhooks.json");
    let file = webhooks_of("http://127.0.0.1:4000/webhooks/stripe");
    fs::write(&webhooks, file.to_string()).unwrap();
    let spec = root.join("provider.json");
    fs::write(&spec, provider_api().to_string()).unwrap();
    let path = shown(&webhooks);
    let check = |spec: Option<&Path>| {
        let mut args = vec!["webhooks", "check", "--webhooks", &path];
        let shown_spec;
        if let Some(spec) = spec {
            shown_spec = shown(spec);
            args.extend(["--spec", &shown_spec]);
        }
        run(&args)
    };

    // With the API beside it: every event signs, and every operation named is declared.
    let (code, stdout, stderr) = check(Some(&spec));
    assert_eq!((code, stderr.as_str()), (0, ""), "{stdout}");
    assert_eq!(
        stdout,
        format!(
            "webhooks `stripe`: A shop's payments\n\
             provider  stripe, to http://127.0.0.1:4000/webhooks/stripe\n\
             events\n\
             \x20 {:<10} {:<26} `Stripe-Signature` holds; every operation it names is declared\n\
             \x20 {:<10} {:<26} `Stripe-Signature` holds; every operation it names is declared\n\
             2 of 2 event(s) can be sent as `stripe` signs them, with every operation named declared by the spec\n",
            "signed",
            "payment-intent-succeeded",
            "signed",
            "payout-paid"
        )
    );

    // Without the API, the file alone: the signature is checked, the operations are not.
    let (code, stdout, _) = check(None);
    assert_eq!(code, 0);
    assert!(stdout.lines().nth(3).unwrap().ends_with("`Stripe-Signature` holds"), "{stdout}");
    assert!(
        stdout.ends_with("2 of 2 event(s) can be sent as `stripe` signs them\n"),
        "{stdout}"
    );

    // A forged event is one the provider can send, as the file asks.
    let mut with_forged = file.clone();
    with_forged["events"].as_array_mut().unwrap().extend(forged_events());
    fs::write(&webhooks, with_forged.to_string()).unwrap();
    let (code, stdout, stderr) = check(Some(&spec));
    assert_eq!((code, stderr.as_str()), (0, ""), "{stdout}");
    assert_eq!(
        stdout.lines().skip(5).collect::<Vec<_>>(),
        [
            "  forged     forged-unsigned            sent with no signature, as the file asks; the file expects it refused; every operation it names is declared",
            "  forged     forged-another-secret      signed with a secret that is not the file's, as the file asks; the file expects it refused; every operation it names is declared",
            "  forged     forged-stale               signed for an hour before, as the file asks; the file expects it refused; every operation it names is declared",
            "5 of 5 event(s) can be sent as the file asks, 3 of them forged, with every operation named declared by the spec",
        ]
    );
    let (code, checked) = document(&[
        "webhooks",
        "check",
        "--webhooks",
        &path,
        "--spec",
        &shown(&spec),
        "--format",
        "json",
    ]);
    assert_eq!(code, 0);
    let unsigned = &checked["events"][2];
    assert_eq!(
        (
            unsigned["signature"].clone(),
            unsigned["header"].clone(),
            unsigned["signed"].clone(),
            unsigned["expected"].clone()
        ),
        (json!("none"), json!(null), json!(false), json!("refused"))
    );
    assert_eq!(checked["events"][0]["expected"], json!("taken"));
    fs::write(&webhooks, file.to_string()).unwrap();

    // An API without the operations the file names.
    let other = root.join("other.json");
    fs::write(
        &other,
        json!({ "openapi": "3.0.3", "info": { "title": "Another", "version": "1" }, "paths": {
            "/v1/payment_intents": { "post": { "responses": { "201": { "description": "made" } } } },
            "/v1/events": { "get": { "responses": { "200": { "description": "an event" } } } }
        } })
        .to_string(),
    )
    .unwrap();
    let (code, stdout, stderr) = check(Some(&other));
    assert_eq!((code, stderr.as_str()), (1, ""), "{stdout}");
    assert!(stdout.contains("`on.when` waits for 200, which `POST /v1/payment_intents` does not declare among its answers"), "{stdout}");
    assert!(
        stdout.contains("`reacts` names `GET /v1/events/evt_1`, which the spec does not declare"),
        "{stdout}"
    );
    // The payout names no operation, so the other API keeps it sendable.
    assert!(stdout.ends_with("1 of 2 event(s) can be sent as `stripe` signs them, with every operation named declared by the spec\n"), "{stdout}");

    // As one document.
    let (code, checked) = document(&[
        "webhooks",
        "check",
        "--webhooks",
        &shown(&webhooks),
        "--spec",
        &shown(&spec),
        "--format",
        "json",
    ]);
    assert_eq!(code, 0);
    assert_eq!(checked["kind"], json!("mockforge-webhooks-check"));
    assert_eq!(
        (
            checked["events"][0]["signed"].clone(),
            checked["events"][0]["header"].clone(),
            checked["events"][0]["declared"].clone()
        ),
        (json!(true), json!("Stripe-Signature"), json!([]))
    );

    // A file the mock cannot send from is refused before anything is checked.
    let bad = root.join("bad.webhooks.json");
    let mut broken = file.clone();
    broken["provider"] = json!("sendgrid");
    fs::write(&bad, broken.to_string()).unwrap();
    let (code, stdout, stderr) = run(&["webhooks", "check", "--webhooks", &shown(&bad)]);
    assert_eq!((code, stdout.as_str()), (2, ""));
    assert!(stderr.contains("an ECDSA key over secp256k1"), "{stderr}");
    let (code, _, stderr) = run(&[
        "webhooks",
        "check",
        "--webhooks",
        &shown(&root.join("no-such.json")),
    ]);
    assert_eq!(code, 2);
    assert!(stderr.contains("no-such.json"), "{stderr}");
}

#[test]
fn a_starter_is_written_for_each_provider_the_mock_can_send_as() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    for provider in [
        "clerk",
        "discord",
        "github",
        "lemon-squeezy",
        "paddle",
        "resend",
        "sendgrid",
        "shopify",
        "slack",
        "stripe",
        "svix",
        "twilio",
    ] {
        let file = root.join(format!("{provider}.webhooks.json"));
        let (code, stdout, stderr) =
            run(&["webhooks", "write", provider, "--output", &shown(&file)]);
        assert_eq!((code, stderr.as_str()), (0, ""), "{stdout}");
        assert!(stdout.starts_with(&format!("wrote {}\n  provider  {provider}, to http://127.0.0.1:4000/webhooks/{provider}\n  events    ", shown(&file))), "{stdout}");
        // What was written is a file the mock can send from.
        let (code, _, stderr) = run(&["webhooks", "check", "--webhooks", &shown(&file)]);
        assert_eq!((code, stderr.as_str()), (0, ""), "{provider}");
    }

    // Discord and SendGrid sign with a key pair: the check names the public
    // key the application checks with.
    for (provider, public) in [
        ("discord", "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"),
        ("sendgrid", "MFYwEAYHKoZIzj0CAQYFK4EEAAoDQgAEBRP1OVTkbkzFJHSqLWk20zbOvAotz4q2Jkx414p9ddxLrdTzqCmL873XPq2z16bbXWZfmUHaNqWDeQhhQN/I0Q=="),
    ] {
        let file = root.join(format!("{provider}.webhooks.json"));
        let (code, checked) = document(&[
            "webhooks",
            "check",
            "--webhooks",
            &shown(&file),
            "--format",
            "json",
        ]);
        assert_eq!(code, 0);
        assert_eq!(checked["public_key"], json!(public));
        let (code, stdout, stderr) = run(&["webhooks", "check", "--webhooks", &shown(&file)]);
        assert_eq!((code, stderr.as_str()), (0, ""), "{stdout}");
        assert!(
            stdout.contains(&format!("\npublic key  {public}\n")),
            "{stdout}"
        );
    }

    // Stripe's in full, written again to see the whole of what it says.
    let file = root.join("stripe.webhooks.json");
    fs::remove_file(&file).unwrap();
    let (code, stdout, stderr) = run(&["webhooks", "write", "stripe", "--output", &shown(&file)]);
    assert_eq!((code, stderr.as_str()), (0, ""));
    assert_eq!(
        stdout,
        format!(
            "wrote {file}\n  provider  stripe, to http://127.0.0.1:4000/webhooks/stripe\n  events    payment-intent-succeeded, setup-intent-created\nnext: set `to` to the application's endpoint, then serve it with `mockforge serve --spec provider.json --webhooks {file} --webhook-log deliveries.jsonl`\n",
            file = shown(&file)
        )
    );
    let written = fs::read_to_string(&file).unwrap();
    assert!(written.contains("\"type\": \"payment_intent.succeeded\""));
    // A file that is there is not replaced.
    let (code, stdout, stderr) = run(&["webhooks", "write", "stripe", "--output", &shown(&file)]);
    assert_eq!((code, stdout.as_str()), (2, ""));
    assert!(stderr.contains("is there already"), "{stderr}");

    // Any other name is no provider.
    let (code, _, stderr) = run(&[
        "webhooks",
        "write",
        "visa",
        "--output",
        &shown(&root.join("visa.json")),
    ]);
    assert_eq!(code, 2);
    assert!(stderr.contains("`visa` is no provider a file can be begun for; the providers are clerk, discord, github, lemon-squeezy"), "{stderr}");
}
