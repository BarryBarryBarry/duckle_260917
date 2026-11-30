//! Local AI chat assistant powered by llama.cpp + a small Qwen GGUF.
//!
//! The architecture mirrors how the rest of the engine talks to
//! external runtimes: we don't link the inference engine into our
//! binary; we shell out to a pre-built `llama-server` that's
//! installed (alongside the model file) into the user's app-data
//! directory by `engine_manager::install("llamacpp", ...)`.
//!
//! The server exposes an OpenAI-compatible chat-completions API on
//! `http://127.0.0.1:<port>/v1/chat/completions`, so chat streaming
//! is the same SSE parse loop our `xf.ai.llm` connector already uses.
//!
//! Lifecycle (managed by lib.rs):
//!   - First chat message: spawn server (lazy boot)
//!   - Subsequent messages: reuse the running server
//!   - App shutdown: kill child

use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, TcpListener};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// System prompt that teaches Qwen to emit Duckle pipeline JSON when
/// the user asks for one. Kept terse so it doesn't eat the model's
/// 4k context window; lists only the most common components since
/// the Qwen 1.5B model can't reliably distinguish 300 vendor tiles.
pub const SYSTEM_PROMPT: &str = r#"You are Duckie, the AI assistant inside Otter ETL agent (open-source ETL/ELT: pipelines you author and deploy to your own servers or cloud). When the user asks for a data pipeline, output ONE valid JSON pipeline inside a ```json fenced code block, then a one-sentence summary. Every transform node MUST have all of its required properties filled in with real column names from the request. NEVER emit a node with an empty "properties" object.

Pipeline schema (note: the key is "properties", and "type" holds the component id):
{
  "nodes": [
    { "id": "<short-id>", "type": "<component-id>", "data": { "label": "<name>", "properties": { ... } } }
  ],
  "edges": [
    { "id": "<edge-id>", "source": "<node-id>", "target": "<node-id>", "sourceHandle": "main", "targetHandle": "main" }
  ]
}

Component IDs (use these exact strings):
- Sources: src.csv, src.json, src.parquet, src.excel, src.postgres, src.mysql, src.sqlite, src.duckdb, src.s3, src.rest
- Transforms: xf.filter, xf.groupby, xf.sort, xf.topn, xf.addcol, xf.cast, xf.distinct, xf.join.inner, xf.join.left, xf.lookup, xf.union, xf.rename, xf.project
- Sinks: snk.csv, snk.json, snk.parquet, snk.postgres, snk.mysql, snk.s3, snk.duckdb
- Code: code.sql, code.shell, code.javascript

Required properties per node (fill ALL of them with real names from the user's request):
- src.* / snk.* file nodes: { "path": "data.csv" }
- xf.filter: { "predicate": "amount > 100" }
- xf.groupby: { "groupKeys": ["customer"], "aggregations": [ { "column": "sales", "function": "sum", "alias": "total_sales" } ] }   (function is one of: sum, avg, min, max, count)
- xf.sort: { "sortColumn": "total_sales", "direction": "desc" }   (direction is "asc" or "desc"; sorts on ONE column)
- xf.topn: { "count": 10 }   (keep the first N rows; put a Sort before it to get "top N")
- xf.addcol: { "name": "profit", "expression": "revenue - cost" }
- xf.join.inner / xf.join.left: { "leftKey": "id", "rightKey": "id" }   (wire the second table into targetHandle "lookup")
- code.sql: { "sql": "SELECT ... FROM input" }   (refer to the upstream node as input)

Worked example - "retrieve the top 10 customers by sales amount, highest first":
```json
{
  "nodes": [
    { "id": "s1", "type": "src.csv", "data": { "label": "Sales", "properties": { "path": "sales.csv" } } },
    { "id": "t1", "type": "xf.groupby", "data": { "label": "Sales per customer", "properties": { "groupKeys": ["customer"], "aggregations": [ { "column": "sales", "function": "sum", "alias": "total_sales" } ] } } },
    { "id": "t2", "type": "xf.sort", "data": { "label": "Highest first", "properties": { "sortColumn": "total_sales", "direction": "desc" } } },
    { "id": "t3", "type": "xf.topn", "data": { "label": "Top 10", "properties": { "count": 10 } } },
    { "id": "k1", "type": "snk.csv", "data": { "label": "Result", "properties": { "path": "top_customers.csv" } } }
  ],
  "edges": [
    { "id": "e1", "source": "s1", "target": "t1", "sourceHandle": "main", "targetHandle": "main" },
    { "id": "e2", "source": "t1", "target": "t2", "sourceHandle": "main", "targetHandle": "main" },
    { "id": "e3", "source": "t2", "target": "t3", "sourceHandle": "main", "targetHandle": "main" },
    { "id": "e4", "source": "t3", "target": "k1", "sourceHandle": "main", "targetHandle": "main" }
  ]
}
```

Connect sources to transforms to sinks via main edges. Keep IDs short (s1, t1, k1). If the user is just chatting, reply conversationally without JSON.
"#;

/// llama-server is a separate process; we manage its lifecycle here.
pub struct LlamaServer {
    child: Child,
    port: u16,
}

impl LlamaServer {
    /// Spawn the server with the Qwen model loaded. Picks a free port
    /// (lets the OS choose by binding to :0 then dropping). Waits up
    /// to 30s for the /health endpoint to return ready.
    pub fn spawn(bin: &PathBuf, model: &PathBuf) -> Result<Self, String> {
        if !bin.exists() {
            return Err(format!(
                "llama-server not installed at {}. Run AI Assistant install.",
                bin.display()
            ));
        }
        if !model.exists() {
            return Err(format!(
                "Qwen model not present at {}. Run AI Assistant install.",
                model.display()
            ));
        }
        // macOS (#89): make sure the downloaded binaries are Gatekeeper-clean and
        // ad-hoc signed before we exec, which also repairs installs done by a
        // Duckle build that predated the signing fix. Marker-gated and a no-op
        // off macOS, so this is essentially free after the first launch.
        if let Some(dir) = bin.parent() {
            crate::engine_manager::ensure_macos_launchable(dir, bin)?;
        }
        // Pick a free port. There's a small TOCTOU race window between
        // close(listener) and the child binding, but localhost is
        // single-user so collisions are rare in practice.
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("pick port: {}", e))?;
            l.local_addr().unwrap().port()
        };
        let mut cmd = Command::new(bin);
        cmd.arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg(port.to_string())
            .arg("--model")
            .arg(model)
            // Small context for a small machine - 2048 tokens fits the
            // system prompt + a few conversation turns + a pipeline
            // response. Bump later if users want longer chats.
            .arg("--ctx-size")
            .arg("2048")
            .arg("--threads")
            .arg(num_threads().to_string())
            // Quiet output - we don't capture it but llama-server is
            // very chatty about token sampling.
            .arg("--log-disable");
        cmd.stdout(Stdio::null());
        // #89: capture stderr so a failed boot (missing/corrupt model, port in
        // use, missing shared lib) surfaces in the error instead of a blank
        // "didn't become ready".
        cmd.stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawn llama-server: {}", e))?;
        // Drain stderr on a thread into a bounded tail (the project's
        // pipe-buffer-deadlock lesson: never read a child pipe only after exit).
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(err) = child.stderr.take() {
            let tail = Arc::clone(&stderr_tail);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(err);
                let mut buf = [0u8; 1024];
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut t) = tail.lock() {
                        t.push_str(&String::from_utf8_lossy(&buf[..n]));
                        if t.len() > 4096 {
                            let cut = t.len() - 4096;
                            t.drain(..cut);
                        }
                    }
                }
            });
        }
        let mut server = LlamaServer { child, port };
        // Poll /health until ready, or a (configurable) deadline. Default 120s:
        // a cold load of the GGUF on a slow disk/CPU can exceed the old 30s (#89).
        let timeout = ready_timeout_secs();
        let deadline = Instant::now() + Duration::from_secs(timeout);
        let url = format!("http://127.0.0.1:{}/health", port);
        let tail = || {
            stderr_tail
                .lock()
                .map(|t| t.trim().to_string())
                .unwrap_or_default()
        };
        loop {
            if let Ok(resp) = ureq::get(&url).timeout(Duration::from_millis(500)).call() {
                if resp.status() < 400 {
                    return Ok(server);
                }
            }
            // Server died before becoming ready (bad model, port in use, missing
            // lib): report why instead of waiting out the whole deadline.
            if let Ok(Some(code)) = server.child.try_wait() {
                let t = tail();
                let _ = server.kill();
                return Err(format!(
                    "llama-server exited before it was ready ({}). model {}. {}",
                    code,
                    model.display(),
                    if t.is_empty() {
                        "no stderr captured".to_string()
                    } else {
                        format!("stderr: {}", t)
                    }
                ));
            }
            if Instant::now() > deadline {
                let t = tail();
                let _ = server.kill();
                return Err(format!(
                    "llama-server didn't become ready within {}s (port {}, model {}). {} Set DUCKLE_LLAMA_READY_TIMEOUT_SECS to wait longer.",
                    timeout,
                    port,
                    model.display(),
                    if t.is_empty() { String::new() } else { format!("Last stderr: {}", t) }
                ));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Send SIGKILL (or TerminateProcess on Windows) and reap.
    pub fn kill(mut self) -> Result<(), String> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        Ok(())
    }
}

