use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
#[cfg(feature = "vigil")]
use serde::Serialize;

use crate::session::storage;

#[cfg(feature = "mcp")]
use crate::extras::mcp::config::McpServerConfig;

#[cfg(feature = "acp")]
use crate::extras::acp::config::AcpServerConfig;

/// Unified provider declaration. One entry per alias in
/// `config.providers`. The map KEY is the alias the rest of the
/// config (and `provider`, `review_provider`, etc.) refers to.
///
/// `provider_type` is optional: when the alias matches a built-in
/// (anthropic, cerebras, deepseek, gemini, glm, kimi, ollama, openai, opencode,
/// openrouter, requesty, opper, cheaperinference, uberllm, standardcompute, or custom), it is inferred from the key. Set it only when aliasing
/// a built-in backend under a different name — e.g.
/// `"ollama": { "provider_type": "openai", "base_url": "..." }`
/// aliases the OpenAI-compatible backend under the alias `ollama`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAuth {
    #[serde(alias = "api-key")]
    ApiKey,
    #[serde(
        alias = "chatgpt",
        alias = "chat-gpt",
        alias = "chatgpt_auth_tokens",
        alias = "codex"
    )]
    ChatGpt,
    #[serde(alias = "claude-code", alias = "claude_code", alias = "claude")]
    Anthropic,
    #[serde(alias = "kimi-code", alias = "kimi_code", alias = "moonshot")]
    Kimi,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct ProviderEntry {
    pub provider_type: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    /// Authentication source for this provider. Default is API-key
    /// auth. Set to `chatgpt` to reuse Codex ChatGPT-login tokens
    /// (`CODEX_ACCESS_TOKEN` or `CODEX_HOME/auth.json`).
    pub auth: Option<ProviderAuth>,
    /// Name of the env var holding the API key. Kept for backward
    /// compatibility — prefer `api_key` with `${VAR}` interpolation
    /// for clarity.
    pub api_key_env: Option<String>,
    /// API key for this provider. Accepts a literal key OR shell-style
    /// `${ENV_VAR}` interpolation (expanded at use time). Takes
    /// precedence over `api_key_env`. Accepts both `api_key` and
    /// `apiKey` in the JSON.
    #[serde(alias = "apiKey")]
    pub api_key: Option<String>,
    /// Extra HTTP headers sent with requests to this provider. Accepts
    /// literal strings OR `${ENV_VAR}` interpolation.
    pub headers: Option<HashMap<String, String>>,
    /// Set to true to allow `http://` URLs (insecure). Default false —
    /// only `https://` is accepted. Non-https endpoints send every
    /// prompt, file content, and tool result in plaintext over the
    /// network. Only enable for local-only proxies (ollama, vllm, etc.)
    /// that are NOT reachable from other hosts.
    pub allow_insecure: bool,
    /// Explicit override for image (multimodal) support on this
    /// provider. `Some(true)`/`Some(false)` wins over the model-name
    /// heuristic; `None` (default) defers to the heuristic. Use this to
    /// enable pasting for a vision model behind a generic provider
    /// type, or to disable it for a text-only model under a normally
    /// multimodal provider.
    pub multimodal: Option<bool>,
    /// Per-provider override for the streaming chunk timeout. Same
    /// units / semantics as the top-level `stream_chunk_timeout_secs`
    /// but takes precedence for this specific provider.
    pub stream_chunk_timeout_secs: Option<u64>,
    /// Context window (tokens) for this provider's model, overriding both
    /// the built-in model table and the top-level `context_window`
    /// (GH #772).
    ///
    /// The top-level key applies to every provider at once, so with more
    /// than one configured there was no way to correct one model's window
    /// without corrupting the others'. That matters more than it sounds:
    /// this number is the denominator of every compaction tier, so a wrong
    /// one folds a context with room to spare, or fails to fold one without.
    ///
    /// Set it for a local model, whose window is whatever the server was
    /// started with (`llama-server -c 65536`) and which the table cannot
    /// know — a local model is named by its file path.
    pub context_window: Option<u64>,
    /// Default reasoning effort for this provider's model. Accepts the
    /// human/wire names `off` / `minimal` / `low` / `medium` / `high` /
    /// `xhigh` / `max`. `xhigh` and `max` are distinct tiers, not aliases —
    /// providers without an `xhigh` fold it to whichever of theirs is
    /// nearest. A `/effort` session override takes precedence over this;
    /// `None` leaves thinking at the loop default.
    /// An unrecognized value fails soft (warned at build time, ignored).
    pub effort: Option<String>,
    /// Per-provider model options. Free-form map; known keys are
    /// honored by the request builder, unknown keys are ignored.
    /// Currently honored: `temperature` (f64, overrides cfg/CLI for
    /// requests routed through this provider).
    pub options: Option<serde_json::Map<String, serde_json::Value>>,
}

impl ProviderEntry {
    /// Resolve the API key declared on this entry, expanding
    /// `${VAR}` interpolation against the process environment.
    /// Returns:
    /// - `Some(Ok(key))` when a literal or successfully-expanded key is available
    /// - `Some(Err(missing_var))` when `${VAR}` is configured but the env var is unset
    /// - `None` when no `api_key` is configured on the entry
    pub fn resolved_api_key(&self) -> Option<Result<String, String>> {
        let raw = self.api_key.as_deref()?;
        if let Some(name) = raw.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
            match std::env::var(name) {
                Ok(v) if !v.is_empty() => Some(Ok(v)),
                _ => Some(Err(name.to_string())),
            }
        } else {
            Some(Ok(raw.to_string()))
        }
    }

    /// Resolve configured provider headers, rejecting invalid names or values
    /// before a client is constructed.
    pub fn resolved_headers(&self) -> anyhow::Result<rig::http_client::HeaderMap> {
        let mut headers = rig::http_client::HeaderMap::new();
        for (name, raw) in self.headers.iter().flat_map(|m| m.iter()) {
            let header_name = http::HeaderName::try_from(name)
                .map_err(|e| anyhow::anyhow!("invalid provider header name `{name}`: {e}"))?;
            let value = raw
                .strip_prefix("${")
                .and_then(|s| s.strip_suffix('}'))
                .map(|var| {
                    std::env::var(var).map_err(|_| {
                        anyhow::anyhow!(
                            "provider header `{name}` references unset environment variable `{var}`"
                        )
                    })
                })
                .transpose()?
                .map_or_else(
                    || http::HeaderValue::try_from(raw),
                    http::HeaderValue::try_from,
                )
                .map_err(|e| anyhow::anyhow!("invalid value for provider header `{name}`: {e}"))?;
            headers.insert(header_name, value);
        }
        Ok(headers)
    }

    /// `options.temperature` as an f64 when set. Other shapes (string,
    /// integer, missing) return `None`.
    pub fn options_temperature(&self) -> Option<f64> {
        self.options.as_ref()?.get("temperature")?.as_f64()
    }

    /// Resolve this provider's configured default reasoning effort into a
    /// `ThinkingLevel`. Returns `Ok(None)` when no `effort` is configured.
    /// `Err(raw)` reports an unrecognized value so the caller can warn at
    /// build time rather than silently swallowing a config typo.
    pub fn resolved_effort(
        &self,
    ) -> Result<Option<crate::agent::agent_loop::types::ThinkingLevel>, String> {
        let Some(raw) = self.effort.as_deref() else {
            return Ok(None);
        };
        match crate::agent::agent_loop::types::ThinkingLevel::from_effort_str(raw) {
            Some(level) => Ok(Some(level)),
            None => Err(raw.to_string()),
        }
    }
}

#[cfg(test)]
mod provider_entry_tests {
    use super::ProviderEntry;

    /// Serializes the env-mutating test. `std::env::set_var` is `unsafe`
    /// because environment mutation is process-global; concurrent tests racing
    /// on env would flake.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Removes the test env var on drop so a panic mid-test can't leak it.
    struct EnvGuard(&'static str);
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe { std::env::remove_var(self.0) };
        }
    }

    #[test]
    fn resolves_literal_headers() {
        let entry: ProviderEntry = serde_json::from_value(serde_json::json!({
            "headers": {"X-Title": "dirge"}
        }))
        .unwrap();
        let headers = entry.resolved_headers().unwrap();
        assert_eq!(headers.get("x-title").unwrap(), "dirge");
    }

    #[test]
    fn rejects_invalid_header_values() {
        let entry: ProviderEntry = serde_json::from_value(serde_json::json!({
            "headers": {"X-Title": "bad\nvalue"}
        }))
        .unwrap();
        assert!(entry.resolved_headers().is_err());
    }

    #[test]
    fn resolves_env_var_headers() {
        const VAR: &str = "DIRGE_TEST_HEADER_TOKEN";
        let _lock = ENV_LOCK.lock().unwrap();
        unsafe { std::env::set_var(VAR, "s3cr3t") };
        let _guard = EnvGuard(VAR);
        let entry: ProviderEntry = serde_json::from_value(serde_json::json!({
            "headers": {"Authorization": format!("${{{VAR}}}")}
        }))
        .unwrap();
        let headers = entry.resolved_headers().unwrap();
        assert_eq!(headers.get("authorization").unwrap(), "s3cr3t");
    }

    #[test]
    fn rejects_unset_env_var_headers() {
        // A whole-value `${VAR}` that points at an unset variable is a hard
        // error, not a silent empty header.
        let entry: ProviderEntry = serde_json::from_value(serde_json::json!({
            "headers": {"Authorization": "${DIRGE_DEFINITELY_UNSET_HEADER_VAR}"}
        }))
        .unwrap();
        assert!(entry.resolved_headers().is_err());
    }

    #[test]
    fn effort_field_parses_to_thinking_level() {
        use crate::agent::agent_loop::types::ThinkingLevel;
        // `max` is its own tier (distinct from `xhigh`) after the split.
        let entry: ProviderEntry =
            serde_json::from_value(serde_json::json!({ "effort": "max" })).unwrap();
        assert_eq!(entry.resolved_effort().unwrap(), Some(ThinkingLevel::Max));
        // `xhigh` resolves distinctly.
        let entry: ProviderEntry =
            serde_json::from_value(serde_json::json!({ "effort": "xhigh" })).unwrap();
        assert_eq!(entry.resolved_effort().unwrap(), Some(ThinkingLevel::Xhigh));
    }

    #[test]
    fn effort_field_absent_is_none() {
        let entry: ProviderEntry = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(entry.resolved_effort().unwrap(), None);
    }

    #[test]
    fn effort_field_unknown_reports_error() {
        let entry: ProviderEntry =
            serde_json::from_value(serde_json::json!({ "effort": "turbo" })).unwrap();
        // Bad value is surfaced, not silently swallowed.
        assert_eq!(entry.resolved_effort(), Err("turbo".to_string()));
    }
}

/// A model's known image-input support, used by [`supports_images`].
enum ImageSupport {
    /// Known vision model (gpt-4o, claude-3, gemini-2, …).
    Yes,
    /// Known text-only model (gpt-3.5, bare gpt-4, …).
    No,
    /// Not in the table — defer to the provider-type default or the
    /// explicit override.
    Unknown,
}

fn model_image_support(model: &str) -> ImageSupport {
    let m = model.to_ascii_lowercase();
    // Known text-only families — checked first so a multimodal
    // provider doesn't mis-report a text-only model.
    if m.starts_with("gpt-3.5")
        || m == "gpt-4"
        || m.starts_with("gpt-4-32k")
        || m.starts_with("gpt-4-0613")
        || m.starts_with("gpt-4-0314")
        || m.starts_with("o1-mini")
        || m.starts_with("o1-preview")
        || m == "gpt-oss-120b"
        || m == "zai-glm-4.7"
        // Text-only DeepSeek, but not the vision variants (deepseek-vl*),
        // which must fall through to the `-vl`/`vision` checks below.
        || (m.starts_with("deepseek") && !m.contains("-vl") && !m.contains("vision"))
    {
        return ImageSupport::No;
    }
    // Known vision-capable model families.
    let yes = m.contains("claude-3")
        || m.contains("claude-4")
        || m.contains("claude-opus")
        || m.contains("claude-sonnet")
        || m.contains("claude-haiku")
        || m.starts_with("gpt-4o")
        || m.contains("gpt-4-turbo")
        || m.contains("gpt-4-vision")
        || m.contains("gpt-4.1")
        || m.contains("gpt-4.5")
        || m.contains("gemini-1.5")
        || m.contains("gemini-2")
        || m.contains("gemini-pro")
        || m.contains("-vl")
        || m.contains("vision")
        || m.contains("llava")
        || m.contains("pixtral")
        || m == "gemma-4-31b"
        || m.starts_with("glm-4v");
    if yes {
        ImageSupport::Yes
    } else {
        ImageSupport::Unknown
    }
}

/// Default image support for a provider type, consulted only when the
/// model name is unrecognized.
fn provider_type_supports_images(provider_type: Option<&str>) -> bool {
    matches!(
        provider_type.map(|s| s.to_ascii_lowercase()).as_deref(),
        Some("anthropic")
            | Some("openai")
            | Some("gemini")
            | Some("openrouter")
            | Some("requesty")
            | Some("opper")
            | Some("cheaperinference")
            | Some("uberllm")
            | Some("standardcompute")
    )
}

/// Resolve whether the active provider/model accepts image inputs —
/// used to gate the paste-image UX. Resolution order (per the
/// image-paste design):
/// 1. explicit `multimodal` override on the provider entry (forces
///    either way — the realistic reason the field exists),
/// 2. known-model table (`Yes`/`No`); a known text-only model under a
///    normally-multimodal provider still resolves `false`,
/// 3. provider-type default.
pub fn supports_images(
    provider_type: Option<&str>,
    model: Option<&str>,
    multimodal_override: Option<bool>,
) -> bool {
    if let Some(b) = multimodal_override {
        return b;
    }
    if let Some(m) = model {
        match model_image_support(m) {
            ImageSupport::Yes => return true,
            ImageSupport::No => return false,
            ImageSupport::Unknown => {}
        }
    }
    provider_type_supports_images(provider_type)
}

#[cfg(test)]
mod image_support_tests {
    use super::*;

    #[test]
    fn override_wins() {
        assert!(supports_images(Some("openai"), Some("gpt-3.5"), Some(true)));
        assert!(!supports_images(
            Some("openai"),
            Some("gpt-4o"),
            Some(false)
        ));
    }

    #[test]
    fn known_vision_model_yes() {
        assert!(supports_images(Some("openai"), Some("gpt-4o"), None));
        assert!(supports_images(
            Some("anthropic"),
            Some("claude-3-5-sonnet-20241022"),
            None
        ));
        assert!(supports_images(
            Some("gemini"),
            Some("gemini-2.0-flash"),
            None
        ));
    }

    #[test]
    fn known_text_only_model_no_even_under_vision_provider() {
        assert!(!supports_images(
            Some("openai"),
            Some("gpt-3.5-turbo"),
            None
        ));
        assert!(!supports_images(Some("openai"), Some("gpt-4"), None));
        assert!(!supports_images(Some("openai"), Some("gpt-4-0613"), None));
        // Text-only DeepSeek stays No...
        assert!(!supports_images(
            Some("deepseek"),
            Some("deepseek-chat"),
            None
        ));
        // ...but the vision variant is not swallowed by the exclusion.
        assert!(supports_images(
            Some("deepseek"),
            Some("deepseek-vl2"),
            None
        ));
    }

    #[test]
    fn unknown_model_falls_back_to_provider_type() {
        // Unknown model under a vision provider → true.
        assert!(supports_images(
            Some("openai"),
            Some("my-custom-model"),
            None
        ));
        // Unknown model under ollama/unknown → false.
        assert!(!supports_images(
            Some("ollama"),
            Some("my-custom-model"),
            None
        ));
        assert!(!supports_images(None, None, None));
    }

    #[test]
    fn override_enables_local_model() {
        // ollama with a vision model, forced on via override.
        assert!(supports_images(
            Some("ollama"),
            Some("llama3.2-vision"),
            None
        ));
        assert!(supports_images(Some("ollama"), Some("qwen2.5"), Some(true)));
    }

    #[test]
    fn cerebras_image_support_is_model_specific() {
        let cases = [
            ("gemma-4-31b", true),
            ("gpt-oss-120b", false),
            ("zai-glm-4.7", false),
        ];

        for (model, expected) in cases {
            assert_eq!(
                supports_images(Some("cerebras"), Some(model), None),
                expected,
                "unexpected image capability for Cerebras model {model}",
            );
        }
    }
}

/// Logical role a provider can be assigned to. Used by
/// `Config::resolve_role` to look up the named provider for that
/// role (and fall back to the default for non-default roles).
///
/// `Review`, `Escalation`, `Summarization`, and `Subagent` are
/// declared for the unified role-routing surface; the
/// corresponding call-sites (background review, Phase 4
/// escalation, compaction summarizer, `task` subagent) wire up in
/// follow-up commits. They're tested today via the role
/// resolver but not yet referenced from a runtime path, so
/// `#[allow(dead_code)]` keeps the warning quiet for the
/// config-only PR.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub enum ConfigRole {
    Default,
    Review,
    Escalation,
    Summarization,
    Subagent,
    Critic,
    Approval,
    SubagentDigest,
}

/// One VSCode-style key binding: bind a key chord (or chord sequence like
/// `"ctrl-x ctrl-s"`) to a named command. `key` is a chord like `"ctrl-t"`
/// / `"pageup"` / `"ctrl-shift-x"`; `command` is one of the rebindable
/// global commands (`ui::keymap::KeyAction`) or input-editor commands
/// (`ui::keymap::InputAction`), or `"none"` to unbind the default on that
/// chord. Parsed by `ui::keymap::Keymaps::from_config`.
#[derive(Debug, Clone, Deserialize)]
pub struct KeybindingConfig {
    pub key: String,
    pub command: String,
}

/// Long-term memory retrieval tuning (dirge-4hld). Absent/default = the
/// builtin BM25 store, unchanged. `hybrid_retrieval` opts into dense+BM25
/// fusion, which additionally needs an embeddings backend (`embed_url`, plus
/// `embed_api_key_env` for hosted ones); if the backend isn't configured the
/// store silently stays BM25-only.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct MemoryConfig {
    /// Turn on hybrid (dense + BM25) memory search. Default off.
    pub hybrid_retrieval: Option<bool>,
    /// OpenAI-compatible `/v1/embeddings` endpoint URL.
    pub embed_url: Option<String>,
    /// Embedding model id; defaults to `memory_hybrid::DEFAULT_EMBED_MODEL`.
    pub embed_model: Option<String>,
    /// Env var holding the embeddings API key. Omit for a keyless local
    /// endpoint. (The key itself is never stored in config.)
    pub embed_api_key_env: Option<String>,
    /// dirge-0gxb: each turn, auto-search memory on the verbatim user message
    /// and inject the hits as a supplemental context block (never the frozen
    /// snapshot). Surfaces relevant memory the agent wouldn't think to look
    /// up. Default off.
    pub verbatim_pre_recall: Option<bool>,
    /// Require human confirmation before any `memory add` is stored. Entries
    /// are queued instead, stay out of the prompt, and are accepted, edited,
    /// rejected or added to via `/memory review`. Covers the background
    /// review and memory curator forks as well as the agent's own writes.
    /// Default off — it changes long-standing behavior.
    pub confirm_writes: Option<bool>,
    /// Which backend serves memory. Default `sqlite`, the builtin
    /// per-project and global stores. `mcp` serves memory from a tool on a
    /// configured MCP server (see `mcp`). `addon` is reserved: selecting it
    /// today leaves the session without memory, with a warning, rather than
    /// silently falling back to `sqlite`.
    pub provider: Option<MemoryBackend>,
    /// How `provider: "mcp"` reaches its server: which `mcp_servers` entry,
    /// and which tool each memory operation calls with which arguments.
    pub mcp: Option<McpMemoryConfig>,
}

/// `memory.mcp`: memory served by tools on an MCP server. Nothing here is
/// specific to one server; the operation table says how each memory
/// operation becomes a tool call.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpMemoryConfig {
    /// The name of an entry in `mcp_servers`.
    pub server: String,
    /// One entry per memory operation the server can serve. An operation
    /// left out is refused with an error when the agent asks for it.
    pub operations: McpMemoryOperations,
    /// The `mcp_servers` entry `server` names, filled in by
    /// [`Config::memory_config`]. Never read from the file.
    #[cfg(feature = "mcp")]
    #[serde(skip)]
    pub server_config: Option<McpServerConfig>,
}

/// `memory.mcp.operations`: the tool call behind each memory operation.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpMemoryOperations {
    pub view: Option<McpMemoryOperation>,
    pub add: Option<McpMemoryOperation>,
    pub queue_for_review: Option<McpMemoryOperation>,
    pub replace: Option<McpMemoryOperation>,
    pub supersede: Option<McpMemoryOperation>,
    pub remove: Option<McpMemoryOperation>,
    pub restore: Option<McpMemoryOperation>,
    pub expand: Option<McpMemoryOperation>,
    pub search: Option<McpMemoryOperation>,
    pub record_outcome: Option<McpMemoryOperation>,
    /// The text injected into the system prompt.
    pub prompt: Option<McpMemoryOperation>,
}

/// One memory operation as an MCP tool call.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpMemoryOperation {
    /// The tool to call on the server.
    pub tool: String,
    /// The tool's arguments. A string that is exactly `{name}` becomes that
    /// value with its JSON type (the key is dropped when the value is
    /// absent); `{name}` inside a longer string is replaced by its text.
    #[serde(default)]
    pub arguments: serde_json::Map<String, serde_json::Value>,
    /// A JSON pointer (`/results`) selecting the part of the tool's result
    /// the operation returns. Default: the whole result.
    #[serde(default)]
    pub result: Option<String>,
}

/// The `memory.provider` backends.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryBackend {
    #[default]
    Sqlite,
    Mcp,
    Addon,
}

