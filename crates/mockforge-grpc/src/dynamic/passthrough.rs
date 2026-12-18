//! Passthrough of calls that are not mocked to a real gRPC service.
//!
//! Nothing here reads a message. The path, the metadata and the bytes of a call
//! go to the target as they arrived, and the status, the metadata and the bytes
//! of its answer come back as they were sent. So every kind of call goes
//! through, streams and compression included, and a stream is answered while
//! it is still open.

use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use http_body::Frame;
use tower::{Service, ServiceExt};
use tracing::{debug, warn};

use super::router;

/// How long to wait for the target's connection before a call is answered with
/// `UNAVAILABLE`.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The gRPC status code of a call the client gave up on.
const CANCELLED: u16 = 1;

/// The gRPC status code of an answer that carries none.
const UNKNOWN: u16 = 2;

/// The gRPC status code of a call that could not reach the target.
const UNAVAILABLE: u16 = 14;

/// Headers that describe one connection, which the target's connection replaces.
const HOP_HEADERS: [&str; 9] = [
    "connection",
    "content-length",
    "host",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// The connection to the real service, to which calls to methods that are not
/// mocked are sent.
///
/// The connection is made on the first call and made again when it drops, so a
/// target that is down costs nothing at startup: each call that cannot reach it
/// is answered with `UNAVAILABLE`.
#[derive(Clone, Debug)]
pub struct Passthrough {
    /// The target as it was configured
    target: String,
    channel: tonic::transport::Channel,
}

impl Passthrough {
    /// Prepare a connection to `target`, an address such as `http://localhost:50051`.
    ///
    /// Nothing is sent to the target yet: the connection is made on the first
    /// call. It is prepared here, though, so this must be called from within a
    /// Tokio runtime.
    ///
    /// # Errors
    ///
    /// The target is empty, does not start with `http://` or `https://`, or is
    /// an `https://` address for which TLS could not be set up.
    pub fn new(target: &str) -> Result<Self, String> {
        let target = target.trim();
        if target.is_empty() {
            return Err("the gRPC passthrough target is empty".to_string());
        }
        let mut endpoint =
            tonic::transport::Endpoint::from_shared(target.to_string()).map_err(|error| {
                format!("the gRPC passthrough target '{target}' is not an address: {error}")
            })?;
        endpoint = endpoint.connect_timeout(CONNECT_TIMEOUT);
        let secure = match endpoint.uri().scheme() {
            Some(scheme) if *scheme == http::uri::Scheme::HTTPS => true,
            Some(scheme) if *scheme == http::uri::Scheme::HTTP => false,
            _ => {
                return Err(format!(
                    "the gRPC passthrough target '{target}' is not an address: it starts with http:// or https://"
                ));
            }
        };
        if secure {
            endpoint = endpoint
                .tls_config(tonic::transport::ClientTlsConfig::new().with_enabled_roots())
                .map_err(|error| {
                    format!("the gRPC passthrough target '{target}' needs TLS, which could not be set up: {error}")
                })?;
        }
        Ok(Self {
            target: target.to_string(),
            channel: endpoint.connect_lazy(),
        })
    }

    /// The target as it was configured.
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Send one call to the target as it arrived and return its answer as it
    /// was sent.
    ///
    /// The call is written to the request log, marked as proxied, when its
    /// answer ends or the client gives up on it.
    pub async fn forward(
        &self,
        request: axum::extract::Request,
        service: &str,
        method: &str,
    ) -> axum::response::Response {
        let call = Call {
            service: service.to_string(),
            method: method.to_string(),
            started: Instant::now(),
            request_size: Arc::new(AtomicU64::new(0)),
        };
        let upstream = match upstream_request(request, Arc::clone(&call.request_size)) {
            Ok(upstream) => upstream,
            Err(status) => return router::create_grpc_error_response(status),
        };

        let mut channel = self.channel.clone();
        let answered = match channel.ready().await {
            Ok(ready) => ready.call(upstream).await,
            Err(error) => Err(error),
        };
        let (parts, body) = match answered {
            Ok(response) => response.into_parts(),
            Err(error) => {
                warn!(
                    "gRPC passthrough: {}/{} could not reach {}: {}",
                    service, method, self.target, error
                );
                let message = format!(
                    "Not mocked, and the passthrough target '{}' could not be reached: {}",
                    self.target, error
                );
                self.log(&call, UNAVAILABLE, Some(message.clone()), 0);
                return router::create_grpc_error_response(tonic::Status::unavailable(message));
            }
        };
        debug!(
            "gRPC passthrough: {}/{} answered by {} with HTTP {}",
            service, method, self.target, parts.status
        );

        let body = Logged {
            inner: body,
            response_size: 0,
            header_status: read_status(&parts.headers),
            passthrough: self.clone(),
            call: Some(call),
        };
        axum::response::Response::from_parts(parts, axum::body::Body::new(body))
    }

    /// Write a forwarded call to the request log, marked as proxied.
    fn log(&self, call: &Call, status: u16, message: Option<String>, response_size: u64) {
        let error_message = (status != 0)
            .then(|| message.unwrap_or_default())
            .filter(|message| !message.is_empty());
        let mut entry = mockforge_core::create_grpc_log_entry(
            &call.service,
            &call.method,
            status,
            call.started.elapsed().as_millis() as u64,
            None,
            call.request_size.load(Ordering::Relaxed),
            response_size,
            error_message,
        );
        entry.metadata.insert("proxied".to_string(), "true".to_string());
        entry.metadata.insert("passthrough_target".to_string(), self.target.clone());
        // The end of an answer is reached from the body of a response, where
        // nothing can be awaited. A runtime that is already down has no logger.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(mockforge_core::log_request_global(entry));
        }
    }
}

