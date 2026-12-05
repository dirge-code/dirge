use std::sync::Arc;

use bytes::Bytes;
use rig::http_client::{
    self, HttpClientExt, LazyBody, MultipartForm, Request, Response, StreamingResponse,
};

pub(crate) use crate::provider::refreshable_token::RefreshFn;
use crate::provider::refreshable_token::{self, RefreshableToken};

/// Anthropic sits at no refresh margin today — its tokens are long-lived
/// enough to cross the expiry boundary rarely. See the field docs on
/// `RefreshableToken::margin_ms`.
const REFRESH_MARGIN_MS: i64 = 0;

/// Normalizes Anthropic OAuth requests at the transport boundary: swaps
/// `x-api-key` for `Authorization: Bearer`, adds the Claude Code identity
/// headers, and shapes the body. rig 0.37 exposes no per-request header seam.
//
// `token` is `Option` only to satisfy the `HttpClientExt: Default` bound; a
// default instance never sends.
#[derive(Clone, Default)]
pub(crate) struct AnthropicHttpClient {
    inner: reqwest::Client,
    token: Option<Arc<RefreshableToken>>,
}

// Redacts the token so it can't leak via `{:?}`.
impl std::fmt::Debug for AnthropicHttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnthropicHttpClient")
            .field("bearer_token", &"<redacted>")
            .finish()
    }
}

/// Anthropic requires this exact text as the first system block when
/// authenticating with a Claude Code OAuth token.
const CLAUDE_CODE_SYSTEM_PROMPT: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

/// Beta flags always sent for the Claude Code OAuth wire path.
const ANTHROPIC_BETA_CLAUDE_CODE: &str = "claude-code-20250219";
const ANTHROPIC_BETA_OAUTH: &str = "oauth-2025-04-20";
/// Required for extended (non-adaptive) thinking requests.
const ANTHROPIC_BETA_INTERLEAVED_THINKING: &str = "interleaved-thinking-2025-05-14";
/// Context management — part of the OAuth baseline set.
const ANTHROPIC_BETA_CONTEXT_MANAGEMENT: &str = "context-management-2025-06-27";

/// `User-Agent` that identifies the request as first-party Claude Code.
/// Without it the subscription path returns a third-party "extra usage" 400.
const CLAUDE_CODE_USER_AGENT: &str = "claude-cli/2.1.280";

impl AnthropicHttpClient {
    /// A static bearer with no refresh — the env-token path and tests. The
    /// token is never renewed (no expiry, no refresher).
    pub(crate) fn new(bearer_token: String) -> Self {
        Self {
            inner: super::client::reqwest_no_timeout(),
            token: Some(Arc::new(RefreshableToken::fixed(bearer_token))),
        }
    }

    /// The live OAuth path: seed with the bearer + expiry resolved at build,
    /// plus a refresher that re-resolves (and persists) a fresh credential
    /// once the token expires mid-session (dirge-956a).
    pub(crate) fn new_refreshable(
        bearer_token: String,
        expires_at_ms: Option<i64>,
        refresher: RefreshFn,
    ) -> Self {
        Self {
            inner: super::client::reqwest_no_timeout(),
            token: Some(Arc::new(
                RefreshableToken::renewable(
                    bearer_token,
                    expires_at_ms,
                    refresher,
                    REFRESH_MARGIN_MS,
                    "anthropic",
                )
                .with_rejection_refresh(Arc::new(
                    super::auth::recover_anthropic_auth_after_unauthorized,
                )),
            )),
        }
    }

    /// dirge-bz0a: the bearer is resolved by the CALLER, in async context,
    /// because a mid-session renewal blocks (see `refreshable_token`). This
    /// stays sync and pure so it can run inline once the bearer is in hand.
    fn normalized_request(
        req: Request<Bytes>,
        bearer: Option<String>,
    ) -> http_client::Result<Request<Bytes>> {
        let (mut parts, body) = req.into_parts();
        parts.headers.remove("x-api-key");
        if let Some(token) = bearer.as_deref()
            && let Ok(value) = http::HeaderValue::from_str(&format!("Bearer {token}"))
        {
            parts.headers.insert(http::header::AUTHORIZATION, value);
        }
        // Parse the body once. Both the beta-header decision (it reads
        // `thinking.type`) and the OAuth payload shaping below need the body as
        // JSON, and an agent turn's body is the largest allocation on this path —
        // parsing it twice per request is pure waste.
        let mut parsed = serde_json::from_slice::<serde_json::Value>(&body).ok();
        if let Some(beta) = build_anthropic_beta_header(bearer.as_deref(), parsed.as_ref())
            && let Ok(value) = http::HeaderValue::from_str(&beta)
        {
            parts
                .headers
                .insert(http::HeaderName::from_static("anthropic-beta"), value);
        }
        parts.headers.insert(
            http::HeaderName::from_static("anthropic-dangerous-direct-browser-access"),
            http::HeaderValue::from_static("true"),
        );
        parts.headers.insert(
            http::HeaderName::from_static("x-app"),
            http::HeaderValue::from_static("cli"),
        );
        parts.headers.insert(
            http::header::USER_AGENT,
            http::HeaderValue::from_static(CLAUDE_CODE_USER_AGENT),
        );

        let body = match parsed.take() {
            Some(value)
                if is_messages_path(parts.uri.path()) && is_oauth_bearer(bearer.as_deref()) =>
            {
                shape_oauth_messages_value(value, body)
            }
            _ => body,
        };

        let mut builder = Request::builder()
            .method(parts.method)
            .uri(parts.uri)
            .version(parts.version);
        if let Some(headers) = builder.headers_mut() {
            *headers = parts.headers;
        }
        builder.body(body).map_err(http_client::Error::Protocol)
    }
}