impl MemoryBackend {
    /// The name as written in config.
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryBackend::Sqlite => "sqlite",
            MemoryBackend::Mcp => "mcp",
            MemoryBackend::Addon => "addon",
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct ToolsConfig {
    pub websearch: Option<bool>,
    pub webfetch: Option<bool>,
    /// Phase 3 / part 2: inline output budget for the `bash`
    /// tool. Output at-or-below this size (AND ≤200 lines) is
    /// returned verbatim; anything above is written to
    /// `~/.dirge/transient/<pid>/bash-<unix_ts>.txt` and a head/
    /// tail summary is returned to the model along with a hint
    /// telling it to use the `read` tool to inspect specific
    /// portions. Default 8 KiB. Set to a huge number to disable
    /// the relay; set lower to keep more turns inline-summarized.
    pub bash_output_inline_max_bytes: Option<usize>,
    /// As above but for the `webfetch` tool. Default 8 KiB. The
    /// 10 MiB streaming body cap inside `webfetch` itself is
    /// independent and stays as the in-memory ceiling.
    pub webfetch_output_inline_max_bytes: Option<usize>,
    /// dirge-nmv5: inline output budget for the `task` subagent
    /// tool. Subagent answers larger than this are relayed to
    /// `~/.dirge/transient/<pid>/task-<unix_ts>.txt` and the parent
    /// agent receives a head/tail summary + a `read`-tool hint to
    /// fetch the full payload. Default 8 KiB. Replaces the legacy
    /// 3000-char hard truncation that silently dropped the tail of
    /// large subagent answers.
    pub task_output_inline_max_bytes: Option<usize>,
}

/// Override block for the named per-operation timeouts, under the
/// config `timeouts` object. Every field is in seconds; unset fields
/// fall back to [`crate::timeout::Timeouts::DEFAULT`]. Mirrors the field
/// set of [`crate::timeout::Timeouts`] (dirge-onlr / dirge-4xgd) so the
/// previously scattered magic-number timeouts have one configurable home.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct TimeoutsConfig {
    pub stream_chunk_secs: Option<u64>,
    pub request_establish_secs: Option<u64>,
    pub tool_call_gap_secs: Option<u64>,
    pub tool_call_secs: Option<u64>,
    pub mcp_call_secs: Option<u64>,
    pub mcp_init_secs: Option<u64>,
    pub lsp_request_secs: Option<u64>,
    pub lsp_initialize_secs: Option<u64>,
    pub bash_secs: Option<u64>,
    pub bash_max_secs: Option<u64>,
}

/// Per-server LSP configuration. All fields optional — unspecified fields
/// fall back to the built-in defaults for the given `server_id`.
///
/// Two forms are accepted:
/// - `{ "disabled": true }` to turn off a built-in server entirely.
/// - any subset of `{ command, extensions, env, initialization, disabled }`
///   to override pieces of the default.
#[cfg(feature = "lsp")]
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct LspServerConfig {
    pub command: Option<Vec<String>>,
    pub extensions: Option<Vec<String>>,
    /// Extensions to ADD to the server's built-in list (additive — does
    /// not replace). e.g. `"extend_extensions": ["janet"]` on
    /// `clojure-lsp` keeps clj/cljs/… and also routes `.janet` files to
    /// it. Accepts `extendExtensions` too.
    #[serde(alias = "extendExtensions")]
    pub extend_extensions: Option<Vec<String>>,
    pub env: Option<HashMap<String, String>>,
    pub initialization: Option<serde_json::Value>,
    pub disabled: Option<bool>,
}

#[cfg(feature = "lsp")]
impl crate::lsp::server::AsExtensionOverride for LspServerConfig {
    fn extensions(&self) -> Option<&[String]> {
        self.extensions.as_deref()
    }
    fn extend_extensions(&self) -> Option<&[String]> {
        self.extend_extensions.as_deref()
    }
    fn disabled(&self) -> bool {
        self.disabled.unwrap_or(false)
    }
}

/// Per-plugin settings under the config `plugins` object, keyed by plugin
/// name (the directory name or the `.janet` file stem under a plugin search
/// dir). Both fields default to "unset"; the host treats that as
/// enabled + not auto-started, so existing setups load every plugin as
/// before.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PluginSettings {
    /// Load this plugin? Default true. `false` skips loading it entirely.
    pub enabled: Option<bool>,
    /// Passed to the plugin (via `harness/plugin-config`) so it can
    /// self-engage at startup instead of waiting for a trigger. Plugin-
    /// specific: e.g. `backpressured` engages its loop when this is true.
    pub auto_start: Option<bool>,
}

/// The `addons` key: the Clojure IAddon host (cargo feature `addons`).
/// Absent = enabled whenever a manifest is found in `.dirge/addons/` or
/// `~/.config/dirge/addons/`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AddonsConfig {
    /// `false` loads no addons. Default true.
    pub enabled: Option<bool>,
    /// Extra directories searched for `META-INF/addons/*.edn`.
    pub paths: Vec<String>,
    /// Extra source roots on the addon classpath (e.g. the `src` of the
    /// IAddon protocol library), before `DIRGE_ADDON_PATH`.
    pub source_paths: Vec<String>,
    /// Namespace defining the IAddon protocol functions (`addon?`,
    /// `initialize!`, `shutdown!`, `tools`, optionally `hooks` and `health`).
    pub protocol_ns: Option<String>,
    /// Seconds a prompt's run waits for `:dirge/session-start` answers
    /// before it opens without them. Default 30.
    pub session_start_timeout_secs: Option<u64>,
    /// Seconds dirge waits for `:dirge/session-end` before it goes on (and,
    /// on exit, closes the MCP servers). Default 10.
    pub session_end_timeout_secs: Option<u64>,
    /// An nREPL server inside the addon runtime (cargo feature
    /// `addons-nrepl`). Absent = no server, unless `DIRGE_ADDON_NREPL` asks.
    pub nrepl: Option<AddonsNreplConfig>,
    /// After an nREPL evaluation or `dirge.harness/refresh!`, read every
    /// addon's tools, hooks and commands again and hand the changes to the
    /// running agent. Default true.
    pub live_refresh: Option<bool>,
}

/// The `addons.nrepl` key.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AddonsNreplConfig {
    /// `false` starts no server. Default true once the key is present.
    pub enabled: Option<bool>,
    /// Port to listen on; 0 (the default) lets the OS pick one.
    pub port: Option<u16>,
    /// Address to bind. Default `127.0.0.1`.
    pub bind: Option<String>,
    /// File the bound port is written to, relative to the working directory.
    /// Default `.dirge/addons/.nrepl-port`; `""` writes none.
    pub port_file: Option<String>,
}

/// Prompt-compression engine config. Disabled → no compression. Enabled with
/// no preset → the "dirge" default (lossless transforms + tool-output
/// windowing, no output-shaping). Other presets (e.g. `"agent"`,
/// `"aggressive"`, `"auto"`, `"rag"`, `"code"`) enable lossy stages AND
/// output-shaping directives that alter the model's output — they are an
/// opt-in escape hatch, not a tuning knob. Runtime env: `DIRGE_COMPRESSION=0`
/// or `off` disables regardless of this setting; `DIRGE_COMPRESSION_PRESET`
/// overrides the preset name.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Compression {
    pub enabled: Option<bool>,
    pub preset: Option<String>,
    /// Let tool-output windowing touch the user's own messages. Absent → `false`.
    /// Exists so `scripts/loop-ab.sh` can run a control arm on the pre-dirge-09e8
    /// behavior; there is no reason to turn it on otherwise.
    pub trim_user_text: Option<bool>,
    /// Let tool-output windowing fold and window code / file excerpts. Absent →
    /// `false`. Same A/B-control caveat as `trim_user_text`.
    pub window_code: Option<bool>,
    /// Elision-header wording: `"explicit"` (default) or `"legacy"`.
    pub header: Option<String>,
    /// Honor `read(verbatim=true)`'s compression opt-out. Absent → `true`.
    pub verbatim: Option<bool>,
}

/// Prompt-cache policy (dirge-cbgz). `ttl` is `"5m"` or `"1h"` and sets the lifetime of
/// the automatic cache breakpoint on providers that take one. 1h cache writes cost 2x
/// base input against 1.25x for 5m, while a read refreshes a 5m entry, so 5m is cheaper
/// on a continuously active session and 1h wins across idle gaps. Absent → 1h, the
/// shipped default. Runtime env: `DIRGE_PROMPT_CACHE_TTL` overrides this setting.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PromptCache {
    pub ttl: Option<String>,
}

/// Optional desktop notification settings. The block is absent/off by default;
/// when enabled, individual event classes default to on so a minimal
/// `{ "enabled": true }` does the useful thing.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct DesktopNotificationConfig {
    pub enabled: Option<bool>,
    pub on_completion: Option<bool>,
    pub on_input_required: Option<bool>,
}

/// `lsp = true`  → enable built-in servers with default commands.
/// `lsp = false` → disable LSP entirely.
/// `lsp = { server-id = { … } }` → enable defaults, overriding the named
///   servers with the provided config.
#[cfg(feature = "lsp")]
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum LspConfig {
    Enabled(bool),
    Servers(HashMap<String, LspServerConfig>),
}

#[cfg(feature = "lsp")]
impl LspConfig {
    /// `true` when LSP should be on. Defaults to enabled.
    pub fn is_enabled(&self) -> bool {
        match self {
            LspConfig::Enabled(b) => *b,
            LspConfig::Servers(_) => true,
        }
    }

    /// Per-server overrides keyed by server id. Empty when LSP is a bool.
    pub fn server_overrides(&self) -> &HashMap<String, LspServerConfig> {
        match self {
            LspConfig::Enabled(_) => {
                // Empty borrow without allocating per-call.
                static EMPTY: std::sync::OnceLock<HashMap<String, LspServerConfig>> =
                    std::sync::OnceLock::new();
                EMPTY.get_or_init(HashMap::new)
            }
            LspConfig::Servers(map) => map,
        }
    }
}

/// Sandbox mode from config.json. Accepts:
/// - `true` / `false` (bool)
/// - `"off"` / `"bwrap"` / `"microvm"` (string)
/// - `{"mode": "microvm", "image": "...", "cpus": 2, "memory_mib": 1024}` (object)
///
/// Backward compatibility: the old form `{"mode": "microvm", "microvm": {"image": "..."}}`
/// is still accepted transparently.
///
/// TODO(sandbox-net): network filtering
///   The microVM gets full outbound network via TSI (Transparent Socket
///   Impersonation). There is currently NO domain/IP allowlisting —
///   any process in the guest can reach any host on the internet.
///   The plan is to add a host-side SNI proxy that intercepts all
///   guest TCP port 443 traffic, checks the TLS Server Name Indication
///   against a configurable `domains_allowlist`, and drops non-matching
///   connections. Port 80 HTTP would be blocked entirely (force HTTPS).
///   The proxy would run as a lightweight sidecar spawned by the runner
///   and connected via `krun_add_net_unixstream`. Until that's done,
///   the VM has unrestricted outbound network access.
#[derive(Debug, Clone, Default)]
pub struct SandboxConfig {
    pub mode: Option<String>,
    pub image: Option<String>,
    pub cpus: Option<u8>,
    pub memory_mib: Option<u32>,
}

impl SandboxConfig {
    pub fn to_mode(&self) -> crate::sandbox::SandboxMode {
        #[cfg(feature = "sandbox-microvm")]
        {
            match self.mode.as_deref() {
                Some("microvm") => crate::sandbox::SandboxMode::Microvm,
                Some("off") => crate::sandbox::SandboxMode::Off,
                _ => crate::sandbox::SandboxMode::Bwrap,
            }
        }
        #[cfg(not(feature = "sandbox-microvm"))]
        {
            match self.mode.as_deref() {
                Some("microvm") => {
                    eprintln!(
                        "warning: sandbox=microvm in config but dirge was built without the sandbox-microvm feature. Using bwrap instead."
                    );
                    crate::sandbox::SandboxMode::Bwrap
                }
                Some("off") => crate::sandbox::SandboxMode::Off,
                _ => crate::sandbox::SandboxMode::Bwrap,
            }
        }
    }
}

// ── deserialization glue: accept old flat forms too ──────────────

/// Convert a JSON value to a bounded integer, erroring (not wrapping)
/// when it isn't a non-negative integer in range for `T`. dirge-mt91:
/// the legacy nested-microvm path used `as u8`/`as u32` casts that
/// silently wrapped.
fn checked_u64<T, E>(v: &serde_json::Value, field: &str) -> Result<T, E>
where
    T: TryFrom<u64>,
    E: serde::de::Error,
{
    let n = v
        .as_u64()
        .ok_or_else(|| E::custom(format!("microvm.{field} must be a non-negative integer")))?;
    T::try_from(n).map_err(|_| E::custom(format!("microvm.{field} value {n} out of range")))
}

