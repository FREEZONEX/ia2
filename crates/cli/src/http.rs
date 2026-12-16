//! HTTP plumbing shared by every online subcommand: a direct HTTP
//! agent, JSON/text verb helpers that PRESERVE the server's error body,
//! the `--project` routing header, and exit-code mapping.
//!
//! The error contract (see `MEMORY/principles.md`): the server writes
//! human-actionable error bodies ("missing field `application`", …).
//! Every helper here surfaces that body verbatim and maps the HTTP
//! status onto the CLI's exit-code convention:
//!   * 4xx — the request was wrong (fixable by the caller) → exit 2
//!   * 5xx — the server failed → exit 3
//!   * transport (refused / timeout / DNS) → exit 3

use anyhow::{Context, Result};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::{header, Request};
use hyper_util::client::legacy::{connect::HttpConnector, Client as HttpClient};
use hyper_util::rt::{TokioExecutor, TokioTimer};
use std::{sync::OnceLock, time::Duration};

/// Base URL + routing context for one CLI invocation. Built once in
/// `main` from the global `--server` / `--project` flags and threaded
/// through every command so there is exactly one place that speaks HTTP.
#[derive(Clone, Debug)]
pub(crate) struct Client {
    pub server: String,
    pub project: Option<String>,
    run_id: Option<String>,
}