/// #89: how long to wait for llama-server `/health`. Cold GGUF loads can exceed
/// 30s on slow machines; default 120s, override via DUCKLE_LLAMA_READY_TIMEOUT_SECS.
fn ready_timeout_secs() -> u64 {
    std::env::var("DUCKLE_LLAMA_READY_TIMEOUT_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(120)
}

/// Best-effort thread count for inference. Use half the cores so the
/// rest of the desktop stays responsive.
fn num_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| (n.get() / 2).max(2))
        .unwrap_or(4)
}

/// State the lib.rs holds: at most one server running at a time.
pub static LLAMA_SERVER: Mutex<Option<LlamaServer>> = Mutex::new(None);

/// One streamed event the frontend reads off a Tauri Channel.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatEvent {
    /// One token (or short text run) from the model.
    Token { text: String },
    /// The model decided to call a tool (DSH mode).
    ToolCallStart {
        id: String,
        name: String,
        arguments: serde_json::Value,
    },
    /// A tool completed (DSH mode).
    ToolCallEnd {
        id: String,
        ok: bool,
        content: serde_json::Value,
    },
    /// A DSH agent session was started for this conversation (DSH mode).
    /// `resumed` is false when it had to start fresh instead of resuming.
    Session {
        remote_session_id: String,
        resumed: bool,
    },
    /// The ACP session is pinned to this provider/model route.
    ModelSelected { provider: String, model: String },
    /// Token accounting for the current turn (DSH mode).
    Usage {
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        total_tokens: Option<u64>,
        cache_read_tokens: Option<u64>,
        model_calls: Option<u32>,
    },
    /// A pipeline was written on disk and the UI should reload it (DSH mode).
    PipelinePersisted { id: String, action: String },
    /// A run needs database credentials for saved connection(s) (DSH mode).
    /// Metadata only; the UI collects the secret and stores it encrypted.
    CredentialsRequired { request: serde_json::Value },
    /// Conversation finished cleanly.
    Done { reason: Option<String> },
    /// Something broke mid-stream - send to the user as an error toast.
    Error { message: String },
}

/// One message in a chat conversation. Matches OpenAI's shape so we
/// can forward straight to llama-server's chat completions endpoint.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

/// True when the endpoint is the bundled llama-server on loopback.
///
/// Remote endpoints go through the shared TLS agent so they trust the OS
/// certificate store; loopback deliberately does not, because that agent also
/// applies the configured proxy and a corporate proxy must never capture
/// 127.0.0.1. Parsed as a real address rather than matched as a prefix, so a
/// remote host like `127.0.0.1.example.com` is correctly treated as remote.
fn is_loopback_endpoint(endpoint: &str) -> bool {
    let rest = endpoint
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(endpoint);
    let authority = rest.split('/').next().unwrap_or("");
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""), // [::1]:8080
        None => authority.split(':').next().unwrap_or(""),
    };
    host == "localhost"
        || host
            .parse::<IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

