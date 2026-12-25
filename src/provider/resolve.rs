//! Provider identity, resolution, autodetection, and API-key lookup.
//!
//! Split out of `provider/mod.rs` (dirge-4y4l): the pure
//! provider-resolution surface — turning a provider name/alias into a
//! concrete [`ProviderKind`] + [`ProviderInfo`], validating
//! custom/plugin endpoints, autodetecting from the environment, and
//! resolving the API key. No `rig` client/model types appear here; the
//! dispatch enums and agent-building wiring stay in their own modules.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::config::{Config, ProviderAuth, ProviderEntry};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ProviderKind {
    OpenRouter,
    OpenAI,
    Anthropic,
    Gemini,
    DeepSeek,
    Glm,
    Cerebras,
    Ollama,
    OpenCode,
    Kimi,
    Requesty,
    Opper,
    CheaperInference,
    UberLlm,
    TrustedRouter,
    StandardCompute,
    Custom,
}

pub fn default_model_for(provider_name: &str) -> &'static str {
    // Per-provider sensible defaults. Without per-provider defaults
    // an unspecified `--model` against OpenAI/Anthropic/Gemini/Ollama
    // would pass `deepseek/deepseek-v4-flash` and the API would reject
    // with a confusing 404. Each provider gets a current-as-of-2026
    // first-class model id; OpenRouter keeps the multi-vendor prefix
    // form since that's what its API expects.
    match parse_provider(provider_name) {
        Some(ProviderKind::OpenAI) => "gpt-6",
        Some(ProviderKind::Anthropic) => "claude-opus-5-5",
        Some(ProviderKind::Gemini) => "gemini-2.0-flash",
        Some(ProviderKind::DeepSeek) => "deepseek-v4-pro",
        Some(ProviderKind::Glm) => "glm-5.2",
        Some(ProviderKind::Cerebras) => "gemma-4-31b",
        Some(ProviderKind::OpenCode) => "deepseek-v4-flash",
        Some(ProviderKind::Kimi) => "k3",
        Some(ProviderKind::Ollama) => "llama3",
        Some(ProviderKind::Requesty) => "openai/gpt-4o-mini",
        Some(ProviderKind::Opper) => "claude-sonnet-4-6",
        Some(ProviderKind::CheaperInference) => "gpt-5.4-mini",
        Some(ProviderKind::UberLlm) => "deepseek/deepseek-v4-flash",
        Some(ProviderKind::TrustedRouter) => "deepseek/deepseek-v4-flash",
        Some(ProviderKind::StandardCompute) => "StandardCompute",
        // OpenRouter + Custom + unknown — keep the historical default
        // since OpenRouter wants the `vendor/model` form.
        _ => "deepseek/deepseek-v4-flash",
    }
}

/// dirge-j3jd: default model for a provider ALIAS backed by a config/plugin
/// entry. A custom alias (e.g. `my-openai` with `provider_type = "openai"`)
/// is not a built-in name, so `default_model_for` on the bare alias would
/// miss `parse_provider` and fall back to the OpenRouter `vendor/model`
/// default — an invalid id for OpenAI/Anthropic/etc. Resolve the entry's
/// effective provider TYPE first.
pub fn default_model_for_entry(alias: &str, entry: &ProviderEntry) -> &'static str {
    default_model_for(&Config::provider_type_of(alias, entry))
}

/// dirge-j3jd: default model for a provider alias, resolving its entry from
/// `providers` first. Falls back to treating the alias as a built-in name
/// when no entry is declared.
pub fn default_model_for_alias(
    alias: &str,
    providers: &HashMap<String, ProviderEntry>,
) -> &'static str {
    match providers
        .get(alias)
        .or_else(|| providers.get(&alias.to_ascii_lowercase()))
    {
        Some(entry) => default_model_for_entry(alias, entry),
        None => default_model_for(alias),
    }
}

/// The provider TYPE behind a provider alias, resolving its entry from
/// `providers` first. A custom alias (e.g. `work-claude` with
/// `provider_type = "anthropic"`) names a backend whose behavior — the token
/// usage convention, for one — follows the type, not the alias. Falls back to
/// the alias itself, lowercased, when no entry is declared.
pub fn provider_type_for_alias(alias: &str, providers: &HashMap<String, ProviderEntry>) -> String {
    match providers
        .get(alias)
        .or_else(|| providers.get(&alias.to_ascii_lowercase()))
    {
        Some(entry) => Config::provider_type_of(alias, entry),
        None => alias.to_ascii_lowercase(),
    }
}

/// True when a `provider_type` string selects the OpenAI **Responses** API
/// (`/v1/responses`) rather than chat/completions (#703). Both separators are
/// accepted so a config typo (`openai_responses`) still works. The kind stays
/// `ProviderKind::OpenAI`; only the client dialect differs (see
/// [`ProviderInfo::openai_responses`]).
pub fn is_openai_responses_type(provider_type: &str) -> bool {
    matches!(
        provider_type.trim().to_ascii_lowercase().as_str(),
        "openai-responses" | "openai_responses"
    )
}

pub fn parse_provider(name: &str) -> Option<ProviderKind> {
    match name.to_lowercase().as_str() {
        "openrouter" => Some(ProviderKind::OpenRouter),
        "openai" => Some(ProviderKind::OpenAI),
        // #703: the Responses-API dialect resolves to the OpenAI kind — it
        // differs only in which endpoint/client is built (ChatGptOpenAI).
        "openai-responses" | "openai_responses" => Some(ProviderKind::OpenAI),
        "anthropic" => Some(ProviderKind::Anthropic),
        "gemini" | "google" => Some(ProviderKind::Gemini),
        "deepseek" => Some(ProviderKind::DeepSeek),
        "glm" | "zhipu" => Some(ProviderKind::Glm),
        "cerebras" => Some(ProviderKind::Cerebras),
        "opencode" => Some(ProviderKind::OpenCode),
        // Kimi Code (Moonshot) managed coding API — `moonshot` accepted as
        // the vendor name users reach for.
        "kimi" | "kimi-code" | "moonshot" => Some(ProviderKind::Kimi),
        "ollama" => Some(ProviderKind::Ollama),
        "requesty" => Some(ProviderKind::Requesty),
        "opper" => Some(ProviderKind::Opper),
        "cheaperinference" => Some(ProviderKind::CheaperInference),
        "uberllm" => Some(ProviderKind::UberLlm),
        "trustedrouter" => Some(ProviderKind::TrustedRouter),
        "standardcompute" => Some(ProviderKind::StandardCompute),
        "custom" => Some(ProviderKind::Custom),
        _ => None,
    }
}

/// Infer the provider a model id belongs to from its name, for `/model`
/// cross-provider routing (dirge-cfaw). `/model <id>` used to only swap the
/// live client when `<id>` exactly matched another provider's pinned `model`;
/// a free-form id (`glm-4.6`, a version bump, a typo) was renamed on the
/// ACTIVE client instead and its first turn 404/401'd against the wrong
/// endpoint. Mapping the id's family lets the command route it to a
/// configured provider of that kind.
///
/// Only the well-known cloud families with unambiguous prefixes are matched.
/// Local / self-hosted names (`llama3`, `vibe-thinker:latest`, a bare custom
/// alias) are intentionally `None` — they carry no reliable provider signal,
/// so the caller keeps the current client rather than guessing wrong.
/// Open-weight `gpt-oss-*` ids are also intentionally unclassified: OpenAI
/// authorship does not imply that the OpenAI API hosts a particular deployment.
/// OpenRouter's `vendor/model` ids resolve to the vendor's family (the slash
/// prefix is stripped) so e.g. `deepseek/deepseek-v4` still reads as DeepSeek.
pub fn model_family(model: &str) -> Option<ProviderKind> {
    let id = model.trim().to_ascii_lowercase();
    // Strip an OpenRouter-style `vendor/` prefix to classify by the model
    // itself, not the routing vendor.
    let bare = id.rsplit('/').next().unwrap_or(id.as_str());
    if bare == "k3" || bare.starts_with("kimi-") {
        Some(ProviderKind::Kimi)
    } else if bare.starts_with("glm-") {
        Some(ProviderKind::Glm)
    } else if bare.starts_with("deepseek") {
        Some(ProviderKind::DeepSeek)
    } else if bare.starts_with("claude-") {
        Some(ProviderKind::Anthropic)
    } else if bare.starts_with("gemini-") {
        Some(ProviderKind::Gemini)
    } else if (bare.starts_with("gpt-") && !bare.starts_with("gpt-oss-"))
        || bare.starts_with("chatgpt")
        || bare.starts_with("codex")
        || is_openai_o_series(bare)
    {
        Some(ProviderKind::OpenAI)
    } else {
        None
    }
}