/// A failed HTTP call, with everything the agent needs to fix it.
#[derive(Debug)]
pub(crate) enum ApiError {
    /// The server answered with a non-2xx status. `body` is the
    /// server's error text (its whole point is to be shown).
    Status {
        method: &'static str,
        url: String,
        code: u16,
        body: String,
    },
    /// A complete response was not received. The server may have applied a write.
    Transport {
        method: &'static str,
        url: String,
        detail: String,
    },
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Status {
                method,
                url,
                code,
                body,
            } => {
                let body = body.trim();
                if body.is_empty() {
                    write!(f, "{method} {url}: HTTP {code}")
                } else {
                    write!(f, "{method} {url}: HTTP {code}\n{body}")
                }
            }
            ApiError::Transport {
                method,
                url,
                detail,
            } => {
                write!(f, "{method} {url}: {detail}")?;
                if *method != "GET" {
                    write!(
                        f,
                        "\nNo complete receipt. Check the actual state before retrying."
                    )?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ApiError {}

impl ApiError {
    /// CLI exit code for this failure: 2 when the caller can fix the
    /// request (4xx), 3 when the infrastructure is at fault.
    pub fn exit_code(&self) -> i32 {
        match self {
            ApiError::Status { code, .. } if (400..500).contains(code) => 2,
            _ => 3,
        }
    }
}

/// A caller-fixable input problem (bad resource path, unreadable
/// `--from` file, malformed JSON body). Exits 2, like clap usage
/// errors — distinct from infrastructure failures (exit 3).
#[derive(Debug)]
pub(crate) struct UsageError(pub anyhow::Error);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for UsageError {}

impl UsageError {
    pub fn wrap(e: anyhow::Error) -> anyhow::Error {
        anyhow::Error::new(UsageError(e))
    }
}

/// Request body variants the IA2 API actually uses.
pub(crate) enum Body<'a> {
    None,
    Json(&'a serde_json::Value),
    /// POU source — `save_pou` takes text/plain, not JSON.
    Text(&'a str),
}

impl Client {
    pub fn new(server: String, project: Option<String>) -> Self {
        Self {
            server,
            project,
            run_id: None,
        }
    }

    /// Limit subsequent observations and commands to the same program.
    pub fn for_run(&self, response: &serde_json::Value) -> Result<Self> {
        let id = response
            .get("run_id")
            .and_then(|v| v.as_str())
            .filter(|id| !id.is_empty())
            .context("no run_id in the server response, refusing unguarded commands")?;
        Ok(Self {
            run_id: Some(id.to_owned()),
            ..self.clone()
        })
    }

    pub fn is_scoped(&self) -> bool {
        self.run_id.is_some()
    }

    /// Absolute URL for an API path (`/api/...`).
    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.server, path)
    }

    pub fn get(&self, path: &str) -> Result<serde_json::Value> {
        self.request("GET", path, Body::None, None)
    }

    pub fn post(&self, path: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
        self.post_as(path, body)
    }

    /// Decode large structured replies directly. A temporary JSON object
    /// tree would duplicate every row before deserializing the report.
    pub fn post_as<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<T> {
        let (bytes, _) = self.request_bytes("POST", path, Body::Json(body), None, &[])?;
        decode(&bytes, path)
    }

    pub fn delete(&self, path: &str) -> Result<serde_json::Value> {
        self.request("DELETE", path, Body::None, None)
    }

    /// Does the resource answer 2xx to GET? 404 → Ok(false); any other
    /// failure (transport, 5xx, 4xx≠404) propagates, so "server down"
    /// never masquerades as "doesn't exist yet".
    pub fn exists(&self, path: &str) -> Result<bool> {
        match self.get(path) {
            Ok(_) => Ok(true),
            Err(e) => match e.downcast_ref::<ApiError>() {
                Some(ApiError::Status { code: 404, .. }) => Ok(false),
                _ => Err(e),
            },
        }
    }

    /// One HTTP round-trip. `timeout` overrides the default 30 s (the
    /// deploy path passes 600 s — tar+ssh can take minutes).
    pub fn request(
        &self,
        method: &str,
        path: &str,
        body: Body<'_>,
        timeout: Option<std::time::Duration>,
    ) -> Result<serde_json::Value> {
        self.request_versioned(method, path, body, timeout, &[])
            .map(|(body, _)| body)
    }

    /// Optional conditional action. Omission preserves the old raw request.
    pub fn request_matched(
        &self,
        method: &str,
        path: &str,
        body: Body<'_>,
        timeout: Option<std::time::Duration>,
        if_match: Option<&str>,
    ) -> Result<serde_json::Value> {
        let version = if_match.map(read_if_match).transpose()?;
        let condition = version.as_deref().map(|value| ("If-Match", value));
        self.request_versioned(method, path, body, timeout, condition.as_slice())
            .map(|(value, _)| value)
    }

    /// Return the version of this specific response, never a shared cache.
    pub fn request_versioned(
        &self,
        method: &str,
        path: &str,
        body: Body<'_>,
        timeout: Option<std::time::Duration>,
        headers: &[(&str, &str)],
    ) -> Result<(serde_json::Value, Option<String>)> {
        let (bytes, etag) = self.request_bytes(method, path, body, timeout, headers)?;
        Ok((decode(&bytes, path)?, etag))
    }

    /// Keep the CLI's pretty rendering for ordinary resources. A checkpoint
    /// contains both the original file and its decoded values. Validate that
    /// envelope in place without constructing another copy of every slot.
    pub fn print_reply(
        &self,
        method: &str,
        path: &str,
        body: Body<'_>,
        if_match: Option<&str>,
        etag_file: Option<&std::path::Path>,
    ) -> Result<i32> {
        use std::io::Write;
        let version = if_match.map(read_if_match).transpose()?;
        let condition = version.as_deref().map(|value| ("If-Match", value));
        let (bytes, etag) = self.request_bytes(method, path, body, None, condition.as_slice())?;
        if checkpoint_export(method, path) {
            let value: &serde_json::value::RawValue = decode(&bytes, path)?;
            save_response_etag(etag_file, etag)?;
            let mut output = std::io::stdout().lock();
            writeln!(output, "{}", value.get())?;
            return Ok(0);
        }
        let value: serde_json::Value = decode(&bytes, path)?;
        save_response_etag(etag_file, etag)?;
        print_json(&value)
    }

    fn request_bytes(
        &self,
        method: &str,
        path: &str,
        body: Body<'_>,
        timeout: Option<Duration>,
        headers: &[(&str, &str)],
    ) -> Result<(Bytes, Option<String>)> {
        let url = self.url(path);
        // `method` lives for the whole error's lifetime; leak-free
        // static mapping for the common verbs.
        let method_static: &'static str = match method.to_ascii_uppercase().as_str() {
            "GET" => "GET",
            "POST" => "POST",
            "PUT" => "PUT",
            "DELETE" => "DELETE",
            "PATCH" => "PATCH",
            other => anyhow::bail!("unsupported HTTP method `{other}`"),
        };

        let mut req = Request::builder().method(method_static).uri(&url);
        if let Some(p) = &self.project {
            let encoded =
                percent_encoding::utf8_percent_encode(p, percent_encoding::NON_ALPHANUMERIC);
            req = req
                .header("X-IA2-Project", encoded.to_string())
                .header("X-IA2-Project-Encoding", "percent");
        }
        // ADR-0002 requires CLI write attribution on both HTTP hosts.
        if let Some(id) = &self.run_id {
            req = req.header("X-IA2-Run-Id", id);
        }
        req = req.header("X-IA2-Origin", "cs");
        for &(key, value) in headers {
            req = req.header(key, value);
        }
        let payload = match body {
            Body::None => Bytes::new(),
            Body::Json(v) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Bytes::from(serde_json::to_vec(v)?)
            }
            Body::Text(s) => {
                req = req.header(header::CONTENT_TYPE, "text/plain");
                Bytes::copy_from_slice(s.as_bytes())
            }
        };
        let request = req
            .body(Full::new(payload))
            .context("building HTTP request")?;
        let response = send(request, timeout.unwrap_or(Duration::from_secs(30))).map_err(|e| {
            let connecting = e
                .downcast_ref::<hyper_util::client::legacy::Error>()
                .is_some_and(|error| error.is_connect());
            ApiError::Transport {
                method: method_static,
                url: url.clone(),
                detail: if connecting {
                    format!("{e:#}\n(is the server running?)")
                } else {
                    format!("{e:#}")
                },
            }
        })?;
        let (parts, bytes) = response.into_parts();
        if !parts.status.is_success() {
            return Err(ApiError::Status {
                method: method_static,
                url,
                code: parts.status.as_u16(),
                body: String::from_utf8_lossy(&bytes).into_owned(),
            }
            .into());
        }
        let etag = parts
            .headers
            .get(header::ETAG)
            .or_else(|| parts.headers.get("X-IA2-Version"))
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        Ok((bytes, etag))
    }
}