/// One forwarded call, from the moment it arrives until its answer ends.
struct Call {
    service: String,
    method: String,
    /// When the call arrived
    started: Instant,
    /// The bytes of the call sent to the target so far
    request_size: Arc<AtomicU64>,
}

/// Turn the call as it arrived into the same call to the target.
///
/// The bytes of the call are counted in `request_size` as they pass.
fn upstream_request(
    request: axum::extract::Request,
    request_size: Arc<AtomicU64>,
) -> Result<http::Request<tonic::body::Body>, tonic::Status> {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path_and_query().map(|path| path.as_str()).unwrap_or("/");
    let uri = http::Uri::builder().path_and_query(path).build().map_err(|error| {
        tonic::Status::invalid_argument(format!("The path of the call is not valid: {error}"))
    })?;
    let mut headers = parts.headers;
    for name in HOP_HEADERS {
        headers.remove(name);
    }
    headers.insert("te", http::HeaderValue::from_static("trailers"));

    let mut upstream = http::Request::new(tonic::body::Body::new(Counted {
        inner: body,
        sent: request_size,
    }));
    *upstream.method_mut() = http::Method::POST;
    *upstream.version_mut() = http::Version::HTTP_2;
    *upstream.uri_mut() = uri;
    *upstream.headers_mut() = headers;
    Ok(upstream)
}

/// Read the status and the message of an answer from one of its sets of
/// metadata headers. An answer that carries none is given `UNKNOWN`.
fn read_status(metadata: &http::HeaderMap) -> (u16, Option<String>) {
    let status = metadata
        .get("grpc-status")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u16>().ok())
        .unwrap_or(UNKNOWN);
    let message = metadata
        .get("grpc-message")
        .and_then(|value| value.to_str().ok())
        .map(decode_message)
        .filter(|message| !message.is_empty());
    (status, message)
}

/// The number of the gRPC status code of a `Status`.
fn code_of(status: &tonic::Status) -> u16 {
    u16::try_from(status.code() as i32).unwrap_or(UNKNOWN)
}