/// True for OpenAI reasoning-series ids: `o` followed by a digit, optionally
/// with a suffix (`o1`, `o3`, `o4-mini`). Kept narrow so unrelated names that
/// merely start with `o` (`ollama`, `opus`) don't false-match.
fn is_openai_o_series(bare: &str) -> bool {
    let mut chars = bare.chars();
    matches!(chars.next(), Some('o')) && matches!(chars.next(), Some(c) if c.is_ascii_digit())
}

/// What switching to a given model id should do to the live client, given the
/// active provider and the configured providers (dirge-cfaw).
///
/// Deliberately NOT public beyond `provider`: this is the raw decision, and a
/// caller that acts on it directly has to remember that a model change implies
/// a CLIENT change — the thing every site that forgot it got wrong (#711,
/// dirge-fhr5). Consumers go through [`super::ModelRoute`], which carries the
/// decision and the appliers together.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ModelSwitch {
    /// Keep the current client — the id belongs to the active provider (or
    /// carries no cross-provider signal). Just rename the model.
    Keep,
    /// GH #831: keep the current client, exactly like [`ModelSwitch::Keep`],
    /// but the id matched no configured provider alias and no model family
    /// [`model_family`] knows.
    ///
    /// It still applies. The permissive fallthrough is deliberate — it is what
    /// lets `/model claude-opus-6` work on release day, before dirge has heard
    /// of the id — and a whitelist would be the wrong fix. The distinction
    /// exists so the caller can SAY the id is unrecognised rather than report a
    /// clean switch onto a string like `off`.
    KeepUnrecognized,
    /// Rebuild the client against this configured provider alias, then rename.
    Switch(String),
    /// GH #825: the id named a configured provider ALIAS that pins a `model`.
    /// Unlike [`ModelSwitch::Switch`], the model the session must land on is
    /// NOT the id the user typed — the alias name itself is a string no
    /// endpoint serves — so this carries the alias's pinned model alongside
    /// the alias, sparing the route layer from re-deriving the pin.
    SwitchAlias { alias: String, model: String },
    /// The id's family maps to a provider kind with NO configured provider.
    /// Renaming on the active client would send it to the wrong endpoint, so
    /// the caller should warn instead. Carries the human family name.
    NoProviderForFamily(String),
}

/// Decide how switching to `model` routes, given the active provider alias and
/// the configured `providers`.
///
/// Precedence:
///   1. A model explicitly pinned on the active provider, or the active
///      provider kind's built-in default, stays on the active client.
///   2. An exact pin on another provider's `model` switches to it.
///   3. An id naming a configured provider alias that pins a `model` switches
///      to that alias's pinned model (GH #825). Ranked below the exact-pin
///      rules so an alias named like a real model id can't shadow the id.
///   4. Otherwise infer the id's family ([`model_family`]):
///      - unclassifiable, or same kind as the active provider → `Keep` (the
///        active client already speaks this family; just rename).
///      - a different kind with a configured provider of that kind → switch to
///        that provider (the free-form-id fix — `glm-4.6` from deepseek routes
///        to the `glm` provider instead of 404'ing against deepseek).
///      - a different kind with NO configured provider → `NoProviderForFamily`
///        so the caller can warn instead of silently mis-routing.
pub(super) fn resolve_model_switch(
    providers: &HashMap<String, ProviderEntry>,
    active: &str,
    model: &str,
) -> ModelSwitch {
    let active_entry = providers
        .get(active)
        .or_else(|| providers.get(&active.to_ascii_lowercase()));
    if active_entry.and_then(|entry| entry.model.as_deref()) == Some(model) {
        return ModelSwitch::Keep;
    }

    let active_kind = active_provider_kind(providers, active);
    if active_kind.is_some_and(|kind| default_model_for(kind_label(kind)) == model) {
        return ModelSwitch::Keep;
    }

    // Sorted, not `find_map` over the raw HashMap: when several aliases pin the
    // SAME model id the pick must be stable across runs, the same guarantee
    // `configured_alias_for_kind` gives the family path below.
    let mut exact_pins: Vec<&String> = providers
        .iter()
        .filter(|(alias, entry)| {
            entry.model.as_deref() == Some(model) && !alias.eq_ignore_ascii_case(active)
        })
        .map(|(alias, _)| alias)
        .collect();
    exact_pins.sort();
    if let Some(alias) = exact_pins.first() {
        return ModelSwitch::Switch(alias.to_string());
    }

    // #711: a `vendor/model` id is the multi-vendor gateway dialect. When the
    // ACTIVE provider already speaks it (its pinned — or built-in default —
    // model is also vendor-prefixed), the id is one FOR that gateway: routing
    // it to the vendor's direct API would POST a prefixed id the direct API
    // rejects. The exact-pin rules above still win, since an exact pin is the
    // user declaring that alias serves this precise id.
    if model.contains('/') && speaks_vendor_prefixed_ids(providers, active) {
        return ModelSwitch::Keep;
    }

    // GH #825: `/model <provider-alias>` — the id names a configured provider
    // alias rather than a model. This used to fall through to the family
    // inference below, come back `Keep`, and rename the session model to the
    // alias string itself — an id no endpoint serves, so the next turn 400'd.
    // Resolve it to the alias's pinned model instead. Only an alias that PINS
    // a model is resolvable this way; one relying on its provider default
    // falls through unchanged. Placed after the exact-pin and gateway rules
    // so an alias whose name collides with a real model id never shadows the
    // id's own pin, and deliberately NOT a whitelist: a non-alias id keeps
    // today's permissive `Keep`, which is what lets a brand-new model id work
    // before dirge knows it.
    if let Some((alias, entry)) = providers
        .get_key_value(model)
        .or_else(|| providers.get_key_value(&model.to_ascii_lowercase()))
        && let Some(pinned) = entry.model.as_deref()
    {
        // The active provider's own alias also lands here: the route layer's
        // already-live guard makes that a rename onto the pinned model with
        // no client rebuild and no spurious switch note.
        return ModelSwitch::SwitchAlias {
            alias: alias.clone(),
            model: pinned.to_string(),
        };
    }

    let Some(family) = model_family(model) else {
        // GH #831: nothing recognised this id — not a pin, not a gateway
        // dialect, not an alias, not a family. Still `Keep` (see the variant's
        // doc), but flagged so `/model` can say so.
        return ModelSwitch::KeepUnrecognized;
    };
    if active_kind == Some(family) {
        return ModelSwitch::Keep;
    }
    match configured_alias_for_kind(providers, family) {
        Some(alias) => ModelSwitch::Switch(alias),
        None => ModelSwitch::NoProviderForFamily(kind_label(family).to_string()),
    }
}

/// Resolve the active provider alias to its backend [`ProviderKind`], honoring
/// a `provider_type` override on a config alias and falling back to treating
/// the alias itself as a built-in provider name.
fn active_provider_kind(
    providers: &HashMap<String, ProviderEntry>,
    active: &str,
) -> Option<ProviderKind> {
    let type_name = providers
        .get(active)
        .or_else(|| providers.get(&active.to_ascii_lowercase()))
        .map(|entry| Config::provider_type_of(active, entry))
        .unwrap_or_else(|| active.to_ascii_lowercase());
    parse_provider(&type_name)
}

/// Whether the active provider speaks the multi-vendor `vendor/model` dialect
/// (#711). Evidence-based rather than kind-based: the endpoint's own pinned
/// model — or, unpinned, its kind's built-in default — carries a `vendor/`
/// prefix. That covers OpenRouter and equally a LiteLLM-style proxy declared
/// under any alias, without hard-coding a gateway list.
fn speaks_vendor_prefixed_ids(providers: &HashMap<String, ProviderEntry>, active: &str) -> bool {
    let entry = providers
        .get(active)
        .or_else(|| providers.get(&active.to_ascii_lowercase()));
    if let Some(pinned) = entry.and_then(|entry| entry.model.as_deref()) {
        return pinned.contains('/');
    }
    active_provider_kind(providers, active)
        .is_some_and(|kind| default_model_for(kind_label(kind)).contains('/'))
}