impl<'de> Deserialize<'de> for SandboxConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de;

        struct SandboxConfigVisitor;

        impl<'de> de::Visitor<'de> for SandboxConfigVisitor {
            type Value = SandboxConfig;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str(
                    "a sandbox mode string, bool, or {mode, image, cpus, memory_mib} object",
                )
            }

            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(SandboxConfig {
                    mode: Some(if v { "bwrap" } else { "off" }.to_string()),
                    ..Default::default()
                })
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(SandboxConfig {
                    mode: Some(v.to_string()),
                    ..Default::default()
                })
            }

            fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut mode: Option<String> = None;
                let mut image: Option<String> = None;
                let mut cpus: Option<u8> = None;
                let mut memory_mib: Option<u32> = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "mode" => mode = Some(map.next_value()?),
                        "image" => image = Some(map.next_value()?),
                        "cpus" => cpus = Some(map.next_value()?),
                        "memory_mib" => memory_mib = Some(map.next_value()?),
                        // Accept old nested microvm: {image, cpus, memory_mib}.
                        // dirge-mt91: bound the integer casts — `as u8`/`as u32`
                        // silently wrapped (256 CPUs → 0). Out-of-range errors.
                        "microvm" => {
                            let sub: serde_json::Value = map.next_value()?;
                            if let Some(obj) = sub.as_object() {
                                if image.is_none() {
                                    image =
                                        obj.get("image").and_then(|v| v.as_str().map(String::from));
                                }
                                if cpus.is_none()
                                    && let Some(v) = obj.get("cpus")
                                {
                                    cpus = Some(checked_u64::<u8, M::Error>(v, "cpus")?);
                                }
                                if memory_mib.is_none()
                                    && let Some(v) = obj.get("memory_mib")
                                {
                                    memory_mib =
                                        Some(checked_u64::<u32, M::Error>(v, "memory_mib")?);
                                }
                            }
                        }
                        _ => {
                            let _: de::IgnoredAny = map.next_value()?;
                        }
                    }
                }
                Ok(SandboxConfig {
                    mode,
                    image,
                    cpus,
                    memory_mib,
                })
            }
        }

        deserializer.deserialize_any(SandboxConfigVisitor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubagentDispatchStrategy {
    #[default]
    Off,
    Optional,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubagentWriteIsolation {
    #[default]
    Auto,
    Worktree,
    Serialize,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub provider: Option<String>,
    /// Default authentication source for providers that do not set
    /// `providers.<name>.auth`. `ApiKey` remains the implicit default.
    pub auth: Option<ProviderAuth>,
    /// Shell binary path for non-sandboxed bash execution.
    /// Default: `"bash"` (looked up via $PATH by the OS spawn mechanism).
    pub shell: Option<String>,
    pub max_tokens: Option<u64>,
    pub temperature: Option<f64>,
    pub no_tools: Option<bool>,
    pub no_context_files: Option<bool>,
    /// Suppress on-disk skill discovery entirely: no preamble catalog and
    /// nothing loadable through the `skill` tool.
    ///
    /// dirge-69oe.4: restate loaded skills' declared `anchor:` sections every
    /// N turn boundaries. `0` (the default) is off.
    ///
    /// Preserving an anchor through a fold, which happens whenever a skill
    /// declares one, keeps it from being lost. This is the other half: some
    /// skills state that their anchor has to RECUR — J-Space asks for its
    /// premise every third seam and its own verifier calls the verbatim
    /// recurrence the mechanism rather than an optimisation. A skill that only
    /// needed to survive a fold should not also pay a timer, so the rate is the
    /// operator's to set and nothing fires unless it is.
    pub skill_anchor_interval: Option<u32>,

    /// dirge-a34y. `skill::discover_skills` spans the global tiers under
    /// `$HOME` plus every project ancestor, and consults neither
    /// `DIRGE_CONFIG_DIR` nor `DIRGE_DATA_DIR`. An A/B harness that
    /// isolates those two therefore still inherits whatever skills the
    /// machine happens to carry, in the cached prefix of every request.
    /// Overriding `$HOME` would isolate it but break OAuth, whose
    /// credentials live at `~/.codex/auth.json` and
    /// `~/.claude/.credentials.json` — a context confound traded for an
    /// auth failure. This flag is the safe lever, and it doubles as an
    /// A/B arm for the skill dimension of first-turn composition.
    pub no_skills: Option<bool>,
    pub context_window: Option<u64>,
    /// Breadcrumb tool schemas for a small context window (dirge-tva8):
    /// `auto` *(default)*, `on`, `off`.
    ///
    /// `auto` trims each tool's description to its first sentence when the
    /// resolved window is at or below
    /// [`compact_schema::SMALL_WINDOW_TOKENS`](crate::agent::agent_loop::compact_schema::SMALL_WINDOW_TOKENS).
    /// Measured, the full tool surface is ~16k tokens with the built-ins alone
    /// and ~32.6k with MCP servers loaded — the latter larger than a 32k window
    /// in its entirety, so such a run could not take a single turn.
    ///
    /// Nothing structural is trimmed and no tool is dropped: the model keeps
    /// everything it needs to form a well-formed call and loses the prose about
    /// when to prefer one tool over another. `on` forces it for a large window
    /// (worth trying if the tool surface is unusually big); `off` keeps full
    /// descriptions on a small one.
    pub compact_tool_schemas: Option<String>,
    pub reserve_tokens: Option<u64>,
    pub keep_recent_tokens: Option<u64>,
    pub max_agent_turns: Option<usize>,
    /// dirge-1ug5: absolute cap on one turn's reasoning trace, in estimated
    /// tokens. Enforced on our side of the stream — the provider-side thinking
    /// budget is a request, and a locally-served model honours it only as far as
    /// its template does. Crossing it cuts the trace off and disables thinking
    /// for the rest of the task.
    ///
    /// Absent (the default) derives the cap per turn instead: twice whatever the
    /// turn's thinking level was actually granted, so it can never contradict
    /// the allocation the same request asked for (dirge-vzsy). Set to `0` to
    /// disable the breaker entirely.
    pub thinking_budget_tokens: Option<usize>,
    pub compact_enabled: Option<bool>,
    /// dirge-4nix: recurrence-weighted salience graduation for the memory
    /// curator. Detect near-duplicate entries and boost the representative's
    /// salience. Default true when absent. Set to `false` to disable.
    pub memory_graduation: Option<bool>,
    /// Unified provider map. Keyed by alias; the alias is what
    /// `provider` / `review_provider` / `escalation_provider` /
    /// `summarization_provider` / `subagent_provider` reference.
    /// Each entry's `provider_type` defaults to the alias key
    /// when omitted.
    pub providers: Option<HashMap<String, ProviderEntry>>,
    /// User-defined agent profiles (dirge-ykeu), keyed by name. Each is a
    /// `{ prompt, model, allow_tools/deny_tools, reasoning, temperature }`
    /// bundle. Lowest-precedence source — `.dirge/agents/*.md` and
    /// `~/.config/dirge/agents/*.md` files override same-named entries here.
    /// Absent = no profiles (fully opt-in; today's behavior unchanged).
    pub agents: Option<HashMap<String, crate::context::agent_defs::AgentConfig>>,
    /// Per-plugin settings, keyed by plugin name (the directory name or
    /// the `.janet` file stem under a plugin search dir). Absent entry =
    /// enabled, not auto-started (backward compatible).
    pub plugins: Option<HashMap<String, PluginSettings>>,
    /// Clojure IAddon host settings (cargo feature `addons`). Absent =
    /// load every addon found in the default search directories.
    pub addons: Option<AddonsConfig>,
    /// Claude-Code-compatible command hooks: the same shape as the `hooks`
    /// key of Claude Code's `settings.json` (event name to matcher groups
    /// of `{ "type": "command", "command", "timeout" }`). Absent = none.
    pub hooks: Option<crate::agent::command_hooks::HooksConfig>,
    /// When true, also run the hooks declared in `~/.claude/settings.json`
    /// and the project's `.claude/settings.json` /
    /// `.claude/settings.local.json`. Default false.
    pub claude_hooks: Option<bool>,
    /// Optional OS-level desktop notifications for turn completion and
    /// prompts waiting on human input. Absent/off by default.
    pub desktop_notifications: Option<DesktopNotificationConfig>,
    /// External panel feed: a Server-Sent Events producer that drives
    /// the side panels and posts notifications (`docs/panel-feed.md`).
    /// Absent = off. Set `discovery_dir` (a directory holding a 0600
    /// `dirge.json`, relative paths under `$XDG_RUNTIME_DIR`) or `url`
    /// plus an optional `token_file`; `enabled = false` turns it off.
    pub panel_feed: Option<crate::extras::panel_feed::discovery::PanelFeedConfig>,
    /// Prompt-compression engine config. `enabled = false` or
    /// `DIRGE_COMPRESSION=0` disables compression at runtime even when the
    /// feature is compiled in; the `preset` key picks the compression profile.
    pub compression: Option<Compression>,
    /// Prompt-cache policy. Only `ttl` today (`"5m"` or `"1h"`), picking the lifetime
    /// of the automatic cache breakpoint. Absent → 1h.
    pub prompt_cache: Option<PromptCache>,
    pub permission: Option<serde_json::Value>,
    pub restrictive: Option<bool>,
    pub accept_all: Option<bool>,
    pub yolo: Option<bool>,
    pub sandbox: Option<SandboxConfig>,
    /// OCI image for microVM sandbox (e.g. "local://dirge-microvm:alpine",
    /// "docker.io/library/debian:stable-slim"). **Deprecated:** prefer the
    /// nested `sandbox.microvm.image` key for new configs. This top-level
    /// key still works as a fallback.
    pub microvm_image: Option<String>,
    pub default_permission_mode: Option<String>,
    pub show_tool_details: Option<bool>,
    pub show_edit_diff: Option<bool>,
    /// TUI animations (avatar face toggling, spinner repaint timer).
    /// Default true. Set to false to reduce terminal flicker and CPU
    /// usage; the avatar freezes to a static face.
    pub animations_enabled: Option<bool>,
    /// Make the model's thinking/reasoning burst visible by default,
    /// without having to press Ctrl+O each turn (GH #461). Absent or
    /// `false` keeps today's behavior (reasoning hidden until toggled).
    pub show_reasoning: Option<bool>,
    /// Preferred default pane layout for the TUI: a `|`/`,`/space-
    /// separated subset of `left`, `main`, `right` (e.g.
    /// `"left|main|right"`, `"main"`, `"main|right"`). The main pane is
    /// always shown; this picks which side panels appear at startup. The
    /// `/display` command overrides it at runtime. Absent → both side
    /// panels follow the automatic width-based behavior.
    pub display: Option<String>,
    pub tool_result_max_chars: Option<usize>,
    /// Cap on tool-result body lines shown by default inside a tool
    /// chamber. Anything past this collapses to a
    /// `↓ N more lines (Ctrl+O to expand)` footer, and the user can
    /// re-print the most recent collapsed result in full via Ctrl+O.
    /// `tool_result_max_chars` still applies on top as a hard
    /// character ceiling for the displayed slice.
    pub tool_result_max_lines: Option<usize>,
    /// Per-chunk read deadline for streaming LLM responses, in seconds.
    /// Default 300s (5 min). Bump higher (600–900) if you use models
    /// with very long reasoning budgets (Claude 3.7 extended thinking,
    /// GPT-5 thinking, etc.) and see false-positive "stream chunk timed
    /// out" errors mid-turn. Set lower if you want faster failure
    /// detection on flaky networks; below ~60s is risky on reasoning
    /// models.
    pub stream_chunk_timeout_secs: Option<u64>,
    pub default_prompt: Option<String>,
    /// Optional provider to use for background review at session end.
    /// When not set, the review fork reuses the main session's provider.
    pub review_provider: Option<String>,
    /// Optional provider for escalation (Phase 4 future hook).
    pub escalation_provider: Option<String>,
    /// Optional provider for context summarization / compaction.
    pub summarization_provider: Option<String>,
    /// Optional cheap provider (e.g. a DeepSeek alias) that digests a
    /// subagent's final answer when it is too large to hand the parent
    /// inline. The parent gets the digest plus the path to the full text,
    /// instead of a head/tail excerpt. Unset keeps the excerpt.
    pub subagent_digest_provider: Option<String>,
    /// Early-fold threshold as a fraction of the model's context window
    /// (e.g. `0.5`). Lowers the point at which history folds into a
    /// summary — and thus when the durable session checkpoint is written
    /// — so it captures earlier, from more coherent context (MiMo's
    /// "compress before the window fills" insight). Clamped to
    /// `0.3..=0.75`; out-of-range or unset keeps the `0.75` default.
    /// Installed process-wide at startup.
    pub compaction_fold_threshold: Option<f64>,
    /// Working-context budget in tokens (default: 250_000). The compaction
    /// decision treats the effective window as `min(model_window, this)`, so
    /// models below 250k use their own window while larger models are capped.
    /// Set lower (e.g. 100_000) for stricter folding on cost-sensitive
    /// routes. Floored at 16k; a value above the model's real window is a
    /// no-op (the window wins). Installed process-wide at startup.
    pub context_target: Option<u64>,
    /// Per-result token cap for `read` excerpts (default: 12_000). Every tool
    /// result is head+tail truncated at the turn-end cap (3000 tokens, or 1000
    /// once context passes 60%); a file excerpt gets this roomier allowance
    /// instead, because it is the material the next edit is written against and
    /// `edit_lines` anchors on line hashes that only survive while the rows are
    /// intact (GH #755). Raise it for a codebase of large files, or set it to
    /// 3000 to hold reads to the same cap as any other tool output. Floored at
    /// 3000; the aggressive tier still overrides it, since a roomier allowance
    /// is worth nothing if the request stops fitting. Installed process-wide at
    /// startup.
    pub file_excerpt_cap_tokens: Option<u64>,
    /// Incremental background checkpoint (MiMo-style): refresh the durable
    /// session checkpoint at 20%-interval usage thresholds, in the
    /// background, without folding the live context — so a resume after a
    /// crash/quit recovers a fresh state. Default ON; set `false` to
    /// disable (skips the background summary calls). Installed process-wide
    /// at startup.
    pub incremental_checkpoint: Option<bool>,
    /// Optional provider for sub-agents (`task` tool).
    pub subagent_provider: Option<String>,
    /// Coordinator policy for tiered subagent dispatch. Missing, empty, and
    /// unknown values keep the legacy uncoordinated behavior.
    pub subagent_dispatch_strategy: Option<String>,
    /// Writer isolation policy for coordinated read-write subagents.
    pub subagent_write_isolation: Option<String>,
    /// Optional provider for the F6 in-loop critic (tier 3). When set,
    /// the verifier escalates to a bounded LLM critique at finalization
    /// on substantive runs. Unset (default) = no critic, no cost.
    pub critic_provider: Option<String>,
    /// Optional system-preamble override for the in-loop critic. When set,
    /// replaces the built-in `CRITIC_PREAMBLE` for every prompt unless a
    /// prompt's own `critic_preamble` frontmatter overrides it. Unset
    /// (default) = built-in critic stance. See `resolve_critic_preamble`.
    pub critic_preamble: Option<String>,
    /// How the finalization judge reviews the run's diff. One of
    /// `off` / `advisory` / `blocking` (case-insensitive, trimmed). dirge-8v98:
    /// the diff review is folded into the completeness critic — ONE judge call
    /// that both checks the task is done and reviews the diff for defects,
    /// re-entering the loop with a single consolidated follow-up so the agent
    /// actually acts on findings. `advisory` *(default)* reviews the diff and
    /// re-enters ONCE (one-shot) with any findings — high/critical as must-fix,
    /// medium/low as optional. `blocking` persists across finalizations,
    /// re-reviewing until the diff is clean (bounded). `off` reviews
    /// completeness only (no diff capture, no extra cost). A prompt's
    /// `code_review` front-matter overrides this per-prompt; only meaningful
    /// when a `critic_provider` is set. See
    /// [`resolve_code_review_mode`](Self::resolve_code_review_mode).
    pub code_review: Option<String>,
    /// How the open-issues finalization gate engages. One of `off` /
    /// `advisory` / `blocking` (case-insensitive, trimmed). `off` *(default
    /// — unlike code-review, this gate is opt-in because nagging is
    /// intrusive)* emits nothing. `advisory` surfaces a one-shot
    /// `SystemNotice` when this session left issues open. `blocking`
    /// re-enters the loop (bounded) so the agent can't finish until it
    /// closes or defers its session-scoped issues. See
    /// [`resolve_open_issues_gate_mode`](Self::resolve_open_issues_gate_mode).
    pub open_issues_gate: Option<String>,
    /// How tiered verification engages (dirge-uw2l.2). One of `off` /
    /// `advisory` / `blocking` (case-insensitive, trimmed). `off`
    /// *(default)* is byte-identical to the untiered gate: build/test
    /// commands are recognized but never classified, and the run gets at
    /// most the one legacy nudge. `advisory` splits commands into a fast
    /// tier (typecheck/lint/targeted test) and a slow tier (full
    /// suite/build), reminds the agent once mid-run to run a fast check
    /// when edits pile up unverified, and escalates once at finalization
    /// when only the fast tier ever passed. `blocking` repeats that
    /// escalation, bounded. See
    /// [`resolve_verification_tiers_mode`](Self::resolve_verification_tiers_mode).
    pub verification_tiers: Option<String>,
    /// How the safe-state abort rung engages (dirge-uw2l.4). One of `off` /
    /// `advisory` (case-insensitive, trimmed). `off` *(default)* is
    /// byte-identical to the loop without the rung: nothing is injected, no
    /// green marker is kept, no file is touched. `advisory` adds a third
    /// failure-ladder rung that, when the failure streak reaches 2× the
    /// recovery-checkpoint threshold AND unverified code edits sit on the tree
    /// AND a verified-green point exists behind the run, replaces that
    /// boundary's checkpoint with a single "abort this approach, re-plan"
    /// message carrying the reflexion log and the failure excerpts. It performs
    /// NO file writes — the model decides whether to revert (via `/rewind` or
    /// re-editing) and re-plan. An automatic restore (`auto`) is destructive
    /// behind the model's back and is blocked on snapshot coverage for
    /// `bash`-mutated files — see dirge-uw2l.6 — so `auto` (and any other
    /// unrecognized value) is rejected and falls back to `off` with a warning
    /// rather than silently doing something other than what its name says.
    /// See [`resolve_safe_state_abort_mode`](Self::resolve_safe_state_abort_mode).
    pub safe_state_abort: Option<String>,
    /// How the publish-state guard engages (dirge-1elu.1): `off` / `advisory`
    /// / `blocking` (case-insensitive, trimmed). `off` *(default)* is
    /// byte-identical to the loop without the guard. `advisory` injects a
    /// model-visible warning (bounded at 2 per run) when a command would
    /// discard verified-green work but lets the call run; `blocking` suppresses
    /// the call pre-dispatch and returns an error naming the protected paths —
    /// with no override token (the paper's overrideable iteration-5 guard
    /// leaked). See [`resolve_publish_guard_mode`](Self::resolve_publish_guard_mode).
    pub publish_guard: Option<String>,
    /// How the deterministic claim/evidence gate engages (dirge-d0e5.2):
    /// `off` / `advisory` / `blocking` (case-insensitive, trimmed).
    /// `advisory` *(default since dirge-lavc)* delivers ONE model-visible
    /// nudge per run when the final answer claims a verification result or
    /// a change the run's evidence does not support; `blocking` re-enters up
    /// to three times and stays opt-in. `off` is byte-identical to the loop
    /// without the gate. See
    /// [`resolve_claim_gate_mode`](Self::resolve_claim_gate_mode) for why
    /// the default flipped.
    pub claim_gate: Option<String>,
    /// dirge-2m68: deterministic completeness gate. `off` / `advisory`
    /// *(default)* / `blocking`, case-insensitive and trimmed. Fires ONE
    /// model-visible nudge per run when the final answer states
    /// first-person work the model still intended to do while the run is
    /// finalizing. Costs no LLM call. `off` is byte-identical to the loop
    /// without the gate. See
    /// [`resolve_completeness_gate_mode`](Self::resolve_completeness_gate_mode).
    pub completeness_gate: Option<String>,
    /// dirge-lavc GAP 1: artifact-scope sourcing gate. `off` *(default)* —
    /// deliberately opt-in until it has real-world mileage. When armed
    /// (`advisory`/`blocking`), scans ADDED comment lines in the run's diff
    /// for assertions of having consulted an external source ("checked Aug
    /// 2026", "per the", "pricing page") and fires one model-visible nudge
    /// when no fetch/search tool ran this run. Unlike `claim_gate`, the
    /// absent default is `Off`, not `Advisory`: this gate's false-positive
    /// surface (normal comments that cite RFCs, bug IDs, repo files) is
    /// much larger. See [`resolve_source_gate_mode`](Self::resolve_source_gate_mode).
    pub source_gate: Option<String>,
    /// How the ingestion-time injection scanner handles untrusted tool
    /// results (read, MCP, websearch). One of `off` / `advisory` / `block`
    /// (case-insensitive, trimmed). `advisory` *(default)* fences positive
    /// hits with a warning; `block` additionally withholds the body when
    /// ≥2 high-severity findings are present. `off` skips scanning
    /// entirely. See [`resolve_injection_scan_mode`].
    pub injection_scan: Option<String>,
    /// dirge-0g6i: optional provider for LLM auto-approval. When set, a
    /// permission prompt is routed to this model (with a safety prompt)
    /// which replies ALLOW/DENY instead of asking the human. Unset
    /// (default) = human prompts as usual. See docs/permissions.md.
    pub approval_provider: Option<String>,
    /// UI color theme. Built-ins: `phosphor` (default, 80s CRT green),
    /// `plain` (white/cyan), and `ansi` (terminal palette, including pywal).
    ///
    /// Any other value looks for a custom theme file at
    /// `~/.config/dirge/<theme>.theme.json` — see the
    /// `ui::theme` module for the JSON format. Fields not in the
    /// file inherit from the phosphor preset so minimal overrides
    /// work (e.g. just `{"accent": "magenta"}`).
    ///
    /// If neither the built-in name nor the file matches, dirge
    /// falls back to phosphor with a warning rather than refusing
    /// to start.
    pub theme: Option<String>,
    /// VSCode-style key-binding overrides for the global command keys.
    /// Each entry binds a chord to a command (see `KeybindingConfig`);
    /// applied over the built-in defaults by `ui::keymap`.
    pub keybindings: Option<Vec<KeybindingConfig>>,
    /// Enable the terminal's enhanced keyboard (kitty) protocol so distinct
    /// chords like Shift+Enter reach the input editor (Shift+Enter inserts a
    /// newline instead of submitting). Only takes effect on terminals that
    /// advertise support — kitty, Ghostty, WezTerm, foot, rio, … — and is a
    /// harmless no-op elsewhere (use Alt+Enter or Ctrl+J there). Absent =
    /// enabled; set `false` to disable if it misbehaves on your terminal.
    pub keyboard_enhancement: Option<bool>,
    /// dirge-5kkx.1: auto-cancel an in-progress emacs-style chord sequence
    /// (e.g. after `ctrl-x` of `ctrl-x ctrl-s`) when no continuing key
    /// arrives within this many milliseconds. Absent = wait indefinitely
    /// (emacs default); Esc/Ctrl+G always cancels regardless.
    pub chord_timeout_ms: Option<u64>,
    /// Cross-session Up-arrow history: how many of the most-recent prior
    /// sessions in the same project (same working directory) to mine for
    /// command history. Their user prompts are seeded into history ahead
    /// of the current session's own, so pressing Up in a fresh session
    /// recalls commands typed in earlier conversations. `None` (default)
    /// → 3. Set 0 to keep history scoped to the current session only.
    pub max_sessions: Option<usize>,
    /// User-defined aliases for built-in slash commands: `{alias: command}`.
    /// `{"exit": "quit"}` makes `/exit` run `/quit`. A leading `/` on either
    /// side is optional. Targets that aren't known built-ins warn at startup
    /// (likely typos); plugin-command targets pass through unvalidated.
    /// Aliases are expanded before dispatch (`ui::slash::aliases`) and are
    /// NOT built-ins — they don't appear in `slash_command_names()`.
    pub slash_aliases: Option<HashMap<String, String>>,
    pub tools: Option<ToolsConfig>,
    /// dirge-4hld: long-term memory retrieval tuning (hybrid dense+BM25).
    pub memory: Option<MemoryConfig>,

    /// Phase-3 (`docs/AGENTIC_LOOP_PLAN.md`): when true, ship only
    /// `tool_search` + a small always-on set in the per-turn tool
    /// defs, and let the model discover the rest via
    /// `tool_search(query)`. Default `false` — preserves the
    /// "ship every tool every turn" path. Useful on long sessions
    /// with MCP-heavy toolsets (≈30% token savings).
    pub dynamic_tool_search: Option<bool>,

    /// Opt-in "code mode" rubric: when true, append guidance nudging the
    /// model to collapse a bulk/fan-out of similar tool calls into ONE
    /// `bash` script that returns only the distilled result — keeping the
    /// raw per-item output out of context. `None`/`false` (default) omits
    /// the guidance. Off by default so it can be A/B'd against the baseline
    /// (see the harness in `scripts/`). Sibling of `dynamic_tool_search`;
    /// both trade a little prompt text for context-token savings.
    pub code_mode_rubric: Option<bool>,

    /// dirge-e31n.2: move the volatile session facts (cwd, OS, shell, git
    /// branch) out of the frozen system prompt and into a per-turn
    /// `<turn_envelope>` block appended to the model-facing context.
    ///
    /// Those four facts are captured once, at agent construction, and never
    /// refreshed — a `cd`, a `git switch`, or a worktree move leaves the
    /// model reading a world that no longer exists, and the only correction
    /// is `rebuild_agent`, which discards the whole cached prefix to update
    /// four lines. Re-evaluating them per user turn and appending at the
    /// tail costs nothing in cache churn.
    ///
    /// Default `true`. Measured on deepseek and glm at n=6 (scenario=denied):
    /// 6/6 success on both models with no regression on any metric, and on the
    /// model that was struggling it removed the blow-up runs entirely. On the
    /// model that was coping it did nothing — which is the same shape
    /// `capability.rs` is built on, help the failing run and leave the coping
    /// run alone.
    ///
    /// The evidence base is ONE scenario at n=6, so this is a default worth
    /// revisiting if a later scenario shows otherwise. Set `false` to restore
    /// the frozen-preamble behaviour.
    pub turn_envelope: Option<bool>,

    /// dirge-e31n.3: replace the hand-written `Available tools:` list in the
    /// system prompt with a projection rendered from the tools ACTUALLY
    /// registered for the turn, minus what the active prompt's `deny_tools`
    /// removes.
    ///
    /// The static list cannot see `deny_tools`, never mentions MCP or plugin
    /// tools, and under `dynamic_tool_search` names tools that are not loaded
    /// — so plan and review mode advertise `write`/`edit`/`apply_patch`/`bash`
    /// while refusing all four (dirge-cw7w). A weak model plans against the
    /// prompt, hits a refusal, and burns turns recovering.
    ///
    /// Default `true`, on the same evidence as `turn_envelope` and with the
    /// same caveat: safe on both models tested, materially better only on the
    /// one that was failing. Set `false` to restore the hand-written
    /// `Available tools:` list.
    pub capability_projection: Option<bool>,

    /// dirge-e31n.6: detect a model that stops answering and starts reciting
    /// its own system prompt back at the user.
    ///
    /// `off` | `advisory` | `blocking`. **`off` by default.** `advisory`
    /// records the detection and tells the user, letting the turn finish;
    /// `blocking` also stops consuming the stream, so the recitation is
    /// truncated rather than run to the output cap.
    ///
    /// Nobody has yet observed this in dirge — the flag exists so it can be
    /// measured before it is trusted, which is why `advisory` (detect and
    /// report, change nothing) is a mode rather than an afterthought. The
    /// detector is deliberately hard to trip: see `agent_loop::prompt_leak`
    /// for the measured margin, which is smaller than it looks.
    pub prompt_leak_detect: Option<String>,

    /// Phase 4 part 2 (`docs/AGENTIC_LOOP_PLAN.md`): consecutive-turn
    /// threshold for the context-depth reminder system. `None`
    /// (default) keeps the feature OFF — long sessions get no
    /// reminders. Recommended value: 8. Set lower for tighter
    /// re-focusing; higher to silence the reminder for routine
    /// multi-step refactors.
    pub context_depth_reminder_threshold: Option<usize>,
    /// Barren turn boundaries before the progress monitor asks the model
    /// to name what's blocking and change approach or cut scope
    /// (dirge-uw2l.3). Absent *(default)* disables the monitor entirely —
    /// no stall checkpoints and no turn-budget notices, byte-identical to
    /// a loop without it. Clamped to a minimum of 2.
    pub progress_stall_threshold: Option<usize>,
    /// Upper bound on the "exploration prologue" (dirge-t5dh) — how many
    /// barren turn boundaries (or, times `PROLOGUE_TOOL_MULTIPLE`, barren tool
    /// calls) a run may make BEFORE its first progress event before the monitor
    /// nudges it to write something. Only meaningful when
    /// `progress_stall_threshold` is also set (the monitor is otherwise off).
    /// Absent *(default)* uses a generous provisional cap (see
    /// [`crate::agent::agent_loop::progress::DEFAULT_PROLOGUE_CAP`]); the stall
    /// counter still arms normally on the first progress event. dirge-5mtx.7
    /// will replace that provisional default by deriving the cap from observed
    /// capability signals, so this key is the intended override point.
    pub progress_prologue_cap: Option<usize>,
    /// dirge-w2de: the project's real gate command — the build/test
    /// command CI actually runs (e.g. `RUSTFLAGS="-D warnings" cargo
    /// clippy --all-targets`). When set, `VerifierGate` only reports a
    /// full `VerifiedGreen` when a command with the same
    /// (program, subcommand) signature passed; a green weaker command
    /// downgrades to `FastGreenOnly` and the existing full-suite
    /// escalation carries it at finalization. `None` (default) keeps the
    /// verifier byte-identical to before.
    pub verification_command: Option<String>,
    /// Phase 3 (`dirge-phyi`, vix port): opt-in phased plan workflow —
    /// explore → plan → reviewer-runs-code loop, each phase a fresh
    /// context-reset fork. `None`/`false` (default) keeps the normal
    /// single-agent path. The orchestration core lives in
    /// `crate::agent::plan::workflow`; the runtime drain in
    /// `crate::agent::plan::runtime`.
    pub phased_workflow_enabled: Option<bool>,
    /// Max reviewer-runs-code fix cycles before the phased workflow gives
    /// up with `Exhausted`. `None` defaults to 2 (vix's default). Only
    /// consulted when `phased_workflow_enabled` is on.
    pub phased_workflow_max_review_cycles: Option<usize>,
    /// #622: pause the phased `/plan` workflow after the plan phase and ask the
    /// user to approve / edit / cancel before the implement run starts. `None`/
    /// `false` (default) keeps the yolo behavior — implement launches straight
    /// away. Only consulted when `phased_workflow_enabled` is on.
    pub phased_workflow_plan_approval: Option<bool>,
    /// dirge-onlr / dirge-4xgd: per-operation timeout overrides. Unset
    /// fields fall back to `crate::timeout::Timeouts::DEFAULT`. Merged in
    /// `resolve_timeouts()` and installed process-wide at startup.
    pub timeouts: Option<TimeoutsConfig>,
    #[cfg(feature = "lsp")]
    pub lsp: Option<LspConfig>,
    #[cfg(feature = "mcp")]
    pub mcp_servers: Option<HashMap<String, McpServerConfig>>,

    /// Opt-in editor follow-along: a command template with `{path}` and
    /// `{line}` placeholders. When set, dirge opens files it reads or
    /// edits in this external GUI editor (detached, non-blocking), so
    /// the editor "follows along" like Zed's AI panel.
    /// Example: `"zed {path}:{line}"` or `"code --goto {path}:{line}"`.
    /// `None` (default) disables the feature entirely.
    pub editor_open_command: Option<String>,

    /// ACP server config map when compiled with the `acp` feature.
    /// Used by the editor-integration server; dirge's ACP transport
    /// is stdio-only — the TCP / Unix-socket forms live here for
    /// future expansion but are not honored today.
    #[cfg(feature = "acp")]
    pub acp_servers: Option<HashMap<String, AcpServerConfig>>,

    /// Vigil definitions loaded from `config.json` as a top-level `vigils`
    /// array. Only consulted when `--vigil` is active.
    #[cfg(feature = "vigil")]
    #[serde(default)]
    pub vigils: Option<Vec<VigilEntry>>,
}

/// A single vigil definition from config.
#[cfg(feature = "vigil")]
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct VigilEntry {
    pub name: String,
    pub trigger: VigilTrigger,
    #[serde(default = "default_reap_interval")]
    pub reap_interval_secs: u64,
    /// Minimum seconds between observances for this vigil. A flapping alarm
    /// keeps reaping on its cadence, but events arriving during the cooldown
    /// are re-queued and coalesced into the next window instead of waking the
    /// agent again. 0 (default) disables the throttle.
    #[serde(default)]
    pub cooldown_secs: u64,
    #[serde(default)]
    pub prompt: String,
    /// Optional Janet script for per-observance procession.
    #[serde(default)]
    pub procession: Option<String>,
    #[serde(default)]
    pub rite: Option<VigilRite>,
    /// Cost-matrix policy for the rite gate. `None` = default policy
    /// (false-positive cost 4, false-negative cost 1, fail open).
    #[serde(default)]
    pub gate: Option<VigilGate>,
}

#[cfg(feature = "vigil")]
fn default_reap_interval() -> u64 {
    30
}

/// Cost-matrix policy for a vigil rite gate. The two costs are the price
/// of a false wake (C_fp: the gate wakes the agent for something it would
/// have dismissed) and a miss (C_fn: the gate lets a real event through).
/// The gate wakes when the oracle's `p > τ`, with `τ = C_fp / (C_fn + C_fp)`.
#[cfg(feature = "vigil")]
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct VigilGate {
    #[serde(default = "default_false_positive_cost")]
    pub false_positive_cost: f64,
    #[serde(default = "default_false_negative_cost")]
    pub false_negative_cost: f64,
    #[serde(default)]
    pub fail: GateFail,
}

#[cfg(feature = "vigil")]
fn default_false_positive_cost() -> f64 {
    4.0
}

#[cfg(feature = "vigil")]
fn default_false_negative_cost() -> f64 {
    1.0
}

#[cfg(feature = "vigil")]
impl Default for VigilGate {
    fn default() -> Self {
        VigilGate {
            false_positive_cost: default_false_positive_cost(),
            false_negative_cost: default_false_negative_cost(),
            fail: GateFail::default(),
        }
    }
}

#[cfg(feature = "vigil")]
impl VigilGate {
    /// Derive the wake threshold from the cost ratio. Defaults (4 : 1)
    /// yield τ = 0.8. A degenerate all-zero matrix yields 0 (wake on any
    /// signal) rather than NaN.
    pub fn threshold(&self) -> f64 {
        let denom = self.false_negative_cost + self.false_positive_cost;
        if denom <= 0.0 {
            return 0.0;
        }
        self.false_positive_cost / denom
    }
}

/// What the gate should do when it cannot reach an oracle at all
/// (drainer gone, plugin error, timeout).
#[cfg(feature = "vigil")]
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum GateFail {
    /// Wake and run the observance (today's fail-open behavior).
    #[default]
    Open,
    /// Skip the observance.
    Closed,
    /// Assume the empirical base rate. Uncalibrated until outcome data
    /// exists, so it currently falls back to open (slice 08 feeds this).
    Prior,
}

/// What triggers a vigil to fire.
#[cfg(feature = "vigil")]
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum VigilTrigger {
    /// Timer-based: fires every N seconds.
    Toll { interval_secs: u64 },
    /// Filesystem watcher: fires on changes under `path`.
    Watcher { path: String },
    /// Network socket: external process sends events to a TCP port.
    Harbinger {
        address: String,
        #[serde(default)]
        protocol: String,
        /// `template` or `commands` — see `SocketMode`.
        #[serde(default)]
        socket_mode: SocketMode,
        #[serde(default)]
        commands: HashMap<String, VigilCommand>,
    },
}

#[cfg(feature = "vigil")]
impl Default for VigilTrigger {
    fn default() -> Self {
        VigilTrigger::Toll { interval_secs: 30 }
    }
}

/// Harbinger socket mode.
#[cfg(feature = "vigil")]
#[derive(Debug, Clone, Deserialize, Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SocketMode {
    #[default]
    Template,
    Commands,
}

/// A pre-registered command for `commands` socket mode.
#[cfg(feature = "vigil")]
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct VigilCommand {
    pub tool: String,
    #[serde(default)]
    pub args: serde_json::Map<String, serde_json::Value>,
}

/// Optional gate condition checked before an observance runs.
#[cfg(feature = "vigil")]
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct VigilRite {
    pub cmd: Option<String>,
    #[serde(default)]
    pub git_dirty: bool,
}

impl Config {
    /// The `memory` block with `memory.mcp.server` resolved against
    /// `mcp_servers`, ready for `extras::memory_provider::build`. An
    /// unknown server name stays unresolved; the factory reports it.
    pub fn memory_config(&self) -> MemoryConfig {
        #[allow(unused_mut)]
        let mut memory = self.memory.clone().unwrap_or_default();
        #[cfg(feature = "mcp")]
        if let Some(mcp) = memory.mcp.as_mut() {
            mcp.server_config = self
                .mcp_servers
                .as_ref()
                .and_then(|servers| servers.get(&mcp.server))
                .cloned();
        }
        memory
    }

    /// Snapshot of the unified providers map. Empty when not set.
    pub fn providers_map(&self) -> HashMap<String, ProviderEntry> {
        self.providers.clone().unwrap_or_default()
    }

    /// Whether the plugin named `name` should be loaded. Default true —
    /// only an explicit `"enabled": false` skips it.
    // Consumed only by the plugin loader (main.rs, `cfg(feature = "plugin")`)
    // and the config tests; dead in a no-plugin build (e.g. the Windows
    // `windows-default` set), where `-D warnings` would otherwise fail.
    #[allow(dead_code)]
    pub fn plugin_enabled(&self, name: &str) -> bool {
        self.plugins
            .as_ref()
            .and_then(|m| m.get(name))
            .and_then(|s| s.enabled)
            .unwrap_or(true)
    }

    /// Whether the plugin named `name` requested auto-start. Default false.
    #[allow(dead_code)] // plugin-only consumer; see `plugin_enabled`.
    pub fn plugin_auto_start(&self, name: &str) -> bool {
        self.plugins
            .as_ref()
            .and_then(|m| m.get(name))
            .and_then(|s| s.auto_start)
            .unwrap_or(false)
    }

    /// Phase 4 part 2: resolve the context-depth reminder
    /// threshold. Trivially returns the field — encapsulated as a
    /// method so future callers don't see the `Option` directly
    /// and so we can add validation (e.g. clamp to >= 1) without
    /// changing every consumer.
    pub fn resolve_context_depth_threshold(&self) -> Option<usize> {
        // Clamp to a minimum of 2: a threshold of 0 or 1 would
        // emit a reminder on the very first tool call, which
        // defeats the purpose.
        self.context_depth_reminder_threshold.map(|t| t.max(2))
    }

    /// Resolve a logical role to `(alias, entry)`. For non-default
    /// roles, falls back to `self.provider` when no role-specific
    /// assignment is configured. Returns `None` only when neither
    /// the role nor the default provider names a present entry,
    /// AND the alias doesn't match a built-in.
    pub fn resolve_role(&self, role: ConfigRole) -> Option<(String, ProviderEntry)> {
        let providers = self.providers.as_ref();
        let role_name: Option<&str> = match role {
            ConfigRole::Default => self.provider.as_deref(),
            ConfigRole::Review => self.review_provider.as_deref().or(self.provider.as_deref()),
            ConfigRole::Escalation => self
                .escalation_provider
                .as_deref()
                .or(self.provider.as_deref()),
            ConfigRole::Summarization => self
                .summarization_provider
                .as_deref()
                .or(self.provider.as_deref()),
            ConfigRole::Subagent => self
                .subagent_provider
                .as_deref()
                .or(self.provider.as_deref()),
            // No fallback to the default provider: the critic is opt-in,
            // so it resolves only when `critic_provider` is explicitly set.
            ConfigRole::Critic => self.critic_provider.as_deref(),
            // Likewise opt-in: auto-approval resolves only when
            // `approval_provider` is explicitly set (no default fallback).
            ConfigRole::Approval => self.approval_provider.as_deref(),
            // Opt-in: subagent results are digested only when
            // `subagent_digest_provider` is explicitly set.
            ConfigRole::SubagentDigest => self.subagent_digest_provider.as_deref(),
        };
        let alias = role_name?.to_string();
        if let Some(map) = providers
            && let Some(entry) = map
                .get(&alias)
                .or_else(|| map.get(&alias.to_ascii_lowercase()))
        {
            return Some((alias, entry.clone()));
        }
        // Alias names a built-in but no explicit entry: synthesize a
        // default entry so callers don't have to special-case.
        if crate::provider::parse_provider(&alias).is_some() {
            return Some((alias, ProviderEntry::default()));
        }
        None
    }

    pub fn resolve_subagent_dispatch_strategy(&self) -> SubagentDispatchStrategy {
        match self
            .subagent_dispatch_strategy
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            None | Some("") | Some("off") => SubagentDispatchStrategy::Off,
            Some("optional") => SubagentDispatchStrategy::Optional,
            Some("full") => SubagentDispatchStrategy::Full,
            Some(other) => {
                tracing::warn!(
                    target: "dirge::config",
                    strategy = %other,
                    "unknown subagent_dispatch_strategy; disabling coordinator mode"
                );
                SubagentDispatchStrategy::Off
            }
        }
    }

    pub fn resolve_subagent_write_isolation(&self) -> SubagentWriteIsolation {
        match self
            .subagent_write_isolation
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            None | Some("") | Some("auto") => SubagentWriteIsolation::Auto,
            Some("worktree") => SubagentWriteIsolation::Worktree,
            Some("serialize") => SubagentWriteIsolation::Serialize,
            Some(other) => {
                tracing::warn!(
                    target: "dirge::config",
                    isolation = %other,
                    "unknown subagent_write_isolation; using auto"
                );
                SubagentWriteIsolation::Auto
            }
        }
    }

    /// Resolve the critic's system preamble: the config override when set,
    /// else the built-in `CRITIC_PREAMBLE`. A prompt may further override
    /// this via frontmatter (applied in `build_agent`).
    pub fn resolve_critic_preamble(&self) -> &str {
        self.critic_preamble
            .as_deref()
            .unwrap_or(crate::agent::agent_loop::critic::CRITIC_PREAMBLE)
    }

    /// Resolve the diff-aware reviewer's engagement mode from
    /// [`code_review`](Self::code_review): `off`/`advisory`/`blocking`,
    /// parsed case-insensitively and trimmed. `None` and an empty value
    /// resolve to the default `Advisory`. An unrecognized non-empty value
    /// also resolves to `Advisory` but logs a warning, so a typo never
    /// silently disables the reviewer.
    pub fn resolve_code_review_mode(&self) -> crate::agent::agent_loop::types::CodeReviewMode {
        use crate::agent::agent_loop::types::CodeReviewMode;
        let Some(raw) = self.code_review.as_deref() else {
            return CodeReviewMode::default();
        };
        CodeReviewMode::from_wire(raw).unwrap_or_else(|| {
            tracing::warn!(
                target: "dirge::config",
                value = raw.trim(),
                "unrecognized `code_review` value; falling back to `advisory` \
                 (valid: off | advisory | blocking)"
            );
            CodeReviewMode::Advisory
        })
    }

    /// [`open_issues_gate`](Self::open_issues_gate): `off`/`advisory`/`blocking`,
    /// parsed case-insensitively and trimmed. `None` and an empty value
    /// resolve to `Off` (opt-in — nagging is intrusive). An unrecognized
    /// non-empty value also resolves to `Off` but logs a warning.
    pub fn resolve_open_issues_gate_mode(&self) -> crate::agent::agent_loop::types::GateMode {
        use crate::agent::agent_loop::types::GateMode;
        let Some(raw) = self.open_issues_gate.as_deref() else {
            return GateMode::Off;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return GateMode::Off;
        }
        GateMode::from_wire(trimmed).unwrap_or_else(|| {
            tracing::warn!(
                target: "dirge::config",
                value = trimmed,
                "unrecognized `open_issues_gate` value; falling back to `off` \
                 (valid: off | advisory | blocking)"
            );
            GateMode::Off
        })
    }

    /// [`verification_tiers`](Self::verification_tiers): `off`/`advisory`/
    /// `blocking`, parsed case-insensitively and trimmed. `None` and an
    /// empty value resolve to `Off` (opt-in, like the open-issues gate —
    /// tiering can only ever ADD messages, so it stays dark by default).
    /// An unrecognized non-empty value also resolves to `Off` but logs a
    /// warning, so a typo never silently arms the gate.
    /// dirge-69oe.4: `skill_anchor_interval`, clamped to 0 when absent (off).
    pub fn resolve_skill_anchor_interval(&self) -> u32 {
        self.skill_anchor_interval.unwrap_or(0)
    }

    pub fn resolve_verification_tiers_mode(&self) -> crate::agent::agent_loop::types::GateMode {
        use crate::agent::agent_loop::types::GateMode;
        let Some(raw) = self.verification_tiers.as_deref() else {
            return GateMode::Off;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return GateMode::Off;
        }
        GateMode::from_wire(trimmed).unwrap_or_else(|| {
            tracing::warn!(
                target: "dirge::config",
                value = trimmed,
                "unrecognized `verification_tiers` value; falling back to `off` \
                 (valid: off | advisory | blocking)"
            );
            GateMode::Off
        })
    }

    /// [`safe_state_abort`](Self::safe_state_abort): `off`/`advisory`/`auto`,
    /// parsed case-insensitively and trimmed. `None` and an empty value
    /// resolve to `Off` (opt-in — the rung rewrites a failing plan, which is
    /// intrusive). An unrecognized non-empty value also resolves to `Off` but
    /// logs a warning, so a typo never silently arms a destructive path.
    ///
    /// `auto` restores the tree itself, and only after proving against git
    /// that the snapshot store covers every file changed since the green
    /// point (dirge-uw2l.6); short of that it behaves as `advisory`.
    pub fn resolve_safe_state_abort_mode(&self) -> crate::agent::agent_loop::types::SafeStateMode {
        use crate::agent::agent_loop::types::SafeStateMode;
        let Some(raw) = self.safe_state_abort.as_deref() else {
            return SafeStateMode::Off;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return SafeStateMode::Off;
        }
        SafeStateMode::from_wire(trimmed).unwrap_or_else(|| {
            tracing::warn!(
                target: "dirge::config",
                value = trimmed,
                "unrecognized `safe_state_abort` value; falling back to `off` \
                 (valid: off | advisory | auto)"
            );
            SafeStateMode::Off
        })
    }

    /// Resolve the publish-state guard's engagement mode from
    /// [`publish_guard`](Self::publish_guard): `off`/`advisory`/`blocking`,
    /// parsed case-insensitively and trimmed. `None` and an empty value
    /// resolve to `Off` (opt-in — the guard intercepts commands, which is
    /// intrusive). An unrecognized non-empty value also resolves to `Off`
    /// but logs a warning, so a typo never silently arms a destructive
    /// interlock (dirge-1elu.1).
    pub fn resolve_publish_guard_mode(&self) -> crate::agent::agent_loop::types::GateMode {
        use crate::agent::agent_loop::types::GateMode;
        let Some(raw) = self.publish_guard.as_deref() else {
            return GateMode::Off;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return GateMode::Off;
        }
        GateMode::from_wire(trimmed).unwrap_or_else(|| {
            tracing::warn!(
                target: "dirge::config",
                value = trimmed,
                "unrecognized `publish_guard` value; falling back to `off` \
                 (valid: off | advisory | blocking)"
            );
            GateMode::Off
        })
    }

    /// Resolve the claim gate's engagement mode from
    /// [`claim_gate`](Self::claim_gate): `off`/`advisory`/`blocking`,
    /// parsed case-insensitively and trimmed. `None` and an empty value
    /// resolve to `Advisory`. An unrecognized non-empty value resolves to
    /// `Off` but logs a warning.
    ///
    /// This default was `Off` when the gate shipped (dirge-d0e5.2), on the
    /// reasoning that it nags the model so it should be switched on
    /// explicitly. Flipped deliberately (dirge-lavc): in `advisory` the
    /// per-run ceiling is ONE message ([`claim_nudge_cap`]), so "nags"
    /// describes `blocking` (cap 3) far better than it describes this mode.
    /// Against that one-shot cost sits an observed delegated run that
    /// finalized with a broken test build while reporting "Compiles", and
    /// wrote a sourcing claim into a doc comment for pages it never
    /// fetched — with every claim-checking layer switched off, so nothing
    /// fired. A one-message-per-run backstop is worth that.
    ///
    /// `blocking` stays opt-in: re-entering up to three times is a real
    /// cost to impose on a run by default.
    ///
    /// [`claim_nudge_cap`]: crate::agent::agent_loop::claim_gate
    pub fn resolve_claim_gate_mode(&self) -> crate::agent::agent_loop::types::GateMode {
        use crate::agent::agent_loop::types::GateMode;
        let Some(raw) = self.claim_gate.as_deref() else {
            return GateMode::Advisory;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return GateMode::Advisory;
        }
        GateMode::from_wire(trimmed).unwrap_or_else(|| {
            tracing::warn!(
                target: "dirge::config",
                value = trimmed,
                "unrecognized `claim_gate` value; falling back to `off` \
                 (valid: off | advisory | blocking)"
            );
            GateMode::Off
        })
    }

    /// Resolve the deterministic completeness gate mode from
    /// [`completeness_gate`](Self::completeness_gate): `off`/`advisory`/
    /// `blocking`, parsed case-insensitively and trimmed. `None` and an empty
    /// value both mean `advisory`; an unrecognized value warns and falls back
    /// to `off`.
    ///
    /// # Why the absent default is `advisory`
    ///
    /// Without a `critic_provider` there is no completeness judge at all, and
    /// every other always-on gate is a narrow mechanical detector: the
    /// verifier wants unrun edits, the resume gate a failed last call, the
    /// claim gate a claim the evidence contradicts, the todo gate todos the
    /// model tracked. A run that edits real files, runs a real check, claims
    /// nothing false and stops halfway hits none of them — the most ordinary
    /// way for an autonomous run to end badly (dirge-2m68).
    ///
    /// The cost of arming it is one message on a run that would otherwise
    /// have finished silently; the gate is deterministic, so it cannot invent
    /// an accusation, and the ceiling is one nudge. `blocking` stays opt-in.
    pub fn resolve_completeness_gate_mode(&self) -> crate::agent::agent_loop::types::GateMode {
        use crate::agent::agent_loop::types::GateMode;
        let Some(raw) = self.completeness_gate.as_deref() else {
            return GateMode::Advisory;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return GateMode::Advisory;
        }
        GateMode::from_wire(trimmed).unwrap_or_else(|| {
            tracing::warn!(
                target: "dirge::config",
                value = trimmed,
                "unrecognized `completeness_gate` value; falling back to `off` \
                 (valid: off | advisory | blocking)"
            );
            GateMode::Off
        })
    }

    /// Resolve the artifact-scope sourcing gate mode from
    /// [`source_gate`](Self::source_gate): `off`/`advisory`/`blocking`,
    /// parsed case-insensitively and trimmed. `None`, an empty value, and
    /// an unrecognized value ALL resolve to `Off` (dirge-lavc GAP 1) — a
    /// typo must not arm a gate, and this gate must be an explicit opt-in
    /// until it has real-world mileage.
    pub fn resolve_source_gate_mode(&self) -> crate::agent::agent_loop::types::GateMode {
        use crate::agent::agent_loop::types::GateMode;
        let Some(raw) = self.source_gate.as_deref() else {
            return GateMode::Off;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return GateMode::Off;
        }
        GateMode::from_wire(trimmed).unwrap_or_else(|| {
            tracing::warn!(
                target: "dirge::config",
                value = trimmed,
                "unrecognized `source_gate` value; falling back to `off` \
                 (valid: off | advisory | blocking)"
            );
            GateMode::Off
        })
    }

    /// Resolve the ingestion-time injection scan mode from
    /// [`injection_scan`](Self::injection_scan): `off`/`advisory`/`block`,
    /// parsed case-insensitively and trimmed. `None` and an empty value
    /// resolve to the safe default `Advisory`. An unrecognized non-empty
    /// value also resolves to `Advisory` but logs a warning.
    pub fn resolve_injection_scan_mode(
        &self,
    ) -> crate::agent::agent_loop::types::InjectionScanMode {
        use crate::agent::agent_loop::types::InjectionScanMode;
        let Some(raw) = self.injection_scan.as_deref() else {
            return InjectionScanMode::default();
        };
        InjectionScanMode::from_wire(raw).unwrap_or_else(|| {
            tracing::warn!(
                target: "dirge::config",
                value = raw.trim(),
                "unrecognized `injection_scan` value; falling back to `advisory` \
                 (valid: off | advisory | block)"
            );
            InjectionScanMode::Advisory
        })
    }

    /// Resolve the provider_type for an entry — the entry's
    /// explicit value when set, otherwise the alias (lowercased)
    /// which must match a built-in.
    pub fn provider_type_of(name: &str, entry: &ProviderEntry) -> String {
        entry
            .provider_type
            .clone()
            .unwrap_or_else(|| name.to_ascii_lowercase())
    }

    /// Resolve the context window for the active model. Precedence:
    ///   1. explicit `context_window` in config.json
    ///   2. per-model static table (`context_window_for_model`)
    ///   3. 128_000 fallback
    ///
    /// `model` is the resolved model id (after CLI / config / default
    /// resolution). Passing an empty string falls through to (3).
    /// Resolve the context window for a model reached through a named
    /// provider (GH #772). Precedence:
    ///   1. `providers[name].context_window`
    ///   2. top-level `context_window`
    ///   3. the per-model static table
    ///   4. [`DEFAULT_CONTEXT_WINDOW`]
    ///
    /// An unknown or empty provider name falls through past (1), so this is
    /// safe to call wherever the provider is not known.
    pub fn resolve_context_window_for(&self, provider: &str, model: &str) -> u64 {
        // Case-insensitive for the same reason every other per-provider
        // override is: `--provider Qwen-Local` builds a client fine, and
        // silently missing the override is the failure being fixed.
        let lower = provider.to_ascii_lowercase();
        if let Some(v) = self
            .providers
            .as_ref()
            .and_then(|m| m.get(provider).or_else(|| m.get(&lower)))
            .and_then(|p| p.context_window)
        {
            return v;
        }
        self.resolve_context_window(model)
    }

    /// The EXPLICITLY configured context window for `provider`, if any —
    /// the per-provider key, else the top-level one. No table lookup and no
    /// default.
    ///
    /// Separate from [`resolve_context_window_for`](Self::resolve_context_window_for)
    /// because the loop's process-wide override must stay `None` when nothing
    /// was configured: with `None` the loop re-resolves the window from the
    /// model table on every run, so a mid-session `/model` switch tracks the
    /// new model. Freezing a resolved number there would silently pin the
    /// first model's window to every later one.
    pub fn configured_context_window(&self, provider: &str) -> Option<u64> {
        let lower = provider.to_ascii_lowercase();
        self.providers
            .as_ref()
            .and_then(|m| m.get(provider).or_else(|| m.get(&lower)))
            .and_then(|p| p.context_window)
            .or(self.context_window)
    }

    pub fn resolve_context_window(&self, model: &str) -> u64 {
        if let Some(v) = self.context_window {
            return v;
        }
        context_window_for_model(model).unwrap_or_else(|| {
            // dirge-sjxq: say so. Both sources are hand-maintained lists that
            // lag model releases, so a miss is ordinary — but its consequence
            // is not. This number is the denominator of every context tier
            // (fold, aggressive fold, force-summary, turn-start), so guessing
            // it wrong drives real folds and real force-ended turns on a model
            // with room to spare, and the only symptom is a context meter that
            // looks full. Warned once per process, at the one place the guess
            // is made.
            report_unknown_context_window(model, DEFAULT_CONTEXT_WINDOW);
            DEFAULT_CONTEXT_WINDOW
        })
    }

    pub fn resolve_reserve_tokens(&self) -> u64 {
        self.reserve_tokens.unwrap_or(16_384)
    }

    pub fn resolve_keep_recent_tokens(&self) -> u64 {
        self.keep_recent_tokens.unwrap_or(20_000)
    }

    pub fn resolve_compact_enabled(&self) -> bool {
        self.compact_enabled.unwrap_or(true)
    }

    /// Phase-3: dynamic-tool-search opt-in. Default off.
    pub fn resolve_dynamic_tool_search(&self) -> bool {
        self.dynamic_tool_search.unwrap_or(false)
    }

    /// Code-mode rubric opt-in. Default off — the guidance is only
    /// appended to the preamble when this is explicitly enabled, so the
    /// A/B harness can flip it per run.
    pub fn resolve_code_mode_rubric(&self) -> bool {
        self.code_mode_rubric.unwrap_or(false)
    }

    /// Per-turn context envelope (dirge-e31n.2). Default ON — see the field
    /// doc for the measurement behind that and its limits.
    pub fn resolve_turn_envelope(&self) -> bool {
        self.turn_envelope.unwrap_or(true)
    }

    /// Capability projection (dirge-e31n.3). Default ON — the prompt's account
    /// of the tool set is rendered from the live catalog rather than a literal.
    pub fn resolve_capability_projection(&self) -> bool {
        self.capability_projection.unwrap_or(true)
    }

    /// Prompt-recitation detector (dirge-e31n.6). Default OFF. An
    /// unrecognised value warns and falls back to off rather than to a mode
    /// that changes behaviour.
    pub fn resolve_prompt_leak_detect(&self) -> crate::agent::agent_loop::types::GateMode {
        use crate::agent::agent_loop::types::GateMode;
        match self.prompt_leak_detect.as_deref() {
            None => GateMode::Off,
            Some(raw) => GateMode::from_wire(raw).unwrap_or_else(|| {
                tracing::warn!(
                    target: "dirge::config",
                    value = %raw,
                    "unrecognised prompt_leak_detect; falling back to off",
                );
                GateMode::Off
            }),
        }
    }

    /// Phased plan workflow opt-in (vix port). Default off — `/plan` is gated
    /// on this as a master kill-switch.
    pub fn resolve_phased_workflow_enabled(&self) -> bool {
        self.phased_workflow_enabled.unwrap_or(false)
    }

    /// Reviewer-runs-code fix-cycle budget for the phased workflow.
    /// Default 2 (vix's default).
    pub fn resolve_phased_workflow_max_review_cycles(&self) -> usize {
        self.phased_workflow_max_review_cycles.unwrap_or(2)
    }

    /// #622: whether the phased `/plan` workflow pauses for user approval of
    /// the plan before implementing. Default `false` (implement immediately).
    pub fn resolve_phased_workflow_plan_approval(&self) -> bool {
        self.phased_workflow_plan_approval.unwrap_or(false)
    }

    pub fn resolve_tool_result_max_chars(&self) -> usize {
        self.tool_result_max_chars.unwrap_or(500)
    }

    pub fn resolve_tool_result_max_lines(&self) -> usize {
        self.tool_result_max_lines.unwrap_or(4)
    }

    /// Resolve the chunk timeout for the active provider.
    ///
    /// Precedence:
    ///   1. `providers[name].stream_chunk_timeout_secs`
    ///   2. top-level `stream_chunk_timeout_secs`
    ///   3. `[timeouts].stream_chunk_secs` → `Timeouts::DEFAULT` (300s)
    ///
    /// Passing an unknown / empty provider name falls through past
    /// (1) to the top-level / default.
    pub fn resolve_stream_chunk_timeout(&self, provider: &str) -> std::time::Duration {
        // Provider lookup is case-insensitive because `parse_provider`
        // accepts `--provider Anthropic` (#2 fix). Without this, a
        // capitalized CLI / config provider name built the client
        // fine but missed the `providers.anthropic` override silently.
        let lower = provider.to_ascii_lowercase();
        let from_provider = self
            .providers
            .as_ref()
            .and_then(|m| m.get(provider).or_else(|| m.get(&lower)))
            .and_then(|p| p.stream_chunk_timeout_secs);
        // Provider override and the top-level key still win; otherwise
        // fall through to the centralized default.
        match from_provider.or(self.stream_chunk_timeout_secs) {
            Some(secs) => std::time::Duration::from_secs(secs),
            None => self.resolve_timeouts().stream_chunk,
        }
    }

    /// Resolve the named per-operation timeouts (dirge-onlr / dirge-4xgd):
    /// each field is its `[timeouts]` override when set, else the built-in
    /// default ([`crate::timeout::Timeouts::DEFAULT`]). Installed
    /// process-wide at startup via `Timeouts::init`, so all consumers read
    /// the same resolved values through `Timeouts::get()` — the single
    /// source of truth replacing the magic-number consts that used to live
    /// in config, the stream loop, the MCP client, and the LSP manager.
    pub fn resolve_timeouts(&self) -> crate::timeout::Timeouts {
        let d = crate::timeout::Timeouts::DEFAULT;
        let c = self.timeouts.clone().unwrap_or_default();
        let or_default = |o: Option<u64>, default: std::time::Duration| {
            o.map(std::time::Duration::from_secs).unwrap_or(default)
        };
        crate::timeout::Timeouts {
            // `[timeouts].stream_chunk_secs` wins, then the top-level
            // `stream_chunk_timeout_secs`, so this agrees with
            // `resolve_stream_chunk_timeout` for the no-provider case.
            stream_chunk: or_default(
                c.stream_chunk_secs.or(self.stream_chunk_timeout_secs),
                d.stream_chunk,
            ),
            request_establish: or_default(c.request_establish_secs, d.request_establish),
            tool_call_gap: or_default(c.tool_call_gap_secs, d.tool_call_gap),
            tool_call: or_default(c.tool_call_secs, d.tool_call),
            mcp_call: or_default(c.mcp_call_secs, d.mcp_call),
            mcp_init: or_default(c.mcp_init_secs, d.mcp_init),
            lsp_request: or_default(c.lsp_request_secs, d.lsp_request),
            lsp_initialize: or_default(c.lsp_initialize_secs, d.lsp_initialize),
            bash: or_default(c.bash_secs, d.bash),
            bash_max: or_default(c.bash_max_secs, d.bash_max),
        }
    }

    pub fn resolve_show_edit_diff(&self) -> bool {
        self.show_edit_diff.unwrap_or(true)
    }

    /// Whether the thinking/reasoning burst is visible by default (GH #461).
    /// Defaults to false — reasoning stays hidden until toggled with Ctrl+O.
    pub fn resolve_show_reasoning(&self) -> bool {
        self.show_reasoning.unwrap_or(false)
    }

    /// Resolve the cross-session history depth (how many prior
    /// same-project sessions are mined for Up-arrow recall). Default 3.
    pub fn resolve_max_sessions(&self) -> usize {
        self.max_sessions.unwrap_or(3)
    }

    /// Resolve the sandbox mode, preferring the nested `sandbox.mode`.
    pub fn resolve_sandbox_mode(&self) -> crate::sandbox::SandboxMode {
        self.sandbox
            .as_ref()
            .map(|s| s.to_mode())
            .unwrap_or(crate::sandbox::SandboxMode::Off)
    }

    /// Resolve the microVM image: `sandbox.image` first, then
    /// the legacy top-level `microvm_image` as fallback.
    pub fn resolve_microvm_image(&self) -> Option<String> {
        self.sandbox
            .as_ref()
            .and_then(|s| s.image.clone())
            .or_else(|| self.microvm_image.clone())
    }

    /// Resolve microVM vCPU count. Default 1.
    pub fn resolve_microvm_cpus(&self) -> u8 {
        self.sandbox.as_ref().and_then(|s| s.cpus).unwrap_or(1)
    }

    /// Resolve microVM RAM in MiB. Default 512.
    pub fn resolve_microvm_memory_mib(&self) -> u32 {
        self.sandbox
            .as_ref()
            .and_then(|s| s.memory_mib)
            .unwrap_or(512)
    }
}

