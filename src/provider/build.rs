//! Agent construction and auxiliary-route wiring.
//!
//! Split out of `provider/mod.rs` (dirge-4y4l): the dependency-injection
//! seam that turns a resolved [`AnyModel`] + config into a fully wired
//! [`AnyAgent`], plus the standalone stream-fn / callback builders for
//! the escalation, critic, approval, and background-review routes. The
//! `AnyAgent` type and its methods live in the parent module; this file
//! only orchestrates the builders.

use std::collections::HashMap;

use crate::agent::builder;
use crate::cli::Cli;
use crate::config::{Config, ProviderAuth, ProviderEntry};
use crate::context::ContextFiles;
#[cfg(feature = "mcp")]
use crate::extras::mcp::McpClientManager;
use crate::permission::ask::AskSender;
use crate::permission::checker::PermCheck;
use crate::sandbox::Sandbox;
#[cfg(feature = "semantic")]
use crate::semantic::SemanticManager;

use crate::agent::tools::plan::PlanSwitchSender;
use crate::agent::tools::question::QuestionSender;

use super::{
    AnyAgent, AnyAgentInner, AnyClient, AnyModel, client, default_model_for_entry, summarize,
};

pub(crate) const ANTHROPIC_OAUTH_COMPACTION_DISABLED: &str = concat!(
    "Anthropic OAuth is not used for compaction side-LLM calls; ",
    "configure `summarization_provider` to a non-Anthropic-OAuth provider",
);

pub(crate) fn is_anthropic_oauth_compaction_disabled_error(err: &anyhow::Error) -> bool {
    // Walk the full source chain, not just the outermost message: `anyhow`'s
    // `to_string()` shows only the top context, so a `bail!` wrapped with
    // `.context(...)` would otherwise escape detection and skip the prune-only
    // fallback this error is meant to route to.
    err.chain().any(|cause| {
        cause
            .to_string()
            .contains(ANTHROPIC_OAUTH_COMPACTION_DISABLED)
    })
}

fn openai_api_billing_fallback_key(cli: &Cli) -> Option<&str> {
    cli.resolved_api_key
        .as_deref()
        .filter(|key| !key.is_empty())
        .or_else(|| cli.api_key.as_deref().filter(|key| !key.is_empty()))
}

/// dirge-ovjk: resolve the model name for a role provider's client. `entry.model`
/// carries the explicit-vs-default signal (Some = the user set it), so a
/// codex-authed role provider with no model still resolves to the Codex default
/// while an explicit `gpt-4o` is honored — the same rule the main session model
/// follows. Every role-client site (critic, review, escalation, summarization,
/// subagent, approval) goes through here so `completion_model` never has to
/// remap.
fn resolve_entry_model_name(client: &AnyClient, alias: &str, entry: &ProviderEntry) -> String {
    let requested = entry
        .model
        .clone()
        .unwrap_or_else(|| default_model_for_entry(alias, entry).to_string());
    super::resolve_model_name(client, &requested, entry.model.is_some())
}

#[cfg(test)]
pub fn create_client(
    provider_name: &str,
    api_key: Option<&str>,
    providers: &HashMap<String, ProviderEntry>,
) -> anyhow::Result<AnyClient> {
    client::create_client(provider_name, api_key, providers)
}

pub fn create_client_with_auth(
    provider_name: &str,
    api_key: Option<&str>,
    providers: &HashMap<String, ProviderEntry>,
    default_auth: Option<crate::config::ProviderAuth>,
) -> anyhow::Result<AnyClient> {
    client::create_client_with_auth(provider_name, api_key, providers, default_auth)
}

/// Build a provider client with the active conversation's stable session id.
/// OpenCode uses this to key request routing and prompt caching across turns.
pub fn create_client_with_auth_for_session(
    provider_name: &str,
    api_key: Option<&str>,
    providers: &HashMap<String, ProviderEntry>,
    default_auth: Option<crate::config::ProviderAuth>,
    session_id: &str,
) -> anyhow::Result<AnyClient> {
    client::create_client_with_auth_for_session(
        provider_name,
        api_key,
        providers,
        default_auth,
        Some(session_id),
    )
}

fn create_role_client(
    provider_name: &str,
    providers: &HashMap<String, ProviderEntry>,
    default_auth: Option<ProviderAuth>,
    session_id: Option<&str>,
) -> anyhow::Result<AnyClient> {
    client::create_client_with_auth_for_session(
        provider_name,
        None,
        providers,
        default_auth,
        session_id,
    )
}

/// The provider entry reasoning effort seeds from.
///
/// `cli.resolution_entry` answers for `--provider`, else the config `Default`
/// role. Neither consults the session, so it means "active AT LAUNCH" — and
/// after any cross-provider `/model` switch the two diverge silently, on every
/// rebuild. The launch provider's level was then applied to whatever provider
/// the session had moved to (a hard 400 on Gemini, whose wire shape is
/// different), and the switched-to provider's own `effort` — or its deliberate
/// absence of one — was ignored (GH #832).
///
/// The lookup mirrors [`Config::resolve_role`] so the two agree: a configured
/// entry (case-insensitively), else a synthesized default entry when the alias
/// names a built-in provider, which is how "this provider configures no effort"
/// is spelled. Only an alias resolving to neither — an ephemeral `--api-key`
/// provider, say — falls back to the launch resolution, which is the old
/// behaviour and the best answer available there.
///
/// At launch `session.provider` IS the launch resolution, so the common path is
/// unchanged.
fn effort_seed_entry(
    cli: &Cli,
    cfg: &Config,
    active_provider: Option<&str>,
) -> Option<ProviderEntry> {
    if let Some(alias) = active_provider.map(str::trim).filter(|a| !a.is_empty()) {
        let lowered = alias.to_ascii_lowercase();
        if let Some(entry) = cfg
            .providers
            .as_ref()
            .and_then(|map| map.get(alias).or_else(|| map.get(&lowered)))
        {
            return Some(entry.clone());
        }
        if crate::provider::parse_provider(&lowered).is_some() {
            return Some(ProviderEntry::default());
        }
    }
    cli.resolution_entry(cfg)
}