fn decode<'a, T: serde::Deserialize<'a>>(bytes: &'a [u8], path: &str) -> Result<T> {
    let text =
        std::str::from_utf8(bytes).with_context(|| format!("decoding response from {path}"))?;
    serde_json::from_str(if text.trim().is_empty() { "null" } else { text })
        .with_context(|| format!("decoding JSON from {path} (got: {})", truncate(text, 200)))
}

fn checkpoint_export(method: &str, path: &str) -> bool {
    method == "GET"
        && matches!(
            path.split_once('?').map_or(path, |(route, _)| route),
            "/api/runtime/retain/checkpoint" | "/retain/checkpoint"
        )
}

pub(crate) fn save_response_etag(
    file: Option<&std::path::Path>,
    etag: Option<String>,
) -> Result<()> {
    if let Some(file) = file {
        let tag = etag.ok_or_else(|| {
            UsageError::wrap(anyhow::anyhow!(
                "this resource/server does not provide an ETag"
            ))
        })?;
        write_etag_file(file, &tag)
            .with_context(|| format!("writing {}", file.display()))
            .map_err(UsageError::wrap)?;
    }
    Ok(())
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut end = n;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// Pretty-print a serialisable value as JSON on stdout and return the
/// clean-success exit code.
pub(crate) fn print_json<T: serde::Serialize>(v: &T) -> Result<i32> {
    use std::io::{BufWriter, Write};
    let mut out = BufWriter::with_capacity(64 * 1024, std::io::stdout().lock());
    serde_json::to_writer_pretty(&mut out, v)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(0)
}

/// Read a body from a file path, or from stdin if `from == "-"`.
pub(crate) fn read_blob(from: &str) -> Result<String> {
    use std::io::Read;
    if from == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("reading stdin")?;
        Ok(buf)
    } else {
        std::fs::read_to_string(from).with_context(|| format!("reading {from}"))
    }
}

pub(crate) fn read_if_match(argument: &str) -> Result<String> {
    let value = if let Some(file) = argument.strip_prefix('@') {
        read_blob(file)?
    } else {
        argument.to_owned()
    };
    let value = value.trim();
    if !value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .is_some_and(|s| s.bytes().all(|b| matches!(b, b'!' | b'#'..=b'~')))
    {
        return Err(UsageError::wrap(anyhow::anyhow!(
            "--if-match requires a quoted strong ETag from `cs get --etag-file FILE`"
        )));
    }
    Ok(value.to_owned())
}

pub(crate) fn write_etag_file(path: &std::path::Path, etag: &str) -> std::io::Result<()> {
    project::write_atomic(path, format!("{etag}\n"))
}

/// Read + parse a JSON body from a file path or stdin (`-`).
pub(crate) fn read_json_blob(from: &str) -> Result<serde_json::Value> {
    let text = read_blob(from)?;
    serde_json::from_str(&text).with_context(|| format!("parsing JSON from {from}"))
}

/// Tiny URL-component escaper. Encodes everything outside
/// `[A-Za-z0-9_.~-]` — notably `/`, so nested resource names travel as
/// `%2F` the way the API expects.
pub(crate) fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    // Percent-encoding is defined over BYTES. Encoding `char`s instead
    // emitted the code point: `泵` (U+6CF5) became `%6CF5`, which a server
    // reads as `%6C` + the literal `F51` — so `泵1` arrived as `lF51`, and
    // `café` as `caf%E9`, which is not valid UTF-8 at all. Silent, and only
    // for non-ASCII names, which nothing in the project store forbids.
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Share a small connection pool across calls from a command and its
/// heartbeat. Connect directly to the selected host. No proxy environment,
/// redirects or transport retries can redirect or duplicate a mutation.
struct Transport {
    io: tokio::runtime::Runtime,
    http: HttpClient<HttpConnector, Full<Bytes>>,
}

