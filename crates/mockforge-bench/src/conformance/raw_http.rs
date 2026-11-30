//! Minimal HTTP/1.1 client that puts exactly the requested bytes on the wire.
//!
//! reqwest and hyper normalize requests: header names are lowercased,
//! repeats of one name are grouped, the request target must be a valid
//! `http::Uri` (no bytes above 0x7F), and a default `Accept`/`User-Agent`
//! set may be added. WAF and parser testing needs the opposite, so custom
//! checks that ask for ordered or repeated headers, or for raw bytes in the
//! request target (#1767), are sent through this client instead.
//!
//! It sends only the headers it is given, plus `Host` and `Content-Length`
//! when they are absent. It does not follow redirects, does not use proxies,
//! and does not reuse connections.

use crate::ssrf::{self, Policy};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

/// What to send. `target` is the request target exactly as it goes on the
/// request line (origin-form: path and query).
pub struct RawRequest<'a> {
    pub method: &'a str,
    pub target: &'a [u8],
    pub headers: &'a [(String, String)],
    pub body: &'a [u8],
}

/// A parsed response.
#[derive(Debug)]
pub struct RawResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Transport options.
#[derive(Clone, Copy, Default)]
pub struct RawOptions {
    pub skip_tls_verify: bool,
    pub guard: Option<Policy>,
}

/// A failure with a coarse kind matching the native executor's
/// network-event kinds (`connect`, `timeout`, `tls`, `request`, `body`).
#[derive(Debug)]
pub struct RawError {
    pub kind: &'static str,
    pub message: String,
}

impl RawError {
    pub fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

const TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Serialize the request head and body into the exact bytes sent.
pub fn build_request_bytes(req: &RawRequest<'_>, host_header: &str) -> Vec<u8> {
    let has = |name: &str| req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
    let mut out = Vec::with_capacity(256 + req.body.len());
    out.extend_from_slice(req.method.as_bytes());
    out.push(b' ');
    out.extend_from_slice(req.target);
    out.extend_from_slice(b" HTTP/1.1\r\n");
    for (name, value) in req.headers {
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    if !has("host") {
        out.extend_from_slice(format!("Host: {host_header}\r\n").as_bytes());
    }
    let wants_length = !req.body.is_empty()
        || matches!(req.method.to_ascii_uppercase().as_str(), "POST" | "PUT" | "PATCH");
    if wants_length && !has("content-length") && !has("transfer-encoding") {
        out.extend_from_slice(format!("Content-Length: {}\r\n", req.body.len()).as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(req.body);
    out
}

/// Send `req` to the origin of `base` and read the response.
pub async fn send(
    base: &url::Url,
    req: &RawRequest<'_>,
    opts: RawOptions,
) -> Result<RawResponse, RawError> {
    match tokio::time::timeout(TOTAL_TIMEOUT, send_inner(base, req, opts)).await {
        Ok(r) => r,
        Err(_) => Err(RawError::new("timeout", "request timed out after 30s")),
    }
}

async fn send_inner(
    base: &url::Url,
    req: &RawRequest<'_>,
    opts: RawOptions,
) -> Result<RawResponse, RawError> {
    let scheme = base.scheme();
    let host = base
        .host_str()
        .ok_or_else(|| RawError::new("request", "target URL has no host"))?;
    let host_for_dial = host.trim_start_matches('[').trim_end_matches(']');
    let port = base
        .port_or_known_default()
        .ok_or_else(|| RawError::new("request", "target URL has no port"))?;
    let tls = match scheme {
        "http" => false,
        "https" => true,
        other => return Err(RawError::new("request", format!("unsupported scheme '{other}'"))),
    };
    if let Some(policy) = opts.guard {
        ssrf::check_url(base, policy).map_err(|e| RawError::new("connect", e.to_string()))?;
    }
    let host_header = match base.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    };

    let addrs = ssrf::resolve_checked(host_for_dial, port, opts.guard)
        .await
        .map_err(|e| RawError::new("connect", e.to_string()))?;
    let mut last_err = None;
    let mut tcp = None;
    for addr in addrs {
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(s)) => {
                tcp = Some(s);
                break;
            }
            Ok(Err(e)) => last_err = Some(e.to_string()),
            Err(_) => last_err = Some("connect timed out".to_string()),
        }
    }
    let tcp = tcp.ok_or_else(|| {
        RawError::new("connect", last_err.unwrap_or_else(|| "no address to connect to".into()))
    })?;
    let _ = tcp.set_nodelay(true);

    let mut stream: Box<dyn Stream> = if tls {
        let config = tls_config(opts.skip_tls_verify)?;
        let name = rustls::pki_types::ServerName::try_from(host_for_dial.to_string())
            .map_err(|e| RawError::new("tls", format!("invalid server name: {e}")))?;
        let tls_stream = tokio_rustls::TlsConnector::from(Arc::new(config))
            .connect(name, tcp)
            .await
            .map_err(|e| RawError::new("tls", e.to_string()))?;
        Box::new(tls_stream)
    } else {
        Box::new(tcp)
    };

    let bytes = build_request_bytes(req, &host_header);
    stream
        .write_all(&bytes)
        .await
        .map_err(|e| RawError::new("request", e.to_string()))?;
    stream.flush().await.map_err(|e| RawError::new("request", e.to_string()))?;

    read_response(&mut stream, req.method).await
}

fn tls_config(skip_verify: bool) -> Result<rustls::ClientConfig, RawError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| RawError::new("tls", e.to_string()))?;
    if skip_verify {
        Ok(builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify(provider)))
            .with_no_client_auth())
    } else {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Ok(builder.with_root_certificates(roots).with_no_client_auth())
    }
}