// Arity matches `build_agent_inner` — explicit DI signature kept
// grep-able, refactoring into a struct is tracked separately.
#[allow(clippy::too_many_arguments)]
pub async fn build_agent(
    model: AnyModel,
    cli: &Cli,
    cfg: &Config,
    context: &ContextFiles,
    permission: Option<PermCheck>,
    ask_tx: Option<AskSender>,
    question_tx: Option<QuestionSender>,
    plan_tx: Option<PlanSwitchSender>,
    bg_store: Option<crate::agent::tools::background::BackgroundStore>,
    #[cfg(feature = "lsp")] lsp_manager: Option<std::sync::Arc<crate::lsp::manager::LspManager>>,
    sandbox: Sandbox,
    #[cfg(feature = "mcp")] mcp_manager: Option<&McpClientManager>,
    #[cfg(feature = "semantic")] semantic_manager: Option<&SemanticManager>,
    // Live session id forwarded to SessionSearchTool so the model's
    // session_search calls exclude the current session. See dirge-502b.
    session_id: Option<String>,
    // GH #832: the provider alias the SESSION is on RIGHT NOW, which after a
    // cross-provider `/model` switch is not the alias the launch resolution
    // names. Reasoning effort seeds from it — see `effort_seed_entry`. `None`
    // means "no session to ask" (tests, and any caller with nothing better),
    // which keeps the pre-#832 launch-resolution behaviour.
    active_provider: Option<&str>,
) -> AnyAgent {
    let parent_model = model.clone();
    // Resolve the per-provider chunk timeout once here so every
    // spawn_runner / run_print call on the resulting agent uses the
    // same value. Provider name comes from the resolved CLI / config
    // (already factored into resolve_provider above the call site).
    let provider_name = cli.resolve_provider(cfg);
    let chunk_timeout = cfg.resolve_stream_chunk_timeout(&provider_name);
    // Capture the model identifier before `match model` consumes
    // it — forwarded into `AnyAgent.model_name` so `spawn_runner`
    // can plumb it through to the `tool_input_repair` telemetry.
    let model_name = parent_model.name();

    // dirge-nw25: the model `task`-spawned subagents default to. When
    // `subagent_provider` is configured (and differs from the default
    // route) this is its model; otherwise the main model. Only the
    // `TaskTool` in `build_loop_tools` consumes `parent_model`, so routing
    // here is sufficient. A `task(agent=…)` profile model still overrides.
    let subagent_model = resolve_subagent_model(cfg, session_id.as_deref());
    crate::agent::tools::subagent_digest::set_digest_model(resolve_subagent_digest_model(
        cfg,
        session_id.as_deref(),
    ));
    let loop_task_model = subagent_model.unwrap_or_else(|| parent_model.clone());

    macro_rules! build_inner {
        ($m:expr, $variant:ident) => {{
            // Clone params before consuming them in
            // build_agent_inner so build_loop_tools has fresh
            // copies. PermCheck / AskSender / Sandbox / Arc<...>
            // are all Clone-cheap.
            let permission_for_loop = permission.clone();
            let ask_tx_for_loop = ask_tx.clone();
            let question_tx_for_loop = question_tx.clone();
            let plan_tx_for_loop = plan_tx.clone();
            let bg_store_for_loop = bg_store.clone();
            let coordinator_preamble = bg_store_for_loop
                .as_ref()
                .and_then(crate::agent::tools::background::BackgroundStore::coordinator_preamble);
            let sandbox_for_loop = sandbox.clone();
            // dirge-nw25: the loop's TaskTool gets the subagent-routed model
            // (subagent_provider when set, else the main model).
            let parent_model_for_loop = Some(loop_task_model.clone());
            #[cfg(feature = "lsp")]
            let lsp_for_loop = lsp_manager.clone();

            // build_agent_inner now only needs model + cli/cfg/context for the
            // preamble — all tool wiring flows to build_loop_tools below
            // [dirge-tfip]. The ACTIVE model name + provider are passed
            // explicitly so model-family steering tracks /model and /agent
            // swaps instead of the launch-time CLI model (dirge-5db6).
            // `AnyAgentInner` stores the model itself now, not a rig
            // `Agent` (rig 0.41 made `Agent::model` private). Keep a
            // clone for the stream dispatcher before `$m` is consumed.
            let model_for_inner = $m.clone();
            // `_agent` is the rig `Agent`. Nothing reads it any more —
            // dirge's own loop drives requests — but building it is what
            // assembles the preamble, so it stays until that is untangled.
            let (_agent, cache, memory_provider, agent_preamble) =
                builder::build_agent_inner($m, cli, cfg, context, &provider_name, &model_name)
                    .await;

            // Phase 4.5h-6: also build the LoopTool registry the
            // new agent_loop path dispatches against. Tools share
            // the same cache as the rig path (tool result
            // dedup) — though after h-6 the rig path no longer
            // runs, so this is effectively single-owner.
            //
            // Phase-3: build_loop_tools returns `(tools,
            // tool_def_filter)`. When `cfg.dynamic_tool_search`
            // is on, `tool_def_filter` is `Some` and a
            // `ToolSearchTool` has been registered inside `tools`
            // with the same Arc.
            let (loop_tools, dyn_search, review_memory_tool, mcp_tool_names, plugin_tool_names) =
                builder::build_loop_tools(
                    cache.clone(),
                    permission_for_loop,
                    ask_tx_for_loop,
                    question_tx_for_loop,
                    plan_tx_for_loop,
                    bg_store_for_loop,
                    #[cfg(feature = "lsp")]
                    lsp_for_loop,
                    sandbox_for_loop,
                    parent_model_for_loop,
                    #[cfg(feature = "mcp")]
                    mcp_manager,
                    #[cfg(feature = "semantic")]
                    semantic_manager,
                    cli,
                    cfg,
                    session_id.clone(),
                )
                .await;

            // Publish the tool set so `harness/call-tool` can reach it.
            // Done on every build, not once: the agent is rebuilt at run
            // boundaries and MCP tools can attach late, so a captured
            // snapshot would quietly go stale.
            #[cfg(feature = "plugin")]
            crate::plugin::tool_bridge::publish_registry(&loop_tools);

            // Phase 4.5h-6: the new path passes the rig Agent's
            // preamble as Context.system_prompt. rig 0.41 made that
            // field private, so `build_agent_inner` hands it back.
            // Phase-3: when dynamic-tool-search is on, append a
            // one-liner nudge so the model knows to call
            // `tool_search` before reaching for unknown tools.
            let mut preamble = agent_preamble;
            // dirge-e31n.3: describe the tools the model ACTUALLY has. This
            // has to happen here rather than in `build_agent_inner` because
            // the registry does not exist until `build_loop_tools` above has
            // run — which is also why the list it replaces was hand-written
            // in the first place, and why it drifted.
            //
            // `assemble_base_preamble` has already omitted the static list
            // under the same flag, so exactly one of the two is present.
            if cfg.resolve_capability_projection() {
                let catalog = crate::agent::capability_cards::ToolCatalog::build(
                    &loop_tools,
                    &context.current_prompt_deny_tools,
                    // MCP and plugin tools are denied by UMBRELLA name, never
                    // by concrete name — without these the projection reports
                    // them all available under a mode that refuses them.
                    &[
                        (mcp_tool_names.as_slice(), "mcp_tool"),
                        (plugin_tool_names.as_slice(), "plugin_tool"),
                    ],
                );
                if let Some(projection) = crate::agent::capability_cards::project(
                    &catalog,
                    crate::agent::capability_cards::DEFAULT_BUDGET_CHARS,
                ) {
                    if !projection.dropped.is_empty() {
                        tracing::debug!(
                            target: "dirge::context",
                            dropped = ?projection.dropped,
                            "capability projection over budget; families dropped",
                        );
                    }
                    if !preamble.is_empty() {
                        preamble.push_str("\n\n");
                    }
                    preamble.push_str(&projection.content);
                }
            }
            if dyn_search.is_some() {
                if !preamble.is_empty() {
                    preamble.push_str("\n\n");
                }
                preamble.push_str(crate::agent::prompt::DYNAMIC_TOOL_SEARCH_PROMPT);
            }
            if let Some(coordinator_preamble) = &coordinator_preamble {
                if !preamble.is_empty() {
                    preamble.push_str("\n\n");
                }
                preamble.push_str(&coordinator_preamble);
            }

            let mut agent = AnyAgent::new(
                AnyAgentInner::$variant(model_for_inner),
                cache,
                chunk_timeout,
                loop_tools,
                preamble,
                model_name.clone(),
            );
            // #701: record MCP tool names so a tooled subagent's
            // `subagent_mcp` selection resolves against real MCP tools.
            agent = agent.with_mcp_tool_names(mcp_tool_names);
            // dirge-7tvq: attach the memory provider so session-end
            // and pre-compress hooks can dispatch through the trait.
            if let Some(provider) = memory_provider {
                agent = agent.with_memory_provider(provider);
            }
            // dirge-ygm3: stash the review-enabled memory tool so the review
            // runner can swap it in (it's not in the main loop-tool set).
            if let Some(tool) = review_memory_tool {
                agent = agent.with_review_memory_tool(tool);
            }
            agent = agent.with_turn_envelope(cfg.resolve_turn_envelope());
            agent = agent.with_prompt_leak_detect(cfg.resolve_prompt_leak_detect());
            if let Some(ds) = dyn_search {
                agent.with_dynamic_tool_search(ds.filter, ds.registry)
            } else {
                agent
            }
        }};
    }

    let mut agent = match model {
        AnyModel::OpenRouter(m) => build_inner!(m, OpenRouter),
        AnyModel::OpenAI(m) => build_inner!(m, OpenAI),
        AnyModel::ChatGptOpenAI(m) => build_inner!(m, ChatGptOpenAI),
        AnyModel::OpenAICodex(m) => build_inner!(m, OpenAICodex),
        AnyModel::Anthropic(m) => build_inner!(m, Anthropic),
        AnyModel::AnthropicOauth(m) => build_inner!(m, AnthropicOauth),
        AnyModel::Gemini(m) => build_inner!(m, Gemini),
        AnyModel::DeepSeek(m) => build_inner!(m, DeepSeek),
        AnyModel::Glm(m) => build_inner!(m, Glm),
        AnyModel::Cerebras(m) => build_inner!(m, Cerebras),
        AnyModel::OpenCode(m) => build_inner!(m, OpenCode),
        AnyModel::Kimi(m) => build_inner!(m, Kimi),
        AnyModel::Ollama(m) => build_inner!(m, Ollama),
        AnyModel::Requesty(m) => build_inner!(m, Requesty),
        AnyModel::Opper(m) => build_inner!(m, Opper),
        AnyModel::CheaperInference(m) => build_inner!(m, CheaperInference),
        AnyModel::UberLlm(m) => build_inner!(m, UberLlm),
        AnyModel::StandardCompute(m) => build_inner!(m, StandardCompute),
        AnyModel::Custom(m) => build_inner!(m, Custom),
    };

    if matches!(parent_model, AnyModel::OpenAICodex(_)) {
        match client::create_openai_api_key_fallback_client(
            &provider_name,
            openai_api_billing_fallback_key(cli),
            &cfg.providers_map(),
        ) {
            Ok(Some(fallback_client)) => {
                let fallback_model = fallback_client.completion_model(model_name.clone());
                agent = agent.with_openai_api_key_billing_fallback(fallback_model, ask_tx.clone());
                tracing::info!(
                    target: "dirge::provider",
                    provider = %provider_name,
                    model = %model_name,
                    "OpenAI API-key billing fallback armed; requires user confirmation before use",
                );
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    target: "dirge::provider",
                    provider = %provider_name,
                    error = %err,
                    "failed to arm OpenAI API-key billing fallback",
                );
            }
        }
    }

    // dirge-008x + dirge-nw25: wire the in-loop LLM compaction summarizer.
    // The proactive folds in `run_agent_loop` need a `SummarizeFn` to call
    // a model; without one they degrade to a prune-only pass. Prefer the
    // configured `summarization_provider` (so that role key is actually
    // consumed, not just advertised); otherwise fall back to the main
    // model. Either way adapts `summarize_with_model` (AnyModel + prompt →
    // summary) to the `SummarizeFn` shape.
    {
        let summarize_fn = build_summarize_fn_for_session(
            cfg,
            parent_model.clone(),
            session_id.as_deref(),
            chunk_timeout,
        );
        agent = agent.with_summarizer(summarize_fn);
    }

    // Phase 4 part 1 — dual-client escalation wiring.
    //
    // When the user has configured `escalation_provider` AND it
    // resolves to a DIFFERENT (alias, entry) than `ConfigRole::Default`,
    // build a second StreamFn that the loop will swap to for ONE call
    // after a repair-exhaustion or tree-sitter syntactic failure.
    //
    // The escalation route reuses:
    //   - The same tool definitions as the default loop (we just
    //     need a different model behind them).
    //   - The same chunk timeout — escalation should not be
    //     stricter or laxer than the default for stream chunk
    //     health.
    //
    // If `escalation_provider` is configured but the alias doesn't
    // resolve to a present entry AND isn't a built-in (this means
    // `resolve_role` returns None), surface an error rather than
    // silently disabling — the user asked for a feature and we
    // owe them a clear failure mode.
    if cfg.escalation_provider.is_some() {
        let default_role = cfg.resolve_role(crate::config::ConfigRole::Default);
        let escalation_role = cfg.resolve_role(crate::config::ConfigRole::Escalation);
        match (default_role, escalation_role) {
            (Some((default_alias, _)), Some((escalation_alias, escalation_entry))) => {
                // Equal aliases (case-insensitive) → escalation
                // has no effect; skip the duplicate client.
                if default_alias.eq_ignore_ascii_case(&escalation_alias) {
                    tracing::debug!(
                        target: "dirge::provider",
                        alias = %escalation_alias,
                        "escalation provider equals default; skipping duplicate client construction",
                    );
                } else {
                    let chunk_timeout = cfg.resolve_stream_chunk_timeout(&escalation_alias);
                    match build_escalation_stream_fn(
                        &escalation_alias,
                        &escalation_entry,
                        &cfg.providers_map(),
                        cfg.auth,
                        chunk_timeout,
                        agent.loop_tools(),
                        session_id.as_deref(),
                    ) {
                        Ok(stream_fn) => {
                            agent = agent.with_escalation(stream_fn, escalation_alias.clone());
                            tracing::info!(
                                target: "dirge::provider",
                                alias = %escalation_alias,
                                "dual-client escalation wired",
                            );
                        }
                        Err(e) => {
                            tracing::error!(
                                target: "dirge::provider",
                                alias = %escalation_alias,
                                error = %e,
                                "failed to construct escalation client; running without escalation",
                            );
                            eprintln!(
                                "warning: escalation_provider '{}' configured but client build failed: {}",
                                escalation_alias, e
                            );
                        }
                    }
                }
            }
            (_, None) => {
                // escalation_provider was set but resolve_role
                // returned None — alias doesn't name a present
                // entry and isn't a built-in. Hard-fail loudly per
                // the plan: don't silently disable.
                let alias = cfg.escalation_provider.clone().unwrap_or_default();
                tracing::error!(
                    target: "dirge::provider",
                    alias = %alias,
                    "escalation_provider configured but alias does not resolve to a known provider",
                );
                eprintln!(
                    "error: escalation_provider '{}' is configured but does not match any entry \
                     in `providers` or any built-in (anthropic/openai/deepseek/glm/cerebras/\
                     opencode/gemini/ollama/openrouter/requesty/opper/cheaperinference/uberllm/standardcompute). Either add it under `providers` or remove \
                     the `escalation_provider` setting.",
                    alias
                );
            }
            (None, _) => {
                // Default itself isn't resolvable — let the
                // caller's "no provider" error path handle it.
            }
        }
    }

    // F6 tier 3 — bounded critic + goal-gate wiring. Opt-in: only when the
    // user has set `critic_provider`. `resolve_role(Critic)` has no default
    // fallback, so an unset provider means no critic / goal gate (no cost).
    //
    // The critic and goal gate are DECOUPLED: they share one judge client
    // but bake DIFFERENT system preambles — the critic under the (possibly
    // overridden) critic preamble, the goal gate under its own fixed
    // GOAL_PREAMBLE. A prompt may suppress the critic (`critic: false`)
    // without affecting the goal gate.
    if cfg.critic_provider.is_some() {
        match cfg.resolve_role(crate::config::ConfigRole::Critic) {
            Some((alias, entry)) => {
                // Resolve the active prompt's critic settings:
                //   critic: false   → suppress the critic (goal gate unaffected)
                //   critic_preamble → override config + built-in for this prompt
                let active_prompt = context
                    .current_prompt_name
                    .as_deref()
                    .and_then(|name| context.prompts.get(name));
                let critic_disabled = active_prompt.and_then(|p| p.critic) == Some(false);
                // dirge-iyf5: the diff-aware reviewer's engagement mode.
                // A prompt-level `code_review` front-matter value wins over
                // the config-level `code_review`; an unrecognized prompt
                // value falls back to the config resolution.
                let code_review_mode = active_prompt
                    .and_then(|p| p.code_review.as_deref())
                    .and_then(crate::agent::agent_loop::types::CodeReviewMode::from_wire)
                    .unwrap_or_else(|| cfg.resolve_code_review_mode());
                let critic_preamble: std::sync::Arc<str> =
                    match active_prompt.and_then(|p| p.critic_preamble.as_deref()) {
                        Some(p) => std::sync::Arc::from(p),
                        None => std::sync::Arc::from(cfg.resolve_critic_preamble()),
                    };
                let providers = cfg.providers_map();
                match create_role_client(&alias, &providers, cfg.auth, session_id.as_deref()) {
                    Ok(raw_client) => {
                        let client = std::sync::Arc::new(raw_client);
                        let model_name = resolve_entry_model_name(&client, &alias, &entry);
                        let chunk_timeout = cfg.resolve_stream_chunk_timeout(&alias);
                        // Goal gate: always wired (fires only with --goal),
                        // judged under its OWN fixed preamble — decoupled
                        // from any critic override.
                        agent = agent.with_goal_fn(build_judge_fn(
                            client.clone(),
                            model_name.clone(),
                            "critic",
                            std::sync::Arc::from(crate::agent::agent_loop::goal::GOAL_PREAMBLE),
                            chunk_timeout,
                        ));
                        // Critic: wired unless the active prompt disables it.
                        if !critic_disabled {
                            use crate::agent::agent_loop::types::CodeReviewMode;
                            // dirge-8v98: ONE finalization judge does both the
                            // completeness critique AND the diff review. When
                            // `code_review` is on, append the reviewer's role to
                            // the (possibly custom) critic preamble so the single
                            // `critic_fn` call covers both; the combined output
                            // format rides in the prompt (`UNIFIED_FORMAT`). A
                            // custom `critic_preamble` is preserved — the review
                            // instructions are added on top, not replaced.
                            let judge_preamble: std::sync::Arc<str> =
                                if code_review_mode != CodeReviewMode::Off {
                                    std::sync::Arc::from(format!(
                                        "{critic_preamble}\n\n{}",
                                        crate::agent::agent_loop::code_review::REVIEW_PREAMBLE,
                                    ))
                                } else {
                                    critic_preamble.clone()
                                };
                            agent = agent.with_critic(build_judge_fn(
                                client.clone(),
                                model_name.clone(),
                                "critic",
                                judge_preamble,
                                chunk_timeout,
                            ));
                            // dirge-5mtx.3b: closed-answer-set judge, same
                            // client and model. Armed whenever the critic is,
                            // since it is the same provider being asked an
                            // easier question. dirge-5mtx.4 is its first
                            // consumer.
                            agent = agent.with_classify_fn(build_classify_fn(
                                client.clone(),
                                model_name.clone(),
                                chunk_timeout,
                            ));
                            // The standalone code-review judge stays armed only
                            // for the manual `/review` command (which runs the
                            // dedicated two-pass reviewer). `critic: false`
                            // suppresses both judges; `code_review = off` leaves
                            // this one unarmed and the unified judge diff-less.
                            if code_review_mode != CodeReviewMode::Off {
                                agent = agent.with_code_review_fn(build_judge_fn(
                                    client.clone(),
                                    model_name.clone(),
                                    "code-review",
                                    std::sync::Arc::from(
                                        crate::agent::agent_loop::code_review::REVIEW_PREAMBLE,
                                    ),
                                    chunk_timeout,
                                ));
                                agent = agent.with_code_review_mode(code_review_mode);
                            }
                            tracing::info!(
                                target: "dirge::provider",
                                alias = %alias,
                                code_review = code_review_mode.as_str(),
                                "unified finalization judge wired (critic + diff review per mode)",
                            );
                        } else {
                            tracing::info!(
                                target: "dirge::provider",
                                alias = %alias,
                                "critic disabled by active prompt; goal gate unaffected",
                            );
                        }
                    }
                    Err(e) => {
                        tracing::error!(target: "dirge::provider", alias = %alias, error = %e, "failed to build critic client; running without critic");
                        eprintln!(
                            "warning: critic_provider '{alias}' configured but client build failed: {e}"
                        );
                    }
                }
            }
            None => {
                let alias = cfg.critic_provider.clone().unwrap_or_default();
                eprintln!(
                    "error: critic_provider '{alias}' is configured but does not match any entry \
                     in `providers` or any built-in. Either add it under `providers` or remove \
                     the `critic_provider` setting."
                );
            }
        }
    }

    // Phase 4 part 2 — context-depth reminder wiring.
    if let Some(threshold) = cfg.resolve_context_depth_threshold() {
        agent = agent.with_context_depth_reminder(threshold);
    }

    // dirge-uw2l.3 — progress monitor. Off unless a threshold is set.
    if let Some(threshold) = cfg.progress_stall_threshold {
        agent = agent.with_progress_stall_threshold(threshold);
    }
    if let Some(cap) = cfg.progress_prologue_cap {
        agent = agent.with_progress_prologue_cap(cap);
    }

    // dirge-ksjl — open-issues finalization gate mode, resolved from
    // config. Default is Off (opt-in; nagging is intrusive).
    agent = agent.with_open_issues_gate_mode(cfg.resolve_open_issues_gate_mode());
    agent = agent.with_verification_tiers_mode(cfg.resolve_verification_tiers_mode());
    agent = agent.with_skill_anchor_interval(cfg.resolve_skill_anchor_interval());
    // dirge-w2de: project gate command — the real CI gate. None (absent
    // config key) keeps the verifier byte-identical.
    agent = agent.with_verification_command(cfg.verification_command.clone());
    // dirge-uw2l.4: safe-state abort rung (off by default; advisory adds a
    // third failure-ladder rung that re-plans from the last verified-green
    // tree). See resolve_safe_state_abort_mode.
    // dirge-1elu.1: publish-state guard (off by default; blocking
    // intercepts commands that would discard verified-green work).
    agent = agent.with_publish_guard_mode(cfg.resolve_publish_guard_mode());
    // dirge-d0e5.2: deterministic claim/evidence gate (off by default).
    agent = agent.with_claim_gate_mode(cfg.resolve_claim_gate_mode());
    agent = agent.with_completeness_gate_mode(cfg.resolve_completeness_gate_mode());
    // dirge-lavc GAP 1: artifact-scope sourcing gate (off by default — opt-in).
    agent = agent.with_source_gate_mode(cfg.resolve_source_gate_mode());
    agent = agent.with_safe_state_abort_mode(cfg.resolve_safe_state_abort_mode());
    agent = agent.with_session_id(session_id.clone());
    // A command hook's PreToolUse "ask" goes to the same prompt the
    // tools' own permission asks use.
    agent = agent.with_hook_ask_tx(ask_tx.clone());

    // dirge-9tfq — install the BackgroundStore on the agent so
    // `spawn_runner` can thread it into `LoopSpawnConfig.bg_store`,
    // wiring the subagent-completion follow-up path. Done after
    // the variant-dispatch `build_inner!` macro so every variant
    // gets the store. When `bg_store` is `None` (test paths,
    // `--no-tools`) the agent skips the wiring entirely.
    if let Some(store) = bg_store.as_ref() {
        agent = agent.with_bg_store(store.clone());
    }

    // dirge-z73i — background-review route wiring.
    //
    // When the user has configured `review_provider` AND it
    // resolves to a different (alias, entry) than `ConfigRole::Default`,
    // build a review-specific stream_fn so `spawn_review_runner` runs
    // through the configured cheaper / smarter model.
    //
    // Same equality short-circuit as escalation: if the resolved
    // alias equals the default, skip the duplicate client (the
    // fallback inside `spawn_review_runner_with_cache` produces an
    // identical request).
    if cfg.review_provider.is_some() {
        let default_role = cfg.resolve_role(crate::config::ConfigRole::Default);
        let review_role = cfg.resolve_role(crate::config::ConfigRole::Review);
        match (default_role, review_role) {
            (Some((default_alias, _)), Some((review_alias, review_entry))) => {
                if default_alias.eq_ignore_ascii_case(&review_alias) {
                    tracing::debug!(
                        target: "dirge::provider",
                        alias = %review_alias,
                        "review provider equals default; skipping duplicate client construction",
                    );
                } else {
                    let chunk_timeout = cfg.resolve_stream_chunk_timeout(&review_alias);
                    match build_review_stream_fn(
                        &review_alias,
                        &review_entry,
                        &cfg.providers_map(),
                        cfg.auth,
                        chunk_timeout,
                        agent.loop_tools(),
                        session_id.as_deref(),
                    ) {
                        Ok((stream_fn, model_name)) => {
                            agent = agent.with_review_route(
                                stream_fn,
                                review_alias.clone(),
                                model_name,
                            );
                            tracing::info!(
                                target: "dirge::provider",
                                alias = %review_alias,
                                "review-provider route wired",
                            );
                        }
                        Err(e) => {
                            tracing::error!(
                                target: "dirge::provider",
                                alias = %review_alias,
                                "failed to build review stream_fn: {e}",
                            );
                            eprintln!(
                                "error: failed to build review stream_fn for '{}': {}",
                                review_alias, e
                            );
                        }
                    }
                }
            }
            (_, None) => {
                let alias = cfg.review_provider.as_deref().unwrap_or("(unset)");
                tracing::warn!(
                    target: "dirge::provider",
                    alias = %alias,
                    "review_provider configured but alias does not resolve to a known provider",
                );
                eprintln!(
                    "error: review_provider '{}' is configured but does not match any entry \
                     in `providers` or any built-in. Either add it under `providers` or \
                     remove the `review_provider` setting.",
                    alias
                );
            }
            (None, _) => {
                // Default not resolvable — caller's "no provider"
                // error path handles it.
            }
        }
    }

    // dirge-nqr — per-run assistant-turn cap. CLI `--max-agent-turns`
    // > config `max_agent_turns` > default 100 (matches the existing
    // `cli::resolve_max_agent_turns` precedence). Always set: the
    // loop already had an implicit cap inherited from the legacy rig
    // builder; this wires it through the agent_loop path so `run_print`
    // and the interactive flow both honor it.
    agent = agent.with_max_turns(Some(cli.resolve_max_agent_turns(cfg)));
    // GH #816: with reasoning off nothing else sets `max_tokens` on the
    // streamed request, and rig 0.41 rejects an Anthropic request without
    // one before the HTTP call when the model id is outside its per-model
    // default table — every Claude 5 id. Thread the cap the user explicitly
    // configured (CLI `--max-tokens` > config `max_tokens`); when nothing
    // is configured, invent `resolve_max_tokens`'s 8192 default ONLY where
    // rig has no default of its own. For a recognised id (opus-4.x 128k,
    // sonnet-4/haiku-4.5 64k) the request stays unset so rig's larger
    // per-model default keeps applying instead of being silently cut to
    // 8192 — an unconfigured user must never trade working long outputs
    // for quiet truncation.
    let configured_max_tokens = cli.max_tokens.or(cfg.max_tokens);
    let max_tokens = configured_max_tokens.or_else(|| {
        agent
            .anthropic_needs_max_tokens_fallback()
            .then(|| cli.resolve_max_tokens(cfg))
    });
    agent = agent.with_max_tokens(max_tokens);
    // Seed default reasoning effort from the active provider's `effort`
    // config. A live `/effort` override later mutates `agent.reasoning`
    // and the next rebuild re-seeds from config, so this is the config-
    // default path. An unrecognized value fails soft: warn and leave the
    // loop default (`Off`) rather than aborting the build.
    //
    // GH #832: "active" means the provider the SESSION is on, not the one the
    // launch resolution names. `effort_seed_entry` owns that distinction; this
    // comment used to promise it while `cli.resolution_entry` alone quietly
    // answered for the launch provider forever.
    if let Some(entry) = effort_seed_entry(cli, cfg, active_provider) {
        match entry.resolved_effort() {
            Ok(level) => {
                agent = agent.with_reasoning(level);
            }
            Err(raw) => {
                tracing::warn!(
                    target: "dirge::config",
                    provider = %provider_name,
                    raw = %raw,
                    "unrecognized `effort` value on provider — ignoring (expected \
                     off/minimal/low/medium/high/xhigh/max)",
                );
            }
        }
    }
    // Goal gate stop condition. Off unless `--goal` is set (and a critic
    // provider is configured to judge it); harmless otherwise. Warn on the
    // misconfiguration where a goal is given but no judge resolves — the
    // gate would silently never fire.
    if cli.goal.as_deref().is_some_and(|g| !g.trim().is_empty())
        && cfg
            .resolve_role(crate::config::ConfigRole::Critic)
            .is_none()
    {
        tracing::warn!(
            target: "dirge::goal",
            "--goal is set but no critic_provider is configured to judge it; the goal gate will not fire",
        );
    }
    agent = agent.with_goal(cli.goal.clone());

    // Tooled-subagent support: publish a handle to the freshly built agent so
    // `TaskTool` can fork a filtered runner (`spawn_subagent_runner`) without
    // the tool having been constructed with the agent in hand (it can't — it
    // is built *inside* `build_loop_tools`, before `AnyAgent::new`). Mirrors
    // the existing `SUBAGENT_ROUTES` process-global. Every rebuild path
    // (`/agent`, `/model`, `/cd`, compaction) routes through `build_agent`, so
    // this stays current. Opt-in: only the tooled branch reads it.
    crate::provider::set_current_agent(std::sync::Arc::new(agent.clone()));

    agent
}

