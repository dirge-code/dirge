pub mod adapter;
pub(crate) mod anthropic_http;
pub(crate) mod anthropic_oauth;
pub(crate) mod auth;
mod billing_fallback;
mod build;
pub mod client;
pub(crate) mod codex_http;
pub(crate) mod compressing_http;
mod dispatch;
pub(crate) mod kimi_http;
pub(crate) mod rate_limit_gate;
/// The one bearer-that-renews-itself used by the Anthropic, Kimi and
/// ChatGPT/Codex transports.
pub(crate) mod refreshable_token;
mod resolve;
mod route;
mod run;
mod spawn;
/// The one hard allow-list filter over a `LoopTool` registry. Re-exported so
/// the rooted worktree-writer registry applies the SAME cap the shared-checkout
/// fork does — two dispatch paths agreeing on what a tool name means is the
/// whole point (dirge-fwjw).
pub(crate) use spawn::filter_loop_tools;
mod stream_dispatch;
pub mod summarize;
pub mod wire;

pub use self::spawn::Prompt;
pub use build::*;
pub use dispatch::*;
pub use resolve::*;
pub use route::*;

/// Process-global handle to the most recently built interactive agent.
/// Tooled subagents (`TaskTool` tooled branch) fork a filtered runner off
/// this via `spawn_subagent_runner`. Set at the tail of `build_agent` (every
/// rebuild path — `/agent`, `/model`, `/cd`, compaction — routes through it,
/// so the handle tracks the live agent). `None` on headless / test paths;
/// the tooled branch reports the feature unavailable there. Tool-less
/// subagents (the default) never read it.
static CURRENT_AGENT: std::sync::Mutex<Option<std::sync::Arc<AnyAgent>>> =
    std::sync::Mutex::new(None);

/// Publish the live agent for tooled-subagent forking. Called by `build_agent`.
pub fn set_current_agent(a: std::sync::Arc<AnyAgent>) {
    *CURRENT_AGENT.lock_ignore_poison() = Some(a);
}

/// Snapshot of the live agent, if one has been built. `None` on headless /
/// test paths — the tooled subagent branch surfaces a clear error there.
pub fn current_agent() -> Option<std::sync::Arc<AnyAgent>> {
    CURRENT_AGENT.lock_ignore_poison().clone()
}

/// Publish `agent` after its tool set changed in place: as the agent
/// tooled subagents fork from and, with plugins, as the tool set
/// `call-tool` reaches.
pub fn publish_live_agent(agent: &AnyAgent) {
    set_current_agent(std::sync::Arc::new(agent.clone()));
    #[cfg(feature = "plugin")]
    crate::plugin::tool_bridge::publish_registry(agent.loop_tools());
}

#[allow(unused_imports)]
use crate::sync_util::LockExt;
use rig::providers::{anthropic, chatgpt, gemini, ollama, openai, openrouter};

use crate::agent::tools::ToolCache;

