//! Custom conformance test authoring via YAML
//!
//! Allows users to define additional conformance checks beyond the built-in
//! OpenAPI 3.0.0 feature set. Custom checks are grouped under a "Custom"
//! category in the conformance report.

use crate::error::{BenchError, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Top-level YAML configuration for custom conformance checks
#[derive(Debug, Deserialize)]
pub struct CustomConformanceConfig {
    /// List of custom checks to run
    pub custom_checks: Vec<CustomCheck>,
    /// Round 38 (#79) — Srikanth on 0.3.182. Repeat the entire
    /// `custom_checks` sequence N times so a "log in, do work,
    /// log out" chain can be exercised under load. The
    /// `${var:...}` / `${cookie:...}` substitution context is
    /// reset at the start of each iteration; values captured in
    /// iteration K are NOT visible to iteration K+1. Defaults to 1.
    #[serde(default = "default_iterations")]
    pub chain_iterations: u32,
}

fn default_iterations() -> u32 {
    1
}

/// A single custom conformance check
#[derive(Debug, Default, Deserialize)]
pub struct CustomCheck {
    /// Check name (should start with "custom:" for report aggregation)
    pub name: String,
    /// Request path (e.g., "/api/users"). May be omitted when `raw_path`
    /// is set; it is then taken from `raw_path` for reporting.
    #[serde(default)]
    pub path: String,
    /// #1767 - the request target (path and query) with raw bytes. A
    /// backslash escape `\xHH` is one byte (so `\xE9` is the single byte
    /// 0xE9, not the UTF-8 encoding of U+00E9) and `\\` is a backslash;
    /// everything else is sent as written, with no percent-encoding or
    /// normalization. Use single-quoted YAML so the backslashes survive.
    /// The native executor sends it byte for byte. `--use-k6` cannot send
    /// bytes outside printable ASCII and fails at load time for them.
    #[serde(default)]
    pub raw_path: Option<String>,
    /// HTTP method (GET, POST, PUT, DELETE, etc.)
    pub method: String,
    /// Expected HTTP status code
    pub expected_status: u16,
    /// Optional request body. Sent as written (no re-serialization), with
    /// the check's `Content-Type` (`application/json` when none is set).
    #[serde(default)]
    pub body: Option<String>,
    /// #1767 - send the exact bytes of this file as the body. A relative
    /// path is resolved against the directory of the YAML file. Mutually
    /// exclusive with `body`. Defaults the `Content-Type` to
    /// `application/octet-stream` when the check sets none.
    #[serde(default)]
    pub body_file: Option<String>,
    /// `body_file` after resolution against the YAML file's directory.
    /// Filled by [`CustomConformanceConfig::from_file`]; `None` for a
    /// config that did not come from a file.
    #[serde(skip)]
    pub body_file_resolved: Option<PathBuf>,
    /// Optional expected response headers (name -> regex pattern)
    #[serde(default)]
    pub expected_headers: std::collections::HashMap<String, String>,
    /// Optional expected body fields with type validation
    #[serde(default)]
    pub expected_body_fields: Vec<ExpectedBodyField>,
    /// Optional request headers: a `name: value` map, or (#1767) an
    /// ordered list of `[name, value]` pairs that is sent in order with
    /// repeated names preserved.
    #[serde(default)]
    pub headers: HeaderSpec,

    /// Round 38 (#79) — file upload support. When set, the request
    /// is sent as `multipart/form-data` with one part per file. Each
    /// file's bytes come from a local path (so the YAML can name a
    /// `.exe`, `.jpg`, `.json`, `.docx`, `.xml`, etc. without
    /// embedding the bytes). `body` wins over `upload`/`uploads`.
    #[serde(default)]
    pub upload: Option<UploadFile>,
    #[serde(default)]
    pub uploads: Vec<UploadFile>,

    /// Round 38 (#79) — capture values from the response into the
    /// chain context so subsequent checks can reference them via
    /// `${var:NAME}`, `${cookie:NAME}`, `${header:NAME}` in path /
    /// headers / body.
    #[serde(default)]
    pub extract: ExtractRules,

    /// Round 38 (#79) — repeat the check N times within an
    /// iteration. `mode: parallel` fires N concurrent requests
    /// (Srikanth's Sequence 1: "Use that cookie and csrf token in 16
    /// subsequent requests that should be sent in parallel").
    /// `mode: sequential` runs them one after another (Sequence 2).
    #[serde(default)]
    pub repeat: Repeat,

    /// #79 — send the body with `Transfer-Encoding: chunked`: in chunks of
    /// `size` bytes, optionally paced and followed by trailer fields. The
    /// native executor sends it through the raw HTTP/1.1 client; `--use-k6`
    /// cannot send it faithfully and fails at load time.
    #[serde(default)]
    pub chunked: Option<ChunkedBody>,
}

/// #79 — `Transfer-Encoding: chunked` framing for a custom check's body.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ChunkedBody {
    /// Bytes per chunk. Small values split every keyword of the body across
    /// chunk boundaries. Default 1024.
    #[serde(default = "default_chunk_size")]
    pub size: usize,
    /// Pause between chunks, in milliseconds. 0 sends them back to back.
    #[serde(default)]
    pub delay_ms: u64,
    /// One chunk extension written after every chunk size, without the
    /// leading `;` (for example `note=1`).
    #[serde(default)]
    pub extension: Option<String>,
    /// Header fields sent after the final zero chunk, as a `name: value` map
    /// or a `[name, value]` list. The request announces them in `Trailer`.
    #[serde(default)]
    pub trailers: Option<HeaderSpec>,
}

fn default_chunk_size() -> usize {
    1024
}

/// Request headers of a custom check (#1767).
///
/// Either the original `name: value` map, or an ordered list of
/// `[name, value]` pairs. The list form is sent in the order written with
/// repeated names preserved and names kept in the case written.
#[derive(Debug, Clone, PartialEq)]
pub enum HeaderSpec {
    /// `name: value` map. Sent in name-sorted order.
    Map(std::collections::HashMap<String, String>),
    /// Ordered `[name, value]` pairs.
    List(Vec<(String, String)>),
}

/// Deserialized by hand rather than with `#[serde(untagged)]`. An untagged
/// enum first buffers the YAML as typed values, so a header written as a
/// plain number or boolean (`Content-Length: 3`) matched neither variant and
/// the whole file failed with "data did not match any variant of untagged
/// enum HeaderSpec". An HTTP header value is text, so every plain scalar is
/// taken as written (#79).
impl<'de> Deserialize<'de> for HeaderSpec {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct SpecVisitor;

        impl<'de> serde::de::Visitor<'de> for SpecVisitor {
            type Value = HeaderSpec;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(
                    "a `name: value` map of request headers, or a list of `[name, value]` pairs",
                )
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<HeaderSpec, A::Error> {
                let mut out = std::collections::HashMap::new();
                while let Some((name, value)) = map.next_entry::<String, HeaderValue>()? {
                    out.insert(name, value.0);
                }
                Ok(HeaderSpec::Map(out))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<HeaderSpec, A::Error> {
                // One `[name, value]` pair.
                #[derive(Deserialize)]
                struct Pair(String, HeaderValue);

                let mut out = Vec::new();
                while let Some(pair) = seq.next_element::<Pair>()? {
                    out.push((pair.0, pair.1 .0));
                }
                Ok(HeaderSpec::List(out))
            }
        }

        deserializer.deserialize_any(SpecVisitor)
    }
}

/// One header value as written: a plain scalar such as `3` or `true` is text.
struct HeaderValue(String);

impl<'de> Deserialize<'de> for HeaderValue {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct ValueVisitor;

        impl<'de> serde::de::Visitor<'de> for ValueVisitor {
            type Value = HeaderValue;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a header value")
            }

            fn visit_str<E: serde::de::Error>(
                self,
                v: &str,
            ) -> std::result::Result<HeaderValue, E> {
                Ok(HeaderValue(v.to_owned()))
            }

            fn visit_string<E: serde::de::Error>(
                self,
                v: String,
            ) -> std::result::Result<HeaderValue, E> {
                Ok(HeaderValue(v))
            }

            fn visit_bool<E: serde::de::Error>(
                self,
                v: bool,
            ) -> std::result::Result<HeaderValue, E> {
                Ok(HeaderValue(v.to_string()))
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> std::result::Result<HeaderValue, E> {
                Ok(HeaderValue(v.to_string()))
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> std::result::Result<HeaderValue, E> {
                Ok(HeaderValue(v.to_string()))
            }

            fn visit_f64<E: serde::de::Error>(self, v: f64) -> std::result::Result<HeaderValue, E> {
                Ok(HeaderValue(v.to_string()))
            }

            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<HeaderValue, E> {
                Err(E::custom("is empty (null); write two quotes for an empty header value"))
            }
        }

        deserializer.deserialize_any(ValueVisitor)
    }
}

impl Default for HeaderSpec {
    fn default() -> Self {
        HeaderSpec::Map(std::collections::HashMap::new())
    }
}

impl HeaderSpec {
    /// True when no header is set.
    pub fn is_empty(&self) -> bool {
        match self {
            HeaderSpec::Map(m) => m.is_empty(),
            HeaderSpec::List(l) => l.is_empty(),
        }
    }

    /// True for the ordered-list form.
    pub fn is_list(&self) -> bool {
        matches!(self, HeaderSpec::List(_))
    }

    /// The headers in send order. A map has no order of its own, so it is
    /// sorted by name to make the output deterministic.
    pub fn pairs(&self) -> Vec<(String, String)> {
        match self {
            HeaderSpec::Map(m) => {
                let mut v: Vec<(String, String)> =
                    m.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                v.sort();
                v
            }
            HeaderSpec::List(l) => l.clone(),
        }
    }

    /// Case-insensitive name lookup.
    pub fn contains_name(&self, name: &str) -> bool {
        match self {
            HeaderSpec::Map(m) => m.keys().any(|k| k.eq_ignore_ascii_case(name)),
            HeaderSpec::List(l) => l.iter().any(|(k, _)| k.eq_ignore_ascii_case(name)),
        }
    }

    /// Header values, for substitution scans.
    pub fn values(&self) -> Vec<&String> {
        match self {
            HeaderSpec::Map(m) => m.values().collect(),
            HeaderSpec::List(l) => l.iter().map(|(_, v)| v).collect(),
        }
    }

    /// First name that appears more than once (case-insensitive), if any.
    pub fn first_repeated_name(&self) -> Option<String> {
        let pairs = self.pairs();
        for (i, (a, _)) in pairs.iter().enumerate() {
            if pairs[..i].iter().any(|(b, _)| b.eq_ignore_ascii_case(a)) {
                return Some(a.clone());
            }
        }
        None
    }
}

/// One piece of a `raw_path` template: literal bytes, or a chain token
/// (`${var:NAME}` and friends, kept as the text between the braces).
#[derive(Debug, Clone, PartialEq)]
pub enum RawSeg {
    Bytes(Vec<u8>),
    Token(String),
}