/// Phase 4 part 1: build a standalone StreamFn for the escalation
/// route. Constructs a fresh `AnyClient` for the alias, builds an
/// `AnyModel` against it using either the entry's `model` field or
/// the provider's default, then wraps with the same tool defs as
/// the main loop.
fn build_escalation_stream_fn(
    alias: &str,
    entry: &ProviderEntry,
    providers: &HashMap<String, ProviderEntry>,
    default_auth: Option<ProviderAuth>,
    chunk_timeout: std::time::Duration,
    loop_tools: &[std::sync::Arc<dyn crate::agent::agent_loop::LoopTool>],
    session_id: Option<&str>,
) -> anyhow::Result<crate::agent::agent_loop::StreamFn> {
    use crate::agent::agent_loop::{loop_tool_to_rig_definition, retrying_stream_fn};
    use crate::agent::recovery::RecoveryPolicy;
    let client = create_role_client(alias, providers, default_auth, session_id)?;
    let model_name = resolve_entry_model_name(&client, alias, entry);
    let model = client.completion_model(model_name);
    let tool_defs: Vec<rig::completion::ToolDefinition> = loop_tools
        .iter()
        .map(|t| loop_tool_to_rig_definition(t.as_ref()))
        .collect();
    // Wrap with retry (dirge-dppc): the escalation route fires exactly
    // once after repair-exhaustion, so a transient 503/rate-limit on
    // that single call would surface immediately and waste the call the
    // user paid a second provider for. Mirror the default route's
    // `RecoveryPolicy::default()` wrapping.
    Ok(retrying_stream_fn(
        model.build_stream_fn(tool_defs, chunk_timeout, Some(alias.to_string())),
        RecoveryPolicy::default(),
    ))
}

