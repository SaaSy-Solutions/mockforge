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
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

/// `Transfer-Encoding: chunked` framing for a raw request (#79).
#[derive(Debug, Clone, Copy)]
pub struct RawChunked<'a> {
    /// Bytes per chunk. The last chunk may be shorter.
    pub size: usize,
    /// Pause between chunks, in milliseconds. 0 sends them back to back.
    pub delay_ms: u64,
    /// Chunk extension written after every chunk size, without the `;`.
    pub extension: &'a str,
    /// Header fields sent after the final zero chunk.
    pub trailers: &'a [(String, String)],
}

/// What to send. `target` is the request target exactly as it goes on the
/// request line (origin-form: path and query).
pub struct RawRequest<'a> {
    pub method: &'a str,
    pub target: &'a [u8],
    pub headers: &'a [(String, String)],
    pub body: &'a [u8],
    /// Send `body` in chunked framing instead of with `Content-Length`.
    pub chunked: Option<RawChunked<'a>>,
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
    let mut out = build_request_head(req, host_header);
    match req.chunked {
        Some(c) => out.extend(encode_chunked(req.body, &c)),
        None => out.extend_from_slice(req.body),
    }
    out
}

/// The request head, up to and including the blank line that ends it.
fn build_request_head(req: &RawRequest<'_>, host_header: &str) -> Vec<u8> {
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
    let wants_length = req.chunked.is_none()
        && (!req.body.is_empty()
            || matches!(req.method.to_ascii_uppercase().as_str(), "POST" | "PUT" | "PATCH"));
    if wants_length && !has("content-length") && !has("transfer-encoding") {
        out.extend_from_slice(format!("Content-Length: {}\r\n", req.body.len()).as_bytes());
    }
    if let Some(c) = req.chunked {
        if !has("transfer-encoding") {
            out.extend_from_slice(b"Transfer-Encoding: chunked\r\n");
        }
        if !c.trailers.is_empty() && !has("trailer") {
            let names: Vec<&str> = c.trailers.iter().map(|(k, _)| k.as_str()).collect();
            out.extend_from_slice(format!("Trailer: {}\r\n", names.join(", ")).as_bytes());
        }
    }
    out.extend_from_slice(b"\r\n");
    out
}