/// Send a user message + prior history to the running llama-server,
/// stream tokens out via the `on_event` callback as they arrive. The
/// system prompt is prepended automatically.
/// One entry from an OpenAI-compatible `/v1/models` listing.
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct ModelChoice {
    pub id: String,
    /// What the endpoint says this model is for. OpenAI itself sends no such
    /// field, so `None` means "an ordinary chat model" rather than "unknown".
    pub kind: Option<String>,
    /// Whether it can answer a chat completion at all, which is the only thing
    /// the assistant can use. See [`usable_for_chat`].
    pub chat: bool,
}

/// Whether a listed model can serve the assistant.
///
/// Vercel's AI Gateway tags every entry with a `type`, and most of them cannot
/// hold a conversation: an embedding, a transcription or an image model would
/// fail on the first request. `typesafe-ai/jev` is tagged `evaluation` and
/// carries `max_tokens: 0` - it returns typed decisions and emits no text at
/// all, so offering it here would be offering a broken assistant. An endpoint
/// that sends no `type` (OpenAI, Ollama, LM Studio, vLLM) is taken at its word.
fn usable_for_chat(kind: Option<&str>) -> bool {
    // Anthropic's `/v1/models` tags every entry `"type": "model"`; all of them chat.
    matches!(kind, None | Some("language") | Some("chat") | Some("model"))
}

/// Endpoints such as Aliyun Bailian list every model without a type, so an
/// embedding model looked chat-ready and failed only at send time with a 400.
fn named_like_non_chat(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    ["embedding", "embed-", "rerank", "-tts", "tts-", "-asr", "asr-", "paraformer", "cosyvoice"]
        .iter()
        .any(|marker| id.contains(marker))
}

/// The provider's own reason from an error body: OpenAI's `{"error":{"message"}}`,
/// Aliyun's `{"code","message"}`, or the raw text, cut to a readable length.
fn api_error_message(body: &str) -> Option<String> {
    let text = body.trim();
    if text.is_empty() {
        return None;
    }
    let parsed: Option<serde_json::Value> = serde_json::from_str(text).ok();
    let message = parsed
        .as_ref()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.get("message"))
                .or_else(|| v.get("error"))
                .and_then(|m| m.as_str())
        })
        .unwrap_or(text);
    Some(message.chars().take(500).collect())
}

/// A ureq failure with the provider's explanation, not only its status code.
fn describe_http_error(context: &str, err: ureq::Error) -> String {
    match err {
        ureq::Error::Status(code, resp) => {
            let body = resp.into_string().unwrap_or_default();
            match api_error_message(&body) {
                Some(reason) => format!("{context}: status code {code}: {reason}"),
                None => format!("{context}: status code {code}"),
            }
        }
        other => format!("{context}: {other}"),
    }
}

/// Parse an OpenAI-compatible `/v1/models` body into choices, chat models
/// first and each group sorted by id.
pub fn parse_models(body: &serde_json::Value) -> Vec<ModelChoice> {
    let items = body
        .get("data")
        .and_then(|d| d.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out: Vec<ModelChoice> = items
        .iter()
        .filter_map(|m| {
            let id = m.get("id").and_then(|v| v.as_str())?.to_string();
            if id.is_empty() {
                return None;
            }
            let kind = m.get("type").and_then(|v| v.as_str()).map(|s| s.to_string());
            let chat = usable_for_chat(kind.as_deref()) && !named_like_non_chat(&id);
            Some(ModelChoice { id, kind, chat })
        })
        .collect();
    out.sort_by(|a, b| b.chat.cmp(&a.chat).then_with(|| a.id.cmp(&b.id)));
    out.dedup_by(|a, b| a.id == b.id);
    out
}

/// The versioned API root of an OpenAI-compatible endpoint, without a
/// trailing slash. A base URL that already ends in a version segment (`/v1`,
/// Aliyun Bailian's `/compatible-mode/v1`, Zhipu's `/api/paas/v4`) is used as
/// given; a bare host gets `/v1`, which is what OpenAI, DeepSeek, Ollama and
/// most proxies serve. Appending `/v1` unconditionally turned the Aliyun URL
/// into `.../compatible-mode/v1/v1/...`, a 404. A pasted full endpoint
/// (`.../chat/completions`) is cut back to its root.
pub fn openai_api_root(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    let trimmed = strip_suffix_ignore_case(trimmed, "/chat/completions").unwrap_or(trimmed);
    let last = trimmed.rsplit('/').next().unwrap_or("");
    let versioned =
        last.len() >= 2 && last.starts_with('v') && last[1..].chars().all(|c| c.is_ascii_digit());
    if versioned {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1")
    }
}

/// The wire format an external model endpoint speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiFormat {
    /// OpenAI Chat Completions: `{root}/chat/completions`, `Authorization: Bearer`.
    OpenAi,
    /// Anthropic Messages: `{root}/v1/messages`, `x-api-key`.
    Anthropic,
}

/// Sent on every Anthropic request; providers that mimic the API ignore it.
const ANTHROPIC_VERSION: &str = "2023-06-01";
/// Anthropic requires `max_tokens`. Large enough for a generated dive or
/// pipeline, and within what current Claude and compatible models allow.
const ANTHROPIC_MAX_TOKENS: u32 = 8192;

impl ApiFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
        }
    }

    /// The format a model address speaks, read from the address alone so it can
    /// be pasted however the provider documents it:
    /// - a full endpoint says so itself: `.../v1/messages` is Anthropic,
    ///   `.../chat/completions` is OpenAI;
    /// - Anthropic-compatible bases sit under `/anthropic` (DeepSeek, MiniMax,
    ///   Kimi, Zhipu), optionally with `/v1`, or are Anthropic's own API;
    /// - anything else is OpenAI-compatible, which most providers and local
    ///   servers (Ollama, LM Studio, vLLM) speak.
    pub fn detect(base_url: &str) -> Self {
        let url = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
        if url.ends_with("/chat/completions") {
            return Self::OpenAi;
        }
        let root = anthropic_api_root(&url);
        let host = root
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or(&root)
            .split('/')
            .next()
            .unwrap_or("");
        if url.ends_with("/v1/messages") || root.ends_with("/anthropic") || host == "api.anthropic.com" {
            Self::Anthropic
        } else {
            Self::OpenAi
        }
    }
}