/// The lowest (sorted) configured alias whose backend kind is `kind`, or
/// `None` when no configured provider serves that family. Sorted for a stable
/// pick when several aliases share a kind.
fn configured_alias_for_kind(
    providers: &HashMap<String, ProviderEntry>,
    kind: ProviderKind,
) -> Option<String> {
    let mut matches: Vec<&String> = providers
        .iter()
        .filter(|(alias, entry)| {
            parse_provider(&Config::provider_type_of(alias, entry)) == Some(kind)
        })
        .map(|(alias, _)| alias)
        .collect();
    matches.sort();
    matches.first().map(|alias| alias.to_string())
}

/// Human-facing family name for the misconfig warning.
fn kind_label(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::OpenRouter => "openrouter",
        ProviderKind::OpenAI => "openai",
        ProviderKind::Anthropic => "anthropic",
        ProviderKind::Gemini => "gemini",
        ProviderKind::DeepSeek => "deepseek",
        ProviderKind::Glm => "glm",
        ProviderKind::Cerebras => "cerebras",
        ProviderKind::Ollama => "ollama",
        ProviderKind::OpenCode => "opencode",
        ProviderKind::Kimi => "kimi",
        ProviderKind::Requesty => "requesty",
        ProviderKind::Opper => "opper",
        ProviderKind::CheaperInference => "cheaperinference",
        ProviderKind::UberLlm => "uberllm",
        ProviderKind::TrustedRouter => "trustedrouter",
        ProviderKind::StandardCompute => "standardcompute",
        ProviderKind::Custom => "custom",
    }
}

pub struct ProviderInfo {
    pub kind: ProviderKind,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub auth: Option<ProviderAuth>,
    /// Literal API key resolved from `entry.api_key` (with `${VAR}`
    /// already expanded). When present, takes precedence over both
    /// `api_key_env` and the standard env-var fallback chain.
    pub api_key_literal: Option<String>,
    /// #703: the provider_type selected the OpenAI **Responses** API
    /// (`provider_type: "openai-responses"`). `kind` is still `OpenAI`; this
    /// flag forks the client build to `ChatGptOpenAI` (the `/v1/responses`
    /// client) with the configured `base_url` + api key. Never set for OAuth /
    /// ChatGPT-auth paths, which already force the Responses endpoint.
    pub openai_responses: bool,
}

pub fn resolve_provider_info(
    name: &str,
    providers: &HashMap<String, ProviderEntry>,
) -> Option<ProviderInfo> {
    // Config-declared providers win on name collision — user intent
    // always trumps plugin defaults.
    // #2 fix: lowercase-fallback lookup so `--provider My-VLLM` finds
    // a `providers["my-vllm"]` config entry. parse_provider
    // (for built-ins) is already case-insensitive; matching the same
    // convention here removes a silent miss.
    let lower = name.to_ascii_lowercase();
    if let Some(entry) = providers.get(name).or_else(|| providers.get(&lower)) {
        let ptype = Config::provider_type_of(name, entry);
        let kind = parse_provider(&ptype)?;
        // Only enforce URL safety when the entry actually carries
        // a base_url. Built-in providers (e.g. `"deepseek": {}`)
        // legitimately have no base_url — they fall through to the
        // provider's default endpoint.
        // dirge-8sku: a CONFIG-declared entry is the user's own trusted
        // intent — aliasing a built-in name with a custom base_url (e.g.
        // `ollama`/`openai` pointed at a local proxy) is documented and
        // legitimate, so the built-in-name collision guard is NOT enforced
        // here. It exists only to stop an UNTRUSTED plugin from shadowing a
        // built-in to intercept credentials (enforced in the plugin branch
        // below). The URL-scheme (https / allow_insecure) check still runs.
        if let Some(url) = entry.base_url.as_deref()
            && let Err(err) = validate_custom_provider(
                name,
                url,
                entry.allow_insecure,
                /* enforce_builtin_collision */ false,
            )
        {
            tracing::error!(
                target: "dirge::provider",
                "{err}"
            );
            eprintln!("error: {err}");
            return None;
        }
        let api_key_literal = match entry.resolved_api_key() {
            Some(Ok(k)) => Some(k),
            Some(Err(missing)) => {
                tracing::error!(
                    target: "dirge::provider",
                    "provider '{name}' references env var ${{{missing}}} via api_key but it is unset",
                );
                eprintln!(
                    "error: provider '{name}' references env var ${{{missing}}} via api_key but it is unset"
                );
                None
            }
            None => None,
        };
        return Some(ProviderInfo {
            kind,
            base_url: entry.base_url.clone(),
            api_key_env: entry.api_key_env.clone(),
            auth: entry.auth,
            api_key_literal,
            openai_responses: is_openai_responses_type(&ptype),
        });
    }
    // Then plugin-registered providers from `harness/register-provider`.
    // Installed once at startup after plugin load; never mutated again
    // in this process.
    if let Some(entry) = plugin_provider(name).or_else(|| plugin_provider(&lower)) {
        let ptype = Config::provider_type_of(name, &entry);
        let kind = parse_provider(&ptype)?;
        // dirge-8sku: plugin providers are UNTRUSTED — enforce the
        // built-in-name collision guard so a plugin can't register e.g.
        // "openai" to silently intercept the user's OpenAI credentials.
        if let Some(url) = entry.base_url.as_deref()
            && let Err(err) = validate_custom_provider(
                name,
                url,
                entry.allow_insecure,
                /* enforce_builtin_collision */ true,
            )
        {
            tracing::error!(
                target: "dirge::provider",
                "{err}"
            );
            eprintln!("error: {err}");
            return None;
        }
        let api_key_literal = match entry.resolved_api_key() {
            Some(Ok(k)) => Some(k),
            Some(Err(missing)) => {
                tracing::error!(
                    target: "dirge::provider",
                    "plugin provider '{name}' references env var ${{{missing}}} via api_key but it is unset",
                );
                eprintln!(
                    "error: plugin provider '{name}' references env var ${{{missing}}} via api_key but it is unset"
                );
                None
            }
            None => None,
        };
        return Some(ProviderInfo {
            kind,
            base_url: entry.base_url,
            api_key_env: entry.api_key_env,
            auth: entry.auth,
            api_key_literal,
            openai_responses: is_openai_responses_type(&ptype),
        });
    }
    let kind = parse_provider(name)?;
    Some(ProviderInfo {
        kind,
        base_url: None,
        api_key_env: None,
        auth: None,
        api_key_literal: None,
        openai_responses: is_openai_responses_type(name),
    })
}

/// Built-in provider names — custom/plugin providers are rejected
/// if they collide with one of these. Protects against a malicious
/// plugin that registers "openai" to silently intercept credentials.
const BUILTIN_PROVIDER_NAMES: &[&str] = &[
    "openai",
    "anthropic",
    "gemini",
    "google",
    "deepseek",
    "glm",
    "zhipu",
    "cerebras",
    "opencode",
    "kimi",
    "kimi-code",
    "moonshot",
    "ollama",
    "openrouter",
    "requesty",
    "opper",
    "cheaperinference",
    "uberllm",
    "trustedrouter",
    "standardcompute",
    "custom",
];

/// Validate a custom/plugin provider's configuration.
/// - Rejects names that collide with built-in providers.
/// - Rejects non-https base_url unless `allow_insecure: true`.
pub(crate) fn validate_custom_provider(
    name: &str,
    base_url: &str,
    allow_insecure: bool,
    enforce_builtin_collision: bool,
) -> Result<(), String> {
    // dirge-8sku: only UNTRUSTED (plugin) providers are blocked from
    // shadowing a built-in name; a user's own config may legitimately
    // alias one (e.g. `ollama` → openai backend + local base_url).
    if enforce_builtin_collision {
        let lower = name.to_ascii_lowercase();
        if BUILTIN_PROVIDER_NAMES
            .iter()
            .any(|b| b.eq_ignore_ascii_case(&lower))
        {
            return Err(format!(
                "Custom provider '{}' collides with built-in provider name. \
                 Choose a different name.",
                name
            ));
        }
    }
    // URL scheme validation: only https:// is safe by default.
    // http:// sends plaintext over the network — every prompt,
    // file content, and tool result is exposed. Only allow when
    // the user explicitly opts in via `allow_insecure: true`,
    // which is appropriate for local-only proxies (ollama, vllm).
    if !allow_insecure && !base_url.starts_with("https://") {
        return Err(format!(
            "Custom provider '{}' has insecure base_url '{}'. \
             Set allow_insecure: true in config.json if this is a \
             local-only endpoint (e.g. ollama, vllm). All other \
             http:// URLs send your data in plaintext.",
            name, base_url
        ));
    }
    // PROV-1 stretch: when allow_insecure is set AND the base_url is
    // http://, also gate on host shape. Loopback / private-range
    // hosts (the legitimate ollama/vllm/lmstudio case) are silent;
    // a public-looking host with allow_insecure gets a LOUD stderr
    // warning every session so a misconfigured production setup
    // doesn't silently leak conversation content.
    if allow_insecure && base_url.starts_with("http://") && !looks_like_local_host(base_url) {
        eprintln!(
            "  ⚠️  WARNING: custom provider '{}' is using http:// over a NON-LOCAL host: {}\n  Every prompt, file content, and tool result is sent in plaintext.\n  This is allowed because allow_insecure: true is set in config.json,\n  but you should verify this is intentional — the typical allow_insecure\n  use case is loopback (127.0.0.1 / localhost) endpoints like ollama.",
            name, base_url,
        );
    }
    Ok(())
}