/// F6 tier 3: build a one-shot judge callback (`CriticFn`) over a shared
/// client + model. Bakes `preamble` into the system role and `label` into
/// retry/telemetry. Used for BOTH the in-loop critic (resolved preamble)
/// and the goal gate (its own `GOAL_PREAMBLE`) — the two share one
/// connection while judging under independent preambles. No tools — the
/// judge only reads a transcript and returns a verdict.
/// dirge-5mtx.3b: build a [`ClassifyFn`] over a shared client + model.
///
/// Mirrors [`build_judge_fn`] — one connection, no tools — but asks a closed
/// question and returns the INDEX of the chosen option rather than prose. The
/// caller never parses free text, which is the whole point: the verdict bugs
/// this epic started from were all prose-parsing bugs.
///
/// `parse_choice` returns `None` for an ambiguous answer (two different
/// options present) as well as for no match, and both get ONE terser retry
/// before erroring. Retrying an ambiguous answer is worth it — a judge that
/// wrote a sentence usually names one option when told again to answer with
/// the bare word — but retrying forever is not, and an error lets the caller
/// fall back to whatever it did before.
fn build_classify_fn(
    client: std::sync::Arc<AnyClient>,
    model_name: String,
    chunk_timeout: std::time::Duration,
) -> crate::agent::agent_loop::critic::ClassifyFn {
    std::sync::Arc::new(move |question: String, options: &'static [&'static str]| {
        let client = client.clone();
        let model_name = model_name.clone();
        Box::pin(async move {
            use crate::agent::agent_loop::critic::{
                CLASSIFY_PREAMBLE, classify_prompt, classify_retry_prompt, parse_choice,
            };
            let preamble: std::sync::Arc<str> = std::sync::Arc::from(CLASSIFY_PREAMBLE);
            let model = client.completion_model(model_name);
            let prompt = classify_prompt(&question, options);
            let raw = summarize::oneshot_with_model(
                model.clone(),
                "classify",
                &preamble,
                prompt,
                chunk_timeout,
            )
            .await?;
            if let Some(idx) = parse_choice(&raw, options) {
                return Ok(idx);
            }
            let retry = classify_retry_prompt(options);
            let raw2 = summarize::oneshot_with_model(
                model,
                "classify-retry",
                &preamble,
                retry,
                chunk_timeout,
            )
            .await?;
            parse_choice(&raw2, options)
                .ok_or_else(|| anyhow::anyhow!("classifier did not choose one of {options:?}"))
        })
            as std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<usize>> + Send>>
    })
}