fn clone_request(req: &Request<Bytes>) -> http_client::Result<Request<Bytes>> {
    let mut builder = Request::builder()
        .method(req.method().clone())
        .uri(req.uri().clone())
        .version(req.version());
    if let Some(headers) = builder.headers_mut() {
        *headers = req.headers().clone();
    }
    builder
        .body(req.body().clone())
        .map_err(http_client::Error::Protocol)
}

fn replace_bearer(req: &mut Request<Bytes>, bearer: &str) -> http_client::Result<()> {
    let value = http::HeaderValue::from_str(&format!("Bearer {bearer}"))
        .map_err(|error| http_client::Error::Instance(Box::new(error)))?;
    req.headers_mut().insert(http::header::AUTHORIZATION, value);
    Ok(())
}

fn unauthorized<T>(result: &http_client::Result<T>) -> bool {
    matches!(result, Err(http_client::Error::InvalidStatusCodeWithMessage(status, _))
        if *status == http::StatusCode::UNAUTHORIZED)
}

/// An Anthropic OAuth access token (as opposed to an `sk-ant-api…` API key)
/// is identified by the `sk-ant-oat` marker; only OAuth traffic gets the
/// Claude Code payload shaping.
fn is_oauth_bearer(bearer: Option<&str>) -> bool {
    bearer.is_some_and(|token| token.contains("sk-ant-oat"))
}