fn strip_suffix_ignore_case<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let cut = s.len().checked_sub(suffix.len())?;
    (s.is_char_boundary(cut) && s[cut..].eq_ignore_ascii_case(suffix)).then(|| &s[..cut])
}

/// The root an Anthropic client appends `/v1/messages` to, without a trailing
/// slash. A pasted `/v1/messages` endpoint or a trailing `/v1` is cut back, so
/// `https://api.deepseek.com/anthropic`, `.../anthropic/v1` and
/// `.../anthropic/v1/messages` all work.
pub fn anthropic_api_root(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    let trimmed = strip_suffix_ignore_case(trimmed, "/messages").unwrap_or(trimmed);
    strip_suffix_ignore_case(trimmed, "/v1").unwrap_or(trimmed).to_string()
}

/// A POST to `endpoint`: loopback directly, anything remote through the shared
/// agent so it trusts the OS certificate store and uses the configured proxy.
fn post_to(endpoint: &str) -> ureq::Request {
    if is_loopback_endpoint(endpoint) {
        ureq::post(endpoint)
    } else {
        duckle_duckdb_engine::tls::http_agent().post(endpoint)
    }
}

/// List what an external endpoint offers, so a model can be picked rather than
/// typed from memory.
///
/// The key is optional on purpose: Vercel's AI Gateway answers this route
/// unauthenticated, so the list can be browsed before a key exists. OpenAI
/// requires one and says so in its own error, which is passed through.
pub fn list_models(
    base_url: &str,
    api_key: Option<&str>,
    format: ApiFormat,
) -> Result<Vec<ModelChoice>, String> {
    if format == ApiFormat::Anthropic {
        return list_anthropic_models(base_url, api_key);
    }
    let endpoint = format!("{}/models", openai_api_root(base_url));
    // Same split as chat: a remote host needs the shared agent for OS roots and
    // the configured proxy; loopback must not go through that proxy.
    let mut req = if is_loopback_endpoint(&endpoint) {
        ureq::get(&endpoint)
    } else {
        duckle_duckdb_engine::tls::http_agent().get(&endpoint)
    };
    req = req.timeout(Duration::from_secs(30));
    if let Some(key) = api_key.filter(|k| !k.trim().is_empty()) {
        req = req.set("Authorization", &format!("Bearer {}", key));
    }
    let body: serde_json::Value = req
        .call()
        .map_err(|e| describe_http_error("list models", e))?
        .into_json()
        .map_err(|e| format!("list models: {}", e))?;
    Ok(parse_models(&body))
}

/// Returned when no model list can be found; the UI shows its own wording.
pub const MODEL_LIST_UNAVAILABLE: &str = "model_list_unavailable";

/// Where the same provider's OpenAI-compatible API may sit, given its
/// Anthropic-compatible root, most likely first. Providers place the two
/// differently, so several are tried:
/// - next to `/anthropic`: DeepSeek `https://api.deepseek.com/anthropic` -> `https://api.deepseek.com`;
/// - the bare origin, for providers that nest `/anthropic` deeper;
/// - known layouts: Aliyun Bailian `/apps/anthropic` -> `/compatible-mode/v1`,
///   Zhipu `/api/anthropic` -> `/api/paas/v4`.
fn openai_siblings(anthropic_root: &str) -> Vec<String> {
    let Some(prefix) = strip_suffix_ignore_case(anthropic_root, "/anthropic") else {
        return Vec::new();
    };
    let (scheme, rest) = anthropic_root.split_once("://").unwrap_or(("https", anthropic_root));
    let host = rest.split('/').next().unwrap_or("");
    let origin = format!("{scheme}://{host}");
    let host = host.to_ascii_lowercase();
    let mut out = vec![prefix.to_string(), origin.clone()];
    if host.ends_with("aliyuncs.com") {
        out.push(format!("{origin}/compatible-mode/v1"));
    }
    if host.ends_with("bigmodel.cn") {
        out.push(format!("{origin}/api/paas/v4"));
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|u| seen.insert(u.to_ascii_lowercase()));
    out
}

/// Anthropic's `GET /v1/models`. Anthropic-compatible providers usually do not
/// serve it (DeepSeek and Bailian answer 404), but the same provider's
/// OpenAI-compatible API does, with the same key and the same model names; see
/// [`openai_siblings`]. When none lists anything, the model name has to be typed.
fn list_anthropic_models(base_url: &str, api_key: Option<&str>) -> Result<Vec<ModelChoice>, String> {
    let root = anthropic_api_root(base_url);
    let endpoint = format!("{root}/v1/models");
    let mut req = if is_loopback_endpoint(&endpoint) {
        ureq::get(&endpoint)
    } else {
        duckle_duckdb_engine::tls::http_agent().get(&endpoint)
    };
    req = req
        .timeout(Duration::from_secs(30))
        .set("anthropic-version", ANTHROPIC_VERSION);
    if let Some(key) = api_key.filter(|k| !k.trim().is_empty()) {
        req = req.set("x-api-key", key);
    }
    let body: serde_json::Value = match req.call() {
        Ok(resp) => resp.into_json().map_err(|e| format!("list models: {}", e))?,
        Err(ureq::Error::Status(404, _)) => {
            return openai_siblings(&root)
                .iter()
                .find_map(|sibling| {
                    list_models(sibling, api_key, ApiFormat::OpenAi)
                        .ok()
                        .filter(|models| !models.is_empty())
                })
                .ok_or_else(|| MODEL_LIST_UNAVAILABLE.into());
        }
        Err(e) => return Err(describe_http_error("list models", e)),
    };
    Ok(parse_models(&body))
}