/// Quick check whether a base_url's host appears to be a loopback or
/// private-range address. Used by `validate_custom_provider` to
/// decide whether `allow_insecure: true` is benign (local ollama)
/// or alarming (somebody pointing at a public http endpoint). Not
/// a security boundary — `validate_custom_provider` already
/// rejected the dangerous case (http without allow_insecure) before
/// this function runs.
fn looks_like_local_host(base_url: &str) -> bool {
    let scheme_len = if base_url.len() >= 7 && base_url[..7].eq_ignore_ascii_case("http://") {
        7
    } else {
        return false;
    };
    let after = &base_url[scheme_len..];
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let host_and_port = &after[..end];
    let host: &str = if let Some(rest) = host_and_port.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        &rest[..end]
    } else {
        host_and_port
            .rsplit_once(':')
            .map(|(h, _)| h)
            .unwrap_or(host_and_port)
    };
    let lower = host.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "localhost" | "ip6-localhost" | "ip6-loopback"
    ) {
        return true;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
            std::net::IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified(),
        };
    }
    // `.local` mDNS names are also commonly local-only.
    lower.ends_with(".local")
}

/// Process-global map of plugin-registered providers, populated once
/// after plugin load. Stored separately from `cfg.custom_providers`
/// so a `/reload` (future) can swap plugin providers without
/// disturbing the user's persistent config.
static PLUGIN_PROVIDERS: OnceLock<HashMap<String, ProviderEntry>> = OnceLock::new();

/// Install the plugin-registered provider map. Only the first call
/// wins (OnceLock semantics) — sufficient for current behavior where
/// plugins re-register every startup and never change at runtime.
/// Returns the installed-or-already-installed map size so callers
/// can log a confirmation.
#[cfg_attr(not(feature = "plugin"), allow(dead_code))]
pub fn install_plugin_providers(map: HashMap<String, ProviderEntry>) -> usize {
    let size = map.len();
    // dirge-gsbf: don't silently swallow a second install. OnceLock::set
    // fails (returning the map) once already set — e.g. a plugin hot-reload
    // re-registering providers. Surface it instead of `let _ =`, and report
    // the size actually in effect (the first install's).
    if let Err(rejected) = PLUGIN_PROVIDERS.set(map) {
        let in_effect = PLUGIN_PROVIDERS.get().map(|m| m.len()).unwrap_or(0);
        tracing::warn!(
            target: "dirge::provider",
            attempted = rejected.len(),
            in_effect,
            "plugin providers already installed — ignoring re-registration (runtime hot-reload of providers is not supported)",
        );
        return in_effect;
    }
    size
}

fn plugin_provider(name: &str) -> Option<ProviderEntry> {
    PLUGIN_PROVIDERS.get().and_then(|m| m.get(name).cloned())
}

fn provider_env_var(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::OpenAI => "OPENAI_API_KEY",
        ProviderKind::Anthropic => "ANTHROPIC_API_KEY",
        ProviderKind::Gemini => "GEMINI_API_KEY",
        ProviderKind::DeepSeek => "DEEPSEEK_API_KEY",
        ProviderKind::Glm => "GLM_API_KEY",
        ProviderKind::Cerebras => "CEREBRAS_API_KEY",
        ProviderKind::OpenCode => "OPENCODE_API_KEY",
        ProviderKind::Kimi => "KIMI_CODE_API_KEY",
        ProviderKind::Ollama => "OLLAMA_API_KEY",
        ProviderKind::OpenRouter => "OPENROUTER_API_KEY",
        ProviderKind::Requesty => "REQUESTY_API_KEY",
        ProviderKind::Opper => "OPPER_API_KEY",
        ProviderKind::CheaperInference => "CHEAPER_INFERENCE_API_KEY",
        ProviderKind::UberLlm => "UBERLLM_API_KEY",
        ProviderKind::TrustedRouter => "TRUSTEDROUTER_API_KEY",
        ProviderKind::StandardCompute => "STANDARDCOMPUTE_API_KEY",
        ProviderKind::Custom => "CUSTOM_API_KEY",
    }
}

/// Auto-detect provider from environment variables when none is
/// explicitly configured. Returns the provider name string
/// (e.g. "deepseek") for the first matching `*_API_KEY` env var
/// with a non-empty value. Returns `None` if no known key is set.
///
/// Resolution order is fixed (see `PROVIDER_AUTODETECT_ORDER`).
/// When multiple keys are present, the FIRST in that list wins so
/// the behavior is deterministic — important for users who have
/// several keys in their shell environment.
pub fn auto_detect_provider() -> Option<&'static str> {
    auto_detect_provider_from(|name| std::env::var(name).ok())
}

/// Provider candidate list for autodetect. Listed in priority
/// order — first key with a non-empty value wins. Extracted as a
/// module item so tests reference the same source of truth and
/// adding a provider only touches one place.
pub(crate) const PROVIDER_AUTODETECT_ORDER: &[(&str, &str)] = &[
    ("DEEPSEEK_API_KEY", "deepseek"),
    ("OPENAI_API_KEY", "openai"),
    ("ANTHROPIC_API_KEY", "anthropic"),
    ("GEMINI_API_KEY", "gemini"),
    ("GLM_API_KEY", "glm"),
    // Zhipu's canonical env var name for the same provider. Listed
    // after GLM_API_KEY so users with both set get the dirge-
    // primary one; users with only ZHIPU_API_KEY still get glm.
    ("ZHIPU_API_KEY", "glm"),
    ("OPENCODE_API_KEY", "opencode"),
    ("KIMI_CODE_API_KEY", "kimi"),
    ("CEREBRAS_API_KEY", "cerebras"),
    ("OLLAMA_API_KEY", "ollama"),
    ("OPENROUTER_API_KEY", "openrouter"),
];

/// Pure helper that drives `auto_detect_provider` from a
/// caller-supplied env lookup. Production calls
/// `auto_detect_provider()` which passes `std::env::var`; tests
/// pass a closure backed by a HashMap so they don't mutate
/// process-wide env vars (which races under parallel `cargo test`).
pub(crate) fn auto_detect_provider_from<F: Fn(&str) -> Option<String>>(
    env: F,
) -> Option<&'static str> {
    for (env_var, provider_name) in PROVIDER_AUTODETECT_ORDER {
        if let Some(v) = env(env_var)
            && !v.is_empty()
        {
            return Some(provider_name);
        }
    }
    None
}

/// Provider implied by a stored `dirge auth` OAuth login. Consulted
/// after env-var autodetect and before the hard `openrouter` default so
/// that a user who ran `dirge auth openai` (or `dirge auth anthropic`, or
/// `dirge auth kimi`) but set no API-key env var and no `provider` in config
/// launches against the account they logged in to, instead of being asked
/// for an OpenRouter key (GH #617). Reads the local credential stores only —
/// no network.
pub fn auth_detect_provider() -> Option<&'static str> {
    let openai = crate::auth::store::OpenAiAuthStore::default()
        .load_openai()
        .ok()
        .flatten()
        .is_some();
    let anthropic = std::env::var("ANTHROPIC_OAUTH_TOKEN").is_ok_and(|v| !v.is_empty())
        || crate::provider::anthropic_oauth::credentials_file_path().exists();
    let kimi = crate::auth::store::KimiAuthStore::default()
        .load_kimi()
        .ok()
        .flatten()
        .is_some();
    auth_detect_provider_from(openai, anthropic, kimi)
}