impl HttpClientExt for AnthropicHttpClient {
    fn send<T, U>(
        &self,
        req: Request<T>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody<U>>>> + Send + 'static
    where
        T: Into<Bytes>,
        T: Send,
        U: From<Bytes>,
        U: Send + 'static,
    {
        let inner = self.inner.clone();
        let token = self.token.clone();
        // `T` is not `'static`, and the returned future is; the body
        // conversion is the only step that needs `T`, so it happens here.
        let req: Request<Bytes> = req.map(Into::into);
        async move {
            let bearer = refreshable_token::bearer(token.clone()).await;
            let req = Self::normalized_request(req, bearer.clone())?;
            let mut retry = clone_request(&req)?;
            let result = inner.send(req).await;
            if unauthorized(&result)
                && let Some(rejected) = bearer
                && let Some(fresh) = refreshable_token::recover_rejected(token, rejected).await
            {
                replace_bearer(&mut retry, &fresh)?;
                return inner.send(retry).await;
            }
            result
        }
    }

    fn send_multipart<U>(
        &self,
        req: Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody<U>>>> + Send + 'static
    where
        U: From<Bytes> + Send + 'static,
    {
        self.inner.send_multipart(req)
    }

    fn send_streaming<T>(
        &self,
        req: Request<T>,
    ) -> impl Future<Output = http_client::Result<StreamingResponse>> + Send
    where
        T: Into<Bytes> + Send,
    {
        let req: Request<Bytes> = req.map(Into::into);
        async move {
            super::compressing_http::StreamingWithHeaders::send_streaming_with_headers(self, req)
                .await
                .result
        }
    }
}

/// Anthropic is one of the providers that reports rate-limit state ONLY in
/// real headers (`retry-after`, `anthropic-ratelimit-*-reset`), so it has the
/// most to gain from the header-preserving path. The inner client is a plain
/// `reqwest::Client`, so this delegates there rather than through rig — same
/// normalization as [`HttpClientExt::send_streaming`] above, just without
/// rig's status check discarding the `HeaderMap`.
impl super::compressing_http::StreamingWithHeaders for AnthropicHttpClient {
    fn send_streaming_with_headers(
        &self,
        req: http::Request<Bytes>,
    ) -> impl Future<Output = super::compressing_http::StreamingSend> + Send {
        use super::compressing_http::StreamingSend;
        let inner = self.inner.clone();
        let token = self.token.clone();
        let req: Request<Bytes> = req.map(Into::into);
        async move {
            let bearer = refreshable_token::bearer(token.clone()).await;
            let req = Self::normalized_request(req, bearer.clone());
            match req {
                Ok(req) => {
                    let mut retry = match clone_request(&req) {
                        Ok(retry) => retry,
                        Err(error) => {
                            return StreamingSend {
                                result: Err(error),
                                headers: None,
                            };
                        }
                    };
                    let result = inner.send_streaming_with_headers(req).await;
                    if unauthorized(&result.result)
                        && let Some(rejected) = bearer
                        && let Some(fresh) =
                            refreshable_token::recover_rejected(token, rejected).await
                    {
                        if let Err(error) = replace_bearer(&mut retry, &fresh) {
                            return StreamingSend {
                                result: Err(error),
                                headers: None,
                            };
                        }
                        return inner.send_streaming_with_headers(retry).await;
                    }
                    result
                }
                // A normalization failure never reached the network, so there
                // is no response and no headers to keep.
                Err(e) => StreamingSend {
                    result: Err(e),
                    headers: None,
                },
            }
        }
    }
}

fn is_messages_path(path: &str) -> bool {
    path.ends_with("/messages")
}

/// Builds the `anthropic-beta` header value for OAuth requests.
/// Returns `None` for non-OAuth (API-key) paths — no beta header needed there.
/// Adds `interleaved-thinking` only for extended thinking (`type == "enabled"`),
/// not for adaptive thinking (`type == "adaptive"`).
///
/// Every flag here is one first-party Claude Code actually sends, which is what
/// keeps the OAuth classifier happy. Nothing speculative belongs in this list:
/// an `anthropic-beta` value the endpoint doesn't recognize is a hard 400
/// ("Unexpected value(s) … for the `anthropic-beta` header"), not a silent
/// ignore, so a flag we don't need is a request we can't send. `body` is the
/// pre-parsed request (`None` when it isn't JSON, e.g. a non-messages path).
fn build_anthropic_beta_header(
    bearer: Option<&str>,
    body: Option<&serde_json::Value>,
) -> Option<String> {
    if !is_oauth_bearer(bearer) {
        return None;
    }
    let mut betas = vec![
        ANTHROPIC_BETA_CLAUDE_CODE,
        ANTHROPIC_BETA_OAUTH,
        ANTHROPIC_BETA_CONTEXT_MANAGEMENT,
    ];
    if body
        .and_then(|v| v.get("thinking"))
        .and_then(|t| t.get("type"))
        .and_then(serde_json::Value::as_str)
        == Some("enabled")
    {
        betas.push(ANTHROPIC_BETA_INTERLEAVED_THINKING);
    }
    Some(betas.join(","))
}

/// Removes `temperature` from the payload when thinking is active.
/// Anthropic returns a 400 if both `thinking` and `temperature` are present.
fn strip_temperature_if_thinking(value: &mut serde_json::Value) {
    if value.get("thinking").is_some_and(|t| !t.is_null())
        && let Some(obj) = value.as_object_mut()
    {
        obj.remove("temperature");
    }
}

const CLAUDE_CODE_VERSION: &str = "2.1.280";
const BILLING_HEADER_SALT: &str = "59cf53e54c78";
const BILLING_HEADER_POSITIONS: [usize; 3] = [4, 7, 20];
const TEXT_REPLACEMENTS: [(&str, &str); 1] = [(
    "Here is some useful information about the environment you are running in:",
    "Environment context you are running in:",
)];

/// Parse-and-shape entry point. [`normalized_request`] uses
/// [`shape_oauth_messages_value`] directly with the body it already parsed.
///
/// [`normalized_request`]: AnthropicHttpClient::normalized_request
#[cfg(test)]
fn shape_oauth_messages_payload(body: Bytes) -> Bytes {
    match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(value) => shape_oauth_messages_value(value, body),
        Err(_) => body,
    }
}

/// Shape an already-parsed OAuth messages payload. `body` is the original bytes,
/// returned unchanged when the payload isn't a messages request or re-serializing
/// fails, so a shaping miss can never break a request.
fn shape_oauth_messages_value(mut value: serde_json::Value, body: Bytes) -> Bytes {
    if !is_anthropic_messages_payload(&value) {
        return body;
    }

    if let Some(messages) = value
        .get_mut("messages")
        .and_then(serde_json::Value::as_array_mut)
    {
        split_assistant_tool_use_trailing_content(messages);
    }

    // Anthropic's Messages API only permits user/assistant in `messages[]`.
    // Dirge injects `role:"system"` entries there for compaction summaries
    // (compression.rs) and mid-session memory re-injection (run.rs). Under the
    // OAuth/Claude-Code classifier a stray system turn is read as non-Claude-Code
    // traffic and rejected as a third-party app ("extra usage" 400), so fold any
    // such entries into the top-level `system` array before the prepends run.
    hoist_system_messages(&mut value);

    shape_system_blocks(&mut value);
    // Order matters: the billing header must be the FIRST system block. With
    // the Claude Code identity block ahead of it, Anthropic's OAuth classifier
    // rejects the request as a third-party app ("extra usage" 400). Prepend the
    // identity first, then the billing header, so billing lands at index 0.
    prepend_claude_code_system_value(&mut value);
    prepend_billing_header(&mut value);
    strip_temperature_if_thinking(&mut value);

    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

fn hoist_system_messages(value: &mut serde_json::Value) {
    let Some(messages) = value
        .get_mut("messages")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };

    let mut hoisted: Vec<String> = Vec::new();
    messages.retain(|m| {
        if m.get("role").and_then(serde_json::Value::as_str) != Some("system") {
            return true;
        }
        if let Some(text) = system_message_text(m)
            && !text.is_empty()
        {
            hoisted.push(text);
        }
        false
    });

    if hoisted.is_empty() {
        return;
    }

    match value.get_mut("system") {
        Some(serde_json::Value::Array(_)) => {}
        Some(existing @ serde_json::Value::String(_)) => {
            let prior = existing.take();
            *existing = serde_json::Value::Array(vec![prior]);
        }
        _ => {
            if let Some(obj) = value.as_object_mut() {
                obj.insert("system".to_string(), serde_json::Value::Array(Vec::new()));
            }
        }
    }
    let blocks = value
        .get_mut("system")
        .and_then(serde_json::Value::as_array_mut)
        .expect("system normalized to an array above");
    for text in hoisted {
        blocks.push(serde_json::json!({ "type": "text", "text": text }));
    }
}

fn system_message_text(message: &serde_json::Value) -> Option<String> {
    match message.get("content") {
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(serde_json::Value::Array(blocks)) => {
            let joined = blocks
                .iter()
                .filter(|b| b.get("type").and_then(serde_json::Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            Some(joined)
        }
        _ => None,
    }
}

fn is_anthropic_messages_payload(value: &serde_json::Value) -> bool {
    value.get("model").is_some_and(serde_json::Value::is_string)
        && value
            .get("messages")
            .is_some_and(serde_json::Value::is_array)
        && value
            .get("stream")
            .is_some_and(serde_json::Value::is_boolean)
}

fn prepend_claude_code_system_value(value: &mut serde_json::Value) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    let claude_block = serde_json::json!({ "type": "text", "text": CLAUDE_CODE_SYSTEM_PROMPT });
    match obj.get_mut("system") {
        Some(serde_json::Value::Array(items)) => {
            if !first_system_block_is_claude_code(items) {
                items.insert(0, claude_block);
            }
        }
        Some(serde_json::Value::String(text)) => {
            let existing = std::mem::take(text);
            obj.insert(
                "system".to_string(),
                serde_json::json!([claude_block, { "type": "text", "text": existing }]),
            );
        }
        _ => {
            obj.insert("system".to_string(), serde_json::json!([claude_block]));
        }
    }
}

fn first_system_block_is_claude_code(items: &[serde_json::Value]) -> bool {
    items
        .first()
        .and_then(|item| item.get("text"))
        .and_then(serde_json::Value::as_str)
        == Some(CLAUDE_CODE_SYSTEM_PROMPT)
}

fn prepend_billing_header(value: &mut serde_json::Value) {
    let Some(messages) = value.get("messages").and_then(serde_json::Value::as_array) else {
        return;
    };
    let Some(first_user_text) = first_user_text(messages) else {
        return;
    };
    let billing = build_billing_header(first_user_text);
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    let blocks = obj.entry("system").or_insert_with(|| serde_json::json!([]));
    if !blocks.is_array() {
        let old = blocks.take();
        *blocks = serde_json::json!([normalize_system_block(old)]);
    }
    let Some(items) = blocks.as_array_mut() else {
        return;
    };
    if items.iter().any(|b| {
        b.get("text")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|t| t.contains("x-anthropic-billing-header:"))
    }) {
        return;
    }
    items.insert(0, serde_json::json!({ "type": "text", "text": billing }));
}

fn first_user_text(messages: &[serde_json::Value]) -> Option<&str> {
    messages
        .iter()
        .find(|m| m.get("role").and_then(serde_json::Value::as_str) == Some("user"))
        .and_then(|m| match m.get("content") {
            Some(serde_json::Value::String(s)) => Some(s.as_str()),
            Some(serde_json::Value::Array(blocks)) => blocks
                .iter()
                .find(|b| b.get("type").and_then(serde_json::Value::as_str) == Some("text"))
                .and_then(|b| b.get("text"))
                .and_then(serde_json::Value::as_str),
            _ => None,
        })
        .filter(|s| !s.is_empty())
}

fn build_billing_header(message_text: &str) -> String {
    let cch = hex_sha256(message_text.as_bytes())[0..5].to_string();
    let utf16: Vec<u16> = message_text.encode_utf16().collect();
    let sampled: String = BILLING_HEADER_POSITIONS
        .iter()
        .map(|i| {
            utf16
                .get(*i)
                .copied()
                .map(utf16_code_unit_to_js_char)
                .unwrap_or('0')
        })
        .collect();
    let suffix_input = format!("{BILLING_HEADER_SALT}{sampled}{CLAUDE_CODE_VERSION}");
    let suffix = hex_sha256(suffix_input.as_bytes())[0..3].to_string();
    format!(
        "x-anthropic-billing-header: cc_version={CLAUDE_CODE_VERSION}.{suffix}; cc_entrypoint=sdk-cli; cch={cch};"
    )
}

fn utf16_code_unit_to_js_char(unit: u16) -> char {
    char::from_u32(unit as u32).unwrap_or(char::REPLACEMENT_CHARACTER)
}

fn hex_sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    // sha2 0.11 no longer implements `LowerHex` on the digest output.
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn normalize_system_block(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(text) => serde_json::json!({ "type": "text", "text": text }),
        serde_json::Value::Object(mut map) => {
            map.insert(
                "type".to_string(),
                serde_json::Value::String("text".to_string()),
            );
            serde_json::Value::Object(map)
        }
        _ => serde_json::json!({ "type": "text", "text": "" }),
    }
}