#[derive(Clone)]
pub struct AnyAgent {
    inner: AnyAgentInner,
    cache: ToolCache,
    /// Per-chunk read timeout resolved at build_agent time from
    /// config (custom_providers.<n>.stream_chunk_timeout_secs >
    /// providers.<n>.stream_chunk_timeout_secs > top-level
    /// stream_chunk_timeout_secs > 300s default). Carried on the
    /// agent so spawn_runner / run_print don't need to thread it
    /// through every call site.
    chunk_timeout: std::time::Duration,
    /// Phase 4.5h-6: LoopTool registry the new agent_loop path
    /// dispatches against. Built once at `build_agent` time via
    /// `agent::builder::build_loop_tools`. `Vec<Arc<...>>` is
    /// clone-cheap (Arc bump).
    loop_tools: Vec<std::sync::Arc<dyn crate::agent::agent_loop::LoopTool>>,
    /// Phase 4.5h-6: system prompt for the new loop path.
    /// Returned by `build_agent_inner`, which assembles it. It used to be
    /// read back off the rig `Agent`, but rig 0.41 made that field private.
    preamble: String,
    /// Model identifier — the same string the user passed via
    /// `--model` or pulled from config. Carried so `spawn_runner`
    /// can forward it into `LoopSpawnConfig::model_name` for the
    /// `tool_input_repair` telemetry's `(model, tool, repair_kind)`
    /// triple. `String::new()` is acceptable — telemetry falls back
    /// to `"unknown"` when the field is empty.
    model_name: String,
    /// Phase-3: dynamic-tool-search opt-in. Resolved from
    /// `config.dynamic_tool_search` at `build_agent` time.
    /// When `true`, `spawn_runner` wires the shared
    /// `tool_def_filter` Arc into both the stream factory (for
    /// per-turn filtering) and (already) into the
    /// `ToolSearchTool` instance in `loop_tools`. Default
    /// `false` — the untouched-by-this-feature path.
    dynamic_tool_search: bool,
    /// dirge-e31n.2: per-turn context envelope opt-in. Resolved from
    /// `config.turn_envelope` at `build_agent` time and forwarded to
    /// `LoopSpawnConfig.turn_envelope` by `spawn_runner`. Must travel this
    /// whole chain: the builder reads the config to decide whether to OMIT
    /// the session facts from the preamble, and the loop reads it to decide
    /// whether to EMIT them per turn. A flag that reached only one of the two
    /// would drop the facts entirely.
    turn_envelope: bool,
    /// dirge-e31n.6: prompt-recitation detector mode; travels the same chain.
    prompt_leak_detect: crate::agent::agent_loop::types::GateMode,
    /// Phase-3: per-session loaded-tool set. Allocated by
    /// `build_agent` when `dynamic_tool_search` is on, and
    /// shared with the `ToolSearchTool` instance registered in
    /// `loop_tools`. `spawn_runner` forwards this Arc to the
    /// stream factory so the filter sees the same set the tool
    /// mutates. `None` when the feature is off.
    tool_def_filter: Option<std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>>,
    /// dirge-tpx6: the live `tool_search` registry — the SAME Arc held by
    /// the `ToolSearchTool` in `loop_tools`. `extend_loop_tools` appends
    /// background-injected MCP tools' meta here so they stay search-gated
    /// (discoverable via `tool_search`, hidden until requested) rather
    /// than always-visible. `None` when dynamic_tool_search is off. Only
    /// read on the MCP-injection path.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    tool_search_registry:
        Option<std::sync::Arc<std::sync::Mutex<Vec<crate::agent::tools::tool_search::ToolMeta>>>>,
    /// Phase 4 part 1: alternate stream function for dual-client
    /// escalation. Constructed at `build_agent` time when
    /// `ConfigRole::Escalation` resolves to a DIFFERENT provider
    /// than `ConfigRole::Default`. `None` keeps the legacy single-
    /// provider behaviour byte-for-byte identical.
    escalation_stream_fn: Option<crate::agent::agent_loop::StreamFn>,
    /// Phase 4 part 1: provider alias for the escalation route.
    /// Forwarded to `LoopConfig.escalation_provider_name` so the
    /// UI's `EscalationActivated` line can show the user which
    /// provider is taking over. `None` when escalation is off.
    escalation_provider_name: Option<String>,
    /// F6 tier 3: bounded LLM critic callback, built at `build_agent`
    /// time when `ConfigRole::Critic` resolves (i.e. `critic_provider`
    /// is configured). Forwarded to `LoopConfig.critic_fn`. `None` = off.
    critic_fn: Option<crate::agent::agent_loop::critic::CriticFn>,
    /// Diff-aware code reviewer judge (dirge-iyf5). Built at `build_agent`
    /// time from the same critic provider as `critic_fn` but baking
    /// `code_review::REVIEW_PREAMBLE`; forwarded to
    /// `LoopConfig.code_review_fn`. `None` = off.
    code_review_fn: Option<crate::agent::agent_loop::critic::CriticFn>,
    /// How the armed reviewer engages at finalization when
    /// `code_review_fn` is `Some`. Resolved in `build_agent` (prompt
    /// `code_review` front-matter wins over `Config::code_review`) and
    /// forwarded to `LoopConfig.code_review_mode`. Defaults to `Advisory`.
    code_review_mode: crate::agent::agent_loop::types::CodeReviewMode,
    /// How the open-issues finalization gate engages. Resolved in
    /// `build_agent` from `Config::resolve_open_issues_gate_mode`;
    /// forwarded to `LoopConfig.open_issues_gate_mode`. Defaults to `Off`
    /// (opt-in — nagging is intrusive).
    open_issues_gate_mode: crate::agent::agent_loop::types::GateMode,
    /// Set by `build_agent` from `Config::resolve_verification_tiers_mode`;
    /// forwarded to `LoopConfig.verification_tiers_mode`. Defaults to `Off`
    /// (dirge-uw2l.2).
    verification_tiers_mode: crate::agent::agent_loop::types::GateMode,
    /// dirge-69oe.4: forwarded to `LoopConfig.skill_anchor_interval`.
    skill_anchor_interval: u32,
    /// dirge-w2de: the project's real gate command (`verification_command`
    /// config). Forwarded to `LoopConfig.verifier` at spawn so the gate
    /// only reports a full green after THIS command passed. `None` keeps
    /// the verifier byte-identical to before.
    verification_command: Option<String>,
    /// Set by `build_agent` from `Config::resolve_safe_state_abort_mode`;
    /// forwarded to `LoopConfig.safe_state_abort_mode`. Defaults to `Off`
    /// (dirge-uw2l.4; the rung is opt-in and off is byte-identical).
    safe_state_abort_mode: crate::agent::agent_loop::types::SafeStateMode,
    /// Set by `build_agent` from `Config::resolve_publish_guard_mode`;
    /// forwarded to `LoopConfig.publish_guard_mode`. Defaults to `Off`
    /// (dirge-1elu.1; the guard is opt-in and off is byte-identical).
    publish_guard_mode: crate::agent::agent_loop::types::GateMode,
    /// Set by `build_agent` from `Config::resolve_claim_gate_mode`;
    /// forwarded to `LoopConfig.claim_gate_mode`. This struct's own
    /// unconfigured value is `Off`, but `build_agent` always overwrites it
    /// from resolved config, which defaults to `Advisory` (dirge-lavc) —
    /// so a real session runs with the gate armed at one nudge per run.
    claim_gate_mode: crate::agent::agent_loop::types::GateMode,
    /// Set by `build_agent` from `Config::resolve_completeness_gate_mode`;
    /// forwarded to `LoopConfig.completeness_gate_mode`. Same shape as
    /// `claim_gate_mode`: `Off` here, `Advisory` once real config resolves
    /// (dirge-2m68).
    completeness_gate_mode: crate::agent::agent_loop::types::GateMode,
    /// Set by `build_agent` from `Config::resolve_source_gate_mode`;
    /// forwarded to `LoopConfig.source_gate_mode`. Defaults to `Off`
    /// (dirge-lavc GAP 1 — the gate scans the diff for sourcing claims and
    /// must be an explicit opt-in until it has real-world mileage).
    source_gate_mode: crate::agent::agent_loop::types::GateMode,
    /// Active session id forwarded to `LoopConfig.session_id` for the
    /// open-issues gate and session-scoped tools. `None` in sub-runners.
    session_id: Option<String>,
    /// Goal gate's judge callback. Built at `build_agent` time from the
    /// same critic provider as `critic_fn` but baking its own
    /// `GOAL_PREAMBLE`; forwarded to `LoopConfig.goal_fn`. `None` = off.
    goal_fn: Option<crate::agent::agent_loop::critic::CriticFn>,
    /// dirge-5mtx.3: classify judge. Built at `build_agent` time from the
    /// same critic provider/client as `critic_fn`/`goal_fn`, but under
    /// `CLASSIFY_PREAMBLE` and a constrained prompt; forwarded to
    /// `LoopConfig.classify_fn`. `None` = off (default; no consumer yet —
    /// dirge-5mtx.4 is the first caller).
    #[allow(dead_code)]
    classify_fn: Option<crate::agent::agent_loop::critic::ClassifyFn>,
    /// Goal gate: optional natural-language stop condition for autonomous
    /// runs (`--goal`). Forwarded to `LoopConfig.goal`; active only when a
    /// `goal_fn` (the judge) is also present. `None` = off (default).
    goal: Option<String>,
    /// dirge-008x: in-loop LLM compaction summarizer. Built at
    /// `build_agent` time from the main model and forwarded to
    /// `LoopSpawnConfig.summarize_fn`, so the proactive folds in
    /// `run_agent_loop` actually call a model instead of degrading to a
    /// prune-only pass. `None` only in test agents built without it. (A
    /// dedicated `summarization_provider` route is dirge-nw25.)
    summarize_fn: Option<crate::agent::compression::SummarizeFn>,
    /// Phase 4 part 2: optional context-depth reminder threshold.
    /// Forwarded to `spawn_runner`, which constructs a fresh
    /// `FileTouchTracker` for each session because the tracker is
    /// per-prompt (`active_task` is the initial prompt).
    context_depth_reminder_threshold: Option<usize>,
    /// Set by `build_agent` from `Config::progress_stall_threshold`;
    /// forwarded to the loop's progress monitor. `None` = off.
    progress_stall_threshold: Option<usize>,
    /// dirge-t5dh: barren boundaries before the exploration-prologue
    /// checkpoint. `None` uses [`crate::agent::agent_loop::progress::DEFAULT_PROLOGUE_CAP`].
    progress_prologue_cap: Option<usize>,
    /// dirge-nqr: hard cap on assistant turns per run. Set via
    /// `with_max_turns`. Forwarded to `LoopSpawnConfig.max_turns`
    /// at spawn time. `None` = unlimited (legacy).
    max_turns: Option<usize>,
    /// Default reasoning effort for this agent's model, resolved at
    /// `build_agent` time from the per-provider `effort` config (see
    /// `ProviderEntry::resolved_effort`) and overridable live by the
    /// `/effort` command via [`with_reasoning`]. Forwarded to
    /// `LoopSpawnConfig.reasoning` and seeded into `LoopConfig.reasoning`
    /// at spawn time — the field the stream builder reads per turn to
    /// shape the provider request. `None` leaves reasoning at the loop's
    /// own default (`Off`).
    ///
    /// [`with_reasoning`]: AnyAgent::with_reasoning
    reasoning: Option<crate::agent::agent_loop::types::ThinkingLevel>,
    /// GH #816: `max_tokens` to pin on non-reasoning requests. Set by
    /// `build_agent` via [`with_max_tokens`]: the user's explicitly
    /// configured cap (CLI `--max-tokens` > config `max_tokens`), or
    /// dirge's default only when rig has no per-model default for this
    /// Anthropic model id. Forwarded to `LoopSpawnConfig.max_tokens` at
    /// spawn time; the stream builder applies it to non-reasoning requests
    /// on providers that require the field (Anthropic), and a reasoning
    /// turn's budget ceiling wins over it. `None` (unconfigured on a
    /// rig-recognised id, non-Anthropic backends, test agents) leaves
    /// requests unset so rig's own per-model default keeps applying.
    ///
    /// [`with_max_tokens`]: AnyAgent::with_max_tokens
    max_tokens: Option<u64>,
    /// dirge-z73i: alternate stream_fn for the background-review
    /// path. Built at `build_agent` time when `ConfigRole::Review`
    /// resolves to a different provider than `ConfigRole::Default`.
    /// `None` falls back to the main agent's stream_fn (legacy
    /// behavior; matches the original `spawn_review_runner`).
    review_stream_fn: Option<crate::agent::agent_loop::StreamFn>,
    /// dirge-z73i: provider alias for the review route, surfaced in
    /// the review runner's `LoopConfig.provider_name` so telemetry
    /// records the right backend.
    review_provider_name: Option<String>,
    /// dirge-z73i: model identifier for the review route, surfaced
    /// in the review runner's `LoopConfig.model_name`.
    review_model_name: Option<String>,
    /// dirge-9tfq: per-session background-task store, forwarded into
    /// `LoopSpawnConfig.bg_store` at spawn time so the loop's
    /// `get_followup_messages` hook surfaces subagent completions
    /// without needing the user to re-prompt. `None` when no store
    /// was supplied (tests, `--no-tools`); the followup path stays
    /// disabled in that case (legacy behaviour byte-identical).
    bg_store: Option<crate::agent::tools::background::BackgroundStore>,
    /// dirge-7tvq: memory provider held alongside the agent so
    /// session-lifecycle hooks (`on_session_end`, `on_pre_compress`)
    /// can dispatch through the trait. `None` when no provider was
    /// built (test agents, --no-tools, build failure). The provider
    /// is shared with `MemoryTool` via `Arc` — same instance.
    memory_provider: Option<std::sync::Arc<dyn crate::extras::memory_provider::MemoryProvider>>,
    /// Optional OpenAI API-key model used only after native OpenAI/Codex OAuth
    /// reports subscription quota/model-access exhaustion and the user confirms
    /// switching this request to API-key billing.
    openai_api_key_fallback_model: Option<AnyModel>,
    api_billing_ask_tx: Option<crate::permission::ask::AskSender>,
    /// Where a command hook's `PreToolUse` "ask" is put to the user; see
    /// [`Self::with_hook_ask_tx`].
    hook_ask_tx: Option<crate::permission::ask::AskSender>,
    /// dirge-ygm3: a memory tool with the background-review actions
    /// (`mark`/`supersede`) enabled, kept OUT of `loop_tools` so the
    /// interactive agent never sees them. The review runner swaps this in
    /// place of the main memory tool. `None` when no store loaded.
    review_memory_tool: Option<std::sync::Arc<dyn crate::agent::agent_loop::LoopTool>>,
    /// Names of the MCP tools present in `loop_tools` (#701). Populated at
    /// `build_agent` time from `build_loop_tools` and extended by
    /// `extend_loop_tools` when servers connect in the background. A tooled
    /// subagent's `subagent_mcp` selection is resolved against this set at
    /// fork time (`spawn_subagent_runner`), so it can only grant genuine MCP
    /// tools — never a built-in past the tier cap. Empty on non-mcp builds.
    mcp_tool_names: std::collections::HashSet<String>,
}