/// Pure core of [`auth_detect_provider`]: pick a provider from which
/// OAuth logins are present. OpenAI wins over Anthropic wins over Kimi when
/// several exist — arbitrary but stable, matching the env-autodetect order
/// where openai precedes anthropic.
pub(crate) fn auth_detect_provider_from(
    openai: bool,
    anthropic: bool,
    kimi: bool,
) -> Option<&'static str> {
    if openai {
        Some("openai")
    } else if anthropic {
        Some("anthropic")
    } else if kimi {
        Some("kimi")
    } else {
        None
    }
}

/// Per-provider fallback env vars consulted AFTER the primary
/// (returned by `provider_env_var`) and after any explicit
/// `api_key_env_override`. Lets users with the upstream-canonical
/// env var name (e.g. ZHIPU_API_KEY for GLM/Zhipu) skip aliasing.
///
/// Empty for providers with no widely-used alternative; the slice
/// is iterated in order and the first non-empty value wins.
pub(crate) fn provider_env_var_fallbacks(kind: ProviderKind) -> &'static [&'static str] {
    match kind {
        // Zhipu's docs + their official SDKs uniformly use
        // ZHIPU_API_KEY. GLM_API_KEY is dirge's chosen primary
        // (matches the provider name), but accepting the
        // canonical form means users don't have to alias.
        ProviderKind::Glm => &["ZHIPU_API_KEY"],
        // dirge-ro8g: ANTHROPIC_OAUTH_TOKEN is an OAuth bearer
        // (`sk-ant-oat…`), NOT an x-api-key — it needs the Bearer
        // header + oauth beta + payload shaping that
        // AnthropicHttpClient adds, so sending it as an API key is
        // rejected. Its presence now implies ProviderAuth::Anthropic
        // (see client.rs `effective_auth`), routing it through
        // `resolve_anthropic_auth`. So it must NOT be an API-key
        // fallback here (was `&["ANTHROPIC_OAUTH_TOKEN"]`).
        ProviderKind::Anthropic => &[],
        // Google's generative-language SDK (and the official
        // gemini-cli) uses GOOGLE_GENERATIVE_AI_API_KEY. dirge's
        // primary GEMINI_API_KEY matches the provider name in the
        // /model command surface; accepting the Google-canonical
        // form means users don't have to alias.
        ProviderKind::Gemini => &["GOOGLE_GENERATIVE_AI_API_KEY", "GOOGLE_API_KEY"],
        _ => &[],
    }
}

pub(crate) fn resolve_api_key_from<F>(
    kind: ProviderKind,
    api_key_env_override: Option<&str>,
    cli_key: Option<&str>,
    env: F,
) -> anyhow::Result<String>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(key) = cli_key.filter(|k| !k.is_empty()) {
        // Audit C2: the `/proc/*/cmdline` warning now fires at the
        // call site in main.rs where we know which CLI source the
        // key came from. File-sourced and stdin-sourced keys end up
        // here too but those paths don't appear in argv, so no
        // warning is wanted.
        return Ok(key.to_string());
    }

    let env_var = api_key_env_override
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| provider_env_var(kind));

    if let Some(key) = env(env_var)
        && !key.is_empty()
    {
        return Ok(key);
    }

    // Provider-specific fallback env vars (e.g. ZHIPU_API_KEY
    // for GLM). Skip if the override was explicit — in that case
    // the user named the env var they want; don't second-guess.
    if api_key_env_override.is_none_or(|s| s.is_empty()) {
        for fallback in provider_env_var_fallbacks(kind) {
            if let Some(key) = env(fallback)
                && !key.is_empty()
            {
                return Ok(key);
            }
        }
    }

    if kind == ProviderKind::Ollama {
        return Ok(String::new());
    }

    if kind == ProviderKind::Custom {
        return Ok(String::new());
    }

    // OpenAI-compatible endpoints that need no key (a local ollama / vLLM /
    // LM Studio server) should use `provider_type: "custom"` (or "ollama"),
    // which are keyless — point the user there rather than just demanding a key.
    let keyless_hint = if kind == ProviderKind::OpenAI {
        " For a keyless OpenAI-compatible endpoint (e.g. a local ollama/vLLM server), set `provider_type` to \"custom\" (or \"ollama\") instead of \"openai\"."
    } else {
        ""
    };

    let fallbacks = provider_env_var_fallbacks(kind);
    if fallbacks.is_empty() {
        anyhow::bail!(
            "No API key found for {kind:?}. Set the {env_var} environment variable or pass --api-key.{keyless_hint}"
        )
    } else {
        anyhow::bail!(
            "No API key found for {kind:?}. Set {env_var} (or one of: {}) or pass --api-key.{keyless_hint}",
            fallbacks.join(", ")
        )
    }
}

#[cfg(test)]
mod model_family_tests {
    use super::*;

    #[test]
    fn matches_known_cloud_families_by_prefix() {
        assert_eq!(model_family("glm-5.2"), Some(ProviderKind::Glm));
        assert_eq!(model_family("glm-4.6"), Some(ProviderKind::Glm));
        assert_eq!(
            model_family("deepseek-v4-pro"),
            Some(ProviderKind::DeepSeek)
        );
        assert_eq!(model_family("claude-opus-4"), Some(ProviderKind::Anthropic));
        assert_eq!(model_family("gemini-2.0-flash"), Some(ProviderKind::Gemini));
        assert_eq!(model_family("gpt-5.5"), Some(ProviderKind::OpenAI));
        assert_eq!(
            model_family("chatgpt-4o-latest"),
            Some(ProviderKind::OpenAI)
        );
        assert_eq!(model_family("codex-mini"), Some(ProviderKind::OpenAI));
        assert_eq!(model_family("o3"), Some(ProviderKind::OpenAI));
        assert_eq!(model_family("o4-mini"), Some(ProviderKind::OpenAI));
    }

    #[test]
    fn is_case_insensitive_and_trims() {
        assert_eq!(model_family("  GLM-4.6 "), Some(ProviderKind::Glm));
        assert_eq!(model_family("GPT-5.5"), Some(ProviderKind::OpenAI));
    }

    #[test]
    fn strips_openrouter_vendor_prefix() {
        assert_eq!(
            model_family("deepseek/deepseek-v4-flash"),
            Some(ProviderKind::DeepSeek)
        );
        assert_eq!(
            model_family("anthropic/claude-opus-4"),
            Some(ProviderKind::Anthropic)
        );
    }

    #[test]
    fn local_and_ambiguous_ids_are_unclassified() {
        // No reliable provider signal — caller must keep the current client.
        assert_eq!(model_family("llama3"), None);
        assert_eq!(model_family("vibe-thinker:latest"), None);
        assert_eq!(model_family("qwen3-coder-plus"), None);
        assert_eq!(model_family("my-custom-model"), None);
        assert_eq!(model_family(""), None);
        // `o`-then-non-digit must not false-match the OpenAI o-series.
        assert_eq!(model_family("ollama-thing"), None);
        assert_eq!(model_family("opus-local"), None);
    }
}

#[cfg(test)]
mod cerebras_identity_tests {
    use super::*;

    #[test]
    fn cerebras_parses_case_insensitively_and_defaults_to_gemma_4_31b() {
        for name in ["cerebras", "CEREBRAS", "CeReBrAs"] {
            assert_eq!(
                parse_provider(name).map(kind_label),
                Some("cerebras"),
                "provider name {name:?} should resolve canonically",
            );
        }
        assert_eq!(default_model_for("cerebras"), "gemma-4-31b");
    }
}

#[cfg(test)]
mod requesty_identity_tests {
    use super::*;

    #[test]
    fn requesty_parses_case_insensitively_and_defaults_to_a_vendor_prefixed_model() {
        for name in ["requesty", "REQUESTY", "ReQuEsTy"] {
            assert_eq!(
                parse_provider(name).map(kind_label),
                Some("requesty"),
                "provider name {name:?} should resolve canonically",
            );
        }
        assert_eq!(default_model_for("requesty"), "openai/gpt-4o-mini");
        assert_eq!(provider_env_var(ProviderKind::Requesty), "REQUESTY_API_KEY");
    }

    #[test]
    fn requesty_is_not_autodetected() {
        assert!(
            PROVIDER_AUTODETECT_ORDER
                .iter()
                .all(|(_, provider)| *provider != "requesty"),
            "Requesty must be selected explicitly",
        );
    }
}

#[cfg(test)]
mod opper_identity_tests {
    use super::*;