/// Decode `\xHH` (one byte) and `\\` (a backslash) escapes; every other
/// character stands for its UTF-8 bytes.
fn decode_escapes(raw: &str) -> std::result::Result<Vec<u8>, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            match bytes.get(i + 1) {
                Some(b'\\') => {
                    out.push(b'\\');
                    i += 2;
                }
                Some(b'x') | Some(b'X') => {
                    let hex = raw.get(i + 2..i + 4).unwrap_or("");
                    match u8::from_str_radix(hex, 16) {
                        Ok(b) if hex.len() == 2 => {
                            out.push(b);
                            i += 4;
                        }
                        _ => {
                            return Err(format!(
                                "bad escape at offset {i}: `\\x` must be followed by two hex digits"
                            ))
                        }
                    }
                }
                _ => {
                    return Err(format!(
                        "bad escape at offset {i}: only `\\xHH` and `\\\\` are supported"
                    ))
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(out)
}

/// Split a `raw_path` template into literal bytes and chain tokens.
///
/// Tokens are found in the text as written, before any escape is decoded, so
/// `\x24{var:t}` is the four literal bytes `${var` ... and not a token, on
/// both executors. Escapes are decoded inside the literal pieces only.
pub fn parse_raw_path_template(raw: &str) -> std::result::Result<Vec<RawSeg>, String> {
    let mut segs = Vec::new();
    let mut rest = raw;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            break;
        };
        if start > 0 {
            segs.push(RawSeg::Bytes(decode_escapes(&rest[..start])?));
        }
        segs.push(RawSeg::Token(after[..end].to_string()));
        rest = &after[end + 1..];
    }
    if !rest.is_empty() {
        segs.push(RawSeg::Bytes(decode_escapes(rest)?));
    }
    Ok(segs)
}

/// The request target must start with `/` and hold no space or control byte.
fn validate_raw_target(bytes: &[u8]) -> std::result::Result<(), String> {
    if bytes.first() != Some(&b'/') {
        return Err("must start with `/`".to_string());
    }
    if let Some(b) = bytes.iter().find(|b| **b <= 0x20 || **b == 0x7f) {
        return Err(format!(
            "contains byte 0x{b:02X} (space or control character), which would end the request target"
        ));
    }
    Ok(())
}

/// Join template segments into the request-target bytes, inserting each
/// token's value (from `value`, given the text between the braces) as
/// literal bytes, then validate the result. A captured value is never
/// re-read as an escape or a token.
pub fn render_raw_path(
    segs: &[RawSeg],
    value: impl Fn(&str) -> Vec<u8>,
) -> std::result::Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for seg in segs {
        match seg {
            RawSeg::Bytes(b) => out.extend_from_slice(b),
            RawSeg::Token(t) => out.extend_from_slice(&value(t)),
        }
    }
    validate_raw_target(&out)?;
    Ok(out)
}

/// Decode a `raw_path` into the bytes to put in the request line (#1767),
/// leaving any chain token as its own text.
///
/// `\xHH` is one byte, `\\` is a backslash, anything else is its UTF-8
/// bytes. Rejects bytes that would end the request target early (space,
/// control characters), because the result would not be a request line.
pub fn decode_raw_path(raw: &str) -> std::result::Result<Vec<u8>, String> {
    let segs = parse_raw_path_template(raw)?;
    render_raw_path(&segs, |t| format!("${{{t}}}").into_bytes())
}

impl CustomCheck {
    /// Checks that do not need the filesystem: field combinations and the
    /// `raw_path` escape syntax. Run at load time, before any request.
    pub fn validate(&self) -> Result<()> {
        if self.body.is_some() && self.body_file.is_some() {
            return Err(BenchError::Other(format!(
                "custom check '{}': `body` and `body_file` are mutually exclusive",
                self.name
            )));
        }
        if self.path.is_empty() && self.raw_path.is_none() {
            return Err(BenchError::Other(format!(
                "custom check '{}': one of `path` or `raw_path` is required",
                self.name
            )));
        }
        for (name, value) in self.headers.pairs() {
            if name.contains(['\r', '\n', '\0']) || value.contains(['\r', '\n', '\0']) {
                return Err(BenchError::Other(format!(
                    "custom check '{}': header '{}' contains CR, LF or NUL, which would split the request",
                    self.name, name
                )));
            }
        }
        if let Some(raw) = &self.raw_path {
            decode_raw_path(raw).map_err(|e| {
                BenchError::Other(format!("custom check '{}': invalid `raw_path`: {e}", self.name))
            })?;
        }
        if let Some(chunked) = &self.chunked {
            self.validate_chunked(chunked)?;
        }
        Ok(())
    }

    /// #79 — what a `chunked` check must and must not combine with.
    fn validate_chunked(&self, chunked: &ChunkedBody) -> Result<()> {
        let err = |what: String| {
            BenchError::Other(format!("custom check '{}': `chunked` {what}", self.name))
        };
        if self.upload.is_some() || !self.uploads.is_empty() {
            return Err(err(
                "cannot be combined with `upload`/`uploads`; send the multipart bytes with `body_file` and a `Content-Type: multipart/form-data; boundary=...` header instead".to_string(),
            ));
        }
        if self.body.is_none() && self.body_file.is_none() {
            return Err(err("needs a `body` or `body_file` to send".to_string()));
        }
        if chunked.size == 0 {
            return Err(err("`size` must be at least 1".to_string()));
        }
        // A request with both Content-Length and Transfer-Encoding is read
        // two ways by two servers. That is a request-smuggling shape, which
        // a WAF should block, so it is not a false-positive test.
        if self.headers.contains_name("content-length") {
            return Err(err(
                "cannot be combined with a `Content-Length` header: a request with both Content-Length and Transfer-Encoding is a request-smuggling shape, not a false-positive test".to_string(),
            ));
        }
        for (name, value) in self.headers.pairs() {
            if name.eq_ignore_ascii_case("transfer-encoding")
                && !value.trim().eq_ignore_ascii_case("chunked")
            {
                return Err(err(format!(
                    "sends `Transfer-Encoding: chunked`; the check's header says '{value}'. Remove it or set it to `chunked`"
                )));
            }
        }
        if let Some(ext) = &chunked.extension {
            if ext.trim().is_empty() || ext.contains(['\r', '\n', '\0', ';']) {
                return Err(err(
                    "`extension` must be one chunk extension such as `note=1` (no `;`, CR, LF or NUL)".to_string(),
                ));
            }
        }
        if let Some(trailers) = &chunked.trailers {
            for (name, value) in trailers.pairs() {
                if name.trim().is_empty()
                    || name.contains(['\r', '\n', '\0'])
                    || value.contains(['\r', '\n', '\0'])
                {
                    return Err(err(format!(
                        "trailer '{}' is empty or contains CR, LF or NUL, which would add a header line",
                        name
                    )));
                }
                if matches!(
                    name.trim().to_ascii_lowercase().as_str(),
                    "content-length" | "transfer-encoding" | "trailer" | "host"
                ) {
                    return Err(err(format!(
                        "trailer '{}' is a framing or routing field (RFC 9110 section 7.6.1 forbids it in a trailer); pick another name",
                        name
                    )));
                }
            }
        }
        Ok(())
    }

    /// The decoded `raw_path` bytes, if the check has one.
    pub fn raw_path_bytes(&self) -> Option<Vec<u8>> {
        self.raw_path.as_deref().and_then(|r| decode_raw_path(r).ok())
    }

    /// The `raw_path` template as literal pieces and chain tokens.
    pub fn raw_path_segments(&self) -> Option<Vec<RawSeg>> {
        self.raw_path.as_deref().and_then(|r| parse_raw_path_template(r).ok())
    }
}

/// Expected field in the response body with type checking
#[derive(Debug, Deserialize)]
pub struct ExpectedBodyField {
    /// Field name in the JSON response
    pub name: String,
    /// Expected JSON type: "string", "integer", "number", "boolean", "array", "object"
    #[serde(rename = "type")]
    pub field_type: String,
}

/// Round 38 (#79) — a single file to upload as a multipart form part.
#[derive(Debug, Clone, Deserialize)]
pub struct UploadFile {
    /// Local path to the file; bytes are read at request time.
    pub path: String,
    /// `Content-Type` for this part. Common values:
    /// `application/octet-stream`, `image/jpeg`, `application/json`,
    /// `application/xml`.
    #[serde(default = "default_upload_content_type")]
    pub content_type: String,
    /// Multipart form field name. Defaults to `"file"`.
    #[serde(default = "default_upload_field_name")]
    pub field_name: String,
    /// Filename announced to the server. Defaults to the basename
    /// of `path`.
    #[serde(default)]
    pub filename: Option<String>,
}

fn default_upload_content_type() -> String {
    "application/octet-stream".to_string()
}
fn default_upload_field_name() -> String {
    "file".to_string()
}

/// Round 38 (#79) — what to capture from a check's response.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ExtractRules {
    /// Cookie names to capture from `Set-Cookie`. Stored under
    /// `${cookie:NAME}`.
    #[serde(default)]
    pub cookies: Vec<String>,
    /// Response headers to capture (var_name -> header_name). Header
    /// name is case-insensitive. Stored under `${var:VAR_NAME}`.
    #[serde(default)]
    pub headers: std::collections::HashMap<String, String>,
    /// JSON body fields by simple dotted path. Stored under
    /// `${var:VAR_NAME}`.
    #[serde(default)]
    pub body_fields: std::collections::HashMap<String, String>,
}

impl ExtractRules {
    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty() && self.headers.is_empty() && self.body_fields.is_empty()
    }
}

/// Round 38 (#79) — repeat semantics for a single custom check.
#[derive(Debug, Clone, Deserialize)]
pub struct Repeat {
    #[serde(default = "default_repeat_count")]
    pub count: u32,
    #[serde(default)]
    pub mode: RepeatMode,
}

impl Default for Repeat {
    fn default() -> Self {
        Self {
            count: 1,
            mode: RepeatMode::default(),
        }
    }
}

impl Repeat {
    pub fn is_default(&self) -> bool {
        self.count == 1 && matches!(self.mode, RepeatMode::Sequential)
    }
}

fn default_repeat_count() -> u32 {
    1
}

/// Round 38 (#79) — sequential vs parallel repeat.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum RepeatMode {
    #[default]
    Sequential,
    Parallel,
}