fn build_judge_fn(
    client: std::sync::Arc<AnyClient>,
    model_name: String,
    label: &'static str,
    preamble: std::sync::Arc<str>,
    chunk_timeout: std::time::Duration,
) -> crate::agent::agent_loop::critic::CriticFn {
    std::sync::Arc::new(move |prompt: String| {
        let client = client.clone();
        let model_name = model_name.clone();
        let preamble = preamble.clone();
        Box::pin(async move {
            let model = client.completion_model(model_name);
            summarize::oneshot_with_model(model, label, &preamble, prompt, chunk_timeout).await
        })
            as std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<String>> + Send>>
    })
}

/// Resolve the model for non-blocking UI compaction side-LLM calls.
///
/// When `summarization_provider` is configured AND resolves to a DIFFERENT
/// alias than the default role, build a dedicated client/model for it (so a
/// cheaper/faster summarizer can be pointed at compaction); otherwise reuse the
/// active session model via `main_client`. Resolution failure for an explicitly
/// configured provider falls back to the main model only when that fallback is
/// safe; Anthropic OAuth fallback is refused so compaction side calls do not
/// trip the Claude-Code classifier.
#[cfg(test)]
pub(crate) fn build_compaction_model(
    cfg: &Config,
    main_client: &AnyClient,
    main_model_name: &str,
) -> anyhow::Result<AnyModel> {
    build_compaction_model_for_session(cfg, main_client, main_model_name, None)
}