/// One chunk on the wire: `<hex size>[;extension] CRLF <data> CRLF`.
fn push_frame(out: &mut Vec<u8>, data: &[u8], c: &RawChunked<'_>) {
    out.extend_from_slice(format!("{:x}", data.len()).as_bytes());
    if !c.extension.is_empty() {
        out.push(b';');
        out.extend_from_slice(c.extension.as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(data);
    out.extend_from_slice(b"\r\n");
}

/// The end of a chunked body: the zero chunk (`0[;extension] CRLF`, with no
/// data and so no second CRLF), the trailer fields and a blank line.
fn push_last(out: &mut Vec<u8>, c: &RawChunked<'_>) {
    out.extend_from_slice(b"0");
    if !c.extension.is_empty() {
        out.push(b';');
        out.extend_from_slice(c.extension.as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    for (name, value) in c.trailers {
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
}

/// The body in chunked framing: every chunk, the final zero chunk, then the
/// trailer fields and a blank line. An empty body is just the zero chunk.
pub fn encode_chunked(body: &[u8], c: &RawChunked<'_>) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + (body.len() / c.size.max(1) + 2) * 12 + 8);
    for piece in body.chunks(c.size.max(1)) {
        push_frame(&mut out, piece, c);
    }
    push_last(&mut out, c);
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
        let tls_stream = tokio_rustls::TlsConnector::from(config)
            .connect(name, tcp)
            .await
            .map_err(|e| RawError::new("tls", e.to_string()))?;
        Box::new(tls_stream)
    } else {
        Box::new(tcp)
    };

    match req.chunked {
        // Paced: one write per chunk with a pause after each, so a WAF sees
        // a body that arrives over time instead of all at once.
        Some(c) if c.delay_ms > 0 => {
            let head = build_request_head(req, &host_header);
            stream
                .write_all(&head)
                .await
                .map_err(|e| RawError::new("request", e.to_string()))?;
            let pieces: Vec<&[u8]> = req.body.chunks(c.size.max(1)).collect();
            for (i, piece) in pieces.iter().enumerate() {
                let mut frame = Vec::new();
                push_frame(&mut frame, piece, &c);
                stream
                    .write_all(&frame)
                    .await
                    .map_err(|e| RawError::new("request", e.to_string()))?;
                if i + 1 < pieces.len() {
                    tokio::time::sleep(Duration::from_millis(c.delay_ms)).await;
                }
            }
            let mut last = Vec::new();
            push_last(&mut last, &c);
            stream
                .write_all(&last)
                .await
                .map_err(|e| RawError::new("request", e.to_string()))?;
        }
        _ => {
            let bytes = build_request_bytes(req, &host_header);
            stream
                .write_all(&bytes)
                .await
                .map_err(|e| RawError::new("request", e.to_string()))?;
        }
    }
    stream.flush().await.map_err(|e| RawError::new("request", e.to_string()))?;

    read_response(&mut stream, req.method, Limits::default()).await
}

/// The two client configs are built once per process: building one parses
/// the whole webpki root store, which is wasted work on every request. Each
/// request still opens its own TCP and TLS connection (no reuse, so a WAF sees
/// every check as a fresh client); only the configuration is shared.
fn tls_config(skip_verify: bool) -> Result<Arc<rustls::ClientConfig>, RawError> {
    static VERIFIED: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
    static UNVERIFIED: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
    let cell = if skip_verify { &UNVERIFIED } else { &VERIFIED };
    cell.get_or_init(|| build_tls_config(skip_verify).map(Arc::new))
        .clone()
        .map_err(|e| RawError::new("tls", e))
}

fn build_tls_config(skip_verify: bool) -> Result<rustls::ClientConfig, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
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

    // Not checked either: checking the handshake signature parses the
    // certificate, and webpki rejects some that `--insecure` must accept, such
    // as the X.509 v1 self-signed certificates many appliances and WAF images
    // ship ("UnsupportedCertVersion"). The reqwest path accepted those while
    // this one failed every `raw_path` / header-list check (#79).
    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    // Not checked either: checking the handshake signature parses the
    // certificate, and webpki rejects some that `--insecure` must accept, such
    // as the X.509 v1 self-signed certificates many appliances and WAF images
    // ship ("UnsupportedCertVersion"). The reqwest path accepted those while
    // this one failed every `raw_path` / header-list check (#79).
    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Size limits for a response read from an untrusted server.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Status line plus headers.
    pub head: usize,
    /// Body bytes, after chunk decoding.
    pub body: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            head: 64 * 1024,
            body: 16 * 1024 * 1024,
        }
    }
}

/// Buffered reader that searches only the bytes it has not scanned yet.
struct Conn<'a, R> {
    r: &'a mut R,
    buf: Vec<u8>,
    scanned: usize,
    /// Total bytes handed to the terminator search, kept so a test can prove
    /// the search is linear in the data read, not quadratic.
    searched: usize,
}

impl<R: AsyncRead + Unpin> Conn<'_, R> {
    /// Read more bytes; `Ok(0)` at end of stream.
    async fn fill(&mut self) -> Result<usize, RawError> {
        let mut chunk = [0u8; 8192];
        let n = self
            .r
            .read(&mut chunk)
            .await
            .map_err(|e| RawError::new("body", e.to_string()))?;
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(n)
    }

    /// Remove and return everything before the next `needle`, consuming the
    /// needle. Fails past `cap` bytes without one, or at end of stream.
    async fn take_until(
        &mut self,
        needle: &[u8],
        cap: usize,
        what: &str,
    ) -> Result<Vec<u8>, RawError> {
        loop {
            let from = self.scanned.saturating_sub(needle.len() - 1);
            self.searched += self.buf.len() - from;
            if let Some(pos) = find_subslice(&self.buf[from..], needle).map(|p| p + from) {
                let out = self.buf[..pos].to_vec();
                self.buf.drain(..pos + needle.len());
                self.scanned = 0;
                return Ok(out);
            }
            self.scanned = self.buf.len();
            if self.buf.len() > cap {
                return Err(RawError::new("body", format!("{what} larger than {cap} bytes")));
            }
            if self.fill().await? == 0 {
                return Err(RawError::new(
                    "body",
                    if self.buf.is_empty() {
                        format!("connection closed before the {what} (the server or a WAF dropped the request)")
                    } else {
                        format!("connection closed in the middle of the {what}")
                    },
                ));
            }
        }
    }

    /// Take exactly `n` bytes.
    async fn take_exact(&mut self, n: usize) -> Result<Vec<u8>, RawError> {
        while self.buf.len() < n {
            if self.fill().await? == 0 {
                return Err(RawError::new("body", "connection closed inside the body"));
            }
        }
        let out = self.buf[..n].to_vec();
        self.buf.drain(..n);
        self.scanned = 0;
        Ok(out)
    }
}