impl CustomConformanceConfig {
    /// Parse a custom conformance config from a YAML file
    pub fn from_file(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path).map_err(|e| {
            BenchError::Other(format!(
                "Failed to read custom conformance file '{}': {}",
                path.display(),
                e
            ))
        })?;
        let mut config: Self = serde_yaml::from_str(&content).map_err(|e| {
            BenchError::Other(format!(
                "Failed to parse custom conformance YAML '{}': {}",
                path.display(),
                e
            ))
        })?;
        let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
        for check in &mut config.custom_checks {
            if check.path.is_empty() {
                if let Some(raw) = &check.raw_path {
                    check.path = raw.clone();
                }
            }
        }
        config.resolve_upload_paths(base_dir);
        config.resolve_body_files(base_dir)?;
        config.validate()?;
        Ok(config)
    }

    /// Which checks `--conformance-custom-filter` keeps: one flag per check,
    /// true when the regex matches the check's name or path.
    ///
    /// A filter that matches no check is an error naming the checks the file
    /// has (#79): a mistyped name used to run nothing and still exit 0.
    pub fn filter_mask(&self, pattern: &str) -> Result<Vec<bool>> {
        let re = regex::Regex::new(pattern).map_err(|e| {
            BenchError::Other(format!("Invalid --conformance-custom-filter regex: {}", e))
        })?;
        let mask: Vec<bool> = self
            .custom_checks
            .iter()
            .map(|c| re.is_match(&c.name) || re.is_match(&c.path))
            .collect();
        let kept = mask.iter().filter(|k| **k).count();
        if kept == 0 && !mask.is_empty() {
            let names: Vec<&str> = self.custom_checks.iter().map(|c| c.name.as_str()).collect();
            return Err(BenchError::Other(format!(
                "--conformance-custom-filter '{}' matches none of the {} custom checks: {}",
                pattern,
                mask.len(),
                names.join(", ")
            )));
        }
        tracing::info!("Custom check filter: {}/{} checks matched pattern", kept, mask.len());
        Ok(mask)
    }

    /// Drop the checks `--conformance-custom-filter` does not match. See
    /// [`Self::filter_mask`].
    pub fn retain_matching(&mut self, pattern: &str) -> Result<()> {
        let mask = self.filter_mask(pattern)?;
        let mut keep = mask.into_iter();
        self.custom_checks.retain(|_| keep.next().unwrap_or(false));
        Ok(())
    }

    /// Resolve every relative `upload`/`uploads` path against `base_dir`, the
    /// directory of the YAML file, so the result does not depend on the
    /// working directory (and the k6 script's `open()` finds the same file).
    pub fn resolve_upload_paths(&mut self, base_dir: &Path) {
        for check in &mut self.custom_checks {
            for spec in check.upload.iter_mut().chain(check.uploads.iter_mut()) {
                let joined = base_dir.join(&spec.path);
                let abs = std::path::absolute(&joined).unwrap_or(joined);
                spec.path = abs.to_string_lossy().into_owned();
            }
        }
    }

    /// Resolve every `body_file` against `base_dir` (the directory of the
    /// YAML file) and fail now, not mid-run, when one is missing.
    pub fn resolve_body_files(&mut self, base_dir: &Path) -> Result<()> {
        for check in &mut self.custom_checks {
            let Some(file) = &check.body_file else {
                continue;
            };
            let joined = base_dir.join(file);
            // Absolute so the k6 script's `open()` (which resolves against
            // the script's own location) finds the same file.
            let resolved = std::fs::canonicalize(&joined).map_err(|e| {
                BenchError::Other(format!(
                    "custom check '{}': body_file '{}' (resolved to '{}') cannot be read: {}",
                    check.name,
                    file,
                    joined.display(),
                    e
                ))
            })?;
            if !resolved.is_file() {
                return Err(BenchError::Other(format!(
                    "custom check '{}': body_file '{}' is not a regular file",
                    check.name, file
                )));
            }
            check.body_file_resolved = Some(resolved);
        }
        Ok(())
    }

    /// Load-time validation that does not touch the network.
    pub fn validate(&self) -> Result<()> {
        for check in &self.custom_checks {
            check.validate()?;
        }
        Ok(())
    }

    /// Fail loudly for checks the k6 executor cannot send faithfully, so a
    /// `--use-k6` run never silently sends something other than what the
    /// YAML says (#1767). The native executor has no such limits.
    pub fn validate_for_k6(&self) -> Result<()> {
        for check in &self.custom_checks {
            check.validate()?;
            if let Some(name) = check.headers.first_repeated_name() {
                return Err(BenchError::Other(format!(
                    "custom check '{}': header '{}' appears more than once, which the k6 \
                     executor cannot send (k6 joins repeated values into one comma-separated \
                     header). Run without --use-k6 to send repeated header lines.",
                    check.name, name
                )));
            }
            if let Some(segs) = check.raw_path_segments() {
                if let Some(problem) = k6_raw_path_problem(&segs) {
                    return Err(BenchError::Other(format!(
                        "custom check '{}': `raw_path` {}. Run without --use-k6 to send it as written.",
                        check.name, problem
                    )));
                }
            }
            if check.raw_path.is_none() {
                if let Err(e) = encode_target_like_native(&check.path) {
                    return Err(BenchError::Other(format!(
                        "custom check '{}': `path` {}. Percent-encode it, or run without --use-k6.",
                        check.name, e
                    )));
                }
            }
            if check.body_file.is_some() && check.body_file_resolved.is_none() {
                return Err(BenchError::Other(format!(
                    "custom check '{}': `body_file` is only supported in a custom-checks file",
                    check.name
                )));
            }
            if check.chunked.is_some() {
                return Err(BenchError::Other(format!(
                    "custom check '{}': `chunked` cannot be sent faithfully by the k6 executor (k6 decides \
                     the framing itself). Run without --use-k6 to send it as written.",
                    check.name
                )));
            }
        }
        Ok(())
    }

    /// Generate a k6 `group('Custom', ...)` block for all custom checks.
    ///
    /// `base_url` is the JS expression for the base URL (e.g., `"BASE_URL"`).
    /// `custom_headers` are additional headers to inject into every request.
    pub fn generate_k6_group(&self, base_url: &str, custom_headers: &[(String, String)]) -> String {
        self.generate_k6_group_with_options(base_url, custom_headers, false)
    }

    /// Round 39 (#79) — splits the k6 emit into the init-scope code
    /// (`open(...)` calls for file uploads) and the per-VU group body
    /// (the `group('Custom', ...)` block). Caller is responsible for
    /// placing `init_code` at the top of the script (before
    /// `export default function`) and `group_body` inside the default
    /// function. For backwards compatibility, `generate_k6_group` and
    /// `generate_k6_group_with_options` concatenate the two so existing
    /// code paths keep working — but they will emit the `open()` calls
    /// inside the VU function, which k6 rejects at runtime for
    /// uploads. Use `emit_k6_with_options` directly when uploads are
    /// expected.
    pub fn emit_k6_with_options(
        &self,
        base_url: &str,
        custom_headers: &[(String, String)],
        export_requests: bool,
    ) -> K6CustomEmit {
        let mut init_code = String::new();
        let mut group_body = String::new();
        let mut upload_counter: usize = 0;
        write_k6_group_body(
            self,
            base_url,
            custom_headers,
            export_requests,
            &mut group_body,
            &mut init_code,
            &mut upload_counter,
        );
        K6CustomEmit {
            init_code,
            group_body,
        }
    }

    /// Generate a k6 `group('Custom', ...)` block for all custom checks.
    /// When `export_requests` is true, emits `__captureExchange` calls after each request.
    ///
    /// **Round 39 (#79) — file uploads need `open()` at init scope, so
    /// callers that may receive an `upload`/`uploads` YAML should
    /// switch to `emit_k6_with_options` and splice `init_code`
    /// separately.** This method is kept for backwards compatibility
    /// and concatenates init + body — which crashes k6 at runtime when
    /// uploads are configured.
    pub fn generate_k6_group_with_options(
        &self,
        base_url: &str,
        custom_headers: &[(String, String)],
        export_requests: bool,
    ) -> String {
        let emit = self.emit_k6_with_options(base_url, custom_headers, export_requests);
        // Backwards compat: concat both into one string. k6 will fail
        // at runtime if `open()` calls land inside the VU function,
        // but tests / call paths that never set `upload`/`uploads`
        // produce the same output as before round 39.
        let mut combined = String::with_capacity(emit.init_code.len() + emit.group_body.len());
        combined.push_str(&emit.init_code);
        combined.push_str(&emit.group_body);
        combined
    }
}

/// Round 39 (#79) — split output from the k6 emitter so the caller can
/// place `init_code` at script-init scope (where k6's `open()` must
/// live) and `group_body` inside `export default function`.
#[derive(Debug, Default, Clone)]
pub struct K6CustomEmit {
    pub init_code: String,
    pub group_body: String,
}

/// Round 39 (#79) — escape a Rust string for safe embedding in a JS
/// single-quoted string literal. Wrapping `String::push_str` calls
/// already produce template-literal text, so this is for the simple
/// `'...'` body / value case.
fn js_escape_sq(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\'', "\\'")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Text for a `//` comment in the generated script: a line break would end
/// the comment and start code, so every kind of line break becomes a space.
fn comment_safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            if matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Append `s` to template-literal text, escaping backslash, backtick, CR and
/// every `${`, so none of it can close the literal or start an interpolation.
fn push_tpl_escaped(out: &mut String, s: &str) {
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            '`' => out.push_str("\\`"),
            // A template literal normalizes a literal CR to LF; the escape
            // keeps CRLF bodies byte-exact (#1767).
            '\r' => out.push_str("\\r"),
            '$' if chars.peek() == Some(&'{') => out.push_str("\\$"),
            other => out.push(other),
        }
    }
}

/// Round 39 (#79) — escape a Rust string for embedding inside a k6
/// template literal (\`...\`). Backticks and `${` must both be
/// escaped to avoid breaking out of the literal or starting an
/// unintended interpolation. Currently unused since
/// `substitute_chain_tokens` does the full template-literal escape +
/// substitute in one pass; kept around for future call sites that
/// want a plain escape without substitution.
#[allow(dead_code)]
fn js_escape_tpl(s: &str) -> String {
    s.replace('\\', "\\\\").replace('`', "\\`").replace("${", "\\${")
}

/// Round 39 (#79) — translate `${var:NAME}` / `${cookie:NAME}` /
/// `${header:NAME}` tokens in `text` to k6 template-literal
/// interpolations against the chain context variables. The output is
/// inserted directly into a k6 template literal (\`...\`), so the
/// caller MUST NOT subsequently call `js_escape_tpl` — the `${...}`
/// interpolation sequences are intentional. Other characters that
/// would prematurely close the template literal (backtick, backslash)
/// are escaped here. Unrecognised `${...}` shapes from the YAML are
/// escaped to `\\${...}` so they show up as literal text in the
/// request log without breaking out into JS.
fn substitute_chain_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        push_tpl_escaped(&mut out, &rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            let token = &after[..end];
            let replacement = if let Some(name) = token.strip_prefix("var:") {
                Some(format!("${{__ctx_var_{}}}", sanitize_js_ident(name)))
            } else if let Some(name) = token.strip_prefix("cookie:") {
                Some(format!("${{__ctx_cookie_{}}}", sanitize_js_ident(name)))
            } else {
                token
                    .strip_prefix("header:")
                    .map(|name| format!("${{__ctx_var_{}}}", sanitize_js_ident(name)))
            };
            if let Some(replacement) = replacement {
                // Intentional interpolation of a sanitized identifier.
                out.push_str(&replacement);
            } else {
                // Unknown `${...}` shape: literal text, escaped like the rest
                // (the token may itself hold backticks or a nested `${`).
                out.push_str("\\${");
                push_tpl_escaped(&mut out, token);
                out.push('}');
            }
            rest = &after[end + 1..];
        } else {
            out.push_str("\\${");
            rest = after;
            break;
        }
    }
    push_tpl_escaped(&mut out, rest);
    out
}

/// Round 39 (#79) — JS identifier-safe form of a YAML name. Used to
/// build per-token chain-context variable names that won't collide
/// with reserved words or contain illegal characters.
fn sanitize_js_ident(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect()
}

/// Round 39 (#79) — build the JS object literal for a request's
/// headers. When `dynamic` is true the entries are emitted inside a
/// template literal so `${var:...}` / `${cookie:...}` substitutions
/// in header values flow through k6's own template-literal
/// interpolation against the `__ctx_var_X` / `__ctx_cookie_X`
/// captured variables.
fn build_headers_object_js(all_headers: &[(String, String)], dynamic: bool) -> String {
    if all_headers.is_empty() {
        return "{}".to_string();
    }
    let entries: Vec<String> = all_headers
        .iter()
        .map(|(k, v)| {
            if dynamic {
                let substituted = substitute_chain_tokens(v);
                // Round 39 — substitute_chain_tokens already produces
                // template-literal-safe text (backticks + unknown
                // ${...} are escaped, intentional ${__ctx_*} kept).
                // Double-escaping with js_escape_tpl would break the
                // intentional interpolations.
                format!("'{}': `{}`", js_escape_sq(k), substituted)
            } else {
                format!("'{}': '{}'", js_escape_sq(k), js_escape_sq(v))
            }
        })
        .collect();
    format!("{{ {} }}", entries.join(", "))
}