pub(crate) fn build_compaction_model_for_session(
    cfg: &Config,
    main_client: &AnyClient,
    main_model_name: &str,
    session_id: Option<&str>,
) -> anyhow::Result<AnyModel> {
    resolve_summarization_model(
        cfg,
        main_client.completion_model(main_model_name.to_string()),
        session_id,
    )
}

/// dirge-yzmy: single source for the model compaction routes to — shared by
/// the non-blocking UI compaction path ([`build_compaction_model`]) and the
/// in-loop summarizer ([`build_summarize_fn`]), which used to hand-roll this
/// same routing and had already diverged on failure (one `bail!`d, the other
/// silently substituted a disabled fn).
///
/// When `summarization_provider` is configured AND resolves to a DIFFERENT
/// alias than the default role, build a dedicated client for it (so a
/// cheaper/faster summarizer can be pointed at compaction); otherwise reuse
/// `fallback` (the active session model). Anthropic OAuth is refused for either
/// route — the OAuth/Claude-Code classifier is intended for the main CLI turn
/// shape, not side summarizer requests — surfaced as
/// `ANTHROPIC_OAUTH_COMPACTION_DISABLED`, which both callers adapt.
pub(crate) fn resolve_summarization_model(
    cfg: &Config,
    fallback: AnyModel,
    session_id: Option<&str>,
) -> anyhow::Result<AnyModel> {
    if cfg.summarization_provider.is_some() {
        let default_role = cfg.resolve_role(crate::config::ConfigRole::Default);
        let summ_role = cfg.resolve_role(crate::config::ConfigRole::Summarization);
        if let (Some((default_alias, _)), Some((alias, entry))) = (default_role, summ_role)
            && !default_alias.eq_ignore_ascii_case(&alias)
        {
            match create_role_client(&alias, &cfg.providers_map(), cfg.auth, session_id) {
                Ok(client) => {
                    if matches!(&client, AnyClient::AnthropicOauth(_)) {
                        anyhow::bail!(ANTHROPIC_OAUTH_COMPACTION_DISABLED);
                    }
                    let model_name = resolve_entry_model_name(&client, &alias, &entry);
                    tracing::info!(
                        target: "dirge::provider",
                        alias = %alias,
                        "summarization_provider active for compaction",
                    );
                    return Ok(client.completion_model(model_name));
                }
                Err(e) => {
                    eprintln!(
                        "warning: summarization_provider '{alias}' failed to build ({e}); \
                         falling back to the main model for compaction if safe"
                    );
                }
            }
        }
    }
    if matches!(&fallback, AnyModel::AnthropicOauth(_)) {
        anyhow::bail!(ANTHROPIC_OAUTH_COMPACTION_DISABLED);
    }
    Ok(fallback)
}

fn anthropic_oauth_compaction_disabled_fn() -> crate::agent::compression::SummarizeFn {
    std::sync::Arc::new(|_prompt: String| {
        Box::pin(async { anyhow::bail!(ANTHROPIC_OAUTH_COMPACTION_DISABLED) })
    })
}

/// dirge-008x + dirge-nw25: build the in-loop compaction summarizer.
///
/// Uses the same summarization-provider routing and Anthropic OAuth guard as
/// [`build_compaction_model`], but adapts the resolved model into the
/// `SummarizeFn` callback consumed by the agent loop.
#[cfg(test)]
pub(crate) fn build_summarize_fn(
    cfg: &Config,
    main_model: AnyModel,
) -> crate::agent::compression::SummarizeFn {
    build_summarize_fn_for_session(
        cfg,
        main_model,
        None,
        crate::timeout::Timeouts::DEFAULT.stream_chunk,
    )
}

pub(crate) fn build_summarize_fn_for_session(
    cfg: &Config,
    main_model: AnyModel,
    session_id: Option<&str>,
    chunk_timeout: std::time::Duration,
) -> crate::agent::compression::SummarizeFn {
    let from_model = |model: AnyModel| -> crate::agent::compression::SummarizeFn {
        std::sync::Arc::new(move |prompt: String| {
            let m = model.clone();
            Box::pin(async move { summarize::summarize_with_model(m, prompt, chunk_timeout).await })
        })
    };

    // dirge-yzmy: same routing as the UI compaction path via the shared
    // resolver; the OAuth-disabled error is adapted into the disabled-fn shape
    // the loop expects (an Err-returning SummarizeFn), instead of a
    // separately-maintained copy of the routing that had drifted.
    match resolve_summarization_model(cfg, main_model, session_id) {
        Ok(model) => from_model(model),
        Err(_) => anthropic_oauth_compaction_disabled_fn(),
    }
}

/// dirge-nw25: resolve the model that `task`-spawned subagents default to,
/// from `subagent_provider`. Returns `Some(model)` only when the key is
/// explicitly set AND resolves to a DIFFERENT alias than the default
/// route; otherwise `None` (the caller keeps the main model). A profile
/// route on a specific `task(agent=…)` call still overrides this — it is
/// the fallback default, matching `task.rs`'s `route_model.unwrap_or`.
fn resolve_subagent_model(cfg: &Config, session_id: Option<&str>) -> Option<AnyModel> {
    cfg.subagent_provider.as_ref()?;
    let (default_alias, _) = cfg.resolve_role(crate::config::ConfigRole::Default)?;
    let (alias, entry) = cfg.resolve_role(crate::config::ConfigRole::Subagent)?;
    if default_alias.eq_ignore_ascii_case(&alias) {
        return None;
    }
    match create_role_client(&alias, &cfg.providers_map(), cfg.auth, session_id) {
        Ok(client) => {
            let model_name = resolve_entry_model_name(&client, &alias, &entry);
            tracing::info!(
                target: "dirge::provider",
                alias = %alias,
                "subagent_provider active for task-spawned subagents",
            );
            Some(client.completion_model(model_name))
        }
        Err(e) => {
            eprintln!(
                "warning: subagent_provider '{alias}' failed to build ({e}); \
                 falling back to the main model for subagents"
            );
            None
        }
    }
}

/// Resolve the cheap model that digests large subagent results, from
/// `subagent_digest_provider`. Opt-in: `None` unless the key is set and its
/// client builds. Any alias is accepted, including the default route; only
/// Anthropic OAuth is refused, as for the compaction summarizer.
fn resolve_subagent_digest_model(cfg: &Config, session_id: Option<&str>) -> Option<AnyModel> {
    let (alias, entry) = cfg.resolve_role(crate::config::ConfigRole::SubagentDigest)?;
    match create_role_client(&alias, &cfg.providers_map(), cfg.auth, session_id) {
        Ok(AnyClient::AnthropicOauth(_)) => {
            eprintln!(
                "warning: subagent_digest_provider '{alias}' uses Anthropic OAuth, which is \
                 not allowed for side requests; subagent results stay undigested"
            );
            None
        }
        Ok(client) => {
            let model_name = resolve_entry_model_name(&client, &alias, &entry);
            tracing::info!(
                target: "dirge::provider",
                alias = %alias,
                "subagent_digest_provider active for large subagent results",
            );
            Some(client.completion_model(model_name))
        }
        Err(e) => {
            eprintln!(
                "warning: subagent_digest_provider '{alias}' failed to build ({e}); \
                 subagent results stay undigested"
            );
            None
        }
    }
}

/// Build the [`AnyModel`] a `task(agent="<profile>")` subagent runs on, from
/// the profile's pinned `model` (#711).
///
/// The DETACHED applier of [`super::ModelRoute`]: unlike the interactive
/// commands it has no live session to move, it just needs a model object bound
/// to the right client. Routing itself is the shared decision — a model whose
/// family differs from the active client's is built by that family's configured
/// provider. Building every pin on the active client, what this path used to
/// do, sent e.g. `glm-5.2` to a ChatGPT/Codex endpoint, which rejects it with a
/// 400 on the subagent's very first turn.
///
/// `clients` caches cross-routed clients across profiles so N profiles pinning
/// the same foreign model build one client, not N.
///
/// Unlike the interactive commands, a refusal here degrades to the active client
/// with a warning instead of refusing: this runs at startup with no user to
/// answer, and the pre-#711 behavior was to use the active client anyway.
#[cfg(test)]
pub fn resolve_profile_model(
    cfg: &Config,
    active_client: &AnyClient,
    active_provider: &str,
    profile: &str,
    model: Option<&str>,
    clients: &mut HashMap<String, AnyClient>,
) -> Option<AnyModel> {
    resolve_profile_model_for_session(
        cfg,
        active_client,
        active_provider,
        profile,
        model,
        clients,
        None,
    )
}

