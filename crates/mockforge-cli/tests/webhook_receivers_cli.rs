//! The mock as an application that receives a provider's webhooks, against
//! the real `mockforge serve`: an operation's `x-mockforge-verify-webhook`
//! extension, the application's own setting that turns the checking on, and
//! the exchange log that writes a refusal down.

mod support;
use assert_cmd::prelude::*;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use mockforge_contracts::webhook_signatures::{headers, Delivery, Provider};

const SPEC: &str = r#"{ "openapi": "3.0.3", "info": { "title": "Acme webhook receiver", "version": "1" },
  "paths": {
    "/webhooks/stripe": { "post": {
      "summary": "An event from Stripe",
      "requestBody": { "required": false, "content": { "application/json": { "schema": { "type": "object" } } } },
      "responses": { "200": { "description": "ok",
        "content": { "application/json": { "example": { "received": true, "event": "charge.captured" } } } } },
      "x-mockforge-verify-webhook": {
        "provider": "stripe", "secret": "whsec_5f8e2c91d7a4", "verify": false,
        "switches": [
          { "method": "POST", "path": "/webhooks/settings", "at": "/verify_signatures" },
          { "method": "POST", "path": "/webhooks/settings/reset", "to": false }
        ]
      }
    } },
    "/webhooks/settings": { "post": {
      "summary": "Change the receiver's settings",
      "responses": { "200": { "description": "ok",
        "content": { "application/json": { "example": { "saved": true } } } } }
    } },
    "/webhooks/settings/reset": { "post": {
      "summary": "Reset the receiver's settings to their defaults",
      "responses": { "200": { "description": "ok",
        "content": { "application/json": { "example": { "reset": true } } } } }
    } }
  } }"#;
const SECRET: &str = "whsec_5f8e2c91d7a4";
const EVENT: &str = r#"{"type":"charge.captured"}"#;

/// The real `mockforge serve`, with `spec.json` served from a directory of
/// its own and every exchange written to `exchanges.jsonl` there. It is
/// stopped when dropped.
struct Server {
    /// The server's directory, kept alive for as long as it runs.
    _directory: tempfile::TempDir,
    child: Child,
    /// The port its HTTP listener was given.
    port: u16,
    /// Where the exchange log is.
    log: std::path::PathBuf,
    /// What it printed before it said it listens.
    startup: String,
}