/// Round 39 (#79) — scan every `${var:NAME}` / `${cookie:NAME}` /
/// `${header:NAME}` token referenced from check headers / path / body
/// and return the unique chain-context variable names that must be
/// pre-declared before the first request. Without this, k6 throws
/// `ReferenceError: __ctx_cookie_session is not defined` when the
/// chain emits a request that reads a captured value the prior check
/// would have written.
fn collect_referenced_ctx_idents(
    config: &CustomConformanceConfig,
) -> (std::collections::BTreeSet<String>, std::collections::BTreeSet<String>) {
    let mut vars = std::collections::BTreeSet::new();
    let mut cookies = std::collections::BTreeSet::new();
    let walk = |s: &str,
                vars: &mut std::collections::BTreeSet<String>,
                cookies: &mut std::collections::BTreeSet<String>| {
        let mut rest = s;
        while let Some(start) = rest.find("${") {
            let after = &rest[start + 2..];
            if let Some(end) = after.find('}') {
                let token = &after[..end];
                if let Some(name) =
                    token.strip_prefix("var:").or_else(|| token.strip_prefix("header:"))
                {
                    vars.insert(sanitize_js_ident(name));
                } else if let Some(name) = token.strip_prefix("cookie:") {
                    cookies.insert(sanitize_js_ident(name));
                }
                rest = &after[end + 1..];
            } else {
                break;
            }
        }
    };
    for check in &config.custom_checks {
        walk(&check.path, &mut vars, &mut cookies);
        if let Some(raw) = &check.raw_path {
            walk(raw, &mut vars, &mut cookies);
        }
        for v in check.headers.values() {
            walk(v, &mut vars, &mut cookies);
        }
        if let Some(b) = &check.body {
            walk(b, &mut vars, &mut cookies);
        }
        // Also pre-declare anything the extract block names so a
        // later check that references it via `${var:...}` even though
        // the previous check failed still has a defined variable
        // (k6's ReferenceError is harsher than the native executor's
        // "keep the literal token" fallback).
        for var_name in check.extract.headers.keys() {
            vars.insert(sanitize_js_ident(var_name));
        }
        for var_name in check.extract.body_fields.keys() {
            vars.insert(sanitize_js_ident(var_name));
        }
        for cookie_name in &check.extract.cookies {
            cookies.insert(sanitize_js_ident(cookie_name));
        }
    }
    (vars, cookies)
}