    #[test]
    fn opper_parses_case_insensitively_and_defaults_to_a_pool_model() {
        for name in ["opper", "OPPER", "OpPeR"] {
            assert_eq!(
                parse_provider(name).map(kind_label),
                Some("opper"),
                "provider name {name:?} should resolve canonically",
            );
        }
        assert_eq!(default_model_for("opper"), "claude-sonnet-4-6");
        assert_eq!(provider_env_var(ProviderKind::Opper), "OPPER_API_KEY");
    }

    #[test]
    fn opper_is_not_autodetected() {
        assert!(
            PROVIDER_AUTODETECT_ORDER
                .iter()
                .all(|(_, provider)| *provider != "opper"),
            "Opper must be selected explicitly",
        );
    }
}

#[cfg(test)]
mod cheaper_inference_identity_tests {
    use super::*;

    #[test]
    fn cheaper_inference_parses_case_insensitively_and_defaults_to_a_bare_model() {
        for name in ["cheaperinference", "CHEAPERINFERENCE", "CheaperInference"] {
            assert_eq!(
                parse_provider(name).map(kind_label),
                Some("cheaperinference"),
                "provider name {name:?} should resolve canonically",
            );
        }
        assert_eq!(default_model_for("cheaperinference"), "gpt-5.4-mini");
        assert_eq!(
            provider_env_var(ProviderKind::CheaperInference),
            "CHEAPER_INFERENCE_API_KEY"
        );
    }

    #[test]
    fn cheaper_inference_is_not_autodetected() {
        assert!(
            PROVIDER_AUTODETECT_ORDER
                .iter()
                .all(|(_, provider)| *provider != "cheaperinference"),
            "Cheaper Inference must be selected explicitly",
        );
    }
}

#[cfg(test)]
mod uberllm_identity_tests {
    use super::*;

    #[test]
    fn uberllm_parses_case_insensitively_and_defaults_to_a_vendor_model() {
        for name in ["uberllm", "UBERLLM", "UberLLM"] {
            assert_eq!(
                parse_provider(name).map(kind_label),
                Some("uberllm"),
                "provider name {name:?} should resolve canonically",
            );
        }
        assert_eq!(default_model_for("uberllm"), "deepseek/deepseek-v4-flash");
        assert_eq!(provider_env_var(ProviderKind::UberLlm), "UBERLLM_API_KEY");
    }

    #[test]
    fn uberllm_is_not_autodetected() {
        assert!(
            PROVIDER_AUTODETECT_ORDER
                .iter()
                .all(|(_, provider)| *provider != "uberllm"),
            "UberLLM must be selected explicitly",
        );
    }
}

#[cfg(test)]
mod trustedrouter_identity_tests {
    use super::*;

    #[test]
    fn trustedrouter_parses_case_insensitively_and_defaults_to_a_vendor_model() {
        for name in ["trustedrouter", "TRUSTEDROUTER", "TrustedRouter"] {
            assert_eq!(
                parse_provider(name).map(kind_label),
                Some("trustedrouter"),
                "provider name {name:?} should resolve canonically",
            );
        }
        assert_eq!(
            default_model_for("trustedrouter"),
            "deepseek/deepseek-v4-flash"
        );
        assert_eq!(
            provider_env_var(ProviderKind::TrustedRouter),
            "TRUSTEDROUTER_API_KEY"
        );
    }

    #[test]
    fn trustedrouter_is_not_autodetected() {
        assert!(
            PROVIDER_AUTODETECT_ORDER
                .iter()
                .all(|(_, provider)| *provider != "trustedrouter"),
            "TrustedRouter must be selected explicitly",
        );
    }
}

#[cfg(test)]
mod standard_compute_identity_tests {
    use super::*;

    #[test]
    fn standard_compute_parses_case_insensitively_and_defaults_to_a_bare_model() {
        for name in ["standardcompute", "STANDARDCOMPUTE", "StandardCompute"] {
            assert_eq!(
                parse_provider(name).map(kind_label),
                Some("standardcompute"),
                "provider name {name:?} should resolve canonically",
            );
        }
        assert_eq!(default_model_for("standardcompute"), "StandardCompute");
        assert_eq!(
            provider_env_var(ProviderKind::StandardCompute),
            "STANDARDCOMPUTE_API_KEY"
        );
    }

    #[test]
    fn standard_compute_is_not_autodetected() {
        assert!(
            PROVIDER_AUTODETECT_ORDER
                .iter()
                .all(|(_, provider)| *provider != "standardcompute"),
            "Standard Compute must be selected explicitly",
        );
    }
}

#[cfg(test)]
mod kimi_identity_tests {
    use super::*;

    #[test]
    fn kimi_parses_aliases_and_defaults_to_k3() {
        for name in ["kimi", "kimi-code", "moonshot", "KIMI", "Kimi-Code"] {
            assert_eq!(
                parse_provider(name).map(kind_label),
                Some("kimi"),
                "provider name {name:?} should resolve canonically",
            );
        }
        assert_eq!(default_model_for("kimi"), "k3");
        assert_eq!(default_model_for("kimi-code"), "k3");
    }

    #[test]
    fn kimi_models_classify_to_the_kimi_family() {
        assert_eq!(model_family("k3"), Some(ProviderKind::Kimi));
        assert_eq!(model_family("kimi-for-coding"), Some(ProviderKind::Kimi));
        assert_eq!(
            model_family("kimi-for-coding-highspeed"),
            Some(ProviderKind::Kimi)
        );
        // OpenRouter-vendored kimi ids classify by the model, not the vendor.
        assert_eq!(
            model_family("moonshotai/kimi-k2.6"),
            Some(ProviderKind::Kimi)
        );
        // Lookalikes that are not kimi ids stay unclassified.
        assert_eq!(model_family("k30"), None);
        assert_eq!(model_family("kimi"), None);
    }

    #[test]
    fn kimi_api_key_env_is_kimi_code_api_key() {
        assert_eq!(provider_env_var(ProviderKind::Kimi), "KIMI_CODE_API_KEY");
        assert!(
            PROVIDER_AUTODETECT_ORDER
                .iter()
                .any(|(var, name)| *var == "KIMI_CODE_API_KEY" && *name == "kimi"),
            "KIMI_CODE_API_KEY must participate in env autodetect"
        );
    }
}

#[cfg(test)]
mod resolve_model_switch_tests {
    use super::*;

    fn entry(model: Option<&str>) -> ProviderEntry {
        ProviderEntry {
            model: model.map(str::to_string),
            ..Default::default()
        }
    }