pub fn resolve_profile_model_for_session(
    cfg: &Config,
    active_client: &AnyClient,
    active_provider: &str,
    profile: &str,
    model: Option<&str>,
    clients: &mut HashMap<String, AnyClient>,
    session_id: Option<&str>,
) -> Option<AnyModel> {
    use super::{ModelRoute, RouteRefusal, build_route_client_for_session, resolve_model_route};

    // A profile's `model` may name a `providers` alias rather than a model id;
    // resolve that to the id first, then route the id.
    let model = crate::context::agent_defs::resolve_model_alias(cfg, model)?;
    let fall_back = |refusal: RouteRefusal, model: String| {
        eprintln!(
            "warning: agent '{profile}': {refusal} Running it on '{active_provider}' instead, \
             where it may be rejected."
        );
        Some(active_client.completion_model(model))
    };

    match resolve_model_route(cfg, active_provider, &model) {
        ModelRoute::Active { model, .. } => Some(active_client.completion_model(model)),
        ModelRoute::Provider { alias, model } => {
            if !clients.contains_key(&alias) {
                match build_route_client_for_session(cfg, &alias, &model, session_id) {
                    Ok(client) => {
                        clients.insert(alias.clone(), client);
                    }
                    Err(refusal) => return fall_back(refusal, model),
                }
            }
            tracing::info!(
                target: "dirge::agents",
                agent = %profile,
                alias = %alias,
                model = %model,
                "agent profile model routed to its family's provider",
            );
            Some(clients[&alias].completion_model(model))
        }
        ModelRoute::Unroutable { model, family } => fall_back(
            RouteRefusal::NoProviderForFamily {
                model: model.clone(),
                family,
            },
            model,
        ),
    }
}

/// dirge-0g6i: build the LLM auto-approval evaluator from a resolved
/// `approval_provider`. Mirrors [`build_judge_fn`] — same client + model
/// resolution and the SAME shared one-shot helper
/// (`summarize::oneshot_with_model`) — but with the approval system
/// preamble and a verdict parser. Returns an `ApprovalFn` the permission
/// chokepoint calls instead of prompting the human.
pub fn build_approval_fn(
    alias: &str,
    entry: &ProviderEntry,
    providers: &HashMap<String, ProviderEntry>,
    default_auth: Option<ProviderAuth>,
    chunk_timeout: std::time::Duration,
) -> anyhow::Result<crate::permission::approval::ApprovalFn> {
    use crate::permission::approval::{
        ApprovalDecision, ApprovalRequest, EVALUATOR_PREAMBLE, build_evaluator_prompt,
        parse_decision,
    };
    let client = std::sync::Arc::new(create_role_client(alias, providers, default_auth, None)?);
    let model_name = resolve_entry_model_name(&client, alias, entry);
    Ok(std::sync::Arc::new(move |req: ApprovalRequest| {
        let client = client.clone();
        let model_name = model_name.clone();
        Box::pin(async move {
            let model = client.completion_model(model_name);
            let prompt = build_evaluator_prompt(&req);
            let raw = summarize::oneshot_with_model(
                model,
                "approval",
                EVALUATOR_PREAMBLE,
                prompt,
                chunk_timeout,
            )
            .await?;
            Ok::<ApprovalDecision, anyhow::Error>(parse_decision(&raw))
        })
            as std::pin::Pin<
                Box<dyn std::future::Future<Output = anyhow::Result<ApprovalDecision>> + Send>,
            >
    }))
}

/// dirge-z73i: build a stream_fn for the background-review path,
/// routed through `ConfigRole::Review`. Only the memory + skill tools
/// are baked into the request — the review fork's `loop_tools` is
/// filtered to the same set in `spawn_review_runner_with_cache`,
/// so the model sees a tool catalog that matches what the dispatcher
/// will actually accept. Returns `(stream_fn, model_name)` so the
/// caller can stash the model identifier alongside the stream_fn for
/// telemetry (`LoopConfig.model_name`).
fn build_review_stream_fn(
    alias: &str,
    entry: &ProviderEntry,
    providers: &HashMap<String, ProviderEntry>,
    default_auth: Option<ProviderAuth>,
    chunk_timeout: std::time::Duration,
    loop_tools: &[std::sync::Arc<dyn crate::agent::agent_loop::LoopTool>],
    session_id: Option<&str>,
) -> anyhow::Result<(crate::agent::agent_loop::StreamFn, String)> {
    use crate::agent::agent_loop::loop_tool_to_rig_definition;
    let client = create_role_client(alias, providers, default_auth, session_id)?;
    let model_name = resolve_entry_model_name(&client, alias, entry);
    let model = client.completion_model(model_name.clone());
    // Review path uses ONLY memory + skill — match what
    // `spawn_review_runner_with_cache` puts in `cfg.tools` so
    // the request body and the dispatcher agree.
    let tool_defs: Vec<rig::completion::ToolDefinition> = loop_tools
        .iter()
        .filter(|t| {
            let n = t.name();
            n == "memory" || n == "skill"
        })
        .map(|t| loop_tool_to_rig_definition(t.as_ref()))
        .collect();
    let stream_fn = model.build_stream_fn(tool_defs, chunk_timeout, Some(alias.to_string()));
    Ok((stream_fn, model_name))
}

/// GH #832: reasoning effort must seed from the provider the SESSION is on,
/// not the one the launch resolution names.
#[cfg(test)]
mod effort_seed_tests {
    use super::*;
    use crate::agent::agent_loop::types::ThinkingLevel;
    use clap::Parser;

    fn cfg_json(json: &str) -> Config {
        serde_json::from_str(json).expect("test config parses")
    }

    fn cli() -> Cli {
        Cli::parse_from(["dirge", "--print"])
    }

    /// The reported shape: an Anthropic default carrying `effort: low`, plus a
    /// Gemini entry that deliberately configures none. After `/model gemini`
    /// the session is on Gemini, so `low` must NOT follow it across — that
    /// stale level is what got mapped through Gemini's wire and 400'd.
    #[test]
    fn a_cross_provider_switch_seeds_from_the_provider_now_active() {
        let cfg = cfg_json(
            r#"{
                "provider": "anthropic",
                "providers": {
                    "anthropic": { "model": "claude-sonnet-5", "effort": "low" },
                    "gemini": { "provider_type": "gemini", "model": "gemini-2.5-flash" }
                }
            }"#,
        );
        let launch = effort_seed_entry(&cli(), &cfg, Some("anthropic"))
            .expect("the launch provider resolves");
        assert_eq!(launch.resolved_effort(), Ok(Some(ThinkingLevel::Low)));

        let switched =
            effort_seed_entry(&cli(), &cfg, Some("gemini")).expect("the gemini entry resolves");
        assert_eq!(
            switched.resolved_effort(),
            Ok(None),
            "the switched-to provider configures no effort, and that is an answer",
        );
    }

    /// An alias naming a built-in provider with no `providers` entry is
    /// "configured with no effort", the same as `resolve_role` treats it —
    /// not a reason to fall back to the launch provider's level.
    #[test]
    fn a_builtin_alias_without_an_entry_seeds_nothing() {
        let cfg = cfg_json(
            r#"{
                "provider": "anthropic",
                "providers": { "anthropic": { "model": "claude-sonnet-5", "effort": "high" } }
            }"#,
        );
        let entry = effort_seed_entry(&cli(), &cfg, Some("ollama"))
            .expect("a built-in name synthesizes a default entry");
        assert_eq!(entry.resolved_effort(), Ok(None));
    }

    /// Only an alias resolving to NEITHER a configured entry nor a built-in —
    /// an ephemeral `--api-key` provider — falls back to the launch
    /// resolution, which is the pre-#832 behaviour and the best answer there.
    #[test]
    fn an_unresolvable_alias_falls_back_to_the_launch_resolution() {
        let cfg = cfg_json(
            r#"{
                "provider": "anthropic",
                "providers": { "anthropic": { "model": "claude-sonnet-5", "effort": "high" } }
            }"#,
        );
        for active in [None, Some("ephemeral-cli-provider"), Some("   ")] {
            let entry = effort_seed_entry(&cli(), &cfg, active)
                .expect("the launch resolution still answers");
            assert_eq!(
                entry.resolved_effort(),
                Ok(Some(ThinkingLevel::High)),
                "active = {active:?}",
            );
        }
    }

    /// Case-insensitive, matching `resolve_role` and `resolution_entry`.
    #[test]
    fn the_alias_lookup_is_case_insensitive() {
        let cfg = cfg_json(
            r#"{
                "provider": "anthropic",
                "providers": {
                    "anthropic": { "model": "claude-sonnet-5", "effort": "high" },
                    "glm": { "provider_type": "glm", "model": "glm-5.2", "effort": "max" }
                }
            }"#,
        );
        let entry = effort_seed_entry(&cli(), &cfg, Some("GLM")).expect("resolves");
        assert_eq!(entry.resolved_effort(), Ok(Some(ThinkingLevel::Max)));
    }
}