/// Certificate verifier for `--skip-tls-verify`: accepts any certificate.
#[derive(Debug)]
struct NoVerify(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

async fn read_response(
    stream: &mut Box<dyn Stream>,
    method: &str,
) -> Result<RawResponse, RawError> {
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let head_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos;
        }
        let mut chunk = [0u8; 4096];
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| RawError::new("body", format!("reading response head: {e}")))?;
        if n == 0 {
            return Err(RawError::new(
                "body",
                if buf.is_empty() {
                    "connection closed before any response (the server or a WAF dropped the request)"
                        .to_string()
                } else {
                    "connection closed in the middle of the response head".to_string()
                },
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| RawError::new("body", format!("malformed status line: {status_line:?}")))?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };

    let mut rest = buf[head_end + 4..].to_vec();
    let no_body = method.eq_ignore_ascii_case("HEAD")
        || status == 204
        || status == 304
        || (100..200).contains(&status);
    let body = if no_body {
        Vec::new()
    } else if header("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        read_chunked(stream, &mut rest).await?
    } else if let Some(len) = header("content-length").and_then(|v| v.parse::<usize>().ok()) {
        while rest.len() < len {
            let mut chunk = [0u8; 8192];
            let n = stream
                .read(&mut chunk)
                .await
                .map_err(|e| RawError::new("body", e.to_string()))?;
            if n == 0 {
                break;
            }
            rest.extend_from_slice(&chunk[..n]);
        }
        rest.truncate(len);
        rest
    } else {
        // No framing: the body runs to end of stream.
        loop {
            let mut chunk = [0u8; 8192];
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => rest.extend_from_slice(&chunk[..n]),
            }
        }
        rest
    };
    Ok(RawResponse {
        status,
        headers,
        body,
    })
}

async fn read_chunked(
    stream: &mut Box<dyn Stream>,
    pending: &mut Vec<u8>,
) -> Result<Vec<u8>, RawError> {
    let mut body = Vec::new();
    loop {
        let line = read_line(stream, pending).await?;
        let size_str = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| RawError::new("body", format!("bad chunk size {size_str:?}")))?;
        if size == 0 {
            // Trailers until blank line.
            loop {
                if read_line(stream, pending).await?.is_empty() {
                    return Ok(body);
                }
            }
        }
        while pending.len() < size + 2 {
            let mut chunk = [0u8; 8192];
            let n = stream
                .read(&mut chunk)
                .await
                .map_err(|e| RawError::new("body", e.to_string()))?;
            if n == 0 {
                return Err(RawError::new("body", "connection closed inside a chunked body"));
            }
            pending.extend_from_slice(&chunk[..n]);
        }
        body.extend_from_slice(&pending[..size]);
        pending.drain(..size + 2);
    }
}

async fn read_line(
    stream: &mut Box<dyn Stream>,
    pending: &mut Vec<u8>,
) -> Result<String, RawError> {
    loop {
        if let Some(pos) = find_subslice(pending, b"\r\n") {
            let line = String::from_utf8_lossy(&pending[..pos]).into_owned();
            pending.drain(..pos + 2);
            return Ok(line);
        }
        let mut chunk = [0u8; 4096];
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| RawError::new("body", e.to_string()))?;
        if n == 0 {
            return Err(RawError::new("body", "connection closed inside a chunked body"));
        }
        pending.extend_from_slice(&chunk[..n]);
    }
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_bytes_keep_header_order_repeats_and_case() {
        let headers = vec![
            ("X-B".to_string(), "1".to_string()),
            ("Content-Type".to_string(), "a/b".to_string()),
            ("x-b".to_string(), "2".to_string()),
            ("content-type".to_string(), "c/d".to_string()),
        ];
        let req = RawRequest {
            method: "POST",
            target: b"/p?q=\xe9",
            headers: &headers,
            body: b"xyz",
        };
        let got = build_request_bytes(&req, "h:1");
        assert_eq!(
            got,
            b"POST /p?q=\xe9 HTTP/1.1\r\nX-B: 1\r\nContent-Type: a/b\r\nx-b: 2\r\ncontent-type: c/d\r\nHost: h:1\r\nContent-Length: 3\r\n\r\nxyz"
                .to_vec()
        );
    }

    #[test]
    fn explicit_host_and_length_are_not_duplicated() {
        let headers = vec![
            ("host".to_string(), "custom".to_string()),
            ("Content-Length".to_string(), "3".to_string()),
        ];
        let req = RawRequest {
            method: "DELETE",
            target: b"/",
            headers: &headers,
            body: b"abc",
        };
        let got = String::from_utf8(build_request_bytes(&req, "h")).unwrap();
        assert_eq!(got.matches("ost:").count(), 1);
        assert_eq!(got.to_lowercase().matches("content-length").count(), 1);
    }
}