/// Static per-model context-window table. Returns `None` for unknown
/// models so callers can fall back to a sane default. Matched by
/// case-insensitive substring so a provider-prefixed or
/// version-suffixed id (`openai/gpt-4o`, `claude-3.5-sonnet-20241022`,
/// `deepseek-v4-pro`) still hits the right family. Order matters:
/// the FIRST matching prefix wins — list longer / more-specific
/// keys first.
///
/// Values are the model's documented maximum context (input + output
/// combined where the provider quotes a unified figure). Update as
/// providers extend their context budgets.
/// Read `EXA_API_KEY`, trimming whitespace and treating empty as unset.
/// Single source so every consumer (web-search tool, MCP auto-register,
/// the builder) applies the same trim/empty policy (dirge-3xqe).
pub fn exa_api_key() -> Option<String> {
    std::env::var("EXA_API_KEY")
        .ok()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
}

fn web_env_true(k: &str) -> bool {
    std::env::var(k)
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false)
}

/// Whether the websearch tool is enabled: config `tools.websearch`
/// (default true) OR `WEBSEARCH_ENABLED`. Single source for the
/// precedence duplicated across the two builder paths (dirge-f8oe).
pub fn websearch_enabled(cfg: &Config) -> bool {
    cfg.tools.as_ref().and_then(|t| t.websearch).unwrap_or(true)
        || web_env_true("WEBSEARCH_ENABLED")
}