impl Transport {
    fn new() -> std::io::Result<Self> {
        let io = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let http = HttpClient::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(2)
            .retry_canceled_requests(false)
            .build_http();
        Ok(Self { io, http })
    }
}

fn send(request: Request<Full<Bytes>>, deadline: Duration) -> Result<hyper::Response<Bytes>> {
    static AGENT: OnceLock<std::io::Result<Transport>> = OnceLock::new();
    // Only successful checkpoint exports carry up to 64 MiB of escaped
    // JSON plus another structured copy and the receipt.
    let export = checkpoint_export(request.method().as_str(), request.uri().path());
    let agent = AGENT
        .get_or_init(Transport::new)
        .as_ref()
        .map_err(|e| anyhow::anyhow!("starting HTTP client: {e}"))?;
    agent.io.block_on(async {
        tokio::time::timeout(deadline, async {
            let (parts, stream) = agent.http.request(request).await?.into_parts();
            let mib = if export && parts.status.is_success() {
                192
            } else {
                32
            };
            let body = read_response(stream, mib).await?;
            Ok(hyper::Response::from_parts(parts, body))
        })
        .await
        .context("HTTP deadline exceeded")?
    })
}

async fn read_response(stream: hyper::body::Incoming, mib: usize) -> Result<Bytes> {
    use hyper::body::Body;
    let limit = mib * 1024 * 1024;
    let expected = stream.size_hint().exact().unwrap_or_default();
    if expected > limit as u64 {
        anyhow::bail!("HTTP response exceeds {mib} MiB");
    }
    let mut stream = Limited::new(stream, limit);
    let mut bytes = Vec::new();
    while let Some(frame) = stream.frame().await {
        let frame = frame.map_err(|err| {
            if err.is::<http_body_util::LengthLimitError>() {
                anyhow::anyhow!("HTTP response exceeds {mib} MiB")
            } else {
                anyhow::anyhow!("reading HTTP response: {err}")
            }
        })?;
        if let Ok(data) = frame.into_data() {
            if bytes.is_empty() && stream.is_end_stream() {
                return Ok(data);
            }
            if bytes.is_empty() {
                bytes.try_reserve_exact(expected as usize)?;
            }
            bytes.extend_from_slice(&data);
        }
    }
    Ok(bytes.into())
}

pub(crate) fn heartbeat(server: &str, session: &str, command: Option<&str>, timeout_ms: u64) {
    let client = Client::new(server.to_owned(), None);
    let payload = serde_json::json!({ "command": command, "session": session });
    let _ = client.request(
        "POST",
        "/api/agent/heartbeat",
        Body::Json(&payload),
        Some(Duration::from_millis(timeout_ms)),
    );
}

#[cfg(test)]
mod tests {
    use super::url_encode;

    #[test]
    fn unreserved_characters_pass_through() {
        assert_eq!(url_encode("pump1"), "pump1");
        assert_eq!(url_encode("a_b.c-d~e"), "a_b.c-d~e");
    }

    /// The defect: percent-encoding is over bytes, not chars. Encoding the
    /// code point produced `%6CF5` for `泵` — a server decodes `%6C` and
    /// leaves `F5` literal, so the name it looks up is not the name asked
    /// for. Nothing in the project store restricts names to ASCII.
    #[test]
    fn non_ascii_names_encode_as_utf8_bytes() {
        assert_eq!(url_encode("泵1"), "%E6%B3%B51");
        assert_eq!(url_encode("café"), "caf%C3%A9");
        // Round-trips through a standard decoder back to the original.
        assert_eq!(
            String::from_utf8(percent_decode(&url_encode("总览"))).unwrap(),
            "总览"
        );
    }

    #[test]
    fn reserved_and_space_are_escaped() {
        assert_eq!(url_encode("a b"), "a%20b");
        assert_eq!(url_encode("a/b"), "a%2Fb");
        assert_eq!(url_encode("a?b#c"), "a%3Fb%23c");
    }

    /// Minimal decoder — deliberately not the encoder's inverse by
    /// construction, so the round-trip above is a real check.
    fn percent_decode(s: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).expect("ascii hex");
                out.push(u8::from_str_radix(hex, 16).expect("hex pair"));
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        out
    }
}