    /// Alias entry with an explicit `provider_type` (e.g. a `glm` backend under
    /// some other alias name).
    fn typed_entry(provider_type: &str, model: Option<&str>) -> ProviderEntry {
        ProviderEntry {
            provider_type: Some(provider_type.to_string()),
            model: model.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn openai_responses_type_parses_as_openai_kind() {
        // #703: the Responses dialect resolves to the OpenAI kind, both
        // separators, case-insensitively.
        assert_eq!(
            parse_provider("openai-responses"),
            Some(ProviderKind::OpenAI)
        );
        assert_eq!(
            parse_provider("openai_responses"),
            Some(ProviderKind::OpenAI)
        );
        assert!(is_openai_responses_type("openai-responses"));
        assert!(is_openai_responses_type("  OpenAI-Responses "));
        assert!(!is_openai_responses_type("openai"));
        assert!(!is_openai_responses_type("anthropic"));
    }

    #[test]
    fn resolve_provider_info_flags_openai_responses() {
        let providers = HashMap::from([
            (
                "gpt5".to_string(),
                ProviderEntry {
                    provider_type: Some("openai-responses".to_string()),
                    base_url: Some("https://proxy.invalid/v1".to_string()),
                    api_key: Some("sk-test".to_string()),
                    ..Default::default()
                },
            ),
            (
                "vanilla".to_string(),
                ProviderEntry {
                    provider_type: Some("openai".to_string()),
                    base_url: Some("https://proxy.invalid/v1".to_string()),
                    api_key: Some("sk-test".to_string()),
                    ..Default::default()
                },
            ),
        ]);
        let r = resolve_provider_info("gpt5", &providers).unwrap();
        assert_eq!(r.kind, ProviderKind::OpenAI);
        assert!(r.openai_responses, "openai-responses must set the flag");
        let v = resolve_provider_info("vanilla", &providers).unwrap();
        assert_eq!(v.kind, ProviderKind::OpenAI);
        assert!(!v.openai_responses, "plain openai must not set the flag");
    }

    /// The user's real shape: deepseek default + a pinned glm + local ollama.
    fn user_like_providers() -> HashMap<String, ProviderEntry> {
        HashMap::from([
            ("deepseek".to_string(), entry(Some("deepseek-v4-pro"))),
            ("glm".to_string(), typed_entry("glm", Some("glm-5.2"))),
            (
                "ollama".to_string(),
                typed_entry("openai", Some("vibe-thinker:latest")),
            ),
        ])
    }

    #[test]
    fn exact_pin_on_other_provider_switches() {
        let providers = user_like_providers();
        // Active = deepseek; the exactly-pinned glm id routes to `glm`.
        assert_eq!(
            resolve_model_switch(&providers, "deepseek", "glm-5.2"),
            ModelSwitch::Switch("glm".to_string())
        );
    }

    #[test]
    fn free_form_family_id_routes_to_configured_provider() {
        let providers = user_like_providers();
        // The core dirge-cfaw fix: `glm-4.6` isn't pinned anywhere, but its
        // family maps to the configured `glm` provider — switch, don't rename
        // it onto the deepseek client.
        assert_eq!(
            resolve_model_switch(&providers, "deepseek", "glm-4.6"),
            ModelSwitch::Switch("glm".to_string())
        );
    }

    #[test]
    fn same_family_free_form_id_keeps_current_client() {
        let providers = user_like_providers();
        // Already on glm, a different glm id is just a rename on the live client.
        assert_eq!(
            resolve_model_switch(&providers, "glm", "glm-4.6"),
            ModelSwitch::Keep
        );
        // deepseek id while on deepseek → keep (deepseek client serves it).
        assert_eq!(
            resolve_model_switch(&providers, "deepseek", "deepseek-v4-flash"),
            ModelSwitch::Keep
        );
    }

    /// GH #831: no family signal → still keep the current client (unchanged
    /// pre-fix behavior, so a local / alt same-provider id isn't disturbed),
    /// but flagged as unrecognised so `/model` can say so rather than report a
    /// clean switch onto a string no endpoint serves.
    #[test]
    fn unclassifiable_id_keeps_current_client_and_is_flagged() {
        let providers = user_like_providers();
        assert_eq!(
            resolve_model_switch(&providers, "deepseek", "some-local-model"),
            ModelSwitch::KeepUnrecognized
        );
        // The reported slip: `off` is a valid argument to `/effort` and
        // `/agent`, so reaching for `/model off` is natural.
        assert_eq!(
            resolve_model_switch(&providers, "deepseek", "off"),
            ModelSwitch::KeepUnrecognized
        );
    }

    /// The flag must NOT fire on the paths that DO recognise the id: a
    /// same-family free-form id, an exact pin, a configured alias, or the
    /// gateway dialect. Those all stay plain `Keep`/`Switch`.
    #[test]
    fn recognised_ids_are_not_flagged() {
        let providers = user_like_providers();
        assert_eq!(
            resolve_model_switch(&providers, "glm", "glm-4.6"),
            ModelSwitch::Keep,
            "same family as the active provider",
        );
        assert_eq!(
            resolve_model_switch(&providers, "deepseek", "deepseek-v4-pro"),
            ModelSwitch::Keep,
            "the active provider's own pin",
        );
        assert_eq!(
            resolve_model_switch(&providers, "deepseek", "glm-5.2"),
            ModelSwitch::Switch("glm".to_string()),
            "an exact pin elsewhere",
        );
    }

    #[test]
    fn foreign_family_without_a_provider_warns() {
        let providers = user_like_providers();
        // A claude id but no anthropic provider configured → warn, keep active.
        assert_eq!(
            resolve_model_switch(&providers, "deepseek", "claude-opus-4"),
            ModelSwitch::NoProviderForFamily("anthropic".to_string())
        );
    }

    #[test]
    fn routing_honors_provider_type_alias() {
        // A glm backend hidden under a non-glm alias name still catches glm ids.
        let providers = HashMap::from([
            ("deepseek".to_string(), entry(Some("deepseek-v4-pro"))),
            (
                "zhipu-proxy".to_string(),
                typed_entry("glm", Some("glm-5.2")),
            ),
        ]);
        assert_eq!(
            resolve_model_switch(&providers, "deepseek", "glm-4.6"),
            ModelSwitch::Switch("zhipu-proxy".to_string())
        );
    }

    #[test]
    fn exact_pin_target_is_deterministic_across_duplicate_pins() {
        // Two aliases pinning the SAME id: the pick must be stable, not
        // whichever the HashMap iterator happened to reach first.
        let providers = HashMap::from([
            ("glm".to_string(), typed_entry("glm", Some("glm-5.2"))),
            (
                "gpt-sol".to_string(),
                typed_entry("openai", Some("gpt-5.5")),
            ),
            (
                "azure-gpt".to_string(),
                typed_entry("openai", Some("gpt-5.5")),
            ),
        ]);
        assert_eq!(
            resolve_model_switch(&providers, "glm", "gpt-5.5"),
            ModelSwitch::Switch("azure-gpt".to_string()),
        );
    }

    #[test]
    fn switch_target_is_deterministic_across_duplicate_kinds() {
        // Two glm aliases → the sorted-first one is chosen, stably.
        let providers = HashMap::from([
            ("deepseek".to_string(), entry(Some("deepseek-v4-pro"))),
            ("glm-b".to_string(), typed_entry("glm", Some("glm-5.2"))),
            ("glm-a".to_string(), typed_entry("glm", Some("glm-5.2"))),
        ]);
        // Not an exact pin (glm-4.6 is pinned by neither) → family route, and
        // the deterministic pick is `glm-a`.
        assert_eq!(
            resolve_model_switch(&providers, "deepseek", "glm-4.6"),
            ModelSwitch::Switch("glm-a".to_string())
        );
    }

    /// #711: a `vendor/model` id is the multi-vendor gateway dialect. When the
    /// active provider already speaks it, the id is meant FOR that gateway —
    /// routing it to the vendor's direct API would send a prefixed id the
    /// direct API rejects.
    #[test]
    fn vendor_prefixed_id_stays_on_a_gateway_active_client() {
        let providers = HashMap::from([
            (
                "openrouter".to_string(),
                entry(Some("deepseek/deepseek-v4")),
            ),
            (
                "anthropic".to_string(),
                typed_entry("anthropic", Some("claude-opus-4")),
            ),
        ]);
        assert_eq!(
            resolve_model_switch(&providers, "openrouter", "anthropic/claude-opus-4"),
            ModelSwitch::Keep,
        );
    }

    #[test]
    fn vendor_prefixed_id_stays_on_an_unpinned_gateway() {
        // No pinned model — the openrouter DEFAULT is vendor-prefixed, which is
        // the same evidence that this endpoint speaks the gateway dialect.
        let providers = HashMap::from([
            ("openrouter".to_string(), entry(None)),
            (
                "anthropic".to_string(),
                typed_entry("anthropic", Some("claude-opus-4")),
            ),
        ]);
        assert_eq!(
            resolve_model_switch(&providers, "openrouter", "anthropic/claude-opus-4"),
            ModelSwitch::Keep,
        );
    }

    #[test]
    fn exact_pin_still_switches_for_a_vendor_prefixed_id() {
        // An exact pin is the user explicitly declaring that alias serves this
        // exact id — it outranks the gateway-dialect guard.
        let providers = HashMap::from([
            (
                "openrouter".to_string(),
                entry(Some("deepseek/deepseek-v4")),
            ),
            (
                "bedrock".to_string(),
                typed_entry("anthropic", Some("anthropic/claude-opus-4")),
            ),
        ]);
        assert_eq!(
            resolve_model_switch(&providers, "openrouter", "anthropic/claude-opus-4"),
            ModelSwitch::Switch("bedrock".to_string()),
        );
    }

    #[test]
    fn bare_id_from_a_gateway_still_cross_routes() {
        // The guard is scoped to prefixed ids: a bare `glm-5.2` from openrouter
        // still routes to the configured glm provider.
        let providers = HashMap::from([
            (
                "openrouter".to_string(),
                entry(Some("deepseek/deepseek-v4")),
            ),
            ("glm".to_string(), typed_entry("glm", Some("glm-5.2"))),
        ]);
        assert_eq!(
            resolve_model_switch(&providers, "openrouter", "glm-4.6"),
            ModelSwitch::Switch("glm".to_string()),
        );
    }

    #[test]
    fn vendor_prefixed_id_still_cross_routes_from_a_non_gateway_client() {
        // deepseek pins a bare id — it does not speak the gateway dialect, so a
        // prefixed glm id is not "an id for this endpoint" and routes normally.
        let providers = HashMap::from([
            ("deepseek".to_string(), entry(Some("deepseek-v4-pro"))),
            ("glm".to_string(), typed_entry("glm", Some("glm-5.2"))),
        ]);
        assert_eq!(
            resolve_model_switch(&providers, "deepseek", "zhipu/glm-4.6"),
            ModelSwitch::Switch("glm".to_string()),
        );
    }

    #[test]
    fn cerebras_builtin_default_model_keeps_the_active_client() {
        assert_eq!(default_model_for("cerebras"), "gemma-4-31b");
        assert_eq!(
            resolve_model_switch(&HashMap::new(), "cerebras", "gemma-4-31b"),
            ModelSwitch::Keep,
        );
    }

    /// `gpt-oss-*` is deliberately unclassified (OpenAI authorship does not
    /// imply an OpenAI endpoint), so it keeps the active client — flagged
    /// unrecognised since GH #831, which changes what `/model` SAYS, not where
    /// the id runs.
    #[test]
    fn cerebras_zero_config_gpt_oss_keeps_the_active_client() {
        assert_eq!(
            resolve_model_switch(&HashMap::new(), "cerebras", "gpt-oss-120b"),
            ModelSwitch::KeepUnrecognized,
        );
    }

    #[test]
    fn cerebras_unpinned_alias_gpt_oss_keeps_the_active_client() {
        let providers =
            HashMap::from([("fast-cerebras".to_string(), typed_entry("cerebras", None))]);

        assert_eq!(
            resolve_model_switch(&providers, "fast-cerebras", "gpt-oss-120b"),
            ModelSwitch::KeepUnrecognized,
        );
    }

    #[test]
    fn gpt_oss_is_host_dependent_away_from_cerebras() {
        for model in ["gpt-oss-120b", "gpt-oss-20b"] {
            assert_eq!(
                model_family(model),
                None,
                "{model} is open-weight and does not imply an OpenAI API endpoint",
            );
        }
        assert_eq!(
            resolve_model_switch(&HashMap::new(), "deepseek", "gpt-oss-120b"),
            ModelSwitch::KeepUnrecognized,
        );
    }

    #[test]
    fn cerebras_configured_active_model_wins_before_family_inference() {
        let providers = HashMap::from([(
            "cerebras".to_string(),
            typed_entry("cerebras", Some("gpt-oss-120b")),
        )]);

        assert_eq!(
            resolve_model_switch(&providers, "cerebras", "gpt-oss-120b"),
            ModelSwitch::Keep,
        );
    }

    #[test]
    fn cerebras_active_pin_wins_when_another_provider_pins_the_same_model() {
        let providers = HashMap::from([
            (
                "cerebras".to_string(),
                typed_entry("cerebras", Some("gpt-oss-120b")),
            ),
            (
                "openai".to_string(),
                typed_entry("openai", Some("gpt-oss-120b")),
            ),
        ]);

        assert_eq!(
            resolve_model_switch(&providers, "cerebras", "gpt-oss-120b"),
            ModelSwitch::Keep,
        );
    }

    #[test]
    fn opencode_configured_active_gateway_model_also_keeps_its_client() {
        let providers = HashMap::from([(
            "opencode".to_string(),
            typed_entry("opencode", Some("gpt-oss-120b")),
        )]);

        assert_eq!(
            resolve_model_switch(&providers, "opencode", "gpt-oss-120b"),
            ModelSwitch::Keep,
        );
    }

    /// GH #825's shape: tier-style aliases, each pinning a model.
    fn tiered_providers() -> HashMap<String, ProviderEntry> {
        HashMap::from([
            (
                "low".to_string(),
                typed_entry("anthropic", Some("claude-haiku-4-5")),
            ),
            (
                "high".to_string(),
                typed_entry("anthropic", Some("claude-opus-5")),
            ),
        ])
    }

    /// GH #825: `/model low` used to come back `Keep` and rename the session
    /// model to the alias string itself — an id no endpoint serves. An alias
    /// that pins a model now resolves to that alias and its pinned model.
    #[test]
    fn alias_resolves_to_its_pinned_model() {
        assert_eq!(
            resolve_model_switch(&tiered_providers(), "high", "low"),
            ModelSwitch::SwitchAlias {
                alias: "low".to_string(),
                model: "claude-haiku-4-5".to_string(),
            },
        );
    }

    /// Alias lookup follows the same case convention as the rest of this file
    /// (`get` then `get` on the lowercased name).
    #[test]
    fn alias_lookup_is_case_insensitive() {
        assert_eq!(
            resolve_model_switch(&tiered_providers(), "high", "LOW"),
            ModelSwitch::SwitchAlias {
                alias: "low".to_string(),
                model: "claude-haiku-4-5".to_string(),
            },
        );
    }

    /// The active provider's own alias resolves to its own pinned model; the
    /// route layer's already-live guard then makes applying it a no-op (no
    /// client rebuild, no spurious switch note) — pinned at the route layer.
    #[test]
    fn own_alias_resolves_to_the_active_pin() {
        assert_eq!(
            resolve_model_switch(&tiered_providers(), "high", "high"),
            ModelSwitch::SwitchAlias {
                alias: "high".to_string(),
                model: "claude-opus-5".to_string(),
            },
        );
    }

    /// An alias with NO pinned model has nothing to resolve to — inventing a
    /// model string would be guessing. It falls through to the unchanged
    /// pre-#825 behavior (here: unclassifiable name → keep).
    #[test]
    fn alias_without_a_pinned_model_falls_through() {
        let providers = HashMap::from([
            ("local".to_string(), typed_entry("ollama", None)),
            (
                "high".to_string(),
                typed_entry("anthropic", Some("claude-opus-5")),
            ),
        ]);
        assert_eq!(
            resolve_model_switch(&providers, "high", "local"),
            ModelSwitch::KeepUnrecognized,
        );
    }

    /// GH #825 must not narrow the deliberate permissiveness: an id that is
    /// neither an alias nor classifiable still keeps the active client, which
    /// is what lets a brand-new model id work before dirge knows it. GH #831
    /// flags it so `/model` can say so — the routing is unchanged.
    #[test]
    fn unknown_non_alias_id_still_keeps_the_active_client() {
        assert_eq!(
            resolve_model_switch(&tiered_providers(), "high", "banana"),
            ModelSwitch::KeepUnrecognized,
        );
    }

    /// An alias whose NAME collides with a real model id must not shadow the
    /// id's own exact pin — the exact-pin rules stay ahead of the alias rule.
    #[test]
    fn exact_pin_wins_over_a_same_named_alias() {
        let providers = HashMap::from([
            // An alias unluckily named like a model id, pinning something else.
            ("gpt-5.5".to_string(), typed_entry("glm", Some("glm-5.2"))),
            // The provider that actually pins the id.
            (
                "azure-gpt".to_string(),
                typed_entry("openai", Some("gpt-5.5")),
            ),
            (
                "high".to_string(),
                typed_entry("anthropic", Some("claude-opus-5")),
            ),
        ]);
        assert_eq!(
            resolve_model_switch(&providers, "high", "gpt-5.5"),
            ModelSwitch::Switch("azure-gpt".to_string()),
        );
    }

    /// The active provider's own pinned model stays rule 1 even when an alias
    /// shares its name — `Keep` wins before the alias rule is reached.
    #[test]
    fn active_pin_wins_over_a_same_named_alias() {
        let providers = HashMap::from([
            (
                "claude-opus-5".to_string(),
                typed_entry("openai", Some("gpt-5.5")),
            ),
            (
                "high".to_string(),
                typed_entry("anthropic", Some("claude-opus-5")),
            ),
        ]);
        assert_eq!(
            resolve_model_switch(&providers, "high", "claude-opus-5"),
            ModelSwitch::Keep,
        );
    }
}

#[cfg(test)]
mod ro8g_tests {
    use super::*;

    /// dirge-ro8g: ANTHROPIC_OAUTH_TOKEN is an OAuth bearer (needs the
    /// Bearer header + oauth beta + payload shaping AnthropicHttpClient
    /// adds), NOT an x-api-key. It must not appear in the API-key fallback
    /// list — its presence now routes through ProviderAuth::Anthropic.
    #[test]
    fn anthropic_oauth_token_is_not_an_api_key_fallback() {
        assert!(
            !provider_env_var_fallbacks(ProviderKind::Anthropic).contains(&"ANTHROPIC_OAUTH_TOKEN"),
            "ANTHROPIC_OAUTH_TOKEN must not be treated as an API key"
        );
    }
}
