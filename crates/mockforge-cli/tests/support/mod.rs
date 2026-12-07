//! What the tests of the command's end-to-end runs share: what they need to
//! start the real `mockforge serve`, and servers that answer as a script.

#![allow(dead_code)]
// The support is compiled into every test binary of the crate, and into the
// command's own tests, and no one of them uses all of it.

use std::path::Path;
use std::process::Command;

/// Take everything of the machine's own from a command's environment: no
/// environment file, no other configuration, and a temporary directory of
/// its own. Windows needs its system root to open a socket, so that is kept:
/// without it the server stopped before it listened. It looks for its
/// temporary directory in `TEMP` and `TMP`, where other systems read
/// `TMPDIR`, so all three name the directory of the test.
pub fn isolated<'a>(command: &'a mut Command, tmpdir: &Path) -> &'a mut Command {
    command.env_clear();
    for name in ["SystemRoot", "WINDIR", "SystemDrive"] {
        if let Ok(value) = std::env::var(name) {
            command.env(name, value);
        }
    }
    command.env("TMPDIR", tmpdir).env("TEMP", tmpdir).env("TMP", tmpdir)
}

/// A server for a test: it takes one connection for each of `answers`, writes
/// that answer as it is, and keeps every request it was sent, head and body.
pub struct Scripted {
    /// Where it listens, `http://127.0.0.1:<port>`, with no slash after.
    url: String,
    /// Every request it took, whole: the head and the body.
    asked: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl Scripted {
    /// Start one with `answers`: what to write for each connection, in order.
    /// A connection past the last answer is left waiting, and the server
    /// stops with the last.
    pub fn start(answers: Vec<String>) -> Self {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port for the server");
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = asked.clone();
        std::thread::spawn(move || {
            for answer in answers {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut bytes = Vec::new();
                let mut buffer = [0_u8; 4096];
                let (mut head, mut body) = (String::new(), 0_usize);
                // Read until the head and the body it names are in.
                while head.is_empty() || bytes.len() < head.len() + 4 + body {
                    let Ok(read) = stream.read(&mut buffer) else {
                        break;
                    };
                    if read == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buffer[..read]);
                    if head.is_empty() {
                        if let Some(at) = bytes.windows(4).position(|window| window == b"\r\n\r\n")
                        {
                            head = String::from_utf8_lossy(&bytes[..at]).to_string();
                            body = head
                                .lines()
                                .find_map(|line| {
                                    let (name, value) = line.split_once(':')?;
                                    name.eq_ignore_ascii_case("content-length")
                                        .then(|| value.trim().parse::<usize>().ok())?
                                })
                                .unwrap_or(0);
                        }
                    }
                }
                record.lock().unwrap().push(String::from_utf8_lossy(&bytes).to_string());
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        Self { url, asked }
    }

    /// Where it listens, `http://127.0.0.1:<port>`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Every request it took, once for each: the whole of it, head and body.
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    /// An answer as a server writes it: a status, headers and a body.
    pub fn answer(status: u16, headers: &[(&str, &str)], body: &str) -> String {
        let reason = match status {
            200 => "OK",
            302 => "Found",
            _ => "Answer",
        };
        let mut answer = format!("HTTP/1.1 {status} {reason}\r\n");
        for (name, value) in headers {
            answer.push_str(&format!("{name}: {value}\r\n"));
        }
        answer.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ));
        answer
    }
}

/// A model that answers as a script, for a test that runs the probe: an
/// OpenAI-compatible server on a port of its own, which gives the next of
/// `replies` to each request it is asked and keeps what it was asked.
pub struct ScriptedModel {
    server: Scripted,
}

impl ScriptedModel {
    /// Start one with `replies`: the text of each reply, in order. A request
    /// past the last reply is left waiting, and the server stops with the
    /// last.
    pub fn start(replies: Vec<String>) -> Self {
        let answers = replies
            .iter()
            .map(|reply| {
                Scripted::answer(
                    200,
                    &[("Content-Type", "application/json")],
                    &Self::completion(reply),
                )
            })
            .collect();
        Self {
            server: Scripted::start(answers),
        }
    }

    /// What an OpenAI-compatible server answers for one reply: the reply as
    /// the content of the message.
    pub fn completion(reply: &str) -> String {
        serde_json::json!({
            "choices": [{ "message": { "role": "assistant", "content": reply } }]
        })
        .to_string()
    }

    /// Where the probe is told to ask, as `--base-url` takes it.
    pub fn base_url(&self) -> String {
        format!("{}/v1/chat/completions", self.server.url())
    }

    /// What the model was asked, once for each request it answered: the
    /// whole of it, head and body.
    pub fn asked(&self) -> Vec<String> {
        self.server.asked()
    }
}