#[cfg(test)]
mod nw25_tests {
    use super::*;
    use crate::config::{Config, ProviderAuth};
    use clap::Parser;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    static CODEX_AUTH_ENV_LOCK: Mutex<()> = Mutex::new(());

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "dirge_provider_build_{tag}_{}_{}",
                std::process::id(),
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct EnvGuard {
        key: &'static str,
        old: Option<String>,
    }

    impl EnvGuard {
        fn set_path(key: &'static str, value: &Path) -> Self {
            let old = std::env::var(key).ok();
            // SAFETY: CODEX_AUTH_ENV_LOCK serializes all mutations in this module.
            unsafe { std::env::set_var(key, value) };
            Self { key, old }
        }

        fn remove(key: &'static str) -> Self {
            let old = std::env::var(key).ok();
            // SAFETY: CODEX_AUTH_ENV_LOCK serializes all mutations in this module.
            unsafe { std::env::remove_var(key) };
            Self { key, old }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            // SAFETY: CODEX_AUTH_ENV_LOCK serializes all mutations in this module.
            unsafe {
                match &self.old {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    /// dirge-nw25: with no `subagent_provider` configured, the resolver
    /// returns `None` (so no extra client is built and the task tool keeps
    /// the main model). Guards the "don't touch unset config" path; the
    /// configured-and-different path mirrors the tested `build_judge_fn`.
    #[test]
    fn resolve_subagent_model_none_when_unset() {
        let cfg = Config::default();
        assert!(cfg.subagent_provider.is_none());
        assert!(
            resolve_subagent_model(&cfg, None).is_none(),
            "unset subagent_provider must yield no override model"
        );
    }

    #[test]
    fn api_billing_fallback_prefers_resolved_api_key_file_or_stdin_key() {
        let mut cli = Cli::parse_from(["dirge", "--api-key", "argv-key"]);
        cli.resolved_api_key = Some("resolved-key".to_string());

        assert_eq!(openai_api_billing_fallback_key(&cli), Some("resolved-key"));
    }

    /// GH #711: the active client is OpenAI but the profile pins `glm-5.2`.
    /// Pre-fix this built `AnyModel::OpenAI("glm-5.2")` and every dispatch
    /// 400'd; the model must be built by the glm provider's own client.
    #[test]
    fn profile_model_builds_against_its_family_provider() {
        let cfg = issue_711_config();
        let providers = cfg.providers_map();
        let active = create_role_client("gpt-sol", &providers, None, None).unwrap();
        let mut clients = HashMap::new();

        let model = resolve_profile_model(
            &cfg,
            &active,
            "gpt-sol",
            "researcher",
            Some("glm-5.2"),
            &mut clients,
        )
        .expect("a pinned model must yield a route model");

        assert_eq!(model.provider_name(), "glm");
        assert_eq!(model.name(), "glm-5.2");
    }

    /// A profile may name the provider ALIAS instead of a model id. The alias
    /// resolves to its pinned model, which then routes the same way.
    #[test]
    fn profile_model_naming_an_alias_resolves_then_cross_routes() {
        let cfg = issue_711_config();
        let providers = cfg.providers_map();
        let active = create_role_client("gpt-sol", &providers, None, None).unwrap();
        let mut clients = HashMap::new();

        let model = resolve_profile_model(
            &cfg,
            &active,
            "gpt-sol",
            "researcher",
            Some("glm"),
            &mut clients,
        )
        .unwrap();

        assert_eq!(model.provider_name(), "glm");
        assert_eq!(model.name(), "glm-5.2");
    }

    /// The control: a model in the ACTIVE provider's family still builds on the
    /// active client, and no extra client is constructed.
    #[test]
    fn profile_model_in_the_active_family_uses_the_active_client() {
        let cfg = issue_711_config();
        let providers = cfg.providers_map();
        let active = create_role_client("gpt-sol", &providers, None, None).unwrap();
        let mut clients = HashMap::new();

        let model = resolve_profile_model(
            &cfg,
            &active,
            "gpt-sol",
            "researcher",
            Some("gpt-5.5-mini"),
            &mut clients,
        )
        .unwrap();

        assert_eq!(model.provider_name(), "openai");
        assert_eq!(model.name(), "gpt-5.5-mini");
        assert!(clients.is_empty(), "no cross-provider client was needed");
    }

    /// Several profiles pinning the same foreign model share ONE built client.
    #[test]
    fn cross_routed_clients_are_built_once_per_alias() {
        let cfg = issue_711_config();
        let providers = cfg.providers_map();
        let active = create_role_client("gpt-sol", &providers, None, None).unwrap();
        let mut clients = HashMap::new();

        for profile in ["researcher", "implementer", "reviewer"] {
            let model = resolve_profile_model(
                &cfg,
                &active,
                "gpt-sol",
                profile,
                Some("glm-5.2"),
                &mut clients,
            )
            .unwrap();
            assert_eq!(model.provider_name(), "glm");
        }
        assert_eq!(clients.len(), 1, "one client per target alias");
    }

    /// A profile with no `model` keeps the route's `None` (the task tool then
    /// falls back to the default subagent model) — unchanged behavior.
    #[test]
    fn profile_without_a_model_yields_no_route_model() {
        let cfg = issue_711_config();
        let providers = cfg.providers_map();
        let active = create_role_client("gpt-sol", &providers, None, None).unwrap();
        let mut clients = HashMap::new();

        assert!(
            resolve_profile_model(&cfg, &active, "gpt-sol", "researcher", None, &mut clients)
                .is_none()
        );
    }

    /// An id whose family has no configured provider can't be routed anywhere
    /// better — it stays on the active client (the caller warns).
    #[test]
    fn unroutable_family_falls_back_to_the_active_client() {
        let cfg = issue_711_config();
        let providers = cfg.providers_map();
        let active = create_role_client("gpt-sol", &providers, None, None).unwrap();
        let mut clients = HashMap::new();

        let model = resolve_profile_model(
            &cfg,
            &active,
            "gpt-sol",
            "reviewer",
            Some("claude-opus-4"),
            &mut clients,
        )
        .unwrap();

        assert_eq!(model.provider_name(), "openai");
        assert_eq!(model.name(), "claude-opus-4");
    }

    /// The GH #711 config: an openai alias on a subscription plus a glm
    /// provider. API keys are literal so no env/network is involved.
    fn issue_711_config() -> Config {
        use crate::config::ProviderEntry;
        let mut providers = HashMap::new();
        providers.insert(
            "gpt-sol".to_string(),
            ProviderEntry {
                provider_type: Some("openai".to_string()),
                model: Some("gpt-5.5".to_string()),
                api_key: Some("sk-test-openai".to_string()),
                ..Default::default()
            },
        );
        providers.insert(
            "glm".to_string(),
            ProviderEntry {
                provider_type: Some("glm".to_string()),
                model: Some("glm-5.2".to_string()),
                api_key: Some("sk-test-glm".to_string()),
                ..Default::default()
            },
        );
        Config {
            providers: Some(providers),
            ..Default::default()
        }
    }

    #[test]
    fn role_clients_use_top_level_chatgpt_auth() {
        let _lock = CODEX_AUTH_ENV_LOCK.lock().unwrap();
        let dir = TestDir::new("codex_auth");
        std::fs::write(
            dir.path().join("auth.json"),
            r#"{"access_token":"FAKE-CODEX-TOKEN","chatgpt_account_id":"acct-test"}"#,
        )
        .unwrap();
        let _home = EnvGuard::set_path("CODEX_HOME", dir.path());
        let _access = EnvGuard::remove("CODEX_ACCESS_TOKEN");
        let _account = EnvGuard::remove("CHATGPT_ACCOUNT_ID");

        let client =
            create_role_client("openai", &HashMap::new(), Some(ProviderAuth::ChatGpt), None)
                .unwrap();

        assert!(matches!(client, AnyClient::ChatGptOpenAI(_)));
    }
}