impl Server {
    /// Start the server on `spec`, or say what it printed when it stopped
    /// instead.
    fn start(spec: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        // Nothing of the machine's own is found: no environment file, no other
        // configuration.
        fs::write(directory.path().join(".env"), "").unwrap();
        fs::write(directory.path().join("spec.json"), spec).unwrap();
        let spec = directory.path().join("spec.json").display().to_string();
        let log = directory.path().join("exchanges.jsonl");
        let mut command = Command::cargo_bin("mockforge").unwrap();
        support::isolated(&mut command, directory.path())
            .current_dir(directory.path())
            .args([
                "serve",
                "--no-config",
                "--spec",
                spec.as_str(),
                "--exchange-log",
                &log.display().to_string(),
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
            ]);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        // What the server prints is read to the end and let go of: a server
        // whose pipe fills up stops serving.
        std::thread::spawn(move || {
            let mut startup = String::new();
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let port = line
                    .split("HTTP server listening on http://localhost:")
                    .nth(1)
                    .and_then(|rest| rest.trim().parse::<u16>().ok());
                if let Some(port) = port {
                    let _ = ready_tx.send(Ok((port, startup)));
                    startup = String::new();
                } else {
                    startup.push_str(&line);
                    startup.push('\n');
                }
            }
            let mut error = startup;
            let _ = BufReader::new(stderr).read_to_string(&mut error);
            let _ = ready_tx.send(Err(error));
        });
        let (port, startup) = match ready_rx.recv_timeout(Duration::from_secs(120)) {
            Ok(Ok(ready)) => ready,
            Ok(Err(error)) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the server stopped instead of listening:\n{error}");
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the server did not listen within two minutes");
            }
        };
        Self {
            log,
            startup,
            _directory: directory,
            child,
            port,
        }
    }

    /// What the server answered to a request: the status and the body when it
    /// is JSON.
    fn ask(
        &self,
        method: &str,
        target: &str,
        signed: &[(String, String)],
        body: &str,
    ) -> (u16, serde_json::Value) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let mut request = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        );
        for (name, value) in signed {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        if !body.is_empty() {
            request.push_str("Content-Type: application/json\r\n");
        }
        request.push_str("\r\n");
        request.push_str(body);
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
        let status = head
            .split("\r\n")
            .next()
            .and_then(|first| first.split(' ').nth(1))
            .and_then(|status| status.parse::<u16>().ok())
            .unwrap_or_else(|| panic!("no status line in: {response}"));
        let json = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
        (status, json)
    }

    /// The statuses the exchange log holds for the `count` requests to
    /// `target`, waiting a moment for what is still being written.
    fn statuses(&self, target: &str, count: usize) -> Vec<u16> {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let written: Vec<u16> = fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .filter(|exchange| exchange["path"] == target)
                .filter_map(|exchange| exchange["status"].as_u64())
                .map(|status| status as u16)
                .collect();
            if written.len() >= count || Instant::now() > until {
                return written;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The headers a provider sends for `body` signed with `secret`, signed now.
fn signed(provider: Provider, secret: &str, body: &str) -> Vec<(String, String)> {
    let delivery = Delivery::now(body.as_bytes());
    headers(provider, secret, &delivery)
        .unwrap()
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect()
}

#[test]
fn while_the_setting_is_off_an_event_with_no_signature_is_taken() {
    let server = Server::start(SPEC);
    assert_eq!(
        server.ask("POST", "/webhooks/stripe", &[], EVENT),
        (200, serde_json::json!({ "received": true, "event": "charge.captured" }))
    );
}

#[test]
fn the_setting_turns_the_checking_on_and_the_refusal_is_written_down() {
    let server = Server::start(SPEC);
    let taken = serde_json::json!({ "received": true, "event": "charge.captured" });
    assert_eq!(server.ask("POST", "/webhooks/stripe", &[], EVENT), (200, taken.clone()));

    // The application's own API turns the checking on.
    assert_eq!(
        server.ask("POST", "/webhooks/settings", &[], r#"{"verify_signatures": true}"#),
        (200, serde_json::json!({ "saved": true }))
    );
    let refused = serde_json::json!({
        "error": "webhook signature could not be verified",
        "why": "unsigned"
    });
    assert_eq!(server.ask("POST", "/webhooks/stripe", &[], EVENT), (401, refused));
    // Signed by another, and then by Stripe itself.
    assert_eq!(
        server
            .ask(
                "POST",
                "/webhooks/stripe",
                &signed(Provider::Stripe, "whsec_another", EVENT),
                EVENT
            )
            .0,
        401
    );
    assert_eq!(
        server.ask("POST", "/webhooks/stripe", &signed(Provider::Stripe, SECRET, EVENT), EVENT),
        (200, taken)
    );

    // Every request was written down, the refusals with their status: the
    // judge of a run sees what the mock refused.
    assert_eq!(server.statuses("/webhooks/stripe", 4), [200, 401, 401, 200]);

    // A reset sets the setting back, and the event is taken again.
    assert_eq!(
        server.ask("POST", "/webhooks/settings/reset", &[], "{}"),
        (200, serde_json::json!({ "reset": true }))
    );
    assert_eq!(server.ask("POST", "/webhooks/stripe", &[], EVENT).0, 200);
}

#[test]
fn a_receiver_that_cannot_be_served_is_said_and_nothing_is_checked() {
    let mut document: serde_json::Value = serde_json::from_str(SPEC).unwrap();
    document["paths"]["/webhooks/stripe"]["post"]["x-mockforge-verify-webhook"]["provider"] =
        serde_json::json!("nobody");
    let server = Server::start(&document.to_string());
    assert!(
        server.startup.contains("Webhook events are not checked")
            && server.startup.contains("`POST /webhooks/stripe` names a receiver that"),
        "the server did not say what is wrong with the receiver:\n{}",
        server.startup
    );
    // The mock serves without the checking, as it did before the extension.
    assert_eq!(server.ask("POST", "/webhooks/stripe", &[], EVENT).0, 200);
}
