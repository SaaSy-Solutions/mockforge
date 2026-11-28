//! The mock a range command starts: a process of its own, serving a pack's
//! API with the exchange log on, on a port it is given and says.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How long the mock is given to listen.
const START_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the mock is given to stop before it is killed. A Windows
/// process cannot be asked to stop, so there is nothing to wait for there.
#[cfg(unix)]
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// The mock serving the pack's API, as a process of its own: it is stopped
/// by being ended, and nothing it loaded is left in this process.
pub(crate) struct Mock {
    child: Child,
    /// The port its HTTP listener was given.
    pub(crate) port: u16,
}

impl Mock {
    /// Start the mock on `api`, writing every exchange to `log`, with `directory`
    /// as its working directory, and `extra` as what more `serve` is given.
    pub(crate) fn start(
        api: &Path,
        log: &Path,
        directory: &Path,
        extra: &[&str],
    ) -> Result<Self, String> {
        let binary = std::env::current_exe()
            .map_err(|error| format!("this program's own path could not be read: {error}"))?;
        let mut command = Command::new(binary);
        command
            .args(["serve", "--no-config", "--spec"])
            .arg(api)
            .arg("--exchange-log")
            .arg(log)
            .args([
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
            .current_dir(directory)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // A process group of its own, so that the whole tree can be stopped.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("the mock could not be started: {error}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "the mock's output is not captured".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "the mock's error output is not captured".to_string())?;
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // What the mock prints is read to the end and let go of, so that
            // its pipe never fills: a mock whose pipe is full stops serving.
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(port) = line
                    .split("HTTP server listening on http://localhost:")
                    .nth(1)
                    .and_then(|rest| rest.trim().parse::<u16>().ok())
                {
                    let _ = sent.send(Ok(port));
                }
            }
            let mut error = String::new();
            let _ = BufReader::new(stderr).read_to_string(&mut error);
            let _ = sent.send(Err(error));
        });
        let port = match received.recv_timeout(START_TIMEOUT) {
            Ok(Ok(port)) => port,
            Ok(Err(error)) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("the mock stopped before it listened: {error}"));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the mock did not listen within two minutes".to_string());
            }
        };
        Ok(Self { child, port })
    }

    /// Stop the mock. Where a process can be asked to end, it is asked and
    /// given a moment to. One that is still there, and any process on
    /// Windows, where there is no asking, is killed.
    pub(crate) fn stop(mut self) {
        #[cfg(unix)]
        {
            let _ = Command::new("kill").args(["-TERM", &self.child.id().to_string()]).status();
            let until = Instant::now() + STOP_TIMEOUT;
            loop {
                match self.child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < until => {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    _ => break,
                }
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A file's text, or why it cannot be read.
pub(crate) fn read_file(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
}