/// Round 39 (#79) — emit the k6 `group('Custom', ...)` block plus any
/// init-scope code (`open()` for file uploads) into the caller's
/// buffers. This is where the round-38 native-only features
/// (`upload` / `uploads`, `extract`, `repeat`, `chain_iterations`)
/// finally make it into the k6 script Srikanth runs under
/// `--use-k6`.
#[allow(clippy::too_many_arguments)]
fn write_k6_group_body(
    config: &CustomConformanceConfig,
    base_url: &str,
    custom_headers: &[(String, String)],
    export_requests: bool,
    group_body: &mut String,
    init_code: &mut String,
    upload_counter: &mut usize,
) {
    // Round 41 (#79) — Srikanth on 0.3.185: with `extract.cookies` and
    // `${cookie:NAME}` substitution working, k6's per-VU cookie jar
    // ALSO auto-collected the response's `Set-Cookie` and re-injected
    // it on every subsequent request — so the POST went out with TWO
    // copies of `albsessid` in its `Cookie:` header (one from our
    // explicit substitution, one from the jar). Disable the auto-jar
    // for custom checks by passing a fresh empty `jar` per request.
    // The explicit `Cookie:` header set by `${cookie:NAME}`
    // substitution becomes the only source of truth. Also addresses
    // Srikanth's round-41 ask "have ... without Cookie in GET": with
    // no jar, the GET in iteration K+1 does not inherit cookies from
    // iteration K's responses unless the user explicitly forwards
    // them via `${cookie:NAME}`. The `http.CookieJar` constructor
    // exists in k6 1.0+ (k6 wraps the underlying `cookiejar` Go type
    // as a JS class — `new http.CookieJar()` creates an empty one
    // with no shared state with the VU default jar).
    let uses_cookie_substitution = config.custom_checks.iter().any(|c| {
        !c.extract.cookies.is_empty()
            || c.headers
                .values()
                .iter()
                .any(|v| v.contains("${cookie:") || v.contains("${var:"))
    });
    if uses_cookie_substitution {
        init_code.push_str(
            "// Round 41 (#79) — declared once so every chain request can reuse it;\n\
             // a fresh empty jar suppresses k6's auto-injected Set-Cookie that would\n\
             // otherwise duplicate the explicit `${cookie:NAME}` substitution.\n\
             const __custom_jar_factory = () => new http.CookieJar();\n",
        );
    }
    group_body.push_str("  group('Custom', function () {\n");
    let iters = config.chain_iterations.max(1);

    // Declare every chain-context variable referenced by any check's
    // path / headers / body / extract rules.
    //
    // Round 39 (#79) — k6 throws `ReferenceError: __ctx_cookie_X is not
    // defined` if a `${cookie:X}` substitution lands before the
    // capturing extract has fired (e.g. a chain's first check reads a
    // value the second check is supposed to capture, or a defensive
    // substitution against a prior iteration's state). The empty
    // string resolves to the literal "" inside a template literal so
    // the request log shows a missing capture as `Cookie: NAME=` not
    // a runtime crash.
    //
    // Round 44 (#79) — Srikanth on 0.3.188: with `chain_iterations: 3`
    // and a `${cookie:albsessid}` on the GET, all 3 GETs sent an
    // EMPTY cookie value even though the POST extract was capturing
    // albsessid correctly. v0.3.186 hoisted the `let __ctx_cookie_*`
    // declarations INSIDE the `for (let __iter ...) {}` loop, so each
    // iteration created a fresh `__ctx_cookie_albsessid = ''` that
    // shadowed whatever the previous iteration had captured. Lifted
    // them ABOVE the for-loop now so a single binding persists across
    // every iteration and capture in iteration N is visible to GET in
    // iteration N+1.
    let (ctx_vars, ctx_cookies) = collect_referenced_ctx_idents(config);
    let needs_ctx = iters > 1 || !ctx_vars.is_empty() || !ctx_cookies.is_empty();
    if needs_ctx {
        group_body.push_str("    // Round 44 chain context — pre-declared at GROUP scope (outside the iter loop) so captures from iteration N persist into iteration N+1\n");
        for var in &ctx_vars {
            group_body.push_str(&format!("    let __ctx_var_{} = '';\n", var));
        }
        for cookie in &ctx_cookies {
            group_body.push_str(&format!("    let __ctx_cookie_{} = '';\n", cookie));
        }
    }

    if iters > 1 {
        group_body
            .push_str(&format!("    for (let __iter = 0; __iter < {}; __iter++) {{\n", iters));
    }

    for (check_idx, check) in config.custom_checks.iter().enumerate() {
        group_body.push_str("    {\n");

        // Build headers object (string concatenation under
        // substitution so captured ${var:...} values flow in).
        let mut all_headers: Vec<(String, String)> = check.headers.pairs();
        for (k, v) in custom_headers {
            if !check.headers.contains_name(k) {
                all_headers.push((k.clone(), v.clone()));
            }
        }
        // Auto-add JSON Content-Type when a body is set AND we're not
        // doing a multipart upload (k6 sets the boundary header
        // itself for multipart forms).
        let is_upload = check.upload.is_some() || !check.uploads.is_empty();
        let has_body_file = check.body_file_resolved.is_some() && check.body.is_none();
        if (check.body.is_some() || has_body_file)
            && !is_upload
            && !all_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            let default_ct = if has_body_file {
                "application/octet-stream"
            } else {
                "application/json"
            };
            all_headers.push(("Content-Type".to_string(), default_ct.to_string()));
        }

        let headers_js = build_headers_object_js(&all_headers, needs_ctx);
        // Round 41 (#79) — wrap headers + jar into a `params` object
        // so each request can carry its own fresh CookieJar and the
        // VU's shared jar can't double up cookies that the user is
        // already injecting via `${cookie:NAME}`.
        let params_js = if uses_cookie_substitution {
            format!("{{ headers: {}, jar: __custom_jar_factory() }}", headers_js)
        } else {
            format!("{{ headers: {} }}", headers_js)
        };
        let method = check.method.to_uppercase();
        // Round 39 — substitute_chain_tokens already returns
        // template-literal-safe text; don't escape it again.
        // #1767 - a literal space (or other character a URL cannot hold) in
        // `path` is percent-encoded the way the native executor's URL parser
        // does, so both executors send the same request target. `raw_path`
        // is ASCII-checked by `validate_for_k6` and goes out unchanged.
        let url_substituted = match check.raw_path_segments() {
            // Literal pieces are escaped as text; tokens interpolate. A token
            // is found in the template as written, so an escape such as
            // `\x24{var:t}` stays literal text, as it does natively.
            Some(segs) => {
                let mut out = String::new();
                for seg in &segs {
                    match seg {
                        RawSeg::Bytes(b) => push_tpl_escaped(&mut out, &String::from_utf8_lossy(b)),
                        RawSeg::Token(t) => {
                            out.push_str(&substitute_chain_tokens(&format!("${{{t}}}")))
                        }
                    }
                }
                out
            }
            None => {
                let target =
                    encode_target_like_native(&check.path).unwrap_or_else(|_| check.path.clone());
                substitute_chain_tokens(&target)
            }
        };
        let url = format!("${{{}}}{}", base_url, url_substituted);
        let method_js = js_escape_sq(&method);
        let escaped_name = js_escape_sq(&check.name);
        let name_comment = comment_safe(&check.name);

        // Round 39 — uploads (multipart/form-data). The bytes are
        // pre-loaded at init scope via `open()` so k6 accepts them.
        // We always emit `http.post(url, form, params)` for a check
        // that has uploads, regardless of the YAML's `method` field;
        // multipart with a non-POST method is unusual but the spec
        // technically allows it, so we honour `method` if provided.
        let upload_specs: Vec<&UploadFile> =
            check.upload.iter().chain(check.uploads.iter()).collect();
        let form_var = if !upload_specs.is_empty() {
            let mut form_entries: Vec<String> = Vec::with_capacity(upload_specs.len());
            for spec in &upload_specs {
                let var = format!("__file_{}", *upload_counter);
                *upload_counter += 1;
                let filename = spec.filename.clone().unwrap_or_else(|| {
                    Path::new(&spec.path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("upload.bin")
                        .to_string()
                });
                init_code.push_str(&format!(
                    "// Round 39 #79 — preload upload file for `{}`\nconst {} = open('{}', 'b');\n",
                    name_comment,
                    var,
                    js_escape_sq(&spec.path),
                ));
                form_entries.push(format!(
                    "'{}': http.file({}, '{}', '{}')",
                    js_escape_sq(&spec.field_name),
                    var,
                    js_escape_sq(&filename),
                    js_escape_sq(&spec.content_type),
                ));
            }
            let form_name = format!("__form_{}", check_idx);
            group_body.push_str(&format!(
                "      let {} = {{ {} }};\n",
                form_name,
                form_entries.join(", ")
            ));
            // Round 41 (#79) — Srikanth on 0.3.185: PCAP only showed
            // 5 of his 9 multi-file upload parts and he asked "Is
            // there a way from Logs I can confirm all the files in
            // multiple upload are sent from mockforge client". Emit a
            // single tagged log line per request listing every part,
            // so the user can grep `MOCKFORGE_UPLOAD_PARTS` in the
            // k6 stdout and confirm all parts left mockforge even
            // when their proxy / capture tool drops some. We do this
            // here (NOT inside the repeat loop) because the form is
            // identical across repeats; the count from `repeat` tells
            // the user how many requests will go out.
            // Round 47 (#79) — Srikanth on 0.3.191: "Only thing is file
            // bytes are incorrect" — the captureExchange summary was
            // deriving byte counts from `partBody.length`, which is JS
            // UTF-16 code units rather than the original on-disk byte
            // count. For binary content (PDF / mp4 / docx etc) k6's
            // `res.request.body` lossy-decodes bytes into a UTF-16
            // string where multi-byte sequences collapse to single
            // code units, undercounting by ~3-4%. The accurate fix is
            // to NOT derive from the JS string at all: Rust knows the
            // exact on-disk size, so emit a side-channel JS map keyed
            // by check name + field name. captureExchange looks the
            // size up when summarising. ASCII-only files (json / zip
            // header / text) round-tripped fine before, but binary
            // files were the visible miss.
            let summary_entries: Vec<String> = upload_specs
                .iter()
                .map(|spec| {
                    let filename = spec.filename.clone().unwrap_or_else(|| {
                        Path::new(&spec.path)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("upload.bin")
                            .to_string()
                    });
                    format!(
                        "'{}':'{}' ({})",
                        js_escape_sq(&spec.field_name),
                        js_escape_sq(&filename),
                        js_escape_sq(&spec.content_type)
                    )
                })
                .collect();
            // Stat each file at script-gen time so the size map lives
            // at init scope, NOT inside the per-request capture path.
            // Best-effort: if metadata fails, fall through with `null`
            // and captureExchange falls back to the JS-string length.
            let mut size_map_entries: Vec<String> = Vec::with_capacity(upload_specs.len());
            for spec in &upload_specs {
                let bytes = std::fs::metadata(&spec.path).map(|m| m.len()).ok();
                let bytes_js = bytes.map(|b| b.to_string()).unwrap_or_else(|| "null".to_string());
                size_map_entries.push(format!(
                    "'{}': {}",
                    js_escape_sq(&spec.field_name),
                    bytes_js
                ));
            }
            // Hoist the per-check map into init scope so it survives
            // VU lifecycle without any extra wiring; captureExchange
            // looks up by `checkName`.
            init_code.push_str(&format!(
                "// Round 47 #79 — on-disk byte sizes for upload check `{}`\nif (typeof globalThis.__mfUploadSizes === 'undefined') globalThis.__mfUploadSizes = {{}};\nglobalThis.__mfUploadSizes['{}'] = {{ {} }};\n",
                name_comment,
                js_escape_sq(&check.name),
                size_map_entries.join(", "),
            ));
            group_body.push_str(&format!(
                "      console.log('MOCKFORGE_UPLOAD_PARTS: {} {} files: {}');\n",
                js_escape_sq(&check.name),
                upload_specs.len(),
                js_escape_sq(&summary_entries.join(", ")),
            ));
            Some(form_name)
        } else {
            None
        };

        // Build the request line(s) — sequential / parallel via
        // repeat.count + repeat.mode.
        let count = check.repeat.count.max(1);
        let is_parallel = count > 1 && matches!(check.repeat.mode, RepeatMode::Parallel);
        let body_expr = match (&check.body, &check.body_file_resolved) {
            (Some(b), _) => {
                let substituted = substitute_chain_tokens(b);
                // Round 39 — already template-literal-safe.
                format!("`{}`", substituted)
            }
            (None, Some(file)) => {
                // #1767 - exact bytes from disk. `open(..., 'b')` must run at
                // init scope and yields an ArrayBuffer k6 sends unchanged.
                let var = format!("__body_{}", check_idx);
                init_code.push_str(&format!(
                    "const {} = open('{}', 'b');\n",
                    var,
                    js_escape_sq(&file.to_string_lossy()),
                ));
                var
            }
            (None, None) => "null".to_string(),
        };
        let has_body = body_expr != "null";

        if let Some(form_name) = &form_var {
            // Multipart uploads ignore body (mutually exclusive in
            // native; warn on stderr for k6 too via a JS comment).
            if check.body.is_some() {
                group_body.push_str(&format!(
                    "      // warning: custom check '{}' has both `body` and `upload`/`uploads`; ignoring body\n",
                    name_comment
                ));
            }
            // Parallel uploads: emit http.batch with multipart entries.
            if is_parallel {
                group_body.push_str(&format!(
                    "      let __batch_{} = []; for (let __r = 0; __r < {}; __r++) {{ __batch_{}.push({{ method: '{}', url: `{}`, body: {}, params: {} }}); }}\n",
                    check_idx, count, check_idx, method_js, url, form_name, params_js
                ));
                group_body.push_str(&format!(
                    "      let __responses_{} = http.batch(__batch_{});\n",
                    check_idx, check_idx
                ));
                group_body.push_str(&format!("      let res = __responses_{}[0];\n", check_idx));
                emit_check_assertions(group_body, &escaped_name, check, export_requests);
                group_body.push_str(&format!(
                    "      for (let __i = 1; __i < __responses_{}.length; __i++) {{ let res = __responses_{}[__i];",
                    check_idx, check_idx
                ));
                emit_check_assertions(group_body, &escaped_name, check, export_requests);
                group_body.push_str(" }\n");
            } else if count > 1 {
                group_body
                    .push_str(&format!("      for (let __r = 0; __r < {}; __r++) {{\n", count));
                group_body.push_str(&format!(
                    "        let res = {};\n",
                    upload_call(&method, &url, form_name, &params_js)
                ));
                emit_check_assertions(group_body, &escaped_name, check, export_requests);
                group_body.push_str("      }\n");
            } else {
                group_body.push_str(&format!(
                    "      let res = {};\n",
                    upload_call(&method, &url, form_name, &params_js)
                ));
                emit_check_assertions(group_body, &escaped_name, check, export_requests);
            }
        } else {
            // Non-multipart path: respect HTTP method.
            // k6 helper signatures: get/head take (url, params); post/put/
            // patch take (url, body, params); del/options take (url, body,
            // params) too, so headers passed as the 2nd argument land in the
            // body slot (#1766). Anything with a body on a method k6 has no
            // body-taking helper for (GET, HEAD, ...) goes through
            // `http.request(method, url, body, params)`.
            let has_params = !all_headers.is_empty() || uses_cookie_substitution;
            let request_call = match (method.as_str(), has_body) {
                ("POST" | "PUT" | "PATCH", _) => {
                    format!(
                        "http.{}(`{}`, {}, {})",
                        method.to_lowercase(),
                        url,
                        body_expr,
                        params_js
                    )
                }
                ("GET" | "HEAD", false) => {
                    let m = method.to_lowercase();
                    if has_params {
                        format!("http.{}(`{}`, {})", m, url, params_js)
                    } else {
                        format!("http.{}(`{}`)", m, url)
                    }
                }
                ("DELETE" | "OPTIONS", false) => {
                    let m = if method == "DELETE" { "del" } else { "options" };
                    if has_params {
                        format!("http.{}(`{}`, null, {})", m, url, params_js)
                    } else {
                        format!("http.{}(`{}`)", m, url)
                    }
                }
                _ => format!(
                    "http.request('{}', `{}`, {}, {})",
                    method_js, url, body_expr, params_js
                ),
            };

            if is_parallel {
                let entry_method = method_js.as_str();
                let body_field = if has_body {
                    format!("body: {}, ", body_expr)
                } else {
                    String::new()
                };
                group_body.push_str(&format!(
                    "      let __batch_{} = []; for (let __r = 0; __r < {}; __r++) {{ __batch_{}.push({{ method: '{}', url: `{}`, {}params: {} }}); }}\n",
                    check_idx, count, check_idx, entry_method, url, body_field, params_js
                ));
                group_body.push_str(&format!(
                    "      let __responses_{} = http.batch(__batch_{});\n",
                    check_idx, check_idx
                ));
                group_body.push_str(&format!("      let res = __responses_{}[0];\n", check_idx));
                emit_check_assertions(group_body, &escaped_name, check, export_requests);
                group_body.push_str(&format!(
                    "      for (let __i = 1; __i < __responses_{}.length; __i++) {{ let res = __responses_{}[__i];",
                    check_idx, check_idx
                ));
                emit_check_assertions(group_body, &escaped_name, check, export_requests);
                group_body.push_str(" }\n");
            } else if count > 1 {
                group_body
                    .push_str(&format!("      for (let __r = 0; __r < {}; __r++) {{\n", count));
                group_body.push_str(&format!("        let res = {};\n", request_call));
                emit_check_assertions(group_body, &escaped_name, check, export_requests);
                group_body.push_str("      }\n");
            } else {
                group_body.push_str(&format!("      let res = {};\n", request_call));
                emit_check_assertions(group_body, &escaped_name, check, export_requests);
            }
        }

        // Round 39 — emit chain extraction from `res` after the
        // request line(s). For parallel/sequential repeats, this
        // captures from the LAST `res` in scope, matching the native
        // executor's "first/last hit" semantics (k6 doesn't guarantee
        // batch completion order so we explicitly use index 0).
        if !check.extract.is_empty() {
            emit_chain_extract(group_body, &check.extract);
        }

        group_body.push_str("    }\n");
    }

    if iters > 1 {
        group_body.push_str("    }\n");
    }

    group_body.push_str("  });\n\n");
}

/// Round 39 (#79) — emit assertions + capture for one request slot.
/// Pulled out of `write_k6_group_body` so the parallel-batch / repeat
/// branches can share the same assertion code without duplication.
fn emit_check_assertions(
    group_body: &mut String,
    escaped_name: &str,
    check: &CustomCheck,
    export_requests: bool,
) {
    if export_requests {
        group_body.push_str(&format!(
            "      if (typeof __captureExchange === 'function') __captureExchange('{}', res);\n",
            escaped_name
        ));
    }
    group_body.push_str(&format!(
        "      {{ let ok = check(res, {{ '{}': (r) => r.status === {} }}); if (!ok) __captureFailure('{}', res, 'status === {}'); }}\n",
        escaped_name, check.expected_status, escaped_name, check.expected_status
    ));
    for (header_name, pattern) in &check.expected_headers {
        let header_check_name = format!("{}:header:{}", escaped_name, js_escape_sq(header_name));
        let escaped_pattern = js_escape_sq(pattern);
        let header_lower = js_escape_sq(&header_name.to_lowercase());
        let header_name = js_escape_sq(header_name);
        group_body.push_str(&format!(
            "      {{ let ok = check(res, {{ '{}': (r) => {{ const _hk = Object.keys(r.headers || {{}}).find(k => k.toLowerCase() === '{}'); return new RegExp('{}').test(_hk ? r.headers[_hk] : ''); }} }}); if (!ok) __captureFailure('{}', res, 'header {} matches /{}/'); }}\n",
            header_check_name, header_lower, escaped_pattern, header_check_name, header_name, escaped_pattern
        ));
    }
    for field in &check.expected_body_fields {
        let field_check_name = format!(
            "{}:body:{}:{}",
            escaped_name,
            js_escape_sq(&field.name),
            js_escape_sq(&field.field_type)
        );
        let accessor = generate_field_accessor(&field.name);
        let type_check = match field.field_type.as_str() {
            "string" => format!("typeof ({}) === 'string'", accessor),
            "integer" => format!("Number.isInteger({})", accessor),
            "number" => format!("typeof ({}) === 'number'", accessor),
            "boolean" => format!("typeof ({}) === 'boolean'", accessor),
            "array" => format!("Array.isArray({})", accessor),
            "object" => {
                format!("typeof ({}) === 'object' && !Array.isArray({})", accessor, accessor)
            }
            _ => format!("({}) !== undefined", accessor),
        };
        group_body.push_str(&format!(
            "      {{ let ok = check(res, {{ '{}': (r) => {{ try {{ return {}; }} catch(e) {{ return false; }} }} }}); if (!ok) __captureFailure('{}', res, 'body field {} is {}'); }}\n",
            field_check_name,
            type_check,
            field_check_name,
            js_escape_sq(&field.name),
            js_escape_sq(&field.field_type)
        ));
    }
}