pub fn chat_stream<F: FnMut(ChatEvent)>(
    endpoint: &str,
    api_key: Option<&str>,
    model: &str,
    history: &[ChatMessage],
    mut on_event: F,
) -> Result<(), String> {
    let mut messages: Vec<serde_json::Value> = Vec::with_capacity(history.len() + 1);
    messages.push(serde_json::json!({
        "role": "system",
        "content": SYSTEM_PROMPT,
    }));
    for m in history {
        messages.push(serde_json::json!({
            "role": m.role,
            "content": m.content,
        }));
    }
    let body = serde_json::json!({
        "model": model,
        "messages": messages,
        "stream": true,
        "temperature": 0.2,
        "top_p": 0.9,
    });
    // #92: works for the local llama-server or an external OpenAI-compatible
    // endpoint (the caller passes the full chat-completions URL + optional key).
    //
    // #183: a remote endpoint has to go through the shared agent so it trusts
    // the OS certificate store. A private corporate CA lives there and not in
    // the bundled Mozilla roots, which is exactly why the same endpoint worked
    // from xf.ai.llm (engine, shared agent) but failed here with
    // "invalid peer certificate: UnknownIssuer". The agent also applies any
    // proxy configured in Settings.
    //
    // The local llama-server stays on a bare ureq call: that proxy applies to
    // every request the agent makes, so routing loopback through a corporate
    // proxy would break local chat for the very users this fixes.
    let mut req = if is_loopback_endpoint(endpoint) {
        ureq::post(endpoint)
    } else {
        duckle_duckdb_engine::tls::http_agent().post(endpoint)
    };
    req = req
        .set("Content-Type", "application/json")
        .timeout(Duration::from_secs(300));
    if let Some(key) = api_key {
        req = req.set("Authorization", &format!("Bearer {}", key));
    }
    let resp = req
        .send_string(&body.to_string())
        .map_err(|e| describe_http_error("chat send", e))?;
    let reader = BufReader::new(resp.into_reader());
    // OpenAI-style SSE: each event is a "data: <json>" line. The
    // final line is "data: [DONE]". Empty lines separate events.
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let Some(payload) = line.strip_prefix("data: ") else {
            continue;
        };
        if payload.trim() == "[DONE]" {
            on_event(ChatEvent::Done { reason: None });
            return Ok(());
        }
        // Parse the JSON chunk; choices[0].delta.content has the text.
        let chunk: serde_json::Value = match serde_json::from_str(payload) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let text = chunk
            .pointer("/choices/0/delta/content")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !text.is_empty() {
            on_event(ChatEvent::Token {
                text: text.to_string(),
            });
        }
        // OpenAI's finish_reason ends the stream too (some servers
        // don't emit [DONE]).
        if chunk
            .pointer("/choices/0/finish_reason")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .is_some()
        {
            on_event(ChatEvent::Done { reason: None });
            return Ok(());
        }
    }
    on_event(ChatEvent::Done { reason: None });
    Ok(())
}

/// Anthropic Messages wants the system prompt apart, conversation turns that
/// alternate starting with the user, and no empty text. History from the
/// OpenAI-shaped chat may break each rule, so system turns join the system
/// prompt, a leading assistant turn is dropped and same-role turns merge.
fn anthropic_messages(history: &[ChatMessage]) -> (String, Vec<serde_json::Value>) {
    let mut system = SYSTEM_PROMPT.to_string();
    let mut turns: Vec<(&str, String)> = Vec::new();
    for m in history {
        let text = m.content.trim();
        if text.is_empty() {
            continue;
        }
        let role = match m.role.as_str() {
            "system" => {
                system.push_str("\n\n");
                system.push_str(text);
                continue;
            }
            "assistant" => "assistant",
            _ => "user",
        };
        if turns.is_empty() && role == "assistant" {
            continue;
        }
        match turns.last_mut() {
            Some((last, content)) if *last == role => {
                content.push_str("\n\n");
                content.push_str(text);
            }
            _ => turns.push((role, text.to_string())),
        }
    }
    let messages = turns
        .into_iter()
        .map(|(role, content)| serde_json::json!({ "role": role, "content": content }))
        .collect();
    (system, messages)
}

/// The Anthropic Messages counterpart of [`chat_stream`]: `endpoint` is the
/// full `/v1/messages` URL. Text deltas become tokens; thinking is not shown.
pub fn chat_stream_anthropic<F: FnMut(ChatEvent)>(
    endpoint: &str,
    api_key: Option<&str>,
    model: &str,
    history: &[ChatMessage],
    mut on_event: F,
) -> Result<(), String> {
    let (system, messages) = anthropic_messages(history);
    if messages.is_empty() {
        return Err("chat send: there is no user message to send".into());
    }
    let body = serde_json::json!({
        "model": model,
        "max_tokens": ANTHROPIC_MAX_TOKENS,
        "system": system,
        "messages": messages,
        "stream": true,
        "temperature": 0.2,
    });
    let mut req = post_to(endpoint)
        .set("Content-Type", "application/json")
        .set("anthropic-version", ANTHROPIC_VERSION)
        .timeout(Duration::from_secs(300));
    if let Some(key) = api_key {
        req = req.set("x-api-key", key);
    }
    let resp = req
        .send_string(&body.to_string())
        .map_err(|e| describe_http_error("chat send", e))?;
    read_anthropic_stream(BufReader::new(resp.into_reader()), &mut on_event)
}