/// Read one response, skipping interim 1xx responses (100, 103, ...).
pub async fn read_response<R: AsyncRead + Unpin>(
    r: &mut R,
    method: &str,
    limits: Limits,
) -> Result<RawResponse, RawError> {
    let mut conn = Conn {
        r,
        buf: Vec::with_capacity(4096),
        scanned: 0,
        searched: 0,
    };
    let (status, headers) = loop {
        let head = conn.take_until(b"\r\n\r\n", limits.head, "response head").await?;
        let head = String::from_utf8_lossy(&head).into_owned();
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or("");
        let status: u16 =
            status_line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or_else(
                || RawError::new("body", format!("malformed status line: {status_line:?}")),
            )?;
        // 101 switches protocols and has no final response to wait for.
        if (100..200).contains(&status) && status != 101 {
            continue;
        }
        let headers: Vec<(String, String)> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect();
        break (status, headers);
    };
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };

    let no_body = method.eq_ignore_ascii_case("HEAD")
        || status == 204
        || status == 304
        || (100..200).contains(&status);
    let body = if no_body {
        Vec::new()
    } else if header("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        read_chunked(&mut conn, limits).await?
    } else if let Some(len) = header("content-length").and_then(|v| v.parse::<usize>().ok()) {
        if len > limits.body {
            return Err(RawError::new(
                "body",
                format!("response body of {len} bytes exceeds the {} byte limit", limits.body),
            ));
        }
        conn.take_exact(len).await?
    } else {
        // No framing: the body runs to end of stream, up to the limit.
        loop {
            if conn.buf.len() > limits.body {
                return Err(RawError::new(
                    "body",
                    format!("response body exceeds the {} byte limit", limits.body),
                ));
            }
            // A read error here is not an end of stream: a body cut off by a
            // reset must not look like a complete one.
            if conn.fill().await? == 0 {
                break;
            }
        }
        std::mem::take(&mut conn.buf)
    };
    Ok(RawResponse {
        status,
        headers,
        body,
    })
}