/// Round 39 (#79) — emit JS that captures `extract:` rules off `res`
/// into the chain context. Cookies pull from `res.cookies[name][0].value`
/// (k6's parsed cookie shape); headers use a case-insensitive lookup
/// over `Object.keys(res.headers)`; body fields traverse a parsed JSON
/// body via a simple dotted-path walk.
fn emit_chain_extract(group_body: &mut String, rules: &ExtractRules) {
    for cookie_name in &rules.cookies {
        let var = sanitize_js_ident(cookie_name);
        group_body.push_str(&format!(
            "      if (res.cookies && res.cookies['{}'] && res.cookies['{}'][0]) {{ __ctx_cookie_{} = res.cookies['{}'][0].value; }}\n",
            js_escape_sq(cookie_name),
            js_escape_sq(cookie_name),
            var,
            js_escape_sq(cookie_name),
        ));
    }
    for (var_name, header_name) in &rules.headers {
        let var = sanitize_js_ident(var_name);
        let header_lower = header_name.to_lowercase();
        group_body.push_str(&format!(
            "      {{ const _hk = Object.keys(res.headers || {{}}).find(k => k.toLowerCase() === '{}'); if (_hk) {{ __ctx_var_{} = res.headers[_hk]; }} }}\n",
            js_escape_sq(&header_lower), var
        ));
    }
    if !rules.body_fields.is_empty() {
        group_body.push_str("      try { let __body_json = JSON.parse(res.body || 'null');\n");
        for (var_name, dotted) in &rules.body_fields {
            let var = sanitize_js_ident(var_name);
            // Walk the path one segment at a time so a missing
            // intermediate key short-circuits to undefined.
            let segments: Vec<String> =
                dotted.split('.').map(|s| format!("['{}']", js_escape_sq(s))).collect();
            let accessor = format!("__body_json{}", segments.join(""));
            group_body.push_str(&format!(
                "        try {{ const __v = {}; if (__v !== undefined && __v !== null) __ctx_var_{} = String(__v); }} catch(e) {{}}\n",
                accessor, var
            ));
        }
        group_body.push_str("      } catch(e) {}\n");
    }
    // Round 39 — promote the captured-var references to `let` so they
    // live across iterations / checks in the same group. Done at the
    // start of the next request's substitution by referring directly
    // to `__ctx_var_X` / `__ctx_cookie_X` (which we declared via
    // `__ctx_vars = {}` + writes above).
    let _ = group_body;
}

/// Method-aware call for a multipart upload on the k6 path: `http.post`
/// for POST (unchanged), `http.request` for every other method (#1766).
fn upload_call(method: &str, url: &str, form_name: &str, params_js: &str) -> String {
    if method == "POST" {
        format!("http.post(`{}`, {}, {})", url, form_name, params_js)
    } else {
        format!(
            "http.request('{}', `{}`, {}, {})",
            js_escape_sq(method),
            url,
            form_name,
            params_js
        )
    }
}

/// Why a `path` cannot be sent identically by k6, if it cannot.
///
/// k6 hands the URL to Go, which keeps `!$&'()*+,;=:@[]` and `%XX` in a path
/// as written but re-encodes everything else. The native executor's URL
/// parser (the `url` crate) leaves some of those characters alone (`|`), so
/// the two would send different targets; refuse rather than differ.
const GO_PATH_SAFE: &str = "-._~%!$&'()*+,;=:@[]/";