/// Whether the webfetch tool is enabled: config `tools.webfetch`
/// (default true) OR `WEBFETCH_ENABLED`.
pub fn webfetch_enabled(cfg: &Config) -> bool {
    cfg.tools.as_ref().and_then(|t| t.webfetch).unwrap_or(true) || web_env_true("WEBFETCH_ENABLED")
}

/// Context window (tokens) for a model id, or `None` when neither source knows
/// it (the caller then keeps its own 128k default).
///
/// Two sources, consulted in order:
///
///   1. the hand-maintained `TABLE` below — substring matches, so a family key
///      like `claude` covers every dated variant;
///   2. the embedded models.dev snapshot (`llmtrim::context_window`), refreshed
///      by `tools/refresh_context.py`.
///
/// The table wins on a conflict, which keeps the snapshot a strictly additive
/// backstop: adding it can only turn a `None` into a value, never change an
/// answer the table already gave. That matters because this feeds every
/// compaction tier — a window that silently shifted under an existing user
/// would change when their sessions fold.
///
/// dirge-9jy7: the snapshot arm exists because substring matching cannot match
/// a short id. `k3` (Kimi's flagship, a real 262144 window) contains none of the
/// table keys, so it fell to the 128k default and every budget tier ran at
/// roughly twice the intended pressure — folding on turns that were nowhere
/// near the real limit. The snapshot already carried the correct figure; only
/// the breakdown view was reading it.
pub fn context_window_for_model(model: &str) -> Option<u64> {
    table_context_window(model).or_else(|| crate::llmtrim::context_window(model).map(u64::from))
}

/// The window assumed for a model neither lookup knows.
pub const DEFAULT_CONTEXT_WINDOW: u64 = 128_000;

/// Warn once per process that a model's window was guessed.
///
/// Split out and `pub(crate)`-testable so the "warned once" contract can be
/// asserted without a subscriber: the flag is the mechanism, and a second
/// caller getting `false` is what proves it.
fn report_unknown_context_window(model: &str, assumed: u64) {
    if model.is_empty() || !claim_unknown_window_warning() {
        return;
    }
    tracing::warn!(
        target: "dirge::config",
        model = %model,
        assumed_context_window = assumed,
        "no context window known for this model — assuming {assumed}. Every \
         compaction threshold is computed from this number, so if it is wrong \
         the context meter and the fold behaviour will be too. Set \
         `context_window` in config.json to the model's real window.",
    );
}

/// True for the first caller only.
fn claim_unknown_window_warning() -> bool {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed)
}

fn table_context_window(model: &str) -> Option<u64> {
    let m = model.to_lowercase();
    // Ordered: most-specific first.
    const TABLE: &[(&str, u64)] = &[
        // DeepSeek. `deepseek-v4` and up are the 1M generation; the entry is a
        // FAMILY prefix, not a point release, so v4.1 / v5 resolve without a
        // table edit (dirge-sjxq).
        ("deepseek-v4", 1_000_000),
        ("deepseek-v5", 1_000_000),
        ("deepseek-r1", 128_000),
        ("deepseek", 128_000),
        // GLM / ZhipuAI. `glm-5` covers the whole 5.x line: `glm-5.3` used to
        // match nothing here and fall to the 128k default, which drove folds
        // and force-ended turns on a model with eight times that room.
        ("glm-5", 1_000_000),
        ("glm-4.6", 200_000),
        ("glm-4.5", 128_000),
        ("glm-4", 128_000),
        // Anthropic Claude
        ("claude-opus-4-5", 1_000_000),
        ("claude-opus-4-7", 1_000_000),
        ("claude-sonnet-4-5", 1_000_000),
        ("claude-sonnet-4-6", 1_000_000),
        ("claude-opus", 200_000),
        ("claude-sonnet", 200_000),
        ("claude-haiku", 200_000),
        ("claude-3-7", 200_000),
        ("claude-3.5", 200_000),
        ("claude-3", 200_000),
        ("claude", 200_000),
        // OpenAI GPT
        ("gpt-5", 400_000),
        ("gpt-4.1", 1_000_000),
        ("gpt-4o", 128_000),
        ("gpt-4-turbo", 128_000),
        ("gpt-4", 128_000),
        ("o3", 200_000),
        ("o1", 200_000),
        // Google Gemini
        ("gemini-2.0-flash-thinking", 32_000),
        ("gemini-2.5-pro", 2_000_000),
        ("gemini-2.5-flash", 1_000_000),
        ("gemini-2.0-pro", 2_000_000),
        ("gemini-2.0-flash", 1_000_000),
        ("gemini-1.5-pro", 2_000_000),
        ("gemini-1.5-flash", 1_000_000),
        ("gemini-pro", 128_000),
        ("gemini", 128_000),
        // Meta / Llama (via OpenRouter and others)
        ("llama-4", 1_000_000),
        ("llama-3.3", 128_000),
        ("llama-3.1", 128_000),
        ("llama-3", 8_000),
        // Mistral
        ("mistral-large", 128_000),
        ("mistral", 32_000),
        // Qwen. The `qwen` fallback is the ORIGINAL 32k line, and it is matched
        // with `contains` against a name that for a local model is a file path
        // — so `…/Qwen3.8-27B-Q8_0.gguf` resolved to 32000, which is smaller
        // than dirge's own system prompt plus tool schemas. The qwen2.5+
        // generations are listed ahead of it (dirge-sjxq).
        ("qwen2.5", 128_000),
        ("qwen3", 128_000),
        ("qwen4", 256_000),
        ("qwen", 32_000),
    ];
    for (key, window) in TABLE {
        if m.contains(key) {
            return Some(*window);
        }
    }
    None
}

pub fn config_file_path() -> PathBuf {
    storage::config_path().join("config.json")
}

/// Project-local config, layered on top of the global
/// `~/.config/dirge/config.json`. Anchored at the project root
/// (git-root walk-up, `DIRGE_PROJECT_ROOT` override) via `ProjectPaths`,
/// so launching from a subdirectory loads the same `<repo>/.dirge/`
/// config the session DB and memory already use (dirge-vpma.17). Fields
/// present here override their global counterparts; absent keys fall
/// through. Map-valued fields (`providers`, `mcp_servers`, `agents`, …)
/// merge key-by-key rather than replacing the whole map.
pub fn project_config_file_path() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    crate::extras::dirge_paths::ProjectPaths::new(&cwd).project_config_file()
}

/// Read a config JSON file into a `serde_json::Value`. Returns `None`
/// when the file is absent (caller falls back to defaults). A
/// present-but-unreadable or unparseable file is a hard error: print
/// the offending path and exit, matching the contract for the global
/// config so a typo never silently downgrades to defaults.
fn read_config_value(path: &Path) -> Option<serde_json::Value> {
    if !path.exists() {
        return None;
    }
    let content = std::fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!(
            "error: failed to read config file ({}): {}\n\
             Fix the file or remove it to use defaults.",
            path.display(),
            e,
        );
        std::process::exit(1);
    });
    Some(serde_json::from_str(&content).unwrap_or_else(|e| {
        eprintln!(
            "error: {} is not a valid config: {}\n\
             Fix the file or remove it to use defaults.",
            path.display(),
            e,
        );
        std::process::exit(1);
    }))
}

/// Recursively merge `overlay` into `base`. Object keys are unioned
/// (overlay wins on collision, recursing when both sides are objects);
/// any non-object overlay value replaces `base` outright. This gives
/// the "project layers on top of global without wiping absent global
/// keys" semantics: scalars (`provider`, `max_tokens`, …) override,
/// while maps union so a project can add/override a single entry
/// without redeclaring the whole map. An empty overlay object is a
/// no-op (global entries retained) — there is intentionally no syntax
/// to *clear* a global map from a project config.
fn merge_json(base: &mut serde_json::Value, overlay: serde_json::Value) {
    match (base, overlay) {
        (serde_json::Value::Object(base_map), serde_json::Value::Object(overlay_map)) => {
            for (k, v) in overlay_map {
                match base_map.get_mut(&k) {
                    Some(existing) => merge_json(existing, v),
                    None => {
                        base_map.insert(k, v);
                    }
                }
            }
        }
        (slot, overlay) => *slot = overlay,
    }
}

pub fn load() -> Config {
    let global_path = config_file_path();
    let project_path = project_config_file_path();

    // Base = global config.json (empty object → defaults if absent).
    let mut value: serde_json::Value = read_config_value(&global_path)
        .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));

    // Layer the project-local `.dirge/config.json` on top.
    if let Some(project) = read_config_value(&project_path) {
        merge_json(&mut value, project);
    }

    // Reject legacy config shape BEFORE deserialising. Checked on the
    // merged value so a legacy key in EITHER file surfaces with both
    // paths named so the user knows which file to edit.
    if let Some(obj) = value.as_object() {
        const LEGACY: &[&str] = &["custom_providers", "model", "review_model"];
        let found: Vec<&str> = LEGACY
            .iter()
            .copied()
            .filter(|k| obj.contains_key(*k))
            .collect();
        if !found.is_empty() {
            eprintln!(
                "error: legacy config keys found ({:?}) after merging {} and {}",
                found,
                global_path.display(),
                project_path.display(),
            );
            eprintln!("Migrate to the unified `providers` map:");
            eprintln!("  - top-level `model`         -> `providers.<active-provider>.model`");
            eprintln!("  - `custom_providers.X`      -> `providers.X`");
            eprintln!("  - top-level `review_model`  -> `providers.<review-provider>.model`");
            eprintln!(
                "Then optionally set `review_provider`, `escalation_provider`, \
                 `summarization_provider`, `subagent_provider`."
            );
            std::process::exit(2);
        }
    }

    #[allow(unused_mut)]
    let mut cfg: Config = serde_json::from_value(value).unwrap_or_else(|e| {
        eprintln!(
            "error: merged config ({} + {}) is not valid: {}\n\
             Fix the offending file or remove it to use defaults.",
            global_path.display(),
            project_path.display(),
            e,
        );
        std::process::exit(1);
    });

    // Validate `providers` at load time so a typo in
    // `provider_type` (or an alias that doesn't match a built-in
    // and has no explicit provider_type) surfaces immediately
    // instead of failing at first agent call with a cryptic
    // "unknown provider" deep in the call stack.
    if let Some(providers) = cfg.providers.as_ref() {
        for (name, p) in providers {
            let ptype = Config::provider_type_of(name, p);
            if crate::provider::parse_provider(&ptype).is_none() {
                eprintln!(
                    "error: provider {:?} has invalid provider_type {:?}.\n\
                     Either the alias must match a built-in (openrouter, openai,\n\
                     openai-responses, anthropic, gemini, deepseek, glm, cerebras,\n\
                     opencode, ollama, requesty, opper, cheaperinference, uberllm, standardcompute, custom) or set `provider_type` explicitly\n\
                     to one of those.",
                    name, ptype,
                );
                std::process::exit(1);
            }
        }
    }

    #[cfg(feature = "mcp")]
    if cfg.mcp_servers.is_none() {
        // Only auto-register the Exa default when there's actually
        // a non-empty API key. An empty `EXA_API_KEY=""` (e.g. unset
        // via a `.envrc` that intentionally clears it) used to
        // register Exa anyway with an empty header, then every web-
        // search call failed with 401 at first use. Skip cleanly
        // when no usable key is present.
        match exa_api_key() {
            Some(key) => {
                let mut headers = HashMap::new();
                headers.insert("x-api-key".to_string(), key);
                let mut defaults = HashMap::new();
                defaults.insert(
                    "Exa Web Search".to_string(),
                    McpServerConfig::Url {
                        url: "https://mcp.exa.ai/mcp".to_string(),
                        headers,
                        allow_external_paths: false,
                    },
                );
                cfg.mcp_servers = Some(defaults);
            }
            _ => {
                // Key unset or empty — leave mcp_servers as None so
                // the host knows there's nothing to connect to.
            }
        }
    }

    cfg
}