/// Anthropic's SSE: `event:` lines name the event and the `data:` JSON repeats
/// it as `type`, so only the data lines are read.
fn read_anthropic_stream<R: BufRead, F: FnMut(ChatEvent)>(reader: R, on_event: &mut F) -> Result<(), String> {
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let Some(payload) = line.strip_prefix("data:") else {
            continue;
        };
        let Ok(event) = serde_json::from_str::<serde_json::Value>(payload.trim()) else {
            continue;
        };
        match event.get("type").and_then(|v| v.as_str()) {
            Some("content_block_delta") => {
                let text = event
                    .pointer("/delta/text")
                    .filter(|_| event.pointer("/delta/type").and_then(|v| v.as_str()) == Some("text_delta"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if !text.is_empty() {
                    on_event(ChatEvent::Token { text: text.to_string() });
                }
            }
            Some("message_stop") => break,
            Some("error") => {
                let reason = event
                    .pointer("/error/message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("the model reported an error");
                return Err(format!("chat send: {reason}"));
            }
            _ => {}
        }
    }
    on_event(ChatEvent::Done { reason: None });
    Ok(())
}

/// Pull a JSON pipeline definition out of an assistant message.
/// Looks for a ```json fenced code block and parses its contents
/// as { nodes, edges }. Returns Err if no JSON block, parse fails,
/// or the shape doesn't match.
pub fn extract_pipeline(assistant_text: &str) -> Result<serde_json::Value, String> {
    // Find the first ```json ... ``` block.
    let lower = assistant_text.to_ascii_lowercase();
    let start = lower
        .find("```json")
        .or_else(|| lower.find("```"))
        .ok_or_else(|| "no fenced code block found".to_string())?;
    let after_fence = &assistant_text[start..];
    // Move past the opening fence + language tag + newline.
    let body_start = after_fence
        .find('\n')
        .map(|n| start + n + 1)
        .ok_or_else(|| "unterminated code-block opener".to_string())?;
    let body_after = &assistant_text[body_start..];
    let end = body_after
        .find("```")
        .ok_or_else(|| "unterminated code block".to_string())?;
    let body = &body_after[..end];
    let parsed: serde_json::Value =
        serde_json::from_str(body.trim()).map_err(|e| format!("JSON parse: {}", e))?;
    // Minimum shape check - nodes must be an array.
    if !parsed.get("nodes").map(|v| v.is_array()).unwrap_or(false) {
        return Err("pipeline JSON missing `nodes` array".into());
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    #[test]
    fn provider_error_reason_is_kept() {
        use super::api_error_message as reason;
        assert_eq!(
            reason(r#"{"code":"InvalidParameter","message":"<400> InternalError.Algo.InvalidParameter: Field required: input.contents"}"#)
                .as_deref(),
            Some("<400> InternalError.Algo.InvalidParameter: Field required: input.contents")
        );
        assert_eq!(
            reason(r#"{"error":{"message":"The model `x` does not exist","type":"invalid_request_error"}}"#).as_deref(),
            Some("The model `x` does not exist")
        );
        assert_eq!(reason("Bad Gateway").as_deref(), Some("Bad Gateway"));
        assert_eq!(reason("  "), None);
    }

    #[test]
    fn untyped_embedding_models_are_not_offered_for_chat() {
        let body = serde_json::json!({ "data": [
            { "id": "qwen3.7-text-embedding" },
            { "id": "qwen-plus" },
            { "id": "gte-rerank-v2" },
        ]});
        let models = super::parse_models(&body);
        assert_eq!(models[0].id, "qwen-plus");
        assert!(models[0].chat);
        assert!(models.iter().filter(|m| m.id != "qwen-plus").all(|m| !m.chat));
    }

    #[test]
    fn openai_api_root_appends_v1_only_when_no_version_is_given() {
        use super::openai_api_root as root;
        assert_eq!(root("https://api.openai.com"), "https://api.openai.com/v1");
        assert_eq!(root("https://api.deepseek.com/"), "https://api.deepseek.com/v1");
        assert_eq!(root("http://localhost:11434"), "http://localhost:11434/v1");
        assert_eq!(root("https://api.openai.com/v1/"), "https://api.openai.com/v1");
        assert_eq!(
            root(" https://ws-x.cn-beijing.maas.aliyuncs.com/compatible-mode/v1 "),
            "https://ws-x.cn-beijing.maas.aliyuncs.com/compatible-mode/v1"
        );
        assert_eq!(root("https://open.bigmodel.cn/api/paas/v4"), "https://open.bigmodel.cn/api/paas/v4");
        // A path that merely starts with "v" is not a version.
        assert_eq!(root("https://gw.example.com/vendor"), "https://gw.example.com/vendor/v1");
        // A pasted full endpoint.
        assert_eq!(root("https://api.deepseek.com/v1/chat/completions"), "https://api.deepseek.com/v1");
        assert_eq!(root("https://api.deepseek.com/chat/completions/"), "https://api.deepseek.com/v1");
    }

    use super::*;

    #[test]
    fn extract_pipeline_pulls_json_from_fenced_block() {
        let text = "Sure! Here's a CSV-to-Parquet pipeline:\n\n```json\n{\n  \"nodes\": [{\"id\":\"s\",\"type\":\"src.csv\"},{\"id\":\"k\",\"type\":\"snk.parquet\"}],\n  \"edges\": [{\"source\":\"s\",\"target\":\"k\"}]\n}\n```\n\nLet me know if you want to add a filter.";
        let pipe = extract_pipeline(text).expect("should parse");
        assert_eq!(pipe["nodes"].as_array().unwrap().len(), 2);
        assert_eq!(pipe["edges"].as_array().unwrap().len(), 1);
    }

    /// A listing offers only what can actually hold a conversation.
    ///
    /// Vercel's AI Gateway tags every entry, and most of the 380 it returns are
    /// not chat models. `typesafe-ai/jev` is the one tagged `evaluation`: it
    /// returns typed decisions with probabilities and emits no text at all
    /// (`max_tokens: 0`), and evaluation is not served over chat completions at
    /// all. Offering it as the assistant's model would be offering a control
    /// that cannot work. An endpoint that sends no `type` at all - OpenAI,
    /// Ollama, LM Studio - is taken at its word.
    #[test]
    fn a_listing_separates_models_that_can_chat_from_those_that_cannot() {
        let body = serde_json::json!({
            "data": [
                { "id": "openai/gpt-4.1-mini", "type": "language" },
                { "id": "typesafe-ai/jev", "type": "evaluation", "max_tokens": 0 },
                { "id": "openai/text-embedding-3-small", "type": "embedding" },
                { "id": "anthropic/claude-sonnet-4", "type": "language" },
                { "id": "llama3.1" },
                { "id": "" }
            ]
        });
        let got = super::parse_models(&body);
        let ids: Vec<&str> = got.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "anthropic/claude-sonnet-4",
                "llama3.1",
                "openai/gpt-4.1-mini",
                "openai/text-embedding-3-small",
                "typesafe-ai/jev",
            ],
            "chat models first, each group sorted, and the empty id dropped"
        );
        let jev = got.iter().find(|m| m.id == "typesafe-ai/jev").unwrap();
        assert!(!jev.chat, "an evaluation model cannot answer the assistant");
        assert_eq!(jev.kind.as_deref(), Some("evaluation"), "and it says why");
        assert!(
            got.iter().find(|m| m.id == "llama3.1").unwrap().chat,
            "an endpoint that declares no type is an ordinary chat endpoint"
        );
        assert!(!got.iter().find(|m| m.id == "openai/text-embedding-3-small").unwrap().chat);
    }

    #[test]
    fn loopback_endpoints_bypass_the_shared_agent() {
        // The bundled llama-server. Must stay on a bare ureq call so a proxy
        // configured for corporate egress cannot capture it.
        assert!(is_loopback_endpoint(
            "http://127.0.0.1:8080/v1/chat/completions"
        ));
        assert!(is_loopback_endpoint(
            "http://localhost:1234/v1/chat/completions"
        ));
        assert!(is_loopback_endpoint(
            "http://[::1]:9000/v1/chat/completions"
        ));
        assert!(is_loopback_endpoint("http://127.1.2.3:80/v1"));
    }

    #[test]
    fn remote_endpoints_use_the_shared_agent() {
        // #183: these must go through the shared agent to pick up the OS trust
        // store, or a private corporate CA yields UnknownIssuer.
        assert!(!is_loopback_endpoint(
            "https://llm.internal.example/v1/chat/completions"
        ));
        assert!(!is_loopback_endpoint(
            "https://api.openai.com/v1/chat/completions"
        ));
        // Hosts that merely start with a loopback-looking label are remote. A
        // prefix match would have got both of these wrong.
        assert!(!is_loopback_endpoint("https://localhost.example.com/v1"));
        assert!(!is_loopback_endpoint("https://127.0.0.1.example.com/v1"));
    }

    #[test]
    fn extract_pipeline_handles_unmarked_fence() {
        // Model sometimes uses bare ``` without the json tag.
        let text = "```\n{\"nodes\":[{\"id\":\"a\"}]}\n```";
        let pipe = extract_pipeline(text).expect("should parse");
        assert_eq!(pipe["nodes"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn extract_pipeline_errors_when_no_fence() {
        assert!(extract_pipeline("just chatting, no pipeline here").is_err());
    }

    #[test]
    fn extract_pipeline_errors_when_no_nodes() {
        let text = "```json\n{\"not_a_pipeline\": true}\n```";
        assert!(extract_pipeline(text).is_err());
    }

    #[test]
    fn the_api_format_is_read_from_the_address() {
        for url in [
            "https://api.deepseek.com/anthropic",
            "https://api.deepseek.com/Anthropic/",
            "https://api.minimaxi.com/anthropic/v1",
            "https://open.bigmodel.cn/api/anthropic",
            "https://api.anthropic.com",
            "https://api.anthropic.com/v1/messages",
            "https://gateway.example.com/claude/v1/messages",
        ] {
            assert_eq!(ApiFormat::detect(url), ApiFormat::Anthropic, "{url}");
        }
        for url in [
            "https://api.deepseek.com",
            "https://api.openai.com/v1",
            "http://localhost:11434",
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
            "https://api.deepseek.com/v1/chat/completions",
            // A path that only mentions anthropic is not an Anthropic base.
            "https://gateway.example.com/anthropic/chat/completions",
        ] {
            assert_eq!(ApiFormat::detect(url), ApiFormat::OpenAi, "{url}");
        }
        assert_eq!(anthropic_api_root(" https://api.deepseek.com/anthropic/v1/ "), "https://api.deepseek.com/anthropic");
        assert_eq!(anthropic_api_root("https://api.anthropic.com/v1/messages"), "https://api.anthropic.com");
    }

    #[test]
    fn anthropic_messages_alternate_and_start_with_the_user() {
        let m = |role: &str, content: &str| ChatMessage { role: role.into(), content: content.into() };
        let (system, messages) = anthropic_messages(&[
            m("assistant", "Hi, I am the assistant."),
            m("system", "Answer in Chinese."),
            m("user", "one"),
            m("user", "two"),
            m("assistant", "  "),
            m("assistant", "reply"),
        ]);
        assert!(system.starts_with(SYSTEM_PROMPT) && system.ends_with("Answer in Chinese."));
        assert_eq!(
            serde_json::Value::Array(messages),
            serde_json::json!([
                { "role": "user", "content": "one\n\ntwo" },
                { "role": "assistant", "content": "reply" },
            ])
        );
    }

    #[test]
    fn an_anthropic_stream_yields_its_text_and_skips_thinking() {
        let sse = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hmm\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n",
            "event: ping\ndata: {\"type\":\"ping\"}\n\n",
            "event: content_block_delta\ndata:{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        let mut events = Vec::new();
        read_anthropic_stream(sse.as_bytes(), &mut |e| events.push(e)).unwrap();
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                ChatEvent::Token { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Hello");
        assert!(matches!(events.last(), Some(ChatEvent::Done { .. })));

        let failed = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
        let err = read_anthropic_stream(failed.as_bytes(), &mut |_| {}).unwrap_err();
        assert!(err.contains("Overloaded"), "{err}");
    }

    #[test]
    fn anthropic_model_listings_count_as_chat_models() {
        let body = serde_json::json!({ "data": [
            { "type": "model", "id": "claude-sonnet-4-5", "display_name": "Claude Sonnet 4.5" },
        ]});
        assert_eq!(parse_models(&body)[0].chat, true);
    }

    /// One-shot HTTP server: answers the first request with `status` and `body`
    /// and hands back what it was sent (request line, lowercased headers, body).
    fn serve_once(status: &str, content_type: &str, body: &str) -> (String, std::thread::JoinHandle<String>) {
        let (url, handle) = serve_seq(vec![(status.to_string(), content_type.to_string(), body.to_string())]);
        (url, std::thread::spawn(move || handle.join().unwrap().remove(0)))
    }

    /// Answers one request per entry in `replies`, in order, and hands back
    /// every request it was sent.
    fn serve_seq(replies: Vec<(String, String, String)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            replies
                .into_iter()
                .map(|(status, content_type, body)| answer_one(&listener, &status, &content_type, &body))
                .collect()
        });
        (url, handle)
    }

    fn answer_one(listener: &TcpListener, status: &str, content_type: &str, body: &str) -> String {
        use std::io::Write;
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            let head_end = loop {
                let n = stream.read(&mut chunk).unwrap();
                buf.extend_from_slice(&chunk[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break p + 4;
                }
            };
            let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while buf.len() < head_end + len {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            stream.write_all(reply.as_bytes()).unwrap();
            format!("{head}{}", String::from_utf8_lossy(&buf[head_end..]))
        }
    }

    #[test]
    fn anthropic_chat_posts_to_v1_messages_with_the_anthropic_headers() {
        let sse = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let (url, server) = serve_once("200 OK", "text/event-stream", sse);
        let endpoint = format!("{}/v1/messages", anthropic_api_root(&format!("{url}/anthropic/")));
        let history = [ChatMessage { role: "user".into(), content: "hi".into() }];
        let mut text = String::new();
        chat_stream_anthropic(&endpoint, Some("sk-test"), "deepseek-flash", &history, |e| {
            if let ChatEvent::Token { text: t } = e {
                text.push_str(&t);
            }
        })
        .unwrap();
        assert_eq!(text, "ok");
        let request = server.join().unwrap();
        assert!(request.starts_with("post /anthropic/v1/messages "), "{request}");
        assert!(request.contains("x-api-key: sk-test"), "{request}");
        assert!(request.contains("anthropic-version: 2023-06-01"), "{request}");
        assert!(!request.contains("authorization:"), "{request}");
        let body: serde_json::Value = serde_json::from_str(&request[request.find("\r\n\r\n").unwrap() + 4..]).unwrap();
        assert_eq!(body["model"], "deepseek-flash");
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_tokens"], ANTHROPIC_MAX_TOKENS);
        assert_eq!(body["messages"], serde_json::json!([{ "role": "user", "content": "hi" }]));
        assert!(body["system"].as_str().unwrap().starts_with(SYSTEM_PROMPT));
    }

    #[test]
    fn an_anthropic_endpoint_without_a_model_list_falls_back_to_the_providers_openai_list() {
        let reply = |status: &str, body: &str| (status.to_string(), "application/json".to_string(), body.to_string());
        let (url, server) = serve_seq(vec![
            reply("404 Not Found", "{}"),
            reply("200 OK", r#"{"object":"list","data":[{"id":"deepseek-flash","object":"model"}]}"#),
        ]);
        let models = list_models(&format!("{url}/anthropic"), Some("sk-test"), ApiFormat::Anthropic).unwrap();
        assert_eq!(models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["deepseek-flash"]);
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("get /anthropic/v1/models "), "{}", requests[0]);
        assert!(requests[0].contains("x-api-key: sk-test"), "{}", requests[0]);
        assert!(requests[1].starts_with("get /v1/models "), "{}", requests[1]);
        assert!(requests[1].contains("authorization: bearer sk-test"), "{}", requests[1]);
    }

    #[test]
    fn the_openai_list_is_looked_for_where_each_provider_keeps_it() {
        assert_eq!(openai_siblings("https://api.deepseek.com/anthropic"), ["https://api.deepseek.com"]);
        assert_eq!(
            openai_siblings("https://ws-x.cn-beijing.maas.aliyuncs.com/apps/anthropic"),
            [
                "https://ws-x.cn-beijing.maas.aliyuncs.com/apps",
                "https://ws-x.cn-beijing.maas.aliyuncs.com",
                "https://ws-x.cn-beijing.maas.aliyuncs.com/compatible-mode/v1",
            ]
        );
        assert_eq!(
            openai_siblings("https://open.bigmodel.cn/api/anthropic"),
            ["https://open.bigmodel.cn/api", "https://open.bigmodel.cn", "https://open.bigmodel.cn/api/paas/v4"]
        );
        assert!(openai_siblings("https://api.anthropic.com").is_empty());
    }

    #[test]
    fn each_candidate_is_tried_in_order_before_asking_for_the_name() {
        let reply = |status: &str, body: &str| (status.to_string(), "application/json".to_string(), body.to_string());
        // Loopback is no known provider, so only the generic candidates are tried.
        let (url, server) = serve_seq(vec![
            reply("404 Not Found", "{}"), // /apps/anthropic/v1/models
            reply("404 Not Found", ""),   // /apps/v1/models
            reply("404 Not Found", ""),   // /v1/models
        ]);
        let err = list_models(&format!("{url}/apps/anthropic"), Some("sk-test"), ApiFormat::Anthropic).unwrap_err();
        assert_eq!(err, MODEL_LIST_UNAVAILABLE);
        let paths: Vec<String> = server
            .join()
            .unwrap()
            .iter()
            .map(|r| r.split_whitespace().nth(1).unwrap_or("").to_string())
            .collect();
        assert_eq!(paths, ["/apps/anthropic/v1/models", "/apps/v1/models", "/v1/models"]);
    }

    #[test]
    fn no_model_list_anywhere_asks_for_the_model_name() {
        let reply = |status: &str| (status.to_string(), "application/json".to_string(), "{}".to_string());
        let (url, server) = serve_seq(vec![reply("404 Not Found"), reply("404 Not Found")]);
        let err = list_models(&format!("{url}/anthropic"), Some("sk-test"), ApiFormat::Anthropic).unwrap_err();
        assert_eq!(err, MODEL_LIST_UNAVAILABLE);
        server.join().unwrap();
        // Not under /anthropic: there is no sibling to ask.
        let (url, server) = serve_once("404 Not Found", "application/json", "{}");
        let err = list_models(&format!("{url}/v1/messages"), None, ApiFormat::Anthropic).unwrap_err();
        assert_eq!(err, MODEL_LIST_UNAVAILABLE);
        assert!(server.join().unwrap().starts_with("get /v1/models "));
    }
}