/// Percent-encode a `path` the way the native executor's URL parser does for
/// an http(s) request target, so the k6 path sends the same bytes:
///
/// - path part: controls, space, `"`, `<`, `>`, `^`, backtick, `{`, `}` and
///   non-ASCII are encoded, `\` becomes `/`;
/// - query part (after the first `?`): controls, space, `"`, `<`, `>`, `'`
///   and non-ASCII are encoded;
/// - a fragment (`#...`) is dropped, and tab, CR and LF are removed;
/// - `%XX` and `${...}` chain tokens are kept.
///
/// Fails for a character in the path part that k6 would encode differently.
fn encode_target_like_native(path: &str) -> std::result::Result<String, String> {
    let mut out = String::with_capacity(path.len());
    let mut in_query = false;
    let mut rest = path;
    while !rest.is_empty() {
        // Keep a chain token whole.
        if let Some(tail) = rest.strip_prefix("${") {
            if let Some(end) = tail.find('}') {
                out.push_str(&rest[..end + 3]);
                rest = &tail[end + 1..];
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        rest = &rest[ch.len_utf8()..];
        match ch {
            '#' => break,
            '\t' | '\r' | '\n' => {}
            '?' if !in_query => {
                in_query = true;
                out.push('?');
            }
            '\\' if !in_query => out.push('/'),
            ' ' | '"' | '<' | '>' => out.push_str(&format!("%{:02X}", ch as u32)),
            '\'' if in_query => out.push_str("%27"),
            '^' | '`' | '{' | '}' if !in_query => out.push_str(&format!("%{:02X}", ch as u32)),
            c if c.is_ascii() && !c.is_ascii_control() => {
                if !in_query && !c.is_ascii_alphanumeric() && !GO_PATH_SAFE.contains(c) {
                    return Err(format!(
                        "contains {c:?} in the path part, which k6 would re-encode but the native \
                         executor would not"
                    ));
                }
                out.push(c);
            }
            c if c.is_ascii() => out.push_str(&format!("%{:02X}", c as u32)),
            c => {
                let mut buf = [0u8; 4];
                for b in c.encode_utf8(&mut buf).as_bytes() {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
        }
    }
    Ok(out)
}

/// Why a `raw_path` cannot be sent as written by k6, if it cannot: a byte
/// that is not printable ASCII (k6 URLs are UTF-8 strings), or, in the path
/// part, a byte Go's URL handling would re-encode. The query part after the
/// first `?` is sent as written.
fn k6_raw_path_problem(segs: &[RawSeg]) -> Option<String> {
    let mut in_query = false;
    for seg in segs {
        let RawSeg::Bytes(bytes) = seg else {
            continue;
        };
        for (i, &b) in bytes.iter().enumerate() {
            if !(0x21..=0x7e).contains(&b) {
                return Some(format!(
                    "contains byte 0x{b:02X}, which the k6 executor cannot send (k6 URLs are UTF-8 strings)"
                ));
            }
            if in_query {
                continue;
            }
            let c = b as char;
            if c == '?' {
                in_query = true;
            } else if c == '%' {
                let ok =
                    bytes.get(i + 1..i + 3).is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit));
                if !ok {
                    return Some("has a `%` not followed by two hex digits in the path part, which k6 rejects".to_string());
                }
            } else if !c.is_ascii_alphanumeric() && !GO_PATH_SAFE.contains(c) {
                return Some(format!(
                    "contains {c:?} in the path part, which k6 would re-encode (it sends only unreserved characters, `%`, and `!$&'()*+,;=:@[]/` as written there); percent-encode it"
                ));
            }
        }
    }
    None
}

/// Generate a JavaScript expression to access a field in a parsed JSON body.
///
/// Supports three path formats:
/// - Simple key: `"name"` → `JSON.parse(r.body)['name']`
/// - Dot-notation: `"config.enabled"` → `JSON.parse(r.body)['config']['enabled']`
/// - Array bracket: `"items[].id"` → `JSON.parse(r.body)['items'][0]['id']`
fn generate_field_accessor(field_name: &str) -> String {
    // Split on dots, handling [] array notation
    let parts: Vec<&str> = field_name.split('.').collect();
    let mut expr = String::from("JSON.parse(r.body)");

    for part in &parts {
        if let Some(arr_name) = part.strip_suffix("[]") {
            // Array field — access the array then index first element
            expr.push_str(&format!("['{}'][0]", js_escape_sq(arr_name)));
        } else {
            expr.push_str(&format!("['{}']", js_escape_sq(part)));
        }
    }

    expr
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_custom_yaml() {
        let yaml = r#"
custom_checks:
  - name: "custom:pets-returns-200"
    path: /pets
    method: GET
    expected_status: 200
  - name: "custom:create-product"
    path: /api/products
    method: POST
    expected_status: 201
    body: '{"sku": "TEST-001", "name": "Test"}'
    expected_body_fields:
      - name: id
        type: integer
    expected_headers:
      content-type: "application/json"
"#;
        let config: CustomConformanceConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.custom_checks.len(), 2);
        assert_eq!(config.custom_checks[0].name, "custom:pets-returns-200");
        assert_eq!(config.custom_checks[0].expected_status, 200);
        assert_eq!(config.custom_checks[1].expected_body_fields.len(), 1);
        assert_eq!(config.custom_checks[1].expected_body_fields[0].name, "id");
        assert_eq!(config.custom_checks[1].expected_body_fields[0].field_type, "integer");
    }

    #[test]
    fn test_generate_k6_group_get() {
        let config = CustomConformanceConfig {
            custom_checks: vec![CustomCheck {
                name: "custom:test-get".to_string(),
                path: "/api/test".to_string(),
                method: "GET".to_string(),
                expected_status: 200,
                body: None,
                expected_headers: std::collections::HashMap::new(),
                expected_body_fields: vec![],
                headers: HeaderSpec::default(),
                upload: None,
                uploads: vec![],
                extract: ExtractRules::default(),
                repeat: Repeat::default(),
                ..Default::default()
            }],
            chain_iterations: 1,
        };

        let script = config.generate_k6_group("BASE_URL", &[]);
        assert!(script.contains("group('Custom'"));
        assert!(script.contains("http.get(`${BASE_URL}/api/test`)"));
        assert!(script.contains("'custom:test-get': (r) => r.status === 200"));
    }

    #[test]
    fn test_generate_k6_group_post_with_body() {
        let config = CustomConformanceConfig {
            custom_checks: vec![CustomCheck {
                name: "custom:create".to_string(),
                path: "/api/items".to_string(),
                method: "POST".to_string(),
                expected_status: 201,
                body: Some(r#"{"name": "test"}"#.to_string()),
                expected_headers: std::collections::HashMap::new(),
                expected_body_fields: vec![ExpectedBodyField {
                    name: "id".to_string(),
                    field_type: "integer".to_string(),
                }],
                headers: HeaderSpec::default(),
                upload: None,
                uploads: vec![],
                extract: ExtractRules::default(),
                repeat: Repeat::default(),
                ..Default::default()
            }],
            chain_iterations: 1,
        };

        let script = config.generate_k6_group("BASE_URL", &[]);
        assert!(script.contains("http.post("));
        assert!(script.contains("'custom:create': (r) => r.status === 201"));
        assert!(script.contains("custom:create:body:id:integer"));
        assert!(script.contains("Number.isInteger"));
    }

    #[test]
    fn test_generate_k6_group_with_header_checks() {
        let mut expected_headers = std::collections::HashMap::new();
        expected_headers.insert("content-type".to_string(), "application/json".to_string());

        let config = CustomConformanceConfig {
            custom_checks: vec![CustomCheck {
                name: "custom:header-check".to_string(),
                path: "/api/test".to_string(),
                method: "GET".to_string(),
                expected_status: 200,
                body: None,
                expected_headers,
                expected_body_fields: vec![],
                headers: HeaderSpec::default(),
                upload: None,
                uploads: vec![],
                extract: ExtractRules::default(),
                repeat: Repeat::default(),
                ..Default::default()
            }],
            chain_iterations: 1,
        };

        let script = config.generate_k6_group("BASE_URL", &[]);
        assert!(script.contains("custom:header-check:header:content-type"));
        assert!(script.contains("new RegExp('application/json')"));
    }

    #[test]
    fn test_generate_k6_group_with_custom_headers() {
        let config = CustomConformanceConfig {
            custom_checks: vec![CustomCheck {
                name: "custom:auth-test".to_string(),
                path: "/api/secure".to_string(),
                method: "GET".to_string(),
                expected_status: 200,
                body: None,
                expected_headers: std::collections::HashMap::new(),
                expected_body_fields: vec![],
                headers: HeaderSpec::default(),
                upload: None,
                uploads: vec![],
                extract: ExtractRules::default(),
                repeat: Repeat::default(),
                ..Default::default()
            }],
            chain_iterations: 1,
        };

        let custom_headers = vec![("Authorization".to_string(), "Bearer token123".to_string())];
        let script = config.generate_k6_group("BASE_URL", &custom_headers);
        assert!(script.contains("'Authorization': 'Bearer token123'"));
    }

    #[test]
    fn test_failure_capture_emitted() {
        let config = CustomConformanceConfig {
            custom_checks: vec![CustomCheck {
                name: "custom:capture-test".to_string(),
                path: "/api/test".to_string(),
                method: "GET".to_string(),
                expected_status: 200,
                body: None,
                expected_headers: {
                    let mut m = std::collections::HashMap::new();
                    m.insert("X-Rate-Limit".to_string(), ".*".to_string());
                    m
                },
                expected_body_fields: vec![ExpectedBodyField {
                    name: "id".to_string(),
                    field_type: "integer".to_string(),
                }],
                headers: HeaderSpec::default(),
                upload: None,
                uploads: vec![],
                extract: ExtractRules::default(),
                repeat: Repeat::default(),
                ..Default::default()
            }],
            chain_iterations: 1,
        };

        let script = config.generate_k6_group("BASE_URL", &[]);
        // Status check should call __captureFailure on failure
        assert!(
            script.contains("__captureFailure('custom:capture-test', res, 'status === 200')"),
            "Status check should emit __captureFailure"
        );
        // Header check should call __captureFailure on failure
        assert!(
            script.contains("__captureFailure('custom:capture-test:header:X-Rate-Limit'"),
            "Header check should emit __captureFailure"
        );
        // Body field check should call __captureFailure on failure
        assert!(
            script.contains("__captureFailure('custom:capture-test:body:id:integer'"),
            "Body field check should emit __captureFailure"
        );
    }

    #[test]
    fn test_from_file_nonexistent() {
        let result = CustomConformanceConfig::from_file(Path::new("/nonexistent/file.yaml"));
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Failed to read custom conformance file"));
    }

    #[test]
    fn test_generate_k6_group_delete() {
        let config = CustomConformanceConfig {
            custom_checks: vec![CustomCheck {
                name: "custom:delete-item".to_string(),
                path: "/api/items/1".to_string(),
                method: "DELETE".to_string(),
                expected_status: 204,
                body: None,
                expected_headers: std::collections::HashMap::new(),
                expected_body_fields: vec![],
                headers: HeaderSpec::default(),
                upload: None,
                uploads: vec![],
                extract: ExtractRules::default(),
                repeat: Repeat::default(),
                ..Default::default()
            }],
            chain_iterations: 1,
        };

        let script = config.generate_k6_group("BASE_URL", &[]);
        assert!(script.contains("http.del("));
        assert!(script.contains("r.status === 204"));
    }

    #[test]
    fn test_field_accessor_simple() {
        assert_eq!(generate_field_accessor("name"), "JSON.parse(r.body)['name']");
    }

    #[test]
    fn test_field_accessor_nested_dot() {
        assert_eq!(
            generate_field_accessor("config.enabled"),
            "JSON.parse(r.body)['config']['enabled']"
        );
    }

    #[test]
    fn test_field_accessor_array_bracket() {
        assert_eq!(generate_field_accessor("items[].id"), "JSON.parse(r.body)['items'][0]['id']");
    }

    #[test]
    fn test_field_accessor_deep_nested() {
        assert_eq!(generate_field_accessor("a.b.c"), "JSON.parse(r.body)['a']['b']['c']");
    }

    #[test]
    fn test_generate_k6_nested_body_fields() {
        let config = CustomConformanceConfig {
            custom_checks: vec![CustomCheck {
                name: "custom:nested".to_string(),
                path: "/api/data".to_string(),
                method: "GET".to_string(),
                expected_status: 200,
                body: None,
                expected_headers: std::collections::HashMap::new(),
                expected_body_fields: vec![
                    ExpectedBodyField {
                        name: "count".to_string(),
                        field_type: "integer".to_string(),
                    },
                    ExpectedBodyField {
                        name: "results[].name".to_string(),
                        field_type: "string".to_string(),
                    },
                ],
                headers: HeaderSpec::default(),
                upload: None,
                uploads: vec![],
                extract: ExtractRules::default(),
                repeat: Repeat::default(),
                ..Default::default()
            }],
            chain_iterations: 1,
        };

        let script = config.generate_k6_group("BASE_URL", &[]);
        // Simple field should use direct bracket access
        assert!(script.contains("JSON.parse(r.body)['count']"));
        // Nested array field should use [0] for array traversal
        assert!(script.contains("JSON.parse(r.body)['results'][0]['name']"));
    }

    // ---- #1766 / #1767 unit tests ----

    fn parse(yaml: &str) -> CustomConformanceConfig {
        serde_yaml::from_str(yaml).expect("yaml parses")
    }

    #[test]
    fn headers_accept_a_map_and_an_ordered_list() {
        let c = parse(
            "custom_checks:\n  - {name: a, method: GET, path: /, expected_status: 200, headers: {B: '2', A: '1'}}\n  - {name: b, method: GET, path: /, expected_status: 200, headers: [[B, '2'], [A, '1'], [b, '3']]}\n",
        );
        let map = &c.custom_checks[0].headers;
        assert!(!map.is_list());
        // A map has no order of its own: sorted, so output is deterministic.
        assert_eq!(map.pairs(), vec![("A".into(), "1".into()), ("B".into(), "2".into())]);
        let list = &c.custom_checks[1].headers;
        assert!(list.is_list());
        assert_eq!(
            list.pairs(),
            vec![
                ("B".into(), "2".into()),
                ("A".into(), "1".into()),
                ("b".into(), "3".into())
            ]
        );
        assert_eq!(list.first_repeated_name().as_deref(), Some("b"));
        assert_eq!(map.first_repeated_name(), None);
    }

    #[test]
    fn header_values_written_as_plain_scalars_are_text() {
        // `#[serde(untagged)]` used to reject every one of these with "data did
        // not match any variant of untagged enum HeaderSpec".
        let c = parse(
            "custom_checks:\n  - {name: a, method: GET, path: /, expected_status: 200, headers: {Content-Length: 3, X-Flag: true, X-Empty: '', X-Ver: 1.10}}\n\
             \x20 - {name: b, method: GET, path: /, expected_status: 200, headers: [[Content-Length, 3], [X-A, abc]]}\n",
        );
        assert_eq!(
            c.custom_checks[0].headers.pairs(),
            vec![
                ("Content-Length".into(), "3".into()),
                ("X-Empty".into(), "".into()),
                ("X-Flag".into(), "true".into()),
                // A number loses YAML's spelling of it: 1.10 is the number 1.1.
                ("X-Ver".into(), "1.1".into())
            ]
        );
        assert_eq!(
            c.custom_checks[1].headers.pairs(),
            vec![
                ("Content-Length".into(), "3".into()),
                ("X-A".into(), "abc".into())
            ]
        );
        // Still refused, now with a message that says what to write.
        let err = serde_yaml::from_str::<CustomConformanceConfig>(
            "custom_checks:\n  - {name: a, method: GET, path: /, expected_status: 200, headers: {X-Null: null}}\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("is empty (null); write two quotes"), "{err}");
        let err = serde_yaml::from_str::<CustomConformanceConfig>(
            "custom_checks:\n  - {name: a, method: GET, path: /, expected_status: 200, headers: 'text/plain'}\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("expected a `name: value` map of request headers"), "{err}");
    }

    #[test]
    fn decode_raw_path_handles_hex_escapes_and_rejects_bad_input() {
        assert_eq!(decode_raw_path("/a\\xE9\\xc0\\xAFb").unwrap(), b"/a\xE9\xC0\xAFb".to_vec());
        assert_eq!(decode_raw_path("/a\\\\b").unwrap(), b"/a\\b".to_vec());
        assert_eq!(decode_raw_path("/na\u{ef}ve").unwrap(), "/na\u{ef}ve".as_bytes().to_vec());
        assert!(decode_raw_path("/a\\xZZ").unwrap_err().contains("hex"));
        assert!(decode_raw_path("/a\\x4").unwrap_err().contains("hex"));
        assert!(decode_raw_path("/a\\q").unwrap_err().contains("only"));
        assert!(decode_raw_path("a").unwrap_err().contains("start with"));
        assert!(decode_raw_path("/a b").unwrap_err().contains("0x20"));
        assert!(decode_raw_path("/a\\x0Ab").unwrap_err().contains("0x0A"));
    }

    #[test]
    fn k6_script_sends_a_body_with_headers_on_every_method() {
        for (m, helper) in [
            ("DELETE", "http.request('DELETE', `${BASE_URL}/p`, `<a/>`, { headers:"),
            ("OPTIONS", "http.request('OPTIONS', `${BASE_URL}/p`, `<a/>`, { headers:"),
            ("HEAD", "http.request('HEAD', `${BASE_URL}/p`, `<a/>`, { headers:"),
            ("GET", "http.request('GET', `${BASE_URL}/p`, `<a/>`, { headers:"),
            ("PUT", "http.put(`${BASE_URL}/p`, `<a/>`, { headers:"),
        ] {
            let config = parse(&format!(
                "custom_checks:\n  - {{name: 'custom:x', method: {m}, path: /p, expected_status: 200, headers: {{Content-Type: application/xml}}, body: '<a/>'}}\n"
            ));
            let script = config.generate_k6_group("BASE_URL", &[]);
            assert!(script.contains(helper), "{m}: {script}");
            assert!(script.contains("'Content-Type': 'application/xml'"), "{m}: {script}");
        }
    }

    #[test]
    fn k6_script_bodyless_delete_and_options_put_headers_in_the_params_slot() {
        let config = parse(
            "custom_checks:\n  - {name: 'custom:d', method: DELETE, path: /p, expected_status: 200, headers: {X-A: '1'}}\n  - {name: 'custom:o', method: OPTIONS, path: /p, expected_status: 200, headers: {X-A: '1'}}\n",
        );
        let script = config.generate_k6_group("BASE_URL", &[]);
        assert!(script.contains("http.del(`${BASE_URL}/p`, null, { headers:"), "{script}");
        assert!(script.contains("http.options(`${BASE_URL}/p`, null, { headers:"), "{script}");
    }

    #[test]
    fn k6_script_upload_honours_the_method() {
        let config = parse(
            "custom_checks:\n  - name: 'custom:u'\n    method: PUT\n    path: /u\n    expected_status: 200\n    upload: {path: /nonexistent/f.bin}\n",
        );
        let script = config.generate_k6_group("BASE_URL", &[]);
        assert!(script.contains("http.request('PUT', `${BASE_URL}/u`, __form_0,"), "{script}");
        assert!(!script.contains("http.post("), "{script}");
    }

    #[test]
    fn k6_script_encodes_a_literal_space_like_the_native_url_parser() {
        let config = parse(
            "custom_checks:\n  - name: 'custom:s'\n    method: GET\n    path: '/sp?p={\"a\":\"b\", \"c\":1}&x=${var:t}'\n    expected_status: 200\n",
        );
        let script = config.generate_k6_group("BASE_URL", &[]);
        assert!(
            script.contains("/sp?p={%22a%22:%22b%22,%20%22c%22:1}&x=${__ctx_var_t}"),
            "{script}"
        );
        assert_eq!(
            encode_target_like_native("/na\u{ef}ve?q=a b%20c").unwrap(),
            "/na%C3%AFve?q=a%20b%20c"
        );
    }

    #[test]
    fn k6_script_keeps_cr_in_inline_bodies() {
        // A literal CR inside a JS template literal is normalized to LF.
        let config = parse(
            "custom_checks:\n  - {name: 'custom:c', method: POST, path: /p, expected_status: 200, headers: {Content-Type: text/plain}, body: \"a\\r\\nb\"}\n",
        );
        let script = config.generate_k6_group("BASE_URL", &[]);
        assert!(script.contains("`a\\r\nb`"), "{script}");
        assert!(!script.contains('\r'), "no literal CR may reach the script");
    }

    #[test]
    fn k6_script_emits_open_for_body_file_and_defaults_octet_stream() {
        let dir = std::env::temp_dir().join(format!("mf-bodyfile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b.bin"), b"\xff\x00").unwrap();
        std::fs::write(
            dir.join("c.yaml"),
            "custom_checks:\n  - {name: 'custom:f', method: DELETE, path: /f, expected_status: 200, body_file: b.bin}\n",
        )
        .unwrap();
        let config = CustomConformanceConfig::from_file(&dir.join("c.yaml")).unwrap();
        let emit = config.emit_k6_with_options("BASE_URL", &[], false);
        let abs = std::fs::canonicalize(dir.join("b.bin")).unwrap();
        assert!(
            emit.init_code
                .contains(&format!("const __body_0 = open('{}', 'b');", abs.display())),
            "{}",
            emit.init_code
        );
        assert!(emit.group_body.contains("http.request('DELETE', `${BASE_URL}/f`, __body_0,"));
        assert!(emit.group_body.contains("'Content-Type': 'application/octet-stream'"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn validate_for_k6_rejects_repeats_and_raw_bytes_but_allows_ascii_raw_path() {
        let rep = parse(
            "custom_checks:\n  - {name: 'custom:r', method: GET, path: /, expected_status: 200, headers: [[A, '1'], [a, '2']]}\n",
        );
        assert!(rep.validate_for_k6().unwrap_err().to_string().contains("more than once"));
        let raw = parse(
            "custom_checks:\n  - {name: 'custom:r', method: GET, raw_path: '/a\\xE9', expected_status: 200}\n",
        );
        assert!(raw.validate_for_k6().unwrap_err().to_string().contains("0xE9"));
        let ok = parse(
            "custom_checks:\n  - {name: 'custom:r', method: GET, raw_path: '/a\\x41?q={\"a\":1}', expected_status: 200}\n",
        );
        ok.validate_for_k6().unwrap();
        let script = ok.generate_k6_group("BASE_URL", &[]);
        assert!(script.contains("${BASE_URL}/aA?q={\"a\":1}"), "{script}");
    }

    #[test]
    fn k6_script_substitutes_chain_tokens_in_raw_path() {
        let c = parse(
            "custom_checks:\n  - {name: 'custom:r', method: GET, raw_path: '/a/${var:t}?q=1', expected_status: 200}\n",
        );
        let script = c.generate_k6_group("BASE_URL", &[]);
        assert!(script.contains("let __ctx_var_t = '';"), "{script}");
        assert!(script.contains("${BASE_URL}/a/${__ctx_var_t}?q=1"), "{script}");
    }

    #[test]
    fn header_values_with_line_breaks_are_refused_at_load() {
        let c = parse(
            "custom_checks:\n  - name: 'custom:h'\n    method: GET\n    path: /\n    expected_status: 200\n    headers:\n      - ['X-A', \"a\\r\\nX-Evil: 1\"]\n",
        );
        let err = c.validate().unwrap_err().to_string();
        assert!(err.contains("CR, LF or NUL"), "{err}");
    }

    #[test]
    fn chain_token_text_cannot_break_out_of_the_template_literal() {
        // An unknown token used to be copied raw, so a backtick or a nested
        // `${` in it closed the literal or started an interpolation.
        let out = substitute_chain_tokens("${x`); console.log('BREAKOUT'); //}");
        assert_eq!(out, "\\${x\\`); console.log('BREAKOUT'); //}");
        let out = substitute_chain_tokens("/b${a${console.log(1)}");
        assert_eq!(out, "/b\\${a\\${console.log(1)}");
        // Unterminated: the rest is escaped too.
        assert_eq!(substitute_chain_tokens("a${b${c"), "a\\${b\\${c");
        // Known tokens still interpolate, and only as sanitized identifiers.
        assert_eq!(substitute_chain_tokens("${var:a-b}"), "${__ctx_var_a_b}");
    }

    #[test]
    fn names_and_assertion_keys_cannot_break_out_of_the_script() {
        let c = parse(
            r#"
custom_checks:
  - name: "custom:a\nconsole.log('BREAKOUT');//\u2028console.log('BREAKOUT2')"
    method: POST
    path: /p
    expected_status: 200
    upload: {path: /nonexistent/f.bin}
    expected_headers: {"X'); console.log('BREAKOUT3'); //": '.*'}
    expected_body_fields:
      - {name: "a'] ); console.log('BREAKOUT4'); //", type: "string'); console.log('BREAKOUT5'); //"}
"#,
        );
        let emit = c.emit_k6_with_options("BASE_URL", &[], true);
        let all = format!("{}{}", emit.init_code, emit.group_body);
        assert!(
            !all.lines().any(|l| l.trim_start().starts_with("console.log('BREAKOUT")),
            "{all}"
        );
        assert!(!all.contains('\u{2028}'), "U+2028 must be escaped");
        // Mid-line breakouts: the quote that would close a string literal
        // must be escaped wherever a key or name is placed in one.
        for needle in ["'); console.log(", "'] ); console.log("] {
            for (at, _) in all.match_indices(needle) {
                assert!(all[..at].ends_with('\\'), "unescaped quote before {needle:?}:\n{all}");
            }
        }
        assert_eq!(comment_safe("a\nb\r\u{2028}c\u{2029}"), "a b  c ");
    }

    #[test]
    fn raw_path_template_finds_tokens_before_decoding_escapes() {
        assert_eq!(
            parse_raw_path_template("/a/\\x24{var:t}/${var:t}?q=\\xE9").unwrap(),
            vec![
                RawSeg::Bytes(b"/a/${var:t}/".to_vec()),
                RawSeg::Token("var:t".into()),
                RawSeg::Bytes(b"?q=\xE9".to_vec()),
            ]
        );
        // Unterminated `${` is plain text.
        assert_eq!(
            parse_raw_path_template("/a${b").unwrap(),
            vec![RawSeg::Bytes(b"/a${b".to_vec())]
        );
        // Captured values go in as literal bytes and the result is validated.
        let segs = parse_raw_path_template("/a/${var:t}").unwrap();
        assert_eq!(render_raw_path(&segs, |_| b"\\x41".to_vec()).unwrap(), b"/a/\\x41".to_vec());
        assert!(render_raw_path(&segs, |_| b"x y".to_vec()).unwrap_err().contains("0x20"));
    }

    #[test]
    fn k6_script_keeps_an_escaped_dollar_in_raw_path_literal() {
        // On k6 `\x24{var:t}` must be the literal text, not a chain token.
        let c = parse(
            "custom_checks:\n  - {name: 'custom:r', method: GET, raw_path: '/a/\\x24{var:t}', expected_status: 200}\n",
        );
        let script = c.generate_k6_group("BASE_URL", &[]);
        assert!(script.contains("${BASE_URL}/a/\\${var:t}`"), "{script}");
        assert!(!script.contains("__ctx_var_t"), "{script}");
    }

    #[test]
    fn k6_refuses_raw_path_bytes_go_would_reencode_in_the_path_but_not_the_query() {
        let bad = parse(
            "custom_checks:\n  - {name: 'custom:r', method: GET, raw_path: '/a{b}|c\"d^e\\\\f', expected_status: 200}\n",
        );
        let err = bad.validate_for_k6().unwrap_err().to_string();
        assert!(err.contains("path part") && err.contains("percent-encode"), "{err}");
        for ch in ['{', '}', '|', '"', '^', '\\', '`', '<', '>', '#', '%'] {
            let raw = if ch == '\\' {
                "/a\\\\b".to_string()
            } else {
                format!("/a{ch}b")
            };
            let segs = parse_raw_path_template(&raw).unwrap();
            assert!(
                k6_raw_path_problem(&segs).is_some(),
                "{ch:?} in the path part must be refused"
            );
        }
        // Allowed in the path part, and anything printable in the query.
        for ok in ["/a-._~%41!$&'()*+,;=:@[]/b", "/a?x={a}|b\"c^d`e\\\\f g#h"] {
            let ok = ok.replace(' ', "");
            let segs = parse_raw_path_template(&ok).unwrap();
            assert_eq!(k6_raw_path_problem(&segs), None, "{ok}");
        }
    }

    /// The encoder must agree with the `url` crate (what reqwest uses) for
    /// every ASCII character, in the path and in the query.
    #[test]
    fn encode_target_like_native_matches_the_url_crate_for_every_ascii_char() {
        for b in 0u8..=0x7f {
            let c = b as char;
            if matches!(c, '?' | '#') {
                continue;
            }
            // Path part.
            let input = format!("/p{c}x");
            let native = url::Url::parse(&format!("http://h{input}")).unwrap().path().to_string();
            match encode_target_like_native(&input) {
                Ok(ours) => assert_eq!(ours, native, "path char 0x{b:02X}"),
                Err(_) => {
                    // Refused only where k6 and the url crate would differ:
                    // the url crate leaves the character as it is.
                    assert_eq!(native, input, "path char 0x{b:02X} refused but native encodes it");
                    assert!(!c.is_ascii_alphanumeric() && !GO_PATH_SAFE.contains(c), "0x{b:02X}");
                }
            }
            // Query part.
            let input = format!("/p?q{c}x");
            let u = url::Url::parse(&format!("http://h{input}")).unwrap();
            let native = format!("{}?{}", u.path(), u.query().unwrap_or(""));
            assert_eq!(encode_target_like_native(&input).unwrap(), native, "query char 0x{b:02X}");
        }
        // Non-ASCII, fragment, and a token kept whole.
        assert_eq!(encode_target_like_native("/\u{fc}?q=\u{fc}#frag").unwrap(), "/%C3%BC?q=%C3%BC");
        assert_eq!(
            encode_target_like_native("/a/${var:t}?q=${var:u}").unwrap(),
            "/a/${var:t}?q=${var:u}"
        );
    }
}