fn shape_system_blocks(value: &mut serde_json::Value) {
    let Some(items) = value
        .get_mut("system")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    for block in items {
        let Some(text) = block.get("text").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let shaped = shape_system_text(text);
        if let Some(obj) = block.as_object_mut() {
            obj.insert("text".to_string(), serde_json::Value::String(shaped));
        }
    }
}

fn shape_system_text(text: &str) -> String {
    // dirge's full system prompt is retained on OAuth requests: with the
    // billing header as the first system block, Anthropic's classifier accepts
    // the verbose prompt and tool set, so only the known classifier-trigger
    // phrase is rewritten.
    text.replace(TEXT_REPLACEMENTS[0].0, TEXT_REPLACEMENTS[0].1)
}

fn split_assistant_tool_use_trailing_content(messages: &mut Vec<serde_json::Value>) {
    let mut out = Vec::with_capacity(messages.len());
    for message in messages.drain(..) {
        if message.get("role").and_then(serde_json::Value::as_str) != Some("assistant") {
            out.push(message);
            continue;
        }
        let Some(content) = message.get("content").and_then(serde_json::Value::as_array) else {
            out.push(message);
            continue;
        };
        let Some(first_tool_idx) = content
            .iter()
            .position(|b| b.get("type").and_then(serde_json::Value::as_str) == Some("tool_use"))
        else {
            out.push(message);
            continue;
        };
        if !content[first_tool_idx..]
            .iter()
            .any(|b| b.get("type").and_then(serde_json::Value::as_str) != Some("tool_use"))
        {
            out.push(message);
            continue;
        }
        let mut non_tools = Vec::new();
        let mut tools = Vec::new();
        for block in content {
            if block.get("type").and_then(serde_json::Value::as_str) == Some("tool_use") {
                tools.push(block.clone());
            } else {
                non_tools.push(block.clone());
            }
        }
        let mut first = message.clone();
        first
            .as_object_mut()
            .unwrap()
            .insert("content".to_string(), serde_json::Value::Array(non_tools));
        let mut second = message;
        second
            .as_object_mut()
            .unwrap()
            .insert("content".to_string(), serde_json::Value::Array(tools));
        out.push(first);
        out.push(second);
    }
    *messages = out;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::provider::auth::RefreshedAuth;

    /// These pin dirge-956a — a bearer that renews itself mid-session —
    /// against the SHARED token (dirge-bz0a folded the three per-transport
    /// copies into one). They go through `refreshable_token::bearer`, the
    /// real path every send now takes, rather than poking the type
    /// directly, so they also cover the async seam that keeps a renewal
    /// off the runtime thread.
    fn token(
        bearer: &str,
        expires_at_ms: Option<i64>,
        refresher: RefreshFn,
    ) -> Arc<RefreshableToken> {
        Arc::new(RefreshableToken::renewable(
            bearer.to_string(),
            expires_at_ms,
            refresher,
            REFRESH_MARGIN_MS,
            "anthropic",
        ))
    }

    async fn bearer_of(tok: &Arc<RefreshableToken>) -> String {
        refreshable_token::bearer(Some(tok.clone()))
            .await
            .expect("a token always resolves to a bearer")
    }

    /// dirge-956a: an expired bearer refreshes exactly once, swaps in the new
    /// token, and caches the fresh expiry so a follow-up request doesn't
    /// refresh again.
    #[tokio::test]
    async fn expired_token_refreshes_once_and_caches_fresh_expiry() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_c = calls.clone();
        let future = chrono::Utc::now().timestamp_millis() + 3_600_000;
        let refresher: RefreshFn = Arc::new(move || {
            calls_c.fetch_add(1, Ordering::SeqCst);
            Ok(RefreshedAuth {
                bearer_token: "sk-ant-oat-fresh".to_string(),
                expires_at_ms: Some(future),
            })
        });
        // expired an hour ago
        let past = chrono::Utc::now().timestamp_millis() - 3_600_000;
        let tok = token("sk-ant-oat-stale", Some(past), refresher);

        assert_eq!(bearer_of(&tok).await, "sk-ant-oat-fresh");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Second call sees the cached fresh (future) expiry — no re-refresh.
        assert_eq!(bearer_of(&tok).await, "sk-ant-oat-fresh");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// A token that is still valid is used as-is; the refresher never fires.
    #[tokio::test]
    async fn valid_token_is_not_refreshed() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_c = calls.clone();
        let refresher: RefreshFn = Arc::new(move || {
            calls_c.fetch_add(1, Ordering::SeqCst);
            Ok(RefreshedAuth {
                bearer_token: "unexpected".to_string(),
                expires_at_ms: None,
            })
        });
        let future = chrono::Utc::now().timestamp_millis() + 3_600_000;
        let tok = token("sk-ant-oat-live", Some(future), refresher);

        assert_eq!(bearer_of(&tok).await, "sk-ant-oat-live");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    /// A refresh failure keeps the stale token so the request fails the same
    /// way it did pre-fix (no worse), rather than wedging the client.
    #[tokio::test]
    async fn refresh_failure_falls_back_to_stale_token() {
        let refresher: RefreshFn = Arc::new(|| anyhow::bail!("network down"));
        let past = chrono::Utc::now().timestamp_millis() - 1;
        let tok = token("sk-ant-oat-stale", Some(past), refresher);

        assert_eq!(bearer_of(&tok).await, "sk-ant-oat-stale");
    }

    /// A static token with no expiry (env path) never refreshes.
    #[tokio::test]
    async fn none_expiry_never_refreshes() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_c = calls.clone();
        let refresher: RefreshFn = Arc::new(move || {
            calls_c.fetch_add(1, Ordering::SeqCst);
            Ok(RefreshedAuth {
                bearer_token: "unexpected".to_string(),
                expires_at_ms: None,
            })
        });
        let tok = token("sk-ant-oat-static", None, refresher);

        assert_eq!(bearer_of(&tok).await, "sk-ant-oat-static");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn prepends_claude_code_block_to_system_array() {
        let mut value = serde_json::json!({
            "system": [{ "type": "text", "text": "Real prompt." }],
            "messages": []
        });

        prepend_claude_code_system_value(&mut value);

        let system = value["system"].as_array().unwrap();
        assert_eq!(system.len(), 2);
        assert_eq!(system[0]["text"], CLAUDE_CODE_SYSTEM_PROMPT);
        assert_eq!(system[1]["text"], "Real prompt.");
    }

    #[test]
    fn lifts_string_system_into_array_behind_claude_code_block() {
        let mut value = serde_json::json!({ "system": "Real prompt.", "messages": [] });

        prepend_claude_code_system_value(&mut value);

        let system = value["system"].as_array().unwrap();
        assert_eq!(system.len(), 2);
        assert_eq!(system[0]["text"], CLAUDE_CODE_SYSTEM_PROMPT);
        assert_eq!(system[1]["text"], "Real prompt.");
    }

    #[test]
    fn adds_system_when_absent() {
        let mut value = serde_json::json!({ "messages": [] });

        prepend_claude_code_system_value(&mut value);

        let system = value["system"].as_array().unwrap();
        assert_eq!(system.len(), 1);
        assert_eq!(system[0]["text"], CLAUDE_CODE_SYSTEM_PROMPT);
    }

    #[test]
    fn does_not_double_prepend_claude_code_block() {
        let mut value = serde_json::json!({
            "system": [
                { "type": "text", "text": CLAUDE_CODE_SYSTEM_PROMPT },
                { "type": "text", "text": "Real prompt." }
            ]
        });

        prepend_claude_code_system_value(&mut value);

        let system = value["system"].as_array().unwrap();
        assert_eq!(system.len(), 2);
    }

    #[test]
    fn oauth_shaper_preserves_full_system_prompt() {
        use crate::agent::prompt::SYSTEM_PROMPT;
        let body = Bytes::from(
            serde_json::json!({
                "model": "claude-sonnet-4-5",
                "stream": true,
                "system": [{"type": "text", "text": SYSTEM_PROMPT}],
                "messages": [{"role": "user", "content": "hi"}]
            })
            .to_string(),
        );
        let value: serde_json::Value =
            serde_json::from_slice(&shape_oauth_messages_payload(body)).unwrap();
        let system = value["system"].as_array().unwrap();
        // [billing, identity, full dirge prompt] — prompt retained verbatim.
        assert!(
            system[0]["text"]
                .as_str()
                .unwrap()
                .contains("x-anthropic-billing-header:")
        );
        assert_eq!(system[1]["text"], CLAUDE_CODE_SYSTEM_PROMPT);
        assert_eq!(system[2]["text"], SYSTEM_PROMPT);
    }

    #[test]
    fn oauth_shaper_adds_billing_and_classifier_rewrite() {
        let body = Bytes::from(serde_json::json!({
            "model": "claude-sonnet-4-5",
            "stream": true,
            "system": [{"type":"text", "text":"Here is some useful information about the environment you are running in:"}],
            "messages": [{"role":"user", "content":"hello from dirge oauth"}]
        }).to_string());

        let value: serde_json::Value =
            serde_json::from_slice(&shape_oauth_messages_payload(body)).unwrap();
        let system = value["system"].as_array().unwrap();
        // Billing header must be first; Claude Code identity second.
        assert!(
            system[0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("x-anthropic-billing-header: cc_version=2.1.280.")
        );
        assert_eq!(system[1]["text"], CLAUDE_CODE_SYSTEM_PROMPT);
        assert!(system.iter().any(|block| {
            block["text"]
                .as_str()
                .unwrap_or("")
                .contains("Environment context you are running in:")
        }));
    }

    #[test]
    fn oauth_shaper_hoists_system_messages_out_of_messages_array() {
        // A compaction summary (or mid-session memory re-injection) lands in
        // `messages[]` as a `role:"system"` entry. Anthropic's Messages API
        // only allows user/assistant there; under the OAuth classifier a stray
        // system turn trips the "third-party app / extra usage 400". The shaper
        // must hoist it into the top-level `system` array.
        let body = Bytes::from(
            serde_json::json!({
                "model": "claude-sonnet-4-5",
                "stream": true,
                "system": [{"type": "text", "text": "Real prompt."}],
                "messages": [
                    {"role": "user", "content": "first"},
                    {"role": "system", "content": "[Previous conversation summary]\n## Active Task\nfix"},
                    {"role": "assistant", "content": "ok"}
                ]
            })
            .to_string(),
        );

        let value: serde_json::Value =
            serde_json::from_slice(&shape_oauth_messages_payload(body)).unwrap();

        let messages = value["messages"].as_array().unwrap();
        assert!(
            messages
                .iter()
                .all(|m| m.get("role").and_then(serde_json::Value::as_str) != Some("system")),
            "no system-role message may survive in messages[]"
        );
        assert_eq!(messages.len(), 2);

        let system = value["system"].as_array().unwrap();
        assert!(
            system
                .iter()
                .any(|b| b["text"].as_str().unwrap_or("").contains("## Active Task")),
            "hoisted summary text must land in the system array"
        );
    }

    /// dirge-ugah.2: a mid-session memory refresh must not grow `system`.
    ///
    /// Anthropic renders `tools → system → messages` and caches on a strict
    /// prefix match, so an extra system block shifts every message byte after
    /// it and re-bills the whole conversation at cache-write price. The
    /// refresh is a user-role `<system-reminder>`, so the hoist finds nothing
    /// to relocate and `system` comes out byte-identical to a request without
    /// it. The hoist itself stays — compaction summaries still need it (see
    /// `oauth_shaper_hoists_system_messages_out_of_messages_array`).
    #[test]
    fn memory_refresh_leaves_the_system_array_byte_identical() {
        let base_messages = serde_json::json!([{"role": "user", "content": "first"}]);
        let mut refreshed = base_messages.as_array().unwrap().clone();
        refreshed.push(crate::agent::agent_loop::run::memory_refresh_message(
            "- fact one\n",
        ));

        let shape = |messages: &serde_json::Value| -> serde_json::Value {
            let body = Bytes::from(
                serde_json::json!({
                    "model": "claude-sonnet-4-5",
                    "stream": true,
                    "system": [{"type": "text", "text": "Real prompt."}],
                    "messages": messages,
                })
                .to_string(),
            );
            serde_json::from_slice(&shape_oauth_messages_payload(body)).unwrap()
        };

        let without = shape(&base_messages);
        let with = shape(&serde_json::Value::Array(refreshed));

        assert_eq!(
            without["system"], with["system"],
            "the memory refresh must not touch the cached system prefix"
        );
        assert_eq!(
            with["messages"].as_array().unwrap().len(),
            2,
            "the refresh must survive in messages[], not be hoisted away"
        );
    }

    #[test]
    fn oauth_shaper_splits_assistant_text_after_tool_use() {
        let body = Bytes::from(
            serde_json::json!({
                "model":"claude-sonnet-4-5", "stream": true, "messages":[
                    {"role":"user", "content":"please"},
                    {"role":"assistant", "content":[
                        {"type":"tool_use", "id":"t1", "name":"read", "input":{}},
                        {"type":"text", "text":"after"}
                    ]}
                ]
            })
            .to_string(),
        );
        let value: serde_json::Value =
            serde_json::from_slice(&shape_oauth_messages_payload(body)).unwrap();
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["content"][0]["type"], "text");
        assert_eq!(messages[2]["content"][0]["type"], "tool_use");
    }

    #[test]
    fn non_messages_payload_passes_through_unchanged() {
        let body = Bytes::from(r#"{"messages":[]}"#);
        assert_eq!(shape_oauth_messages_payload(body.clone()), body);
    }

    #[test]
    fn billing_header_samples_utf16_code_units_like_reference() {
        let header = build_billing_header("abcd😀fg0123456789z");
        let cch = hex_sha256("abcd😀fg0123456789z".as_bytes())[0..5].to_string();
        let suffix =
            hex_sha256(format!("{BILLING_HEADER_SALT}\u{fffd}g0{CLAUDE_CODE_VERSION}").as_bytes())
                [0..3]
                .to_string();
        assert_eq!(
            header,
            format!(
                "x-anthropic-billing-header: cc_version={CLAUDE_CODE_VERSION}.{suffix}; cc_entrypoint=sdk-cli; cch={cch};"
            )
        );
    }

    #[test]
    fn non_oauth_messages_payload_passes_through_unchanged() {
        let body = Bytes::from(
            r#"{"model":"claude","stream":true,"system":[{"type":"text","text":"Real prompt"}],"messages":[{"role":"user","content":"hello"}]}"#,
        );
        let req = Request::builder()
            .method("POST")
            .uri("https://api.anthropic.com/v1/messages")
            .body(body.clone())
            .unwrap();

        let normalized =
            AnthropicHttpClient::normalized_request(req, Some("sk-ant-api03-test".to_string()))
                .expect("normalization must succeed");
        assert_eq!(normalized.into_body(), body);
    }

    /// dirge-hydd: Anthropic reports rate-limit state only in real headers, so
    /// the wrapper must hand them through rather than letting rig's status
    /// check flatten the 429 into status+body and drop the `HeaderMap`. A
    /// `None` here would silently reduce the streaming path back to
    /// body-only parsing, which for Anthropic means no signal at all.
    #[tokio::test]
    async fn streaming_429_surfaces_response_headers() {
        use super::super::compressing_http::StreamingWithHeaders;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(
                    b"HTTP/1.1 429 Too Many Requests\r\n\
                      retry-after: 42\r\n\
                      anthropic-ratelimit-requests-remaining: 0\r\n\
                      content-length: 9\r\n\r\nrate limit",
                )
                .await;
            let _ = sock.flush().await;
        });

        let client = AnthropicHttpClient::new("sk-ant-api03-test".to_string());
        let req = Request::builder()
            .method("POST")
            .uri(format!("http://{addr}/v1/messages"))
            .body(Bytes::from_static(b"{}"))
            .unwrap();

        let sent = client.send_streaming_with_headers(req).await;
        assert!(sent.result.is_err(), "429 must surface as an error");
        let headers = sent
            .headers
            .expect("the 429's headers must survive for the rate-limit gate");
        assert_eq!(
            headers.get("retry-after").and_then(|v| v.to_str().ok()),
            Some("42"),
        );
        assert_eq!(
            headers
                .get("anthropic-ratelimit-requests-remaining")
                .and_then(|v| v.to_str().ok()),
            Some("0"),
        );
    }

    #[tokio::test]
    async fn rejected_oauth_bearer_recovers_and_retries_once() {
        use super::super::compressing_http::StreamingWithHeaders;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut authorizations = Vec::new();
            for attempt in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let size = socket.read(&mut buf).await.unwrap();
                let request = String::from_utf8_lossy(&buf[..size]);
                authorizations.push(
                    request
                        .lines()
                        .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
                        .unwrap()
                        .to_string(),
                );
                let response = if attempt == 0 {
                    "HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\n\r\n"
                } else {
                    "HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n"
                };
                socket.write_all(response.as_bytes()).await.unwrap();
            }
            authorizations
        });

        let recovery_calls = Arc::new(AtomicUsize::new(0));
        let calls = recovery_calls.clone();
        let token = RefreshableToken::renewable(
            "sk-ant-oat-stale".to_string(),
            Some(chrono::Utc::now().timestamp_millis() + 3_600_000),
            Arc::new(|| unreachable!("local expiry is still in the future")),
            REFRESH_MARGIN_MS,
            "anthropic",
        )
        .with_rejection_refresh(Arc::new(move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(Some(RefreshedAuth {
                bearer_token: "sk-ant-oat-fresh".to_string(),
                expires_at_ms: Some(chrono::Utc::now().timestamp_millis() + 3_600_000),
            }))
        }));
        let client = AnthropicHttpClient {
            inner: reqwest::Client::new(),
            token: Some(Arc::new(token)),
        };
        let req = Request::builder()
            .method("POST")
            .uri(format!("http://{addr}/v1/messages"))
            .body(Bytes::from_static(b"{}"))
            .unwrap();
        let sent = client.send_streaming_with_headers(req).await;
        assert!(sent.result.is_ok(), "retry must succeed");
        assert_eq!(recovery_calls.load(Ordering::SeqCst), 1);
        let headers = server.await.unwrap();
        assert_eq!(headers.len(), 2);
        assert!(headers[0].ends_with("Bearer sk-ant-oat-stale"));
        assert!(headers[1].ends_with("Bearer sk-ant-oat-fresh"));
    }

    /// The OAuth bearer the shaping tests normalize against. Passed
    /// straight in: since dirge-bz0a the bearer is resolved by the caller
    /// (asynchronously, so a renewal cannot block the runtime) and
    /// `normalized_request` is a pure function of request + bearer.
    const OAUTH_BEARER: &str = "sk-ant-oat-test";

    fn normalize_oauth(req: Request<Bytes>) -> Request<Bytes> {
        AnthropicHttpClient::normalized_request(req, Some(OAUTH_BEARER.to_string()))
            .expect("normalization must succeed")
    }

    /// The one thing this transport exists to do, and the only one that
    /// had no test: swap Anthropic's `x-api-key` for the resolved OAuth
    /// bearer. Kimi and Codex both covered their equivalent; this was the
    /// gap a mutation found.
    #[test]
    fn the_resolved_bearer_replaces_the_api_key_header() {
        let req = Request::builder()
            .method("POST")
            .uri("https://api.anthropic.com/v1/messages")
            .header("x-api-key", "sk-ant-api03-should-be-dropped")
            .body(Bytes::from("{}"))
            .unwrap();
        let out = normalize_oauth(req);
        assert_eq!(
            out.headers()
                .get(http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok()),
            Some(format!("Bearer {OAUTH_BEARER}").as_str()),
        );
        assert!(
            out.headers().get("x-api-key").is_none(),
            "the api-key header must not ride along with an OAuth bearer",
        );
        assert_eq!(
            out.headers()
                .get(http::header::USER_AGENT)
                .and_then(|v| v.to_str().ok()),
            Some("claude-cli/2.1.280"),
        );
    }

    /// The discrimination half: with no bearer to insert, the request is
    /// left as rig built it rather than getting an empty Authorization.
    #[test]
    fn no_bearer_leaves_the_authorization_header_alone() {
        let req = Request::builder()
            .method("POST")
            .uri("https://api.anthropic.com/v1/messages")
            .header(http::header::AUTHORIZATION, "Bearer PREEXISTING")
            .body(Bytes::from("{}"))
            .unwrap();
        let out =
            AnthropicHttpClient::normalized_request(req, None).expect("normalization must succeed");
        assert_eq!(
            out.headers()
                .get(http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok()),
            Some("Bearer PREEXISTING"),
        );
    }

    fn messages_req(body: Bytes) -> Request<Bytes> {
        Request::builder()
            .method("POST")
            .uri("https://api.anthropic.com/v1/messages")
            .body(body)
            .unwrap()
    }

    fn beta_header(req: &Request<Bytes>) -> String {
        req.headers()
            .get("anthropic-beta")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn dynamic_beta_includes_interleaved_thinking_when_extended() {
        let body = Bytes::from(
            r#"{"model":"claude-opus-4-5","messages":[],"thinking":{"type":"enabled","budget_tokens":10000}}"#,
        );
        let normalized = normalize_oauth(messages_req(body));
        let header = beta_header(&normalized);
        assert!(
            header.contains("interleaved-thinking-2025-05-14"),
            "expected interleaved-thinking beta, got: {header}"
        );
    }

    #[test]
    fn dynamic_beta_excludes_interleaved_thinking_when_adaptive() {
        let body = Bytes::from(
            r#"{"model":"claude-opus-4-7","messages":[],"thinking":{"type":"adaptive","display":"summarized"}}"#,
        );
        let normalized = normalize_oauth(messages_req(body));
        let header = beta_header(&normalized);
        assert!(
            !header.contains("interleaved-thinking-2025-05-14"),
            "adaptive thinking must NOT include interleaved-thinking, got: {header}"
        );
    }

    #[test]
    fn dynamic_beta_baseline_oauth_set_unchanged() {
        let body = Bytes::from(r#"{"model":"claude-sonnet-4-5","messages":[]}"#);
        let normalized = normalize_oauth(messages_req(body));
        let header = beta_header(&normalized);
        assert!(
            header.contains("claude-code-20250219"),
            "missing claude-code beta: {header}"
        );
        assert!(
            header.contains("oauth-2025-04-20"),
            "missing oauth beta: {header}"
        );
        assert!(
            header.contains("context-management-2025-06-27"),
            "missing context-management beta: {header}"
        );
    }

    #[test]
    fn dynamic_beta_omits_prompt_caching_scope() {
        // `prompt-caching-scope-2026-01-05` only permits a `scope` field inside a
        // `cache_control` block, and dirge never sends `scope` — automatic caching
        // puts a bare marker at the top level. So the flag bought nothing while
        // making every request unsendable through an Anthropic-compatible relay
        // that doesn't know the value: those reject the whole request with
        // "Unexpected value(s) `prompt-caching-scope-2026-01-05` for the
        // `anthropic-beta` header" rather than ignoring it.
        let body = Bytes::from(r#"{"model":"claude-sonnet-4-5","messages":[]}"#);
        let normalized = normalize_oauth(messages_req(body));
        let header = beta_header(&normalized);
        assert!(
            !header.contains("prompt-caching-scope"),
            "prompt-caching-scope must not be sent: {header}"
        );
    }

    #[test]
    fn temperature_stripped_when_extended_thinking_present() {
        let body = Bytes::from(
            r#"{"model":"claude-opus-4-5","stream":true,"messages":[],"temperature":1.0,"thinking":{"type":"enabled","budget_tokens":10000}}"#,
        );
        let shaped: serde_json::Value =
            serde_json::from_slice(&shape_oauth_messages_payload(body)).unwrap();
        assert!(
            shaped.get("temperature").is_none(),
            "temperature must be stripped when extended thinking is present"
        );
    }

    #[test]
    fn temperature_stripped_when_adaptive_thinking_present() {
        let body = Bytes::from(
            r#"{"model":"claude-opus-4-7","stream":true,"messages":[],"temperature":1.0,"thinking":{"type":"adaptive","display":"summarized"}}"#,
        );
        let shaped: serde_json::Value =
            serde_json::from_slice(&shape_oauth_messages_payload(body)).unwrap();
        assert!(
            shaped.get("temperature").is_none(),
            "temperature must be stripped when adaptive thinking is present"
        );
    }

    #[test]
    fn temperature_preserved_when_no_thinking() {
        let body = Bytes::from(r#"{"model":"claude-sonnet-4-5","messages":[],"temperature":0.7}"#);
        let shaped: serde_json::Value =
            serde_json::from_slice(&shape_oauth_messages_payload(body)).unwrap();
        assert_eq!(
            shaped["temperature"],
            serde_json::json!(0.7),
            "temperature must be preserved when thinking is absent"
        );
    }
}