#[derive(Clone)]
/// The per-provider completion model behind an [`AnyAgent`].
///
/// This holds the MODEL, not a rig `Agent`. Dirge drives its own agent
/// loop (`agent_loop`) and only ever needed the rig `Agent` here to read
/// the model back out of it; rig 0.41 made `Agent::model` private, and
/// the wrapper was carrying no other weight — request shaping, tool
/// dispatch and reasoning params are all applied by dirge's own loop.
pub(crate) enum AnyAgentInner {
    OpenRouter(
        openrouter::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
    OpenAI(
        openai::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
    ChatGptOpenAI(
        openai::responses_api::ResponsesCompletionModel<
            compressing_http::CompressingHttpClient<codex_http::CodexHttpClient>,
        >,
    ),
    OpenAICodex(chatgpt::ResponsesCompletionModel),
    Anthropic(
        anthropic::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
    AnthropicOauth(
        anthropic::completion::CompletionModel<
            compressing_http::CompressingHttpClient<anthropic_http::AnthropicHttpClient>,
        >,
    ),
    Gemini(
        gemini::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
    DeepSeek(
        openai::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
    Glm(
        openai::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
    Cerebras(
        openai::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
    OpenCode(
        openai::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
    Kimi(
        openai::completion::CompletionModel<
            compressing_http::CompressingHttpClient<kimi_http::KimiHttpClient>,
        >,
    ),
    Ollama(ollama::CompletionModel<compressing_http::CompressingHttpClient<reqwest::Client>>),
    Requesty(
        openai::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
    Opper(
        openai::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
    CheaperInference(
        openai::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
    UberLlm(
        openai::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
    StandardCompute(
        openai::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
    Custom(
        openai::completion::CompletionModel<
            compressing_http::CompressingHttpClient<reqwest::Client>,
        >,
    ),
}

impl AnyAgent {
    /// Fingerprint of the assembled system prompt this agent runs under
    /// (dirge-wxyw). Stamped on the session so a later diagnosis can tell
    /// whether two sessions ran the same instructions — the version alone
    /// cannot, since the preamble varies within a version by prompt mode,
    /// AGENTS.md, skills, memory and model-family steering.
    pub fn preamble_digest(&self) -> String {
        crate::agent::prompt::preamble_digest(&self.preamble)
    }

    pub fn new(
        inner: AnyAgentInner,
        cache: ToolCache,
        chunk_timeout: std::time::Duration,
        loop_tools: Vec<std::sync::Arc<dyn crate::agent::agent_loop::LoopTool>>,
        preamble: String,
        model_name: String,
    ) -> Self {
        AnyAgent {
            inner,
            cache,
            chunk_timeout,
            loop_tools,
            preamble,
            model_name,
            dynamic_tool_search: false,
            turn_envelope: false,
            prompt_leak_detect: crate::agent::agent_loop::types::GateMode::Off,
            tool_def_filter: None,
            tool_search_registry: None,
            escalation_stream_fn: None,
            escalation_provider_name: None,
            critic_fn: None,
            code_review_fn: None,
            code_review_mode: crate::agent::agent_loop::types::CodeReviewMode::default(),
            open_issues_gate_mode: crate::agent::agent_loop::types::GateMode::Off,
            verification_tiers_mode: crate::agent::agent_loop::types::GateMode::Off,
            skill_anchor_interval: 0,
            verification_command: None,
            safe_state_abort_mode: crate::agent::agent_loop::types::SafeStateMode::Off,
            publish_guard_mode: crate::agent::agent_loop::types::GateMode::Off,
            claim_gate_mode: crate::agent::agent_loop::types::GateMode::Off,
            completeness_gate_mode: crate::agent::agent_loop::types::GateMode::Off,
            source_gate_mode: crate::agent::agent_loop::types::GateMode::Off,
            session_id: None,
            goal_fn: None,
            goal: None,
            classify_fn: None,
            summarize_fn: None,
            context_depth_reminder_threshold: None,
            progress_stall_threshold: None,
            progress_prologue_cap: None,
            max_turns: None,
            reasoning: None,
            max_tokens: None,
            review_stream_fn: None,
            review_provider_name: None,
            review_model_name: None,
            bg_store: None,
            memory_provider: None,
            openai_api_key_fallback_model: None,
            api_billing_ask_tx: None,
            hook_ask_tx: None,
            review_memory_tool: None,
            mcp_tool_names: std::collections::HashSet::new(),
        }
    }

    /// Record the MCP tool names present in `loop_tools` (#701). Called by
    /// `build_agent` with the names `build_loop_tools` collected, so a tooled
    /// subagent's `subagent_mcp` selection can be validated against real MCP
    /// tools at fork time.
    pub fn with_mcp_tool_names(mut self, names: impl IntoIterator<Item = String>) -> Self {
        self.mcp_tool_names = names.into_iter().collect();
        self
    }

    /// dirge-ygm3: attach the review-enabled memory tool (see the field doc).
    pub fn with_review_memory_tool(
        mut self,
        tool: std::sync::Arc<dyn crate::agent::agent_loop::LoopTool>,
    ) -> Self {
        self.review_memory_tool = Some(tool);
        self
    }

    /// dirge-x949: append tools to the live loop registry. Background
    /// MCP loading uses this to inject server tools after the agent was
    /// built (and the UI drawn) without them — the next
    /// `clone().spawn_runner` forwards the grown registry to the loop
    /// dispatch and the request's tool-definition list. Cheap: each
    /// entry is an `Arc` bump.
    ///
    /// dirge-ffwa/tpx6: when `dynamic_tool_search` is on, the request only
    /// ships tool defs whose names are in the shared loaded-set, and the
    /// model discovers the rest via `tool_search` over a registry snapshot
    /// taken at BUILD time — before MCP connected. A late-injected tool is
    /// in neither place, so it would be both undiscoverable and filtered
    /// out of every request (uncallable). Fix: append its meta to the live
    /// `tool_search` registry so the model can DISCOVER it via
    /// `tool_search` (and `tool_search` then marks it loaded on demand) —
    /// keeping it search-gated, exactly like a build-time MCP tool, rather
    /// than force-loading it into every request. No-op when
    /// dynamic_tool_search is off (registry is `None`).
    #[cfg(feature = "mcp")]
    pub fn extend_loop_tools(
        &mut self,
        more: Vec<std::sync::Arc<dyn crate::agent::agent_loop::LoopTool>>,
    ) {
        if let Some(registry) = &self.tool_search_registry {
            let mut reg = registry.lock_ignore_poison();
            for t in &more {
                reg.push(crate::agent::tools::tool_search::meta_from_loop_tool(
                    t.as_ref(),
                ));
            }
        }
        // #701: this path only ever carries MCP tools (background MCP load),
        // so their names join the MCP-tool set a subagent's `subagent_mcp`
        // selection resolves against.
        for t in &more {
            self.mcp_tool_names.insert(t.name().to_string());
        }
        self.loop_tools.extend(more);
    }

    /// Drop every live tool whose [`LoopTool::source`] is `source`, pruning
    /// them from the `tool_search` registry too. Returns the names dropped.
    /// Not feature-gated: any runtime contributor (the addon host today)
    /// uses it. The next `spawn_runner` sees the smaller set.
    ///
    /// [`LoopTool::source`]: crate::agent::agent_loop::LoopTool::source
    #[cfg_attr(not(feature = "addons"), allow(dead_code))]
    pub fn remove_loop_tools_by_source(&mut self, source: &str) -> Vec<String> {
        let (gone, kept): (Vec<_>, Vec<_>) = self
            .loop_tools
            .drain(..)
            .partition(|t| t.source() == Some(source));
        self.loop_tools = kept;
        let names: Vec<String> = gone.iter().map(|t| t.name().to_string()).collect();
        if let Some(registry) = &self.tool_search_registry {
            let still_live: std::collections::HashSet<&str> =
                self.loop_tools.iter().map(|t| t.name()).collect();
            registry
                .lock_ignore_poison()
                .retain(|m| still_live.contains(m.name.as_str()) || !names.contains(&m.name));
        }
        names
    }

    /// Replace `source`'s live tools with `tools`. A tool is skipped when a
    /// built-in compiled into this build reserves its name (whether or not
    /// this agent carries that built-in) or another source already uses it,
    /// so a runtime contributor can never shadow built-ins, plugins or MCP
    /// tools. The same rule filters addon tools when the agent is built.
    /// When dynamic tool search is on, the new tools join the `tool_search`
    /// registry and stay search-gated like any other. Returns the names
    /// installed.
    #[cfg_attr(not(feature = "addons"), allow(dead_code))]
    pub fn upsert_loop_tools(
        &mut self,
        source: &str,
        tools: Vec<std::sync::Arc<dyn crate::agent::agent_loop::LoopTool>>,
    ) -> Vec<String> {
        self.remove_loop_tools_by_source(source);
        let mut taken: std::collections::HashSet<String> = self
            .loop_tools
            .iter()
            .map(|t| t.name().to_string())
            .collect();
        let fresh: Vec<_> = tools
            .into_iter()
            .filter(|t| {
                !crate::agent::tools::reserves_builtin_name(t.name())
                    && taken.insert(t.name().to_string())
            })
            .collect();
        if let Some(registry) = &self.tool_search_registry {
            let mut reg = registry.lock_ignore_poison();
            for t in &fresh {
                reg.push(crate::agent::tools::tool_search::meta_from_loop_tool(
                    t.as_ref(),
                ));
            }
        }
        let names = fresh.iter().map(|t| t.name().to_string()).collect();
        self.loop_tools.extend(fresh);
        names
    }

    /// dirge-7tvq: install the `MemoryProvider` used for this session
    /// so lifecycle hooks (`on_session_end`, `on_pre_compress`) can
    /// dispatch through the trait. Called by `build_agent` once the
    /// provider has been constructed. Idempotent — repeated calls
    /// replace the held Arc.
    pub fn with_memory_provider(
        mut self,
        provider: std::sync::Arc<dyn crate::extras::memory_provider::MemoryProvider>,
    ) -> Self {
        self.memory_provider = Some(provider);
        self
    }

    /// dirge-7tvq: accessor for the held memory provider. Used by
    /// lifecycle call sites (session swap, compaction) to fire the
    /// trait hooks. Returns `None` for test agents and `--no-tools`
    /// runs where no provider was constructed.
    pub fn memory_provider(
        &self,
    ) -> Option<&std::sync::Arc<dyn crate::extras::memory_provider::MemoryProvider>> {
        self.memory_provider.as_ref()
    }

    /// The diff-aware code reviewer judge (dirge-iyf5), if a
    /// `critic_provider` was configured. Used by the `/code-review` slash
    /// command to run an on-demand review; `None` = reviewer not wired.
    pub fn code_review_fn(&self) -> Option<&crate::agent::agent_loop::critic::CriticFn> {
        self.code_review_fn.as_ref()
    }

    /// dirge-9tfq: install the per-session background-task store so
    /// `spawn_runner` can wire the subagent-completion follow-up
    /// hook into the agent loop. Called by `build_agent` whenever a
    /// `BackgroundStore` was provided (production interactive paths;
    /// not test / `--no-tools`). Idempotent — repeated calls replace
    /// the stored handle but keep the Arc-internal state in the
    /// shared store unchanged.
    pub fn with_bg_store(
        mut self,
        store: crate::agent::tools::background::BackgroundStore,
    ) -> Self {
        self.bg_store = Some(store);
        self
    }

    pub(crate) fn with_openai_api_key_billing_fallback(
        mut self,
        model: AnyModel,
        ask_tx: Option<crate::permission::ask::AskSender>,
    ) -> Self {
        self.openai_api_key_fallback_model = Some(model);
        self.api_billing_ask_tx = ask_tx;
        self
    }

    /// The permission prompt a command hook's `PreToolUse` "ask" is put
    /// to. `None` (headless, tests) makes such an ask refuse the call.
    pub(crate) fn with_hook_ask_tx(
        mut self,
        ask_tx: Option<crate::permission::ask::AskSender>,
    ) -> Self {
        self.hook_ask_tx = ask_tx;
        self
    }

    /// dirge-z73i: install a dedicated stream_fn for the
    /// background-review path. Called from `build_agent` only when
    /// `ConfigRole::Review` resolves to a different alias than
    /// `ConfigRole::Default`. `spawn_review_runner` picks this up
    /// and routes review work through the alternate provider/model.
    pub fn with_review_route(
        mut self,
        stream_fn: crate::agent::agent_loop::StreamFn,
        provider_name: String,
        model_name: String,
    ) -> Self {
        self.review_stream_fn = Some(stream_fn);
        self.review_provider_name = Some(provider_name);
        self.review_model_name = Some(model_name);
        self
    }

    /// dirge-nqr: install the per-run assistant-turn cap. `None`
    /// clears any previous cap (unlimited). Forwarded to
    /// `LoopSpawnConfig.max_turns` at spawn time.
    pub fn with_max_turns(mut self, max_turns: Option<usize>) -> Self {
        self.max_turns = max_turns;
        self
    }

    /// GH #816: install the per-request output cap for non-reasoning
    /// Anthropic turns. `build_agent` passes the user's explicitly
    /// configured `max_tokens` (CLI > config), or dirge's default only when
    /// [`anthropic_needs_max_tokens_fallback`] says rig has no per-model
    /// default of its own. Forwarded to `LoopSpawnConfig.max_tokens` at
    /// spawn time. `None` leaves requests unset so rig's own per-model
    /// default keeps applying.
    ///
    /// [`anthropic_needs_max_tokens_fallback`]: AnyAgent::anthropic_needs_max_tokens_fallback
    pub fn with_max_tokens(mut self, max_tokens: Option<u64>) -> Self {
        self.max_tokens = max_tokens;
        self
    }

    /// Whether dirge must invent a `max_tokens` for this agent's requests
    /// because rig itself has none (GH #816). True only for the Anthropic
    /// variants whose model id is outside rig's per-model default table
    /// (`default_max_tokens_for_model` — every Claude 5 id as of rig 0.41):
    /// those requests hard-error before the HTTP call unless a value is
    /// pinned. For a recognised id rig fills its own, larger per-model
    /// default (64k/128k), which an invented fallback must never silently
    /// undercut; and non-Anthropic backends accept an absent `max_tokens`,
    /// so they never need one invented. Reading rig's resolved
    /// `default_max_tokens` off the model keeps this exact without
    /// duplicating rig's model-prefix list, which would drift.
    pub(crate) fn anthropic_needs_max_tokens_fallback(&self) -> bool {
        match &self.inner {
            AnyAgentInner::Anthropic(model) => model.default_max_tokens.is_none(),
            AnyAgentInner::AnthropicOauth(model) => model.default_max_tokens.is_none(),
            _ => false,
        }
    }

    /// Install / replace the agent's default reasoning effort. `None`
    /// clears an override (falls back to the loop default). `/effort`
    /// calls this live; `build_agent` calls it to seed from the
    /// per-provider `effort` config. Forwarded to
    /// `LoopSpawnConfig.reasoning` at spawn time.
    pub fn with_reasoning(
        mut self,
        level: Option<crate::agent::agent_loop::types::ThinkingLevel>,
    ) -> Self {
        self.reasoning = level;
        self
    }

    /// In-place variant of [`with_reasoning`] for callers holding a
    /// `&mut AnyAgent` (e.g. `/effort`, `rebuild_agent_parts`) that can't
    /// move the agent out (`AnyAgent` is not `Default`).
    pub fn set_reasoning(&mut self, level: Option<crate::agent::agent_loop::types::ThinkingLevel>) {
        self.reasoning = level;
    }

    /// The agent's current default reasoning effort, if any. `/effort`
    /// (no args) reads this to report the active level.
    pub fn reasoning(&self) -> Option<crate::agent::agent_loop::types::ThinkingLevel> {
        self.reasoning
    }

    /// Phase 4 part 1: wire the dual-client escalation route.
    /// Called by `build_agent` only when `ConfigRole::Escalation`
    /// resolves to a different provider than `ConfigRole::Default`.
    /// Pass both the StreamFn and the provider alias so
    /// `spawn_runner` can plumb them through to `LoopSpawnConfig`.
    pub fn with_escalation(
        mut self,
        stream_fn: crate::agent::agent_loop::StreamFn,
        provider_name: String,
    ) -> Self {
        self.escalation_stream_fn = Some(stream_fn);
        self.escalation_provider_name = Some(provider_name);
        self
    }

    /// F6 tier 3: attach the bounded LLM critic. Called by `build_agent`
    /// only when `ConfigRole::Critic` resolves (`critic_provider` set).
    pub fn with_critic(mut self, critic_fn: crate::agent::agent_loop::critic::CriticFn) -> Self {
        self.critic_fn = Some(critic_fn);
        self
    }

    /// Attach the diff-aware code reviewer judge (dirge-iyf5). Built from
    /// the same critic provider as the critic but baking
    /// `code_review::REVIEW_PREAMBLE`.
    pub fn with_code_review_fn(
        mut self,
        code_review_fn: crate::agent::agent_loop::critic::CriticFn,
    ) -> Self {
        self.code_review_fn = Some(code_review_fn);
        self
    }

    /// dirge-iyf5: set how the armed diff-aware reviewer engages at
    /// finalization (`Off` would skip arming it entirely — prefer leaving
    /// `code_review_fn` unset for that). Only meaningful once
    /// [`with_code_review_fn`](Self::with_code_review_fn) arms the judge.
    pub fn with_code_review_mode(
        mut self,
        code_review_mode: crate::agent::agent_loop::types::CodeReviewMode,
    ) -> Self {
        self.code_review_mode = code_review_mode;
        self
    }

    /// dirge-ksjl: set the open-issues finalization gate mode.
    pub fn with_open_issues_gate_mode(
        mut self,
        mode: crate::agent::agent_loop::types::GateMode,
    ) -> Self {
        self.open_issues_gate_mode = mode;
        self
    }

    pub fn with_verification_tiers_mode(
        mut self,
        mode: crate::agent::agent_loop::types::GateMode,
    ) -> Self {
        self.verification_tiers_mode = mode;
        self
    }

    /// dirge-69oe.4: how often to restate loaded skills' anchors, in turn
    /// boundaries. 0 is off.
    pub fn with_skill_anchor_interval(mut self, interval: u32) -> Self {
        self.skill_anchor_interval = interval;
        self
    }

    /// dirge-w2de: set the project gate command (config
    /// `verification_command`).
    pub fn with_verification_command(mut self, command: Option<String>) -> Self {
        self.verification_command = command;
        self
    }

    /// dirge-1elu.1: set the publish-state guard mode.
    pub fn with_publish_guard_mode(
        mut self,
        mode: crate::agent::agent_loop::types::GateMode,
    ) -> Self {
        self.publish_guard_mode = mode;
        self
    }

    /// dirge-d0e5.2: set the claim gate mode.
    pub fn with_claim_gate_mode(mut self, mode: crate::agent::agent_loop::types::GateMode) -> Self {
        self.claim_gate_mode = mode;
        self
    }

    /// dirge-2m68: set the deterministic completeness gate mode.
    pub fn with_completeness_gate_mode(
        mut self,
        mode: crate::agent::agent_loop::types::GateMode,
    ) -> Self {
        self.completeness_gate_mode = mode;
        self
    }

    /// dirge-lavc GAP 1: set the artifact-scope sourcing gate mode.
    pub fn with_source_gate_mode(
        mut self,
        mode: crate::agent::agent_loop::types::GateMode,
    ) -> Self {
        self.source_gate_mode = mode;
        self
    }

    /// dirge-uw2l.4: set the safe-state abort rung mode.
    pub fn with_safe_state_abort_mode(
        mut self,
        mode: crate::agent::agent_loop::types::SafeStateMode,
    ) -> Self {
        self.safe_state_abort_mode = mode;
        self
    }

    /// dirge-ksjl: attach the active session id.
    pub fn with_session_id(mut self, session_id: Option<String>) -> Self {
        self.session_id = session_id;
        self
    }

    /// F6 tier 3: attach the goal gate's judge. Built from the same critic
    /// provider as the critic but baking its own `GOAL_PREAMBLE`, so it's
    /// independent of any critic preamble override or `critic: false` prompt.
    pub fn with_goal_fn(mut self, goal_fn: crate::agent::agent_loop::critic::CriticFn) -> Self {
        self.goal_fn = Some(goal_fn);
        self
    }

    /// dirge-5mtx.3: attach the classify judge. Built from the same critic
    /// provider/client as `critic_fn`/`goal_fn` but under
    /// `CLASSIFY_PREAMBLE` and a constrained prompt, so it returns an option
    /// INDEX instead of prose. First consumer is dirge-5mtx.4.
    #[allow(dead_code)]
    pub fn with_classify_fn(
        mut self,
        classify_fn: crate::agent::agent_loop::critic::ClassifyFn,
    ) -> Self {
        self.classify_fn = Some(classify_fn);
        self
    }

    /// Set the goal gate's stop condition. An empty/blank string clears it
    /// (treated as no goal). The gate only engages when a critic provider
    /// is also configured to serve as the judge.
    pub fn with_goal(mut self, goal: Option<String>) -> Self {
        self.goal = goal.filter(|g| !g.trim().is_empty());
        self
    }

    /// dirge-008x: attach the in-loop compaction summarizer. Called by
    /// `build_agent` so the proactive folds can run LLM summarization
    /// instead of degrading to a prune-only pass.
    pub fn with_summarizer(mut self, summarize_fn: crate::agent::compression::SummarizeFn) -> Self {
        self.summarize_fn = Some(summarize_fn);
        self
    }

    /// Phase 4 part 2: enable the context-depth reminder system
    /// with the given consecutive-turn threshold. Called by
    /// `build_agent` only when `config.context_depth_reminder_threshold`
    /// is `Some`. Carrying the threshold (rather than a tracker
    /// instance) lets `spawn_runner` build a fresh tracker per
    /// session seeded with the initial prompt.
    pub fn with_context_depth_reminder(mut self, threshold: usize) -> Self {
        self.context_depth_reminder_threshold = Some(threshold);
        self
    }

    /// dirge-uw2l.3: enable the progress monitor with the given barren-turn
    /// stall threshold. Called by `build_agent` only when
    /// `config.progress_stall_threshold` is `Some`. Carries the threshold
    /// rather than a tracker so `spawn_runner` builds a fresh one per
    /// session.
    pub fn with_progress_stall_threshold(mut self, threshold: usize) -> Self {
        self.progress_stall_threshold = Some(threshold);
        self
    }

    /// dirge-t5dh: override the exploration-prologue cap. Only meaningful
    /// alongside `with_progress_stall_threshold`; unset uses the provisional
    /// default.
    pub fn with_progress_prologue_cap(mut self, cap: usize) -> Self {
        self.progress_prologue_cap = Some(cap);
        self
    }

    /// Phase-3: enable the dynamic-tool-search path for sessions
    /// spawned from this agent. `filter` is the shared Arc
    /// already wired into the `ToolSearchTool` registered in
    /// `loop_tools` (so the tool's mutations and the request
    /// filter see the SAME set). Caller (build_agent) reads
    /// `config.dynamic_tool_search`; when off, this method
    /// isn't called and the legacy path runs untouched.
    pub fn with_dynamic_tool_search(
        mut self,
        filter: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
        registry: std::sync::Arc<std::sync::Mutex<Vec<crate::agent::tools::tool_search::ToolMeta>>>,
    ) -> Self {
        self.dynamic_tool_search = true;
        self.tool_def_filter = Some(filter);
        self.tool_search_registry = Some(registry);
        self
    }

    /// dirge-e31n.2: emit the volatile session facts as a per-turn envelope
    /// instead of freezing them into the preamble. The builder has already
    /// omitted them from the system prompt under the same config flag, so
    /// this call is what puts them back — off, they are stated once and
    /// stale; on, once and fresh; and the two settings must not disagree.
    pub fn with_turn_envelope(mut self, enabled: bool) -> Self {
        self.turn_envelope = enabled;
        self
    }

    /// dirge-e31n.6: detect a model reciting its own system prompt.
    pub fn with_prompt_leak_detect(
        mut self,
        mode: crate::agent::agent_loop::types::GateMode,
    ) -> Self {
        self.prompt_leak_detect = mode;
        self
    }

    /// Phase 4.5h-6 cutover: route through the new agent_loop
    /// path. Composes 4.5a (rig stream), 4.5b (rig tool adapter,
    /// done at build time via build_loop_tools), 4.5c (event
    /// bridge), 4.5d (plugin hooks from the global manager),
    /// 4.5g (retry wrapper around the stream), and emits
    /// `AgentEvent`s on the existing `AgentRunner` shape so UI /
    /// ACP callsites work unchanged.
    ///
    /// Returns immediately with `AgentRunner`; the loop runs on
    /// a spawned tokio task.
    /// Return the provider name as a static string. Used to populate
    /// `LoopConfig.provider_name` so the `getApiKey` hook receives the
    /// canonical built-in identity rather than a configured alias.
    ///
    pub fn provider_name(&self) -> &'static str {
        match &self.inner {
            AnyAgentInner::OpenRouter(_) => "openrouter",
            AnyAgentInner::OpenAI(_) => "openai",
            AnyAgentInner::ChatGptOpenAI(_) => "openai",
            AnyAgentInner::OpenAICodex(_) => "openai",
            AnyAgentInner::Anthropic(_) => "anthropic",
            AnyAgentInner::AnthropicOauth(_) => "anthropic",
            AnyAgentInner::Gemini(_) => "gemini",
            AnyAgentInner::DeepSeek(_) => "deepseek",
            AnyAgentInner::Glm(_) => "glm",
            AnyAgentInner::Cerebras(_) => "cerebras",
            AnyAgentInner::OpenCode(_) => "opencode",
            AnyAgentInner::Kimi(_) => "kimi",
            AnyAgentInner::Ollama(_) => "ollama",
            AnyAgentInner::Requesty(_) => "requesty",
            AnyAgentInner::Opper(_) => "opper",
            AnyAgentInner::CheaperInference(_) => "cheaperinference",
            AnyAgentInner::UberLlm(_) => "uberllm",
            AnyAgentInner::StandardCompute(_) => "standardcompute",
            AnyAgentInner::Custom(_) => "custom",
        }
    }

    /// Internal accessor for the agent's tool result cache.
    /// Exposed `pub(crate)` so tests in `provider::mod_tests`
    /// can assert cache-isolation invariants (e.g. dirge-7ls:
    /// the background-review runner must NOT share this Arc).
    #[allow(dead_code)]
    pub(crate) fn cache(&self) -> &ToolCache {
        &self.cache
    }

    /// The LoopTool registry built at `build_agent` time. Read by the
    /// escalation/review stream-fn builders in `provider::build` (a
    /// sibling module) to mirror the default loop's tool set.
    pub(crate) fn loop_tools(&self) -> &[std::sync::Arc<dyn crate::agent::agent_loop::LoopTool>] {
        &self.loop_tools
    }
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