/// Turn a `grpc-message` as it travels into the text it says: a byte outside
/// the printable range of ASCII travels as `%` and two hex digits.
fn decode_message(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = bytes.get(index..index + 3).and_then(|part| {
            (part.len() == 3 && part[0] == b'%').then(|| {
                let high = (part[1] as char).to_digit(16);
                let low = (part[2] as char).to_digit(16);
                match (high, low) {
                    (Some(high), Some(low)) => Some((high * 16 + low) as u8),
                    _ => None,
                }
            })?
        });
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                index += 3;
            }
            None => {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// The answer of the target: counted, and written to the request log when it
/// ends. An answer the client gives up on is written as `CANCELLED` when it is
/// dropped.
struct Logged {
    inner: tonic::body::Body,
    /// The bytes sent to the client so far
    response_size: u64,
    /// The status in the metadata headers of the answer, for an answer that
    /// carries its status there
    header_status: (u16, Option<String>),
    passthrough: Passthrough,
    /// The call, until it has been written to the request log
    call: Option<Call>,
}

impl Logged {
    /// Write the call to the request log, the first time only.
    fn finish(&mut self, status: u16, message: Option<String>) {
        if let Some(call) = self.call.take() {
            self.passthrough.log(&call, status, message, self.response_size);
        }
    }
}

impl http_body::Body for Logged {
    type Data = Bytes;
    type Error = tonic::Status;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    this.response_size += data.len() as u64;
                }
                if let Some(trailers) = frame.trailers_ref() {
                    let (status, message) = read_status(trailers);
                    this.finish(status, message);
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(error))) => {
                // The answer broke off. Its status is the one the client would
                // have read, had this error reached it as a status.
                this.finish(code_of(&error), Some(error.message().to_string()));
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => {
                let (status, message) = this.header_status.clone();
                this.finish(status, message);
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for Logged {
    fn drop(&mut self) {
        // The answer ended without its status reaching the client, which gave
        // up on the call, or the connection was closed under it.
        self.finish(CANCELLED, None);
    }
}

/// The call as it arrived, counted.
struct Counted {
    inner: axum::body::Body,
    sent: Arc<AtomicU64>,
}

impl http_body::Body for Counted {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    this.sent.fetch_add(data.len() as u64, Ordering::Relaxed);
                }
                Poll::Ready(Some(Ok(frame)))
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(headers: &[(&'static str, &str)]) -> axum::extract::Request {
        let mut request = axum::extract::Request::new(axum::body::Body::empty());
        for (name, value) in headers {
            request
                .headers_mut()
                .insert(*name, http::HeaderValue::from_str(value).expect("a valid header value"));
        }
        request
    }

    // Preparing the connection takes a runtime, as the server that holds it does.
    #[tokio::test]
    async fn a_target_is_an_http_or_https_address() {
        assert_eq!(
            Passthrough::new("http://localhost:50051").unwrap().target(),
            "http://localhost:50051"
        );
        assert_eq!(
            Passthrough::new(" http://localhost:50051 ").unwrap().target(),
            "http://localhost:50051"
        );
        assert_eq!(Passthrough::new("").unwrap_err(), "the gRPC passthrough target is empty");
        assert_eq!(Passthrough::new("   ").unwrap_err(), "the gRPC passthrough target is empty");

        let refused = Passthrough::new("localhost:50051").unwrap_err();
        assert_eq!(
            refused,
            "the gRPC passthrough target 'localhost:50051' is not an address: it starts with http:// or https://"
        );
        let refused = Passthrough::new("ftp://localhost:50051").unwrap_err();
        assert_eq!(
            refused,
            "the gRPC passthrough target 'ftp://localhost:50051' is not an address: it starts with http:// or https://"
        );
        // An `http://` address with no host is refused by the parser of addresses, with a message of its own.
        let refused = Passthrough::new("http://").unwrap_err();
        assert!(
            refused.starts_with("the gRPC passthrough target 'http://' is not an address"),
            "{refused}"
        );
    }

    #[test]
    fn the_call_reaches_the_target_with_its_metadata_and_without_the_headers_of_the_connection() {
        let size = Arc::new(AtomicU64::new(0));
        let mut call = request(&[
            ("content-type", "application/grpc"),
            ("te", "trailers"),
            ("host", "mockforge:50051"),
            ("content-length", "12"),
            ("grpc-timeout", "250m"),
            ("authorization", "Bearer token"),
            ("x-tenant-bin", "AAAA"),
            ("keep-alive", "timeout=5"),
        ]);
        *call.uri_mut() = http::Uri::from_static("/demo.Service/Method?api=trace");
        let upstream = upstream_request(call, Arc::clone(&size)).expect("the path is valid");

        assert_eq!(upstream.method(), http::Method::POST);
        assert_eq!(upstream.version(), http::Version::HTTP_2);
        assert_eq!(
            upstream.uri().path_and_query().map(|path| path.as_str()),
            Some("/demo.Service/Method?api=trace")
        );
        let headers = upstream.headers();
        assert_eq!(headers.get("te").unwrap(), "trailers");
        assert_eq!(headers.get("content-type").unwrap(), "application/grpc");
        assert_eq!(headers.get("grpc-timeout").unwrap(), "250m");
        assert_eq!(headers.get("authorization").unwrap(), "Bearer token");
        assert_eq!(headers.get("x-tenant-bin").unwrap(), "AAAA");
        for name in [
            "host",
            "content-length",
            "keep-alive",
            "connection",
            "transfer-encoding",
        ] {
            assert!(headers.get(name).is_none(), "{name} was forwarded");
        }
    }

    #[test]
    fn the_status_is_read_from_the_metadata_that_carries_it() {
        let mut trailers = http::HeaderMap::new();
        trailers.insert("grpc-status", http::HeaderValue::from_static("5"));
        trailers.insert("grpc-message", http::HeaderValue::from_static("no%20such%20order"));
        assert_eq!(read_status(&trailers), (5, Some("no such order".to_string())));

        let mut headers = http::HeaderMap::new();
        headers.insert("grpc-status", http::HeaderValue::from_static("0"));
        assert_eq!(read_status(&headers), (0, None));

        assert_eq!(read_status(&http::HeaderMap::new()), (UNKNOWN, None));
        let mut other = http::HeaderMap::new();
        other.insert("grpc-status", http::HeaderValue::from_static("not-a-code"));
        assert_eq!(read_status(&other), (UNKNOWN, None));
    }

    #[test]
    fn a_status_gives_the_number_of_its_code() {
        assert_eq!(code_of(&tonic::Status::ok("fine")), 0);
        assert_eq!(code_of(&tonic::Status::not_found("no one")), 5);
        assert_eq!(code_of(&tonic::Status::unavailable("down")), UNAVAILABLE);
    }

    #[test]
    fn a_message_travels_as_it_was_written() {
        assert_eq!(decode_message("plain"), "plain");
        assert_eq!(decode_message("a%20b%3Fc"), "a b?c");
        assert_eq!(decode_message("%E2%82%AC"), "€");
        // What is not an escape is left as it is.
        assert_eq!(decode_message("100%"), "100%");
        assert_eq!(decode_message("100%zz"), "100%zz");
        assert_eq!(decode_message("%2"), "%2");
    }
}