async fn read_chunked<R: AsyncRead + Unpin>(
    conn: &mut Conn<'_, R>,
    limits: Limits,
) -> Result<Vec<u8>, RawError> {
    let mut body = Vec::new();
    loop {
        let line = conn.take_until(b"\r\n", 4096, "chunk size line").await?;
        let line = String::from_utf8_lossy(&line).into_owned();
        let size_str = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| RawError::new("body", format!("bad chunk size {size_str:?}")))?;
        if size == 0 {
            // Trailers until a blank line.
            loop {
                let t = conn.take_until(b"\r\n", 4096, "chunk trailer").await?;
                if t.is_empty() {
                    return Ok(body);
                }
            }
        }
        let total = body.len().checked_add(size);
        if total.is_none_or(|t| t > limits.body) {
            return Err(RawError::new(
                "body",
                format!("chunked response body exceeds the {} byte limit", limits.body),
            ));
        }
        // `size` is at most the body limit here, so `size + 2` cannot overflow.
        let chunk = conn.take_exact(size + 2).await?;
        body.extend_from_slice(&chunk[..size]);
    }
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    // #79: with `--insecure`, the raw client (raw_path / header lists) still
    // parsed the server certificate to check the handshake signature, and
    // webpki refuses X.509 v1 certificates, the kind `openssl x509 -req`
    // makes and many WAF images serve. Every such check failed with
    // "UnsupportedCertVersion" while the reqwest path accepted the server.
    #[tokio::test]
    async fn insecure_raw_request_accepts_a_v1_certificate() {
        use rustls::pki_types::pem::PemObject as _;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let dir = tempfile::tempdir().unwrap();
        let (key, csr, crt) =
            (dir.path().join("k.pem"), dir.path().join("c.csr"), dir.path().join("c.pem"));
        let openssl = |args: &[&str]| {
            std::process::Command::new("openssl")
                .args(args)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        let p = |x: &std::path::PathBuf| x.to_str().unwrap().to_string();
        let made = openssl(&["genrsa", "-out", &p(&key), "2048"])
            && openssl(&[
                "req",
                "-new",
                "-key",
                &p(&key),
                "-subj",
                "/CN=waf.test",
                "-out",
                &p(&csr),
            ])
            && openssl(&[
                "x509",
                "-req",
                "-in",
                &p(&csr),
                "-signkey",
                &p(&key),
                "-days",
                "2",
                "-out",
                &p(&crt),
            ]);
        if !made {
            eprintln!("skipping: the openssl command is not available");
            return;
        }
        let certs = vec![rustls::pki_types::CertificateDer::from_pem_file(&crt).unwrap()];
        let key = rustls::pki_types::PrivateKeyDer::from_pem_file(&key).unwrap();
        // `with_single_cert` parses the certificate (and refuses v1), so serve
        // it through a resolver that hands it out as is.
        #[derive(Debug)]
        struct Fixed(Arc<rustls::sign::CertifiedKey>);
        impl rustls::server::ResolvesServerCert for Fixed {
            fn resolve(
                &self,
                _hello: rustls::server::ClientHello<'_>,
            ) -> Option<Arc<rustls::sign::CertifiedKey>> {
                Some(self.0.clone())
            }
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let signing_key = provider.key_provider.load_private_key(key).unwrap();
        let certified = Arc::new(rustls::sign::CertifiedKey::new(certs, signing_key));
        let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(Fixed(certified)));
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut tls = acceptor.accept(tcp).await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = tls.read(&mut buf).await;
            let _ = tls
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
            let _ = tls.shutdown().await;
        });

        let base = url::Url::parse(&format!("https://127.0.0.1:{port}")).unwrap();
        let req = RawRequest {
            method: "GET",
            target: b"/waf-fp/encoding?sep=\xc0\xaf",
            headers: &[],
            body: b"",
            chunked: None,
        };
        let opts = RawOptions {
            skip_tls_verify: true,
            guard: None,
        };
        let resp = send(&base, &req, opts).await.expect("insecure request to a v1-cert server");
        assert_eq!(resp.status, 200);
    }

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
            chunked: None,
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
            chunked: None,
        };
        let got = String::from_utf8(build_request_bytes(&req, "h")).unwrap();
        assert_eq!(got.matches("ost:").count(), 1);
        assert_eq!(got.to_lowercase().matches("content-length").count(), 1);
    }

    #[test]
    fn chunked_request_carries_no_length_and_frames_the_body() {
        let headers = vec![("X-Waf-Fp-Case".to_string(), "c".to_string())];
        let trailers = vec![("X-Sum".to_string(), "7".to_string())];
        let req = RawRequest {
            method: "POST",
            target: b"/c",
            headers: &headers,
            body: b"abcdefg",
            chunked: Some(RawChunked {
                size: 3,
                delay_ms: 0,
                extension: "n=1",
                trailers: &trailers,
            }),
        };
        assert_eq!(
            build_request_bytes(&req, "h"),
            b"POST /c HTTP/1.1\r\nX-Waf-Fp-Case: c\r\nHost: h\r\nTransfer-Encoding: chunked\r\nTrailer: X-Sum\r\n\r\n3;n=1\r\nabc\r\n3;n=1\r\ndef\r\n1;n=1\r\ng\r\n0;n=1\r\nX-Sum: 7\r\n\r\n".to_vec()
        );
    }

    #[test]
    fn chunked_request_without_extension_or_trailers() {
        let plain = RawChunked {
            size: 1024,
            delay_ms: 0,
            extension: "",
            trailers: &[],
        };
        let req = RawRequest {
            method: "PUT",
            target: b"/c",
            headers: &[],
            body: b"ab",
            chunked: Some(plain),
        };
        assert_eq!(
            build_request_bytes(&req, "h"),
            b"PUT /c HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n0\r\n\r\n"
                .to_vec()
        );
        // An empty body is only the terminating chunk.
        let req = RawRequest {
            method: "POST",
            target: b"/c",
            headers: &[],
            body: b"",
            chunked: Some(RawChunked { size: 1, ..plain }),
        };
        assert_eq!(
            build_request_bytes(&req, "h"),
            b"POST /c HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_vec()
        );
        // A header written in the YAML is not repeated.
        let headers = vec![("Transfer-Encoding".to_string(), "chunked".to_string())];
        let req = RawRequest {
            method: "POST",
            target: b"/c",
            headers: &headers,
            body: b"ab",
            chunked: Some(plain),
        };
        let got = String::from_utf8(build_request_bytes(&req, "h")).unwrap();
        assert_eq!(got.to_lowercase().matches("transfer-encoding").count(), 1);
    }

    async fn parse(wire: &[u8], method: &str, limits: Limits) -> Result<RawResponse, RawError> {
        let mut r = wire;
        read_response(&mut r, method, limits).await
    }

    #[tokio::test]
    async fn chunk_size_that_would_overflow_is_an_error_not_a_panic() {
        let wire = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\nx";
        let err = parse(wire, "GET", Limits::default()).await.unwrap_err();
        assert!(err.message.contains("limit"), "{}", err.message);
        let wire = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nfffffffffffffffe\r\nx";
        assert!(parse(wire, "GET", Limits::default()).await.is_err());
    }

    #[tokio::test]
    async fn chunked_bodies_decode_and_are_capped() {
        let ok = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;ext=1\r\nde\r\n0\r\nX: y\r\n\r\n";
        assert_eq!(parse(ok, "GET", Limits::default()).await.unwrap().body, b"abcde");
        let small = Limits {
            head: 1024,
            body: 4,
        };
        let err = parse(ok, "GET", small).await.unwrap_err();
        assert!(err.message.contains("exceeds"), "{}", err.message);
    }

    #[tokio::test]
    async fn oversized_head_is_an_error() {
        let mut wire = b"HTTP/1.1 200 OK\r\nX-Big: ".to_vec();
        wire.extend(std::iter::repeat_n(b'a', 200_000));
        wire.extend_from_slice(b"\r\n\r\n");
        let err = parse(&wire, "GET", Limits::default()).await.unwrap_err();
        assert!(err.message.contains("response head larger"), "{}", err.message);
    }

    #[tokio::test]
    async fn oversized_content_length_and_unframed_bodies_are_errors() {
        let small = Limits {
            head: 1024,
            body: 8,
        };
        let cl = b"HTTP/1.1 200 OK\r\nContent-Length: 1000000000\r\n\r\n";
        assert!(parse(cl, "GET", small).await.unwrap_err().message.contains("exceeds"));
        let mut unframed = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
        unframed.extend(std::iter::repeat_n(b'z', 100));
        assert!(parse(&unframed, "GET", small).await.unwrap_err().message.contains("exceeds"));
        // Within the limit it works.
        let ok = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabcEXTRA";
        assert_eq!(parse(ok, "GET", small).await.unwrap().body, b"abc");
    }

    #[tokio::test]
    async fn interim_1xx_responses_are_skipped() {
        let wire = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\nHTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\nok";
        let r = parse(wire, "POST", Limits::default()).await.unwrap();
        assert_eq!(r.status, 201);
        assert_eq!(r.body, b"ok");
    }

    #[tokio::test]
    async fn head_search_is_incremental_across_reads() {
        // A byte-at-a-time reader still finds the terminator, with a needle
        // split across reads.
        let wire = b"HTTP/1.1 204 No Content\r\nX: y\r\n\r\n".to_vec();
        let (mut tx, mut rx) = tokio::io::duplex(8);
        tokio::spawn(async move {
            for b in wire {
                tx.write_all(&[b]).await.unwrap();
            }
        });
        let r = read_response(&mut rx, "GET", Limits::default()).await.unwrap();
        assert_eq!(r.status, 204);
    }

    #[tokio::test]
    async fn terminator_search_is_linear_in_the_bytes_read() {
        // A 60 KB head arriving 7 bytes at a time. Rescanning the whole buffer
        // after every read would search ~ n^2 / 14 (about 257 million) bytes.
        let mut wire = b"HTTP/1.1 200 OK\r\nX-Pad: ".to_vec();
        wire.extend(std::iter::repeat_n(b'a', 60_000));
        wire.extend_from_slice(b"\r\n\r\n");
        let total = wire.len();
        let (mut tx, mut rx) = tokio::io::duplex(7);
        tokio::spawn(async move {
            let _ = tx.write_all(&wire).await;
        });
        let mut conn = Conn {
            r: &mut rx,
            buf: Vec::new(),
            scanned: 0,
            searched: 0,
        };
        let head = conn.take_until(b"\r\n\r\n", 128 * 1024, "response head").await.unwrap();
        assert_eq!(head.len(), total - 4);
        assert!(
            conn.searched <= 2 * total,
            "searched {} bytes for {} bytes of input",
            conn.searched,
            total
        );
    }

    struct ResetAfter(Vec<u8>);

    impl AsyncRead for ResetAfter {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            if self.0.is_empty() {
                return std::task::Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "reset by peer",
                )));
            }
            let data = std::mem::take(&mut self.0);
            buf.put_slice(&data);
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn a_read_error_in_an_unframed_body_is_an_error_not_an_end_of_stream() {
        let mut r = ResetAfter(b"HTTP/1.1 200 OK\r\n\r\npartial".to_vec());
        let err = read_response(&mut r, "GET", Limits::default()).await.unwrap_err();
        assert_eq!(err.kind, "body");
        assert!(err.message.contains("reset by peer"), "{}", err.message);
    }
}