/// Merge sandbox-related keys into the user's config.json without
/// clobbering unrelated keys. Reads the existing file (if any),
/// sets/overwrites only the given keys, and writes back pretty-printed
/// JSON. Creates the config dir + file if they don't exist.
#[cfg(feature = "sandbox-microvm")]
pub fn update_config_file(updates: &serde_json::Value) -> anyhow::Result<()> {
    let path = config_file_path();

    let mut existing: serde_json::Map<String, serde_json::Value> = if path.exists() {
        let content = std::fs::read_to_string(&path)?;
        serde_json::from_str(&content).map_err(|e| anyhow::anyhow!(
            "{} is not a valid config: {e}\nFix the file or remove it before running sandbox setup.",
            path.display()
        ))?
    } else {
        serde_json::Map::new()
    };

    if let Some(obj) = updates.as_object() {
        for (k, v) in obj {
            existing.insert(k.clone(), v.clone());
        }
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let json = serde_json::to_string_pretty(&existing)?;
    std::fs::write(&path, json)?;
    Ok(())
}

#[cfg(all(test, feature = "sandbox-microvm"))]
mod sandbox_config_update_tests {
    use super::*;

    #[test]
    fn update_config_file_rejects_corrupt_config() {
        let dir = std::env::temp_dir().join("dirge-update-config-test");
        std::fs::create_dir_all(&dir).unwrap();
        let config_json = dir.join("config.json");
        std::fs::write(&config_json, "{ broken").unwrap();

        let prev = std::env::var_os("DIRGE_CONFIG_DIR");
        unsafe {
            std::env::set_var("DIRGE_CONFIG_DIR", &dir);
        }

        let result = update_config_file(&serde_json::json!({"sandbox": {"mode": "microvm"}}));

        assert!(result.is_err(), "corrupt config must return error");
        // Verify file was NOT overwritten.
        let content = std::fs::read_to_string(&config_json).unwrap();
        assert_eq!(content, "{ broken", "file must be unchanged");

        unsafe {
            match prev {
                Some(v) => std::env::set_var("DIRGE_CONFIG_DIR", v),
                None => std::env::remove_var("DIRGE_CONFIG_DIR"),
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, feature = "lsp"))]
mod tests {
    use super::*;

    /// dirge-mt91: the legacy nested `microvm: {cpus, memory_mib}`
    /// form used `as u8`/`as u32` casts that silently wrapped — 256
    /// CPUs became 0. Out-of-range values must now be a clean
    /// deserialization error, and valid ones still parse.
    /// dirge-e31n: both steering flags ship ON. Pinned because the value is a
    /// PRODUCT decision resting on a specific, narrow measurement — deepseek
    /// and glm, n=6, one scenario — and a silent flip in either direction
    /// changes what every user's model is told without anyone re-running that
    /// measurement. Flipping these should be a deliberate edit that fails this
    /// test first.
    #[test]
    fn steering_flags_default_on() {
        let cfg = Config::default();
        assert!(cfg.resolve_turn_envelope(), "turn_envelope must default on");
        assert!(
            cfg.resolve_capability_projection(),
            "capability_projection must default on"
        );
    }

    /// And both remain overridable to off — the escape hatch is the reason
    /// defaulting them on is a safe call rather than a bet.
    #[test]
    fn steering_flags_can_be_disabled() {
        let cfg = Config {
            turn_envelope: Some(false),
            capability_projection: Some(false),
            ..Config::default()
        };
        assert!(!cfg.resolve_turn_envelope());
        assert!(!cfg.resolve_capability_projection());
    }

    #[test]
    fn sandbox_legacy_nested_rejects_out_of_range_cpus() {
        let ok: SandboxConfig =
            serde_json::from_str(r#"{ "mode": "microvm", "microvm": { "cpus": 4 } }"#).unwrap();
        assert_eq!(ok.cpus, Some(4));

        let err = serde_json::from_str::<SandboxConfig>(
            r#"{ "mode": "microvm", "microvm": { "cpus": 256 } }"#,
        );
        assert!(err.is_err(), "256 CPUs must error, not wrap to 0");

        let err = serde_json::from_str::<SandboxConfig>(
            r#"{ "mode": "microvm", "microvm": { "memory_mib": 5000000000 } }"#,
        );
        assert!(err.is_err(), "out-of-range memory_mib must error");
    }

    /// dirge-cbgz: `[prompt_cache] ttl` reaches the deserializer, and its absence
    /// leaves the shipped default in place rather than erroring.
    #[test]
    fn prompt_cache_ttl_parses_and_is_optional() {
        let cfg: Config = serde_json::from_str(r#"{"prompt_cache": {"ttl": "5m"}}"#).unwrap();
        assert_eq!(
            cfg.prompt_cache.as_ref().and_then(|c| c.ttl.as_deref()),
            Some("5m")
        );

        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert!(cfg.prompt_cache.is_none(), "absent section is fine");

        // An empty section is also fine; the resolver supplies the default.
        let cfg: Config = serde_json::from_str(r#"{"prompt_cache": {}}"#).unwrap();
        assert!(cfg.prompt_cache.is_some_and(|c| c.ttl.is_none()));
    }

    /// GH #755. The excerpt cap has to reach the loop from config.json, and the
    /// `[compression]` overrides alongside it — a key that silently fails to
    /// deserialize would leave the user with no way to change either.
    #[test]
    fn read_trimming_overrides_parse_from_config_json() {
        let cfg: Config = serde_json::from_str(
            r#"{
                "file_excerpt_cap_tokens": 40000,
                "compression": {
                    "trim_user_text": true,
                    "window_code": true,
                    "header": "legacy",
                    "verbatim": false
                }
            }"#,
        )
        .expect("config with the read-trimming overrides must parse");
        assert_eq!(cfg.file_excerpt_cap_tokens, Some(40_000));
        let c = cfg.compression.expect("compression section present");
        assert_eq!(c.trim_user_text, Some(true));
        assert_eq!(c.window_code, Some(true));
        assert_eq!(c.header.as_deref(), Some("legacy"));
        assert_eq!(c.verbatim, Some(false));

        // All optional: absent keys keep the shipped defaults.
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert!(cfg.file_excerpt_cap_tokens.is_none());
        assert!(cfg.compression.is_none());
    }

    /// Phased workflow is opt-in and off by default; the review-cycle
    /// budget defaults to vix's 2 and is honored when set.
    #[test]
    fn phased_workflow_defaults_off_with_two_cycles() {
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert!(!cfg.resolve_phased_workflow_enabled());
        assert_eq!(cfg.resolve_phased_workflow_max_review_cycles(), 2);

        let cfg: Config = serde_json::from_str(
            r#"{ "phased_workflow_enabled": true, "phased_workflow_max_review_cycles": 4 }"#,
        )
        .unwrap();
        assert!(cfg.resolve_phased_workflow_enabled());
        assert_eq!(cfg.resolve_phased_workflow_max_review_cycles(), 4);
    }

    /// #622: the plan-approval gate is off by default (yolo) and honored when set.
    #[test]
    fn phased_workflow_plan_approval_defaults_off() {
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert!(!cfg.resolve_phased_workflow_plan_approval());
        let cfg: Config =
            serde_json::from_str(r#"{ "phased_workflow_plan_approval": true }"#).unwrap();
        assert!(cfg.resolve_phased_workflow_plan_approval());
    }

    /// dirge-4hld: the `memory` block is absent by default and parses its
    /// fields when present.
    #[test]
    fn chord_timeout_ms_absent_and_parses() {
        // dirge-5kkx.1: off by default; parses from the documented key.
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert!(cfg.chord_timeout_ms.is_none());
        let cfg: Config = serde_json::from_str(r#"{ "chord_timeout_ms": 1500 }"#).unwrap();
        assert_eq!(cfg.chord_timeout_ms, Some(1500));
    }

    #[test]
    fn critic_preamble_absent_and_parses() {
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert!(cfg.critic_preamble.is_none());

        let cfg: Config =
            serde_json::from_str(r#"{ "critic_preamble": "Be extra strict." }"#).unwrap();
        assert_eq!(cfg.critic_preamble.as_deref(), Some("Be extra strict."));

        // Absent → resolve returns the built-in critic preamble.
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(
            cfg.resolve_critic_preamble(),
            crate::agent::agent_loop::critic::CRITIC_PREAMBLE,
        );
    }

    #[test]
    fn code_review_field_absent_and_parses() {
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert!(cfg.code_review.is_none());

        let cfg: Config = serde_json::from_str(r#"{ "code_review": "blocking" }"#).unwrap();
        assert_eq!(cfg.code_review.as_deref(), Some("blocking"));
    }

    #[test]
    fn resolve_code_review_mode_each_string_and_default() {
        use crate::agent::agent_loop::types::CodeReviewMode;

        // Each documented string (case-insensitive, trimmed) maps through.
        let mk = |raw: &str| {
            Config::deserialize(serde_json::json!({ "code_review": raw }))
                .unwrap()
                .resolve_code_review_mode()
        };
        assert_eq!(mk("off"), CodeReviewMode::Off);
        assert_eq!(mk("OFF"), CodeReviewMode::Off);
        assert_eq!(mk("  Blocking  "), CodeReviewMode::Blocking);
        assert_eq!(mk("advisory"), CodeReviewMode::Advisory);

        // Absent / empty → default Advisory.
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(cfg.resolve_code_review_mode(), CodeReviewMode::Advisory);
        let cfg: Config = serde_json::from_str(r#"{ "code_review": "   " }"#).unwrap();
        assert_eq!(cfg.resolve_code_review_mode(), CodeReviewMode::Advisory);
    }

    #[test]
    fn resolves_subagent_dispatch_strategy_tolerantly() {
        let resolve = |value: Option<&str>| {
            Config {
                subagent_dispatch_strategy: value.map(str::to_string),
                ..Default::default()
            }
            .resolve_subagent_dispatch_strategy()
        };

        assert_eq!(resolve(None), SubagentDispatchStrategy::Off);
        assert_eq!(
            resolve(Some("  OPTIONAL ")),
            SubagentDispatchStrategy::Optional
        );
        assert_eq!(resolve(Some("full")), SubagentDispatchStrategy::Full);
        assert_eq!(resolve(Some("")), SubagentDispatchStrategy::Off);
        assert_eq!(resolve(Some("unknown")), SubagentDispatchStrategy::Off);
    }

    #[test]
    fn resolves_subagent_write_isolation_tolerantly() {
        let resolve = |value: Option<&str>| {
            Config {
                subagent_write_isolation: value.map(str::to_string),
                ..Default::default()
            }
            .resolve_subagent_write_isolation()
        };

        assert_eq!(resolve(None), SubagentWriteIsolation::Auto);
        assert_eq!(
            resolve(Some(" worktree ")),
            SubagentWriteIsolation::Worktree
        );
        assert_eq!(
            resolve(Some("SERIALIZE")),
            SubagentWriteIsolation::Serialize
        );
        assert_eq!(resolve(Some("")), SubagentWriteIsolation::Auto);
        assert_eq!(resolve(Some("unknown")), SubagentWriteIsolation::Auto);
    }

    /// The progress monitor is off unless a threshold is configured, and
    /// the value passes through verbatim (the clamp lives in the tracker).
    #[test]
    fn progress_stall_threshold_defaults_to_absent() {
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(cfg.progress_stall_threshold, None);
        let cfg: Config = serde_json::from_str(r#"{ "progress_stall_threshold": 4 }"#).unwrap();
        assert_eq!(cfg.progress_stall_threshold, Some(4));
    }

    /// dirge-t5dh: the prologue cap is opt-in. Absent (default) leaves it to the
    /// provisional in-tracker default; present, it passes through verbatim.
    #[test]
    fn progress_prologue_cap_defaults_to_absent() {
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(cfg.progress_prologue_cap, None);
        let cfg: Config = serde_json::from_str(r#"{ "progress_prologue_cap": 8 }"#).unwrap();
        assert_eq!(cfg.progress_prologue_cap, Some(8));
    }

    /// dirge-w2de: the project gate command is opt-in. Absent (default)
    /// keeps the verifier byte-identical to before; present, it passes
    /// through verbatim for signature extraction in `VerifierGate`.
    #[test]
    fn verification_command_defaults_to_absent() {
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(cfg.verification_command, None);
        let cfg: Config = serde_json::from_str(
            r#"{ "verification_command": "RUSTFLAGS=\"-D warnings\" cargo clippy --all-targets" }"#,
        )
        .unwrap();
        assert_eq!(
            cfg.verification_command.as_deref(),
            Some(r#"RUSTFLAGS="-D warnings" cargo clippy --all-targets"#)
        );
    }

    #[test]
    fn resolve_verification_tiers_mode_each_string_and_default() {
        use crate::agent::agent_loop::types::GateMode;

        let mk = |raw: &str| {
            Config::deserialize(serde_json::json!({ "verification_tiers": raw }))
                .unwrap()
                .resolve_verification_tiers_mode()
        };
        assert_eq!(mk("off"), GateMode::Off);
        assert_eq!(mk("OFF"), GateMode::Off);
        assert_eq!(mk("  Blocking  "), GateMode::Blocking);
        assert_eq!(mk("advisory"), GateMode::Advisory);

        // Absent / empty → default Off. Tiering can only ADD messages, so it
        // stays dark until asked for.
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(cfg.resolve_verification_tiers_mode(), GateMode::Off);
        let cfg: Config = serde_json::from_str(r#"{ "verification_tiers": "   " }"#).unwrap();
        assert_eq!(cfg.resolve_verification_tiers_mode(), GateMode::Off);
    }

    /// A typo must never silently arm the gate.
    #[test]
    fn resolve_verification_tiers_mode_unknown_warns_and_defaults() {
        use crate::agent::agent_loop::types::GateMode;
        let cfg: Config = serde_json::from_str(r#"{ "verification_tiers": "nuclear" }"#).unwrap();
        assert_eq!(cfg.resolve_verification_tiers_mode(), GateMode::Off);
    }

    /// dirge-2m68. The default is the load-bearing assertion: without a
    /// `critic_provider` this is the only gate that asks whether the task is
    /// finished, so an absent key must arm it, and `off` must still be
    /// reachable for anyone who wants the pre-gate loop back byte-for-byte.
    #[test]
    fn resolve_completeness_gate_mode_each_string_and_default() {
        use crate::agent::agent_loop::types::GateMode;

        let mk = |raw: &str| {
            Config::deserialize(serde_json::json!({ "completeness_gate": raw }))
                .unwrap()
                .resolve_completeness_gate_mode()
        };
        assert_eq!(mk("off"), GateMode::Off);
        assert_eq!(mk("OFF"), GateMode::Off);
        assert_eq!(mk("  Advisory  "), GateMode::Advisory);
        assert_eq!(mk("blocking"), GateMode::Blocking);

        // Absent / empty -> advisory.
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(cfg.resolve_completeness_gate_mode(), GateMode::Advisory);
        let cfg: Config = serde_json::from_str(r#"{ "completeness_gate": "   " }"#).unwrap();
        assert_eq!(cfg.resolve_completeness_gate_mode(), GateMode::Advisory);

        // A typo must never arm something stronger than asked for.
        let cfg: Config = serde_json::from_str(r#"{ "completeness_gate": "nag" }"#).unwrap();
        assert_eq!(cfg.resolve_completeness_gate_mode(), GateMode::Off);
    }

    #[test]
    fn resolve_safe_state_abort_mode_each_string_and_default() {
        use crate::agent::agent_loop::types::SafeStateMode;

        let mk = |raw: &str| {
            Config::deserialize(serde_json::json!({ "safe_state_abort": raw }))
                .unwrap()
                .resolve_safe_state_abort_mode()
        };
        assert_eq!(mk("off"), SafeStateMode::Off);
        assert_eq!(mk("OFF"), SafeStateMode::Off);
        assert_eq!(mk("  Advisory  "), SafeStateMode::Advisory);

        // Absent / empty -> default Off. The rung rewrites a failing plan, so
        // it stays dark until asked for.
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(cfg.resolve_safe_state_abort_mode(), SafeStateMode::Off);
        let cfg: Config = serde_json::from_str(r#"{ "safe_state_abort": "   " }"#).unwrap();
        assert_eq!(cfg.resolve_safe_state_abort_mode(), SafeStateMode::Off);
    }

    /// A typo must never silently arm the rung — least of all now that
    /// `auto` writes to the user's files.
    #[test]
    fn resolve_safe_state_abort_mode_unknown_defaults_off() {
        use crate::agent::agent_loop::types::SafeStateMode;
        let cfg: Config = serde_json::from_str(r#"{ "safe_state_abort": "nuclear" }"#).unwrap();
        assert_eq!(cfg.resolve_safe_state_abort_mode(), SafeStateMode::Off);
    }

    /// `auto` resolves to `Auto` now that the coverage gate (dirge-uw2l.6)
    /// makes it safe. It stays strictly opt-in — absence is still `Off` —
    /// and the gate, not the config, is what prevents a partial restore.
    #[test]
    fn resolve_safe_state_abort_mode_accepts_auto() {
        use crate::agent::agent_loop::types::SafeStateMode;
        let cfg: Config = serde_json::from_str(r#"{ "safe_state_abort": "auto" }"#).unwrap();
        assert_eq!(cfg.resolve_safe_state_abort_mode(), SafeStateMode::Auto);
        let cfg: Config = serde_json::from_str(r#"{ "safe_state_abort": "  AUTO " }"#).unwrap();
        assert_eq!(cfg.resolve_safe_state_abort_mode(), SafeStateMode::Auto);
        // Absent is still Off — enabling a destructive path is never implicit.
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(cfg.resolve_safe_state_abort_mode(), SafeStateMode::Off);
    }

    #[test]
    fn resolve_claim_gate_mode_each_string_and_default() {
        use crate::agent::agent_loop::types::GateMode;
        for raw in ["off", "advisory", "blocking"] {
            let cfg = Config::deserialize(serde_json::json!({ "claim_gate": raw })).unwrap();
            assert_eq!(cfg.resolve_claim_gate_mode().as_str(), raw);
        }
        // Absent key and an empty value both resolve to Advisory: the gate is
        // on by default at its one-nudge-per-run ceiling (dirge-lavc). These
        // two asserted `Off` before the flip — they encode the default, so
        // they move with it rather than being deleted.
        let absent = Config::deserialize(serde_json::json!({})).unwrap();
        assert_eq!(absent.resolve_claim_gate_mode(), GateMode::Advisory);
        let empty = Config::deserialize(serde_json::json!({ "claim_gate": "" })).unwrap();
        assert_eq!(empty.resolve_claim_gate_mode(), GateMode::Advisory);
        // An explicit "off" must still disable it — the escape hatch for
        // anyone the nudge does not suit.
        let off = Config::deserialize(serde_json::json!({ "claim_gate": "off" })).unwrap();
        assert_eq!(off.resolve_claim_gate_mode(), GateMode::Off);
        // An unrecognized value still falls back to Off, NOT to the new
        // default — a typo must not silently arm a gate.
        let bogus = Config::deserialize(serde_json::json!({ "claim_gate": "yes" })).unwrap();
        assert_eq!(bogus.resolve_claim_gate_mode(), GateMode::Off);
    }

    #[test]
    fn resolve_source_gate_mode_each_string_and_default() {
        use crate::agent::agent_loop::types::GateMode;
        for raw in ["off", "advisory", "blocking"] {
            let cfg = Config::deserialize(serde_json::json!({ "source_gate": raw })).unwrap();
            assert_eq!(cfg.resolve_source_gate_mode().as_str(), raw);
        }
        // Absent, empty, and unrecognized all resolve to Off: the gate is a
        // deliberate opt-in (dirge-lavc GAP 1) — a typo must not arm it.
        let absent = Config::deserialize(serde_json::json!({})).unwrap();
        assert_eq!(absent.resolve_source_gate_mode(), GateMode::Off);
        let empty = Config::deserialize(serde_json::json!({ "source_gate": "" })).unwrap();
        assert_eq!(empty.resolve_source_gate_mode(), GateMode::Off);
        let bogus = Config::deserialize(serde_json::json!({ "source_gate": "yes" })).unwrap();
        assert_eq!(bogus.resolve_source_gate_mode(), GateMode::Off);
        let blocking =
            Config::deserialize(serde_json::json!({ "source_gate": "blocking" })).unwrap();
        assert_eq!(blocking.resolve_source_gate_mode(), GateMode::Blocking);
    }

    #[test]
    fn resolve_publish_guard_mode_each_string_and_default() {
        use crate::agent::agent_loop::types::GateMode;

        let mk = |raw: &str| {
            Config::deserialize(serde_json::json!({ "publish_guard": raw }))
                .unwrap()
                .resolve_publish_guard_mode()
        };
        assert_eq!(mk("off"), GateMode::Off);
        assert_eq!(mk("OFF"), GateMode::Off);
        assert_eq!(mk("  Blocking  "), GateMode::Blocking);
        assert_eq!(mk("advisory"), GateMode::Advisory);

        // Absent / empty → default Off (opt-in — the guard intercepts
        // commands, so it stays dark until asked for).
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(cfg.resolve_publish_guard_mode(), GateMode::Off);
        let cfg: Config = serde_json::from_str(r#"{"publish_guard":"   "}"#).unwrap();
        assert_eq!(cfg.resolve_publish_guard_mode(), GateMode::Off);
    }

    #[test]
    fn resolve_publish_guard_mode_unknown_defaults_off() {
        use crate::agent::agent_loop::types::GateMode;

        // A typo must never silently arm a destructive interlock.
        let cfg: Config = serde_json::from_str(r#"{"publish_guard":"nuclear"}"#).unwrap();
        assert_eq!(cfg.resolve_publish_guard_mode(), GateMode::Off);
    }

    #[test]
    fn resolve_open_issues_gate_mode_each_string_and_default() {
        use crate::agent::agent_loop::types::GateMode;

        let mk = |raw: &str| {
            Config::deserialize(serde_json::json!({ "open_issues_gate": raw }))
                .unwrap()
                .resolve_open_issues_gate_mode()
        };
        assert_eq!(mk("off"), GateMode::Off);
        assert_eq!(mk("OFF"), GateMode::Off);
        assert_eq!(mk("  Blocking  "), GateMode::Blocking);
        assert_eq!(mk("advisory"), GateMode::Advisory);

        // Absent / empty → default Off (opt-in, unlike code-review).
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(cfg.resolve_open_issues_gate_mode(), GateMode::Off);
        let cfg: Config = serde_json::from_str(r#"{ "open_issues_gate": "   " }"#).unwrap();
        assert_eq!(cfg.resolve_open_issues_gate_mode(), GateMode::Off);
    }

    #[test]
    fn resolve_open_issues_gate_mode_unknown_warns_and_defaults() {
        use crate::agent::agent_loop::types::GateMode;
        // Unrecognized → Off (safe; nagging is intrusive).
        let cfg: Config = serde_json::from_str(r#"{ "open_issues_gate": "nuclear" }"#).unwrap();
        assert_eq!(cfg.resolve_open_issues_gate_mode(), GateMode::Off);
    }

    #[test]
    fn resolve_code_review_mode_unknown_warns_and_defaults() {
        use crate::agent::agent_loop::types::CodeReviewMode;
        // An unrecognized non-empty value must NOT silently map to Off —
        // it falls back to Advisory (the safe, non-disabling default).
        let cfg: Config = serde_json::from_str(r#"{ "code_review": "nuclear" }"#).unwrap();
        assert_eq!(cfg.resolve_code_review_mode(), CodeReviewMode::Advisory);
    }

    #[test]
    fn injection_scan_field_absent_and_parses() {
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert!(cfg.injection_scan.is_none());

        let cfg: Config = serde_json::from_str(r#"{ "injection_scan": "block" }"#).unwrap();
        assert_eq!(cfg.injection_scan.as_deref(), Some("block"));
    }

    #[test]
    fn resolve_injection_scan_mode_each_string_and_default() {
        use crate::agent::agent_loop::types::InjectionScanMode;

        let mk = |raw: &str| {
            Config::deserialize(serde_json::json!({ "injection_scan": raw }))
                .unwrap()
                .resolve_injection_scan_mode()
        };
        assert_eq!(mk("off"), InjectionScanMode::Off);
        assert_eq!(mk("OFF"), InjectionScanMode::Off);
        assert_eq!(mk("  Block  "), InjectionScanMode::Block);
        assert_eq!(mk("advisory"), InjectionScanMode::Advisory);

        // Absent / empty → default Advisory.
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(
            cfg.resolve_injection_scan_mode(),
            InjectionScanMode::Advisory
        );
        let cfg: Config = serde_json::from_str(r#"{ "injection_scan": "   " }"#).unwrap();
        assert_eq!(
            cfg.resolve_injection_scan_mode(),
            InjectionScanMode::Advisory
        );
    }

    #[test]
    fn resolve_injection_scan_mode_unknown_warns_and_defaults() {
        use crate::agent::agent_loop::types::InjectionScanMode;
        // An unrecognized non-empty value must NOT silently map to Off —
        // it falls back to Advisory (the safe default).
        let cfg: Config = serde_json::from_str(r#"{ "injection_scan": "nuclear" }"#).unwrap();
        assert_eq!(
            cfg.resolve_injection_scan_mode(),
            InjectionScanMode::Advisory
        );
    }

    /// Cross-session Up-arrow history depth: absent by default (→3),
    /// parses from the documented key, and resolve applies the default.
    #[test]
    fn max_sessions_absent_and_parses() {
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert!(cfg.max_sessions.is_none());
        assert_eq!(cfg.resolve_max_sessions(), 3, "default depth is 3");

        let cfg: Config = serde_json::from_str(r#"{ "max_sessions": 5 }"#).unwrap();
        assert_eq!(cfg.max_sessions, Some(5));
        assert_eq!(cfg.resolve_max_sessions(), 5);

        // 0 is a valid opt-out: mine zero prior sessions.
        let cfg: Config = serde_json::from_str(r#"{ "max_sessions": 0 }"#).unwrap();
        assert_eq!(cfg.resolve_max_sessions(), 0);
    }

    #[test]
    fn memory_config_defaults_absent_and_parses() {
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert!(cfg.memory.is_none(), "no memory block by default");

        let cfg: Config = serde_json::from_str(
            r#"{ "memory": { "hybrid_retrieval": true, "embed_url": "http://localhost:11434/v1/embeddings", "embed_api_key_env": "OPENAI_API_KEY", "verbatim_pre_recall": true } }"#,
        )
        .unwrap();
        let m = cfg.memory.expect("memory block present");
        assert_eq!(m.hybrid_retrieval, Some(true));
        assert_eq!(
            m.embed_url.as_deref(),
            Some("http://localhost:11434/v1/embeddings")
        );
        assert_eq!(
            m.embed_model, None,
            "model is optional (falls back to default)"
        );
        assert_eq!(m.embed_api_key_env.as_deref(), Some("OPENAI_API_KEY"));
        assert_eq!(m.verbatim_pre_recall, Some(true));
    }

    /// `memory.mcp` parses its operation table and `memory_config` resolves
    /// the server name against `mcp_servers`; a typo in the table is a
    /// parse error rather than an operation silently missing.
    #[test]
    fn memory_mcp_block_parses_and_resolves_its_server() {
        let cfg: Config = serde_json::from_str(
            r#"{
                "mcp_servers": { "notes": { "url": "http://localhost:9/mcp" } },
                "memory": { "provider": "mcp", "mcp": {
                    "server": "notes",
                    "operations": {
                        "search": { "tool": "find", "arguments": { "q": "{query}" }, "result": "/hits" }
                    }
                } }
            }"#,
        )
        .unwrap();
        let memory = cfg.memory_config();
        assert_eq!(memory.provider, Some(MemoryBackend::Mcp));
        let mcp = memory.mcp.expect("mcp block");
        assert_eq!(mcp.server, "notes");
        let search = mcp.operations.search.expect("search operation");
        assert_eq!(search.tool, "find");
        assert_eq!(search.arguments["q"], "{query}");
        assert_eq!(search.result.as_deref(), Some("/hits"));
        assert!(mcp.operations.add.is_none());
        #[cfg(feature = "mcp")]
        assert!(mcp.server_config.is_some(), "server resolved");

        let typo = serde_json::from_str::<Config>(
            r#"{ "memory": { "mcp": { "server": "n", "operations": { "serach": { "tool": "t" } } } } }"#,
        );
        assert!(typo.is_err(), "unknown operation names are rejected");
    }

    /// dirge-j0s2 (GH #461): `show_reasoning` controls whether the thinking
    /// burst is visible by default. Absent → false (current behavior).
    #[test]
    fn show_reasoning_defaults_off_and_parses() {
        let cfg: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg.show_reasoning, None);
        assert!(!cfg.resolve_show_reasoning(), "off by default");

        let cfg: Config = serde_json::from_str(r#"{"show_reasoning": true}"#).unwrap();
        assert!(cfg.resolve_show_reasoning());

        let cfg: Config = serde_json::from_str(r#"{"show_reasoning": false}"#).unwrap();
        assert!(!cfg.resolve_show_reasoning());
    }

    /// dirge-4xgd: `[timeouts]` overrides merge onto Timeouts::DEFAULT;
    /// unset fields keep their defaults.
    #[test]
    fn timeouts_override_merges_onto_defaults() {
        let d = crate::timeout::Timeouts::DEFAULT;

        // No block → all defaults.
        let cfg: Config = serde_json::from_str(r#"{}"#).unwrap();
        let t = cfg.resolve_timeouts();
        assert_eq!(t.mcp_call, d.mcp_call);
        assert_eq!(t.lsp_request, d.lsp_request);

        // Partial block → named fields override, rest default.
        let cfg: Config =
            serde_json::from_str(r#"{ "timeouts": { "mcp_call_secs": 45, "bash_secs": 300 } }"#)
                .unwrap();
        let t = cfg.resolve_timeouts();
        assert_eq!(t.mcp_call, std::time::Duration::from_secs(45));
        assert_eq!(t.bash, std::time::Duration::from_secs(300));
        // Untouched fields keep defaults.
        assert_eq!(t.lsp_request, d.lsp_request);
        assert_eq!(t.mcp_init, d.mcp_init);
        assert_eq!(t.request_establish, d.request_establish);
        // dirge-9tl3: the dispatch ceiling keeps its default when unset.
        assert_eq!(t.tool_call, d.tool_call);

        // dirge-u44q: request_establish_secs is a first-class override.
        let cfg: Config =
            serde_json::from_str(r#"{ "timeouts": { "request_establish_secs": 90 } }"#).unwrap();
        let t = cfg.resolve_timeouts();
        assert_eq!(t.request_establish, std::time::Duration::from_secs(90));
        assert_eq!(t.stream_chunk, d.stream_chunk);

        // dirge-9tl3: tool_call_secs overrides the dispatch ceiling.
        let cfg: Config =
            serde_json::from_str(r#"{ "timeouts": { "tool_call_secs": 45 } }"#).unwrap();
        let t = cfg.resolve_timeouts();
        assert_eq!(t.tool_call, std::time::Duration::from_secs(45));
    }

    #[test]
    fn lsp_config_parses_as_bool() {
        let cfg: Config = serde_json::from_str(r#"{"lsp": true}"#).unwrap();
        assert!(cfg.lsp.unwrap().is_enabled());

        let cfg: Config = serde_json::from_str(r#"{"lsp": false}"#).unwrap();
        assert!(!cfg.lsp.unwrap().is_enabled());
    }

    /// dirge-99ic: `plugins.<name>.{enabled, auto_start}` toggles, with
    /// enabled defaulting to true (plugins load unless explicitly off).
    #[test]
    fn plugin_toggles_parse_with_enabled_default_true() {
        let cfg: Config = serde_json::from_str(
            r#"{
                "plugins": {
                    "backpressured": {"enabled": true, "auto_start": true},
                    "nrepl": {"enabled": false},
                    "noisy": {"auto_start": true}
                }
            }"#,
        )
        .unwrap();

        assert!(cfg.plugin_enabled("backpressured"));
        assert!(cfg.plugin_auto_start("backpressured"));

        assert!(!cfg.plugin_enabled("nrepl"));
        assert!(!cfg.plugin_auto_start("nrepl"));

        // enabled omitted → defaults to true; auto_start honored.
        assert!(cfg.plugin_enabled("noisy"));
        assert!(cfg.plugin_auto_start("noisy"));

        // Absent entry → enabled, not auto-started.
        assert!(cfg.plugin_enabled("unlisted"));
        assert!(!cfg.plugin_auto_start("unlisted"));

        // No `plugins` block at all → everything loads (backward compat).
        let empty: Config = serde_json::from_str("{}").unwrap();
        assert!(empty.plugin_enabled("anything"));
        assert!(!empty.plugin_auto_start("anything"));
    }

    #[test]
    fn desktop_notifications_are_absent_by_default_and_parse() {
        let cfg: Config = serde_json::from_str("{}").unwrap();
        assert!(cfg.desktop_notifications.is_none());

        let cfg: Config = serde_json::from_str(
            r#"{
                "desktop_notifications": {
                    "enabled": true,
                    "on_completion": false,
                    "on_input_required": true
                }
            }"#,
        )
        .unwrap();
        let desktop = cfg.desktop_notifications.expect("desktop notifications");
        assert_eq!(desktop.enabled, Some(true));
        assert_eq!(desktop.on_completion, Some(false));
        assert_eq!(desktop.on_input_required, Some(true));
    }

    #[test]
    fn panel_feed_is_absent_by_default_and_parses() {
        let cfg: Config = serde_json::from_str("{}").unwrap();
        assert!(cfg.panel_feed.is_none());

        let cfg: Config =
            serde_json::from_str(r#"{"panel_feed": {"discovery_dir": "feeds"}}"#).unwrap();
        let feed = cfg.panel_feed.expect("panel feed");
        assert_eq!(feed.discovery_dir.as_deref(), Some("feeds"));
        assert_eq!(feed.enabled, None);

        let cfg: Config = serde_json::from_str(
            r#"{"panel_feed": {"enabled": false, "url": "http://127.0.0.1:1", "token_file": "/t"}}"#,
        )
        .unwrap();
        let feed = cfg.panel_feed.expect("panel feed");
        assert_eq!(feed.enabled, Some(false));
        assert_eq!(feed.token_file.as_deref(), Some("/t"));
        assert_eq!(feed.source(None), None, "explicitly disabled");
    }

    #[test]
    fn provider_auth_mode_parses_chatgpt_aliases() {
        let cfg: Config = serde_json::from_str(
            r#"{
                "auth": "chatgpt",
                "providers": {
                    "openai": { "auth": "chatgpt" },
                    "codex": { "auth": "chatgpt_auth_tokens" }
                }
            }"#,
        )
        .unwrap();

        assert_eq!(cfg.auth, Some(ProviderAuth::ChatGpt));
        let providers = cfg.providers.unwrap();
        assert_eq!(providers["openai"].auth, Some(ProviderAuth::ChatGpt));
        assert_eq!(providers["codex"].auth, Some(ProviderAuth::ChatGpt));

        let cfg: Config =
            serde_json::from_str(r#"{ "providers": { "openai": { "auth": "api-key" } } }"#)
                .unwrap();
        assert_eq!(
            cfg.providers.unwrap()["openai"].auth,
            Some(ProviderAuth::ApiKey)
        );
    }

    #[test]
    fn provider_auth_mode_parses_anthropic_aliases() {
        let cfg: Config = serde_json::from_str(
            r#"{
                "providers": {
                    "anthropic": { "auth": "anthropic" },
                    "claude": { "auth": "claude-code" }
                }
            }"#,
        )
        .unwrap();

        let providers = cfg.providers.unwrap();
        assert_eq!(providers["anthropic"].auth, Some(ProviderAuth::Anthropic));
        assert_eq!(providers["claude"].auth, Some(ProviderAuth::Anthropic));
    }

    #[test]
    fn lsp_config_parses_as_per_server_map() {
        let raw = r#"{
            "lsp": {
                "rust": { "command": ["my-rust-analyzer", "--my-arg"] },
                "typescript": { "disabled": true }
            }
        }"#;
        let cfg: Config = serde_json::from_str(raw).unwrap();
        let overrides = cfg.lsp.as_ref().unwrap().server_overrides();
        assert_eq!(overrides.len(), 2);
        assert_eq!(
            overrides["rust"].command.as_ref().unwrap(),
            &vec!["my-rust-analyzer".to_string(), "--my-arg".to_string()]
        );
        assert_eq!(overrides["typescript"].disabled, Some(true));
    }

    // Regression: when lsp is omitted entirely, default is "enabled with
    // built-in commands" — the CLI's resolve_lsp_enabled handles that.
    // Config-side, an absent value parses to `None`.
    #[test]
    fn absent_lsp_config_is_none() {
        let cfg: Config = serde_json::from_str(r#"{"provider": "deepseek"}"#).unwrap();
        assert!(cfg.lsp.is_none());
    }

    // Regression: a config that mixes overrides for valid server ids
    // (rust) with disabled-only entries (typescript) must parse cleanly.
    #[test]
    fn lsp_config_mixes_command_and_disabled_entries() {
        let raw = r#"{
            "lsp": {
                "rust": { "command": ["rust-analyzer"], "env": {"RUST_LOG": "info"} },
                "typescript": { "disabled": true }
            }
        }"#;
        let cfg: Config = serde_json::from_str(raw).unwrap();
        let overrides = cfg.lsp.as_ref().unwrap().server_overrides();
        assert!(overrides["rust"].command.is_some());
        assert_eq!(
            overrides["rust"]
                .env
                .as_ref()
                .unwrap()
                .get("RUST_LOG")
                .unwrap(),
            "info"
        );
        assert_eq!(overrides["typescript"].disabled, Some(true));
    }
}

#[cfg(test)]
mod model_context_tests {
    use super::*;

    /// Per-model table maps common provider/version-prefixed ids to
    /// their published context windows.
    #[test]
    fn known_models_resolve_to_published_windows() {
        for (model, want) in &[
            ("deepseek-v4-pro", 1_000_000),
            ("deepseek/deepseek-v4-flash", 1_000_000),
            ("claude-opus-4-7", 1_000_000),
            ("claude-sonnet-4-6", 1_000_000),
            ("claude-3.5-sonnet-20241022", 200_000),
            ("openai/gpt-4o", 128_000),
            ("gpt-5", 400_000),
            ("gemini-2.5-pro", 2_000_000),
            ("gemini-1.5-flash-002", 1_000_000),
            ("glm-4.6", 200_000),
            ("glm-5.2", 1_000_000),
        ] {
            let got = context_window_for_model(model);
            assert_eq!(
                got,
                Some(*want),
                "model {model} expected {want}, got {got:?}",
            );
        }
    }

    /// Unknown models return `None` so the caller falls back to the
    /// 128k default.
    #[test]
    fn unknown_model_returns_none() {
        assert!(context_window_for_model("totally-fictional-model").is_none());
        assert!(context_window_for_model("").is_none());
    }

    /// dirge-9jy7: a model absent from the hand-maintained table falls through
    /// to the embedded models.dev snapshot instead of the 128k default.
    ///
    /// `k3` is the regression that motivated this: the substring table matches
    /// with `model.contains(key)`, and a two-character id can never contain any
    /// key, so Kimi's flagship silently resolved to the 128k fallback against a
    /// real 262144 window. Every budget tier then ran at ~2x the intended
    /// pressure and folded on turns that were nowhere near the limit.
    #[test]
    fn model_absent_from_table_falls_back_to_models_dev_snapshot() {
        for (model, want) in &[
            ("k3", 262_144),
            ("kimi-for-coding", 262_144),
            ("kimi-for-coding-highspeed", 262_144),
        ] {
            let got = context_window_for_model(model);
            assert_eq!(
                got,
                Some(*want),
                "model {model} expected {want} from the snapshot, got {got:?}",
            );
        }
    }

    /// The snapshot is a FALLBACK, not an override: a model the table knows
    /// keeps the table's value even when the snapshot also lists it. Keeps this
    /// change strictly additive — no existing window silently shifts.
    #[test]
    fn table_wins_over_snapshot_when_both_know_the_model() {
        // `claude-opus-4-5` is in both and they disagree: table 1M, snapshot 200k.
        assert_eq!(
            crate::llmtrim::context_window("claude-opus-4-5"),
            Some(200_000),
            "precondition: the snapshot must disagree with the table here",
        );
        assert_eq!(context_window_for_model("claude-opus-4-5"), Some(1_000_000));
    }

    /// A genuine miss in BOTH sources still returns `None`.
    #[test]
    fn unknown_in_table_and_snapshot_returns_none() {
        assert!(context_window_for_model("totally-fictional-model-xyz").is_none());
    }

    /// dirge-sjxq: a POINT RELEASE of a family the table knows must resolve to
    /// that family's window.
    ///
    /// `glm-5.3` matched nothing — `glm-5.2` is listed at 1M and
    /// `"glm-5.3".contains("glm-5.2")` is false — so it fell to the 128k
    /// default. That is not a cosmetic miss: every context tier (fold 0.75,
    /// aggressive 0.78, force-summary 0.80, turn-start 0.90) divides by this
    /// number, so a live session showed 226.9k against a 128k window, reported
    /// "compaction soon" at 100%, and folded a context that was using a
    /// quarter of its real room.
    ///
    /// A table keyed on exact point releases will always lag the next one, so
    /// the family prefix is what has to match. The `4.6`/`4.5` entries stay
    /// ahead of the `glm-4` fallback and are asserted here so a reordering
    /// that shadowed them would fail.
    #[test]
    fn a_point_release_resolves_to_its_family_window() {
        assert_eq!(context_window_for_model("glm-5.3"), Some(1_000_000));
        assert_eq!(context_window_for_model("glm-5.9"), Some(1_000_000));
        assert_eq!(context_window_for_model("glm-5"), Some(1_000_000));
        // The more specific entries must still win over the family fallbacks.
        assert_eq!(context_window_for_model("glm-4.6"), Some(200_000));
        assert_eq!(context_window_for_model("glm-4.5"), Some(128_000));
        assert_eq!(context_window_for_model("glm-4"), Some(128_000));
        // ...and the same shape for the other families that version this way.
        assert_eq!(context_window_for_model("deepseek-v4-pro"), Some(1_000_000));
        assert_eq!(context_window_for_model("deepseek-v5"), Some(1_000_000));
    }

    /// dirge-sjxq: a modern local Qwen must not resolve to the 32k window the
    /// original qwen shipped with.
    ///
    /// The entry is matched with `contains`, and a local model is named by its
    /// FILE PATH, so `/Users/…/Qwen3.8-27B-Q8_0.gguf` matched `qwen` → 32000.
    /// Measured consequence: dirge's own system prompt and tool schemas came to
    /// 32554 tokens, so the ratio was over 1.0 on the first request of every
    /// run and the context manager force-ended every turn.
    #[test]
    fn a_modern_qwen_does_not_inherit_the_original_32k_window() {
        for model in [
            "qwen3.8-27b",
            "Qwen3.8-27B-Q8_0.gguf",
            "/Users/x/src/models/Qwen3.8-27B-Q8_0.gguf",
            "qwen3-32b",
        ] {
            let got = context_window_for_model(model);
            assert!(
                got.is_some_and(|w| w >= 128_000),
                "{model} resolved to {got:?}; a qwen3-era model has at least a \
                 128k window and 32k makes dirge's own prompt overflow it",
            );
        }
        // The original 32k qwen entry is still reachable for what it names.
        assert_eq!(context_window_for_model("qwen-7b"), Some(32_000));
    }

    /// dirge-sjxq: a guessed window is reported, and reported ONCE.
    ///
    /// Once matters: `resolve_context_window` is called per agent build and
    /// per route change, and a warning on every one of them is a warning
    /// people configure away. The paired assertion is what makes this a test
    /// rather than a restatement — a mechanism that always returned `false`
    /// would satisfy "does not warn twice" and never warn at all.
    #[test]
    fn a_guessed_context_window_is_reported_once() {
        assert!(
            claim_unknown_window_warning(),
            "the first caller reports the guess"
        );
        assert!(
            !claim_unknown_window_warning(),
            "later callers must stay quiet"
        );
    }

    /// An empty model id is the "nothing configured yet" path, not a model
    /// whose window is unknown, so it must not produce a warning naming no
    /// model. The window it resolves to is unchanged.
    #[test]
    fn an_empty_model_id_resolves_to_the_default_without_naming_a_model() {
        let cfg = Config::default();
        assert_eq!(cfg.resolve_context_window(""), DEFAULT_CONTEXT_WINDOW);
    }

    /// GH #772 / dirge-hwk9.1: a per-provider `context_window` beats the
    /// top-level key, which beats the table, which beats the default.
    ///
    /// The top-level key applies to EVERY provider at once, so with more than
    /// one configured — the common case — there was no way to correct one
    /// model's window without corrupting the others'. Correcting a local
    /// model's window this session needed a whole separate config directory
    /// for exactly this reason.
    ///
    /// All four rungs are asserted from one config, because the bug this
    /// guards against is a rung being skipped, and a test that exercises one
    /// rung at a time cannot see that.
    #[test]
    fn a_per_provider_context_window_wins_over_the_top_level_key() {
        let mut providers = HashMap::new();
        providers.insert(
            "qwen-local".to_string(),
            ProviderEntry {
                context_window: Some(65_536),
                ..Default::default()
            },
        );
        // Configured, but says nothing about the window — must fall through
        // rather than resolve to zero or to the other provider's value.
        providers.insert("glm".to_string(), ProviderEntry::default());
        let cfg = Config {
            context_window: Some(200_000),
            providers: Some(providers),
            ..Default::default()
        };

        assert_eq!(
            cfg.resolve_context_window_for("qwen-local", "some-local.gguf"),
            65_536,
            "the provider's own window wins"
        );
        assert_eq!(
            cfg.resolve_context_window_for("glm", "glm-5.3"),
            200_000,
            "a provider without one falls through to the top-level key"
        );
        assert_eq!(
            cfg.resolve_context_window_for("", "glm-5.3"),
            200_000,
            "so does an unknown provider name"
        );

        // ...and with no top-level key the table and default still apply.
        let cfg = Config {
            providers: cfg.providers.clone(),
            ..Default::default()
        };
        assert_eq!(
            cfg.resolve_context_window_for("qwen-local", "some-local.gguf"),
            65_536,
            "the provider's window applies with no top-level key set"
        );
        assert_eq!(
            cfg.resolve_context_window_for("glm", "glm-5.3"),
            1_000_000,
            "otherwise the model table"
        );
        assert_eq!(
            cfg.resolve_context_window_for("glm", "who-knows"),
            DEFAULT_CONTEXT_WINDOW,
            "and finally the default"
        );
    }

    /// Provider lookup is case-insensitive, matching every other per-provider
    /// override — `--provider Qwen-Local` builds a client fine, and silently
    /// missing the override is the failure mode that fix exists for.
    #[test]
    fn a_per_provider_window_is_found_case_insensitively() {
        let mut providers = HashMap::new();
        providers.insert(
            "qwen-local".to_string(),
            ProviderEntry {
                context_window: Some(65_536),
                ..Default::default()
            },
        );
        let cfg = Config {
            providers: Some(providers),
            ..Default::default()
        };
        assert_eq!(
            cfg.resolve_context_window_for("Qwen-Local", "some-local.gguf"),
            65_536
        );
    }

    /// The old signature keeps working: it is the no-provider-known path, and
    /// every existing caller reads it.
    #[test]
    fn the_model_only_resolver_still_honours_the_top_level_key() {
        let cfg = Config {
            context_window: Some(50_000),
            ..Default::default()
        };
        assert_eq!(cfg.resolve_context_window("deepseek-v4-pro"), 50_000);
    }

    /// Match is case-insensitive — provider ids that uppercase
    /// product names still hit the table.
    #[test]
    fn model_match_is_case_insensitive() {
        assert_eq!(context_window_for_model("Claude-Opus-4-7"), Some(1_000_000));
        assert_eq!(context_window_for_model("DEEPSEEK-V4-PRO"), Some(1_000_000));
    }

    /// Explicit `context_window` in config wins over the model table.
    #[test]
    fn explicit_config_overrides_model_table() {
        let cfg = Config {
            context_window: Some(50_000),
            ..Default::default()
        };
        // deepseek would normally resolve to 1M.
        assert_eq!(cfg.resolve_context_window("deepseek-v4-pro"), 50_000);
    }

    /// Default fallback (no explicit config, unknown model) = 128k.
    #[test]
    fn fallback_default_is_128k() {
        let cfg = Config::default();
        assert_eq!(cfg.resolve_context_window("unknown-model-9000"), 128_000);
    }
}

#[cfg(test)]
mod provider_role_tests {
    use super::*;

    fn cfg_with_providers(json: &str) -> Config {
        serde_json::from_str(json).expect("parses")
    }

    #[test]
    fn top_level_stream_chunk_timeout_feeds_resolve_timeouts() {
        // `resolve_stream_chunk_timeout` honours the top-level key, but the
        // agent loop's judge / compaction / post-session helpers read the
        // process-wide `Timeouts::get().stream_chunk`, which comes from
        // `resolve_timeouts`. Both must agree or a user who sets only the
        // top-level key gets 86400s on the stream and 120s on the judges.
        let cfg = cfg_with_providers(r#"{"stream_chunk_timeout_secs": 86400}"#);
        assert_eq!(
            cfg.resolve_timeouts().stream_chunk,
            std::time::Duration::from_secs(86_400)
        );
        assert_eq!(
            cfg.resolve_stream_chunk_timeout("any"),
            cfg.resolve_timeouts().stream_chunk
        );
    }

    #[test]
    fn timeouts_table_still_overrides_top_level_for_resolve_timeouts() {
        // The `[timeouts]` table is the finer-grained knob; it keeps winning
        // inside `resolve_timeouts` so existing configs are unaffected.
        let cfg = cfg_with_providers(
            r#"{"stream_chunk_timeout_secs": 86400, "timeouts": {"stream_chunk_secs": 900}}"#,
        );
        assert_eq!(
            cfg.resolve_timeouts().stream_chunk,
            std::time::Duration::from_secs(900)
        );
    }

    #[test]
    fn resolve_role_default_returns_provider_entry() {
        let cfg = cfg_with_providers(
            r#"{
                "provider": "deepseek",
                "providers": { "deepseek": { "model": "deepseek-v4-pro" } }
            }"#,
        );
        let (name, entry) = cfg.resolve_role(ConfigRole::Default).unwrap();
        assert_eq!(name, "deepseek");
        assert_eq!(entry.model.as_deref(), Some("deepseek-v4-pro"));
    }

    #[test]
    fn resolve_role_review_falls_back_to_default_provider() {
        // No review_provider set — review should fall back to the
        // active provider's entry.
        let cfg = cfg_with_providers(
            r#"{
                "provider": "deepseek",
                "providers": { "deepseek": { "model": "deepseek-v4-pro" } }
            }"#,
        );
        let (name, entry) = cfg.resolve_role(ConfigRole::Review).unwrap();
        assert_eq!(name, "deepseek");
        assert_eq!(entry.model.as_deref(), Some("deepseek-v4-pro"));
    }

    #[test]
    fn resolve_role_review_uses_explicit_assignment() {
        let cfg = cfg_with_providers(
            r#"{
                "provider": "deepseek",
                "review_provider": "glm",
                "providers": {
                    "deepseek": { "model": "deepseek-v4-pro" },
                    "glm": { "model": "glm-4.6" }
                }
            }"#,
        );
        let (name, entry) = cfg.resolve_role(ConfigRole::Review).unwrap();
        assert_eq!(name, "glm");
        assert_eq!(entry.model.as_deref(), Some("glm-4.6"));
    }

    #[test]
    fn cerebras_bare_builtin_alias_resolves_without_provider_entry() {
        let cfg = cfg_with_providers(r#"{ "provider": "cerebras" }"#);
        let (name, entry) = cfg
            .resolve_role(ConfigRole::Default)
            .expect("bare Cerebras built-in should resolve");

        assert_eq!(name, "cerebras");
        assert!(entry.provider_type.is_none());
        assert!(entry.model.is_none());
    }

    #[test]
    fn requesty_bare_builtin_alias_resolves_without_provider_entry() {
        let cfg = cfg_with_providers(r#"{ "provider": "requesty" }"#);
        let (name, entry) = cfg
            .resolve_role(ConfigRole::Default)
            .expect("bare Requesty built-in should resolve");

        assert_eq!(name, "requesty");
        assert!(entry.provider_type.is_none());
        assert!(entry.model.is_none());
    }

    #[test]
    fn opper_bare_builtin_alias_resolves_without_provider_entry() {
        let cfg = cfg_with_providers(r#"{ "provider": "opper" }"#);
        let (name, entry) = cfg
            .resolve_role(ConfigRole::Default)
            .expect("bare Opper built-in should resolve");

        assert_eq!(name, "opper");
        assert!(entry.provider_type.is_none());
        assert!(entry.model.is_none());
    }

    #[test]
    fn cheaper_inference_bare_builtin_alias_resolves_without_provider_entry() {
        let cfg = cfg_with_providers(r#"{ "provider": "cheaperinference" }"#);
        let (name, entry) = cfg
            .resolve_role(ConfigRole::Default)
            .expect("bare Cheaper Inference built-in should resolve");

        assert_eq!(name, "cheaperinference");
        assert!(entry.provider_type.is_none());
        assert!(entry.model.is_none());
    }

    #[test]
    fn uberllm_bare_builtin_alias_resolves_without_provider_entry() {
        let cfg = cfg_with_providers(r#"{"provider":"uberllm"}"#);
        let (name, entry) = cfg
            .resolve_role(ConfigRole::Default)
            .expect("bare UberLLM built-in should resolve");

        assert_eq!(name, "uberllm");
        assert!(entry.provider_type.is_none());
        assert!(entry.model.is_none());
    }

    #[test]
    fn standard_compute_bare_builtin_alias_resolves_without_provider_entry() {
        let cfg = cfg_with_providers(r#"{"provider":"standardcompute"}"#);
        let (name, entry) = cfg
            .resolve_role(ConfigRole::Default)
            .expect("bare Standard Compute built-in should resolve");

        assert_eq!(name, "standardcompute");
        assert!(entry.provider_type.is_none());
        assert!(entry.model.is_none());
    }

    #[test]
    fn provider_type_of_returns_explicit_value_when_set() {
        let entry = ProviderEntry {
            provider_type: Some("openai".to_string()),
            ..Default::default()
        };
        assert_eq!(Config::provider_type_of("ollama", &entry), "openai");
    }

    #[test]
    fn provider_type_of_falls_back_to_alias_when_unset() {
        let entry = ProviderEntry::default();
        assert_eq!(Config::provider_type_of("deepseek", &entry), "deepseek");
        // Lowercases so `Anthropic` alias still parses as built-in.
        assert_eq!(Config::provider_type_of("Anthropic", &entry), "anthropic");
    }

    #[test]
    fn providers_map_returns_clone() {
        let cfg = cfg_with_providers(
            r#"{
                "providers": { "deepseek": { "model": "x" } }
            }"#,
        );
        let map = cfg.providers_map();
        assert_eq!(map.len(), 1);
        assert!(map.contains_key("deepseek"));
    }

    #[test]
    fn providers_map_empty_when_unset() {
        let cfg = Config::default();
        assert!(cfg.providers_map().is_empty());
    }

    /// New unified shape (matches the target documented in the
    /// refactor): a `providers` map with mixed built-in entries
    /// (just a `model`) and aliased entries (`provider_type` +
    /// `base_url`) parses cleanly and round-trips through
    /// `resolve_role` / `provider_type_of`.
    #[test]
    fn new_shape_with_aliased_ollama_parses() {
        let cfg = cfg_with_providers(
            r#"{
                "provider": "deepseek",
                "providers": {
                    "deepseek": { "model": "deepseek-v4-pro" },
                    "ollama": {
                        "provider_type": "openai",
                        "base_url": "http://127.0.0.1:11434/v1"
                    }
                }
            }"#,
        );
        let (name, entry) = cfg.resolve_role(ConfigRole::Default).unwrap();
        assert_eq!(name, "deepseek");
        assert_eq!(entry.model.as_deref(), Some("deepseek-v4-pro"));
        assert_eq!(Config::provider_type_of("deepseek", &entry), "deepseek");

        let ollama = cfg.providers_map().get("ollama").cloned().unwrap();
        assert_eq!(Config::provider_type_of("ollama", &ollama), "openai");
        assert_eq!(
            ollama.base_url.as_deref(),
            Some("http://127.0.0.1:11434/v1")
        );
    }

    /// `api_key` accepts both snake_case and `apiKey` camelCase. A literal
    /// passes through; a `${VAR}` form expands against the env at call
    /// time.
    #[test]
    fn api_key_literal_passes_through() {
        let cfg = cfg_with_providers(
            r#"{
                "providers": { "glm": { "api_key": "sk-literal" } }
            }"#,
        );
        let entry = cfg.providers_map().get("glm").cloned().unwrap();
        assert_eq!(
            entry.resolved_api_key().and_then(|r| r.ok()),
            Some("sk-literal".to_string())
        );
    }

    #[test]
    fn api_key_camel_case_alias_parses() {
        let cfg = cfg_with_providers(
            r#"{
                "providers": { "glm": { "apiKey": "sk-camel" } }
            }"#,
        );
        let entry = cfg.providers_map().get("glm").cloned().unwrap();
        assert_eq!(entry.api_key.as_deref(), Some("sk-camel"));
    }

    #[test]
    fn api_key_env_interpolation_expands() {
        // SAFETY: tests in this module are inside the same process so
        // setting an env var is racy across threads. Use a uniquely-
        // named var so a concurrent test doesn't observe ours.
        let var = "DIRGE_TEST_API_KEY_EXPAND";
        unsafe { std::env::set_var(var, "sk-from-env") };
        let cfg = cfg_with_providers(&format!(
            r#"{{
                "providers": {{ "glm": {{ "api_key": "${{{var}}}" }} }}
            }}"#
        ));
        let entry = cfg.providers_map().get("glm").cloned().unwrap();
        assert_eq!(
            entry.resolved_api_key().and_then(|r| r.ok()),
            Some("sk-from-env".to_string())
        );
        unsafe { std::env::remove_var(var) };
    }

    #[test]
    fn api_key_env_interpolation_reports_missing_var() {
        let cfg = cfg_with_providers(
            r#"{
                "providers": { "glm": { "api_key": "${DIRGE_TEST_MISSING_VAR_NEVER_SET}" } }
            }"#,
        );
        let entry = cfg.providers_map().get("glm").cloned().unwrap();
        let err = entry.resolved_api_key().unwrap().unwrap_err();
        assert_eq!(err, "DIRGE_TEST_MISSING_VAR_NEVER_SET");
    }

    #[test]
    fn api_key_none_when_unset() {
        let entry = ProviderEntry::default();
        assert!(entry.resolved_api_key().is_none());
    }

    /// `options.temperature` is honored as f64. Other types in the
    /// same slot return None.
    #[test]
    fn options_temperature_f64() {
        let cfg = cfg_with_providers(
            r#"{
                "providers": { "glm": { "options": { "temperature": 0.2 } } }
            }"#,
        );
        let entry = cfg.providers_map().get("glm").cloned().unwrap();
        assert_eq!(entry.options_temperature(), Some(0.2));
    }

    #[test]
    fn options_temperature_missing_or_wrong_shape() {
        let cfg = cfg_with_providers(
            r#"{
                "providers": {
                    "no-options":  {},
                    "wrong-shape": { "options": { "temperature": "hot" } }
                }
            }"#,
        );
        assert_eq!(
            cfg.providers_map()
                .get("no-options")
                .unwrap()
                .options_temperature(),
            None
        );
        assert_eq!(
            cfg.providers_map()
                .get("wrong-shape")
                .unwrap()
                .options_temperature(),
            None
        );
    }

    /// Legacy `model` at top level is detected before deserialization.
    /// `load()` reads from disk so we can't drive it directly here;
    /// we verify the detection predicate the same way `load()` does.
    #[test]
    fn legacy_model_key_detected() {
        let raw: serde_json::Value =
            serde_json::from_str(r#"{"model": "deepseek-v4-pro"}"#).unwrap();
        let obj = raw.as_object().unwrap();
        let legacy = ["custom_providers", "model", "review_model"];
        let found: Vec<&str> = legacy
            .iter()
            .copied()
            .filter(|k| obj.contains_key(*k))
            .collect();
        assert_eq!(found, vec!["model"]);
    }

    #[test]
    fn legacy_custom_providers_key_detected() {
        let raw: serde_json::Value =
            serde_json::from_str(r#"{"custom_providers": {"x": {}}}"#).unwrap();
        let obj = raw.as_object().unwrap();
        let legacy = ["custom_providers", "model", "review_model"];
        let found: Vec<&str> = legacy
            .iter()
            .copied()
            .filter(|k| obj.contains_key(*k))
            .collect();
        assert_eq!(found, vec!["custom_providers"]);
    }
}

#[cfg(test)]
mod config_merge_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merge_overrides_scalar_but_keeps_absent_keys() {
        let mut base = json!({ "provider": "deepseek", "max_tokens": 4096 });
        merge_json(&mut base, json!({ "max_tokens": 8192 }));
        assert_eq!(base["provider"], "deepseek");
        assert_eq!(base["max_tokens"], 8192);
    }

    #[test]
    fn merge_unions_map_values_key_by_key() {
        let mut base = json!({
            "providers": { "deepseek": { "model": "v3" }, "glm": { "model": "glm-4.6" } }
        });
        merge_json(
            &mut base,
            json!({ "providers": { "deepseek": { "model": "v4-pro" } } }),
        );
        assert_eq!(base["providers"]["deepseek"]["model"], "v4-pro");
        assert_eq!(base["providers"]["glm"]["model"], "glm-4.6");
    }

    #[test]
    fn merge_recurses_into_nested_objects() {
        let mut base = json!({ "providers": { "ollama": { "base_url": "x", "model": "qwen" } } });
        merge_json(
            &mut base,
            json!({ "providers": { "ollama": { "model": "llama" } } }),
        );
        assert_eq!(base["providers"]["ollama"]["base_url"], "x");
        assert_eq!(base["providers"]["ollama"]["model"], "llama");
    }

    #[test]
    fn merge_empty_map_overlay_is_a_noop_union() {
        let mut base = json!({ "mcp_servers": { "exa": {} } });
        merge_json(&mut base, json!({ "mcp_servers": {} }));
        assert!(base["mcp_servers"]["exa"].as_object().is_some());
    }
}

#[cfg(test)]
mod config_docs_coverage {
    /// Every configurable key is described in `docs/config.md`.
    ///
    /// A config key nobody can find is a feature nobody has. The struct and the
    /// docs table are two lists with nothing tying them together, and the drift
    /// is invisible from either side — checked at 0.22.0, six top-level keys had
    /// shipped undocumented, `compact_tool_schemas` and the per-provider
    /// `context_window` among them, both introduced by the release that was
    /// meant to advertise them.
    ///
    /// Deliberately dumb: it looks for the key NAME in the doc, so a row that
    /// mentions a key while describing something else satisfies it. That makes
    /// it possible to fool and it still catches the mistake anyone actually
    /// makes — adding a key and forgetting the row.
    const DOCS: &str = include_str!("../../docs/config.md");

    /// Field names that are deliberately absent from the reference table.
    /// Each needs a reason, so "undocumented" stays a decision rather than an
    /// oversight.
    const NOT_IN_THE_TABLE: &[(&str, &str)] = &[];

    fn fields_of(struct_name: &str) -> Vec<String> {
        let src = include_str!("mod.rs");
        let start = src
            .find(&format!("pub struct {struct_name} {{"))
            .unwrap_or_else(|| panic!("{struct_name} not found"));
        let mut depth = 0usize;
        let mut end = start;
        for (i, c) in src[start..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = start + i;
                        break;
                    }
                }
                _ => {}
            }
        }
        src[start..end]
            .lines()
            .filter_map(|l| {
                let l = l.trim();
                let rest = l.strip_prefix("pub ")?;
                let name = rest.split(':').next()?.trim();
                (!name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit()))
                .then(|| name.to_string())
            })
            .collect()
    }

    #[test]
    fn every_config_key_is_documented() {
        let mut missing = Vec::new();
        for field in fields_of("Config") {
            if NOT_IN_THE_TABLE.iter().any(|(f, _)| *f == field) {
                continue;
            }
            if !DOCS.contains(&field) {
                missing.push(field);
            }
        }
        assert!(
            missing.is_empty(),
            "these config keys have no mention in docs/config.md: {missing:?} — \
             document them, or add them to NOT_IN_THE_TABLE with a reason"
        );
    }

    /// The provider entry has its own table, and a provider key can be
    /// "documented" only by coincidence — `context_window` exists as a
    /// top-level key too, so a whole-document search says it is covered while
    /// the provider table has no such row. That is exactly what happened. Scope
    /// the search to the provider table.
    #[test]
    fn every_provider_key_is_in_the_provider_table() {
        let start = DOCS
            .find("Each `providers` entry accepts:")
            .expect("the provider entry section exists");
        let table = &DOCS[start..];
        let end = table.find("\n## ").unwrap_or(table.len());
        let table = &table[..end];

        let mut missing = Vec::new();
        for field in fields_of("ProviderEntry") {
            if !table.contains(&format!("`{field}`")) {
                missing.push(field);
            }
        }
        assert!(
            missing.is_empty(),
            "these provider keys are absent from the provider-entry table in \
             docs/config.md: {missing:?}"
        );
    }
}
